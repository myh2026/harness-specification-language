# zcode — 编码型 Agent harness（HSL 规格）

按开源编码 Agent [zai-org/ZCode](https://github.com/zai-org/ZCode)（Z.ai 的 coding agent
harness）的公开形态复现的核心循环，与 [dsh](../dsh/README.md)（DeepSeek Harness 形态）、
[sentry](../sentry/README.md)（事故分诊型）并列：

**planner → sandbox → verifier** 的条件环，工具调用是结构化枚举（读 / 写 / 改 / 执行），
预算（回合 / bash 次数）逐轮结算。这是核心 harness 的规格复现，不是对上游实现的逐行移植。

`zcode.hsl` 是单文件规格，同时承担两个角色：

1. **可运行的 harness 逻辑** —— 用 `dhv-ts` 直接 `check` / `run`；
2. **38 后端投射压测语料** —— `project {}` 把同一份逻辑铺进 32 个编程语言 + 6 个静态格式，
   生成物交给各语言官方工具做原生检查（见下）。

## 结构

| 构造 | 内容 |
|:---|:---|
| 类型 | `Prompt` / `ToolResult` / `Sandbox` / `SessionStats` |
| 和类型 | `ToolCall`（Read/Write/Edit/Bash）、`Action`（Tool/Done/Plan）、`ZcodeError` |
| trait / impl | `Executor` 契约 + `Sandbox` 的固有方法 + `impl Executor for Sandbox` |
| 纯函数 | `parse_action`（协议解析）、`clamp_turns`（预算钳制）、`summarize`（汇总） |
| 编排 | `graph Zcode`：3 个 node + 3 条带 guard 的条件边 + `loop` + 穷尽 `match` |
| 静态资源 | yaml / json / toml / ini / xml / markdown 各一份合法内容 |

## 用法

```bash
cd toolchain

# 双引擎静态检查（结论必须一致）
./dhv/target/release/dhv check examples/zcode/zcode.hsl
bun dhv-ts/src/main.ts check examples/zcode/zcode.hsl

# 投射到多语言工程（32 编程语言 + 6 静态格式）
bun dhv-ts/src/main.ts emit examples/zcode/zcode.hsl --out /tmp/zcode-out

# 生成物质量矩阵（38 语言 × ts / rust 双车道）
cd ../scripts
uv run python -m hq --corpus zcode=../toolchain/examples/zcode/zcode.hsl --verbose
```

## 已知限制（压测结论）

本语料比 backends-demo 更复杂（跨类型引用、`impl Trait for Type`、带负载枚举、
`vec![String…]`、字符串相等分支），因此能把生成器的边界推到更远：

- **TS 引擎（dhv-ts）**：38 个后端全部通过各语言官方工具的原生检查；缺席的 9 条
  （swift / luacheck / fourmolu / ghc / ocamlformat / crystal / dfmt）是本机没装工具，
  与 `tests/hq-baseline.json` 的棘轮记录一致；Objective-C 的 `Foundation` 需要 macOS SDK，
  基线里记为已知失败；
- **Rust 引擎（dhv）**：契约层语言（ruby / elixir / erlang / java / csharp / kotlin /
  swift / scala / …）通过；**旧逻辑后端（python / typescript / rust / go）仍是既有实现
  的短板** —— 已确认的形态包括：Python 的 `Protocol` 导入与枚举变体撞名、`Ok(...)`
  未解包；TypeScript 的 `vec![String::from(…)]` 丢构造调用、未用导入；Go 的形参带
  冒号类型；Rust 的 `String::from` 比较（clippy cmp_owned）。这些是后续把旧后端
  迁入契约层 / 重写翻译器的清单，不影响本语料在 TS 引擎上的全绿结论。
