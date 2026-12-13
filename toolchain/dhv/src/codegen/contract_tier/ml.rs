// ============================================================================
// dhv/src/codegen/contract_tier/ml.rs — 契约层 · 函数式（ML 系）语言组
// ----------------------------------------------------------------------------
// Erlang / OCaml / F# / Julia。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的文件级前导
// 与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言回落到
// 旧 contract.rs 模板。
//
// 与 dhv-ts 的差异（都是「TS 产物在目标语言里不合法 / 过不了官方编译器」的实测修正）：
//   · erlang 的 struct / enum 投射成 -record / -type（decls.ts 是注释契约；而
//     enumDecl 的 `STOP() -> …` 形式在 Erlang 里是变量调用，erlc 直接拒绝）
//   · julia 的契约桩用 `function … end`（decls.ts 与 swift 共用 `{ … }` 分支，
//     `function f()::T {` 不是 Julia 语法）
//   · fsharp 的 trait 投射成 abstract 类型（decls.ts 落到注释契约）
//   · 跨文件依赖由 Cx::foreign_types 生成 open（ocaml / fsharp）；erlang 的模块名
//     取文件名（code loading 依赖 -module 与文件名一致）。
//
// 编译顺序：Rust 版 manifest 按物理路径排序（main.rs write_manifest），hq 的
// ocamlc / fsproj 就按这个顺序编译 —— 依赖项所在文件若排在本文件之后，`open`
// 会报 Unbound module。因此 open / 类型注解只对「先编译」的依赖生成；排在后面的
// 依赖退化为无注解参数或契约注释（诚实、可编译），不产出未定义引用。
// ============================================================================

use std::collections::BTreeSet;

use super::{capitalize, lower1, pattern_name, snake_lower, snake_upper, Cx, Emitted, FnLike};
use crate::ast::{
    ConstDef, EnumDef, Expr, ExprKind, FnDef, GenericArg, GraphDef, GraphStmt, ImplDef, ImplItem,
    Item, LiteralKind, Param, ParamKind, Stmt, StructDef, StructKind, TraitDef, TraitItem, Type,
    TypeAliasDef, TypeKind, VariantDef,
};

/// 本组已移植的语言（空 = 全部回落旧模板）
pub(super) const LANGS: &[&str] = &["erlang", "ocaml", "fsharp", "julia"];

