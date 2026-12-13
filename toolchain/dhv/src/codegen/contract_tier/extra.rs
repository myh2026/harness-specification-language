// ============================================================================
// dhv/src/codegen/contract_tier/extra.rs — 契约层 · 补充组
// ----------------------------------------------------------------------------
// Scala / Swift / Elixir。
// 与 script / shell / typed / ml 四组同构（emit_item 返回 Emitted）；单独成组是
// 为了文件级并行维护。每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐
// （structDecl / enumDecl / traitDecl / implDecl / fnDecl / constDecl /
// typealiasDecl / graphDecl + emitFile 的文件级前导与收尾）。
//
// 契约层语义（registry.ts）：类型 / 签名真实翻译，函数体一律是 Cx::unimpl 的
// 「未翻译」标记 —— 不翻译语句，HSL 逻辑只活在 @dhv:source-map 围栏的源镜像里。
//
// 文件级前导 / 收尾（Emitted 的 preamble / postscript，围栏之外）：
//   scala   import scala.collection.immutable.* / import scala.util.*（decls.ts
//           fileHeader 的同两行；scala 的顶层定义靠这两行拿到 Map / Either …）
//   swift   import Foundation
//   elixir  `defmodule <模块> do … end`（Elixir 的所有代码都必须位于模块内：
//           dhv-ts 的 contract 产物把 def / defstruct 直接写在文件顶层，elixirc
//           实测语法错误。模块名 = 项的 PascalCase（无名字的项取文件主干），成员
//           缩进 2 空格）
//
// 与 dhv-ts 的差异（都是「TS 产物在目标语言里不合法 / 过不了官方编译器」的实测修正）：
//   · elixir 的 def 形参不带类型（`def f(x: integer)` 不是 Elixir 语法）；类型只在
//     trait 契约注释里如实列出，与 dhv-ts 的 traitDecl default 分支同文案；
//   · elixir 的 enum defstruct 载荷字段写成原子（dhv-ts 写成裸变量名 —— 编译期
//     undefined variable，`[:kind, name, args]` 不是合法的 defstruct）；
//   · scala 的关键字标识符用反引号转义（HSL 方法 `new` → ``def `new`(…)``，scalac
//     才不会把 `new` 当构造器关键字）。
// ============================================================================

use super::{camel, capitalize, pattern_name, snake_lower, snake_upper, Cx, Emitted, FnLike};
use crate::ast::{
    ConstDef, EnumDef, Expr, ExprKind, FnDef, GraphDef, GraphStmt, ImplDef, ImplItem, Item,
    LiteralKind, Param, ParamKind, Stmt, StructDef, StructKind, TraitDef, TraitItem, Type,
    TypeAliasDef, VariantDef,
};

/// 本组已移植的语言（空 = 全部回落旧模板）
pub(super) const LANGS: &[&str] = &["scala", "swift", "elixir"];

/// 投射一个逻辑项：围栏外的文件级前导 / 收尾 + 围栏内的声明正文
pub(super) fn emit_item(cx: &Cx, item: &Item) -> Result<Emitted, String> {
    // export 只影响模块导出语义：声明本体与未导出项一致（与 dhv-ts 的解包规则同）
    let item = match item {
        Item::Export(exported) => &exported.item,
        other => other,
    };
    let body = match item {
        Item::Struct(d) => struct_decl(cx, d),
        Item::Enum(d) => enum_decl(cx, d),
        Item::Trait(d) => trait_decl(cx, d),
        Item::Impl(d) => impl_decl(cx, d),
        Item::Fn(d) => fn_decl(cx, d),
        Item::Const(d) => const_decl(cx, d),
        Item::TypeAlias(d) => type_alias_decl(cx, d),
        Item::Graph(d) => graph_decl(cx, d),
        // 与 dhv-ts emitItem 的 default 分支同文案（import 无名字、macro_rules /
        // macro_call 无跨语言对应物 —— 如实标注不投射）
        other => vec![cx.cline(&format!(
            "(dhv: {} {} 不投射为代码)",
            kind_name(other),
            other.name().map(|n| n.name.as_str()).unwrap_or("?")
        ))],
    };
    Ok(Emitted {
        preamble: preamble(cx, item),
        body: body.join("\n"),
        postscript: postscript(cx),
    })
}

/// 与 dhv-ts ProjectedItem.kind 同名的项类别（默认分支的注释用）
fn kind_name(item: &Item) -> &'static str {
    match item {
        Item::Struct(_) => "struct",
        Item::Enum(_) => "enum",
        Item::Trait(_) => "trait",
        Item::Impl(_) => "impl",
        Item::Fn(_) => "fn",
        Item::Const(_) => "const",
        Item::TypeAlias(_) => "typealias",
        Item::Graph(_) => "graph",
        Item::StaticResource(_) => "block",
        Item::Import(_) => "import",
        Item::Export(_) => "export",
        Item::MacroRules(_) => "macro_rules",
        Item::MacroCall { .. } => "macro_call",
    }
}

