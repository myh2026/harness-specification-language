// ============================================================================
// dhv/src/codegen/contract_tier/typed.rs — 契约层 · 类型化系统语言组
// ----------------------------------------------------------------------------
// Zig / Nim / Crystal / D / VB / Objective-C。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / implDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的
// 文件级前导与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言
// 回落到旧 contract.rs 模板。
//
// 文件级前导（emitFile 的对齐点）：
//   · zig     `const std = @import("std");` + `const T = @import("rel").T;`（跨文件类型）
//   · nim     `import std/[tables, options, json]` + `from <stem> import T`
//   · crystal `require "json"` + `require "./<rel>"`（本地文件必须带 "./" 前缀）
//   · d       `import <stem> : T;`（仅同目录 —— 模块名取决于 -I 根）
//   · vb      `Module Dhv<Stem>`（命名空间级只允许声明；收尾 `End Module`）
//   · objc    `#import <Foundation/Foundation.h>`
//
// 契约层语义：类型 / 签名真实翻译，函数体一律是 `Cx::unimpl` 的「未翻译」标记。
// 各语言官方检查的硬约束（实测）：
//   · zig 把未使用的函数参数判为编译错误 —— 桩体先 `_ = arg;` 逐参数丢弃
//   · d 的和类型没有原生表达 —— 运行期 kind 标签 + 负载字段注释（taggedUnionFallback）
//   · zig 用 union(enum) 表达和类型；nim / crystal / d 的 enum 形态彼此不同
// ============================================================================

use super::{camel, capitalize, lower1, pattern_name, snake_lower, Cx, Emitted, FnLike};
use crate::ast::{
    ConstDef, EnumDef, ExprKind, FieldDef, GenericArg, GraphDef, GraphStmt, ImplDef, ImplItem,
    Item, LiteralKind, ParamKind, Stmt, StructDef, StructKind, TraitDef, TraitItem, Type,
    TypeAliasDef, TypeKind,
};
use std::collections::BTreeMap;
use std::path::Path;

