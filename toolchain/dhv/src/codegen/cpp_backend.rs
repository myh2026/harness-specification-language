//! C++ backend (Logic tier) — type mapping + full function body translation
//! C++ is a Tier 1 Harness core language. This backend generates C++17 code.
//! struct → struct; enum → enum class / std::variant;
//! fn → free function; trait → pure virtual base class (abstract);
//! impl → class methods; const → constexpr; graph → 拓扑注释（logic 级）
//!
//! 跨文件类型按全程序 AST 原地内联（`ctx.find_item`，ODR 兼容）：被签名 / 模式
//! 引用、但未单独投射到本文件的类型必须在本 TU 内可见 —— 与 dhv-ts emit.ts 的
//! `emitTypeDeclOnly` 兜底同思路。
//!
//! 语句翻译覆盖：let / if / if-let / match / while / while-let / for / loop /
//! return / break / continue / 赋值与表达式语句。无法诚实翻译的构造回退 contract
//! 桩（抛 std::runtime_error），绝不输出半截错误代码。

use std::collections::BTreeSet;

use crate::ast::*;
use crate::codegen::{type_refs, CodegenBackend, CodegenContext};

pub struct CppBackend;

impl CodegenBackend for CppBackend {
    fn lang(&self) -> &'static str {
        "cpp"
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        let mut out = String::new();
        out.push_str(&format!(
            "// {}\n",
            crate::sourcemap::generated_header("cpp")
        ));
        out.push_str(CPP_INCLUDES);
        let info = CppInfo::from_ctx(ctx);
        let deps = inline_type_deps(ctx, item);
        if !deps.is_empty() {
            out.push_str(
                "// ---- 跨文件类型依赖（未单独投射，按全程序 AST 内联声明；ODR 兼容）----\n",
            );
            for dep in deps {
                out.push_str(&cpp_type_decl(dep));
            }
        }
        out.push_str(&cpp_helper_preamble());
        match item {
            Item::Struct(s) => out.push_str(&cpp_struct(s)),
            Item::Enum(e) => out.push_str(&cpp_enum(e)),
            Item::Trait(t) => out.push_str(&cpp_trait(t)),
            Item::Fn(f) => out.push_str(&cpp_fn(f, ctx, &info)),
            Item::Graph(g) => out.push_str(&cpp_graph(g, ctx)),
            Item::Impl(imp) => out.push_str(&cpp_impl(imp, ctx, &info)),
            Item::Const(c) => out.push_str(&cpp_const(c)),
            Item::TypeAlias(a) => out.push_str(&cpp_typealias(a)),
            _ => {
                return Err(format!(
                    "cpp 后端暂不支持 {}",
                    crate::ast::item_kind_name(item)
                ))
            }
        }
        Ok(out)
    }
}

const CPP_INCLUDES: &str = concat!(
    "#include <algorithm>\n",
    "#include <array>\n",
    "#include <cstdint>\n",
    "#include <format>\n",
    "#include <functional>\n",
    "#include <iostream>\n",
    "#include <optional>\n",
    "#include <stdexcept>\n",
    "#include <string>\n",
    "#include <unordered_map>\n",
    "#include <unordered_set>\n",
    "#include <variant>\n",
    "#include <vector>\n",
);

/// 运行期助手（每个 TU 独立实例化；inline / template 不产生重定义）
fn cpp_helper_preamble() -> String {
    let mut out = String::new();
    out.push_str("// @dhv:generated — 运行期助手（不可手改，下次编译覆盖）\n");
    out.push_str("#ifndef DHV_SOME_HELPER\n");
    out.push_str("#define DHV_SOME_HELPER\n");
    out.push_str("template <typename T>\n");
    out.push_str("std::optional<T> _dhvSome(const T& v) {\n");
    out.push_str("  return std::optional<T>(v);\n");
    out.push_str("}\n");
    out.push_str("#endif\n");
    out.push_str("#ifndef DHV_POP_HELPER\n");
    out.push_str("#define DHV_POP_HELPER\n");
    out.push_str("template <typename T>\n");
    out.push_str("std::optional<T> _dhvPop(std::vector<T>& v) {\n");
    out.push_str("  if (v.empty()) return std::nullopt;\n");
    out.push_str("  T x = v.back();\n");
    out.push_str("  v.pop_back();\n");
    out.push_str("  return x;\n");
    out.push_str("}\n");
    out.push_str("template <typename T>\n");
    out.push_str("std::optional<T> _dhvVecGet(const std::vector<T>& v, int64_t i) {\n");
    out.push_str("  if (i < 0 || static_cast<size_t>(i) >= v.size()) return std::nullopt;\n");
    out.push_str("  return v[static_cast<size_t>(i)];\n");
    out.push_str("}\n");
    out.push_str("#endif\n");
    out
}

// ────────────────────────────────────────────────────────────────
// 全程序类型信息（模式 → C++ 形态）
// ────────────────────────────────────────────────────────────────

#[derive(Default)]
struct CppInfo {
    /// 带数据枚举的全部变体名（std::variant 的替代类型）
    data_variants: BTreeSet<String>,
    /// 无数据枚举的全部变体名（enum class 的枚举值）
    unit_variants: BTreeSet<String>,
}

impl CppInfo {
    fn from_ctx(ctx: &CodegenContext) -> Self {
        let mut info = CppInfo::default();
        for item in &ctx.all_items {
            let item = match item {
                Item::Export(exp) => &exp.item,
                other => other,
            };
            let Item::Enum(e) = item else { continue };
            let has_data = e
                .variants
                .iter()
                .any(|v| !matches!(v.fields, StructKind::Unit));
            for v in &e.variants {
                if has_data {
                    info.data_variants.insert(v.name.name.clone());
                } else {
                    info.unit_variants.insert(v.name.name.clone());
                }
            }
        }
        info
    }
}

fn cpp_builtin(name: &str) -> bool {
    matches!(
        name,
        "bool"
            | "String"
            | "str"
            | "char"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "Vec"
            | "HashMap"
            | "HashSet"
            | "Option"
            | "Result"
            | "Box"
            | "Self"
    )
}

/// 被项签名 / 模式引用、但未在本文件声明的类型：按全程序 AST 取声明并内联。
fn inline_type_deps<'a>(ctx: &'a CodegenContext, item: &Item) -> Vec<&'a Item> {
    let mut out: Vec<&'a Item> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    if let Some(name) = item.name() {
        visited.insert(name.name.clone());
    }
    for name in type_refs(item) {
        collect_type_dep(ctx, &name, &mut visited, &mut out);
    }
    out
}

fn collect_type_dep<'a>(
    ctx: &'a CodegenContext,
    name: &str,
    visited: &mut BTreeSet<String>,
    out: &mut Vec<&'a Item>,
) {
    if cpp_builtin(name) || !visited.insert(name.to_string()) {
        return;
    }
    let Some(found) = ctx.find_item(name) else {
        return;
    };
    let item = match found {
        Item::Export(exp) => &exp.item,
        other => other,
    };
    if !matches!(
        item,
        Item::Struct(_) | Item::Enum(_) | Item::Trait(_) | Item::TypeAlias(_)
    ) {
        return;
    }
    for dep in type_refs(item) {
        collect_type_dep(ctx, &dep, visited, out);
    }
    out.push(item);
}

fn cpp_type_decl(item: &Item) -> String {
    match item {
        Item::Struct(s) => cpp_struct(s),
        Item::Enum(e) => cpp_enum(e),
        Item::Trait(t) => cpp_trait(t),
        Item::TypeAlias(a) => cpp_typealias(a),
        _ => String::new(),
    }
}

// ────────────────────────────────────────────────────────────────
// Item-level emitters
// ────────────────────────────────────────────────────────────────

/// struct → struct with public fields
fn cpp_struct(s: &StructDef) -> String {
    let mut out = format!("struct {} {{\n", cpp_ident(&s.name.name));
    match &s.kind {
        StructKind::Named(fields) => {
            for f in fields {
                let name = f
                    .name
                    .as_ref()
                    .map(|n| cpp_ident(&n.name))
                    .unwrap_or_else(|| "_".into());
                // 值初始化：契约 struct 的字段在桩函数体里不会被赋值，裸声明会让
                // cppcheck 报 uninitMemberVarNoCtor（真实警告，非 style）
                out.push_str(&format!("  {} {}{{}};\n", cpp_type(&f.ty), name));
            }
        }
        StructKind::Tuple(fields) => {
            for (i, f) in fields.iter().enumerate() {
                out.push_str(&format!("  {} _{}{{}};\n", cpp_type(&f.ty), i));
            }
        }
        StructKind::Unit => {}
    }
    out.push_str("};\n\n");
    out
}