/// 投射一个逻辑项：围栏外的文件级前导 / 收尾 + 围栏内的声明正文
pub(super) fn emit_item(cx: &Cx, item: &Item) -> Result<Emitted, String> {
    // export 只影响模块导出语义：声明本体与未导出项一致（与 dhv-ts 的解包规则同）
    let item = match item {
        Item::Export(exported) => &exported.item,
        other => other,
    };
    let deps = Deps::for_item(cx, item);
    let body = match item {
        Item::Struct(d) => struct_decl(cx, d, &deps),
        Item::Enum(d) => enum_decl(cx, d, &deps),
        Item::Trait(d) => trait_decl(cx, d, &deps),
        Item::Impl(d) => impl_decl(cx, d, &deps),
        Item::Fn(d) => fn_decl(cx, d, &deps),
        Item::Const(d) => const_decl(cx, d),
        Item::TypeAlias(d) => type_alias_decl(cx, d, &deps),
        Item::Graph(d) => graph_decl(cx, d),
        other => vec![cx.cline(&format!(
            "(dhv: {} {} 不投射为代码)",
            kind_name(other),
            other.name().map(|n| n.name.as_str()).unwrap_or("?")
        ))],
    };
    Ok(Emitted {
        preamble: preamble(cx, item, &deps),
        body: body.join("\n"),
        postscript: String::new(),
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
// 跨文件依赖的编译顺序（manifest 按物理路径排序）
// ---------------------------------------------------------------------------

/// 本项「不能在本文件引用」的跨文件类型：其物理路径排在当前文件之后。
struct Deps {
    missing: BTreeSet<String>,
}

impl Deps {
    fn for_item(cx: &Cx, item: &Item) -> Self {
        let missing = match cx.id() {
            // OCaml 按 manifest 顺序逐文件编译：只有路径在前面的依赖可用
            "ocaml" => Self::later_than(cx, item),
            // F# 的 fsproj 把所有含 `type` 声明的文件排到最前（同组内仍按 manifest
            // 顺序）；函数 / impl / graph 等非类型文件总在全部类型文件之后 —— 只有
            // 类型文件之间的依赖需要按路径判断先后。
            "fsharp" => {
                if is_type_file(item) {
                    Self::later_than(cx, item)
                } else {
                    BTreeSet::new()
                }
            }
            _ => BTreeSet::new(),
        };
        Self { missing }
    }

    fn later_than(cx: &Cx, item: &Item) -> BTreeSet<String> {
        cx.foreign_types(item)
            .into_iter()
            .filter(|(_, path)| path.as_str() >= cx.path.as_str())
            .map(|(name, _)| name)
            .collect()
    }

    fn type_ok(&self, ty: &Type) -> bool {
        !type_mentions(ty, &self.missing)
    }

    fn variant_ok(&self, variant: &VariantDef) -> bool {
        match &variant.fields {
            StructKind::Named(fields) | StructKind::Tuple(fields) => {
                fields.iter().all(|field| self.type_ok(&field.ty))
            }
            StructKind::Unit => true,
        }
    }

    fn method_ok(&self, method: &dyn FnLike) -> bool {
        method
            .params()
            .iter()
            .filter(|param| !is_self(param))
            .all(|param| self.type_ok(&param.ty))
            && method.ret().is_none_or(|ret| self.type_ok(ret))
    }
}

fn is_type_file(item: &Item) -> bool {
    matches!(
        item,
        Item::Struct(_) | Item::Enum(_) | Item::TypeAlias(_) | Item::Trait(_)
    )
}

/// 类型表达式是否引用了 `names` 里的某个类型（只看路径根段，与 type_refs 同口径）
fn type_mentions(ty: &Type, names: &BTreeSet<String>) -> bool {
    match &ty.kind {
        TypeKind::Path(path) => {
            let head = path
                .path
                .segments
                .first()
                .map(|segment| segment.name.as_str())
                .unwrap_or_default();
            names.contains(head)
                || path.generic_args.iter().any(|arg| match arg {
                    GenericArg::Type(ty) => type_mentions(ty, names),
                    GenericArg::Const(_) => false,
                })
        }
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => type_mentions(inner, names),
        TypeKind::Tuple(items) => items.iter().any(|ty| type_mentions(ty, names)),
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => type_mentions(elem, names),
        TypeKind::FnPtr { params, ret } => {
            params.iter().any(|ty| type_mentions(ty, names))
                || ret.as_deref().is_some_and(|ty| type_mentions(ty, names))
        }
        TypeKind::DynTrait(bounds) | TypeKind::ImplTrait(bounds) => {
            bounds.iter().any(|bound| type_mentions(&bound.ty, names))
        }
        TypeKind::Never | TypeKind::Infer => false,
    }
}

// ---------------------------------------------------------------------------
// 文件级前导（围栏之外）
// ---------------------------------------------------------------------------

fn preamble(cx: &Cx, item: &Item, deps: &Deps) -> String {
    match cx.id() {
        "erlang" => erlang_preamble(cx, item),
        "ocaml" => ocaml_preamble(cx, item, deps),
        "fsharp" => fsharp_preamble(cx, item, deps),
        // Julia 无文件级 module 声明：跨文件引用由整包 include 的消费形态处理
        // （与 dhv-ts emit.ts 的 importHeaderForTypeDeps 同口径：无 julia 分支）
        "julia" => "using Dates\n\n".to_string(),
        _ => String::new(),
    }
}

/// erlang：`-module(<文件名>)` + 按需 `-export`。
/// 模块名必须与物理文件名一致（否则 code loading / 编译产物对不上）；导出项覆盖
/// 本文件全部函数（fn 项与 impl 方法 —— 未导出的自由函数在 -Werror 下会被判 unused）。
fn erlang_preamble(cx: &Cx, item: &Item) -> String {
    let mut out = format!("-module({}).\n", erl_module_name(&cx.stem));
    let exports = exported_fns(item);
    if !exports.is_empty() {
        let list = exports
            .iter()
            .map(|(name, arity)| format!("{name}/{arity}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("-export([{list}]).\n"));
    }
    // 类型契约是模块的公开面：导出后跨模块的 `module:type()` 引用才合法
    if let Some(name) = type_name(item) {
        out.push_str(&format!("-export_type([{name}/0]).\n"));
    }
    out.push('\n');
    out
}

/// 本项定义的 Erlang 类型名（struct / enum / typealias）
fn type_name(item: &Item) -> Option<String> {
    match item {
        Item::Struct(d) => Some(snake_lower(&d.name.name)),
        Item::Enum(d) => Some(snake_lower(&d.name.name)),
        Item::TypeAlias(d) => Some(snake_lower(&d.name.name)),
        _ => None,
    }
}

fn exported_fns(item: &Item) -> Vec<(String, usize)> {
    match item {
        Item::Fn(f) => vec![(snake_lower(&f.name.name), arity(f))],
        Item::Impl(d) => d
            .items
            .iter()
            .filter_map(|item| match item {
                ImplItem::Fn(f) => Some((snake_lower(&f.name.name), arity(f))),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// OCaml：跨文件类型依赖 → `open <Capitalized stem>`（ocamlc 报 Unbound type
/// constructor —— decls.ts 实测；与 emit.ts 的 ocaml 分支同规则）
fn ocaml_preamble(cx: &Cx, item: &Item, deps: &Deps) -> String {
    let mut modules: Vec<String> = cx
        .foreign_types(item)
        .into_iter()
        .filter(|(name, _)| !deps.missing.contains(name))
        .map(|(_, path)| capitalize(&file_stem(&path)))
        .collect();
    modules.sort();
    modules.dedup();
    opens(&modules, |stem| format!("open {stem}"))
}

/// F#：文件前导 `module <Stem>Types`（库文件的第一个语句必须是 module / namespace
/// 声明 —— dotnet build FS0222；带 Types 后缀避免模块名与同名类型互撞），
/// 跨文件类型依赖 → `open <Stem>Types`（FS0039 未定义类型 —— decls.ts 实测）
fn fsharp_preamble(cx: &Cx, item: &Item, deps: &Deps) -> String {
    let own = fsharp_module_name(&cx.stem);
    let mut modules: Vec<String> = cx
        .foreign_types(item)
        .into_iter()
        .filter(|(name, _)| !deps.missing.contains(name))
        .map(|(_, path)| fsharp_module_name(&file_stem(&path)))
        .filter(|module| *module != own)
        .collect();
    modules.sort();
    modules.dedup();
    let mut out = format!("module {own}\n\n");
    out.push_str(&opens(&modules, |module| format!("open {module}")));
    out
}

/// open 行块（无依赖时为空串；否则每行一句 + 末尾空行）
fn opens(modules: &[String], render: impl Fn(&str) -> String) -> String {
    if modules.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for module in modules {
        out.push_str(&render(module));
        out.push('\n');
    }
    out.push('\n');
    out
}

fn erl_module_name(stem: &str) -> String {
    let name: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let name = name.to_lowercase();
    if name.is_empty() {
        "hsl".into()
    } else {
        name
    }
}

fn fsharp_module_name(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    format!("{}Types", capitalize(&cleaned))
}

fn file_stem(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// struct
// ---------------------------------------------------------------------------

fn struct_decl(cx: &Cx, d: &StructDef, deps: &Deps) -> Vec<String> {
    match cx.id() {
        "erlang" => erlang_struct(cx, d),
        "ocaml" => ocaml_struct(cx, d, deps),
        "fsharp" => fsharp_struct(cx, d, deps),
        "julia" => julia_struct(cx, d),
        _ => Vec::new(),
    }
}

/// Erlang：具名 struct → `-record` + `-type` 别名；tuple / unit 结构体 → `-type`
fn erlang_struct(cx: &Cx, d: &StructDef) -> Vec<String> {
    let name = snake_lower(&d.name.name);
    match &d.kind {
        StructKind::Named(fields) => {
            let mut out = Vec::new();
            if fields.is_empty() {
                out.push(format!("-record({name}, {{}})."));
            } else {
                out.push(format!("-record({name}, {{"));
                let rows: Vec<String> = fields
                    .iter()
                    .map(|field| {
                        let field_name = field
                            .name
                            .as_ref()
                            .map(|n| snake_lower(&n.name))
                            .unwrap_or_else(|| "field".into());
                        format!("    {field_name} :: {}", erl_ty(cx, &field.ty))
                    })
                    .collect();
                out.push(rows.join(",\n"));
                out.push("}).".into());
            }
            out.push(format!("-type {name}() :: #{name}{{}}."));
            out
        }
        StructKind::Tuple(fields) => {
            let types = fields
                .iter()
                .map(|field| erl_ty(cx, &field.ty))
                .collect::<Vec<_>>()
                .join(", ");
            vec![format!("-type {name}() :: {{{types}}}.")]
        }
        StructKind::Unit => vec![format!("-type {name}() :: {{}}.")],
    }
}

fn ocaml_struct(cx: &Cx, d: &StructDef, deps: &Deps) -> Vec<String> {
    if !struct_types_ok(d, deps) {
        return vec![type_comment(
            cx,
            "struct",
            &d.name.name,
            "跨文件类型声明晚于本文件",
        )];
    }
    let name = lower1(&d.name.name);
    match &d.kind {
        StructKind::Named(fields) if !fields.is_empty() => {
            let mut out = vec![format!("type {name} = {{")];
            for field in fields {
                let field_name = field
                    .name
                    .as_ref()
                    .map(|n| snake_lower(&n.name))
                    .unwrap_or_else(|| "field".into());
                out.push(format!("  {field_name} : {};", cx.ty(&field.ty)));
            }
            out.push("}".into());
            out
        }
        // OCaml 没有空记录类型：空 struct 如实退化为 unit
        StructKind::Named(_) | StructKind::Unit => vec![format!("type {name} = unit")],
        StructKind::Tuple(fields) => {
            if fields.is_empty() {
                vec![format!("type {name} = unit")]
            } else {
                let types = fields
                    .iter()
                    .map(|field| cx.ty(&field.ty))
                    .collect::<Vec<_>>()
                    .join(" * ");
                vec![format!("type {name} = {types}")]
            }
        }
    }
}

fn fsharp_struct(cx: &Cx, d: &StructDef, deps: &Deps) -> Vec<String> {
    if !struct_types_ok(d, deps) {
        return vec![type_comment(
            cx,
            "struct",
            &d.name.name,
            "跨文件类型声明晚于本文件",
        )];
    }
    let name = &d.name.name;
    match &d.kind {
        StructKind::Named(fields) if !fields.is_empty() => {
            let mut out = vec![format!("type {name} = {{")];
            for field in fields {
                let field_name = field
                    .name
                    .as_ref()
                    .map(|n| capitalize(&n.name))
                    .unwrap_or_else(|| "Field".into());
                out.push(format!("  {field_name} : {}", cx.ty(&field.ty)));
            }
            out.push("}".into());
            out
        }
        // F# 不允许空记录（FS3863）：空 struct 如实退化为 unit
        StructKind::Named(_) => vec![format!("type {name} = unit")],
        StructKind::Unit => vec![format!("type {name} = unit")],
        StructKind::Tuple(fields) => {
            if fields.is_empty() {
                vec![format!("type {name} = unit")]
            } else {
                let types = fields
                    .iter()
                    .map(|field| cx.ty(&field.ty))
                    .collect::<Vec<_>>()
                    .join(" * ");
                vec![format!("type {name} = {types}")]
            }
        }
    }
}

fn julia_struct(cx: &Cx, d: &StructDef) -> Vec<String> {
    let name = &d.name.name;
    let fields = struct_fields(d);
    if fields.is_empty() {
        return vec![format!("struct {name} end")];
    }
    let mut out = vec![format!("struct {name}")];
    for (field_name, ty) in fields {
        out.push(format!("    {field_name}::{}", cx.ty(ty)));
    }
    out.push("end".into());
    out
}

fn struct_types_ok(d: &StructDef, deps: &Deps) -> bool {
    match &d.kind {
        StructKind::Named(fields) | StructKind::Tuple(fields) => {
            fields.iter().all(|field| deps.type_ok(&field.ty))
        }
        StructKind::Unit => true,
    }
}

/// struct 字段表：具名字段用原名，元组字段合成 f0/f1…（保证负载不丢失）
fn struct_fields(d: &StructDef) -> Vec<(String, &Type)> {
    match &d.kind {
        StructKind::Named(fields) => fields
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
        StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(index, field)| (format!("f{index}"), &field.ty))
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// enum（和类型）
// ---------------------------------------------------------------------------

fn enum_decl(cx: &Cx, d: &EnumDef, deps: &Deps) -> Vec<String> {
    match cx.id() {
        "erlang" => erlang_enum(cx, d),
        "ocaml" => ocaml_enum(cx, d, deps),
        "fsharp" => fsharp_enum(cx, d, deps),
        "julia" => julia_enum(cx, d),
        _ => Vec::new(),
    }
}

/// Erlang：tagged tuple 和类型（`-type action() :: {call_tool, …} | stop.`）
fn erlang_enum(cx: &Cx, d: &EnumDef) -> Vec<String> {
    let name = snake_lower(&d.name.name);
    let parts: Vec<String> = d
        .variants
        .iter()
        .map(|variant| {
            let tag = snake_lower(&variant.name.name);
            let fields = variant_fields(variant);
            if fields.is_empty() {
                tag
            } else {
                let types = fields
                    .iter()
                    .map(|(_, ty)| erl_ty(cx, ty))
                    .collect::<Vec<_>>();
                format!("{{{tag}, {}}}", types.join(", "))
            }
        })
        .collect();
    let rhs = if parts.is_empty() {
        "none()".to_string()
    } else {
        parts.join(" | ")
    };
    vec![format!("-type {name}() :: {rhs}.")]
}

fn ocaml_enum(cx: &Cx, d: &EnumDef, deps: &Deps) -> Vec<String> {
    if !d.variants.iter().all(|variant| deps.variant_ok(variant)) {
        return vec![type_comment(
            cx,
            "enum",
            &d.name.name,
            "跨文件类型声明晚于本文件",
        )];
    }
    let name = lower1(&d.name.name);
    let mut out = vec![format!("type {name} =")];
    if d.variants.is_empty() {
        // OCaml 的和类型至少一个构造器
        out.push("  | Impossible".into());
        return out;
    }
    for variant in &d.variants {
        out.push(ocaml_variant(cx, variant));
    }
    out
}

fn ocaml_variant(cx: &Cx, variant: &VariantDef) -> String {
    let constructor = &variant.name.name;
    match &variant.fields {
        StructKind::Unit => format!("  | {constructor}"),
        StructKind::Named(fields) if fields.is_empty() => format!("  | {constructor}"),
        StructKind::Named(fields) => {
            let body = fields
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    let field_name = field
                        .name
                        .as_ref()
                        .map(|n| snake_lower(&n.name))
                        .unwrap_or_else(|| format!("f{index}"));
                    format!("{field_name} : {}", cx.ty(&field.ty))
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("  | {constructor} of {{ {body} }}")
        }
        StructKind::Tuple(fields) if fields.is_empty() => format!("  | {constructor}"),
        StructKind::Tuple(fields) => {
            let types = fields
                .iter()
                .map(|field| cx.ty(&field.ty))
                .collect::<Vec<_>>()
                .join(" * ");
            format!("  | {constructor} of {types}")
        }
    }
}

fn fsharp_enum(cx: &Cx, d: &EnumDef, deps: &Deps) -> Vec<String> {
    if !d.variants.iter().all(|variant| deps.variant_ok(variant)) {
        return vec![type_comment(
            cx,
            "enum",
            &d.name.name,
            "跨文件类型声明晚于本文件",
        )];
    }
    let name = &d.name.name;
    let mut out = vec![format!("type {name} =")];
    if d.variants.is_empty() {
        out.push("    | Impossible".into());
        return out;
    }
    for variant in &d.variants {
        out.push(fsharp_variant(cx, variant));
    }
    out
}

fn fsharp_variant(cx: &Cx, variant: &VariantDef) -> String {
    let case = &variant.name.name;
    match &variant.fields {
        StructKind::Unit => format!("    | {case}"),
        StructKind::Named(fields) if fields.is_empty() => format!("    | {case}"),
        StructKind::Named(fields) => {
            let body = fields
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    let field_name = field
                        .name
                        .as_ref()
                        .map(|n| capitalize(&n.name))
                        .unwrap_or_else(|| format!("F{index}"));
                    format!("{field_name}: {}", cx.ty(&field.ty))
                })
                .collect::<Vec<_>>()
                .join(" * ");
            format!("    | {case} of {body}")
        }
        StructKind::Tuple(fields) if fields.is_empty() => format!("    | {case}"),
        StructKind::Tuple(fields) => {
            let types = fields
                .iter()
                .map(|field| cx.ty(&field.ty))
                .collect::<Vec<_>>()
                .join(" * ");
            format!("    | {case} of {types}")
        }
    }
}

fn julia_enum(cx: &Cx, d: &EnumDef) -> Vec<String> {
    let name = &d.name.name;
    let mut out = vec![format!("abstract type {name} end")];
    for variant in &d.variants {
        let fields = variant_fields(variant);
        if fields.is_empty() {
            out.push(format!("struct {} <: {name} end", variant.name.name));
            continue;
        }
        out.push(format!("struct {} <: {name}", variant.name.name));
        for (field_name, ty) in fields {
            out.push(format!("    {field_name}::{}", cx.ty(ty)));
        }
        out.push("end".into());
    }
    out
}

/// 变体字段：具名字段直出；元组字段合成 f0/f1…
fn variant_fields(variant: &VariantDef) -> Vec<(String, &Type)> {
    match &variant.fields {
        StructKind::Named(fields) => fields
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
        StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(index, field)| (format!("f{index}"), &field.ty))
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// trait
// ---------------------------------------------------------------------------

fn trait_decl(cx: &Cx, d: &TraitDef, deps: &Deps) -> Vec<String> {
    match cx.id() {
        "erlang" => trait_comment(cx, d),
        "ocaml" => {
            if trait_methods(d)
                .iter()
                .all(|method| deps.method_ok(*method))
            {
                ocaml_trait(cx, d)
            } else {
                trait_comment(cx, d)
            }
        }
        "fsharp" => {
            if trait_methods(d)
                .iter()
                .all(|method| deps.method_ok(*method))
            {
                fsharp_trait(cx, d)
            } else {
                trait_comment(cx, d)
            }
        }
        "julia" => julia_trait(cx, d),
        _ => Vec::new(),
    }
}

/// trait 方法（签名与默认实现同形）
fn trait_methods(d: &TraitDef) -> Vec<&dyn FnLike> {
    d.items
        .iter()
        .filter_map(|item| match item {
            TraitItem::FnSig(f) => Some(f as &dyn FnLike),
            TraitItem::Fn(f) => Some(f as &dyn FnLike),
            _ => None,
        })
        .collect()
}

/// 无静态 trait 的语言（erlang）与「依赖顺序不允许真实接口」的回落形态：
/// 方法契约写成注释（与 dhv-ts traitDecl 的 default 分支同文案）
fn trait_comment(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let mut out = vec![cx.cline(&format!("trait {}（HSL trait）— 方法契约:", d.name.name))];
    for method in trait_methods(d) {
        let params = method
            .params()
            .iter()
            .filter(|param| !is_self(param))
            .map(|param| format!("{}: {}", snake_lower(&param_name(param)), cx.ty(&param.ty)))
            .collect::<Vec<_>>()
            .join(", ");
        let ret = method
            .ret()
            .map(|ty| cx.ty(ty))
            .unwrap_or_else(|| cx.unit().to_string());
        out.push(cx.cline(&format!(
            "  · {}({params}) -> {ret}",
            snake_lower(&method.name().name)
        )));
    }
    out
}

fn ocaml_trait(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let mut out = vec![format!("module type {} = sig", capitalize(&d.name.name))];
    for method in trait_methods(d) {
        out.push(format!(
            "  val {} : {}",
            snake_lower(&method.name().name),
            ocaml_signature(cx, method.params(), method.ret())
        ));
    }
    out.push("end".into());
    out
}

/// OCaml 的 curried 签名：T1 -> T2 -> R（零参方法按 unit -> R；无返回值按 unit）
fn ocaml_signature(cx: &Cx, params: &[Param], ret: Option<&Type>) -> String {
    let mut parts: Vec<String> = params
        .iter()
        .filter(|param| !is_self(param))
        .map(|param| cx.ty(&param.ty))
        .collect();
    if parts.is_empty() {
        parts.push("unit".into());
    }
    parts.push(
        ret.map(|ty| cx.ty(ty))
            .unwrap_or_else(|| cx.unit().to_string()),
    );
    parts.join(" -> ")
}

fn fsharp_trait(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let methods = trait_methods(d);
    if methods.is_empty() {
        return vec![format!("type {} = interface end", d.name.name)];
    }
    let mut out = vec![format!("type {} =", d.name.name)];
    for method in methods {
        out.push(format!(
            "    abstract {} : {}",
            capitalize(&method.name().name),
            fsharp_signature(cx, method.params(), method.ret())
        ));
    }
    out
}

/// F# 的 curried 签名：T1 -> T2 -> R（零参方法按 unit -> R；无返回值按 unit）
fn fsharp_signature(cx: &Cx, params: &[Param], ret: Option<&Type>) -> String {
    let mut parts: Vec<String> = params
        .iter()
        .filter(|param| !is_self(param))
        .map(|param| cx.ty(&param.ty))
        .collect();
    if parts.is_empty() {
        parts.push("unit".into());
    }
    parts.push(
        ret.map(|ty| cx.ty(ty))
            .unwrap_or_else(|| cx.unit().to_string()),
    );
    parts.join(" -> ")
}

fn julia_trait(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let mut out = vec![format!("abstract type {} end", d.name.name)];
    for method in trait_methods(d) {
        out.push(cx.cline(&format!(
            "{}::{} — 由具体类型实现",
            d.name.name,
            snake_lower(&method.name().name)
        )));
    }
    out
}

// ---------------------------------------------------------------------------
// impl
// ---------------------------------------------------------------------------

fn impl_decl(cx: &Cx, d: &ImplDef, deps: &Deps) -> Vec<String> {
    match cx.id() {
        "erlang" => {
            let mut out = impl_comment(cx, d);
            for item in &d.items {
                if let ImplItem::Fn(f) = item {
                    out.extend(erlang_fn(cx, f));
                }
            }
            out
        }
        "ocaml" => {
            let mut out = impl_comment(cx, d);
            for item in &d.items {
                if let ImplItem::Fn(f) = item {
                    out.extend(ocaml_fn(cx, f, deps));
                }
            }
            out
        }
        "fsharp" => {
            let mut out = impl_comment(cx, d);
            for item in &d.items {
                if let ImplItem::Fn(f) = item {
                    out.extend(fsharp_fn(cx, f, deps));
                }
            }
            out
        }
        "julia" => julia_impl(cx, d),
        _ => Vec::new(),
    }
}

fn impl_comment(cx: &Cx, d: &ImplDef) -> Vec<String> {
    let target = cx.ty(&d.self_ty);
    let note = d
        .trait_ty
        .as_ref()
        .map(|ty| format!(" for {}", cx.ty(ty)))
        .unwrap_or_default();
    let mut out = vec![cx.cline(&format!("impl {target}{note} — 方法:"))];
    for item in &d.items {
        if let ImplItem::Fn(f) = item {
            out.push(cx.cline(&format!("  · {}（见围栏 HSL 源）", f.name.name)));
        }
    }
    out
}

/// Julia 的 impl 方法：self 显式为第一个参数（`self::Prompt`）
fn julia_impl(cx: &Cx, d: &ImplDef) -> Vec<String> {
    let self_ty = cx.ty(&d.self_ty);
    let mut out = Vec::new();
    for item in &d.items {
        let ImplItem::Fn(f) = item else { continue };
        let mut params = vec![format!("self::{self_ty}")];
        params.extend(
            f.params
                .iter()
                .filter(|param| !is_self(param))
                .map(|param| format!("{}::{}", snake_lower(&param_name(param)), cx.ty(&param.ty))),
        );
        out.extend(julia_fn_head(cx, f, &params));
    }
    out
}

// ---------------------------------------------------------------------------
// fn
// ---------------------------------------------------------------------------

fn fn_decl(cx: &Cx, f: &FnDef, deps: &Deps) -> Vec<String> {
    match cx.id() {
        "erlang" => erlang_fn(cx, f),
        "ocaml" => ocaml_fn(cx, f, deps),
        "fsharp" => fsharp_fn(cx, f, deps),
        "julia" => {
            let params: Vec<String> = f
                .params
                .iter()
                .filter(|param| !is_self(param))
                .map(|param| format!("{}::{}", snake_lower(&param_name(param)), cx.ty(&param.ty)))
                .collect();
            julia_fn_head(cx, f, &params)
        }
        _ => Vec::new(),
    }
}

fn erlang_fn(cx: &Cx, f: &FnDef) -> Vec<String> {
    let name = snake_lower(&f.name.name);
    let params = f
        .params
        .iter()
        .filter(|param| !is_self(param))
        .map(|param| snake_lower(&param_name(param)))
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        format!("{name}({params}) ->"),
        cx.unimpl("    ", &format!("{name} 未翻译"), Some(f)),
    ]
}

fn ocaml_fn(cx: &Cx, f: &FnDef, deps: &Deps) -> Vec<String> {
    let name = snake_lower(&f.name.name);
    // 依赖项在本次编译中晚于本文件：去掉该参数的类型注解（`open` 不可用，
    // 注解会引用未定义类型；桩体本身不消费参数，诚实退化为无注解绑定）
    let params = f
        .params
        .iter()
        .filter(|param| !is_self(param))
        .map(|param| {
            let name = snake_lower(&param_name(param));
            if deps.type_ok(&param.ty) {
                format!("({name} : {})", cx.ty(&param.ty))
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    let head = if params.is_empty() {
        format!("let {name} =")
    } else {
        format!("let {name} {} =", params.join(" "))
    };
    vec![head, cx.unimpl("  ", &format!("{name} 未翻译"), Some(f))]
}

fn fsharp_fn(cx: &Cx, f: &FnDef, deps: &Deps) -> Vec<String> {
    let name = snake_lower(&f.name.name);
    let params = f
        .params
        .iter()
        .filter(|param| !is_self(param))
        .map(|param| {
            let name = snake_lower(&param_name(param));
            if deps.type_ok(&param.ty) {
                format!("({name} : {})", cx.ty(&param.ty))
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    // 零参函数写成 `let f () = …`：`let f = failwith …` 会落进 F# 值限制（FS0030）
    let head = if params.is_empty() {
        format!("let {name} () =")
    } else {
        format!("let {name} {} =", params.join(" "))
    };
    vec![head, cx.unimpl("    ", &format!("{name} 未翻译"), Some(f))]
}

fn julia_fn_head(cx: &Cx, f: &FnDef, params: &[String]) -> Vec<String> {
    let name = snake_lower(&f.name.name);
    let mut head = format!("function {name}({})", params.join(", "));
    if let Some(ret) = &f.ret {
        head.push_str(&format!("::{}", cx.ty(ret)));
    }
    vec![
        head,
        cx.unimpl("    ", &format!("{name} 未翻译"), Some(f)),
        "end".into(),
    ]
}

// ---------------------------------------------------------------------------
// const / typealias
// ---------------------------------------------------------------------------

fn const_decl(cx: &Cx, d: &ConstDef) -> Vec<String> {
    let value = expr_lit_text(&d.value);
    match cx.id() {
        "erlang" => vec![format!(
            "-define({}, {}).",
            snake_upper(&d.name.name),
            value.unwrap_or_else(|| "undefined".into())
        )],
        "julia" => match value {
            Some(text) => vec![format!("const {} = {text}", snake_upper(&d.name.name))],
            None => vec![cx.cline(&format!(
                "const {}: {} = ?（契约）",
                d.name.name,
                cx.ty(&d.ty)
            ))],
        },
        _ => vec![cx.cline(&format!(
            "const {}: {} = {}（契约）",
            d.name.name,
            cx.ty(&d.ty),
            value.unwrap_or_else(|| "?".into())
        ))],
    }
}

fn type_alias_decl(cx: &Cx, d: &TypeAliasDef, deps: &Deps) -> Vec<String> {
    if !deps.type_ok(&d.ty) {
        return vec![type_comment(
            cx,
            "typealias",
            &d.name.name,
            "跨文件类型声明晚于本文件",
        )];
    }
    match cx.id() {
        "erlang" => vec![format!(
            "-type {}() :: {}.",
            snake_lower(&d.name.name),
            erl_ty(cx, &d.ty)
        )],
        "ocaml" => vec![format!("type {} = {}", lower1(&d.name.name), cx.ty(&d.ty))],
        // F# 的类型引用按原名解析（Cx::ty 不改写自定义类型），定义侧保持同名
        "fsharp" => vec![format!("type {} = {}", d.name.name, cx.ty(&d.ty))],
        "julia" => vec![format!("const {} = {}", d.name.name, cx.ty(&d.ty))],
        _ => Vec::new(),
    }
}

/// 依赖顺序不允许真实类型声明时的诚实回落（注释仍保留项名与原因）
fn type_comment(cx: &Cx, kind: &str, name: &str, reason: &str) -> String {
    cx.cline(&format!("{kind} {name}（{reason}；按契约注释保留）"))
}

/// 表达式字面量原文（与 dhv-ts exprLitText 同规则；非字面量返回 None）
fn expr_lit_text(expr: &Expr) -> Option<String> {
    let ExprKind::Literal(literal) = &expr.kind else {
        return None;
    };
    match &literal.kind {
        LiteralKind::Int { value, .. } => Some(value.to_string()),
        LiteralKind::Float { value, .. } => {
            let text = value.to_string();
            // 整值浮点补 `.0`（rustc E0308 实测：`const M: f64 = 1;`）
            if text.contains(['.', 'e', 'E']) {
                Some(text)
            } else {
                Some(format!("{text}.0"))
            }
        }
        LiteralKind::Bool(value) => Some(value.to_string()),
        LiteralKind::Str { value, .. } => Some(json_string(value)),
        LiteralKind::Char(_) => None,
    }
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// graph（脚手架 = 注释 + 外层围栏源镜像）
// ---------------------------------------------------------------------------

fn graph_decl(cx: &Cx, d: &GraphDef) -> Vec<String> {
    let mut nodes: Vec<String> = Vec::new();
    let mut edges: Vec<String> = Vec::new();
    let mut has_loop = false;
    for stmt in &d.body {
        match stmt {
            GraphStmt::Node(node) => nodes.push(node.name.name.clone()),
            GraphStmt::Edge(edge) => {
                let mut text = edge
                    .endpoints
                    .iter()
                    .map(|endpoint| endpoint.last().name.clone())
                    .collect::<Vec<_>>()
                    .join(" -> ");
                if edge.on.is_some() {
                    text.push_str("（guard）");
                }
                edges.push(text);
            }
            GraphStmt::Stmt(Stmt::Expr { expr, .. }) => {
                if matches!(expr.kind, ExprKind::Loop { .. }) {
                    has_loop = true;
                }
            }
            _ => {}
        }
    }
    let topology = if nodes.is_empty() {
        "(无节点)".to_string()
    } else {
        nodes.join(", ")
    };
    let mut out = vec![
        cx.cline(""),
        cx.cline(&format!(
            "@dhv:generated — graph {} 脚手架 · 不可手改",
            d.name.name
        )),
        cx.cline(&format!("拓扑：{topology}")),
    ];
    for edge in edges {
        out.push(cx.cline(&format!("边：{edge}")));
    }
    out.push(cx.cline(&format!(
        "AgentLoop：{}",
        if has_loop {
            "✓（编译期强制 match 全分支）"
        } else {
            "✗ G-1 违规"
        }
    )));
    out.push(cx.cline(""));
    out
}

// ---------------------------------------------------------------------------
// 类型 / 形参小工具
// ---------------------------------------------------------------------------

/// Erlang 的类型名与字段名必须是小写原子：把 Cx::ty 输出里的用户类型标识符
/// （首字母大写，如 `Prompt` / `WorkStatus`）下沉为 snake_case 并补上类型引用
/// 必需的 `()`（`prompt()`）；跨文件的类型用 `module:type()` 限定。
fn erl_ty(cx: &Cx, ty: &Type) -> String {
    strip_type_args(&lower_type_idents(cx, &cx.ty(ty)))
}

fn lower_type_idents(cx: &Cx, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            push_type_word(cx, &mut out, &mut word);
            out.push(ch);
        }
    }
    push_type_word(cx, &mut out, &mut word);
    out
}

fn push_type_word(cx: &Cx, out: &mut String, word: &mut String) {
    if let Some(first) = word.chars().next() {
        if first.is_ascii_uppercase() {
            let local = format!("{}()", snake_lower(word));
            match cx.homes.get(word) {
                Some(path) if *path != cx.path => {
                    out.push_str(&erl_module_name(&file_stem(path)));
                    out.push(':');
                    out.push_str(&local);
                }
                _ => out.push_str(&local),
            }
        } else {
            out.push_str(word);
        }
    }
    word.clear();
}

/// Erlang 类型参数（`Foo<T>`）：Erlang 无参数化用户类型，去掉实参保留 `foo()`。
/// 映射表产出的内建类型不含尖括号，因此只会命中未映射的自定义泛型。
fn strip_type_args(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn is_self(param: &Param) -> bool {
    matches!(param.kind, ParamKind::Self_(_))
}

fn param_name(param: &Param) -> String {
    match &param.kind {
        ParamKind::Pattern(pattern) => pattern_name(pattern).unwrap_or_else(|| "arg".into()),
        ParamKind::Self_(_) => "self".into(),
    }
}

fn arity(f: &FnDef) -> usize {
    f.params.iter().filter(|param| !is_self(param)).count()
}