// ---------------------------------------------------------------------------
// 文件级前导 / 收尾（围栏之外）
// ---------------------------------------------------------------------------

fn preamble(cx: &Cx, item: &Item) -> String {
    match cx.id() {
        // scala 3 的顶层定义：Map / List / Either 等来自下面两行通配导入（与
        // decls.ts fileHeader 的 scala 分支逐字一致）
        "scala" => String::from("import scala.collection.immutable.*\nimport scala.util.*\n\n"),
        "swift" => String::from("import Foundation\n\n"),
        "elixir" => format!("defmodule {} do\n\n", elixir_module_name(cx, item)),
        _ => String::new(),
    }
}

fn postscript(cx: &Cx) -> String {
    // Elixir 的模块包装在 preamble 打开，收尾在这里闭合
    if cx.id() == "elixir" {
        String::from("end\n")
    } else {
        String::new()
    }
}

/// Elixir 模块名：项的 PascalCase；无名字的项（impl / import …）取文件主干。
/// `MAX_RETRIES` 这类全大写常量先转 snake 再转 Pascal（`MaxRetries`）。
/// 目标语言的 alias 必须以大写字母开头 —— 非法字符剥掉，数字开头补 `Hsl` 前缀。
fn elixir_module_name(cx: &Cx, item: &Item) -> String {
    let base = item
        .name()
        .map(|name| name.name.clone())
        .unwrap_or_else(|| cx.stem.clone());
    let pascal = if base.chars().any(|ch| ch.is_ascii_lowercase()) {
        capitalize(&camel(&base))
    } else {
        capitalize(&camel(&snake_lower(&base)))
    };
    let cleaned: String = pascal
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    let mut chars = cleaned.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => cleaned,
        Some(first) if first.is_ascii_lowercase() => {
            format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
        }
        Some(_) => format!("Hsl{cleaned}"),
        None => String::from("Hsl"),
    }
}

// ---------------------------------------------------------------------------
// 共享小工具
// ---------------------------------------------------------------------------

/// struct / variant 的字段表：具名字段用原名，元组字段合成 f0/f1…
fn struct_fields(kind: &StructKind) -> Vec<(String, &Type)> {
    match kind {
        StructKind::Named(fields) | StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                (
                    field
                        .name
                        .as_ref()
                        .map(|n| n.name.clone())
                        .unwrap_or_else(|| format!("f{index}")),
                    &field.ty,
                )
            })
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

fn variant_fields(variant: &VariantDef) -> Vec<(String, &Type)> {
    struct_fields(&variant.fields)
}

fn is_self(param: &Param) -> bool {
    matches!(param.kind, ParamKind::Self_(_))
}

fn param_name(param: &Param) -> String {
    match &param.kind {
        ParamKind::Pattern(pat) => pattern_name(pat).unwrap_or_else(|| "arg".into()),
        ParamKind::Self_(_) => "self".into(),
    }
}

/// 一个可投射函数（自由函数 / trait 方法 / impl 方法）的签名面
struct MethodSig {
    /// 围栏块名与桩体消息用的原名（decls.ts 的 fenceName 同规则）
    name: String,
    /// `x: T, y: U`（Cx::params 的共享实现）
    typed: String,
    /// 形参名（Elixir 的 def 不带类型）
    raw: Vec<String>,
    ret: Option<String>,
    is_async: bool,
}

fn method_sig(cx: &Cx, f: &impl FnLike) -> MethodSig {
    MethodSig {
        name: f.name().name.clone(),
        typed: cx.params(f),
        raw: f
            .params()
            .iter()
            .filter(|param| !is_self(param))
            .map(param_name)
            .collect(),
        ret: f.ret().map(|ty| cx.ty(ty)),
        is_async: f.is_async(),
    }
}

/// trait 方法表（签名与默认实现同形 —— 契约层只打印签名）
fn trait_methods(cx: &Cx, d: &TraitDef) -> Vec<MethodSig> {
    d.items
        .iter()
        .filter_map(|item| match item {
            TraitItem::FnSig(f) => Some(method_sig(cx, f)),
            TraitItem::Fn(f) => Some(method_sig(cx, f)),
            TraitItem::Const(_) | TraitItem::TypeAlias(_) => None,
        })
        .collect()
}

/// 字面量原文（与 decls.ts 的 exprLitText 同规则：整值浮点补 `.0`，字符串加引号，
/// 非字面量 / char 落空值）
fn expr_lit_text(cx: &Cx, e: &Expr) -> Option<String> {
    let ExprKind::Literal(lit) = &e.kind else {
        return None;
    };
    match &lit.kind {
        LiteralKind::Int { value, .. } => Some(value.to_string()),
        LiteralKind::Float { value, .. } => {
            let text = value.to_string();
            Some(if text.contains(['.', 'e', 'E']) {
                text
            } else {
                format!("{text}.0")
            })
        }
        LiteralKind::Str { value, .. } => Some(cx.str_lit(value)),
        LiteralKind::Bool(b) => Some(b.to_string()),
        LiteralKind::Char(_) => None,
    }
}

