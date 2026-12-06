#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
# ============================================================================
# scripts/python-linter-setup.sh —— 把 ruff 装成 uv.lock 锁定的那个版本
# ============================================================================
# CI 的 python 产物 ruff 门禁（ruff-gate / rust-ruff-gate）在跑之前调用。
# 此前 CI 写的是 `uv tool install ruff`（永远最新版）：与本地及 quality job 的锁定版本
# 漂移 —— ruff 新版新增的规则会让门禁在仓库没有任何改动时变红。
# 版本唯一来源是 uv.lock（uv add / uv lock 统一维护），这里不做第二份钉版。
#
# 用法：bash scripts/python-linter-setup.sh   （需要 uv 在 PATH 上）
# ============================================================================
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
VERSION="$(grep -A1 '^name = "ruff"$' "$ROOT/uv.lock" | grep -oP '(?<=^version = ")[^"]+')"

if [ -z "$VERSION" ]; then
  echo "✗ uv.lock 中找不到 ruff 的锁定版本" >&2
  exit 2
fi

# uv tool 的可执行文件落点（~/.local/bin）正是 scripts/ruff-gate.ts 的查找路径
uv tool install "ruff==$VERSION"
# 版本回显走 uvx：不依赖 ~/.local/bin 已在 PATH 上（ruff-gate.ts 自己会去那里找）
uvx --from "ruff==$VERSION" ruff --version
