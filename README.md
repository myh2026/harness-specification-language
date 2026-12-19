<div align="center">

# HSL — Harness Specification Language

**从逻辑到 38 个后端的工程投射 · 为编写 AI Agent harness 而生的编译型语言**

[![License: MIT](https://img.shields.io/badge/License-MIT-informational.svg)](LICENSE)
[![dhv](https://img.shields.io/badge/dhv-v0.2.73-success.svg)](toolchain/dhv/Cargo.toml)
[![dhv-ts](https://img.shields.io/badge/dhv--ts-v0.2.73-success.svg)](toolchain/dhv-ts/package.json)
[![BNF](https://img.shields.io/badge/BNF-v1.5.0-blue.svg)](toolchain/hsl-spec/BNF.md)
[![Backend](https://img.shields.io/badge/backends-38-orange.svg)](toolchain/hsl-spec/BNF.md)
[![CI](https://github.com/myh2026/harness-specification-language/actions/workflows/ci.yml/badge.svg)](https://github.com/myh2026/harness-specification-language/actions/workflows/ci.yml)
[![Scheduled Tests](https://github.com/myh2026/harness-specification-language/actions/workflows/scheduled-tests.yml/badge.svg)](https://github.com/myh2026/harness-specification-language/actions/workflows/scheduled-tests.yml)

**中文** · [English](README.en.md)

</div>

---

> **一句话定位**：你用一套带类型、带拓扑校验的源码描述 Agent 的逻辑与编排，
> DHV 工具链把它投射成一个真实的多语言工程仓库（Python / TypeScript / Rust / Go / … / YAML / Markdown），
> 而不是一个黑盒脚手架。

## ✨ 为什么是 HSL

现有的 Agent 框架回答的是「怎么跑起来」，HSL 回答的是「怎么把一个 Agent 系统描述成可靠的工程」。
它把四件通常散落在框架配置、运行时约定和代码注释里的东西，收进一门编译型语言：

- **编译期铁律，而不是运行时惊喜** —— S1–S8 严格性规则（零隐式转换、不可变优先、穷尽 match、未使用即错误……）
  在 `check` 阶段处决问题，这与把 bug 留到线上第 17 轮循环才爆炸是完全不同的工程体验；
  **边界**：静态检查是字面量级规则 + 符号表 lint + 字面量级注解闸门（S-21：注解与值的静态形
  都可判且不相容即报错 —— `let n: i64 = "text"`、给 `i64` 形参传字面量字符串、`i64` 函数返回字面量
  字符串），两个引擎都**不做表达式类型推导** —— `let n: i64 = 无返回注解的调用()` 仍能通过 check
  （S1 只拦字面量条件，且仅 dhv 端）；
- **编排即拓扑** —— `graph` 里 `node` 是物理依赖、`edge` 是带守卫的消息通道，编译器做 G1–G4、G8 拓扑校验
  （无条件环、端点已声明、孤岛节点、重复边；G5 未实现，G6 是运行期边事件观测）。被校验的是拓扑声明
  自身的形状；`loop` 体是普通命令式代码，`edge` 在执行时不传递控制流或数据，循环体与边的对应关系不在校验范围内；
- **产出是工程，不是黑盒** —— `project {}` 把同一份逻辑投射到 38 个后端
  （32 编程语言 + 6 静态格式）的真实源文件，生成物带 `@dhv:source-map` 围栏、可 `sync` 回写，
  人可以继续在生成代码上工作。**能力分级**：函数体真实翻译（full）3 门 —— Python / TypeScript / JavaScript；
  语句子集（logic）3 门 —— Rust / Go / C++；其余 32 门只产出类型契约（签名 + 抛「未翻译」的桩；
  声明形态由契约层按语言逐门移植），`bun dhv-ts/src/main.ts targets` 逐门列出；
- **一源两引擎，结论互证** —— dhv（Rust 编译器）与 dhv-ts（参考解释器）对同一份语言规范做两套独立实现，
  一致性回归逐用例对拍两端的「通过/失败」结论，语言语义的模糊地带无处藏身。

## 👀 语言速览

节选自 [examples/nova](toolchain/examples/nova/README.md)（多 Agent 深度研究系统，2,000+ 行真实源码，有删减）：

```hsl
// ── 编排层：graph 是一等公民 —— node 是物理依赖，edge 是带守卫的消息通道 ──
graph Nova(question: String) -> Result<ResearchState, NovaError> {
    node brain: DeepSeekClient     = DeepSeekClient::new();
    node gate:  SafetyPolicy       = SafetyPolicy::default();
    node mut dispatcher: Vec<Task> = Vec::new();

    edge brain      -> dispatcher on NovaEdge::TaskReady;
    edge dispatcher -> gate       on NovaEdge::FindingReady;
    edge gate       -> brain      on NovaEdge::VerdictReady with backpressure = true;

    loop {                                          // AgentLoop（G1 拓扑校验）
        let planned = Planner::run(state.clone())?; // `?` 传播 + From 自动转换
        let next = state.clone().next_ready();
        match next {                                // S6：穷尽 match
            Some(task) => dispatcher.push(task),
            None       => break,
        }
    }
}

// ── 投射层：同一份逻辑，声明式铺进真实工程的多语言文件 ──
project {
    Nova -> "src/main.rs" : rust,
    rules {                                   // BNF v1.5 规则组：{name} 占位符
        struct -> "src/types/{name}.rs"  : rust,
        fn     -> "src/logic/{name}.rs"  : rust,
        block  -> "config/{name}.yml"    : yaml,
    }
}
```

## 🏗️ 架构总览

```mermaid
%%{init: {
  "theme": "base",
  "themeVariables": {
    "primaryColor": "#EFF6FF",
    "primaryBorderColor": "#3B82F6",
    "primaryTextColor": "#1E293B",
    "lineColor": "#94A3B8",
    "fontSize": "14px",
    "fontFamily": "-apple-system, BlinkMacSystemFont, PingFang SC, 'Noto Sans SC', SimHei, sans-serif"
  },
  "flowchart": { "curve": "basis", "padding": 32, "nodeSpacing": 70, "rankSpacing": 70, "htmlLabels": false }
}}%%
flowchart TB
    SRC["📝 HSL 源码工程<br>.hsl 多模块 · graph 编排<br>project 投射声明"]

    subgraph SPEC["📚 语言规范 · 单一事实来源"]
        BNF["BNF v1.5.0 文法<br>COMPLIANCE 合规矩阵"]
    end

    subgraph TC["⚙️ DHV 工具链 · 一源两引擎"]
        direction LR
        subgraph DHV["🦀 dhv · Rust 编译器"]
            direction TB
            D1["pest PEG 文法"] --> D2["Parser → AST"]
            D2 --> D3["TypeCheck<br>S 严格性 · G 拓扑 · P 投射"]
            D3 --> D4["Codegen · 38 后端注册表"]
            D4 --> D5["Physical Writer<br>@dhv:source-map 围栏"]
        end
        subgraph TS["🟣 dhv-ts · 参考解释器"]
            direction TB
            T1["lexer 词法 + 宏展开"] --> T2["Parser → AST"]
            T2 --> T3["Checker · S/G/P/N 铁律"]
            T2 --> T4["Interpreter · 树遍历执行"]
            T4 --> T5["$host 宿主 API<br>LLM · fs 沙箱 · 事件总线"]
        end
    end

    CONF["🔬 双编译器一致性回归<br>39 组用例逐项对拍"]

    subgraph OUT["📦 产物与运行"]
        direction LR
        REPO["📁 多语言工程仓库<br>32 编程语言 + 6 静态格式<br>真实代码 + manifest"]
        RUN["🤖 Agent harness 运行时<br>nova · dsh · sentry · zcode<br>剧本模式 / 真实 LLM"]
        SYNC["🔄 sync · watch 双向工程<br>围栏镜像回写 .hsl"]
    end

    GUIDE["📘 语言完全指南"]
    IDE["🧩 VSCode 扩展"]

    GUIDE -.-> SRC
    IDE -.-> SRC
    SRC --> DHV
    SRC --> TS
    BNF -.规范约束.-> TC
    DHV --> REPO
    TS --> REPO
    TS --> RUN
    REPO <-.-> SYNC
    TC --- CONF

    classDef src fill:#EFF6FF,stroke:#3B82F6,stroke-width:2px,color:#1E293B
    classDef spec fill:#FFF7ED,stroke:#F59E0B,stroke-width:2px,color:#1E293B
    classDef rustNode fill:#F0FDF4,stroke:#10B981,stroke-width:1.5px,color:#1E293B
    classDef tsNode fill:#F5F3FF,stroke:#8B5CF6,stroke-width:1.5px,color:#1E293B
    classDef confNode fill:#FEF3C7,stroke:#D97706,stroke-width:1.5px,color:#1E293B
    classDef outNode fill:#F1F5F9,stroke:#64748B,stroke-width:1.5px,color:#1E293B
    classDef quiet fill:#F8FAFC,stroke:#CBD5E1,stroke-width:1px,color:#475569

    class SRC src
    class BNF spec
    class D1,D2,D3,D4,D5 rustNode
    class T1,T2,T3,T4,T5 tsNode
    class CONF confNode
    class REPO,RUN,SYNC outNode
    class GUIDE,IDE quiet

    style SPEC fill:#FFFBEB,stroke:#F59E0B,stroke-width:1.5px
    style TC fill:#FFFFFF,stroke:#94A3B8,stroke-width:1.5px
    style DHV fill:#ECFDF5,stroke:#10B981,stroke-width:1.5px
    style TS fill:#FAF5FF,stroke:#8B5CF6,stroke-width:1.5px
    style OUT fill:#F8FAFC,stroke:#64748B,stroke-width:1.5px
```

怎么读这张图：**绿色管线管「产物」，紫色管线管「现在就能跑」**。要跨语言工程仓库，走 dhv 静态投射；
要在本机直接执行 Agent harness（含接真实 LLM），走 dhv-ts 解释执行；两者读同一份 BNF 规范，
由一致性回归保证结论互证。类比：**dhv 之于 dhv-ts，如同 GCC 之于 CPython**。

| | dhv（Rust） | dhv-ts（TypeScript） |
|:---|:---|:---|
| 定位 | 生产编译器 | 参考解释器 + 开发运行时 + 38 后端投射器 |
| 执行方式 | 静态投射到 38 后端 | 逐 AST 解释执行 + emit 多目标生成 |
| 类型检查 | 字面量级规则 + 符号表 lint（S/P/G/E 规则；S1 字面量条件；无表达式类型推导） | 结构级铁律（S2/S4/S6/S7/S8 + G/P/N 子集）+ 与 dhv 同码的字面量级闸门（S13~S21、E-1/E-3/E-4/E-5；S1 仅运行期；无表达式类型推导） |
| `native` 块 | 按目标语言生成胶水 | **运行期真实执行**（TypeScript 进程内 / Python 子进程） |
| 标准库 | std 方法面 | 10 模块（core/collections/text/math/io/json/time/random/env/iter） |
| 双向工程 | watch（源文件） | sync 围栏回写 + watch（`@dhv:hsl-mirror` 三标记协议） |
| 依赖 | Rust 工具链 | Bun（零第三方依赖；LLM 网关经 z-ai-web-dev-sdk） |

## 📂 目录结构

```text
HSL/
├── toolchain/     # DHV 工具链（主产品）
│   ├── dhv/       #   Rust 编译器（PEG 文法 hsl.pest，多后端转译）
│   ├── dhv-ts/    #   TypeScript 参考解释器（check / run / emit / targets / sync / watch）
│   ├── examples/  #   内置示例：nova（研究型）、dsh（对话型）、sentry（事故分诊）、zcode（编码型）、backends-demo（38 后端投射）
│   ├── hsl-spec/  #   BNF v1.5.0 语言规范 + 合规矩阵
│   ├── rubocop.generated.yml  # 生成物 RuboCop 口径（emit 格式化与矩阵检查共用）
│   └── tests/     #   双编译器一致性回归套件（run_conformance.sh）
├── scripts/
│   ├── hq/        #   38 语言 × 双引擎车道的生成物质量矩阵（uv run python -m hq）
│   └── quality-gate.sh  # 提交前 / 推送前的门禁（快 / 全两档）
├── tests/         # Python 矩阵的测试与棘轮基线（hq-baseline.json）
├── guide/         # HSL 语言完全指南（4000+ 行，全部示例经实测）
└── ide/           # VSCode 扩展（语法高亮 / 片段 / 主题）
```

## ⚡ 快速开始

依赖：Rust 工具链（构建 dhv 用）+ [Bun](https://bun.sh)（运行 dhv-ts 用，零第三方依赖）；
跑生成物质量矩阵另需 [uv](https://docs.astral.sh/uv/)（Python 3.12）。

```bash
# 0) 克隆
git clone https://github.com/myh2026/harness-specification-language.git
cd harness-specification-language/toolchain

# 1) 构建 Rust 编译器
cd dhv && cargo build --release && cd ..

# 2) 静态校验示例（dhv 与 dhv-ts 双端一致）
./dhv/target/release/dhv check examples/nova/nova.hsl
bun dhv-ts/src/main.ts check examples/nova/nova.hsl

# 3) 真实运行一个 Agent harness（scripted 剧本模式，确定性、可复现）
cp -r examples/dsh/workspace /tmp/dsh-ws
bun dhv-ts/src/main.ts run examples/dsh/dsh.hsl \
  --workspace /tmp/dsh-ws \
  --task "stats.ts 中 variance() 的分母用错了（应为样本方差 n-1），且 median() 尚未实现。请修复并让 stats.test.ts 全部通过。" \
  --model scripted \
  --fixture examples/dsh/fixtures/fix-variance.json \
  --out /tmp/dsh-run

# 3b) 另外两个完整 harness：事故分诊（sentry）与编码型 Agent（zcode）
cp -r examples/sentry/workspace /tmp/sentry-ws
bun dhv-ts/src/main.ts run examples/sentry/sentry.hsl \
  --workspace /tmp/sentry-ws \
  --task "checkout 支付链路自 02:13 起大面积超时，请分诊并给出复盘报告" \
  --model scripted \
  --fixture examples/sentry/fixtures/triage-demo.json \
  --out /tmp/sentry-run
bun dhv-ts/src/main.ts check examples/zcode/zcode.hsl

# 4) 投射出真实工程（38 后端 + manifest + 语法校验）
bun dhv-ts/src/main.ts emit examples/backends-demo/agent.hsl --out /tmp/backends-demo

# 5) 双编译器一致性回归（示例 + parse/check/errors/modules 矩阵 + 值级/emit 对拍）
bash tests/run_conformance.sh
```

只想看产物、不想装 Rust？第 2/3/3b/4 步仅用 Bun 即可完成；`bun dhv-ts/src/main.ts targets`
可列出全部 38 个后端（tier / 能力级 / 扩展名）。

### 🧩 HSL IDE（v0.2.0 全链路）—— 装扩展即得完整工具链

不想碰终端？**[GitHub Release](https://github.com/myh2026/harness-specification-language/releases/latest)
附带 `hsl-ide-<版本>.vsix`**（内置捆绑 dhv-ts 解释器，223KB）：

```bash
code --install-extension hsl-ide-0.2.0.vsix   # 唯一前置：bun（https://bun.sh）
```

装完打开任意 `.hsl` 文件：语法高亮 / 片段 / **保存自动 check（错误进问题面板）** /
`HSL: Run`（模型·任务·剧本交互 + verdict 摘要 + report.md 一键打开）/
`HSL: Emit`（38 后端 QuickPick → 产物揭示）。详见 [ide/README.md](ide/README.md)。

## 🌟 新语法（BNF v1.5）：投射规则组 `rules {}`

不再逐项手写 `A -> path : lang` 映射 —— 按项类型批量投射，显式映射优先（R1 遮蔽原则）：

```hsl
project {
    Nova -> "src/main.rs" : rust,          // 显式映射（优先于规则）

    rules {                                 // v1.5 规则组：{name} 占位符
        struct -> "src/types/{name}.rs"  : rust,
        enum   -> "src/types/{name}.rs"  : rust,
        fn     -> "src/logic/{name}.rs"  : rust,
        graph  -> "src/graphs/{name}.rs" : rust,
        block  -> "config/{name}.yml"    : yaml,
    }
}
```

规则声明校验：占位符白名单（R2）· 类型唯一（R3）· 类型注册（R4）；
展开池覆盖依赖模块导出项（R5）；展开项与显式项同等参与 P2/P4 校验（R6）。详见 [BNF §3.4](toolchain/hsl-spec/BNF.md)。

## 🧪 测试与质量门禁

| 套件 | 覆盖 |
|:---|:---|
| `dhv/tests/conformance.rs`（cargo test） | parse / check / errors（S4·S6·S7·S8·P4·P5·M2）/ 多模块 linker / 值语境 range（dhv 独有） |
| `toolchain/tests/run_conformance.sh` | **双编译器一致性**：dhv ↔ dhv-ts「通过/失败」结论逐一对照，含值级与 emit 行为级对拍 |
| `toolchain/tests/test-quality.ts` | **测试代码质量门禁**：`.only`/`.skip`、空串包含、恒真断言、空 catch、静默跳过、重复用例、无断言用例；CI 以 `--strict` 运行 |
| `scripts/hq`（Python 矩阵） | **生成物质量矩阵**：4 份语料 × 双引擎车道 × 38 后端的全部生成物，用各语言官方工具做语法 / 编译 / lint / 格式化检查（见下） |
| `dhv/tests/grammar_probe.rs` | pest 文法探针（raw string） |

### 生成物质量矩阵（38 语言 × 双车道）

同一份 HSL 语料，两个引擎各 emit 一次，产物交给各语言**官方工具**做原生检查：

```bash
cd scripts
uv run python -m hq                       # 默认 4 份语料 × ts/rust 双车道 × 38 后端
uv run python -m hq --lang python --lang go --verbose   # 只跑部分语言
uv run python -m hq --check rubocop --check ruby-c      # 只跑指定检查
uv run python -m hq --corpus zcode=toolchain/examples/zcode/zcode.hsl  # 复杂语料单独压测
git config hsl.toolsRoot D:/path/to/toolchain-root      # 工具链根（自动并入 PATH）
git config hsl.tools     D:/path/to/jar-phar-root       # HSL_HQ_TOOLS（jar / phar 所在根）
```

- 检查表只有一份（[scripts/hq/table.py](scripts/hq/table.py)）；工具缺席如实记为 `missing`，
  由棘轮基线 [tests/hq-baseline.json](tests/hq-baseline.json) 记录，新失败一律红灯；
- 生成物的格式化口径与检查口径共用同一份配置（如 [toolchain/rubocop.generated.yml](toolchain/rubocop.generated.yml)、
  [toolchain/swift-format.generated.json](toolchain/swift-format.generated.json)；ocaml 的口径在
  [toolchain/ocamlformat.generated](toolchain/ocamlformat.generated)，矩阵把它复制成工作根的
  `.ocamlformat` —— ocamlformat 只从该文件名读配置），避免「emit 已格式化」与「检查不过」并存；
- 基线里本机装不上的每一项检查都有车道覆盖（[language-containers.yml](.github/workflows/language-containers.yml)，
  动到生成器 / 矩阵的 PR、手动、每周一各跑一次，判定用 `--strict`）：

  | 车道 | 语言 | 做法 |
  |:---|:---|:---|
  | 官方镜像容器 | crystal / elixir / erlang / haskell / lua / ocaml / perl / ruby / swift | 仓库以同一路径挂载；矩阵经 `--container` 把检查命令送进容器（工具定位也在容器内），并生成一层 PATH 垫片把 emit 时该语言的格式化调用送进同一个容器。容器内一律以 `root` 执行（镜像默认用户与 runner uid 不一致，写不进挂载目录），收尾步骤归还文件属主 |
  | runner 直装 | d | dmd 与 dfmt 分别取官方发布资产（dfmt 不在 dmd 发行包里），逐个校验 SHA256 后装到 runner |
  | macOS runner | objectivec | `compile` 需要 Foundation SDK |

  镜像与工具版本尽量对齐本机（ruby 3.4.13 / elixir 1.20.5 / erlang 27.3.4.21 / perl 5.40.5 /
  rubocop 1.93.0 / dmd 2.114.0 / dfmt 0.13.4），下载的二进制逐个核对发布资产的 SHA256。该车道
  需要 Docker 与 GitHub Actions，本地无 Docker 时无法实跑。

### 提交前 / 推送前门禁

```bash
git config core.hooksPath .githooks   # 启用仓库自带钩子
bash scripts/quality-gate.sh          # 快档（= fast）：格式化 / lint / 单测 / 一致性回归
bash scripts/quality-gate.sh full     # 全档：另含 dhv release 构建 + 38 语言双车道矩阵
```

快档挂在 `pre-commit`，全档挂在 `pre-push`（约 1 小时）；`HSL_PRECOMMIT_FULL=1 git commit`
可在本地跑全量。回归原则：**修复一个 bug，就锁定一个用例。**

### 定时工作流

两条节奏，均失败自动开 Issue 跟踪、恢复全绿自动评论并关闭，均可手动触发
（Actions → 对应工作流 → Run workflow）：

- **[Quarter Tests](.github/workflows/quarter-tests.yml)（cron `*/15`）**：实装工具链
  （cargo build --release + dhv 二进制冒烟）→ 4 个项目（nova 静态检查 / dsh 剧本端到端 /
  sentry 三关回归 / backends-demo 投射 + 38 后端全测）+ zcode 复杂语料（check 与 38 后端投射断言）。
  **注意**：GitHub 对定时任务有节流 —— 仓库长期无推送时会延迟甚至跳过（实测可低至每日一次），
  分钟级发现只对活跃仓库成立；
- **[Scheduled Tests](.github/workflows/scheduled-tests.yml)（每日 UTC 20:30 / 北京 04:30）**：
  dhv-ts 全量套件 + 示例回归 + IDE 校验 + cargo test + 双编译器一致性。

> 失败跟踪：两个工作流各用独立标签（`quarter-tests-failure` / `scheduled-test-failure`），
> 恢复全绿只关闭自己开的跟踪 Issue；Quarter Tests 的跟踪 Issue 原地更新，只在失败矩阵变化时追加评论。

## 📦 版本化发布（含 CD 自动发布链）

预编译二进制随 [GitHub Releases](https://github.com/myh2026/harness-specification-language/releases) 分发：

| 平台 | 架构 | 产物（`{VER}` 为版本号） |
|:---|:---|:---|
| Linux | x86_64 (gnu) | `dhv-v{VER}-x86_64-unknown-linux-gnu.tar.gz` |
| Linux | aarch64 (musl，静态链接) | `dhv-v{VER}-aarch64-unknown-linux-musl.tar.gz` |
| macOS | arm64 (Apple Silicon) | `dhv-v{VER}-aarch64-apple-darwin.tar.gz` |
| macOS | x86_64 (Intel) | `dhv-v{VER}-x86_64-apple-darwin.tar.gz` |
| Windows | x86_64 (MSVC) | `dhv-v{VER}-windows-x86_64.zip` |

同一个 Release 还挂出 IDE 扩展 `hsl-ide-{版本}.vsix` 与全量校验和 `sha256sums.txt`。

**一键安装**（自动识别平台、下载对应产物、sha256 校验、安装并自检）：

```bash
# macOS / Linux（默认装到 ~/.local/bin）
curl -fsSL https://raw.githubusercontent.com/myh2026/harness-specification-language/main/scripts/install.sh | bash
```

```powershell
# Windows x86_64（默认装到 %USERPROFILE%\bin）
irm https://raw.githubusercontent.com/myh2026/harness-specification-language/main/scripts/install.ps1 | iex
```

安装脚本支持 `HSL_VERSION` / `BIN_DIR`（或 Windows 的 `$env:HSL_VERSION` / `$env:HSL_BIN_DIR`）覆盖默认值，见 [scripts/install.sh](scripts/install.sh) 与 [scripts/install.ps1](scripts/install.ps1)。

**CD 自动发布链**（[auto-release.yml](.github/workflows/auto-release.yml)，无人值守）：

```text
main 合并（版本号变更）→ CI 全绿（含 version-sync 守卫）
  → Auto Release 比对 Cargo.toml 版本 vs 已有 tag
  → v{VER} 不存在 → 自动打 annotated tag 并 push
  → Release 工作流：五个目标构建 + sha256sums + Post-release CI
```

- tag 已存在时幂等跳过（no-op 绿灯），可手动 `workflow_dispatch` 补发；
- 发布物料一律机械生成：release notes 取自 CHANGELOG（状态机提取）、校验和工作流产出——发布本身没有任何手写步骤；
- 最新版入口：[releases/latest](https://github.com/myh2026/harness-specification-language/releases/latest)。

## 🛡️ 当前版本

**dhv 0.2.73 · dhv-ts 0.2.73 · BNF v1.5.0 · 指南 v0.2.56 · IDE v0.2.73**

- 版本号以 `toolchain/dhv/Cargo.toml` 与 `toolchain/dhv-ts/package.json` 为准，随每次功能/修复递增；
- 详见 [CHANGELOG.md](CHANGELOG.md)。

## 🗺️ 文档导航

| 想了解… | 去这里 |
|:---|:---|
| 语言怎么写（教程级，示例全部实测） | [guide/HSL-GUIDE.md](guide/HSL-GUIDE.md) |
| 语法的正式定义（唯一权威源） | [toolchain/hsl-spec/BNF.md](toolchain/hsl-spec/BNF.md) |
| 同一份 BNF 的 guide 镜像（CI 守卫自动防漂移） | [guide/BNF-v1.5.0.md](guide/BNF-v1.5.0.md) |
| 两套实现各自覆盖到什么程度 | [toolchain/hsl-spec/COMPLIANCE.md](toolchain/hsl-spec/COMPLIANCE.md) |
| Rust 编译器内部结构与路线图 | [toolchain/dhv/README.md](toolchain/dhv/README.md) |
| 解释器运行方式 / native 逃生舱 / 已知限制 | [toolchain/dhv-ts/README.md](toolchain/dhv-ts/README.md) |
| 五个可直接跑 / 可直接读的完整项目 | [toolchain/examples/](toolchain/examples/)（nova · dsh · sentry · zcode · backends-demo） |
| 每个 HSL 文件怎么变成多语言仓库 | [toolchain/examples/backends-demo/agent.hsl](toolchain/examples/backends-demo/agent.hsl) |

## 📄 许可证

MIT — 见 [LICENSE](LICENSE)（toolchain / guide / ide 各目录亦持有同许可副本）。
