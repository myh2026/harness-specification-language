# AGENTS.md —— 给在本仓库工作的 AI 代理的硬性约定

本文件是本仓库对 AI 代理（含 ZCode / Claude Code / Cursor 等）的**强制工作约定**。
人类贡献者同样适用。

## 1. 提交前必须跑质量门禁（不可跳过）

```bash
bash scripts/quality-gate.sh fast     # 每次 git commit 之前（约 1–2 分钟）
bash scripts/quality-gate.sh full     # 每次 git push 之前（约 20 分钟，含全部测试套件）
```

仓库已配置 `core.hooksPath=.githooks`，`git commit` 会自动执行 fast 门禁（失败即拒绝提交）；
`git push` 会自动执行 full 门禁。**不要用 `--no-verify` 绕过**；如果门禁失败，先修问题。

fast 门禁覆盖：`uv lock --check`、`reuse lint`、`ruff check`（ALL 规则集）、
`ruff format --check`、`mypy --strict`、`pytest`（100% 分支覆盖）、`prettier --check`、
`ESLint`、`test-quality --strict`、`markdownlint-cli2`、`yamllint`、`actionlint`（若安装）、
`cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`。

full 门禁额外覆盖：`cargo test`、`toolchain/tests/run_conformance.sh`（双引擎对拍）、
`toolchain/tests/hsl/run-all.ts`（HSL 严格测试套件）、38 语言生成物矩阵
（`scripts/hq`，`--strict`）。

## 2. 生成物必须过目标语言的官方门禁

HSL 的生成物（`dhv emit`）必须能直接通过目标语言生态的官方工具：
格式化器表在 `toolchain/dhv-ts/src/backends/formatters.tsv`（双引擎共用），
检查口径在 `scripts/hq/table.py`。**不要自写排版 / 解析逻辑**，用现成工具。
新增后端或调整检查时，同时更新矩阵（`python -m hq`）并跑一遍 `full`。

## 3. 禁区

- 不要提交 `.mimosa/`、`.hsl-runs/`、`.venv/`、`node_modules/`、`toolchain/dhv/target/`。
- 不要 push / 改版本号（`version` 变更会触发自动打 tag），除非用户明确要求。
- 不要引入许可证受限的工具做**提交物**；只允许本地验证时使用（例如 CodeQL CLI、
  Semgrep Pro、Sonar 等商业/受限组件）。
- 不要写「等价实现」替代现成工具（例如自己算覆盖率、自己写格式化器）。

## 4. 测试质量

- 每个 `test(...)` 必须有断言；跳过必须打印「跳过：<原因>」（`test-quality --strict` 拦截）。
- 诚实优先：工具缺席就记 `missing`，不要用 `pass` 掩盖（矩阵的棘轮见 `tests/hq-baseline.json`）。
