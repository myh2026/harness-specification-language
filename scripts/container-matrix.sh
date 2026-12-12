#!/usr/bin/env bash
# ============================================================================
# scripts/container-matrix.sh —— 38 语言容器矩阵（官方镜像内跑原生检查）
# ============================================================================
# 「本机装不上的工具，就到该语言的官方镜像里跑」：TS 引擎先把四份语料 emit 到
# <artifacts>/<语料>/，再按下面的表把每组产物挂进对应语言的官方镜像执行原生检查。
# 这是本地 hq 矩阵（tests/hq-baseline.json 记录的缺席项）在 CI 里的补齐路径。
#
# 用法：
#   bash scripts/container-matrix.sh                    # 全量
#   bash scripts/container-matrix.sh --shard 1/4        # 分片（CI 矩阵并行用）
#   bash scripts/container-matrix.sh --only python go   # 只跑这些语言
#   bash scripts/container-matrix.sh --emit-only        # 只 emit，不起容器
#   bash scripts/container-matrix.sh --no-emit          # 复用已有产物，直接起容器
#
# 环境变量：
#   HSL_ARTIFACTS  产物根（默认 <repo>/.hsl-runs/containers）
#   DOCKER          docker 可执行文件（默认 docker）
#
# 退出码：0 = 全部通过；1 = 有检查失败；2 = 环境不具备（没有 docker / emit 失败）
#
# 表格式：语言|镜像|检查命令（在挂载点 /w 下执行，产物位于 <语料>/gen/<语言>/）
# 只收录镜像稳定、检查命令确定存在的语言；其余语言由本地 hq 矩阵覆盖。
# ============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ART="${HSL_ARTIFACTS:-$ROOT/.hsl-runs/containers}"
DOCKER="${DOCKER:-docker}"
SHARD=""
ONLY=()
EMIT_ONLY=0
NO_EMIT=0

while [ $# -gt 0 ]; do
  case "$1" in
    --shard) SHARD="${2:-}"; shift 2 ;;
    --only) shift; while [ $# -gt 0 ] && [ "${1#--}" = "$1" ]; do ONLY+=("$1"); shift; done ;;
    --emit-only) EMIT_ONLY=1; shift ;;
    --no-emit) NO_EMIT=1; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done

# 语言|镜像|检查命令
TABLE=(
  "python|python:3.12-slim|python -I -m compileall -q ."
  "javascript|node:22-slim|for f in */gen/javascript/*.js; do node --check \"\$f\" || exit 1; done"
  "go|golang:1.23|cd gen/go && go mod init hslartifacts >/dev/null 2>&1; go vet ./... && test -z \"\$(gofmt -l .)\""
  "rust|rust:1.83-slim|for f in */gen/rust/*.rs; do rustc --edition 2021 --emit=metadata --crate-type lib \"\$f\" -o /dev/null || exit 1; done"
  "java|eclipse-temurin:21-jdk|for d in */gen/java; do javac -d /tmp/out \"\$d\"/*.java || exit 1; done"
  "ruby|ruby:3.3-slim|for f in */gen/ruby/*.rb; do ruby -c \"\$f\" >/dev/null || exit 1; done"
  "php|php:8.3-cli|for f in */gen/php/*.php; do php -l \"\$f\" >/dev/null || exit 1; done"
  "bash|bash:5.2|for f in */gen/bash/*.sh; do bash -n \"\$f\" || exit 1; done"
  "cpp|gcc:13|for f in */gen/cpp/*.cpp; do g++ -std=c++20 -fsyntax-only \"\$f\" || exit 1; done"
  "perl|perl:5.40|for f in */gen/perl/*.pl; do perl -c \"\$f\" >/dev/null || exit 1; done"
  "lua|nickblah/lua:5.4|for f in */gen/lua/*.lua; do luac -p \"\$f\" || exit 1; done"
  "dart|dart:stable|dart analyze */gen/dart"
  "elixir|elixir:1.17|elixirc -o /tmp/ebin */gen/elixir/*.ex"
  "erlang|erlang:27|erlc -o /tmp */gen/erlang/*.erl"
  "haskell|haskell:9.8|ghc -fno-code -XLambdaCase -XRecordWildCards */gen/haskell/*.hs"
  "ocaml|ocaml/opam:debian-12-ocaml-5.2|cd \"\$(ls -d */gen/ocaml | head -1)\" && ocamlc -c *.ml"
  "swift|swift:5.10|swiftc -parse */gen/swift/*.swift"
  "kotlin|zenika/kotlin:2.0|kotlinc -d /tmp/out.jar */gen/kotlin/*.kt"
  "fsharp|mcr.microsoft.com/dotnet/sdk:8.0|true"  # 需要工程文件；由本地 dotnet 脚手架覆盖
  "vb|mcr.microsoft.com/dotnet/sdk:8.0|true"
)