/// enum → unit: enum class X : int; data: struct variants + std::variant
fn cpp_enum(e: &EnumDef) -> String {
    let mut out = String::new();
    let has_data = e
        .variants
        .iter()
        .any(|v| !matches!(&v.fields, StructKind::Unit));
    let name = cpp_ident(&e.name.name);
    if !has_data {
        out.push_str(&format!("enum class {} : int {{\n", name));
        for (i, v) in e.variants.iter().enumerate() {
            let comma = if i < e.variants.len() - 1 { "," } else { "" };
            out.push_str(&format!("  {}{}\n", cpp_ident(&v.name.name), comma));
        }
        out.push_str("};\n\n");
    } else {
        for v in &e.variants {
            let vname = cpp_ident(&v.name.name);
            match &v.fields {
                StructKind::Unit => out.push_str(&format!("struct {} {{}};\n", vname)),
                StructKind::Named(fields) => {
                    out.push_str(&format!("struct {} {{\n", vname));
                    for f in fields {
                        let fname = f
                            .name
                            .as_ref()
                            .map(|n| cpp_ident(&n.name))
                            .unwrap_or_else(|| "_".into());
                        out.push_str(&format!("  {} {}{{}};\n", cpp_type(&f.ty), fname));
                    }
                    out.push_str("};\n");
                }
                StructKind::Tuple(fields) => {
                    out.push_str(&format!("struct {} {{\n", vname));
                    for (i, f) in fields.iter().enumerate() {
                        out.push_str(&format!("  {} _{}{{}};\n", cpp_type(&f.ty), i));
                    }
                    out.push_str("};\n");
                }
            }
        }
        let variant_types = e
            .variants
            .iter()
            .map(|v| cpp_ident(&v.name.name))
            .collect::<Vec<_>>();
        out.push_str(&format!(
            "using {} = std::variant<{}>;\n\n",
            name,
            variant_types.join(", ")
        ));
    }
    out
}

/// trait → abstract base class with pure virtual methods
fn cpp_trait(t: &TraitDef) -> String {
    let mut out = format!("class {} {{\n", cpp_ident(&t.name.name));
    out.push_str(" public:\n");
    for ti in &t.items {
        match ti {
            TraitItem::FnSig(sig) => {
                let params = sig
                    .params
                    .iter()
                    .filter_map(cpp_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = sig
                    .ret
                    .as_ref()
                    .map(cpp_type)
                    .unwrap_or_else(|| "void".into());
                out.push_str(&format!(
                    "  virtual {} {}({}) = 0;\n",
                    ret,
                    cpp_ident(&sig.name.name),
                    params
                ));
            }
            TraitItem::Fn(f) => {
                let ret = f
                    .ret
                    .as_ref()
                    .map(cpp_type)
                    .unwrap_or_else(|| "void".into());
                let params = f
                    .params
                    .iter()
                    .filter_map(cpp_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!(
                    "  virtual {} {}({}) {{}}\n",
                    ret,
                    cpp_ident(&f.name.name),
                    params
                ));
            }
            TraitItem::Const(c) => {
                out.push_str(&format!(
                    "  static constexpr {} {} = {};\n",
                    cpp_type(&c.ty),
                    cpp_ident(&c.name.name),
                    emit_expr_cpp(&c.value, &CppInfo::default())
                ));
            }
            TraitItem::TypeAlias(a) => {
                out.push_str(&format!(
                    "  using {} = {};\n",
                    cpp_ident(&a.name.name),
                    cpp_type(&a.ty)
                ));
            }
        }
    }
    out.push_str(&format!(
        "  virtual ~{}() = default;\n",
        cpp_ident(&t.name.name)
    ));
    out.push_str("};\n\n");
    out
}

/// fn → free function
fn cpp_fn(f: &FnDef, ctx: &CodegenContext, info: &CppInfo) -> String {
    let params = f
        .params
        .iter()
        .filter_map(cpp_param)
        .collect::<Vec<_>>()
        .join(", ");
    let ret = f
        .ret
        .as_ref()
        .map(cpp_type)
        .unwrap_or_else(|| "void".into());
    let Some(body) = &f.body else {
        return format!("{} {}({});\n\n", ret, cpp_ident(&f.name.name), params);
    };
    let mut out = format!("{} {}({}) {{\n", ret, cpp_ident(&f.name.name), params);
    if cpp_body_unsupported(body, ctx).is_some() {
        out.push_str(&cpp_contract_body(f));
    } else {
        out.push_str(&emit_block_cpp(body, 1, TailMode::Return, info));
    }
    out.push_str("}\n\n");
    out
}

/// graph → logic 级只保留拓扑注释（与 dhv-ts 的 contract 形态一致）
fn cpp_graph(g: &GraphDef, ctx: &CodegenContext) -> String {
    format!(
        "// graph {} — scale: {:?}；graph 语句在 logic 级不生成执行骨架\n\n",
        g.name.name, ctx.scale
    )
}

/// impl → class methods (non-trait: class declaration; trait impl: override methods)
fn cpp_impl(imp: &ImplDef, ctx: &CodegenContext, info: &CppInfo) -> String {
    let mut out = String::new();
    let self_type = cpp_type(&imp.self_ty);
    if let Some(trait_ty) = &imp.trait_ty {
        out.push_str(&format!(
            "// impl {} for {}\n",
            cpp_type(trait_ty),
            self_type
        ));
    } else {
        out.push_str(&format!("// impl for {}\n", self_type));
    }
    for ii in &imp.items {
        match ii {
            ImplItem::Fn(f) => {
                let params = f
                    .params
                    .iter()
                    .filter_map(cpp_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = f
                    .ret
                    .as_ref()
                    .map(cpp_type)
                    .unwrap_or_else(|| "void".into());
                out.push_str(&format!(
                    "{} {}::{}({}) {{\n",
                    ret,
                    self_type,
                    cpp_ident(&f.name.name),
                    params
                ));
                if let Some(body) = &f.body {
                    if cpp_body_unsupported(body, ctx).is_some() {
                        out.push_str(&cpp_contract_body(f));
                    } else {
                        out.push_str(&emit_block_cpp(body, 1, TailMode::Return, info));
                    }
                } else {
                    out.push_str("  throw std::runtime_error(\"dhv: 无函数体\");\n");
                }
                out.push_str("}\n\n");
            }
            ImplItem::Const(c) => {
                out.push_str(&format!(
                    "constexpr {} {}::{} = {};\n\n",
                    cpp_type(&c.ty),
                    self_type,
                    cpp_ident(&c.name.name),
                    emit_expr_cpp(&c.value, info)
                ));
            }
            ImplItem::TypeAlias(a) => {
                out.push_str(&format!(
                    "using {}::{} = {};\n\n",
                    self_type,
                    cpp_ident(&a.name.name),
                    cpp_type(&a.ty)
                ));
            }
        }
    }
    out
}

/// const → constexpr
fn cpp_const(c: &ConstDef) -> String {
    format!(
        "constexpr {} {} = {};\n\n",
        cpp_type(&c.ty),
        cpp_ident(&c.name.name),
        emit_expr_cpp(&c.value, &CppInfo::default())
    )
}

/// typealias → using alias
fn cpp_typealias(a: &TypeAliasDef) -> String {
    format!(
        "using {} = {};\n\n",
        cpp_ident(&a.name.name),
        cpp_type(&a.ty)
    )
}

// ────────────────────────────────────────────────────────────────
// Type mapping
// ────────────────────────────────────────────────────────────────

/// C++17 type mapping (aligns with dhv-ts registry.ts TypeMap for cpp)
fn cpp_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => {
            let name = p
                .path
                .segments
                .last()
                .map(|s| s.name.clone())
                .unwrap_or_default();
            match name.as_str() {
                "bool" => "bool".into(),
                "String" | "str" => "std::string".into(),
                "char" => "char".into(),
                "i8" => "int8_t".into(),
                "i16" => "int16_t".into(),
                "i32" => "int32_t".into(),
                "i64" => "int64_t".into(),
                "i128" => "__int128".into(),
                "u8" => "uint8_t".into(),
                "u16" => "uint16_t".into(),
                "u32" => "uint32_t".into(),
                "u64" => "uint64_t".into(),
                "u128" => "unsigned __int128".into(),
                "usize" => "size_t".into(),
                "isize" => "intptr_t".into(),
                "f32" => "float".into(),
                "f64" => "double".into(),
                "Vec" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(cpp_generic)
                        .unwrap_or_else(|| "int".into());
                    format!("std::vector<{}>", elem)
                }
                "HashMap" => {
                    let (k, v) = cpp_two_generics(&p.generic_args);
                    format!("std::unordered_map<{}, {}>", k, v)
                }
                "HashSet" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(cpp_generic)
                        .unwrap_or_else(|| "int".into());
                    format!("std::unordered_set<{}>", elem)
                }
                "Option" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(cpp_generic)
                        .unwrap_or_else(|| "int".into());
                    format!("std::optional<{}>", elem)
                }
                "Result" => {
                    let (ok, _err) = cpp_two_generics(&p.generic_args);
                    ok // C++ doesn't have Result; emit Ok type
                }
                "Box" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(cpp_generic)
                        .unwrap_or_else(|| "int".into());
                    format!("std::unique_ptr<{}>", elem)
                }
                other => cpp_ident(other),
            }
        }
        TypeKind::Ref {
            inner, mutable: _, ..
        } => cpp_type(inner),
        TypeKind::Tuple(elems) => {
            format!(
                "std::tuple<{}>",
                elems.iter().map(cpp_type).collect::<Vec<_>>().join(", ")
            )
        }
        TypeKind::Array { elem, len } => {
            let sz = match &len.kind {
                ConstArgKind::Literal(lit) => match &lit.kind {
                    LiteralKind::Int { value, .. } => value.to_string(),
                    _ => String::from("0"),
                },
                _ => String::from("0"),
            };
            format!("std::array<{}, {}>", cpp_type(elem), sz)
        }
        TypeKind::Slice(elem) => format!("std::vector<{}>", cpp_type(elem)),
        TypeKind::FnPtr { params, ret } => {
            let ps: Vec<String> = params.iter().map(cpp_type).collect();
            let r = ret
                .as_ref()
                .map(|t| cpp_type(t))
                .unwrap_or_else(|| String::from("void"));
            format!("std::function<{}({})>", r, ps.join(", "))
        }
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "auto".into(),
        TypeKind::Paren(inner) => cpp_type(inner),
        TypeKind::Never => "void".into(),
    }
}

