//! Java backend (Logic tier) — type mapping + full function body translation
//! Java is a Tier 1 Harness core language. This backend generates Java 17+ code.
//! struct → record (named) / class (tuple/unit);
//! enum → sealed interface + record (data) / enum (unit);
//! trait → interface; impl → class implementing interface;
//! fn → static method in class; const → static final;
//! graph → public static void main(String[] args)
//! Expressions: binary/unary/call/method/field/index/slice/range/assign/
//!   compound_assign/if/match(switch)/for/while/while-let/loop/if-let/closure/
//!   return/break/continue/array/struct/tuple/block/try/await/cast/native/macro

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext};
use std::cell::RefCell;
use std::collections::BTreeMap;

pub struct JavaBackend;

/// 当前生成文件的上下文（trait 的 emit_item 不带目标路径，用线程局部传递）：
/// - holder：本文件的持有类名（= 文件 stem）—— 顶层 fn/const 包进它才合法；
/// - homes：程序级函数/常量名 → 其所在文件的持有类，用于跨文件调用限定（Java 默认包无法 static import）。
#[derive(Default, Clone)]
struct FileCtx {
    holder: String,
    homes: BTreeMap<String, String>,
    /// 程序里「带数据的枚举」（sealed interface + record 形态）：其变体是嵌套 record，
    /// 取值/模式都要按类型处理（new Enum.Variant() / case Enum.Variant x）
    data_enums: std::collections::BTreeSet<String>,
    /// 程序级 const 名：表达式里的单段路径命中时发射 UPPER_SNAKE 常量名
    consts: std::collections::BTreeSet<String>,
}