/// 本组已移植的语言
pub(super) const LANGS: &[&str] = &["zig", "nim", "crystal", "d", "vb", "objectivec"];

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
        Item::Fn(d) => fn_decl(cx, d, None),
        Item::Const(d) => const_decl(cx, d),
        Item::TypeAlias(d) => type_alias_decl(cx, d),
        Item::Graph(d) => graph_decl(cx, d),
        // 其余项（macro_rules / 静态资源等）：与 decls.ts 的 emitItem default 同口径
        other => vec![cx.cline(&format!(
            "(dhv: {} {} 不投射为代码)",
            kind_name(other),
            other.name().map_or("?", |n| n.name.as_str())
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
        // zig 没有「选择性导入」语法：跨文件类型一个名字一行（zig build-obj 实测：
        // 未导入的跨文件类型直接 "use of undeclared identifier"）
        "zig" => {
            let mut out = String::from("const std = @import(\"std\");\n");
            for (path, names) in foreign_by_file(cx, item) {
                let rel = relative_posix(&cx.path, &path);
                for name in names {
                    out.push_str(&format!("const {name} = @import(\"{rel}\").{name};\n"));
                }
            }
            out.push('\n');
            out
        }
        "nim" => {
            let mut out = String::from("import std/[tables, options, json]\n");
            for (path, names) in foreign_by_file(cx, item) {
                // 同目录模块名 = 文件名主干；跨目录需要手工路径（与 decls.ts 的 X-5 同口径）
                if dirname(&cx.path) == dirname(&path) {
                    out.push_str(&format!(
                        "from {} import {}\n",
                        file_stem(&path),
                        names.join(", ")
                    ));
                }
            }
            out.push('\n');
            out
        }
        "crystal" => {
            let mut out = String::from("require \"json\"\n");
            for (path, _) in foreign_by_file(cx, item) {
                let rel = relative_posix(&cx.path, &path);
                // 本地文件必须带 "./" 前缀：裸名走 lib 搜索路径，编译期找不到
                let rel = rel.strip_suffix(".cr").unwrap_or(rel.as_str());
                out.push_str(&format!("require \"./{rel}\"\n"));
            }
            out.push('\n');
            out
        }
        "d" => {
            let mut out = String::new();
            for (path, names) in foreign_by_file(cx, item) {
                // 模块名取决于 -I 根：只有同目录（主干 = 模块名）可以确定地生成导入
                if dirname(&cx.path) == dirname(&path) {
                    out.push_str(&format!(
                        "import {} : {};\n",
                        file_stem(&path),
                        names.join(", ")
                    ));
                }
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out
        }
        // 命名空间级不允许独立语句（只允许 Module / Class 声明）—— 整文件包进 Module
        "vb" => format!("Module {}\n\n", vb_module_name(&cx.stem)),
        "objectivec" => {
            // 引用别的类的签名 / 属性只需要前向声明（指针成员）：@class 放在围栏之外
            // 的文件前导里。Objective-C 的值语义只覆盖标量 —— 结构体 / 枚举都是
            // NSObject 子类，签名里必须是指针（Action *）
            let mut out = String::from("#import <Foundation/Foundation.h>\n");
            let names = objc_custom_names(cx, item);
            if !names.is_empty() {
                out.push_str(&format!("\n@class {};\n", names.join(", ")));
            }
            out.push('\n');
            out
        }
        _ => String::new(),
    }
}

fn postscript(cx: &Cx) -> String {
    match cx.id() {
        "vb" => "\nEnd Module\n".to_string(),
        _ => String::new(),
    }
}

/// 本项引用、且投射到别的文件的类型，按目标文件分组（文件路径升序；组内类型名升序，
/// 与 dhv-ts importHeaderForTypeDeps 的按源分组规则同构）
fn foreign_by_file(cx: &Cx, item: &Item) -> Vec<(String, Vec<String>)> {
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, path) in cx.foreign_types(item) {
        by_file.entry(path).or_default().push(name);
    }
    by_file.into_iter().collect()
}

/// 目标文件相对导入方文件所在目录的路径（posix 分隔符；`@import` / `require` 用）
fn relative_posix(from: &str, to: &str) -> String {
    let from = from.replace('\\', "/");
    let to = to.replace('\\', "/");
    let from_parts: Vec<&str> = from.split('/').collect();
    let to_parts: Vec<&str> = to.split('/').collect();
    let from_dir = &from_parts[..from_parts.len().saturating_sub(1)];
    let mut common = 0;
    while common < from_dir.len()
        && common + 1 < to_parts.len()
        && from_dir[common] == to_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_dir.len() {
        parts.push("..".to_string());
    }
    for part in &to_parts[common..] {
        parts.push((*part).to_string());
    }
    parts.join("/")
}

fn dirname(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

fn file_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// VB 模块名 `Dhv<Stem PascalCase>`：前缀防与顶层类型名碰撞；非标识符字符剔除
fn vb_module_name(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    format!("Dhv{}", capitalize(&cleaned))
}

// ---------------------------------------------------------------------------
// Objective-C 类型（与 decls.ts 的 objcType / objcCustomNames 同规则）
// ---------------------------------------------------------------------------

/// 类型表里有没有这个名字（内建映射类型 vs 自定义类型的分界）
fn is_mapped_type(cx: &Cx, head: &str) -> bool {
    crate::langs::type_map_for(cx.id())
        .iter()
        .any(|(key, _)| *key == head)
}

/// Objective-C 类型串 + 是否对象类型（决定属性用 strong 还是 assign）。
/// 自定义类型（结构体 / 枚举投射成的 NSObject 子类）在签名里是指针；Option / Result /
/// Box 在 Objective-C 没有对应容器，退化为内层类型。
fn objc_type(cx: &Cx, ty: &Type) -> (String, bool) {
    match &ty.kind {
        TypeKind::Path(p) => {
            let head = p
                .path
                .segments
                .first()
                .map(|s| s.name.as_str())
                .unwrap_or_default();
            if matches!(head, "Option" | "Result" | "Box") {
                if let Some(GenericArg::Type(inner)) = p.generic_args.first() {
                    return objc_type(cx, inner);
                }
            }
            if !is_mapped_type(cx, head) {
                let name = p
                    .path
                    .segments
                    .last()
                    .map(|s| s.name.as_str())
                    .unwrap_or(head);
                return (format!("{name} *"), true);
            }
            let text = cx.ty(ty);
            let object = text.contains('*') || text.trim() == "id";
            (text, object)
        }
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => objc_type(cx, inner),
        _ => {
            let text = cx.ty(ty);
            let object = text.contains('*');
            (text, object)
        }
    }
}

/// 声明引用的自定义类型名（需要 `@class` 前向声明；内建映射类型与标量不算）
fn objc_custom_names(cx: &Cx, item: &Item) -> Vec<String> {
    let mut names: Vec<String> = crate::codegen::type_refs(item)
        .into_iter()
        .filter(|name| {
            name.chars().next().is_some_and(char::is_uppercase) && !is_mapped_type(cx, name)
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// 单个类型里引用的自定义类型名（struct 字段的前向声明用）
fn objc_custom_names_of(cx: &Cx, ty: &Type) -> Vec<String> {
    let mut names = Vec::new();
    collect_custom(cx, ty, &mut names);
    names
}

fn collect_custom(cx: &Cx, ty: &Type, out: &mut Vec<String>) {
    match &ty.kind {
        TypeKind::Path(p) => {
            let head = p
                .path
                .segments
                .first()
                .map(|s| s.name.as_str())
                .unwrap_or_default();
            if !is_mapped_type(cx, head) {
                if let Some(last) = p.path.segments.last() {
                    out.push(last.name.clone());
                }
            }
            for arg in &p.generic_args {
                if let GenericArg::Type(inner) = arg {
                    collect_custom(cx, inner, out);
                }
            }
        }
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => collect_custom(cx, inner, out),
        TypeKind::Tuple(items) => items.iter().for_each(|t| collect_custom(cx, t, out)),
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => collect_custom(cx, elem, out),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 字段表（与 decls.ts 的 variantFields / FieldDef 同口径）
// ---------------------------------------------------------------------------

/// 结构体的具名字段（元组 / 单元结构体不进声明表）
fn named_fields(kind: &StructKind) -> Vec<(String, &Type)> {
    match kind {
        StructKind::Named(fields) => fields.iter().map(field_pair).collect(),
        StructKind::Tuple(_) | StructKind::Unit => Vec::new(),
    }
}

/// 枚举变体字段：具名直出；元组变体合成 f0/f1…（保证负载不丢失）
fn payload_fields(kind: &StructKind) -> Vec<(String, &Type)> {
    match kind {
        StructKind::Named(fields) => fields.iter().map(field_pair).collect(),
        StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(i, f)| (format!("f{i}"), &f.ty))
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

fn field_pair(f: &FieldDef) -> (String, &Type) {
    let name = f
        .name
        .as_ref()
        .map_or_else(|| "arg".into(), |n| n.name.clone());
    (name, &f.ty)
}

/// `name: type` 列表（注释契约 / 负载展示共用）
fn typed_list(cx: &Cx, fields: &[(String, &Type)]) -> String {
    fields
        .iter()
        .map(|(name, ty)| format!("{name}: {}", cx.ty(ty)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 形参表（self 由调用方过滤 —— 契约层的自由函数不带接收者）
fn param_pairs(cx: &Cx, f: &dyn FnLike) -> Vec<(String, String)> {
    f.params()
        .iter()
        .filter_map(|param| match &param.kind {
            ParamKind::Pattern(pat) => Some((
                pattern_name(pat).unwrap_or_else(|| "arg".into()),
                cx.ty(&param.ty),
            )),
            ParamKind::Self_(_) => None,
        })
        .collect()
}

// ============================================================================
// struct
// ============================================================================

fn struct_decl(cx: &Cx, d: &StructDef) -> Vec<String> {
    let name = &d.name.name;
    let fields = named_fields(&d.kind);
    match cx.id() {
        "zig" => {
            let mut out = vec![format!("pub const {name} = struct {{")];
            for (field, ty) in &fields {
                out.push(format!("    {field}: {},", cx.ty(ty)));
            }
            out.push("};".to_string());
            out
        }
        "nim" => {
            let mut out = vec!["type".to_string(), format!("  {name}* = object")];
            for (field, ty) in &fields {
                out.push(format!("    {field}* : {}", cx.ty(ty)));
            }
            out
        }
        "crystal" => {
            let mut out = vec![format!("class {name}")];
            for (field, ty) in &fields {
                out.push(format!("  property {field} : {}", cx.ty(ty)));
            }
            let init = fields
                .iter()
                .map(|(field, ty)| format!("@{field} : {}", cx.ty(ty)))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("  def initialize({init}); end"));
            out.push("end".to_string());
            out
        }
        "d" => {
            let mut out = vec![format!("struct {name} {{")];
            for (field, ty) in &fields {
                out.push(format!("    {} {field};", cx.ty(ty)));
            }
            out.push("}".to_string());
            out
        }
        "vb" => {
            let mut out = vec![format!("Public Structure {name}")];
            for (field, ty) in &fields {
                out.push(format!("    Public {} As {}", capitalize(field), cx.ty(ty)));
            }
            out.push("End Structure".to_string());
            out
        }
        "objectivec" => {
            // 自定义类型是指针成员，先 @class 前向声明；标量属性用 assign
            // （strong 用在标量上是编译错误 —— clang 实测）
            let mut out: Vec<String> = Vec::new();
            let mut fwd: Vec<String> = fields
                .iter()
                .flat_map(|(_, ty)| objc_custom_names_of(cx, ty))
                .collect();
            fwd.sort();
            fwd.dedup();
            if !fwd.is_empty() {
                out.push(format!("@class {};", fwd.join(", ")));
            }
            out.push(format!("@interface {name} : NSObject"));
            for (field, ty) in &fields {
                let (text, object) = objc_type(cx, ty);
                let attr = if object { "strong" } else { "assign" };
                out.push(format!("@property (nonatomic, {attr}) {text} {field};"));
            }
            out.push("@end".to_string());
            out
        }
        _ => Vec::new(),
    }
}

// ============================================================================
// enum（和类型）
// ============================================================================

fn enum_decl(cx: &Cx, d: &EnumDef) -> Vec<String> {
    match cx.id() {
        // zig：和类型 = union(enum)；无负载变体是不带负载的 tag
        "zig" => {
            let mut out = vec![format!("pub const {} = union(enum) {{", d.name.name)];
            for v in &d.variants {
                let fields = payload_fields(&v.fields);
                if fields.is_empty() {
                    out.push(format!("    {},", v.name.name));
                } else {
                    let body = fields
                        .iter()
                        .map(|(field, ty)| format!("{field}: {}", cx.ty(ty)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push(format!("    {}: struct {{ {body} }},", v.name.name));
                }
            }
            out.push("};".to_string());
            out
        }
        // nim：判别式枚举 + case object（各变体负载在 of 分支里）
        "nim" => {
            let name = &d.name.name;
            let mut out = vec!["type".to_string(), format!("  {name}Kind* = enum")];
            for v in &d.variants {
                out.push(format!("    k{}", v.name.name));
            }
            out.push(format!("  {name}* = object"));
            out.push(format!("    case kind*: {name}Kind"));
            for v in &d.variants {
                let fields = payload_fields(&v.fields);
                if fields.is_empty() {
                    continue;
                }
                out.push(format!("    of k{}:", v.name.name));
                for (field, ty) in &fields {
                    out.push(format!("      {field}* : {}", cx.ty(ty)));
                }
            }
            out.push("    else:".to_string());
            out.push("      discard".to_string());
            out
        }
        // crystal：抽象基类 + 每个变体一个子类（property + initialize）
        "crystal" => {
            let name = &d.name.name;
            let mut out = vec![format!("abstract class {name}; end")];
            for v in &d.variants {
                let fields = payload_fields(&v.fields);
                out.push(format!("class {} < {name}", v.name.name));
                for (field, ty) in &fields {
                    out.push(format!("  property {field} : {}", cx.ty(ty)));
                }
                if !fields.is_empty() {
                    let init = fields
                        .iter()
                        .map(|(field, _)| format!("@{field}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push(format!("  def initialize({init}); end"));
                }
                out.push("end".to_string());
            }
            out
        }
        // d：无原生和类型 —— 运行期 kind 标签 + 负载字段（taggedUnionFallback 的 d 分支）
        "d" => d_tagged_union(cx, d),
        // vb / objectivec：契约注释 + 各语言的运行期约定（taggedUnionFallback）
        _ => {
            let mut out = enum_contract_lines(cx, d);
            match cx.id() {
                "vb" => out.push(cx.cline(&format!(
                    "{}: kind 标签 + 负载字段的运行期对象",
                    d.name.name
                ))),
                "objectivec" => {
                    out.push(format!("@interface {} : NSObject", d.name.name));
                    out.push("@property (nonatomic, copy) NSString *kind;".to_string());
                    out.push("@end".to_string());
                }
                _ => {}
            }
            out
        }
    }
}

/// 和类型契约头（`enum X（HSL 和类型）— <lang> 契约:` + 各变体 + 运行期标签约定）
fn enum_contract_lines(cx: &Cx, d: &EnumDef) -> Vec<String> {
    let mut out = vec![cx.cline(&format!(
        "enum {}（HSL 和类型）— {} 契约:",
        d.name.name, cx.lang.name
    ))];
    for v in &d.variants {
        let fields = payload_fields(&v.fields);
        let payload = if fields.is_empty() {
            String::new()
        } else {
            format!(" {{ {} }}", typed_list(cx, &fields))
        };
        out.push(cx.cline(&format!("  | {}{payload}", v.name.name)));
    }
    out.push(cx.cline("运行期约定：值携带 kind 标签（字符串）+ 负载字段"));
    out
}

/// d：`struct Name { enum Kind { … } Kind kind; … }`（负载字段按 kind 生效）
fn d_tagged_union(cx: &Cx, d: &EnumDef) -> Vec<String> {
    let name = &d.name.name;
    let mut out = enum_contract_lines(cx, d);
    out.push(format!("struct {name} {{"));
    let kinds = d
        .variants
        .iter()
        .map(|v| lower1(&v.name.name))
        .collect::<Vec<_>>()
        .join(", ");
    out.push(format!("    enum Kind {{ {kinds} }}"));
    out.push("    Kind kind;".to_string());
    let mut all_fields: Vec<String> = Vec::new();
    for v in &d.variants {
        for (field, _) in payload_fields(&v.fields) {
            if !all_fields.contains(&field) {
                all_fields.push(field);
            }
        }
    }
    for field in all_fields {
        out.push(format!("    // {field}: 负载字段（按 kind 生效）"));
    }
    out.push("}".to_string());
    out
}

// ============================================================================
// trait
// ============================================================================

/// trait 的方法项（与 decls.ts 的 methods 过滤同口径：只取 fn / sig，跳过关联常量与别名）
fn trait_methods(d: &TraitDef) -> Vec<&dyn FnLike> {
    d.items
        .iter()
        .filter_map(|item| match item {
            TraitItem::FnSig(f) => Some(f as &dyn FnLike),
            TraitItem::Fn(f) => Some(f as &dyn FnLike),
            TraitItem::Const(_) | TraitItem::TypeAlias(_) => None,
        })
        .collect()
}

fn trait_decl(cx: &Cx, d: &TraitDef) -> Vec<String> {
    let methods = trait_methods(d);
    // crystal：trait = module + abstract def（无类型形参 —— Crystal 的抽象方法不宣告类型）
    if cx.id() == "crystal" {
        let mut out = vec![format!("module {}", d.name.name)];
        for method in methods {
            let params = method
                .params()
                .iter()
                .filter(|param| !matches!(param.kind, ParamKind::Self_(_)))
                .map(|param| match &param.kind {
                    ParamKind::Pattern(pat) => pattern_name(pat).unwrap_or_else(|| "arg".into()),
                    ParamKind::Self_(_) => "self".into(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("  abstract def {}({params})", method.name().name));
        }
        out.push("end".to_string());
        return out;
    }
    let mut out = vec![cx.cline(&format!("trait {}（HSL trait）— 方法契约:", d.name.name))];
    for method in methods {
        out.push(cx.cline(&method_contract(cx, method)));
    }
    out
}

/// trait 方法：`  · name(param: T, …) -> R`
fn method_contract(cx: &Cx, f: &dyn FnLike) -> String {
    let params = param_pairs(cx, f)
        .iter()
        .map(|(name, ty)| format!("{name}: {ty}"))
        .collect::<Vec<_>>()
        .join(", ");
    let ret = f
        .ret()
        .map(|t| format!(" -> {}", cx.ty(t)))
        .unwrap_or_default();
    format!("  · {}({params}){ret}", f.name().name)
}

// ============================================================================
// impl
// ============================================================================

fn impl_decl(cx: &Cx, d: &ImplDef) -> Vec<String> {
    let type_name = type_path_text(&d.self_ty);
    let trait_note = d
        .trait_ty
        .as_ref()
        .map(|t| format!(" for {}", type_path_text(t)))
        .unwrap_or_default();
    out_impl(cx, d, &type_name, &trait_note)
}

fn out_impl(cx: &Cx, d: &ImplDef, type_name: &str, trait_note: &str) -> Vec<String> {
    let mut out = vec![cx.cline(&format!("impl {type_name}{trait_note} — 方法:"))];
    let methods = d
        .items
        .iter()
        .filter_map(|item| match item {
            ImplItem::Fn(f) => Some(f),
            _ => None,
        })
        .collect::<Vec<_>>();
    for method in &methods {
        out.push(cx.cline(&format!("  · {}（见围栏 HSL 源）", method.name.name)));
    }
    // 契约层没有方法宿主：impl 方法按自由函数投射（与 decls.ts 的 implDecl default 同口径）
    for method in &methods {
        out.extend(fn_decl(cx, *method, Some(type_name)));
    }
    out
}

fn type_path_text(t: &Type) -> String {
    match &t.kind {
        crate::ast::TypeKind::Path(p) => p
            .path
            .segments
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join("::"),
        crate::ast::TypeKind::Paren(inner) | crate::ast::TypeKind::Ref { inner, .. } => {
            type_path_text(inner)
        }
        _ => "Self".to_string(),
    }
}

// ============================================================================
// fn
// ============================================================================

fn fn_decl(cx: &Cx, f: &impl FnLike, self_type: Option<&str>) -> Vec<String> {
    let name = &f.name().name;
    // 桩体的项名：方法带类型前缀（与 decls.ts 的 fenceName 同规则）
    let what = match self_type {
        Some(owner) => format!("{owner}_{name} 未翻译"),
        None => format!("{name} 未翻译"),
    };
    let params = param_pairs(cx, f);
    let args = params
        .iter()
        .map(|(param, ty)| format!("{param}: {ty}"))
        .collect::<Vec<_>>()
        .join(", ");
    let ret = f.ret().map(|t| cx.ty(t));
    match cx.id() {
        "zig" => {
            let ret = ret.map_or_else(|| " void".to_string(), |t| format!(" {t}"));
            let mut out = vec![format!("pub fn {name}({args}){ret} {{")];
            // zig 把未使用的函数参数判为编译错误 —— 桩体显式丢弃参数
            for (param, _) in &params {
                out.push(format!("    _ = {param};"));
            }
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
            out
        }
        "nim" => {
            // Nim 官方命名风格是 camelCase：`--styleCheck:error` 下 snake_case 的
            // proc 名直接判定为错误（nim check 实测），因此这里按目标语言约定改名
            let nim_name = camel(name);
            let ret = ret.map_or_else(String::new, |t| format!(": {t}"));
            vec![
                format!("proc {nim_name}*({args}){ret} ="),
                cx.unimpl("  ", &what, None),
            ]
        }
        // Crystal 是 end 结尾的块语言：花括号函数体是语法错误（crystal build 实测）。
        // 类型限定必须写成 `name : Type`（冒号前要有空格，crystal 解析器硬性要求）
        "crystal" => {
            let ret = ret.map_or_else(String::new, |t| format!(" : {t}"));
            let args = params
                .iter()
                .map(|(param, ty)| format!("{param} : {ty}"))
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                format!("def {name}({args}){ret}"),
                cx.unimpl("  ", &what, None),
                "end".to_string(),
            ]
        }
        "d" => {
            let ret = ret.unwrap_or_else(|| "void".to_string());
            let args = params
                .iter()
                .map(|(param, ty)| format!("{ty} {param}"))
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                format!("{ret} {name}({args}) {{"),
                cx.unimpl("    ", &what, None),
                "}".to_string(),
            ]
        }
        "vb" => {
            let ret = ret.unwrap_or_else(|| "Object".to_string());
            let args = params
                .iter()
                .map(|(param, ty)| format!("ByVal {param} As {ty}"))
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                format!("Function {}({args}) As {ret}", capitalize(name)),
                cx.unimpl("    ", &what, None),
                "End Function".to_string(),
            ]
        }
        "objectivec" => {
            // 不加 static：契约函数在文件里没有调用点，-Wunused-function 在
            // -Wall -Werror 下判错。自定义类型形参 / 返回值是指针（Action *）。
            let (ret, _) = match f.ret() {
                Some(ty) => objc_type(cx, ty),
                None => ("void".to_string(), false),
            };
            let args = f
                .params()
                .iter()
                .filter_map(|param| match &param.kind {
                    ParamKind::Pattern(pat) => {
                        let pname = pattern_name(pat).unwrap_or_else(|| "arg".into());
                        Some(format!("{} {pname}", objc_type(cx, &param.ty).0))
                    }
                    ParamKind::Self_(_) => None,
                })
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                format!("{ret} {name}({args}) {{"),
                cx.unimpl("    ", &what, None),
                "}".to_string(),
            ]
        }
        _ => Vec::new(),
    }
}

// ============================================================================
// const / typealias
// ============================================================================

fn const_decl(cx: &Cx, d: &ConstDef) -> Vec<String> {
    let ty = cx.ty(&d.ty);
    let val = expr_lit_text(cx, d);
    match cx.id() {
        "vb" => vec![format!(
            "Const {} As {ty} = {}",
            d.name.name,
            val.unwrap_or_else(|| "Nothing".to_string())
        )],
        _ => vec![cx.cline(&format!(
            "const {}: {ty} = {}（契约）",
            d.name.name,
            val.unwrap_or_else(|| "?".to_string())
        ))],
    }
}

/// 字面量原文（与 decls.ts 的 exprLitText 同规则：整值浮点补 `.0`，字符串加引号，
/// 非字面量 / char 落空值）
fn expr_lit_text(cx: &Cx, d: &ConstDef) -> Option<String> {
    let ExprKind::Literal(lit) = &d.value.kind else {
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

fn type_alias_decl(cx: &Cx, d: &TypeAliasDef) -> Vec<String> {
    let ty = cx.ty(&d.ty);
    match cx.id() {
        "zig" => vec![format!("pub const {} = {ty};", d.name.name)],
        "nim" => vec![format!("type {}* = {ty}", d.name.name)],
        "d" => vec![format!("alias {} = {ty};", d.name.name)],
        _ => vec![cx.cline(&format!("typealias {} = {ty}", d.name.name))],
    }
}

// ============================================================================
// graph
// ============================================================================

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
    let topology = if nodes.is_empty() {
        "(无节点)".to_string()
    } else {
        nodes.join(", ")
    };
    let mut out = vec![
        cx.cline(""),
        cx.cline(&format!("@dhv:generated — graph {name} 脚手架 · 不可手改")),
        cx.cline(&format!("拓扑：{topology}")),
    ];
    for edge in &edges {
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
    // 尺度（monolith / microkernel）是文件级 CodegenContext 信息，契约层的 Cx 取不到 ——
    // 两种尺度的落点都如实写进注释（dhv-ts 按 ctx.scale 二选一）
    out.push(cx.cline(
        "节点 → 函数 / Plugin 实现；边 → 直接调用 / 事件总线订阅（尺度见 HSL 源 scale 声明）",
    ));
    out.push(cx.cline(&format!(
        "{}_run：节点局部化 + AgentLoop + 全分支 match（见围栏 HSL）",
        snake_lower(name)
    )));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        FnDef, FnSig, GenericParams, Ident, Param, ParamKind, Path, PathType, Pattern, PatternKind,
        Span, TypeKind, VariantDef,
    };

    fn cx(lang: &str, stem: &str) -> Cx {
        Cx::for_test(lang, stem)
    }

    fn ident(name: &str) -> Ident {
        Ident::new(name, Span::default())
    }

    fn path_ty(name: &str) -> Type {
        Type {
            kind: TypeKind::Path(PathType {
                path: Path {
                    leading_colon: false,
                    segments: vec![ident(name)],
                    span: Span::default(),
                },
                generic_args: Vec::new(),
            }),
            span: Span::default(),
        }
    }

    fn field(name: &str, ty: &str) -> FieldDef {
        FieldDef {
            attrs: Vec::new(),
            name: Some(ident(name)),
            ty: path_ty(ty),
            span: Span::default(),
        }
    }

    fn param(name: &str, ty: &str) -> Param {
        Param {
            kind: ParamKind::Pattern(Pattern {
                kind: PatternKind::Ident {
                    mutable: false,
                    name: ident(name),
                    sub: None,
                },
                span: Span::default(),
            }),
            ty: path_ty(ty),
            span: Span::default(),
        }
    }

    fn struct_item(name: &str, fields: Vec<FieldDef>) -> Item {
        Item::Struct(StructDef {
            attrs: Vec::new(),
            name: ident(name),
            generics: GenericParams::default(),
            kind: StructKind::Named(fields),
            span: Span::default(),
        })
    }

    fn variant(name: &str, fields: StructKind) -> VariantDef {
        VariantDef {
            attrs: Vec::new(),
            name: ident(name),
            fields,
            discriminant: None,
            span: Span::default(),
        }
    }

    fn enum_item(name: &str, variants: Vec<VariantDef>) -> Item {
        Item::Enum(EnumDef {
            attrs: Vec::new(),
            name: ident(name),
            generics: GenericParams::default(),
            variants,
            span: Span::default(),
        })
    }

    fn fn_item(name: &str, params: Vec<Param>, ret: Option<Type>) -> Item {
        Item::Fn(FnDef {
            attrs: Vec::new(),
            is_async: false,
            name: ident(name),
            generics: GenericParams::default(),
            params,
            ret,
            where_clause: Vec::new(),
            body: None,
            span: Span::default(),
        })
    }

    fn body_of(lang: &str, item: &Item) -> String {
        emit_item(&cx(lang, "unit"), item)
            .expect("typed 组不应报错")
            .body
    }

    #[test]
    fn zig_shapes_are_container_declarations() {
        let strukt = body_of(
            "zig",
            &struct_item("Prompt", vec![field("system", "String")]),
        );
        assert_eq!(
            strukt,
            "pub const Prompt = struct {\n    system: []const u8,\n};"
        );
        // 和类型 = union(enum)：tuple 变体合成 f0，unit 变体是裸 tag
        let e = enum_item(
            "Action",
            vec![
                variant("Stop", StructKind::Unit),
                variant("Respond", StructKind::Tuple(vec![field("text", "String")])),
            ],
        );
        let text = body_of("zig", &e);
        assert!(text.contains("pub const Action = union(enum) {"), "{text}");
        assert!(
            text.contains("    Respond: struct { f0: []const u8 },"),
            "{text}"
        );
        assert!(text.contains("    Stop,"), "{text}");
        // 桩体先丢弃每个形参（zig 未使用参数 = 编译错误），再返回错误
        let f = fn_item("clamp", vec![param("lo", "i64")], Some(path_ty("i64")));
        let text = body_of("zig", &f);
        assert!(text.starts_with("pub fn clamp(lo: i64) i64 {"), "{text}");
        assert!(
            text.contains("    _ = lo;\n    return error.DhvContract;"),
            "{text}"
        );
    }

    #[test]
    fn nim_shapes_use_object_case() {
        let e = enum_item(
            "Action",
            vec![
                variant("CallTool", StructKind::Named(vec![field("name", "String")])),
                variant("Stop", StructKind::Unit),
            ],
        );
        let text = body_of("nim", &e);
        assert!(
            text.contains("type\n  ActionKind* = enum\n    kCallTool\n    kStop"),
            "{text}"
        );
        assert!(
            text.contains("  Action* = object\n    case kind*: ActionKind"),
            "{text}"
        );
        assert!(
            text.contains("    of kCallTool:\n      name* : string"),
            "{text}"
        );
        let f = fn_item(
            "describe",
            vec![param("action", "Action")],
            Some(path_ty("String")),
        );
        let text = body_of("nim", &f);
        assert!(
            text.starts_with("proc describe*(action: Action): string ="),
            "{text}"
        );
        assert!(
            text.contains("  raise newException(CatchableError, \"dhv: describe 未翻译"),
            "{text}"
        );
    }

    #[test]
    fn crystal_shapes_are_end_terminated() {
        let strukt = body_of(
            "crystal",
            &struct_item("Prompt", vec![field("system", "String")]),
        );
        assert_eq!(
            strukt,
            "class Prompt\n  property system : String\n  def initialize(@system : String); end\nend"
        );
        // trait = module + abstract def（形参不带类型）
        let trait_item = Item::Trait(TraitDef {
            attrs: Vec::new(),
            name: ident("Worker"),
            generics: GenericParams::default(),
            supertraits: Vec::new(),
            items: vec![TraitItem::FnSig(FnSig {
                is_async: false,
                name: ident("work"),
                generics: GenericParams::default(),
                params: vec![param("input", "String")],
                ret: Some(path_ty("String")),
                span: Span::default(),
            })],
            span: Span::default(),
        });
        let text = body_of("crystal", &trait_item);
        assert_eq!(text, "module Worker\n  abstract def work(input)\nend");
        // 函数体是 end 块，缩进 2 空格（crystal tool format 口径）；类型限定冒号前有空格
        let f = fn_item("clamp", vec![param("lo", "i64")], Some(path_ty("i64")));
        let text = body_of("crystal", &f);
        assert!(
            text.starts_with("def clamp(lo : Int64) : Int64\n  raise \""),
            "{text}"
        );
        assert!(text.ends_with("\nend"), "{text}");
    }

    #[test]
    fn d_enum_is_a_tagged_struct_not_enum_class() {
        let e = enum_item(
            "Action",
            vec![
                variant("CallTool", StructKind::Named(vec![field("name", "String")])),
                variant("Stop", StructKind::Unit),
            ],
        );
        let text = body_of("d", &e);
        assert!(text.contains("struct Action {"), "{text}");
        assert!(text.contains("    enum Kind { callTool, stop }"), "{text}");
        assert!(text.contains("    Kind kind;"), "{text}");
        assert!(
            text.contains("    // name: 负载字段（按 kind 生效）"),
            "{text}"
        );
        assert!(!text.contains("enum class"), "{text}");
        // 函数：返回类型前置 + throw 桩体（无分号丢失）
        let f = fn_item("clamp", vec![param("lo", "i64")], Some(path_ty("i64")));
        let text = body_of("d", &f);
        assert!(text.starts_with("long clamp(long lo) {"), "{text}");
        assert!(text.contains("throw new Exception(\""), "{text}");
    }

    #[test]
    fn vb_file_is_wrapped_in_a_module() {
        let item = struct_item("Prompt", vec![field("system", "String")]);
        let emitted = emit_item(&cx("vb", "Prompt"), &item).expect("typed 组不应报错");
        assert_eq!(emitted.preamble, "Module DhvPrompt\n\n");
        assert_eq!(emitted.postscript, "\nEnd Module\n");
        assert_eq!(
            emitted.body,
            "Public Structure Prompt\n    Public System As String\nEnd Structure"
        );
        let f = fn_item("clamp", vec![param("lo", "i64")], Some(path_ty("i64")));
        let text = body_of("vb", &f);
        assert!(
            text.starts_with(
                "Function Clamp(ByVal lo As Long) As Long\n    Throw New NotImplementedException(\""
            ),
            "{text}"
        );
        assert!(text.ends_with("\nEnd Function"), "{text}");
    }

    #[test]
    fn objectivec_shapes_use_foundation_interfaces() {
        let item = struct_item("Prompt", vec![field("system", "String")]);
        let emitted = emit_item(&cx("objectivec", "Prompt"), &item).expect("typed 组不应报错");
        assert_eq!(emitted.preamble, "#import <Foundation/Foundation.h>\n\n");
        assert_eq!(
            emitted.body,
            "@interface Prompt : NSObject\n@property (nonatomic, strong) NSString * system;\n@end"
        );
        // 标量属性用 assign（strong 用在标量上是编译错误）；自定义类型字段是指针 +
        // @class 前向声明
        let item = struct_item(
            "Token",
            vec![field("ok", "bool"), field("action", "Action")],
        );
        let text = body_of("objectivec", &item);
        assert!(text.contains("@class Action;"), "{text}");
        assert!(
            text.contains("@property (nonatomic, assign) BOOL ok;"),
            "{text}"
        );
        assert!(
            text.contains("@property (nonatomic, strong) Action * action;"),
            "{text}"
        );
        // 函数：不加 static（-Wall -Werror 的 -Wunused-function）；自定义类型形参 / 返回值
        // 是指针
        let f = fn_item(
            "clamp",
            vec![param("lo", "i64"), param("action", "Action")],
            Some(path_ty("i64")),
        );
        let text = body_of("objectivec", &f);
        assert!(
            text.starts_with("int64_t clamp(int64_t lo, Action * action) {"),
            "{text}"
        );
        assert!(
            text.contains("@throw [NSException exceptionWithName:@\"DhvContract\""),
            "{text}"
        );
    }

    #[test]
    fn cross_file_types_are_wired_per_language() {
        let item = fn_item(
            "describe",
            vec![param("action", "Action")],
            Some(path_ty("String")),
        );
        let mut c = cx("zig", "describe");
        c.path = "gen/zig/describe.zig".into();
        c.homes.insert("Action".into(), "gen/zig/action.zig".into());
        let emitted = emit_item(&c, &item).expect("typed 组不应报错");
        assert!(
            emitted
                .preamble
                .contains("const Action = @import(\"action.zig\").Action;"),
            "{}",
            emitted.preamble
        );
        let mut c = cx("d", "describe");
        c.path = "gen/d/describe.d".into();
        c.homes.insert("Action".into(), "gen/d/action.d".into());
        let emitted = emit_item(&c, &item).expect("typed 组不应报错");
        assert!(
            emitted.preamble.contains("import action : Action;"),
            "{}",
            emitted.preamble
        );
    }

    #[test]
    fn unimpl_message_is_present_in_every_language() {
        let f = fn_item("f", Vec::new(), None);
        for lang in LANGS {
            let text = body_of(lang, &f);
            assert!(text.contains("f 未翻译"), "{lang}: {text}");
        }
    }
}