/// Scala 硬关键字：作为标识符出现时必须反引号转义（`def new(…)` 是构造器语法错）
const SCALA_KEYWORDS: &[&str] = &[
    "abstract",
    "case",
    "catch",
    "class",
    "def",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "final",
    "finally",
    "for",
    "forSome",
    "given",
    "if",
    "implicit",
    "import",
    "lazy",
    "macro",
    "match",
    "new",
    "null",
    "object",
    "override",
    "package",
    "private",
    "protected",
    "return",
    "sealed",
    "super",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "try",
    "type",
    "val",
    "var",
    "while",
    "with",
    "yield",
];

fn scala_ident(name: &str) -> String {
    if SCALA_KEYWORDS.contains(&name) {
        format!("`{name}`")
    } else {
        name.to_string()
    }
}

/// Swift 声明关键字：作为标识符出现时必须反引号转义
const SWIFT_KEYWORDS: &[&str] = &[
    "Any",
    "Self",
    "actor",
    "any",
    "as",
    "associatedtype",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "continue",
    "default",
    "defer",
    "deinit",
    "do",
    "else",
    "enum",
    "extension",
    "fallthrough",
    "false",
    "fileprivate",
    "for",
    "func",
    "guard",
    "if",
    "import",
    "in",
    "init",
    "inout",
    "internal",
    "is",
    "let",
    "macro",
    "nil",
    "open",
    "operator",
    "precedencegroup",
    "private",
    "protocol",
    "public",
    "repeat",
    "rethrows",
    "return",
    "self",
    "some",
    "static",
    "struct",
    "subscript",
    "super",
    "switch",
    "throw",
    "throws",
    "true",
    "try",
    "typealias",
    "var",
    "where",
    "while",
];

fn swift_ident(name: &str) -> String {
    if SWIFT_KEYWORDS.contains(&name) {
        format!("`{name}`")
    } else {
        name.to_string()
    }
}

/// Elixir 模块成员的注释行（模块内缩进 2 空格）
fn elixir_comment(cx: &Cx, text: &str) -> String {
    format!("  {}", cx.cline(text))
}

/// Scala 桩体：共享 Cx::unimpl 的 scala 分支带行尾分号，dhv-ts 的 unimplFor 不带
/// （金标准 describe.scala 的 throw 行没有 `;`）。只做行尾分号归一，消息文案仍由
/// Cx::unimpl 统一给出 —— 与金标准逐字对齐。
fn scala_unimpl(cx: &Cx, indent: &str, what: &str, f: &FnDef) -> String {
    let text = cx.unimpl(indent, what, Some(f));
    text.strip_suffix(';').map(str::to_string).unwrap_or(text)
}

// ---------------------------------------------------------------------------
// struct
// ---------------------------------------------------------------------------

fn struct_decl(cx: &Cx, d: &StructDef) -> Vec<String> {
    let name = &d.name.name;
    let fields = struct_fields(&d.kind);
    match cx.id() {
        "scala" => {
            let body = fields
                .iter()
                .map(|(field, ty)| format!("{}: {}", scala_ident(field), cx.ty(ty)))
                .collect::<Vec<_>>()
                .join(", ");
            vec![format!("final case class {name}({body})")]
        }
        "swift" => {
            let mut out = vec![format!("struct {name} {{")];
            for (field, ty) in fields {
                out.push(format!("    let {}: {}", swift_ident(&field), cx.ty(ty)));
            }
            out.push("}".to_string());
            out
        }
        "elixir" => elixir_struct(&fields),
        _ => Vec::new(),
    }
}