thread_local! {
    static FILE_CTX: RefCell<FileCtx> = RefCell::new(FileCtx::default());
    /// 当前词法嵌套的循环标签栈：Java 的 `break` 在 switch 箭头块里只跳出 switch，
    /// 而 HSL 的 break 语义是跳出循环 —— 循环统一加标签，break/continue 带标签发射。
    static LOOP_LABELS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static LOOP_SEQ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn push_loop_label(user: Option<&str>) -> String {
    let lbl = match user {
        Some(u) => java_ident(u),
        None => {
            let n = LOOP_SEQ.with(|c| {
                let v = c.get() + 1;
                c.set(v);
                v
            });
            format!("_loop{n}")
        }
    };
    LOOP_LABELS.with(|s| s.borrow_mut().push(lbl.clone()));
    lbl
}

fn pop_loop_label() {
    LOOP_LABELS.with(|s| {
        s.borrow_mut().pop();
    });
}

fn current_loop_label() -> Option<String> {
    LOOP_LABELS.with(|s| s.borrow().last().cloned())
}

/// 由 mod.rs 在投射每个文件前设置：程序级函数 / 常量名 → 其所在 Java 文件的类名
pub fn set_file_context(
    target_path: &str,
    projections: &crate::codegen::Projections,
    data_enums: &std::collections::BTreeSet<String>,
) {
    let holder = java_class_name(target_path);
    let homes = projections
        .get("java")
        .map(|m| {
            m.iter()
                .filter_map(|(name, path)| {
                    std::path::Path::new(path)
                        .file_stem()
                        .map(|s| (name.clone(), s.to_string_lossy().into_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    FILE_CTX.with(|c| {
        *c.borrow_mut() = FileCtx {
            holder,
            homes,
            data_enums: data_enums.clone(),
            consts: std::collections::BTreeSet::new(),
        }
    });
}

fn file_ctx() -> FileCtx {
    FILE_CTX.with(|c| c.borrow().clone())
}

fn holder() -> String {
    let h = file_ctx().holder;
    if h.is_empty() {
        "DhvGenerated".into()
    } else {
        java_type_name(&h)
    }
}

/// 物理路径 → 合法 Java 类名（去扩展名 + 非标识符字符替换 + 数字开头加前缀）
fn java_class_name(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "DhvGenerated".into());
    let mut out = String::with_capacity(stem.len());
    for c in stem.chars() {
        out.push(if c.is_ascii_alphanumeric() || c == '_' {
            c
        } else {
            '_'
        });
    }
    if out
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(true)
    {
        out.insert(0, '_');
    }
    out
}

impl CodegenBackend for JavaBackend {
    fn lang(&self) -> &'static str {
        "java"
    }

    fn set_file_context(
        &self,
        target_path: &str,
        projections: &crate::codegen::Projections,
        data_enums: &std::collections::BTreeSet<String>,
    ) {
        set_file_context(target_path, projections, data_enums);
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        // 单段路径的常量引用需要 UPPER_SNAKE：把程序级 const 名挂进当前文件上下文
        FILE_CTX.with(|c| {
            c.borrow_mut().consts = ctx.consts.keys().cloned().collect();
        });
        // 先产出声明/方法体，再按实际出现的类型展开 import（checkstyle AvoidStarImport
        // 禁止 `java.util.*`；UnusedImports 又禁止多导 —— 必须按用量精确展开）。
        let body = match item {
            Item::Struct(s) => java_struct(s),
            Item::Enum(e) => java_enum(e),
            Item::Trait(t) => java_trait(t),
            Item::Fn(f) => java_fn(f, None),
            Item::Graph(g) => java_graph(g, ctx),
            Item::Impl(imp) => java_impl(imp),
            Item::Const(c) => java_const(c),
            Item::TypeAlias(a) => java_typealias(a),
            Item::MacroRules(m) => java_macro_rules(m),
            _ => {
                return Err(format!(
                    "java 后端暂不支持 {}",
                    crate::ast::item_kind_name(item)
                ))
            }
        };
        let imports = java_imports_for(&body);
        let mut out = String::new();
        out.push_str(&format!(
            "// {}\n",
            crate::sourcemap::generated_header("java")
        ));
        for imp in &imports {
            out.push_str(&format!("import {};\n", imp));
        }
        if !imports.is_empty() {
            out.push('\n');
        }
        out.push_str(&body);
        Ok(out)
    }
}

// ────────────────────────────────────────────────────────────────
// Java keyword avoidance (70+)
// ────────────────────────────────────────────────────────────────

const JAVA_KW: &[&str] = &[
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "try",
    "void",
    "volatile",
    "while",
    "true",
    "false",
    "null",
    "record",
    "sealed",
    "permits",
    "non-sealed",
    "var",
    "yield",
    "module",
    "open",
    "opens",
    "provides",
    "requires",
    "to",
    "transitive",
    "uses",
    "with",
    "_",
];

fn java_ident(s: &str) -> String {
    if JAVA_KW.contains(&s) {
        format!("{}__", s)
    } else {
        s.to_string()
    }
}

/// HSL 的 snake_case 名 → Java 的 camelCase 值名（方法 / 参数 / 局部变量 / 字段）。
/// checkstyle 的 MethodName / ParameterName / LocalVariableName / MemberName 规则均为
/// `^[a-z][a-zA-Z0-9]*$`（生成物对拍实测）—— 逐字 snake_case 会 fail。
fn java_camel(s: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for (i, ch) in s.chars().enumerate() {
        if ch == '_' {
            if i > 0 && !out.is_empty() {
                upper = true;
            }
            continue;
        }
        if out.is_empty() {
            out.push(ch.to_ascii_lowercase());
        } else if upper {
            out.push(ch.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

fn java_value_name(s: &str) -> String {
    if s.contains('_') {
        java_ident(&java_camel(s))
    } else {
        java_ident(s)
    }
}

/// 模式绑定名（由类型/变体名派生）：无条件 camelCase 且小写开头
/// （`case Action.Stop stop ->`；checkstyle 对模式变量同样要求小写开头）。
fn java_binding_name(s: &str) -> String {
    java_ident(&java_camel(s))
}

/// 方法名：下划线分隔 → camelCase（checkstyle MethodName）；已是 camel 的原样保留。
fn java_method_name(s: &str) -> String {
    if s.contains('_') {
        java_ident(&java_camel(s))
    } else {
        java_ident(s)
    }
}

/// HSL 类型名 → Java 类型名（PascalCase；checkstyle TypeName `^[A-Z][a-zA-Z0-9]*$`）。
fn java_type_name(s: &str) -> String {
    let camel = java_camel(s);
    let mut chars = camel.chars();
    let mut out = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "DhvAnon".into(),
    };
    // TypeName 要求字母开头：纯数字文件 stem（`123.java`）加 T 前缀
    if out
        .chars()
        .next()
        .map(|c| c.is_ascii_digit())
        .unwrap_or(false)
    {
        out.insert(0, 'T');
    }
    out
}

/// 常量名：UPPER_SNAKE_CASE（checkstyle ConstantName；enum 常量同样按此规则）。
fn java_const_name(s: &str) -> String {
    let camel = java_camel(s);
    let mut out = String::new();
    for ch in camel.chars() {
        if ch.is_ascii_uppercase() && !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        out.push(ch.to_ascii_uppercase());
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

// ────────────────────────────────────────────────────────────────
// Generic arg helper
// ────────────────────────────────────────────────────────────────

fn java_generic_arg(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => java_type(t),
        GenericArg::Const(c) => match &c.kind {
            ConstArgKind::Literal(lit) => lit.raw.clone(),
            ConstArgKind::Block(_) => "0".into(),
        },
    }
}

fn java_two_generic_args(args: &[GenericArg]) -> (String, String) {
    let mut it = args.iter();
    let first = it
        .next()
        .map(java_generic_arg)
        .unwrap_or_else(|| "Object".into());
    let second = it
        .next()
        .map(java_generic_arg)
        .unwrap_or_else(|| "Object".into());
    (first, second)
}

// ────────────────────────────────────────────────────────────────
// Type mapping (matches registry.ts TypeMap for Java)
// ────────────────────────────────────────────────────────────────

fn java_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(pt) => {
            let name = pt.path.last().name.as_str();
            match name {
                "String" | "str" => "String".into(),
                "char" => "char".into(),
                "bool" => "boolean".into(),
                "i8" => "byte".into(),
                "i16" => "short".into(),
                "i32" => "int".into(),
                "i64" => "long".into(),
                "u8" => "int".into(),
                "u16" => "int".into(),
                "u32" => "long".into(),
                "u64" => "long".into(),
                "usize" | "isize" => "long".into(),
                "f32" => "float".into(),
                "f64" => "double".into(),
                "Vec" => {
                    let elem = pt
                        .generic_args
                        .first()
                        .map(java_generic_arg)
                        .unwrap_or_else(|| "Object".into());
                    format!("List<{}>", elem)
                }
                "HashMap" => {
                    let (k, v) = java_two_generic_args(&pt.generic_args);
                    format!("Map<{}, {}>", k, v)
                }
                "HashSet" => {
                    let elem = pt
                        .generic_args
                        .first()
                        .map(java_generic_arg)
                        .unwrap_or_else(|| "Object".into());
                    format!("Set<{}>", elem)
                }
                "Option" => {
                    let elem = pt
                        .generic_args
                        .first()
                        .map(java_generic_arg)
                        .unwrap_or_else(|| "Object".into());
                    format!("Optional<{}>", elem)
                }
                "Result" => {
                    // Java has no Result; use Ok type
                    if !pt.generic_args.is_empty() {
                        java_generic_arg(&pt.generic_args[0])
                    } else {
                        "Object".into()
                    }
                }
                "Box" => {
                    if !pt.generic_args.is_empty() {
                        java_generic_arg(&pt.generic_args[0])
                    } else {
                        "Object".into()
                    }
                }
                _ => java_type_name(name),
            }
        }
        TypeKind::Ref { inner, .. } => java_type(inner),
        TypeKind::Tuple(elems) => {
            if elems.is_empty() {
                "Void".into()
            } else {
                // Java has no tuples; use a generic record placeholder
                let ts: Vec<String> = elems.iter().map(java_type).collect();
                format!("Tuple{}<{}>", elems.len(), ts.join(", "))
            }
        }
        TypeKind::Array { elem, .. } => format!("{}[]", java_type(elem)),
        TypeKind::Slice(inner) => format!("{}[]", java_type(inner)),
        TypeKind::Paren(inner) => java_type(inner),
        TypeKind::Never => "void".into(),
        TypeKind::FnPtr { params, ret } => {
            let r = ret
                .as_ref()
                .map(|t| java_type(t))
                .unwrap_or_else(|| "void".into());
            if params.is_empty() {
                format!("Supplier<{}>", r)
            } else if params.len() == 1 {
                format!("Function<{}, {}>", java_type(&params[0]), r)
            } else {
                // BiFunction for 2+ params
                format!(
                    "BiFunction<{}, {}, {}>",
                    java_type(&params[0]),
                    java_type(&params[1]),
                    r
                )
            }
        }
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "Object".into(),
    }
}

// ────────────────────────────────────────────────────────────────
// Param helper
// ────────────────────────────────────────────────────────────────

fn java_param(p: &Param) -> Option<String> {
    match &p.kind {
        ParamKind::Self_(_) => None,
        ParamKind::Pattern(pat) => {
            let name = match &pat.kind {
                PatternKind::Ident { name, .. } => java_value_name(&name.name),
                _ => "_arg".into(),
            };
            Some(format!("{} {}", java_type(&p.ty), name))
        }
    }
}

// ────────────────────────────────────────────────────────────────
// Item-level emitters
// ────────────────────────────────────────────────────────────────

/// struct → record (named/tuple) / 空类 (unit)
/// Java 17 record 天生满足 checkstyle 的 MemberName/ParameterName 与
/// RedundantModifier（不再手写 `public` 构造器与 `_0` 字段）。
fn java_struct(s: &StructDef) -> String {
    let name = java_type_name(&s.name.name);
    match &s.kind {
        StructKind::Named(fields) => {
            let field_strs: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let fname = f
                        .name
                        .as_ref()
                        .map(|n| java_value_name(&n.name))
                        .unwrap_or_else(|| format!("f{i}"));
                    format!("{} {}", java_type(&f.ty), fname)
                })
                .collect();
            format!("record {}({}) {{}}\n\n", name, field_strs.join(", "))
        }
        StructKind::Tuple(fields) if !fields.is_empty() => {
            // Java 没有结构化元组：record 分量按位置命名 f0/f1…（checkstyle MemberName
            // 要求 `^[a-z][a-zA-Z0-9]*$`，`_0` 不合法）。
            let parts: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| format!("{} f{}", java_type(&f.ty), i))
                .collect();
            format!("record {}({}) {{}}\n\n", name, parts.join(", "))
        }
        StructKind::Tuple(_) | StructKind::Unit => format!("final class {} {{}}\n\n", name),
    }
}

/// enum → sealed interface + **嵌套** record 变体（data）/ enum（unit，全单元变体）。
/// 嵌套是 javac `-Xlint:all -Werror` 的硬约束：顶层非 public record 被他文件引用会触发
/// `auxiliary class ... should not be accessed from outside its own source file` 警告；
/// 嵌套变体的引用是 `Action.Stop` / `Action.CallTool(...)`，既无警告又自限定。
fn java_enum(e: &EnumDef) -> String {
    let name = java_type_name(&e.name.name);
    let has_data = e
        .variants
        .iter()
        .any(|v| !matches!(&v.fields, StructKind::Unit));

    if !has_data {
        let mut out = format!("public enum {} {{\n", name);
        for (i, v) in e.variants.iter().enumerate() {
            let comma = if i < e.variants.len() - 1 { "," } else { ";" };
            out.push_str(&format!("  {}{}\n", java_const_name(&v.name.name), comma));
        }
        out.push_str("}\n\n");
        out
    } else {
        // 全部子类型都在同一编译单元内：permits 可省略并由编译器推断。
        let mut out = format!("sealed interface {} {{\n", name);
        for v in &e.variants {
            let vname = java_type_name(&v.name.name);
            match &v.fields {
                StructKind::Unit => {
                    out.push_str(&format!(
                        "  record {}() implements {} {{}}\n\n",
                        vname, name
                    ));
                }
                StructKind::Named(fields) => {
                    let field_strs: Vec<String> = fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| {
                            let fname = f
                                .name
                                .as_ref()
                                .map(|n| java_value_name(&n.name))
                                .unwrap_or_else(|| format!("f{i}"));
                            format!("{} {}", java_type(&f.ty), fname)
                        })
                        .collect();
                    out.push_str(&format!(
                        "  record {}({}) implements {} {{}}\n\n",
                        vname,
                        field_strs.join(", "),
                        name
                    ));
                }
                StructKind::Tuple(fields) if !fields.is_empty() => {
                    let parts: Vec<String> = fields
                        .iter()
                        .enumerate()
                        .map(|(i, f)| format!("{} f{}", java_type(&f.ty), i))
                        .collect();
                    out.push_str(&format!(
                        "  record {}({}) implements {} {{}}\n\n",
                        vname,
                        parts.join(", "),
                        name
                    ));
                }
                StructKind::Tuple(_) => {
                    out.push_str(&format!(
                        "  record {}() implements {} {{}}\n\n",
                        vname, name
                    ));
                }
            }
        }
        out.push_str("}\n\n");
        out
    }
}

/// trait → Java interface（契约级：默认方法体不可翻译时回退未实现桩）
fn java_trait(t: &TraitDef) -> String {
    let name = java_type_name(&t.name.name);
    let mut out = format!("interface {} {{\n", name);
    for ti in &t.items {
        if let TraitItem::FnSig(sig) = ti {
            let params: Vec<String> = sig.params.iter().filter_map(java_param).collect();
            let ret = sig
                .ret
                .as_ref()
                .map(|t| format!(" {}", java_type(t)))
                .unwrap_or_else(|| " void".into());
            out.push_str(&format!(
                "  {} {}({});\n",
                ret,
                java_method_name(&sig.name.name),
                params.join(", ")
            ));
        } else if let TraitItem::Fn(f) = ti {
            let params: Vec<String> = f.params.iter().filter_map(java_param).collect();
            let ret = f
                .ret
                .as_ref()
                .map(|t| format!(" {}", java_type(t)))
                .unwrap_or_else(|| " void".into());
            let returns_value = f.ret.is_some() && ret.trim() != "void";
            out.push_str(&format!(
                "  default {} {}({}) {{\n",
                ret,
                java_method_name(&f.name.name),
                params.join(", ")
            ));
            match &f.body {
                Some(body) if java_body_translatable(body) => {
                    out.push_str(&emit_fn_body_java(body, 2, returns_value));
                }
                _ => out.push_str(&java_stub_body(2, &f.name.name)),
            }
            out.push_str("  }\n");
        }
    }
    out.push_str("}\n\n");
    out
}

/// contract 桩：如实抛「未实现」（绝不输出半截翻译的函数体）
fn java_stub_body(indent: usize, name: &str) -> String {
    let pad = " ".repeat(indent);
    format!(
        "{pad}throw new UnsupportedOperationException(\n{pad}    \"dhv: {name} 未翻译 — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译\");\n"
    )
}

/// Java 函数体投射的能力边界：命中无法可靠翻译的构造时回退 contract 桩。
/// 判据是「生成物必须可编译且过 pmd」——闭包 / if-let / while-let / 元组 /
/// 循环内对象构造（pmd AvoidInstantiatingObjectsInLoops）等语法级映射无法保证，
/// 宁可如实抛未实现，也不输出半截错误代码。
fn java_body_translatable(body: &BlockExpr) -> bool {
    java_block_ok(body, &mut false)
}

fn java_block_ok(block: &BlockExpr, in_loop: &mut bool) -> bool {
    block.stmts.iter().all(|stmt| java_stmt_ok(stmt, in_loop))
        && block
            .tail
            .as_deref()
            .map(|e| java_expr_ok(e, in_loop))
            .unwrap_or(true)
}

fn java_stmt_ok(stmt: &Stmt, in_loop: &mut bool) -> bool {
    match stmt {
        Stmt::Let(l) => {
            if !matches!(&l.pattern.kind, PatternKind::Ident { .. }) || l.else_block.is_some() {
                return false;
            }
            l.init
                .as_ref()
                .map(|e| java_expr_ok(e, in_loop))
                .unwrap_or(true)
        }
        Stmt::Item(_) => false,
        Stmt::Empty(_) => true,
        Stmt::Expr { expr, .. } => java_expr_ok(expr, in_loop),
    }
}

fn java_callee_constructs_object(callee: &Expr) -> bool {
    let ExprKind::Path(p) = &callee.kind else {
        return false;
    };
    let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
    matches!(
        segs.as_slice(),
        ["Vec", "new"] | ["HashMap", "new"] | ["HashSet", "new"] | ["String", "new"] | [_, "new"]
    )
}

fn java_expr_ok(expr: &Expr, in_loop: &mut bool) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::Continue { .. } => true,
        ExprKind::Binary { lhs, rhs, .. } => {
            java_expr_ok(lhs, in_loop) && java_expr_ok(rhs, in_loop)
        }
        ExprKind::Unary { operand, .. } => java_expr_ok(operand, in_loop),
        ExprKind::Call { callee, args } => {
            if *in_loop && java_callee_constructs_object(callee) {
                return false;
            }
            java_expr_ok(callee, in_loop) && args.iter().all(|a| java_expr_ok(a, in_loop))
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            java_expr_ok(receiver, in_loop) && args.iter().all(|a| java_expr_ok(a, in_loop))
        }
        ExprKind::Field { base, .. } => java_expr_ok(base, in_loop),
        ExprKind::Index { base, index } => {
            java_expr_ok(base, in_loop) && java_expr_ok(index, in_loop)
        }
        ExprKind::Slice { base, range } => {
            java_expr_ok(base, in_loop)
                && range
                    .lo
                    .as_deref()
                    .map(|e| java_expr_ok(e, in_loop))
                    .unwrap_or(true)
                && range
                    .hi
                    .as_deref()
                    .map(|e| java_expr_ok(e, in_loop))
                    .unwrap_or(true)
        }
        ExprKind::Range(range) => {
            range
                .lo
                .as_deref()
                .map(|e| java_expr_ok(e, in_loop))
                .unwrap_or(true)
                && range
                    .hi
                    .as_deref()
                    .map(|e| java_expr_ok(e, in_loop))
                    .unwrap_or(true)
        }
        ExprKind::Assign { lhs, rhs } | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            java_expr_ok(lhs, in_loop) && java_expr_ok(rhs, in_loop)
        }
        ExprKind::If { cond, then, else_ } => {
            java_expr_ok(cond, in_loop)
                && java_block_ok(then, in_loop)
                && else_
                    .as_deref()
                    .map(|e| java_expr_ok(e, in_loop))
                    .unwrap_or(true)
        }
        ExprKind::Match { scrutinee, arms } => {
            java_expr_ok(scrutinee, in_loop)
                && arms.iter().all(|arm| {
                    arm.guard
                        .as_ref()
                        .map(|g| java_expr_ok(g, in_loop))
                        .unwrap_or(true)
                        && java_expr_ok(&arm.body, in_loop)
                })
        }
        ExprKind::Loop { body, .. } => {
            let prev = *in_loop;
            *in_loop = true;
            let ok = java_block_ok(body, in_loop);
            *in_loop = prev;
            ok
        }
        ExprKind::While { cond, body, .. } => {
            if !java_expr_ok(cond, in_loop) {
                return false;
            }
            let prev = *in_loop;
            *in_loop = true;
            let ok = java_block_ok(body, in_loop);
            *in_loop = prev;
            ok
        }
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => {
            if !matches!(
                &pattern.kind,
                PatternKind::Ident { .. } | PatternKind::Wildcard
            ) {
                return false;
            }
            if !java_expr_ok(iter, in_loop) {
                return false;
            }
            let prev = *in_loop;
            *in_loop = true;
            let ok = java_block_ok(body, in_loop);
            *in_loop = prev;
            ok
        }
        ExprKind::Array(items) => items.iter().all(|e| java_expr_ok(e, in_loop)),
        ExprKind::ArrayRepeat { elem, count } => {
            java_expr_ok(elem, in_loop) && java_expr_ok(count, in_loop)
        }
        ExprKind::Struct { fields, spread, .. } => {
            // record 构造 = `new`：pmd 的 AvoidInstantiatingObjectsInLoops 直接判违规
            if *in_loop {
                return false;
            }
            fields.iter().all(|f| {
                f.value
                    .as_ref()
                    .map(|v| java_expr_ok(v, in_loop))
                    .unwrap_or(true)
            }) && spread
                .as_deref()
                .map(|e| java_expr_ok(e, in_loop))
                .unwrap_or(true)
        }
        ExprKind::Macro { path, .. } => matches!(
            path.segments.last().map(|s| s.name.as_str()).unwrap_or(""),
            "format" | "println" | "print" | "eprintln"
        ),
        ExprKind::Block(b) => java_block_ok(b, in_loop),
        ExprKind::Break { value, .. } => value
            .as_deref()
            .map(|v| java_expr_ok(v, in_loop))
            .unwrap_or(true),
        ExprKind::Return(value) => value
            .as_deref()
            .map(|v| java_expr_ok(v, in_loop))
            .unwrap_or(true),
        ExprKind::Cast { expr, .. } => java_expr_ok(expr, in_loop),
        // 无法可靠翻译为目标语言且保持语义的构造
        ExprKind::IfLet { .. }
        | ExprKind::WhileLet { .. }
        | ExprKind::Closure { .. }
        | ExprKind::AsyncBlock { .. }
        | ExprKind::Try(_)
        | ExprKind::Await(_)
        | ExprKind::Tuple(_)
        | ExprKind::Native(_) => false,
    }
}