fn cpp_generic(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => cpp_type(t),
        GenericArg::Const(c) => match &c.kind {
            ConstArgKind::Literal(lit) => lit.raw.clone(),
            ConstArgKind::Block(_) => "0".into(),
        },
    }
}

fn cpp_two_generics(args: &[GenericArg]) -> (String, String) {
    let mut it = args.iter();
    let first = it.next().map(cpp_generic).unwrap_or_else(|| "int".into());
    let second = it.next().map(cpp_generic).unwrap_or_else(|| "int".into());
    (first, second)
}

/// 聚合类型按 const 引用传参（HSL 参数不可变；避免 clang-tidy
/// performance-unnecessary-value-param）。标量 / Option / 用户枚举照旧按值。
fn cpp_param(p: &Param) -> Option<String> {
    match &p.kind {
        ParamKind::Self_(_) => None,
        ParamKind::Pattern(pat) => {
            let name = match &pat.kind {
                PatternKind::Ident { name, .. } => cpp_ident(&name.name),
                _ => "arg".into(),
            };
            let ty = cpp_type(&p.ty);
            let aggregate = match &p.ty.kind {
                TypeKind::Path(path) if path.path.segments.len() == 1 => matches!(
                    path.path.segments[0].name.as_str(),
                    "String" | "Vec" | "HashMap" | "HashSet"
                ),
                _ => false,
            };
            if aggregate {
                Some(format!("const {}& {}", ty, name))
            } else {
                Some(format!("{} {}", ty, name))
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────
// C++ keyword avoidance
// ────────────────────────────────────────────────────────────────

const CPP_KW: &[&str] = &[
    "alignas",
    "alignof",
    "and",
    "and_eq",
    "asm",
    "auto",
    "bitand",
    "bitor",
    "bool",
    "break",
    "case",
    "catch",
    "char",
    "char8_t",
    "char16_t",
    "char32_t",
    "class",
    "compl",
    "concept",
    "const",
    "consteval",
    "constexpr",
    "constinit",
    "const_cast",
    "continue",
    "co_await",
    "co_return",
    "co_yield",
    "decltype",
    "default",
    "delete",
    "do",
    "double",
    "dynamic_cast",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "false",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "not",
    "not_eq",
    "nullptr",
    "operator",
    "or",
    "or_eq",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "requires",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "static_assert",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "thread_local",
    "throw",
    "true",
    "try",
    "typedef",
    "typeid",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "wchar_t",
    "while",
    "xor",
    "xor_eq",
];

/// Suffix C++ keywords with underscore to avoid conflicts
fn cpp_ident(name: &str) -> String {
    if CPP_KW.contains(&name) {
        format!("{}_", name)
    } else {
        name.to_string()
    }
}

fn cpp_path(p: &Path) -> String {
    p.segments
        .iter()
        .map(|s| cpp_ident(&s.name))
        .collect::<Vec<_>>()
        .join("::")
}

// ────────────────────────────────────────────────────────────────
// 可翻译性判定 —— 无法诚实翻译的构造整函数回退 contract 桩
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum CppPos {
    /// 值位置（表达式结果被使用）
    Value,
    /// 语句 / 尾位置（if / match / block 可直接展开成语句）
    Control,
}

fn cpp_body_unsupported(body: &BlockExpr, ctx: &CodegenContext) -> Option<String> {
    cpp_block_unsupported(body, ctx, CppPos::Control)
}

fn cpp_block_unsupported(block: &BlockExpr, ctx: &CodegenContext, tail: CppPos) -> Option<String> {
    for stmt in &block.stmts {
        if let Some(reason) = cpp_stmt_unsupported(stmt, ctx) {
            return Some(reason);
        }
    }
    block
        .tail
        .as_ref()
        .and_then(|e| cpp_expr_unsupported(e, ctx, tail))
}

fn cpp_stmt_unsupported(stmt: &Stmt, ctx: &CodegenContext) -> Option<String> {
    match stmt {
        Stmt::Let(l) => cpp_pattern_unsupported(&l.pattern, ctx).or_else(|| {
            l.init
                .as_ref()
                .and_then(|e| cpp_expr_unsupported(e, ctx, CppPos::Value))
        }),
        Stmt::Expr { expr, .. } => {
            let pos = if cpp_control_expr(expr) {
                CppPos::Control
            } else {
                CppPos::Value
            };
            cpp_expr_unsupported(expr, ctx, pos)
        }
        Stmt::Item(_) | Stmt::Empty(_) => None,
    }
}

fn cpp_control_expr(expr: &Expr) -> bool {
    matches!(
        &expr.kind,
        ExprKind::If { .. }
            | ExprKind::IfLet { .. }
            | ExprKind::Match { .. }
            | ExprKind::While { .. }
            | ExprKind::WhileLet { .. }
            | ExprKind::For { .. }
            | ExprKind::Loop { .. }
            | ExprKind::Block(_)
    )
}

fn cpp_expr_unsupported(expr: &Expr, ctx: &CodegenContext, pos: CppPos) -> Option<String> {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) => None,
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Assign { lhs, rhs }
        | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            cpp_expr_unsupported(lhs, ctx, CppPos::Value)
                .or_else(|| cpp_expr_unsupported(rhs, ctx, CppPos::Value))
        }
        ExprKind::Unary { operand, .. } => cpp_expr_unsupported(operand, ctx, CppPos::Value),
        ExprKind::Call { callee, args } => cpp_expr_unsupported(callee, ctx, CppPos::Value)
            .or_else(|| {
                args.iter()
                    .find_map(|a| cpp_expr_unsupported(a, ctx, CppPos::Value))
            }),
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if cpp_method_needs_helper(&method.name) {
                return Some(format!("方法 `{}` 需要运行期助手", method.name));
            }
            cpp_expr_unsupported(receiver, ctx, CppPos::Value).or_else(|| {
                args.iter()
                    .find_map(|a| cpp_expr_unsupported(a, ctx, CppPos::Value))
            })
        }
        ExprKind::Field { base, .. } => cpp_expr_unsupported(base, ctx, CppPos::Value),
        ExprKind::Index { base, index } => cpp_expr_unsupported(base, ctx, CppPos::Value)
            .or_else(|| cpp_expr_unsupported(index, ctx, CppPos::Value)),
        ExprKind::Slice { .. } => Some("切片表达式".into()),
        ExprKind::Range(_) => Some("范围表达式".into()),
        ExprKind::Try(_) => Some("`?` 错误传播".into()),
        ExprKind::Await(_) => Some("await".into()),
        ExprKind::Cast { expr: inner, .. } => cpp_expr_unsupported(inner, ctx, CppPos::Value),
        ExprKind::Closure { .. } => Some("闭包".into()),
        ExprKind::If { cond, then, else_ } => {
            if pos == CppPos::Value {
                return Some("if 作为子表达式".into());
            }
            cpp_expr_unsupported(cond, ctx, CppPos::Value)
                .or_else(|| cpp_block_unsupported(then, ctx, CppPos::Control))
                .or_else(|| else_.as_deref().and_then(|e| cpp_else_unsupported(e, ctx)))
        }
        ExprKind::IfLet {
            pattern,
            expr: cond,
            then,
            else_,
        } => {
            if pos == CppPos::Value {
                return Some("if let 作为子表达式".into());
            }
            cpp_pattern_unsupported(pattern, ctx)
                .or_else(|| cpp_expr_unsupported(cond, ctx, CppPos::Value))
                .or_else(|| cpp_block_unsupported(then, ctx, CppPos::Control))
                .or_else(|| else_.as_deref().and_then(|e| cpp_else_unsupported(e, ctx)))
        }
        ExprKind::Match { scrutinee, arms } => {
            if pos == CppPos::Value {
                return Some("match 作为子表达式".into());
            }
            cpp_expr_unsupported(scrutinee, ctx, CppPos::Value).or_else(|| {
                arms.iter().find_map(|arm| {
                    cpp_pattern_unsupported(&arm.pattern, ctx)
                        .or_else(|| {
                            arm.guard
                                .as_ref()
                                .and_then(|g| cpp_expr_unsupported(g, ctx, CppPos::Value))
                        })
                        .or_else(|| cpp_expr_unsupported(&arm.body, ctx, CppPos::Control))
                })
            })
        }
        ExprKind::Loop { .. }
        | ExprKind::While { .. }
        | ExprKind::WhileLet { .. }
        | ExprKind::For { .. } => {
            if pos == CppPos::Value {
                return Some("循环作为子表达式".into());
            }
            match &expr.kind {
                ExprKind::While { cond, body, .. } => {
                    cpp_expr_unsupported(cond, ctx, CppPos::Value)
                        .or_else(|| cpp_block_unsupported(body, ctx, CppPos::Control))
                }
                ExprKind::WhileLet {
                    pattern,
                    expr: scrut,
                    body,
                    ..
                } => cpp_pattern_unsupported(pattern, ctx)
                    .or_else(|| cpp_expr_unsupported(scrut, ctx, CppPos::Value))
                    .or_else(|| cpp_block_unsupported(body, ctx, CppPos::Control)),
                ExprKind::For {
                    pattern,
                    iter,
                    body,
                    ..
                } => cpp_pattern_unsupported(pattern, ctx)
                    .or_else(|| cpp_expr_unsupported(iter, ctx, CppPos::Value))
                    .or_else(|| cpp_block_unsupported(body, ctx, CppPos::Control)),
                ExprKind::Loop { body, .. } => cpp_block_unsupported(body, ctx, CppPos::Control),
                _ => None,
            }
        }
        ExprKind::Block(block) => {
            if pos == CppPos::Value {
                Some("块作为子表达式".into())
            } else {
                cpp_block_unsupported(block, ctx, CppPos::Control)
            }
        }
        ExprKind::AsyncBlock { .. } => Some("async 块".into()),
        ExprKind::Break { label, value } => {
            if label.is_some() || value.is_some() {
                Some("带标签 / 值的 break".into())
            } else {
                None
            }
        }
        ExprKind::Continue { label } => {
            if label.is_some() {
                Some("带标签的 continue".into())
            } else {
                None
            }
        }
        ExprKind::Return(value) => value
            .as_deref()
            .and_then(|v| cpp_expr_unsupported(v, ctx, CppPos::Value)),
        ExprKind::Tuple(items) | ExprKind::Array(items) => items
            .iter()
            .find_map(|e| cpp_expr_unsupported(e, ctx, CppPos::Value)),
        ExprKind::ArrayRepeat { elem, count } => cpp_expr_unsupported(elem, ctx, CppPos::Value)
            .or_else(|| cpp_expr_unsupported(count, ctx, CppPos::Value)),
        ExprKind::Struct { fields, spread, .. } => {
            if spread.is_some() {
                return Some("结构体展开".into());
            }
            fields.iter().find_map(|f| {
                f.value
                    .as_ref()
                    .and_then(|v| cpp_expr_unsupported(v, ctx, CppPos::Value))
            })
        }
        ExprKind::Macro { path, .. } => {
            let name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            if matches!(
                name,
                "println" | "print" | "eprintln" | "format" | "dbg" | "vec"
            ) {
                None
            } else {
                Some(format!("宏 `{name}!`"))
            }
        }
        ExprKind::Native(block) => {
            if block.lang.name == "cpp" {
                None
            } else {
                Some("非 cpp 的 native 块".into())
            }
        }
    }
}

