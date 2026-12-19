#!/usr/bin/env bash
# ============================================================================
# scripts/quality-gate.sh —— 提交 / 推送前必须跑的质量门禁（单一入口）
# ============================================================================
# 用法：
#   bash scripts/quality-gate.sh fast    # 提交前（约 1–3 分钟；默认）
#   bash scripts/quality-gate.sh full    # 推送前（本机约 1 小时；含全部测试套件）
#   参数只认 fast / full（可带前导 --）；拼错或写成别的（如 --all）直接报错退出 ——
#   门禁对未知参数静默降级成快档，等于「以为跑了全量、实际没有」
#
# 全部检查都是「现成的官方工具」，本脚本只按顺序调用、不做等价实现：
#   uv lock --check · reuse lint · ruff check/format · mypy --strict · pytest(100% 分支覆盖)
#   prettier/ESLint（TS）· tsc --noEmit · test-quality · markdownlint-cli2 · yamllint · actionlint ·
#   zizmor（工作流安全审计）· 仓库脚本 shellcheck · cargo fmt --check ·
#   cargo clippy -D warnings
# full 额外：供应链审计（cargo-deny · pip-audit · bun audit · gitleaks）· dhv release
#   构建 · cargo test · conformance（双引擎对拍）· run-all（HSL 严格测试套件）· 38 语言生成物矩阵
#   （四语料 × ts / rust 双车道，棘轮基线）
#
# 本脚本也是 CI 的 quality / supply-chain job 的入口：本地与 CI 是同一份清单。
#
# 环境变量（全部可选）：
#   HSL_HQ_TOOLS_ROOT  工具链根（矩阵 / 校验包用到的可执行目录）
#   HSL_HQ_TOOLS       jar / phar 所在根
#     两者未设置时取本仓库的本地 git 配置（不入库；钩子与手工运行共用同一份）：
#       git config hsl.toolsRoot D:/cccp/hsl-build
#       git config hsl.tools      D:/cccp/hsl-build/hq
#   UV_*               uv 的缓存 / 安装目录（本仓库约定全部落在 D 盘）
# ============================================================================
set -euo pipefail

MODE="${1:-fast}"
MODE="${MODE#--}"
if [ "$#" -gt 1 ] || { [ "$MODE" != "fast" ] && [ "$MODE" != "full" ]; }; then
  printf '用法：bash scripts/quality-gate.sh [fast|full]（收到：%s）\n' "$*" >&2
  exit 2
fi
# 根路径取 POSIX 形式（/d/...），不用 git rev-parse 在 Windows 上给出的 D:/... 形式：
# Git Bash 只会把 POSIX 路径正确转换后交给原生子进程（bun / uv / cargo）。D:/ 形式
# 拼进 PATH 后在盘符冒号处被切断，仓库的 .venv/Scripts 实际没挂上 —— run-all 里的
# ruff 断言于是被当成「ruff 未安装」跳过。
ROOT="$(cd "$(git rev-parse --show-toplevel)" && pwd)"
cd "$ROOT"

step() { printf '\n=== %s\n' "$*"; }

UV="uv run --frozen"
# Linux 的 venv 落点是 .venv/bin，Windows 是 .venv/Scripts —— 两个都挂上
export PATH="$ROOT/.venv/bin:$ROOT/.venv/Scripts:$ROOT/toolchain/node_modules/.bin:$PATH"

# cargo 联网口径：本地默认 --offline（不碰网络，缺包立刻暴露）；CI runner 的 registry
# 是空的（缓存未命中时），必须联网拉取。CI 变量是 GitHub Actions 自动设置的。
CARGO_NET=()
if [ "${CI:-}" != "true" ]; then CARGO_NET+=(--offline); fi

# ---- 1. 依赖锁与许可证 ------------------------------------------------------
step "uv lock --check"
uv lock --check

step "reuse lint"
$UV reuse lint | tail -2

# ---- 2. Python（仓库自身代码）-----------------------------------------------
step "ruff check（ALL 规则集）"
$UV ruff check .

step "ruff format --check"
$UV ruff format --check .

step "mypy --strict"
$UV mypy

step "pytest（分支覆盖 100%）"
# 临时目录落仓库内（.hsl-runs 已忽略）：不写系统盘；pytest 9 要求其父目录预先存在
export PYTEST_DEBUG_TEMPROOT="${PYTEST_DEBUG_TEMPROOT:-$ROOT/.hsl-runs/pytest-tmp}"
mkdir -p "$PYTEST_DEBUG_TEMPROOT"
$UV pytest -q

# ---- 3. TypeScript / JavaScript（仓库自身代码）------------------------------
step "prettier --check（TS / JS / mjs）"
./toolchain/node_modules/.bin/prettier --check \
  "toolchain/dhv-ts/src/**/*.ts" "toolchain/tests/**/*.ts" "toolchain/*.mjs"

step "ESLint（Super-Linter v9 模板基线）"
./toolchain/node_modules/.bin/eslint --config toolchain/eslint.config.mjs \
  "toolchain/dhv-ts/src/**/*.ts" "toolchain/tests/**/*.ts"

step "tsc --noEmit（dhv-ts 源码 + 工具链 TS：测试 / 校验 / 打包脚本）"
# v0.2.73：typecheck 此前不在任何门禁里 —— main 上 `bun run typecheck` 报 9 个 tsc 错误
# （body.ts 的类型收窄与属性访问、native.ts 的 Function 赋值）一直无人知晓
( cd toolchain && bun run typecheck )