/// fn → static method (wrapped in a class if top-level)
fn java_fn(f: &FnDef, class_name: Option<&str>) -> String {
    let name = java_method_name(&f.name.name);
    let ret = f
        .ret
        .as_ref()
        .map(java_type)
        .unwrap_or_else(|| "void".into());
    let params: Vec<String> = f.params.iter().filter_map(java_param).collect();

    let mut out = String::new();
    match class_name {
        Some(cls) => out.push_str(&format!("public class {} {{\n", java_type_name(cls))),
        // 顶层 fn 在 Java 里非法（方法必须属于类型）—— 包进与文件同名的持有类。
        // 非 public：同包可见，且不占用「public 类名须等于文件名」的约束（文件里可能还有 public record）。
        None => out.push_str(&format!("final class {} {{\n", holder())),
    }
    out.push_str(&format!(
        "  public static {} {}({}) {{\n",
        ret,
        name,
        params.join(", ")
    ));
    let returns_value = f.ret.is_some() && ret != "void";
    match &f.body {
        Some(body) if java_body_translatable(body) => {
            out.push_str(&emit_fn_body_java(body, 2, returns_value));
        }
        _ => out.push_str(&java_stub_body(2, &f.name.name)),
    }
    out.push_str("  }\n");
    out.push_str("}\n\n");
    out
}

/// graph → 注释脚手架（contract 级：Java 无 graph/事件总线的运行时原语）。
/// 不生成 `main` 与逐语句体 —— 否则循环内的对象构造会触发 pmd
/// AvoidInstantiatingObjectsInLoops，且语义无法保证。HSL 原文留在围栏镜像里。
fn java_graph(g: &GraphDef, ctx: &CodegenContext) -> String {
    format!(
        "// graph {} — scale: {:?}\n// 拓扑与 AgentLoop 以 @dhv:hsl-mirror 内的 HSL 源为准\n// contract 级：graph 体不投射到 Java\nfinal class {} {{}}\n\n",
        g.name.name,
        ctx.scale,
        holder()
    )
}

/// impl → class implementing interface
fn java_impl(imp: &ImplDef) -> String {
    let self_name = match &imp.self_ty.kind {
        TypeKind::Path(pt) => java_type_name(&pt.path.last().name),
        _ => "HslImpl".into(),
    };
    let mut out = String::new();
    if let Some(trait_ty) = &imp.trait_ty {
        out.push_str(&format!(
            "final class {} implements {} {{\n",
            self_name,
            java_type(trait_ty)
        ));
    } else {
        out.push_str(&format!("final class {} {{\n", self_name));
    }
    for item in &imp.items {
        if let ImplItem::Fn(f) = item {
            let name = java_method_name(&f.name.name);
            let ret = f
                .ret
                .as_ref()
                .map(java_type)
                .unwrap_or_else(|| "void".into());
            let params: Vec<String> = f.params.iter().filter_map(java_param).collect();
            if imp.trait_ty.is_some() {
                out.push_str("  @Override\n");
            }
            out.push_str(&format!("  public {} {}({})", ret, name, params.join(", ")));
            out.push_str(" {\n");
            let returns_value = f.ret.is_some() && ret != "void";
            match &f.body {
                Some(body) if java_body_translatable(body) => {
                    out.push_str(&emit_fn_body_java(body, 3, returns_value));
                }
                _ => out.push_str(&java_stub_body(3, &f.name.name)),
            }
            out.push_str("  }\n");
        }
    }
    out.push_str("}\n\n");
    out
}

/// const → public static final（UPPER_SNAKE_CASE：checkstyle ConstantName）
fn java_const(c: &ConstDef) -> String {
    let name = java_const_name(&c.name.name);
    let ty = java_type(&c.ty);
    let val = emit_expr_java(&c.value, 0);
    // 顶层字段在 Java 里非法 —— 与 fn 同策略包进持有类
    format!(
        "final class {} {{\n  public static final {} {} = {};\n}}\n\n",
        holder(),
        ty,
        name,
        val
    )
}

