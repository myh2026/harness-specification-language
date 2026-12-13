#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
# ============================================================================
# scripts/supply-chain.sh —— 供应链审计单一入口
# ============================================================================
# 本地推送前（quality-gate.sh full）与 CI 的 supply-chain job 跑的是同一份清单：
#   cargo deny  —— toolchain/dhv：RustSec 安全通告 + 许可证允许清单 + 重复/来源
#                  （Cargo.lock 全量依赖树，配置见 toolchain/dhv/deny.toml）
#   pip-audit   —— uv.lock 导出的全量依赖树（含传递依赖）：不解析、不升级，逐包核对
#   bun audit   —— toolchain 的 npm 依赖图（GitHub Advisory DB）
#   gitleaks    —— 全部提交历史的密钥泄漏（本机有二进制就用二进制；
#                  否则有 docker 就跑官方镜像，镜像按 digest 钉死）
#
# 全部走锁文件：审计的是「锁定的那一版」，不是「今天能装到的最新版」。
# 工具缺席 = 失败（诚实失败优于假绿）。本地没装全时用 HSL_SC_OPTIONAL=1：缺席的
# 工具逐项打印「跳过」，已装的工具照常审计。
# 退出码：0 = 全部通过；1 = 有审计失败；2 = 工具缺席（非可选模式，或可选模式下有缺席）。
#
# 用法：bash scripts/supply-chain.sh [HSL_SC_OPTIONAL=1]
# 需要联网（漏洞库 / 通告库）；cargo-deny 首次运行会拉取 RustSec advisory-db。
# ============================================================================
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

# 本地与 CI 的 venv 落点都挂上（Linux 是 .venv/bin，Windows 是 .venv/Scripts）
export PATH="$ROOT/.venv/bin:$ROOT/.venv/Scripts:$ROOT/toolchain/node_modules/.bin:$PATH"

step() { printf '\n=== %s\n' "$*"; }
have() { command -v "$1" >/dev/null 2>&1; }

OPTIONAL="${HSL_SC_OPTIONAL:-0}"
FAILED=0
MISSING=0

# missing <工具>：可选模式记「缺席」，否则直接失败退出
missing() {
  if [ "$OPTIONAL" = 1 ]; then
    echo "  ⏭ 跳过：未安装 $1"
    MISSING=1
  else
    echo "✗ 缺少工具 $1 —— supply-chain 审计不静默跳过" >&2
    exit 2
  fi
}

# run <工具> <标题> <命令…>：工具在 → 跑（失败记账）；不在 → missing
run() {
  local tool="$1" title="$2"
  shift 2
  step "$title"
  if have "$tool"; then
    "$@" || FAILED=1
  else
    missing "$tool"
  fi
}

# ---- 1. Rust：安全通告 + 许可证 + 重复依赖 + 来源 ---------------------------
run cargo-deny "cargo deny check（advisories / bans / licenses / sources）" \
  bash -c 'cd toolchain/dhv && cargo deny check'

# ---- 2. Python：uv.lock 导出 → pip-audit ------------------------------------
# --no-emit-project：仓库自身不是包；导出的是全部锁定依赖（带哈希）。
# --require-hashes + --disable-pip：不触发 pip 解析，逐行核对已锁定的版本并强制带哈希。
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
run uv "pip-audit（uv.lock 全量依赖树）" bash -c "
  uv export --frozen --format requirements.txt --no-header --no-annotate \\
    --no-emit-project -o '$TMP/requirements.txt' &&
  uv run --frozen pip-audit --disable-pip --require-hashes \\
    -r '$TMP/requirements.txt'
"

# ---- 3. npm 依赖图：bun audit ----------------------------------------------
run bun "bun audit（toolchain/npm 依赖图）" bash -c \
  'cd toolchain && bun install --frozen-lockfile && bun audit'

# ---- 4. 全历史密钥扫描：gitleaks -------------------------------------------
# 镜像 = 本机验证过的同一版本（8.30.1），digest 固定 —— tag 被重推也不会换到别的二进制
GITLEAKS_IMAGE="${GITLEAKS_IMAGE:-ghcr.io/gitleaks/gitleaks:v8.30.1@sha256:c00b6bd0aeb3071cbcb79009cb16a60dd9e0a7c60e2be9ab65d25e6bc8abbb7f}"
step "gitleaks（全部提交历史）"
if have gitleaks; then
  gitleaks git --redact --no-banner --exit-code 1 "$ROOT" || FAILED=1
elif have docker; then
  docker run --rm -v "$ROOT:/repo" "$GITLEAKS_IMAGE" \
    git --redact --no-banner --exit-code 1 /repo || FAILED=1
else
  missing "gitleaks（或 docker）"
fi

if [ "$FAILED" -ne 0 ]; then
  printf '\n✗ 供应链审计未通过\n' >&2
  exit 1
fi
if [ "$MISSING" -ne 0 ]; then
  printf '\n△ 供应链审计：已运行的各项全部通过，但有工具缺席\n' >&2
  exit 2
fi
printf '\n✓ 供应链审计通过（cargo-deny · pip-audit · bun audit · gitleaks）\n'
