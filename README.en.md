<div align="center">

# HSL — Harness Specification Language

**Engineering projection from one logic source to 38 backends — a compiled language for AI agent harnesses**

[![License: MIT](https://img.shields.io/badge/License-MIT-informational.svg)](LICENSE)
[![dhv](https://img.shields.io/badge/dhv-v0.2.73-success.svg)](toolchain/dhv/Cargo.toml)
[![dhv-ts](https://img.shields.io/badge/dhv--ts-v0.2.73-success.svg)](toolchain/dhv-ts/package.json)
[![BNF](https://img.shields.io/badge/BNF-v1.5.0-blue.svg)](toolchain/hsl-spec/BNF.md)
[![Backend](https://img.shields.io/badge/backends-38-orange.svg)](toolchain/hsl-spec/BNF.md)
[![CI](https://github.com/myh2026/harness-specification-language/actions/workflows/ci.yml/badge.svg)](https://github.com/myh2026/harness-specification-language/actions/workflows/ci.yml)
[![Scheduled Tests](https://github.com/myh2026/harness-specification-language/actions/workflows/scheduled-tests.yml/badge.svg)](https://github.com/myh2026/harness-specification-language/actions/workflows/scheduled-tests.yml)

[中文](README.md) · **English**

</div>

---

> **In one sentence**: describe an agent's logic and orchestration in one typed, topology-checked
> source language; the DHV toolchain projects it into a real multi-language repository
> (Python / TypeScript / Rust / Go / … / YAML / Markdown) instead of a black-box scaffold.

## ✨ Why HSL

Agent frameworks answer "how to run it". HSL answers "how to describe an agent system as
engineerable software". It folds four things that usually live in framework config, runtime
conventions and code comments into one compiled language:

- **Compile-time rules, not runtime surprises** — strictness rules S1–S8 (no implicit
  conversions, immutability first, exhaustive `match`, unused-is-an-error, …) are decided at
  `check` time. **Boundary**: static checking is literal-level rules + symbol-table lint +
  a literal-level annotation gate (S-21: annotation and value shapes that are both statically
  known and incompatible are rejected); neither engine does expression type inference;
- **Orchestration is topology** — in `graph`, `node` is a physical dependency and `edge` a
  guarded message channel; the compiler checks G1–G4/G8 (no unconditional cycles, declared
  endpoints, isolated nodes, duplicate edges; G5 is unimplemented, G6 is runtime edge-event
  observation). What is checked is the shape of the topology declaration itself; `loop` bodies
  are ordinary imperative code and `edge` carries no control flow or data at execution time;
- **Output is engineering, not a black box** — `project {}` projects the same logic into real
  source files for 38 backends (32 programming languages + 6 static formats). Generated files
  carry `@dhv:source-map` fences and can be synced back, so humans keep working on generated
  code. **Capability tiers**: full body translation — Python / TypeScript / JavaScript (3);
  statement subset — Rust / Go / C++ (3); the other 32 emit type contracts (signatures plus
  honest "untranslated" stubs; declaration shapes ported per language by the contract tier).
  Run `bun dhv-ts/src/main.ts targets` to list them all;
- **One source, two engines, cross-checked conclusions** — dhv (Rust compiler) and dhv-ts
  (reference interpreter) are two independent implementations of the same specification; a
  conformance suite compares their pass/fail verdicts case by case, so semantic ambiguities
  cannot hide.

## 👀 Language at a glance

Excerpt from [examples/nova](toolchain/examples/nova/README.md) (a multi-agent deep-research
system, 2,000+ lines of real source, abridged):

```hsl
// ── orchestration: graph is first-class — node is a dependency, edge a guarded channel ──
graph Nova(question: String) -> Result<ResearchState, NovaError> {
    node brain: DeepSeekClient     = DeepSeekClient::new();
    node gate:  SafetyPolicy       = SafetyPolicy::default();
    node mut dispatcher: Vec<Task> = Vec::new();

    edge brain      -> dispatcher on NovaEdge::TaskReady;
    edge dispatcher -> gate       on NovaEdge::FindingReady;
    edge gate       -> brain      on NovaEdge::VerdictReady with backpressure = true;

    loop {                                          // AgentLoop (G1 topology check)
        let planned = Planner::run(state.clone())?; // `?` propagation + From conversion
        let next = state.clone().next_ready();
        match next {                                // S6: exhaustive match
            Some(task) => dispatcher.push(task),
            None       => break,
        }
    }
}

// ── projection: declaratively lay the same logic into real project files ──
project {
    Nova -> "src/main.rs" : rust,
    rules {                                   // BNF v1.5 rule group: {name} placeholders
        struct -> "src/types/{name}.rs"  : rust,
        fn     -> "src/logic/{name}.rs"  : rust,
        block  -> "config/{name}.yml"    : yaml,
    }
}
```

## 🏗️ Architecture

**Green pipeline = artifacts; purple pipeline = runnable now.** For a cross-language
engineering repository use dhv's static projection; to execute an agent harness locally
(including real LLMs) use the dhv-ts interpreter. Both read the same BNF specification and
are cross-checked by the conformance suite. Analogy: **dhv is to dhv-ts as GCC is to CPython.**

| | dhv (Rust) | dhv-ts (TypeScript) |
|:---|:---|:---|
| Role | production compiler | reference interpreter + dev runtime + 38-backend emitter |
| Execution | static projection to 38 backends | AST interpretation + multi-target emit |
| Type checking | literal-level rules + symbol-table lint (S/P/G/E; no expression type inference) | structural rules (S2/S4/S6/S7/S8 + G/P/N subset) + the same literal gate (S13–S21, E-1/E-3/E-4/E-5; S1 at runtime only) |
| `native` blocks | generates glue per target language | **executes for real** (in-process TS / Python subprocess) |
| Standard library | std method surface | 10 modules (core/collections/text/math/io/json/time/random/env/iter) |
| Round-trip | watch (source files) | sync fence write-back + watch (`@dhv:hsl-mirror` protocol) |
| Dependencies | Rust toolchain | Bun (zero third-party deps; LLM gateway via z-ai-web-dev-sdk) |

## 📂 Repository layout

```text
HSL/
├── toolchain/     # DHV toolchain (the product)
│   ├── dhv/       #   Rust compiler (PEG grammar hsl.pest, multi-backend transcode)
│   ├── dhv-ts/    #   TypeScript reference interpreter (check / run / emit / targets / sync / watch)
│   ├── examples/  #   nova (research) · dsh (chat) · sentry (incident triage) · zcode (coding agent) · backends-demo
│   ├── hsl-spec/  #   BNF v1.5.0 spec + compliance matrix
│   ├── rubocop.generated.yml  # RuboCop profile shared by emit formatting and matrix checks
│   └── tests/     #   dual-compiler conformance suite (run_conformance.sh)
├── scripts/
│   ├── hq/        #   generated-artifact quality matrix: 38 languages × 2 engine lanes
│   └── quality-gate.sh  # pre-commit (fast) / pre-push (full) gate
├── tests/         # Python matrix tests + ratchet baseline (hq-baseline.json)
├── guide/         # the full HSL guide (4000+ lines, every example verified)
└── ide/           # VSCode extension (highlighting / snippets / theme)
```

## ⚡ Quick start

Dependencies: Rust toolchain (to build dhv) + [Bun](https://bun.sh) (to run dhv-ts; zero
third-party deps). The artifact matrix additionally needs [uv](https://docs.astral.sh/uv/)
(Python 3.12).

```bash
git clone https://github.com/myh2026/harness-specification-language.git
cd harness-specification-language/toolchain

# 1) build the Rust compiler
cd dhv && cargo build --release && cd ..

# 2) static check (both engines agree)
./dhv/target/release/dhv check examples/nova/nova.hsl
bun dhv-ts/src/main.ts check examples/nova/nova.hsl

# 3) run an agent harness for real (scripted mode: deterministic, reproducible)
cp -r examples/dsh/workspace /tmp/dsh-ws
bun dhv-ts/src/main.ts run examples/dsh/dsh.hsl \
  --workspace /tmp/dsh-ws \
  --task "Fix variance() (sample variance, n-1) and implement median(); make stats.test.ts pass." \
  --model scripted \
  --fixture examples/dsh/fixtures/fix-variance.json \
  --out /tmp/dsh-run

# 3b) two more complete harnesses: incident triage (sentry) and a coding agent (zcode)
bun dhv-ts/src/main.ts run examples/sentry/sentry.hsl \
  --workspace /tmp/sentry-ws \
  --task "checkout has been timing out since 02:13 — triage and write a postmortem" \
  --model scripted \
  --fixture examples/sentry/fixtures/triage-demo.json \
  --out /tmp/sentry-run
bun dhv-ts/src/main.ts check examples/zcode/zcode.hsl

# 4) project a real repository (38 backends + manifest + syntax checks)
bun dhv-ts/src/main.ts emit examples/backends-demo/agent.hsl --out /tmp/backends-demo

# 5) dual-compiler conformance (examples + parse/check/errors/modules + value/emit parity)
bash tests/run_conformance.sh
```

No Rust needed for steps 2/3/3b/4 — Bun alone is enough. `bun dhv-ts/src/main.ts targets`
lists all 38 backends (tier / capability / extension).

## 🧪 Tests and quality gates

| Suite | Coverage |
|:---|:---|
| `dhv/tests/conformance.rs` (cargo test) | parse / check / errors (S4·S6·S7·S8·P4·P5·M2) / multi-module linker / value-level range (dhv only) |
| `toolchain/tests/run_conformance.sh` | **dual-compiler parity**: dhv ↔ dhv-ts verdicts compared case by case, incl. value-level and emit-behavior parity |
| `toolchain/tests/test-quality.ts` | **test-code quality gate**: `.only`/`.skip`, empty substring assertions, tautologies, empty catch, silent skips, duplicate cases, assertion-free tests; CI runs it `--strict` |
| `scripts/hq` (Python matrix) | **artifact quality matrix**: 4 corpora × 2 engine lanes × 38 backends, checked by each language's official tooling (see below) |
| `dhv/tests/grammar_probe.rs` | pest grammar probe |

### Artifact matrix (38 languages × 2 lanes)

Each corpus is emitted once per engine; artifacts are then checked by the official tools of
each target language:

```bash
cd scripts
uv run python -m hq                        # 4 corpora × ts/rust lanes × 38 backends
uv run python -m hq --lang python --lang go --verbose   # subset of languages
uv run python -m hq --check rubocop --check ruby-c      # subset of checks
uv run python -m hq --corpus zcode=toolchain/examples/zcode/zcode.hsl  # stress-test the complex corpus
git config hsl.toolsRoot D:/path/to/toolchain-root      # toolchain root (PATH injection)
git config hsl.tools     D:/path/to/jar-phar-root       # HSL_HQ_TOOLS (jar / phar root)
```

- There is exactly one check table ([scripts/hq/table.py](scripts/hq/table.py)); missing
  tools are reported honestly as `missing` and pinned by the ratchet baseline
  [tests/hq-baseline.json](tests/hq-baseline.json) — any new failure is red;
- Emit formatting and matrix checks share the same configuration files (e.g.
  [toolchain/rubocop.generated.yml](toolchain/rubocop.generated.yml),
  [toolchain/swift-format.generated.json](toolchain/swift-format.generated.json); the OCaml
  settings live in [toolchain/ocamlformat.generated](toolchain/ocamlformat.generated), which the
  matrix copies to `.ocamlformat` at the work root — ocamlformat only reads that file name), so
  "emit already formatted" and "check fails" cannot coexist;
- Every check the baseline marks as not installable locally has a lane that covers it
  ([language-containers.yml](.github/workflows/language-containers.yml): on PRs touching the
  generators or the matrix, manually, and weekly; verdicts use `--strict`):

  | Lane | Languages | How |
  |:---|:---|:---|
  | Official image container | crystal / elixir / erlang / haskell / lua / ocaml / perl / ruby / swift | Repo mounted at the same path; the matrix forwards check commands via `--container` (tool discovery inside the container) and puts a PATH shim layer in front so the language's emit-time formatter calls go into the same container; everything runs as `root` inside the container (image default users do not match the runner uid and cannot write the mounted repo), and a final step hands file ownership back |
  | Installed on the runner | d | dmd and dfmt from their own official release assets (dfmt is not bundled with dmd), each SHA256-verified |
  | macOS runner | objectivec | `compile` needs the Foundation SDK |

  Image and tool versions follow the local machine where possible (ruby 3.4.13 /
  elixir 1.20.5 / erlang 27.3.4.21 / perl 5.40.5 / rubocop 1.93.0 / dmd 2.114.0 /
  dfmt 0.13.4); every
  downloaded binary is checked against the release asset's SHA256. This lane needs Docker +
  GitHub Actions and cannot be exercised locally without Docker.

### Commit / push gates

```bash
git config core.hooksPath .githooks   # enable the repository hooks
bash scripts/quality-gate.sh          # fast (default): formatting / lint / unit tests / conformance
bash scripts/quality-gate.sh full     # full: + dhv release build + 38-language dual-lane matrix
```

Fast runs on `pre-commit`, full on `pre-push` (≈1 hour). Regression rule: **every bug fix
lands with a locking test case.**

### Scheduled workflows

Both open a tracking issue on failure and close it when green returns; both are manually
triggerable (Actions → workflow → Run workflow):

- **[Quarter Tests](.github/workflows/quarter-tests.yml) (cron `*/15`)**: builds the real
  toolchain (cargo build --release + dhv binary smoke test) → 4 projects (nova static check /
  dsh scripted end-to-end / sentry three-way regression / backends-demo projection + 38-backend
  verification) + the zcode stress corpus (check and a 38-backend projection assertion).
  **Note**: GitHub throttles scheduled workflows — on repositories without
  pushes they may be delayed or skipped (observed as low as daily), so minute-level detection
  only holds for active repositories;
- **[Scheduled Tests](.github/workflows/scheduled-tests.yml) (daily 20:30 UTC)**: full dhv-ts
  suite + example regressions + IDE validation + cargo test + dual-compiler conformance.

## 📦 Releases (with automated CD)

Prebuilt binaries are published on
[GitHub Releases](https://github.com/myh2026/harness-specification-language/releases)
(Linux x86_64 gnu and aarch64 musl, macOS arm64/x86_64, Windows x86_64), together with the
IDE extension `hsl-ide-<version>.vsix` and `sha256sums.txt`. One-liner installers with sha256
verification live in [scripts/install.sh](scripts/install.sh) and
[scripts/install.ps1](scripts/install.ps1); `HSL_VERSION` / `BIN_DIR` override defaults.

The [auto-release workflow](.github/workflows/auto-release.yml) is unattended: a version
bump on `main` → all CI jobs green → compare `Cargo.toml` version with existing tags →
create and push an annotated tag → the release workflow builds five targets, writes
`sha256sums`, and runs post-release CI. If the tag already exists the step is an idempotent
no-op green. The latest release is always at
[releases/latest](https://github.com/myh2026/harness-specification-language/releases/latest).

## 🛡️ Current versions

**dhv 0.2.73 · dhv-ts 0.2.73 · BNF v1.5.0 · guide v0.2.56 · IDE v0.2.73**

Versions are authoritative in `toolchain/dhv/Cargo.toml` and
`toolchain/dhv-ts/package.json`; see [CHANGELOG.md](CHANGELOG.md).

## 🗺️ Documentation

| Question | Where |
|:---|:---|
| How to write the language (tutorial, verified examples) | [guide/HSL-GUIDE.md](guide/HSL-GUIDE.md) |
| Formal grammar (single source of truth) | [toolchain/hsl-spec/BNF.md](toolchain/hsl-spec/BNF.md) |
| How far each implementation goes | [toolchain/hsl-spec/COMPLIANCE.md](toolchain/hsl-spec/COMPLIANCE.md) |
| Rust compiler internals and roadmap | [toolchain/dhv/README.md](toolchain/dhv/README.md) |
| Interpreter usage / `native` escape hatch / limits | [toolchain/dhv-ts/README.md](toolchain/dhv-ts/README.md) |
| Five complete projects | [toolchain/examples/](toolchain/examples/) (nova · dsh · sentry · zcode · backends-demo) |

## 📄 License

MIT — see [LICENSE](LICENSE) (the toolchain / guide / ide directories carry the same license).