/// typealias → 真实 alias 在 Java 不存在；保留说明注释（空文件的注释不影响编译）
fn java_typealias(a: &TypeAliasDef) -> String {
    format!(
        "// Type alias: {} = {}\n\n",
        java_type_name(&a.name.name),
        java_type(&a.ty)
    )
}

/// macro_rules → comment (Java has no macro system)
fn java_macro_rules(m: &MacroRulesDefinition) -> String {
    format!(
        "// Macro: {} ({} rules) — Java has no macro system\n\n",
        java_ident(&m.name.name),
        m.rules.len()
    )
}

// ────────────────────────────────────────────────────────────────
// 文件级 import 展开
// ────────────────────────────────────────────────────────────────

/// Java 标准库类型 → 单类型导入（checkstyle AvoidStarImport 禁止 `java.util.*`）
const JAVA_IMPORTS: &[(&str, &str)] = &[
    ("ArrayList", "java.util.ArrayList"),
    ("Arrays", "java.util.Arrays"),
    ("BiFunction", "java.util.function.BiFunction"),
    ("Collections", "java.util.Collections"),
    ("Collectors", "java.util.stream.Collectors"),
    ("Comparator", "java.util.Comparator"),
    ("Consumer", "java.util.function.Consumer"),
    ("Function", "java.util.function.Function"),
    ("HashMap", "java.util.HashMap"),
    ("HashSet", "java.util.HashSet"),
    ("IntStream", "java.util.stream.IntStream"),
    ("List", "java.util.List"),
    ("Map", "java.util.Map"),
    ("Objects", "java.util.Objects"),
    ("Optional", "java.util.Optional"),
    ("Predicate", "java.util.function.Predicate"),
    ("Set", "java.util.Set"),
    ("Stream", "java.util.stream.Stream"),
    ("Supplier", "java.util.function.Supplier"),
];

/// 收集代码里真正出现的标识符（跳过注释 / 字符串 / 字符字面量 —— 与 javac 的
/// UnusedImports 判定同口径，避免把镜像注释里的类型名误当成使用而多导入）。
fn java_code_identifiers(src: &str) -> std::collections::BTreeSet<String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = std::collections::BTreeSet::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
        } else if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                } else if chars[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.insert(chars[start..i].iter().collect());
        } else {
            i += 1;
        }
    }
    out
}

fn java_imports_for(src: &str) -> Vec<&'static str> {
    let idents = java_code_identifiers(src);
    let mut imports: Vec<&'static str> = JAVA_IMPORTS
        .iter()
        .filter(|(name, _)| idents.contains(*name))
        .map(|(_, path)| *path)
        .collect();
    imports.sort_unstable();
    imports
}

// ────────────────────────────────────────────────────────────────
// Block / statement emitter
// ────────────────────────────────────────────────────────────────

/// Emit a BlockExpr with indentation（语句语境：尾表达式按语句发射，不产生 return）
fn emit_block_java(block: &BlockExpr, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        out.push_str(&emit_stmt_java(stmt, &pad));
    }
    if let Some(tail) = &block.tail {
        match &tail.kind {
            ExprKind::Match { .. }
            | ExprKind::If { .. }
            | ExprKind::For { .. }
            | ExprKind::While { .. }
            | ExprKind::WhileLet { .. }
            | ExprKind::Loop { .. }
            | ExprKind::Block(_) => out.push_str(&emit_expr_java(tail, indent)),
            _ => out.push_str(&format!("{}{};\n", pad, emit_expr_java(tail, indent))),
        }
    }
    out
}

/// 值语境块：语句照常，尾表达式 `return`（if/match 递归按值语境发射）
fn emit_value_block_java(block: &BlockExpr, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        out.push_str(&emit_stmt_java(stmt, &pad));
    }
    if let Some(tail) = &block.tail {
        match &tail.kind {
            ExprKind::Match { scrutinee, arms } => {
                out.push_str(&emit_match_switch_expr(scrutinee, arms, &pad, indent))
            }
            ExprKind::If { cond, then, else_ } => {
                out.push_str(&emit_if_value_java(cond, then, else_, indent))
            }
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. } => {
                out.push_str(&format!("{}{};\n", pad, emit_expr_java(tail, indent)))
            }
            _ => out.push_str(&format!(
                "{}return {};\n",
                pad,
                emit_expr_java(tail, indent)
            )),
        }
    }
    out
}

/// 值语境 if / else-if 链：每个分支尾表达式翻成 return（此前分支值静默丢弃）
fn emit_if_value_java(
    cond: &Expr,
    then: &BlockExpr,
    else_: &Option<Box<Expr>>,
    indent: usize,
) -> String {
    let pad = " ".repeat(indent);
    let mut out = format!("{}if ({}) {{\n", pad, emit_expr_java(cond, indent));
    out.push_str(&emit_value_block_java(then, indent + 1));
    out.push_str(&format!("{}}}", pad));
    if let Some(els) = else_ {
        match &els.kind {
            ExprKind::If {
                cond: c2,
                then: t2,
                else_: e2,
            } => {
                out.push_str(&format!(
                    " else {}\n",
                    emit_if_value_java(c2, t2, e2, indent).trim_start()
                ));
            }
            ExprKind::Block(b) => {
                out.push_str(" else {\n");
                out.push_str(&emit_value_block_java(b, indent + 1));
                out.push_str(&format!("{}}}\n", pad));
            }
            _ => {
                out.push_str(&format!(
                    " else {{\n{}return {};\n{}}}\n",
                    " ".repeat(indent + 1),
                    emit_expr_java(els, indent + 1),
                    pad
                ));
            }
        }
    } else {
        out.push('\n');
    }
    out
}

/// 函数体：尾表达式 = 返回值（值语境）。此前一律走语句语境，返回值静默丢失。
fn emit_fn_body_java(block: &BlockExpr, indent: usize, returns_value: bool) -> String {
    if !returns_value {
        return emit_block_java(block, indent);
    }
    let pad = " ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        out.push_str(&emit_stmt_java(stmt, &pad));
    }
    if let Some(tail) = &block.tail {
        match &tail.kind {
            ExprKind::Match { scrutinee, arms } => {
                out.push_str(&emit_match_switch_expr(scrutinee, arms, &pad, indent))
            }
            ExprKind::If { cond, then, else_ } => {
                out.push_str(&emit_if_value_java(cond, then, else_, indent))
            }
            ExprKind::For { .. }
            | ExprKind::While { .. }
            | ExprKind::WhileLet { .. }
            | ExprKind::Loop { .. }
            | ExprKind::Block(_) => out.push_str(&emit_expr_java(tail, indent)),
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. } => {
                out.push_str(&format!("{}{};\n", pad, emit_expr_java(tail, indent)))
            }
            _ => out.push_str(&format!(
                "{}return {};\n",
                pad,
                emit_expr_java(tail, indent)
            )),
        }
    }
    out
}

/// 值语境 match → Java 21 switch 表达式（`return switch (x) { case A -> v; ... };`）。
/// 块臂用 `{ ... yield v; }`；无尾的块臂无法产出值（诚实注释 + yield null 由调用语言兜底）。
fn emit_match_switch_expr(scrutinee: &Expr, arms: &[MatchArm], pad: &str, indent: usize) -> String {
    let s = emit_expr_java(scrutinee, indent);
    let inner = " ".repeat(indent + 4);
    let mut out = format!("{}return switch ({}) {{\n", pad, s);
    let mut has_default = false;
    for arm in arms {
        let is_wild = matches!(&arm.pattern.kind, PatternKind::Wildcard);
        has_default = has_default || is_wild;
        let label = if is_wild {
            "default".to_string()
        } else {
            java_match_pattern(&arm.pattern)
        };
        let guard = arm
            .guard
            .as_ref()
            .map(|g| format!(" when {}", emit_expr_java(g, indent + 4)))
            .unwrap_or_default();
        let body = match &arm.body.kind {
            ExprKind::Block(b) => {
                let arm_pad = " ".repeat(indent + 6);
                let mut block_src = String::new();
                for stmt in &b.stmts {
                    block_src.push_str(&emit_stmt_java(stmt, &arm_pad));
                }
                let tail_src = b
                    .tail
                    .as_ref()
                    .map(|t| format!("{}yield {};\n", arm_pad, emit_expr_java(t, indent + 6)))
                    // 值语境里的空块无法产值：如实 yield null（此前产出缺 yield 的非法分支）
                    .unwrap_or_else(|| format!("{arm_pad}yield null;\n"));
                format!("{{\n{block_src}{tail_src}{inner}}}")
            }
            ExprKind::Break { .. } | ExprKind::Continue { .. } | ExprKind::Return(_) => {
                format!("{{ {}; }}", emit_expr_java(&arm.body, indent + 4))
            }
            _ => {
                // 统一用 yield 块：arm 值是长表达式时 gjf 的换行位置难以逐字复刻，
                // 显式块是稳定的（-Werror 下 javac 不报多余分支）。
                let value = emit_expr_java(&arm.body, indent + 6);
                format!("{{\n{}yield {};\n{inner}}}", " ".repeat(indent + 6), value)
            }
        };
        out.push_str(&format!("{inner}case {label}{guard} -> {body}\n"));
    }
    if !has_default {
        // S6 在编译期已保证穷尽；Java 侧补一个兜底分支让 javac 也认为穷尽
        out.push_str(&format!(
            "{inner}default -> throw new IllegalStateException(\"dhv: match 不穷尽\");\n"
        ));
    }
    out.push_str(&format!("{}}};\n", pad));
    out
}