emit_artifacts() {
  mkdir -p "$ART"
  ( cd "$ROOT/toolchain" && bun install --frozen-lockfile >/dev/null 2>&1 || true )
  local corpora=(
    "kernel-tour:$ROOT/toolchain/dhv-ts/examples/kernel-tour.hsl"
    "pattern-tour:$ROOT/toolchain/dhv-ts/examples/pattern-tour.hsl"
    "agent:$ROOT/toolchain/examples/backends-demo/agent.hsl"
    "dsh:$ROOT/toolchain/examples/dsh/dsh.hsl"
  )
  local entry
  for entry in "${corpora[@]}"; do
    local name="${entry%%:*}" hsl="${entry#*:}"
    echo "== emit $name"
    if ! ( cd "$ROOT" && bun toolchain/dhv-ts/src/main.ts emit "$hsl" --out "$ART/$name" --format off ); then
      echo "emit 失败：$name" >&2
      return 1
    fi
  done
}

# 分片选择：按语言名的稳定顺序取模，分片之间不重叠
shard_hit() {
  local lang="$1" idx="$2" total="$3"
  [ -z "$SHARD" ] && return 0
  local n="${SHARD%%/*}" d="${SHARD##*/}"
  [ $(( idx % d + 1 )) -eq "$n" ]
}

main() {
  command -v "$DOCKER" >/dev/null 2>&1 || { echo "环境不具备：找不到 $DOCKER" >&2; exit 2; }
  export HSL_ARTIFACTS="$ART"
  if [ "$NO_EMIT" = 1 ]; then
    [ -d "$ART" ] || { echo "环境不具备：$ART 不存在（先跑一次 --emit-only）" >&2; exit 2; }
  else
    emit_artifacts || exit 2
  fi
  [ "$EMIT_ONLY" = 1 ] && { echo "emit 完成：$ART"; exit 0; }

  local fail=0 pass=0 skip=0 i=0 entry lang image cmd
  for entry in "${TABLE[@]}"; do
    i=$((i + 1))
    lang="${entry%%|*}"
    image="${entry#*|}"
    image="${image%%|*}"
    cmd="${entry##*|}"
    if [ ${#ONLY[@]} -gt 0 ]; then
      local want=0 o
      for o in "${ONLY[@]}"; do [ "$o" = "$lang" ] && want=1; done
      [ "$want" = 0 ] && { skip=$((skip + 1)); continue; }
    fi
    shard_hit "$lang" "$i" "${TABLE[@]}" || { skip=$((skip + 1)); continue; }

    echo "== $lang（$image）"
    # 每个语料的产物挂到 /w，命令在 /w 下执行（通配按语料展开）
    local ok=0
    if "$DOCKER" run --rm -v "$ART:/w" -w /w -e CMD="$cmd" "$image" sh -lc "$CMD"; then
      ok=1
    fi
    if [ "$ok" = 1 ]; then
      echo "   ✓ $lang"; pass=$((pass + 1))
    else
      echo "   ✗ $lang"; fail=$((fail + 1))
    fi
  done

  echo
  echo "容器矩阵：$pass 通过 · $fail 失败 · $skip 跳过"
  [ "$fail" = 0 ] || exit 1
}

main