fn cpp_else_unsupported(else_: &Expr, ctx: &CodegenContext) -> Option<String> {
    match &else_.kind {
        ExprKind::Block(block) => cpp_block_unsupported(block, ctx, CppPos::Control),
        ExprKind::If { .. } | ExprKind::IfLet { .. } => {
            cpp_expr_unsupported(else_, ctx, CppPos::Control)
        }
        _ => cpp_expr_unsupported(else_, ctx, CppPos::Value),
    }
}

fn cpp_method_needs_helper(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "and_then"
            | "filter"
            | "or"
            | "unwrap_or_else"
            | "expect"
            | "ok_or"
            | "first"
            | "last"
            | "insert"
            | "remove"
            | "keys"
            | "values"
            | "split"
            | "split_whitespace"
            | "lines"
            | "join"
            | "replace"
            | "repeat"
            | "trim"
            | "to_lowercase"
            | "to_uppercase"
            | "chars"
            | "char_count"
            | "parse"
            | "starts_with"
            | "ends_with"
            | "contains_key"
    )
}

fn cpp_pattern_unsupported(pat: &Pattern, ctx: &CodegenContext) -> Option<String> {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Rest | PatternKind::Literal(_) => None,
        PatternKind::Ident { sub: Some(sub), .. } => cpp_pattern_unsupported(sub, ctx),
        PatternKind::Ident { sub: None, .. } => None,
        PatternKind::Tuple { .. } => Some("元组模式".into()),
        PatternKind::Range { .. } => Some("范围模式".into()),
        PatternKind::Or(pats) => {
            if pats.iter().any(cpp_pattern_has_bind) {
                return Some("带绑定的 or 模式".into());
            }
            pats.iter().find_map(|p| cpp_pattern_unsupported(p, ctx))
        }
        PatternKind::Path(p) => cpp_path_pattern_unsupported(p, ctx),
        PatternKind::TupleStruct { path, elems, .. } => {
            if let Some(reason) = cpp_path_pattern_unsupported(path, ctx) {
                return Some(reason);
            }
            let last = path.last().name.as_str();
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option = root == "Option"
                || (path.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option {
                if elems.len() != 1 {
                    return Some("Option 模式载荷数量异常".into());
                }
                return cpp_pattern_unsupported(&elems[0], ctx);
            }
            for elem in elems {
                if cpp_pattern_has_bind(elem) && !matches!(&elem.kind, PatternKind::Ident { .. }) {
                    return Some("嵌套元组变体模式".into());
                }
                if let Some(reason) = cpp_pattern_unsupported(elem, ctx) {
                    return Some(reason);
                }
            }
            None
        }
        PatternKind::Struct { path, fields, .. } => {
            if let Some(reason) = cpp_path_pattern_unsupported(path, ctx) {
                return Some(reason);
            }
            for f in fields {
                let Some(inner) = &f.pattern else { continue };
                if !matches!(
                    &inner.kind,
                    PatternKind::Ident { .. } | PatternKind::Wildcard
                ) {
                    return Some("结构体变体字段的嵌套模式".into());
                }
                if let Some(reason) = cpp_pattern_unsupported(inner, ctx) {
                    return Some(reason);
                }
            }
            None
        }
    }
}

fn cpp_path_pattern_unsupported(path: &Path, ctx: &CodegenContext) -> Option<String> {
    let last = path.last().name.as_str();
    if path.segments.len() == 1 {
        if last == "None" || last == "Some" {
            return None;
        }
        if last == "Ok" || last == "Err" {
            return Some("Result 模式".into());
        }
        return None;
    }
    let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
    if root == "Option" {
        return None;
    }
    if root == "Result" || last == "Ok" || last == "Err" {
        return Some("Result 模式".into());
    }
    match ctx.find_item(root) {
        Some(Item::Enum(_)) | Some(Item::Export(_)) => None,
        Some(Item::Struct(_)) => Some("普通结构体模式".into()),
        _ => Some(format!("未知类型 `{root}` 的模式")),
    }
}

fn cpp_pattern_has_bind(pat: &Pattern) -> bool {
    match &pat.kind {
        PatternKind::Ident { .. } => true,
        PatternKind::TupleStruct { elems, .. } => elems.iter().any(cpp_pattern_has_bind),
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().any(cpp_pattern_has_bind)
        }
        PatternKind::Struct { fields, .. } => fields
            .iter()
            .any(|f| f.pattern.as_ref().is_some_and(cpp_pattern_has_bind)),
        PatternKind::Range { lo, hi, .. } => cpp_pattern_has_bind(lo) || cpp_pattern_has_bind(hi),
        PatternKind::Literal(_)
        | PatternKind::Path(_)
        | PatternKind::Wildcard
        | PatternKind::Rest => false,
    }
}

fn cpp_contract_body(f: &FnDef) -> String {
    let mut out = String::new();
    for p in &f.params {
        if let ParamKind::Pattern(pat) = &p.kind {
            if let PatternKind::Ident { name, .. } = &pat.kind {
                out.push_str(&format!("  (void){};\n", cpp_ident(&name.name)));
            }
        }
    }
    out.push_str(&format!(
        "  throw std::runtime_error(\n      \"dhv: {} 未翻译 — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 \"\n      \"dhv-ts 或 dhv 编译\");\n",
        f.name.name
    ));
    out
}

// ────────────────────────────────────────────────────────────────
// 语句 / 表达式翻译
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailMode {
    /// 块尾 → return（函数体 / 分支值）
    Return,
    /// 块尾 → 表达式语句（循环体）
    Stmt,
}