fn emit_stmt_java(stmt: &Stmt, pad: &str) -> String {
    match stmt {
        Stmt::Let(l) => emit_let_java(l, pad),
        Stmt::Item(_) | Stmt::Empty(_) => String::new(),
        Stmt::Expr { expr, has_semi: _ } => {
            let expr_str = emit_expr_java(expr, pad.len());
            match &expr.kind {
                ExprKind::If { .. }
                | ExprKind::Match { .. }
                | ExprKind::For { .. }
                | ExprKind::While { .. }
                | ExprKind::WhileLet { .. }
                | ExprKind::Loop { .. }
                | ExprKind::Block(_) => {
                    format!("{}\n", expr_str)
                }
                _ => format!("{}{};\n", pad, expr_str),
            }
        }
    }
}

fn emit_let_java(l: &LetStmt, pad: &str) -> String {
    let name = match &l.pattern.kind {
        PatternKind::Ident { name, .. } => java_value_name(&name.name),
        _ => "_v".into(),
    };
    let init = l.init.as_ref().map(|e| emit_expr_java(e, pad.len()));
    // 无注解但初始值是数据枚举变体（`let a = Action::Stop`）时，声明类型取枚举接口 ——
    // `var a = new Action.Stop()` 会把静态类型推成 Stop，后续 switch 的其它变体模式全部不兼容。
    let inferred_enum_ty =
        l.ty.is_none()
            .then_some(())
            .and_then(|_| match l.init.as_ref().map(|e| &e.kind) {
                Some(ExprKind::Path(p)) if p.segments.len() == 2 => {
                    let head = &p.segments[0].name;
                    file_ctx()
                        .data_enums
                        .contains(head)
                        .then(|| java_type_name(head))
                }
                _ => None,
            });
    let ty_str = l.ty.as_ref().map(java_type).or(inferred_enum_ty);
    // let mut 才能再赋值 —— 不可变绑定才加 final（此前一律 final → 赋值处 javac 报错）
    let fin = if l.mutable { "" } else { "final " };

    match (ty_str, init) {
        (Some(ty), Some(expr_str)) => {
            format!("{}{}{} {} = {};\n", pad, fin, ty, name, expr_str)
        }
        (None, Some(expr_str)) => {
            format!("{}{}var {} = {};\n", pad, fin, name, expr_str)
        }
        (Some(ty), None) => {
            format!("{}{}{} {};\n", pad, fin, ty, name)
        }
        (None, None) => {
            format!("{}var {};\n", pad, name)
        }
    }
}

// ────────────────────────────────────────────────────────────────
// Expression emitter
// ────────────────────────────────────────────────────────────────