/// Elixir：`defstruct` + `new/1…N` 构造器（与 decls.ts 的 elixir struct 分支同形，
/// 只是成员缩进 2 空格 —— 模块包装在文件级 preamble）
fn elixir_struct(fields: &[(String, &Type)]) -> Vec<String> {
    let atoms = fields
        .iter()
        .map(|(field, _)| format!(":{}", snake_lower(field)))
        .collect::<Vec<_>>()
        .join(", ");
    let args = fields
        .iter()
        .map(|(field, _)| snake_lower(field))
        .collect::<Vec<_>>()
        .join(", ");
    let pairs = fields
        .iter()
        .map(|(field, _)| {
            let name = snake_lower(field);
            format!("{name}: {name}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        format!("  defstruct [{atoms}]"),
        format!("  def new({args}) do"),
        format!("    %__MODULE__{{{pairs}}}"),
        "  end".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// enum（和类型）
// ---------------------------------------------------------------------------

fn enum_decl(cx: &Cx, d: &EnumDef) -> Vec<String> {
    let name = &d.name.name;
    match cx.id() {
        // sealed trait + 每变体一个 case object / final case class（decls.ts 同形）
        "scala" => {
            let mut out = vec![format!("sealed trait {name}")];
            for variant in &d.variants {
                let constructor = scala_ident(&variant.name.name);
                let fields = variant_fields(variant);
                if fields.is_empty() {
                    out.push(format!("case object {constructor} extends {name}"));
                } else {
                    let body = fields
                        .iter()
                        .map(|(field, ty)| format!("{}: {}", scala_ident(field), cx.ty(ty)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push(format!(
                        "final case class {constructor}({body}) extends {name}"
                    ));
                }
            }
            out
        }
        // 带关联值的 enum（元组变体合成 f0/f1… 的实参标签 —— Swift 的关联值必须命名）
        "swift" => {
            let mut out = vec![format!("enum {name} {{")];
            for variant in &d.variants {
                let case = swift_ident(&variant.name.name);
                let fields = variant_fields(variant);
                if fields.is_empty() {
                    out.push(format!("    case {case}"));
                } else {
                    let body = fields
                        .iter()
                        .map(|(field, ty)| format!("{}: {}", swift_ident(field), cx.ty(ty)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push(format!("    case {case}({body})"));
                }
            }
            out.push("}".to_string());
            out
        }
        "elixir" => elixir_enum(d),
        _ => Vec::new(),
    }
}

/// Elixir：一个 `defstruct [:kind, …]` + 每变体一个构造器（decls.ts 的 elixir enum
/// 分支同形）。载荷字段按首次出现顺序去重；字段写成原子（`:name`）—— dhv-ts 写成
/// 裸变量名，Elixir 编译期会报 undefined variable。
fn elixir_enum(d: &EnumDef) -> Vec<String> {
    let mut payloads: Vec<String> = Vec::new();
    for variant in &d.variants {
        for (field, _) in variant_fields(variant) {
            let atom = snake_lower(&field);
            if !payloads.contains(&atom) {
                payloads.push(atom);
            }
        }
    }
    let mut atoms = vec![":kind".to_string()];
    atoms.extend(payloads.iter().map(|name| format!(":{name}")));
    let mut out = vec![format!("  defstruct [{}]", atoms.join(", "))];
    out.push("  # 构造器".to_string());
    for variant in &d.variants {
        let tag = snake_lower(&variant.name.name);
        let fields = variant_fields(variant);
        if fields.is_empty() {
            out.push(format!("  def {tag}, do: %__MODULE__{{kind: :{tag}}}"));
            continue;
        }
        let args = fields
            .iter()
            .map(|(field, _)| snake_lower(field))
            .collect::<Vec<_>>()
            .join(", ");
        let pairs = fields
            .iter()
            .map(|(field, _)| {
                let name = snake_lower(field);
                format!("{name}: {name}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push(format!("  def {tag}({args}) do"));
        out.push(format!("    %__MODULE__{{kind: :{tag}, {pairs}}}"));
        out.push("  end".to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// trait
// ---------------------------------------------------------------------------

fn trait_decl(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let name = &d.name.name;
    let methods = trait_methods(cx, d);
    match cx.id() {
        // trait 的抽象方法（`def …: R`，与 decls.ts 的 scala trait 分支同形；
        // 方法名走 scala 的 camelCase 约定，与 fnHeader 一致）
        "scala" => {
            let mut out = vec![format!("trait {name} {{")];
            for method in &methods {
                let ret = method
                    .ret
                    .as_ref()
                    .map(|ty| format!(": {ty}"))
                    .unwrap_or_default();
                out.push(format!(
                    "  def {}({}){ret}",
                    scala_ident(&camel(&method.name)),
                    method.typed
                ));
            }
            out.push("}".to_string());
            out
        }
        "swift" => {
            let mut out = vec![format!("protocol {name} {{")];
            for method in &methods {
                let asyn = if method.is_async { " async" } else { "" };
                let ret = method
                    .ret
                    .as_ref()
                    .map(|ty| format!(" -> {ty}"))
                    .unwrap_or_default();
                out.push(format!(
                    "    func {}({}){asyn}{ret}",
                    swift_ident(&method.name),
                    method.typed
                ));
            }
            out.push("}".to_string());
            out
        }
        // Elixir 无接口：方法签名是注释契约（decls.ts traitDecl 的 default 分支同文案）
        "elixir" => {
            let mut out = vec![elixir_comment(
                cx,
                &format!("trait {name}（HSL trait）— 方法契约:"),
            )];
            for method in &methods {
                let ret = method.ret.clone().unwrap_or_else(|| cx.unit().to_string());
                out.push(elixir_comment(
                    cx,
                    &format!("  · {}({}) -> {ret}", method.name, method.typed),
                ));
            }
            out
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// impl
// ---------------------------------------------------------------------------

fn impl_decl(cx: &Cx, d: &ImplDef) -> Vec<String> {
    let self_ty = cx.ty(&d.self_ty);
    let note = d
        .trait_ty
        .as_ref()
        .map(|ty| format!(" for {}", cx.ty(ty)))
        .unwrap_or_default();
    match cx.id() {
        // Scala 没有扩展方法：impl 方法进伴生对象，接收者写成显式的 self 形参
        "scala" => {
            let mut out = vec![format!("object {self_ty}Ops {{ // HSL impl{note}")];
            for item in &d.items {
                let ImplItem::Fn(f) = item else { continue };
                let method = method_sig(cx, f);
                let what = format!("{self_ty}_{} 未翻译", method.name);
                let params = if method.typed.is_empty() {
                    format!("self: {self_ty}")
                } else {
                    format!("self: {self_ty}, {}", method.typed)
                };
                let ret = method
                    .ret
                    .as_ref()
                    .map(|ty| format!(": {ty}"))
                    .unwrap_or_default();
                out.push(format!(
                    "  def {}({params}){ret} = {{",
                    scala_ident(&camel(&method.name))
                ));
                out.push(scala_unimpl(cx, "    ", &what, f));
                out.push("  }".to_string());
            }
            out.push("}".to_string());
            out
        }
        // Swift：extension（协议实现与固有 impl 同形；接收者由 extension 隐式给出）
        "swift" => {
            let mut out = vec![format!("extension {self_ty} {{")];
            for item in &d.items {
                let ImplItem::Fn(f) = item else { continue };
                let method = method_sig(cx, f);
                let what = format!("{self_ty}_{} 未翻译", method.name);
                let asyn = if method.is_async { " async" } else { "" };
                let ret = method
                    .ret
                    .as_ref()
                    .map(|ty| format!(" -> {ty}"))
                    .unwrap_or_default();
                out.push(format!(
                    "    func {}({}){asyn}{ret} {{",
                    swift_ident(&method.name),
                    method.typed
                ));
                out.push(cx.unimpl("        ", &what, Some(f)));
                out.push("    }".to_string());
            }
            out.push("}".to_string());
            out
        }
        // Elixir：方法契约注释 + 模块级 def（decls.ts implDecl default 分支同形）
        "elixir" => {
            let mut out = vec![elixir_comment(cx, &format!("impl {self_ty}{note} — 方法:"))];
            for item in &d.items {
                let ImplItem::Fn(f) = item else { continue };
                out.push(elixir_comment(
                    cx,
                    &format!("  · {}（见围栏 HSL 源）", f.name.name),
                ));
            }
            for item in &d.items {
                let ImplItem::Fn(f) = item else { continue };
                out.extend(elixir_fn(cx, f, Some(&self_ty)));
            }
            out
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// fn
// ---------------------------------------------------------------------------

fn fn_decl(cx: &Cx, f: &FnDef) -> Vec<String> {
    match cx.id() {
        "scala" => {
            let method = method_sig(cx, f);
            let what = format!("{} 未翻译", method.name);
            let ret = method
                .ret
                .as_ref()
                .map(|ty| format!(": {ty}"))
                .unwrap_or_default();
            vec![
                format!(
                    "def {}({}){ret} = {{",
                    scala_ident(&camel(&method.name)),
                    method.typed
                ),
                scala_unimpl(cx, "  ", &what, f),
                "}".to_string(),
            ]
        }
        "swift" => {
            let method = method_sig(cx, f);
            let what = format!("{} 未翻译", method.name);
            let asyn = if method.is_async { " async" } else { "" };
            let ret = method
                .ret
                .as_ref()
                .map(|ty| format!(" -> {ty}"))
                .unwrap_or_default();
            vec![
                format!(
                    "func {}({}){asyn}{ret} {{",
                    swift_ident(&method.name),
                    method.typed
                ),
                cx.unimpl("    ", &what, Some(f)),
                "}".to_string(),
            ]
        }
        "elixir" => elixir_fn(cx, f, None),
        _ => Vec::new(),
    }
}

/// Elixir 的函数：`def name(args) do` + 桩体 + `end`。
/// 形参不带类型（Elixir 没有参数类型标注语法）且带 `_` 前缀：桩体不消费形参，
/// `elixirc --warnings-as-errors` 会把未用形参判成告警；`owner` 是 impl 的类型名，
/// 桩体消息带类型前缀（与 decls.ts 的 fenceName 同规则）。
fn elixir_fn(cx: &Cx, f: &FnDef, owner: Option<&str>) -> Vec<String> {
    let method = method_sig(cx, f);
    let what = match owner {
        Some(owner) => format!("{owner}_{} 未翻译", method.name),
        None => format!("{} 未翻译", method.name),
    };
    let args = method
        .raw
        .iter()
        .map(|n| {
            if n.starts_with('_') {
                n.clone()
            } else {
                format!("_{n}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        format!("  def {}({args}) do", method.name),
        cx.unimpl("    ", &what, Some(f)),
        "  end".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// const / typealias
// ---------------------------------------------------------------------------

fn const_decl(cx: &Cx, d: &ConstDef) -> Vec<String> {
    let ty = cx.ty(&d.ty);
    let value = expr_lit_text(cx, &d.value);
    match cx.id() {
        // Swift 的顶层 `let` 是全局常量；非字面量值用 fatalError（Never 可赋给任意
        // 类型）—— dhv-ts 写成未定义的 `TODO()`，swiftc 直接报 unresolved identifier
        "swift" => {
            let text =
                value.unwrap_or_else(|| cx.unimpl("", &format!("{} 未翻译", d.name.name), None));
            vec![format!("let {}: {ty} = {text}", snake_upper(&d.name.name))]
        }
        // 模块属性（必须小写；模块包装由文件级 preamble 提供）
        "elixir" => vec![format!(
            "  @{} {}  # {ty}",
            snake_lower(&d.name.name),
            value.unwrap_or_else(|| "nil".to_string())
        )],
        // dhv-ts 的 constDecl 没有 scala 分支 —— 与 default 同形的注释契约
        _ => vec![cx.cline(&format!(
            "const {}: {ty} = {}（契约）",
            d.name.name,
            value.unwrap_or_else(|| "?".to_string())
        ))],
    }
}

fn type_alias_decl(cx: &Cx, d: &TypeAliasDef) -> Vec<String> {
    let ty = cx.ty(&d.ty);
    match cx.id() {
        "scala" => vec![format!("type {} = {ty}", d.name.name)],
        "swift" => vec![format!("typealias {} = {ty}", d.name.name)],
        // dhv-ts 的 typealiasDecl 没有 elixir 分支 —— 与 default 同形的注释契约
        _ => vec![elixir_comment(
            cx,
            &format!("typealias {} = {ty}", d.name.name),
        )],
    }
}

// ---------------------------------------------------------------------------
// graph（脚手架是注释：契约层不生成节点骨架，拓扑见围栏 HSL 源）
// ---------------------------------------------------------------------------

fn graph_decl(cx: &Cx, d: &GraphDef) -> Vec<String> {
    let name = &d.name.name;
    let mut nodes: Vec<&str> = Vec::new();
    let mut edges: Vec<String> = Vec::new();
    let mut has_loop = false;
    for stmt in &d.body {
        match stmt {
            GraphStmt::Node(node) => nodes.push(&node.name.name),
            GraphStmt::Edge(edge) => {
                let mut text = edge
                    .endpoints
                    .iter()
                    .map(|endpoint| endpoint.last().name.as_str())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                if edge.on.is_some() {
                    text.push_str("（guard）");
                }
                edges.push(text);
            }
            // AgentLoop = graph 体内的 loop 语句（D6）
            GraphStmt::Stmt(Stmt::Expr { expr, .. }) => {
                if matches!(expr.kind, ExprKind::Loop { .. }) {
                    has_loop = true;
                }
            }
            _ => {}
        }
    }
    let comment = |text: &str| {
        if cx.id() == "elixir" {
            elixir_comment(cx, text)
        } else {
            cx.cline(text)
        }
    };
    let topology = if nodes.is_empty() {
        "(无节点)".to_string()
    } else {
        nodes.join(", ")
    };
    let mut out = vec![
        comment(""),
        comment(&format!("@dhv:generated — graph {name} 脚手架 · 不可手改")),
        comment(&format!("拓扑：{topology}")),
    ];
    for edge in &edges {
        out.push(comment(&format!("边：{edge}")));
    }
    out.push(comment(&format!(
        "AgentLoop：{}",
        if has_loop {
            "✓（编译期强制 match 全分支）"
        } else {
            "✗ G-1 违规"
        }
    )));
    out.push(comment(""));
    // 尺度（monolith / microkernel）是文件级 CodegenContext 信息，契约层的 Cx 取不到 ——
    // 两种尺度的落点都如实写进注释（dhv-ts 按 ctx.scale 二选一）
    out.push(comment(
        "节点 → 函数 / Plugin 实现；边 → 直接调用 / 事件总线订阅（尺度见 HSL 源 scale 声明）",
    ));
    out.push(comment(&format!(
        "{}_run：节点局部化 + AgentLoop + 全分支 match（见围栏 HSL）",
        snake_lower(name)
    )));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::TopLevel;

    fn item_of(src: &str) -> Item {
        let file = crate::parser::parse(0, src).expect("解析应成功");
        file.items
            .into_iter()
            .find_map(|top| match top {
                TopLevel::Item(item) => Some(item),
                TopLevel::Scale(_) | TopLevel::Project(_) => None,
            })
            .expect("语料应含一个顶层项")
    }

    fn emit(lang: &str, src: &str) -> Emitted {
        let cx = Cx::for_test(lang, "probe");
        emit_item(&cx, &item_of(src)).expect("投射应成功")
    }

    #[test]
    fn scala_structs_and_enums_use_case_classes() {
        let strukt = emit("scala", "struct Prompt { system: String, user: String }");
        assert_eq!(
            strukt.preamble,
            "import scala.collection.immutable.*\nimport scala.util.*\n\n"
        );
        assert!(strukt.postscript.is_empty());
        assert_eq!(
            strukt.body,
            "final case class Prompt(system: String, user: String)"
        );

        let enumerated = emit(
            "scala",
            "enum Action { CallTool { name: String, args: HashMap<String, String> }, Stop }",
        );
        assert!(enumerated.body.starts_with("sealed trait Action\n"));
        assert!(enumerated.body.contains(
            "final case class CallTool(name: String, args: Map[String, String]) extends Action"
        ));
        assert!(enumerated.body.contains("case object Stop extends Action"));
    }

    #[test]
    fn swift_structs_and_enums_follow_the_golden_shapes() {
        let strukt = emit("swift", "struct Prompt { system: String, user: String }");
        assert_eq!(strukt.preamble, "import Foundation\n\n");
        assert_eq!(
            strukt.body,
            "struct Prompt {\n    let system: String\n    let user: String\n}"
        );

        // 元组变体合成 f0/f1 的关联值标签（与金标准 Shape.swift 同形）
        let enumerated = emit(
            "swift",
            "enum Shape { Circle(f64), Square(f64), Rect(f64, f64), Point { x: i32, y: i32 }, Unit }",
        );
        assert!(enumerated.body.starts_with("enum Shape {\n"));
        assert!(enumerated.body.contains("    case Circle(f0: Double)"));
        assert!(enumerated
            .body
            .contains("    case Rect(f0: Double, f1: Double)"));
        assert!(enumerated
            .body
            .contains("    case Point(x: Int32, y: Int32)"));
        assert!(enumerated.body.contains("    case Unit\n}"));
    }

    #[test]
    fn elixir_files_are_wrapped_in_a_module() {
        let strukt = emit(
            "elixir",
            "struct ToolResult { tool: String, output: String, ok: bool }",
        );
        assert_eq!(strukt.preamble, "defmodule ToolResult do\n\n");
        assert_eq!(strukt.postscript, "end\n");
        assert_eq!(
            strukt.body,
            "  defstruct [:tool, :output, :ok]\n  def new(tool, output, ok) do\n    %__MODULE__{tool: tool, output: output, ok: ok}\n  end"
        );

        let enumerated = emit("elixir", "enum Action { CallTool { name: String }, Stop }");
        assert_eq!(enumerated.preamble, "defmodule Action do\n\n");
        assert!(enumerated.body.contains("  defstruct [:kind, :name]"));
        assert!(enumerated.body.contains(
            "  def call_tool(name) do\n    %__MODULE__{kind: :call_tool, name: name}\n  end"
        ));
        assert!(enumerated
            .body
            .contains("  def stop, do: %__MODULE__{kind: :stop}"));

        // fn 文件没有项名可借 —— 模块名取文件主干的 PascalCase
        let function = emit("elixir", "fn clamp_turns(turns: i64) -> i64 { turns }");
        assert_eq!(function.preamble, "defmodule ClampTurns do\n\n");

        // 全大写常量名先转 snake 再转 Pascal（MAX_TURNS -> MaxTurns）
        let constant = emit("elixir", "const MAX_TURNS: i64 = 24;");
        assert_eq!(constant.preamble, "defmodule MaxTurns do\n\n");
    }

    #[test]
    fn functions_are_honest_untranslated_stubs() {
        let scala = emit(
            "scala",
            "fn clamp_turns(turns: i64, lo: i64, hi: i64) -> i64 { turns }",
        );
        assert!(scala
            .body
            .starts_with("def clampTurns(turns: Long, lo: Long, hi: Long): Long = {"));
        assert!(scala
            .body
            .contains("throw new NotImplementedError(\"dhv: clamp_turns 未翻译"));
        // 金标准 describe.scala 的 throw 行没有分号（共享 Cx::unimpl 的 scala 分支带
        // 分号，这里做了行尾归一）
        assert!(scala.body.contains("编译\")"));
        assert!(!scala.body.contains("编译\");"));
        assert!(scala.body.ends_with('}'));

        let swift = emit("swift", "fn clamp_turns(turns: i64) -> i64 { turns }");
        assert!(swift
            .body
            .starts_with("func clamp_turns(turns: Int64) -> Int64 {"));
        assert!(swift.body.contains("fatalError(\"dhv: clamp_turns 未翻译"));

        let elixir = emit("elixir", "fn clamp_turns(turns: i64) -> i64 { turns }");
        // 桩体不消费形参：带 `_` 前缀（elixirc --warnings-as-errors）
        assert!(elixir.body.contains("  def clamp_turns(_turns) do"));
        assert!(elixir.body.contains("    raise \"dhv: clamp_turns 未翻译"));
        assert!(elixir.body.ends_with("  end"));
        // 已带下划线的形参不重复加前缀
        let elixir = emit("elixir", "fn probe(_x: i64) {}");
        assert!(elixir.body.contains("  def probe(_x) do"));
    }

    #[test]
    fn traits_and_impls_are_signature_only() {
        let trait_src = "trait Runner { fn run(self, cfg: Config) -> bool; }";
        let scala = emit("scala", trait_src);
        assert!(scala.body.starts_with("trait Runner {\n"));
        assert!(scala.body.contains("  def run(cfg: Config): Boolean\n}"));
        let swift = emit("swift", trait_src);
        assert!(swift.body.starts_with("protocol Runner {\n"));
        assert!(swift.body.contains("    func run(cfg: Config) -> Bool\n}"));
        let elixir = emit("elixir", trait_src);
        assert!(elixir
            .body
            .contains("  # trait Runner（HSL trait）— 方法契约:"));
        assert!(elixir.body.contains("  #   · run(cfg: Config) -> boolean"));

        let impl_src = "impl Runner for Holder { fn run(self, cfg: Config) -> bool { true } }";
        let scala = emit("scala", impl_src);
        assert!(scala
            .body
            .starts_with("object HolderOps { // HSL impl for Runner"));
        assert!(scala
            .body
            .contains("  def run(self: Holder, cfg: Config): Boolean = {"));
        assert!(scala
            .body
            .contains("    throw new NotImplementedError(\"dhv: Holder_run 未翻译"));
        let swift = emit("swift", impl_src);
        assert!(swift.body.starts_with("extension Holder {\n"));
        assert!(swift.body.contains("    func run(cfg: Config) -> Bool {"));
        assert!(swift
            .body
            .contains("        fatalError(\"dhv: Holder_run 未翻译"));
        let elixir = emit("elixir", impl_src);
        assert!(elixir.body.contains("  # impl Holder for Runner — 方法:"));
        assert!(elixir.body.contains("  #   · run（见围栏 HSL 源）"));
        assert!(elixir.body.contains("  def run(_cfg) do"));
        assert!(elixir.body.contains("    raise \"dhv: Holder_run 未翻译"));
    }

    #[test]
    fn scala_keyword_method_names_are_backticked() {
        let scala = emit(
            "scala",
            "impl Prompt { fn new(system: String, user: String) -> Prompt { Prompt { system, user } } }",
        );
        assert!(scala
            .body
            .contains("def `new`(self: Prompt, system: String, user: String)"));
    }

    #[test]
    fn consts_and_typealiases_match_the_reference_forms() {
        let scala = emit("scala", "const MAX_TURNS: i64 = 24;");
        assert!(scala.body.contains("// const MAX_TURNS: Long = 24（契约）"));
        let swift = emit("swift", "const MAX_TURNS: i64 = 24;");
        assert_eq!(swift.body, "let MAX_TURNS: Int64 = 24");
        let elixir = emit("elixir", "const MAX_TURNS: i64 = 24;");
        assert_eq!(elixir.body, "  @max_turns 24  # integer");
        // 非字面量值：Swift 用 fatalError（dhv-ts 的 TODO() 是未定义标识符）
        let swift_expr = emit("swift", "const LIMIT: i64 = 1 + 2;");
        assert!(swift_expr
            .body
            .contains("let LIMIT: Int64 = fatalError(\"dhv: LIMIT 未翻译"));

        assert!(emit("scala", "type Alias = Vec<String>;")
            .body
            .contains("type Alias = List[String]"));
        assert!(emit("swift", "type Alias = Vec<String>;")
            .body
            .contains("typealias Alias = [String]"));
        assert!(emit("elixir", "type Alias = Vec<String>;")
            .body
            .contains("  # typealias Alias = list(String.t())"));
    }

    #[test]
    fn graphs_render_the_topology_as_comments() {
        let graph_src = r#"
            graph Demo {
                node planner: Planner = Planner::new();
                edge planner -> planner on Action::Stop;
                loop {
                    break;
                }
            }
        "#;
        for lang in ["scala", "swift", "elixir"] {
            let out = emit(lang, graph_src);
            assert!(
                out.body
                    .contains("@dhv:generated — graph Demo 脚手架 · 不可手改"),
                "{lang}: {}",
                out.body
            );
            assert!(out.body.contains("拓扑：planner"), "{lang}: {}", out.body);
            assert!(
                out.body.contains("边：planner -> planner（guard）"),
                "{lang}"
            );
            assert!(
                out.body.contains("AgentLoop：✓（编译期强制 match 全分支）"),
                "{lang}"
            );
        }
        // 注释前缀按语言取（scala/swift `//`、elixir `#`），elixir 的成员缩进 2 空格
        assert!(emit("scala", graph_src).body.starts_with("//\n"));
        assert!(emit("elixir", graph_src).body.starts_with("  #\n"));
    }
}
