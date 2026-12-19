# DHV — HSL 编译器（Rust 后端）v0.2.73

> **HSL 是一门为编写 AI Agent harness 而生的编译型语言。你用 HSL 写逻辑，
> DHV 编译器将其转译为一个包含多语言代码、配置、文档的真实工程仓库。**

## 工程结构

```text
dhv/
├── Cargo.toml
├── src/
│   ├── hsl.pest          # P0 — PEG 文法（与 hsl-spec/BNF.md 逐条对应）
│   ├── ast.rs            # P1 — AST 类型定义（全部语法节点 + Span）
│   ├── parser.rs         # P2 — pest Pair 树 → 强类型 AST
│   ├── typecheck.rs      # 严格性 S1/S2/S4/S6/S7/S8/S13-S21 / 引用与调用结构 E-1/E-3/E-4/E-5 / 拓扑 G1、G2、G3、G4、G8 / 投射 P1-P7 校验（字面量级 + 符号表 lint，无表达式类型推导）
│   ├── codegen/
│   │   ├── mod.rs        # CodegenBackend trait + 投射驱动
│   │   ├── rust_backend.rs   # P3 — Rust 后端
│   │   ├── python.rs         # P5 — Python 后端
│   │   ├── typescript.rs     # P7 — TypeScript 后端
│   │   └── static_res.rs     # P4 — YAML / Markdown / JSON 后端（已完整可用）
│   ├── sourcemap.rs      # P6 — @dhv:source-map 围栏 + 实时反编译回写
│   ├── diagnostics.rs    # 诊断系统（S/G/P/N/M/L 系列错误码）
│   ├── lib.rs            # 编译管线编排
│   └── main.rs           # CLI（parse / check / emit / watch）
└── tests/
    └── main.hsl          # 全量语法样例（BNF §7 附录）
```

## 构建

```bash
cargo build --release        # 产出 dhv 二进制
cargo test                   # 单元测试 + 一致性 fixture（parse/check/errors/modules/values）
```

## 使用

```bash
# 解析并输出 AST 摘要
dhv parse tests/main.hsl

# 解析 + 严格性/拓扑/投射校验
dhv check tests/main.hsl

# 生成工程仓库（按 project {} 投射写入物理文件）
dhv emit tests/main.hsl -o generated/
```

## 编译管线

```text
HSL 源码
  │
  ▼
Parser（pest PEG → AST）
  │
  ▼
Type Check（编译期处决：零隐式转换 / 非空默认 / 强制错误处理 / 不可变优先
            + graph 拓扑校验 + project 投射一致性）
  │
  ▼
Multi-Target Codegen（38 后端注册表：本端实际 2 full + 5 logic + 25 contract + 6 raw，见 langs.rs）
  │
  ▼
Physical Writer + SourceMap（每个文件注入 @dhv:source-map 围栏）
  │
  ▼
工程仓库（多语言杂色项目）
```

## 路线图状态

| 阶段 | 状态 |
|:---|:---|
| P0 PEG 文法 | ✅ 完成（hsl.pest，与 BNF.md 对齐） |
| P1 AST 类型定义 | ✅ 完成（ast.rs 全量节点） |
| P2 Parser | ✅ 核心完成（项/类型/模式/表达式/graph/block/native/project/宏） |
| Type Check 严格性 | ✅ S1/S2/S4/S6/S7/S8 + S13 ~ S21 落地（S3 强制错误处理待类型推导；S1 仅判字面量条件）；E-1/E-3/E-4/E-5；G1/G2/G3/G4/G8 + P2/P3/P4 + N-6（#23 空分组拦截）；**无表达式类型推导** —— 类型注解有字面量级闸门（S-21：注解与值的静态形都可判且不相容即报错），方法返回类型 / 泛型 / trait 求解不判 |
| P3 Rust Codegen | ✅ full 级（v0.2.66 图灵语料对拍：rustc 真实编译运行输出一致） |
| P4 YAML/MD/JSON | ✅ 静态资源转译完整可用 |
| P5 Python Codegen | ✅ full 级（v0.2.64 python 产物 ruff 全绿，默认全规则 0.16） |
| P6 双向工程 | 🟡 围栏注入/提取/回写闭环接口就绪；`dhv watch` 轮询 `.hsl` 变化 → check + emit（不反编译回写） |
| P7 TS Codegen | ✅ full 级（org 仓 vendored 同源运行；emit 38 后端注册） |
| P8 跨语言胶水 | ⬜ 计划（edge → FFI/IPC/MCP 适配器） |
| P9 Lint 系统 | 🟡 骨架（诊断框架 + L 系列错误码） |
| P10 宏系统 | 🟡 文法完整，展开器计划中 |
| P11 包宇宙 | ⬜ 计划 |

## 严格性检查 v0.1.1（typecheck.rs）

| 规则 | 实现 |
|:---|:---|
| S1 零隐式转换 | ✅ if/while 条件字面量非 bool → 编译错误 |
| S2 非空默认 | ✅ 裸 `.unwrap()` → Lint 警告 |
| S3 强制错误处理 | ⬜ 需返回类型数据流（P3+） |
| S4 不可变优先 | ✅ 对不可变绑定赋值 → 编译错误 |
| S5 `?` 独占传播 | ✅ 文法层（v1.2-A 已删三元） |
| S6 穷尽 match | ✅ AgentLoop 内禁 `_` 通配 + enum 注册表穷尽性校验 |
| S7 未使用即错误 | ✅ let / import / graph node（`_` 前缀与 glob import 豁免） |
| S8 变量遮蔽 | ✅ 同作用域错误 / 跨作用域警告 |

另修复：project{} 对 graph/struct/enum/import 投射目标的 P3 误报；
native 块按 N1 变量捕获语义标记外层符号使用。

v0.2.73 追加（与 dhv-ts 同码，conformance 对 `errors/` 语料逐条对拍诊断码集合）：
S13 ~ S16 字面量域 / 运算 / 容量（S-17 cast 域折叠以 S-15 码报告）、S18 native 值模型警告、S19 内建方法面、S20 字段存在性
（结构体 / 变体字面量与结构体模式的未知、缺失、重复字段）、S21 注解符合性（字面量级：
let / const / node、函数实参、结构体字段、Ok·Err·Some 载荷、注解绑定的重赋值、return 与
函数尾表达式；只在注解与值的静态形都可判时才判），以及 E-1（定义内重名）/ E-3（未知变体、
未知字段、枚举名作值）/ E-4（实参个数与元数）/ E-5（`break` / `continue` 位置）。
其中 S20 与 E 族此前在 dhv(Rust) 整个缺失。

## 已知限制（pest 实现取舍）

- block 体内插值定界符 `{{` 后直接跟随 `//`（无空格）时会被行注释规则吸收——建议插值后留空格；
- 泛型约束的完整语义求解（trait bound 检查）在 P3+ 落地，当前骨架解析并保留约束 AST。

## License

MIT