fn emit_expr_java(expr: &Expr, indent: usize) -> String {
    let pad = " ".repeat(indent);
    match &expr.kind {
        ExprKind::Literal(lit) => java_literal(lit),
        ExprKind::Path(p) => {
            let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
            match segs.as_slice() {
                ["Option", "None"] => "Optional.empty()".into(),
                [name] => {
                    let ctx = file_ctx();
                    if ctx.consts.contains(*name) {
                        java_const_name(name)
                    } else {
                        java_value_name(name)
                    }
                }
                [head, tail] => {
                    let ctx = file_ctx();
                    if ctx.data_enums.contains(*head) {
                        // 数据枚举的变体是 sealed interface 里**嵌套**的 record —— 构造要限定
                        // 枚举名（new Action.Stop()）；单元变体是无分量 record，同样要 new。
                        format!("new {}.{}()", java_type_name(head), java_type_name(tail))
                    } else {
                        // 全单元枚举：Enum.Variant（变体是 UPPER_SNAKE 常量）
                        format!("{}.{}", java_type_name(head), java_const_name(tail))
                    }
                }
                _ => {
                    let segs: Vec<String> =
                        p.segments.iter().map(|s| java_ident(&s.name)).collect();
                    segs.join(".")
                }
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            let l = emit_expr_java(lhs, indent);
            let r = emit_expr_java(rhs, indent);
            let op_str = java_binop(op);
            format!("({} {} {})", l, op_str, r)
        }
        ExprKind::Unary { op, operand } => {
            let e = emit_expr_java(operand, indent);
            match op {
                UnaryOp::Neg => format!("(-{})", e),
                UnaryOp::Not => format!("(!{})", e),
                UnaryOp::Deref | UnaryOp::Ref | UnaryOp::RefMut => e,
            }
        }
        ExprKind::Call { callee, args } => {
            let a: Vec<String> = args.iter().map(|a| emit_expr_java(a, indent)).collect();
            if let ExprKind::Path(p) = &callee.kind {
                let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
                match segs.as_slice() {
                    // 内建构造通道：Java 没有 String.from / Vec::new 这类写法
                    ["String", "from"] | ["String", "new"] => {
                        if let Some(x) = a.first() {
                            return x.clone();
                        }
                    }
                    ["Vec", "new"] => return "new ArrayList<>()".into(),
                    ["HashMap", "new"] => return "new HashMap<>()".into(),
                    ["HashSet", "new"] => return "new HashSet<>()".into(),
                    ["Option", "Some"] => {
                        if let Some(x) = a.first() {
                            return format!("Optional.ofNullable({x})");
                        }
                    }
                    // Result 在 java_type 里映射为 T —— Ok/Err 直接取载荷
                    ["Result", "Ok"] | ["Result", "Err"] => {
                        if let Some(x) = a.first() {
                            return x.clone();
                        }
                    }
                    [ty, "new"] => return format!("new {}({})", java_type_name(ty), a.join(", ")),
                    // 数据枚举变体的 tuple 构造（`Shape::Circle(3.0)`）—— 变体是嵌套 record
                    [enum_name, variant] if file_ctx().data_enums.contains(*enum_name) => {
                        return format!(
                            "new {}.{}({})",
                            java_type_name(enum_name),
                            java_type_name(variant),
                            a.join(", ")
                        )
                    }
                    // 跨文件调用：默认包无法 static import —— 限定其所在文件的持有类
                    [name] => {
                        let ctx = file_ctx();
                        if let Some(home) = ctx.homes.get(*name) {
                            if home != &ctx.holder {
                                return format!(
                                    "{}.{}({})",
                                    java_type_name(home),
                                    java_method_name(name),
                                    a.join(", ")
                                );
                            }
                        }
                        return format!("{}({})", java_method_name(name), a.join(", "));
                    }
                    _ => {}
                }
            }
            let f = emit_expr_java(callee, indent);
            format!("{}({})", f, a.join(", "))
        }
        ExprKind::MethodCall {
            receiver,
            method,
            generic_args: _,
            args,
        } => {
            let recv = emit_expr_java(receiver, indent);
            let mname = java_ident(&method.name);
            let a: Vec<String> = args.iter().map(|a| emit_expr_java(a, indent)).collect();
            java_std_method_call(&recv, &mname, &a)
        }
        ExprKind::Field { base, field } => {
            let b = emit_expr_java(base, indent);
            let fname = match field {
                // record 的字段是私有分量 + 同名访问器 —— 字段读取必须走 `x.f()`
                FieldIndex::Named(id) => format!("{}()", java_value_name(&id.name)),
                // 元组分量按位置命名为 f0/f1…（record 访问器）
                FieldIndex::Index(i, _) => format!("f{}()", i),
            };
            format!("{}.{}", b, fname)
        }
        ExprKind::Index { base, index } => {
            let b = emit_expr_java(base, indent);
            let i = emit_expr_java(index, indent);
            format!("{}.get({})", b, i)
        }
        ExprKind::Slice { base, range } => {
            let b = emit_expr_java(base, indent);
            let lo_s = range
                .lo
                .as_ref()
                .map(|e| emit_expr_java(e, indent))
                .unwrap_or_else(|| "0".into());
            let hi_s = range
                .hi
                .as_ref()
                .map(|e| emit_expr_java(e, indent))
                .unwrap_or_else(|| format!("{}.size()", b));
            format!("{}.subList({}, {})", b, lo_s, hi_s)
        }
        ExprKind::Range(re) => {
            let lo_s = re
                .lo
                .as_ref()
                .map(|e| emit_expr_java(e, indent))
                .unwrap_or_else(|| "0".into());
            let hi_s = re
                .hi
                .as_ref()
                .map(|e| emit_expr_java(e, indent))
                .unwrap_or_else(|| "".into());
            if re.inclusive {
                format!("IntStream.rangeClosed({}, {})", lo_s, hi_s)
            } else {
                format!("IntStream.range({}, {})", lo_s, hi_s)
            }
        }
        ExprKind::Assign { lhs, rhs } => {
            let t = emit_expr_java(lhs, indent);
            let v = emit_expr_java(rhs, indent);
            format!("{} = {}", t, v)
        }
        ExprKind::CompoundAssign { op, lhs, rhs } => {
            let t = emit_expr_java(lhs, indent);
            let v = emit_expr_java(rhs, indent);
            let op_str = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Rem => "%",
                BinaryOp::BitAnd => "&",
                BinaryOp::BitOr => "|",
                BinaryOp::BitXor => "^",
                BinaryOp::Shl => "<<",
                BinaryOp::Shr => ">>",
                _ => "+",
            };
            format!("{} {}= {}", t, op_str, v)
        }
        ExprKind::If { cond, then, else_ } => {
            let c = emit_expr_java(cond, indent);
            let mut out = format!("{}if ({}) {{\n", pad, c);
            out.push_str(&emit_block_java(then, indent + 2));
            out.push_str(&format!("{}}}", pad));
            if let Some(els) = else_ {
                match &els.kind {
                    ExprKind::If { .. } => {
                        let else_code = emit_expr_java(els, indent);
                        let stripped = else_code.trim_start();
                        out.push_str(&format!(" else {}\n", stripped));
                    }
                    ExprKind::Block(b) => {
                        out.push_str(" else {\n");
                        out.push_str(&emit_block_java(b, indent + 2));
                        out.push_str(&format!("{}}}\n", pad));
                    }
                    _ => {
                        out.push_str(" else {\n");
                        out.push_str(&format!(
                            "{}    // else: {}\n",
                            pad,
                            emit_expr_java(els, indent + 2)
                        ));
                        out.push_str(&format!("{}}}\n", pad));
                    }
                }
            } else {
                out.push('\n');
            }
            out
        }
        ExprKind::Match { scrutinee, arms } => {
            let s = emit_expr_java(scrutinee, indent);
            let mut out = format!("{}switch ({}) {{\n", pad, s);
            for (i, arm) in arms.iter().enumerate() {
                if let Some(guard) = &arm.guard {
                    out.push_str(&format!(
                        "{}    case {} when {} -> {{\n",
                        pad,
                        java_match_pattern(&arm.pattern),
                        emit_expr_java(guard, indent + 4)
                    ));
                } else if matches!(&arm.pattern.kind, PatternKind::Wildcard) {
                    out.push_str(&format!("{}    default -> {{\n", pad));
                } else {
                    out.push_str(&format!(
                        "{}    case {} -> {{\n",
                        pad,
                        java_match_pattern(&arm.pattern)
                    ));
                }
                // Emit body as block
                let body_str = emit_expr_java(&arm.body, indent + 3);
                match &arm.body.kind {
                    ExprKind::Block(b) => {
                        out.push_str(&emit_block_java(b, indent + 3));
                    }
                    _ => {
                        // 箭头臂里的语句需要分号（此前 `break` / 调用缺 `;` → javac 报错）
                        let needs_semi = !matches!(
                            &arm.body.kind,
                            ExprKind::If { .. }
                                | ExprKind::Match { .. }
                                | ExprKind::Loop { .. }
                                | ExprKind::While { .. }
                        );
                        out.push_str(&format!(
                            "{}        {}{}\n",
                            pad,
                            body_str,
                            if needs_semi { ";" } else { "" }
                        ));
                    }
                }
                out.push_str(&format!("{}    }}\n", pad));
                if matches!(&arm.pattern.kind, PatternKind::Wildcard) && i == arms.len() - 1 {
                    // default must be last; no break needed
                }
            }
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::For {
            label,
            pattern,
            iter,
            body,
        } => {
            let vname = match &pattern.kind {
                PatternKind::Ident { name, .. } => java_value_name(&name.name),
                PatternKind::Wildcard => "_".into(),
                _ => "_v".into(),
            };
            let iter_expr = emit_expr_java(iter, indent);
            let lbl = push_loop_label(label.as_ref().map(|l| l.name.as_str()));
            let mut out = String::new();
            match &iter.kind {
                ExprKind::Range(re) => {
                    let lo_s = re
                        .lo
                        .as_ref()
                        .map(|e| emit_expr_java(e, indent))
                        .unwrap_or_else(|| "0".into());
                    let hi_s = re
                        .hi
                        .as_ref()
                        .map(|e| emit_expr_java(e, indent))
                        .unwrap_or_else(|| "".into());
                    if re.inclusive {
                        out.push_str(&format!(
                            "{}{}: for (int {} = {}; {} <= {}; {}++) {{\n",
                            pad, lbl, vname, lo_s, vname, hi_s, vname
                        ));
                    } else {
                        out.push_str(&format!(
                            "{}{}: for (int {} = {}; {} < {}; {}++) {{\n",
                            pad, lbl, vname, lo_s, vname, hi_s, vname
                        ));
                    }
                }
                _ => {
                    out.push_str(&format!(
                        "{}{}: for (var {} : {}) {{\n",
                        pad, lbl, vname, iter_expr
                    ));
                }
            }
            out.push_str(&emit_block_java(body, indent + 2));
            out.push_str(&format!("{}}}\n", pad));
            pop_loop_label();
            out
        }
        ExprKind::While { label, cond, body } => {
            let c = emit_expr_java(cond, indent);
            let lbl = push_loop_label(label.as_ref().map(|l| l.name.as_str()));
            let mut out = format!("{}{}: while ({}) {{\n", pad, lbl, c);
            out.push_str(&emit_block_java(body, indent + 2));
            out.push_str(&format!("{}}}\n", pad));
            pop_loop_label();
            out
        }
        ExprKind::WhileLet {
            label,
            pattern,
            expr: scrut,
            body,
        } => {
            let e = emit_expr_java(scrut, indent);
            let lbl = push_loop_label(label.as_ref().map(|l| l.name.as_str()));
            let mut out = String::new();
            match &pattern.kind {
                PatternKind::Ident { name, .. } => {
                    out.push_str(&format!("{}{}: while ({} != null) {{\n", pad, lbl, e));
                    out.push_str(&format!(
                        "{}    var {} = {};\n",
                        pad,
                        java_value_name(&name.name),
                        e
                    ));
                }
                _ => {
                    out.push_str(&format!("{}{}: while (true) {{\n", pad, lbl));
                    out.push_str(&format!(
                        "{}    // while-let pattern: {}\n",
                        pad,
                        java_match_pattern(pattern)
                    ));
                    out.push_str(&format!("{}    if (!(false)) break {lbl};\n", pad));
                }
            }
            out.push_str(&emit_block_java(body, indent + 2));
            out.push_str(&format!("{}}}\n", pad));
            pop_loop_label();
            out
        }
        ExprKind::Loop { label, body } => {
            let lbl = push_loop_label(label.as_ref().map(|l| l.name.as_str()));
            let mut out = format!("{}{}: while (true) {{\n", pad, lbl);
            out.push_str(&emit_block_java(body, indent + 2));
            out.push_str(&format!("{}}}\n", pad));
            pop_loop_label();
            out
        }
        ExprKind::IfLet {
            pattern,
            expr: scrut,
            then,
            else_,
        } => {
            let e = emit_expr_java(scrut, indent);
            let mut out = String::new();
            match &pattern.kind {
                PatternKind::Ident { name, .. } => {
                    out.push_str(&format!("{}if ({} != null) {{\n", pad, e));
                    out.push_str(&format!(
                        "{}    var {} = {};\n",
                        pad,
                        java_value_name(&name.name),
                        e
                    ));
                }
                PatternKind::Path(p) => {
                    out.push_str(&format!(
                        "{}if ({} instanceof {}) {{\n",
                        pad,
                        e,
                        java_pattern_type(p)
                    ));
                }
                PatternKind::TupleStruct { path, .. } => {
                    out.push_str(&format!(
                        "{}if ({} instanceof {}) {{\n",
                        pad,
                        e,
                        java_pattern_type(path)
                    ));
                }
                PatternKind::Struct { path, .. } => {
                    out.push_str(&format!(
                        "{}if ({} instanceof {}) {{\n",
                        pad,
                        e,
                        java_pattern_type(path)
                    ));
                }
                PatternKind::Literal(lit) => {
                    let lv = java_pattern_literal(lit);
                    out.push_str(&format!("{}if ({}.equals({})) {{\n", pad, e, lv));
                }
                _ => {
                    out.push_str(&format!(
                        "{}if (true /* if-let: {} */) {{\n",
                        pad,
                        java_match_pattern(pattern)
                    ));
                }
            }
            out.push_str(&emit_block_java(then, indent + 2));
            out.push_str(&format!("{}}}", pad));
            if let Some(els) = else_ {
                match &els.kind {
                    ExprKind::Block(b) => {
                        out.push_str(" else {\n");
                        out.push_str(&emit_block_java(b, indent + 2));
                        out.push_str(&format!("{}}}\n", pad));
                    }
                    ExprKind::If { .. } => {
                        let else_code = emit_expr_java(els, indent);
                        let stripped = else_code.trim_start();
                        out.push_str(&format!(" else {}\n", stripped));
                    }
                    _ => {
                        out.push_str(" else {\n");
                        out.push_str(&format!("{}    // else\n", pad));
                        out.push_str(&format!("{}}}\n", pad));
                    }
                }
            } else {
                out.push('\n');
            }
            out
        }
        ExprKind::Closure { params, body, .. } => {
            let param_strs: Vec<String> = params
                .iter()
                .map(|p| match &p.kind {
                    ParamKind::Pattern(pat) => match &pat.kind {
                        PatternKind::Ident { name, .. } => java_value_name(&name.name),
                        _ => "_arg".into(),
                    },
                    ParamKind::Self_(_) => "_self".into(),
                })
                .collect();
            let body_expr = emit_expr_java(body, indent);
            format!("({}) -> {}", param_strs.join(", "), body_expr)
        }
        ExprKind::Return(value) => {
            if let Some(v) = value {
                format!("return {}", emit_expr_java(v, indent))
            } else {
                "return".into()
            }
        }
        ExprKind::Break { label, value } => {
            // HSL 的 break 跳出循环；Java 里 switch 箭头块内的裸 break 只跳出 switch —— 用循环标签
            let target = label
                .as_ref()
                .map(|lb| java_ident(&lb.name))
                .or_else(current_loop_label);
            let mut out = match target {
                Some(lbl) => format!("break {lbl}"),
                None => "break".to_string(),
            };
            if let Some(v) = value {
                out.push_str(&format!(" /* value: {} */", emit_expr_java(v, indent)));
            }
            out
        }
        ExprKind::Continue { label } => {
            let target = label
                .as_ref()
                .map(|lb| java_ident(&lb.name))
                .or_else(current_loop_label);
            match target {
                Some(lbl) => format!("continue {lbl}"),
                None => "continue".to_string(),
            }
        }
        ExprKind::Array(elems) => {
            let items: Vec<String> = elems.iter().map(|e| emit_expr_java(e, indent)).collect();
            if items.is_empty() {
                "List.of()".into()
            } else {
                format!("List.of({})", items.join(", "))
            }
        }
        ExprKind::ArrayRepeat { elem, count } => {
            let e = emit_expr_java(elem, indent);
            let c = emit_expr_java(count, indent);
            format!(
                "Collections.nCopies({}, {}).stream().collect(Collectors.toList())",
                c, e
            )
        }
        ExprKind::Struct {
            path,
            fields,
            spread,
        } => {
            // 数据枚举变体的结构体字面量（`Action::CallTool { .. }`）→ 嵌套 record 构造
            let name = java_variant_type(path).unwrap_or_else(|| java_type_name(&path.last().name));
            let field_strs: Vec<String> = fields
                .iter()
                .map(|f| match &f.name {
                    FieldIndex::Named(id) => {
                        let val = f
                            .value
                            .as_ref()
                            .map(|v| emit_expr_java(v, indent))
                            .unwrap_or_else(|| java_value_name(&id.name));
                        val.to_string()
                    }
                    FieldIndex::Index(_, _) => f
                        .value
                        .as_ref()
                        .map(|v| emit_expr_java(v, indent))
                        .unwrap_or_else(|| "0".into()),
                })
                .collect();
            let mut args = field_strs.join(", ");
            if let Some(spread_expr) = spread {
                if !args.is_empty() {
                    args.push_str(", ");
                }
                args.push_str(&format!(
                    "/* spread: {} */",
                    emit_expr_java(spread_expr, indent)
                ));
            }
            format!("new {}({})", name, args)
        }
        ExprKind::Tuple(elems) => {
            let items: Vec<String> = elems.iter().map(|e| emit_expr_java(e, indent)).collect();
            format!("new Tuple{}({})", elems.len(), items.join(", "))
        }
        ExprKind::Block(b) => {
            let mut out = format!("{}{{\n", pad);
            out.push_str(&emit_block_java(b, indent + 2));
            out.push_str(&format!("{}}}", pad));
            out
        }
        ExprKind::AsyncBlock { body, .. } => {
            let mut out = format!("{}/* async block */ {{\n", pad);
            out.push_str(&emit_block_java(body, indent + 2));
            out.push_str(&format!("{}}}", pad));
            out
        }
        ExprKind::Try(inner) => {
            let mut out = format!("{}try {{\n", pad);
            out.push_str(&format!("{}    {};\n", pad, emit_expr_java(inner, indent)));
            out.push_str(&format!("{}}} catch (Exception _e) {{\n", pad));
            out.push_str(&format!("{}    throw _e;\n", pad));
            out.push_str(&format!("{}}}", pad));
            out
        }
        ExprKind::Await(inner) => {
            let e = emit_expr_java(inner, indent);
            format!("{}.join()", e)
        }
        ExprKind::Cast { expr, ty } => {
            let e = emit_expr_java(expr, indent);
            let t = java_type(ty);
            format!("(({}) {})", t, e)
        }
        ExprKind::Macro { path, args } => {
            let macro_name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            java_macro(macro_name, args)
        }
        ExprKind::Native(nb) => {
            format!("/* native {} */ {}", nb.lang.name, nb.code)
        }
    }
}

// ────────────────────────────────────────────────────────────────
// Pattern emitter (for match/switch)
// ────────────────────────────────────────────────────────────────

/// 模式里引用数据枚举变体时的限定名（变体是 sealed interface 内嵌套的 record）：
/// `Action::Stop` → `Action.Stop`。非数据枚举返回 None（变体是 UPPER_SNAKE 常量）。
fn java_variant_type(p: &Path) -> Option<String> {
    let first = p.segments.first()?.name.as_str();
    if !file_ctx().data_enums.contains(first) {
        return None;
    }
    let last = p.segments.last()?.name.as_str();
    Some(format!(
        "{}.{}",
        java_type_name(first),
        java_type_name(last)
    ))
}

/// 模式的类型名：数据枚举变体 → `Enum.Variant`；普通类型 → `Type`。
fn java_pattern_type(p: &Path) -> String {
    java_variant_type(p).unwrap_or_else(|| java_type_name(&p.last().name))
}

fn java_match_pattern(pat: &Pattern) -> String {
    match &pat.kind {
        PatternKind::Wildcard => "default".into(),
        PatternKind::Ident { name, .. } => java_value_name(&name.name),
        PatternKind::Literal(lit) => java_pattern_literal(lit),
        PatternKind::Path(p) => {
            if java_variant_type(p).is_some() {
                // 数据枚举变体：switch 里要用类型模式绑定（case Action.Stop stop ->）
                format!(
                    "{} {}",
                    java_pattern_type(p),
                    java_binding_name(&p.last().name)
                )
            } else if p.segments.len() >= 2 {
                // 全单元枚举：Enum.CONST（Java 21 允许限定 enum 常量作 case 标签）
                format!(
                    "{}.{}",
                    java_type_name(&p.segments[0].name),
                    java_const_name(&p.last().name)
                )
            } else {
                java_type_name(&p.last().name)
            }
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let ty = java_pattern_type(path);
            if elems.is_empty() {
                // 无分量变体在 Java 里不能裸写类型（type pattern 需要绑定名）
                if java_variant_type(path).is_some() {
                    format!("{} {}", ty, java_binding_name(&path.last().name))
                } else {
                    ty
                }
            } else {
                // Java 21 record 模式：Name(var a, var b)
                let parts: Vec<String> = elems
                    .iter()
                    .map(|e| format!("var {}", java_match_pattern(e)))
                    .collect();
                format!("{}({})", ty, parts.join(", "))
            }
        }
        PatternKind::Struct { path, fields, .. } => {
            let ty = java_pattern_type(path);
            if fields.is_empty() {
                if java_variant_type(path).is_some() {
                    format!("{} {}", ty, java_binding_name(&path.last().name))
                } else {
                    ty
                }
            } else {
                // Java 21 record 模式：字段按声明顺序、全量解构（Name(var a, var b)）
                let parts: Vec<String> = fields
                    .iter()
                    .map(|f| match &f.pattern {
                        Some(p) => format!("var {}", java_match_pattern(p)),
                        None => format!("var {}", java_value_name(&f.name.name)),
                    })
                    .collect();
                format!("{}({})", ty, parts.join(", "))
            }
        }
        PatternKind::Tuple { elems, .. } => elems
            .iter()
            .map(java_match_pattern)
            .collect::<Vec<_>>()
            .join(", "),
        PatternKind::Or(pats) => pats
            .iter()
            .map(java_match_pattern)
            .collect::<Vec<_>>()
            .join(", "),
        PatternKind::Range { lo, hi, inclusive } => {
            // Pattern Range uses Box<Pattern>, not Box<Expr>
            let l = match &lo.kind {
                PatternKind::Literal(lit) => java_pattern_literal(lit),
                _ => "?".into(),
            };
            let h = match &hi.kind {
                PatternKind::Literal(lit) => java_pattern_literal(lit),
                _ => "?".into(),
            };
            if *inclusive {
                format!("{} .. {}", l, h)
            } else {
                format!("{} ... {}", l, h)
            }
        }
        PatternKind::Rest => "...".into(),
    }
}

fn java_pattern_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Bool(b) => b.to_string(),
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            let mut s = value.to_string();
            if !s.contains('.') {
                s.push_str(".0");
            }
            s
        }
        // 裸 value 直接拼进双引号 = 引号 / 反斜杠 / 换行原样落盘（"a "b"" 直接语法错）
        LiteralKind::Str { value, .. } => java_str_lit(value),
        LiteralKind::Char(c) => java_char_lit(*c),
    }
}