fn emit_block_cpp(block: &BlockExpr, indent: usize, mode: TailMode, info: &CppInfo) -> String {
    let pad = "  ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let(l) => out.push_str(&emit_let_cpp(l, &pad, info)),
            Stmt::Expr { expr, .. } => out.push_str(&emit_stmt_expr_cpp(expr, indent, info)),
            Stmt::Empty(_) | Stmt::Item(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        match mode {
            TailMode::Return => out.push_str(&emit_tail_cpp(tail, indent, info)),
            TailMode::Stmt => {
                if cpp_control_expr(tail) {
                    out.push_str(&emit_stmt_expr_cpp(tail, indent, info));
                } else {
                    out.push_str(&format!("{}(void)({});\n", pad, emit_expr_cpp(tail, info)));
                }
            }
        }
    }
    out
}

fn emit_let_cpp(l: &LetStmt, pad: &str, info: &CppInfo) -> String {
    let name = match &l.pattern.kind {
        PatternKind::Ident { name, .. } => cpp_ident(&name.name),
        _ => "_v".into(),
    };
    match &l.init {
        Some(init) => {
            let decl = match &l.ty {
                Some(ty) => cpp_type(ty),
                None => "auto".into(),
            };
            let mut out = format!(
                "{}{} {} = {};\n",
                pad,
                decl,
                name,
                emit_expr_cpp(init, info)
            );
            if !matches!(l.pattern.kind, PatternKind::Ident { .. }) {
                let (cond, binds) = cpp_pattern_cond(&l.pattern, &name, info);
                for b in binds {
                    out.push_str(&format!("{}{};\n", pad, b));
                }
                if let Some(cond) = cond {
                    out.push_str(&format!("{}(void)({});\n", pad, cond));
                }
            }
            out
        }
        None => {
            let decl = match &l.ty {
                Some(ty) => cpp_type(ty),
                None => "int".into(),
            };
            format!("{}{} {}{{}};\n", pad, decl, name)
        }
    }
}

fn emit_tail_cpp(expr: &Expr, indent: usize, info: &CppInfo) -> String {
    let pad = "  ".repeat(indent);
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => {
            emit_if_cpp(cond, then, else_.as_deref(), indent, TailMode::Return, info)
        }
        ExprKind::IfLet {
            pattern,
            expr: scrut,
            then,
            else_,
        } => emit_iflet_cpp(
            pattern,
            scrut,
            then,
            else_.as_deref(),
            indent,
            TailMode::Return,
            info,
        ),
        ExprKind::Match { scrutinee, arms } => emit_match_cpp(scrutinee, arms, indent, true, info),
        ExprKind::Block(block) => emit_block_cpp(block, indent, TailMode::Return, info),
        ExprKind::Loop { .. }
        | ExprKind::While { .. }
        | ExprKind::WhileLet { .. }
        | ExprKind::For { .. } => emit_stmt_expr_cpp(expr, indent, info),
        _ => format!("{}return {};\n", pad, emit_expr_cpp(expr, info)),
    }
}

fn emit_stmt_expr_cpp(expr: &Expr, indent: usize, info: &CppInfo) -> String {
    let pad = "  ".repeat(indent);
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => {
            emit_if_cpp(cond, then, else_.as_deref(), indent, TailMode::Stmt, info)
        }
        ExprKind::IfLet {
            pattern,
            expr: scrut,
            then,
            else_,
        } => emit_iflet_cpp(
            pattern,
            scrut,
            then,
            else_.as_deref(),
            indent,
            TailMode::Stmt,
            info,
        ),
        ExprKind::Match { scrutinee, arms } => emit_match_cpp(scrutinee, arms, indent, false, info),
        ExprKind::While { cond, body, .. } => emit_while_cpp(cond, body, indent, info),
        ExprKind::WhileLet {
            pattern,
            expr: scrut,
            body,
            ..
        } => emit_whilelet_cpp(pattern, scrut, body, indent, info),
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => emit_for_cpp(pattern, iter, body, indent, info),
        ExprKind::Loop { body, .. } => {
            let mut out = format!("{}while (true) {{\n", pad);
            out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Block(block) => {
            let mut out = format!("{}{{\n", pad);
            out.push_str(&emit_block_cpp(block, indent + 1, TailMode::Stmt, info));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Return(value) => match value {
            Some(v) => format!("{}return {};\n", pad, emit_expr_cpp(v, info)),
            None => format!("{}return;\n", pad),
        },
        ExprKind::Break { .. } => format!("{}break;\n", pad),
        ExprKind::Continue { .. } => format!("{}continue;\n", pad),
        ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. } | ExprKind::Call { .. } => {
            format!("{}{};\n", pad, emit_expr_cpp(expr, info))
        }
        ExprKind::Macro { path, .. } => {
            let name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            match name {
                "println" | "print" | "eprintln" => {
                    format!("{}{};\n", pad, emit_expr_cpp(expr, info))
                }
                _ => format!("{}(void)({});\n", pad, emit_expr_cpp(expr, info)),
            }
        }
        _ => format!("{}(void)({});\n", pad, emit_expr_cpp(expr, info)),
    }
}

fn emit_if_cpp(
    cond: &Expr,
    then: &BlockExpr,
    else_: Option<&Expr>,
    indent: usize,
    mode: TailMode,
    info: &CppInfo,
) -> String {
    let mut out = format!(
        "{}if ({}) {{\n",
        "  ".repeat(indent),
        emit_expr_cpp(cond, info)
    );
    out.push_str(&emit_block_cpp(then, indent + 1, mode, info));
    let pad = "  ".repeat(indent);
    match else_ {
        Some(els) => match &els.kind {
            ExprKind::If {
                cond: c,
                then: t,
                else_: e,
            } => {
                out.push_str(&format!("{}}} else ", pad));
                let nested = emit_if_cpp(c, t, e.as_deref(), indent, mode, info);
                out.push_str(nested.trim_start_matches(&pad));
            }
            ExprKind::IfLet {
                pattern,
                expr: scrut,
                then: t,
                else_: e,
            } => {
                out.push_str(&format!("{}}} else ", pad));
                let nested = emit_iflet_cpp(pattern, scrut, t, e.as_deref(), indent, mode, info);
                out.push_str(nested.trim_start_matches(&pad));
            }
            ExprKind::Block(block) => {
                out.push_str(&format!("{}}} else {{\n", pad));
                out.push_str(&emit_block_cpp(block, indent + 1, mode, info));
                out.push_str(&format!("{}}}\n", pad));
            }
            _ => {
                out.push_str(&format!("{}}} else {{\n", pad));
                let inner = "  ".repeat(indent + 1);
                match mode {
                    TailMode::Return => {
                        out.push_str(&format!("{}return {};\n", inner, emit_expr_cpp(els, info)));
                    }
                    TailMode::Stmt => {
                        out.push_str(&format!("{}(void)({});\n", inner, emit_expr_cpp(els, info)));
                    }
                }
                out.push_str(&format!("{}}}\n", pad));
            }
        },
        None => out.push_str(&format!("{}}}\n", pad)),
    }
    out
}

fn emit_iflet_cpp(
    pattern: &Pattern,
    scrut: &Expr,
    then: &BlockExpr,
    else_: Option<&Expr>,
    indent: usize,
    mode: TailMode,
    info: &CppInfo,
) -> String {
    let pad = "  ".repeat(indent);
    let mut out = String::new();
    let scrut_str = emit_expr_cpp(scrut, info);
    let target = if cpp_is_place(scrut) {
        scrut_str
    } else {
        out.push_str(&format!("{}auto _iflet_0 = {};\n", pad, scrut_str));
        "_iflet_0".to_string()
    };
    let (cond, binds) = cpp_pattern_cond(pattern, &target, info);
    match &cond {
        Some(c) => out.push_str(&format!("{}if ({}) {{\n", pad, c)),
        None => out.push_str(&format!("{}{{\n", pad)),
    }
    for b in &binds {
        out.push_str(&format!("{}  {};\n", pad, b));
    }
    out.push_str(&emit_block_cpp(then, indent + 1, mode, info));
    match else_ {
        Some(els) => {
            out.push_str(&format!("{}}} else {{\n", pad));
            match &els.kind {
                ExprKind::Block(block) => {
                    out.push_str(&emit_block_cpp(block, indent + 1, mode, info));
                }
                _ => {
                    let inner = "  ".repeat(indent + 1);
                    match mode {
                        TailMode::Return => {
                            out.push_str(&format!(
                                "{}return {};\n",
                                inner,
                                emit_expr_cpp(els, info)
                            ));
                        }
                        TailMode::Stmt => {
                            out.push_str(&format!(
                                "{}(void)({});\n",
                                inner,
                                emit_expr_cpp(els, info)
                            ));
                        }
                    }
                }
            }
            out.push_str(&format!("{}}}\n", pad));
        }
        None => out.push_str(&format!("{}}}\n", pad)),
    }
    out
}

fn emit_while_cpp(cond: &Expr, body: &BlockExpr, indent: usize, info: &CppInfo) -> String {
    let pad = "  ".repeat(indent);
    let mut out = format!("{}while ({}) {{\n", pad, emit_expr_cpp(cond, info));
    out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
    out.push_str(&format!("{}}}\n", pad));
    out
}

