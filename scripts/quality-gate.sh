#!/usr/bin/env bash
# ============================================================================
# scripts/quality-gate.sh —— 提交 / 推送前必须跑的质量门禁（单一入口）
# ============================================================================
# 用法：
#   bash scripts/quality-gate.sh fast    # 提交前（约 1–2 分钟；默认）
#   bash scripts/quality-gate.sh full    # 推送前 / CI（约 20 分钟，含全部测试套件）
#
# 全部检查都是「现成的官方工具」，本脚本只按顺序调用、不做等价实现：
#   uv lock --check · reuse lint · ruff check/format · mypy --strict · pytest(100% 分支覆盖)
#   prettier/ESLint（TS）· markdownlint-cli2 · yamllint · actionlint（若安装）
#   cargo fmt --check · cargo clippy -D warnings · test-quality --strict
# full 额外：cargo test · conformance（双引擎对拍）· run-all（256 例）· 38 语言生成物矩阵（--strict）
#
# 环境变量（全部可选）：
#   HSL_HQ_TOOLS_ROOT  工具链根（矩阵 / 校验包用到的 jar / 可执行目录）
#   HSL_HQ_TOOLS       jar / phar 所在根（HSL_HQ_TOOLS_ROOT/hq）
#   UV_*               uv 的缓存 / 安装目录（本仓库约定全部落在 D 盘）
# ============================================================================
set -euo pipefail

MODE="${1:-fast}"
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

step() { printf '\n=== %s\n' "$*"; }
have() { command -v "$1" >/dev/null 2>&1; }

UV="uv run --frozen"
export PATH="$ROOT/.venv/Scripts:$ROOT/toolchain/node_modules/.bin:$PATH"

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

step "test-quality --strict（测试代码质量门禁）"
( cd toolchain && bun tests/test-quality.ts --strict )

# ---- 4. 文档 / 配置 ---------------------------------------------------------
step "markdownlint-cli2"
./toolchain/node_modules/.bin/markdownlint-cli2

step "yamllint（GitHub Actions 工作流）"
$UV yamllint .github

if have actionlint; then
  step "actionlint"
  actionlint -no-color
else
  step "actionlint（跳过：未安装；CI 的 lint job 会跑）"
fi

# ---- 5. Rust（dhv 编译器）---------------------------------------------------
step "cargo fmt --check"
( cd toolchain/dhv && cargo fmt --check )

step "cargo clippy -D warnings"
( cd toolchain/dhv && cargo clippy --all-targets --offline -- -D warnings )

# ---- 6. full 模式：全部测试套件 + 生成物矩阵 --------------------------------
if [ "$MODE" = "full" ]; then
  step "cargo test（Rust 引擎）"
  ( cd toolchain/dhv && cargo test --offline )

  step "conformance（双引擎对拍：诊断码 / 值级 / 行为级）"
  bash toolchain/tests/run_conformance.sh

  step "run-all（HSL 严格测试套件）"
  bun toolchain/tests/hsl/run-all.ts

  step "38 语言生成物矩阵（--strict：任一失败或缺席即失败）"
  EXTRA=()
  [ -n "${HSL_HQ_TOOLS_ROOT:-}" ] && EXTRA+=(--tools-root "$HSL_HQ_TOOLS_ROOT")
  [ -n "${HSL_HQ_TOOLS:-}" ] && EXTRA+=(--tools "$HSL_HQ_TOOLS")
  ( cd scripts && $UV python -m hq --strict "${EXTRA[@]}" )
fi

printf '\n✓ 质量门禁通过（%s）\n' "$MODE"