// ────────────────────────────────────────────────────────────────
// Helpers
// ────────────────────────────────────────────────────────────────

fn java_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        LiteralKind::Int { value, suffix, .. } => {
            let mut s = value.to_string();
            match suffix {
                Some(IntSuffix::I8) | Some(IntSuffix::U8) => s.push_str("/* byte */"),
                Some(IntSuffix::I16) | Some(IntSuffix::U16) => s.push_str("/* short */"),
                Some(IntSuffix::I32) => {}
                Some(IntSuffix::U32) | Some(IntSuffix::I64) | Some(IntSuffix::U64) => s.push('L'),
                Some(IntSuffix::Usize) | Some(IntSuffix::Isize) => s.push('L'),
                Some(IntSuffix::I128) | Some(IntSuffix::U128) => s.push_str("/* big */"),
                None => {}
            }
            s
        }
        LiteralKind::Float { value, suffix } => {
            let mut s = value.to_string();
            if !s.contains('.') {
                s.push_str(".0");
            }
            match suffix {
                Some(FloatSuffix::F32) => s.push('f'),
                Some(FloatSuffix::F64) | None => {}
            }
            s
        }
        // 裸 value 直接拼进双引号 = 引号 / 反斜杠 / 换行原样落盘（"a "b"" 直接语法错）
        LiteralKind::Str { value, .. } => java_str_lit(value),
        LiteralKind::Char(c) => java_char_lit(*c),
    }
}

fn java_binop(op: &BinaryOp) -> &'static str {
    match op {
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
    }
}