fn emit_whilelet_cpp(
    pattern: &Pattern,
    scrut: &Expr,
    body: &BlockExpr,
    indent: usize,
    info: &CppInfo,
) -> String {
    let pad = "  ".repeat(indent);
    let inner = "  ".repeat(indent + 1);
    let mut out = format!("{}while (true) {{\n", pad);
    out.push_str(&format!(
        "{}auto _wl_0 = {};\n",
        inner,
        emit_expr_cpp(scrut, info)
    ));
    let (cond, binds) = cpp_pattern_cond(pattern, "_wl_0", info);
    let cond = cond.unwrap_or_else(|| "true".to_string());
    out.push_str(&format!("{}if (!({})) {{\n", inner, cond));
    out.push_str(&format!("{}  break;\n", inner));
    out.push_str(&format!("{}}}\n", inner));
    for b in &binds {
        out.push_str(&format!("{}{};\n", inner, b));
    }
    out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
    out.push_str(&format!("{}}}\n", pad));
    out
}

fn emit_for_cpp(
    pattern: &Pattern,
    iter: &Expr,
    body: &BlockExpr,
    indent: usize,
    info: &CppInfo,
) -> String {
    let pad = "  ".repeat(indent);
    let iter_str = emit_expr_cpp(iter, info);
    match &pattern.kind {
        PatternKind::Ident { name, .. } => {
            let mut out = format!(
                "{}for (const auto& {} : {}) {{\n",
                pad,
                cpp_ident(&name.name),
                iter_str
            );
            out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        PatternKind::Wildcard | PatternKind::Rest => {
            let mut out = format!("{}for (const auto& _ : {}) {{\n", pad, iter_str);
            out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        _ => {
            let inner = "  ".repeat(indent + 1);
            let mut out = format!("{}for (const auto& _item : {}) {{\n", pad, iter_str);
            let (cond, binds) = cpp_pattern_cond(pattern, "_item", info);
            if let Some(cond) = cond {
                out.push_str(&format!("{}if ({}) {{\n", inner, cond));
                for b in &binds {
                    out.push_str(&format!("{}  {};\n", inner, b));
                }
                out.push_str(&emit_block_cpp(body, indent + 2, TailMode::Stmt, info));
                out.push_str(&format!("{}}}\n", inner));
            } else {
                for b in &binds {
                    out.push_str(&format!("{}{};\n", inner, b));
                }
                out.push_str(&emit_block_cpp(body, indent + 1, TailMode::Stmt, info));
            }
            out.push_str(&format!("{}}}\n", pad));
            out
        }
    }
}

fn emit_match_cpp(
    scrutinee: &Expr,
    arms: &[MatchArm],
    indent: usize,
    as_return: bool,
    info: &CppInfo,
) -> String {
    let pad = "  ".repeat(indent);
    let mut out = String::new();
    let scrut = emit_expr_cpp(scrutinee, info);
    let target = if cpp_is_place(scrutinee) {
        scrut
    } else {
        out.push_str(&format!("{}auto _scrut = {};\n", pad, scrut));
        "_scrut".to_string()
    };
    let mut open = false;
    let mut wildcard = false;
    for arm in arms {
        let (cond, binds) = cpp_pattern_cond(&arm.pattern, &target, info);
        match &cond {
            Some(c) => {
                if open {
                    out.push_str(&format!("{}}} else if ({}) {{\n", pad, c));
                } else {
                    out.push_str(&format!("{}if ({}) {{\n", pad, c));
                    open = true;
                }
            }
            None => {
                if open {
                    out.push_str(&format!("{}}} else {{\n", pad));
                } else {
                    out.push_str(&format!("{}{{\n", pad));
                }
                wildcard = true;
            }
        }
        for b in &binds {
            out.push_str(&format!("{}  {};\n", pad, b));
        }
        out.push_str(&emit_arm_body(&arm.body, indent + 1, as_return, info));
        if cond.is_none() {
            out.push_str(&format!("{}}}\n", pad));
            open = false;
            break;
        }
    }
    if open {
        out.push_str(&format!("{}}}\n", pad));
    }
    if !wildcard {
        out.push_str(&format!(
            "{}throw std::runtime_error(\"dhv: match 不可达分支（S-6）\");\n",
            pad
        ));
    }
    out
}

fn emit_arm_body(body: &Expr, indent: usize, as_return: bool, info: &CppInfo) -> String {
    let pad = "  ".repeat(indent);
    match &body.kind {
        ExprKind::Block(block) => emit_block_cpp(
            block,
            indent,
            if as_return {
                TailMode::Return
            } else {
                TailMode::Stmt
            },
            info,
        ),
        ExprKind::If { .. } | ExprKind::IfLet { .. } | ExprKind::Match { .. } => {
            if as_return {
                emit_tail_cpp(body, indent, info)
            } else {
                emit_stmt_expr_cpp(body, indent, info)
            }
        }
        _ => {
            if as_return {
                format!("{}return {};\n", pad, emit_expr_cpp(body, info))
            } else {
                format!("{}(void)({});\n", pad, emit_expr_cpp(body, info))
            }
        }
    }
}

/// 表达式是否是可重复求值的「位置」（变量 / 字段 / 索引 / 解引用）
fn cpp_is_place(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Path(_) => true,
        ExprKind::Field { base, .. } => cpp_is_place(base),
        ExprKind::Index { base, .. } => cpp_is_place(base),
        ExprKind::Unary {
            op: UnaryOp::Deref,
            operand,
        } => cpp_is_place(operand),
        _ => false,
    }
}

// ────────────────────────────────────────────────────────────────
// 模式 → (条件, 绑定语句)
// ────────────────────────────────────────────────────────────────

fn cpp_pattern_cond(pat: &Pattern, scrut: &str, info: &CppInfo) -> (Option<String>, Vec<String>) {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Rest => (None, Vec::new()),
        PatternKind::Ident { name, sub, .. } => {
            let mut binds = vec![format!("auto {} = {}", cpp_ident(&name.name), scrut)];
            let mut cond = None;
            if let Some(sub) = sub {
                let (c, mut b) = cpp_pattern_cond(sub, scrut, info);
                cond = c;
                binds.append(&mut b);
            }
            (cond, binds)
        }
        PatternKind::Literal(lit) => (
            Some(format!("{} == {}", scrut, cpp_literal(lit))),
            Vec::new(),
        ),
        PatternKind::Path(p) => cpp_path_cond(p, scrut, info),
        PatternKind::TupleStruct { path, elems, .. } => {
            let last = path.last().name.as_str();
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option = root == "Option"
                || (path.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option && last == "Some" {
                let binds = elems
                    .first()
                    .map(|p| cpp_binds_from(p, &format!("*{}", scrut)))
                    .unwrap_or_default();
                return (Some(format!("{}.has_value()", scrut)), binds);
            }
            let mut binds = vec![format!(
                "[[maybe_unused]] auto& _v = std::get<{}>({})",
                cpp_ident(last),
                scrut
            )];
            for (i, elem) in elems.iter().enumerate() {
                binds.extend(cpp_binds_from(elem, &format!("_v._{}", i)));
            }
            (
                Some(format!(
                    "std::holds_alternative<{}>({})",
                    cpp_ident(last),
                    scrut
                )),
                binds,
            )
        }
        PatternKind::Struct { path, fields, .. } => {
            let last = path.last().name.as_str();
            let mut binds = vec![format!(
                "[[maybe_unused]] auto& _v = std::get<{}>({})",
                cpp_ident(last),
                scrut
            )];
            for f in fields {
                let fname = cpp_ident(&f.name.name);
                match &f.pattern {
                    Some(inner) => match &inner.kind {
                        PatternKind::Ident { name, .. } => {
                            binds.push(format!("auto {} = _v.{}", cpp_ident(&name.name), fname));
                        }
                        PatternKind::Wildcard => {
                            binds.push(format!("auto {} = _v.{}", fname, fname));
                        }
                        _ => {}
                    },
                    None => {
                        binds.push(format!("auto {} = _v.{}", fname, fname));
                    }
                }
            }
            (
                Some(format!(
                    "std::holds_alternative<{}>({})",
                    cpp_ident(last),
                    scrut
                )),
                binds,
            )
        }
        PatternKind::Tuple { .. } => (None, Vec::new()),
        PatternKind::Or(pats) => {
            let mut conds = Vec::new();
            let mut binds = Vec::new();
            for p in pats {
                let (c, mut b) = cpp_pattern_cond(p, scrut, info);
                if let Some(c) = c {
                    conds.push(c);
                }
                binds.append(&mut b);
            }
            if conds.is_empty() {
                (None, binds)
            } else {
                (Some(format!("({})", conds.join(" || "))), binds)
            }
        }
        PatternKind::Range { .. } => (None, Vec::new()),
    }
}

fn cpp_path_cond(path: &Path, scrut: &str, info: &CppInfo) -> (Option<String>, Vec<String>) {
    let last = path.last().name.as_str();
    let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
    if path.segments.len() == 1 {
        return match last {
            "None" => (Some(format!("!{}.has_value()", scrut)), Vec::new()),
            "Some" => (Some(format!("{}.has_value()", scrut)), Vec::new()),
            _ if info.data_variants.contains(last) => (
                Some(format!(
                    "std::holds_alternative<{}>({})",
                    cpp_ident(last),
                    scrut
                )),
                Vec::new(),
            ),
            _ => (
                Some(format!("{} == {}", scrut, cpp_ident(last))),
                Vec::new(),
            ),
        };
    }
    if root == "Option" {
        return match last {
            "None" => (Some(format!("!{}.has_value()", scrut)), Vec::new()),
            _ => (Some(format!("{}.has_value()", scrut)), Vec::new()),
        };
    }
    if info.data_variants.contains(last) {
        return (
            Some(format!(
                "std::holds_alternative<{}>({})",
                cpp_ident(last),
                scrut
            )),
            Vec::new(),
        );
    }
    (Some(format!("{} == {}", scrut, cpp_path(path))), Vec::new())
}

fn cpp_binds_from(pat: &Pattern, value: &str) -> Vec<String> {
    match &pat.kind {
        PatternKind::Ident { name, .. } => {
            vec![format!("auto {} = {}", cpp_ident(&name.name), value)]
        }
        _ => Vec::new(),
    }
}

// ────────────────────────────────────────────────────────────────
// 表达式翻译
// ────────────────────────────────────────────────────────────────

fn emit_expr_cpp(expr: &Expr, info: &CppInfo) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => cpp_literal(lit),
        ExprKind::Path(p) => cpp_path_expr(p, info),
        ExprKind::Binary { op, lhs, rhs } => {
            let l = emit_expr_cpp(lhs, info);
            let r = emit_expr_cpp(rhs, info);
            cpp_binop(op, &l, &r)
        }
        ExprKind::Unary { op, operand } => {
            let e = emit_expr_cpp(operand, info);
            match op {
                UnaryOp::Neg => format!("-{}", e),
                UnaryOp::Not => format!("!{}", e),
                UnaryOp::Deref => format!("(*{})", e),
                UnaryOp::Ref | UnaryOp::RefMut => e,
            }
        }
        ExprKind::Call { callee, args } => {
            let rendered: Vec<String> = args.iter().map(|a| emit_expr_cpp(a, info)).collect();
            if let ExprKind::Path(p) = &callee.kind {
                let last = p.last().name.as_str();
                if last == "Some" {
                    return format!("_dhvSome({})", rendered.join(", "));
                }
                if last == "None" {
                    return String::from("std::nullopt");
                }
                if p.segments.len() == 2
                    && p.segments[0].name == "String"
                    && p.segments[1].name == "from"
                {
                    return format!("std::string({})", rendered.join(", "));
                }
                if p.segments.len() == 2
                    && p.segments[0].name == "Option"
                    && p.segments[1].name == "Some"
                {
                    return format!("_dhvSome({})", rendered.join(", "));
                }
            }
            format!("{}({})", emit_expr_cpp(callee, info), rendered.join(", "))
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            let recv = emit_expr_cpp(receiver, info);
            let a: Vec<String> = args.iter().map(|x| emit_expr_cpp(x, info)).collect();
            cpp_std_method(&recv, &method.name, &a, receiver)
        }
        ExprKind::Field { base, field } => {
            let b = emit_expr_cpp(base, info);
            match field {
                FieldIndex::Named(id) => format!("{}.{}", b, cpp_ident(&id.name)),
                FieldIndex::Index(i, _) => format!("std::get<{}>({})", i, b),
            }
        }
        ExprKind::Index { base, index } => format!(
            "{}[{}]",
            emit_expr_cpp(base, info),
            emit_expr_cpp(index, info)
        ),
        ExprKind::Slice { base, .. } => emit_expr_cpp(base, info),
        ExprKind::Range(_) => String::from("/* range */"),
        ExprKind::Assign { lhs, rhs } => {
            format!(
                "{} = {}",
                emit_expr_cpp(lhs, info),
                emit_expr_cpp(rhs, info)
            )
        }
        ExprKind::CompoundAssign { op, lhs, rhs } => {
            let op_str = match op {
                BinaryOp::Add => "+=",
                BinaryOp::Sub => "-=",
                BinaryOp::Mul => "*=",
                BinaryOp::Div => "/=",
                BinaryOp::Rem => "%=",
                BinaryOp::BitAnd => "&=",
                BinaryOp::BitOr => "|=",
                BinaryOp::BitXor => "^=",
                BinaryOp::Shl => "<<=",
                BinaryOp::Shr => ">>=",
                _ => "=",
            };
            format!(
                "{} {} {}",
                emit_expr_cpp(lhs, info),
                op_str,
                emit_expr_cpp(rhs, info)
            )
        }
        ExprKind::If { .. } => String::from("/* if 子表达式 */"),
        ExprKind::IfLet { .. } => String::from("/* if let 子表达式 */"),
        ExprKind::Match { .. } => String::from("/* match 子表达式 */"),
        ExprKind::For { .. } => String::from("/* for 子表达式 */"),
        ExprKind::While { .. } | ExprKind::WhileLet { .. } | ExprKind::Loop { .. } => {
            String::from("/* loop 子表达式 */")
        }
        ExprKind::Closure { .. } => String::from("/* closure */"),
        ExprKind::Return(value) => match value {
            Some(v) => format!("return {}", emit_expr_cpp(v, info)),
            None => String::from("return"),
        },
        ExprKind::Break { value, .. } => match value {
            Some(v) => format!("break /* {} */", emit_expr_cpp(v, info)),
            None => String::from("break"),
        },
        ExprKind::Continue { .. } => String::from("continue"),
        ExprKind::Array(elements) => {
            if elements.is_empty() {
                String::from("std::vector<int>{}")
            } else {
                let items: Vec<String> = elements.iter().map(|e| emit_expr_cpp(e, info)).collect();
                format!("std::vector{{{}}}", items.join(", "))
            }
        }
        ExprKind::ArrayRepeat { elem, count } => format!(
            "std::vector({}, {})",
            emit_expr_cpp(count, info),
            emit_expr_cpp(elem, info)
        ),
        ExprKind::Struct {
            path,
            fields,
            spread: _,
        } => {
            let items: Vec<String> = fields
                .iter()
                .map(|f| {
                    let name = match &f.name {
                        FieldIndex::Named(id) => cpp_ident(&id.name),
                        FieldIndex::Index(i, _) => i.to_string(),
                    };
                    let val = f
                        .value
                        .as_ref()
                        .map(|v| emit_expr_cpp(v, info))
                        .unwrap_or_else(|| name.clone());
                    format!(".{} = {}", name, val)
                })
                .collect();
            format!("{}{{{}}}", cpp_path(path), items.join(", "))
        }
        ExprKind::Tuple(elems) => {
            let items: Vec<String> = elems.iter().map(|e| emit_expr_cpp(e, info)).collect();
            format!("std::make_tuple({})", items.join(", "))
        }
        ExprKind::Block(block) => {
            let mut out = String::from("([&]() {\n");
            out.push_str(&emit_block_cpp(block, 1, TailMode::Return, info));
            out.push_str("})()");
            out
        }
        ExprKind::AsyncBlock { body, .. } => {
            let mut out = String::from("(/* async */ [&]() {\n");
            out.push_str(&emit_block_cpp(body, 1, TailMode::Return, info));
            out.push_str("})()");
            out
        }
        ExprKind::Try(inner) => format!("({})", emit_expr_cpp(inner, info)),
        ExprKind::Await(inner) => format!("({})", emit_expr_cpp(inner, info)),
        ExprKind::Cast { expr, ty } => {
            format!(
                "static_cast<{}>({})",
                cpp_type(ty),
                emit_expr_cpp(expr, info)
            )
        }
        ExprKind::Macro { path, args, .. } => {
            let macro_name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            let groups = cpp_split_top_commas(&args.tokens);
            let mut rendered: Vec<String> = groups.iter().map(|g| cpp_tokens(g)).collect();
            let fmt = groups
                .first()
                .and_then(|g| g.first())
                .and_then(|tt| match tt {
                    TokenTree::Token(Token::Literal(lit), _) => match &lit.kind {
                        LiteralKind::Str { value, .. } => Some(value.clone()),
                        _ => None,
                    },
                    _ => None,
                });
            if fmt.is_some() {
                rendered.remove(0);
            }
            match (macro_name, fmt) {
                ("println" | "print" | "eprintln", Some(f)) => {
                    cpp_fmt_chain(&f, &rendered, macro_name == "eprintln")
                }
                ("format", Some(f)) => {
                    if rendered.is_empty() {
                        format!("std::string({})", cpp_str_lit(&f))
                    } else {
                        format!("std::format({}, {})", cpp_str_lit(&f), rendered.join(", "))
                    }
                }
                ("dbg", _) => format!("({})", rendered.join(", ")),
                ("vec", _) => {
                    format!("std::vector{{{}}}", rendered.join(", "))
                }
                (name, _) => format!("/* macro {name} */ {}", rendered.join(", ")),
            }
        }
        ExprKind::Native(block) => block.code.trim().to_string(),
    }
}