step "test-quality --strict（测试代码质量门禁）"
( cd toolchain && bun tests/test-quality.ts --strict )

# ---- 4. 文档 / 配置 ---------------------------------------------------------
step "markdownlint-cli2"
./toolchain/node_modules/.bin/markdownlint-cli2

step "yamllint（GitHub Actions 工作流）"
$UV yamllint .github

# actionlint / zizmor / shellcheck 都是 uv 锁定的 dev 依赖：本地与 CI 版本一致，
# 不存在「没装就跳过」
step "actionlint（工作流语法 + 表达式 + shell）"
$UV actionlint -no-color

# 仓库自带脚本：warning 及以上为门禁（style 级历史噪音不计）。脚本本身就是 CI 入口，
# 未定义函数 / cd 失败 / 未加引号这类问题必须为 0
step "shellcheck（仓库脚本，warning 级）"
$UV shellcheck -S warning scripts/*.sh toolchain/tests/*.sh

step "zizmor（工作流安全审计：模板注入 / 权限 / action 钉版 / 缓存投毒 …）"
# 任何级别的发现都非零退出。有令牌时联网审计（多出依赖 GitHub 元数据的规则）；
# 本地没有令牌就走 --offline：行为确定，不受匿名限流影响
ZIZMOR_NET=()
[ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}" ] && ZIZMOR_NET=(--offline)
$UV zizmor --no-progress "${ZIZMOR_NET[@]}" .github

# ---- 5. Rust（dhv 编译器）---------------------------------------------------
step "cargo fmt --check"
( cd toolchain/dhv && cargo fmt --check )

step "cargo clippy -D warnings"
( cd toolchain/dhv && cargo clippy --all-targets "${CARGO_NET[@]}" -- -D warnings )

# ---- 6. full 模式：供应链审计 + 全部测试套件 + 生成物矩阵 --------------------
if [ "$MODE" = "full" ]; then
  # 工具链根：环境变量优先，缺省读本地 git 配置（hsl.toolsRoot / hsl.tools）。漏设的
  # 代价是矩阵阶段把几十个工具报成「缺席」，而且要到最后一个阶段才暴露 —— 开头先说明
  HSL_HQ_TOOLS_ROOT="${HSL_HQ_TOOLS_ROOT:-$(git config --get hsl.toolsRoot || true)}"
  HSL_HQ_TOOLS="${HSL_HQ_TOOLS:-$(git config --get hsl.tools || true)}"
  if [ -z "$HSL_HQ_TOOLS_ROOT" ]; then
    printf '⚠ 未设置工具链根（HSL_HQ_TOOLS_ROOT 或 git config hsl.toolsRoot）：矩阵阶段的工具链目录不会并入 PATH\n'
  fi

  step "供应链审计（cargo-deny · pip-audit · bun audit · gitleaks）"
  # 退出码 2 = 有工具缺席（本地没装全，逐项打印过「跳过」），不算门禁失败；
  # 退出码 1 = 真有审计失败 → 门禁失败。CI 的 supply-chain job 直接跑脚本本体（缺席即失败）
  HSL_SC_OPTIONAL=1 bash scripts/supply-chain.sh || [ "$?" -eq 2 ]

  step "dhv release 构建（对拍 / rust 车道用当前源码）"
  # rust 车道、双引擎对拍、run-all 的双端码集合用例都从 toolchain/dhv/target/release
  # 取 dhv：先按当前源码构建（cargo 自己判断新鲜度），不拿旧二进制得出假结论。落点固定
  # 在那个位置 —— 消费者写死的就是它 —— 所以不吃 CARGO_TARGET_DIR 的重定向。
  ( cd toolchain/dhv && unset CARGO_TARGET_DIR && cargo build --release "${CARGO_NET[@]}" )

  step "cargo test（Rust 引擎）"
  ( cd toolchain/dhv && cargo test "${CARGO_NET[@]}" )

  step "conformance（双引擎对拍：诊断码 / 值级 / 行为级）"
  bash toolchain/tests/run_conformance.sh

  step "run-all（HSL 严格测试套件）"
  bun toolchain/tests/hsl/run-all.ts

  # 38 语言生成物矩阵：四份官方语料 × 双车道（dhv-ts 解释器 / dhv 编译器），棘轮模式 ——
  # tests/hq-baseline.json 只记录本机确实装不上的工具（objectivec 无 Foundation SDK 等），
  # 任何「基线外」的新失败或缺席都会让门禁失败。--strict 模式留给装齐 38 语言工具的
  # CI 容器矩阵（.github/workflows/language-containers.yml）。
  step "38 语言生成物矩阵（四语料 × ts / rust 双车道，棘轮基线）"
  EXTRA=()
  [ -n "$HSL_HQ_TOOLS_ROOT" ] && EXTRA+=(--tools-root "$HSL_HQ_TOOLS_ROOT")
  [ -n "$HSL_HQ_TOOLS" ] && EXTRA+=(--tools "$HSL_HQ_TOOLS")
  ( cd scripts && $UV python -m hq --lane ts --lane rust "${EXTRA[@]}" )
fi

printf '\n✓ 质量门禁通过（%s）\n' "$MODE"