/// Java std method dispatch (50+ methods, aligned with registry.ts Java branches)
fn java_std_method_call(recv: &str, name: &str, args: &[String]) -> String {
    let a0 = || args.first().map(|s| s.as_str()).unwrap_or("");
    let a1 = || args.get(1).map(|s| s.as_str()).unwrap_or("");
    match name {
        // Vec/List methods
        "push" | "push_back" => format!("{}.add({})", recv, a0()),
        "pop" => format!("{}.remove({}.size() - 1)", recv, recv),
        "len" | "size" | "length" => format!("{}.size()", recv),
        "is_empty" | "empty" => format!("{}.isEmpty()", recv),
        "clear" => format!("{}.clear()", recv),
        "contains" => format!("{}.contains({})", recv, a0()),
        "sort" => format!("{}.sort(null)", recv),
        "reverse" => format!("{}.reverse()", recv),
        "first" => format!("{}.get(0)", recv),
        "last" => format!("{}.get({}.size() - 1)", recv, recv),
        "get" => format!("{}.get({})", recv, a0()),
        "remove_at" => format!("{}.remove((int){})", recv, a0()),
        "insert_at" => format!("{}.add((int){}, {})", recv, a0(), a1()),
        "extend" => format!("{}.addAll({})", recv, a0()),
        "clone" => format!("new ArrayList<>({})", recv),
        "capacity" => format!("{}/* capacity */", recv),
        "with_capacity" => format!("new ArrayList<>({})", a0()),
        "retain" => format!("{}.removeIf({})", recv, a0()),
        "dedup" => format!("{}/* dedup */", recv),
        "find" => format!("{}.stream().filter({}).findFirst()", recv, a0()),
        "position" => format!("{}.indexOf({})", recv, a0()),
        "binary_search" => format!("{}.indexOf({})", recv, a0()),
        "chunk" => format!("{}/* chunk */", recv),
        "windows" => format!("{}/* windows */", recv),
        "chunks" => format!("{}/* chunks */", recv),
        "zip" => format!("{}/* zip */", recv),
        "unzip" => format!("{}/* unzip */", recv),
        "flatten" => format!(
            "{}.stream().flatMap({}).collect(Collectors.toList())",
            recv,
            a0()
        ),
        "fold" => format!("{}.stream().reduce({})", recv, a0()),
        "all" => format!("{}.stream().allMatch({})", recv, a0()),
        "any" => format!("{}.stream().anyMatch({})", recv, a0()),
        "sum" => format!("{}.stream().mapToInt(Integer::parseInt).sum()", recv),
        "product" => format!("{}/* product */", recv),
        "count" => format!("{}.size()", recv),
        "min_by" => format!("{}.stream().min({}).orElseThrow()", recv, a0()),
        "max_by" => format!("{}.stream().max({}).orElseThrow()", recv, a0()),
        "filter" => format!(
            "{}.stream().filter({}).collect(Collectors.toList())",
            recv,
            a0()
        ),
        "map" => format!(
            "{}.stream().map({}).collect(Collectors.toList())",
            recv,
            a0()
        ),
        "collect" => format!("{}.stream().collect(Collectors.toList())", recv),
        "iter" => format!("{}.iterator()", recv),
        "next" => format!("{}.next()", recv),
        // String methods
        "to_string" | "to_str" => format!("{}.toString()", recv),
        "trim" => format!("{}.trim()", recv),
        "to_lowercase" | "to_lower" => format!("{}.toLowerCase()", recv),
        "to_uppercase" | "to_upper" => format!("{}.toUpperCase()", recv),
        "starts_with" => format!("{}.startsWith({})", recv, a0()),
        "ends_with" => format!("{}.endsWith({})", recv, a0()),
        "replace" => format!("{}.replace({}.replace({}, {}))", recv, recv, a0(), a1()),
        "split" => format!("{}.split({})", recv, a0()),
        "join" => format!("String.join({}.toArray(new String[0]))", a0()),
        "repeat" => format!("{}.repeat((int){})", recv, a0()),
        "chars" | "char_count" => format!("{}.length()", recv),
        "split_whitespace" => format!("{}.trim().split(\"\\\\s+\")", recv),
        "lines" => format!("{}.split(\"\\n\")", recv),
        "parse" => format!("{}.parse{}()", recv, ""),
        "append" => format!("{}.append({})", recv, a0()),
        // Map methods
        "insert" => format!("{}.put({}, {})", recv, a0(), a1()),
        "remove" => format!("{}.remove({})", recv, a0()),
        "contains_key" => format!("{}.containsKey({})", recv, a0()),
        "keys" => format!("{}.keySet()", recv),
        "values" => format!("{}.values()", recv),
        "entries" => format!("{}.entrySet()", recv),
        // Option methods
        "is_some" => format!("{}.isPresent()", recv),
        "is_none" => format!("{}.isEmpty()", recv),
        "unwrap" => format!("{}.get()", recv),
        "expect" => format!("{}.orElseThrow()", recv),
        "unwrap_or" => format!("{}.orElse({})", recv, a0()),
        "ok_or" => format!("{}.orElseThrow()", recv),
        "or" => format!("{}.or(() -> {})", recv, a0()),
        "and_then" => format!("{}.flatMap({})", recv, a0()),
        "unwrap_or_else" => format!("{}.orElseGet({})", recv, a0()),
        // Math
        "abs" => format!("Math.abs({})", a0()),
        "min" => format!("Math.min({}, {})", a0(), a1()),
        "max" => format!("Math.max({}, {})", a0(), a1()),
        "floor" => format!("(long)Math.floor({})", a0()),
        "ceil" => format!("(long)Math.ceil({})", a0()),
        "round" => format!("Math.round({})", a0()),
        "sqrt" => format!("Math.sqrt({})", a0()),
        // Generic / fallback
        _ => {
            if args.is_empty() {
                format!("{}.{}()", recv, java_method_name(name))
            } else {
                format!("{}.{}({})", recv, java_method_name(name), args.join(", "))
            }
        }
    }
}

// ────────────────────────────────────────────────────────────────
// 宏：format! / println! / print! / eprintln!
// ────────────────────────────────────────────────────────────────

/// Java 字符串字面量转义
fn java_str_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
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

/// Java char 字面量转义（裸 `'` 截断字面量；裸换行不在字符字面量的合法字符集内）
fn java_char_lit(c: char) -> String {
    let mut out = String::with_capacity(4);
    out.push('\'');
    match c {
        '\'' => out.push_str("\\'"),
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        c => out.push(c),
    }
    out.push('\'');
    out
}

/// HSL 格式串 → java.util.Formatter 格式串（{} / {:?} → %s；{{ }} → 字面花括号）
fn java_format_string(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                } else {
                    // 跳过占位符说明符（{:?} / {:>8} 等），统一映射为 %s
                    for d in chars.by_ref() {
                        if d == '}' {
                            break;
                        }
                    }
                    out.push_str("%s");
                }
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                }
                out.push('}');
            }
            c => out.push(c),
        }
    }
    out
}

/// 宏 token → Java 表达式文本（标识符 / 字面量 / 路径 / 方法调用 / 下标，其余原样拼接）
fn java_tt(tokens: &[TokenTree]) -> String {
    let mut out = String::new();
    let mut prev_ident = false;
    let mut i = 0usize;
    while i < tokens.len() {
        // `recv.method(args)` 形态：走方法映射（`args.len()` → `args.size()`，Java 容器无 len()）
        if let (
            TokenTree::Token(Token::Ident(recv), _),
            Some(TokenTree::Token(Token::Punct(dot), _)),
            Some(TokenTree::Token(Token::Ident(m), _)),
            Some(TokenTree::Delimited {
                delim: Delimiter::Paren,
                tokens: argt,
                ..
            }),
        ) = (
            &tokens[i],
            tokens.get(i + 1),
            tokens.get(i + 2),
            tokens.get(i + 3),
        ) {
            if dot == "." {
                let args = java_macro_args(argt);
                out.push_str(&java_std_method_call(&java_value_name(recv), m, &args));
                i += 4;
                prev_ident = false;
                continue;
            }
        }
        let t = &tokens[i];
        let (text, is_ident) = match t {
            TokenTree::Token(tok, _) => match tok {
                Token::Ident(s) => (java_value_name(s), true),
                Token::RawIdent(s) => (s.clone(), true),
                Token::Literal(l) => (java_literal(l), false),
                Token::Punct(p) => (p.clone(), false),
                Token::Label(s) => (format!("{s}:"), false),
            },
            TokenTree::Delimited { delim, tokens, .. } => {
                let inner = java_tt(tokens);
                let s = match delim {
                    Delimiter::Paren => format!("({inner})"),
                    Delimiter::Bracket => format!("[{inner}]"),
                    Delimiter::Brace => format!("{{ {inner} }}"),
                };
                (s, false)
            }
        };
        if prev_ident && is_ident {
            out.push(' ');
        }
        out.push_str(&text);
        prev_ident = is_ident;
        i += 1;
    }
    out
}

/// 宏参数按顶层逗号分组并重打印
fn java_macro_args(tokens: &[TokenTree]) -> Vec<String> {
    let mut groups: Vec<Vec<TokenTree>> = vec![Vec::new()];
    for t in tokens {
        let is_comma = matches!(t, TokenTree::Token(Token::Punct(p), _) if p == ",");
        if is_comma {
            groups.push(Vec::new());
            continue;
        }
        groups.last_mut().expect("groups 非空").push(t.clone());
    }
    groups
        .into_iter()
        .map(|g| java_tt(&g))
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// 宏投射：`format!("x={}", v)` → `String.format("x=%s", v)`；println/print 包 System.out。
/// 此前 `format!` 输出 token 调试转储（`"Token(Literal(..."` 原样落进代码）。
fn java_macro(name: &str, args: &MacroArgs) -> String {
    let parts = java_macro_args(&args.tokens);
    let fmt = args.tokens.first().and_then(|t| match t {
        TokenTree::Token(
            Token::Literal(Literal {
                kind: LiteralKind::Str { value, .. },
                ..
            }),
            _,
        ) => Some(value.clone()),
        _ => None,
    });
    let rendered = match fmt {
        Some(f) => {
            let rest: Vec<String> = parts.iter().skip(1).cloned().collect();
            let f = java_format_string(&f);
            if rest.is_empty() {
                java_str_lit(&f)
            } else {
                format!("String.format({}, {})", java_str_lit(&f), rest.join(", "))
            }
        }
        None => parts.join(" + "),
    };
    match name {
        "format" => rendered,
        "println" => format!("System.out.println({rendered})"),
        "print" => format!("System.out.print({rendered})"),
        "eprintln" => format!("System.err.println({rendered})"),
        other => format!("/* macro {other} 未投射 */ null"),
    }
}