fn cpp_path_expr(p: &Path, info: &CppInfo) -> String {
    let last = p.last().name.as_str();
    if p.segments.len() == 1 {
        return match last {
            "None" => String::from("std::nullopt"),
            "self" => String::from("(*this)"),
            _ if info.data_variants.contains(last) => format!("{}{{}}", cpp_ident(last)),
            _ => cpp_ident(last),
        };
    }
    let root = p.segments.first().map(|s| s.name.as_str()).unwrap_or("");
    if root == "Option" && last == "None" {
        return String::from("std::nullopt");
    }
    if info.data_variants.contains(last) {
        return format!("{}{{}}", cpp_ident(last));
    }
    cpp_path(p)
}

/// C++ std method dispatch（方法名 → 标准库 / 助手调用）
fn cpp_std_method(recv: &str, name: &str, args: &[String], receiver: &Expr) -> String {
    let a0 = || args.first().map(|s| s.as_str()).unwrap_or("");
    match name {
        "len" | "size" => format!("{}.size()", recv),
        "is_empty" | "empty" => format!("{}.empty()", recv),
        "push" | "push_back" => format!("{}.push_back({})", recv, a0()),
        "pop" => format!("_dhvPop({})", recv),
        "get" => format!("_dhvVecGet({}, {})", recv, a0()),
        "clone" => recv.to_string(),
        "to_string" => match &receiver.kind {
            ExprKind::Literal(lit) => match &lit.kind {
                LiteralKind::Str { value, .. } => format!("std::string({})", cpp_str_lit(value)),
                _ => format!("std::to_string({})", recv),
            },
            _ => format!("std::to_string({})", recv),
        },
        "contains" => format!(
            "(std::find({}.begin(), {}.end(), {}) != {}.end())",
            recv,
            recv,
            a0(),
            recv
        ),
        "sort" => format!("std::sort({}.begin(), {}.end())", recv, recv),
        "reverse" => format!("std::reverse({}.begin(), {}.end())", recv, recv),
        "starts_with" => format!("{}.starts_with({})", recv, a0()),
        "ends_with" => format!("{}.ends_with({})", recv, a0()),
        "is_some" => format!("{}.has_value()", recv),
        "is_none" => format!("(!{}.has_value())", recv),
        "unwrap" => format!("(*{})", recv),
        "unwrap_or" => format!("{}.value_or({})", recv, a0()),
        _ => format!("{}.{}({})", recv, name, args.join(", ")),
    }
}

// ────────────────────────────────────────────────────────────────
// Helpers
// ────────────────────────────────────────────────────────────────

/// C++ 字符串字面量（转义引号 / 反斜杠 / 换行）
fn cpp_str_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// token 树按顶层逗号切成实参组（Delimited 内部的逗号不切）
fn cpp_split_top_commas(tokens: &[TokenTree]) -> Vec<Vec<TokenTree>> {
    let mut groups: Vec<Vec<TokenTree>> = vec![Vec::new()];
    for tt in tokens {
        if let TokenTree::Token(Token::Punct(p), _) = tt {
            if p == "," {
                groups.push(Vec::new());
                continue;
            }
        }
        groups.last_mut().expect("groups 恒非空").push(tt.clone());
    }
    if groups.len() == 1 && groups[0].is_empty() {
        Vec::new()
    } else {
        groups
    }
}

/// token 树 → C++ 源码文本（标识符 / 字面量 / 标点 / 嵌套分组）。
/// 同时把 HSL 惯用法翻成 C++：`.len()` → `.size()`、`String::from(` → `std::string(`、
/// `Some(` → `_dhvSome(`、`None` → `std::nullopt`（宏实参不经过 AST 表达式翻译器）。
fn cpp_tokens(tokens: &[TokenTree]) -> String {
    let mut out = String::new();
    let mut prev = String::new();
    let mut i = 0usize;
    while i < tokens.len() {
        // `recv . len ( )` → `recv.size()`
        if let Some(rendered) = cpp_tokens_transform(tokens, &mut i) {
            if !out.is_empty() && !prev.is_empty() && !matches!(prev.as_str(), "(" | "[" | ".") {
                out.push(' ');
            }
            out.push_str(&rendered);
            prev = rendered;
            continue;
        }
        let tt = &tokens[i];
        let (text, is_punct) = match tt {
            TokenTree::Token(tok, _) => match tok {
                Token::Ident(s) | Token::RawIdent(s) | Token::Label(s) => (s.clone(), false),
                Token::Literal(lit) => (lit.raw.clone(), false),
                Token::Punct(p) => (p.clone(), true),
            },
            TokenTree::Delimited { delim, tokens, .. } => {
                let (o, c) = match delim {
                    Delimiter::Paren => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{", "}"),
                };
                (format!("{o}{}{c}", cpp_tokens(tokens)), true)
            }
        };
        let no_space_before = is_punct
            && matches!(
                text.as_str(),
                "," | ")" | "]" | "}" | "." | ";" | "?" | "!" | ":" | "::"
            );
        let no_space_after_prev = matches!(prev.as_str(), "(" | "[" | "." | "::" | "!" | "#" | "");
        let glue_colon = text == ":" && prev == ":";
        if !out.is_empty() && !no_space_before && !no_space_after_prev && !glue_colon {
            out.push(' ');
        }
        out.push_str(&text);
        prev = text;
        i += 1;
    }
    out
}

/// 识别 token 序列里的惯用法变换；命中时推进 `i` 并返回渲染文本。
fn cpp_tokens_transform(tokens: &[TokenTree], i: &mut usize) -> Option<String> {
    let peek_ident = |k: usize| -> Option<&str> {
        match tokens.get(k)? {
            TokenTree::Token(Token::Ident(name), _) => Some(name.as_str()),
            _ => None,
        }
    };
    let peek_punct = |k: usize| -> Option<&str> {
        match tokens.get(k)? {
            TokenTree::Token(Token::Punct(p), _) => Some(p.as_str()),
            _ => None,
        }
    };
    let peek_paren = |k: usize| -> Option<&[TokenTree]> {
        match tokens.get(k)? {
            TokenTree::Delimited {
                delim: Delimiter::Paren,
                tokens,
                ..
            } => Some(tokens.as_slice()),
            _ => None,
        }
    };
    // ident . len ( )
    if let (Some(recv), Some("."), Some("len"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_ident(*i + 2),
        peek_paren(*i + 3),
    ) {
        if inner.is_empty() {
            *i += 4;
            return Some(format!("{}.size()", cpp_ident(recv)));
        }
    }
    // String :: from ( ... )
    if let (Some("String"), Some(":"), Some(":"), Some("from"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_punct(*i + 2),
        peek_ident(*i + 3),
        peek_paren(*i + 4),
    ) {
        *i += 5;
        return Some(format!("std::string({})", cpp_tokens(inner)));
    }
    // Option :: Some ( ... ) / Some ( ... )
    if let (Some("Some"), Some(inner)) = (peek_ident(*i), peek_paren(*i + 1)) {
        *i += 2;
        return Some(format!("_dhvSome({})", cpp_tokens(inner)));
    }
    if let (Some("Option"), Some(":"), Some(":"), Some("Some"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_punct(*i + 2),
        peek_ident(*i + 3),
        peek_paren(*i + 4),
    ) {
        *i += 5;
        return Some(format!("_dhvSome({})", cpp_tokens(inner)));
    }
    // None
    if peek_ident(*i) == Some("None") {
        *i += 1;
        return Some(String::from("std::nullopt"));
    }
    None
}

/// 格式串 + 实参 → `std::cout << … << std::endl`（`{}` / `{:?}` 都按位置插值）
fn cpp_fmt_chain(fmt: &str, args: &[String], to_stderr: bool) -> String {
    let stream = if to_stderr { "std::cerr" } else { "std::cout" };
    let mut chain = vec![stream.to_string()];
    let mut idx = 0usize;
    let mut rest = fmt;
    loop {
        match rest.find('{') {
            None => {
                if !rest.is_empty() {
                    chain.push(cpp_str_lit(rest));
                }
                break;
            }
            Some(open) => {
                let (head, tail) = rest.split_at(open);
                if !head.is_empty() {
                    chain.push(cpp_str_lit(head));
                }
                match tail.find('}') {
                    Some(close) => {
                        if let Some(a) = args.get(idx) {
                            chain.push(format!("({a})"));
                        }
                        idx += 1;
                        rest = &tail[close + 1..];
                    }
                    None => {
                        chain.push(cpp_str_lit(tail));
                        break;
                    }
                }
            }
        }
    }
    format!("{} << std::endl", chain.join(" << "))
}

fn cpp_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => cpp_str_lit(value),
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            if value.fract() == 0.0 && value.is_finite() {
                format!("{:.1}", value)
            } else {
                value.to_string()
            }
        }
        LiteralKind::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        LiteralKind::Char(c) => format!("'{}'", c),
    }
}

fn cpp_binop(op: &BinaryOp, l: &str, r: &str) -> String {
    let sym = match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Gt => ">",
        BinaryOp::Le => "<=",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    };
    format!("({} {} {})", l, sym, r)
}
