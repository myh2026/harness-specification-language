//! Python 后端 —— 与 dhv-ts 的 full 级投射同形态（声明 / 语句 / 表达式 / 宏）。
//!
//! 产物结构对齐 dhv-ts `decls.ts` + `body.ts` 的金标准：
//!   · struct  → `@dataclass` + `__str__`（`_dhv_str` 显示规范）+ 并入的 impl 方法
//!   · enum    → 基类 + 变体子类（tuple 变体 `f0…`、无负载变体单例 `VARIANT = Variant()`）
//!   · trait   → `Protocol`（无 self 的方法 `@staticmethod`）
//!   · fn      → 活体语句 / 表达式翻译；未覆盖形态按函数回退 contract 桩
//!   · 跨文件引用 → `from <stem> import …`（收尾阶段按实际用量注入）
//!
//! `finalize_crossrefs` 与 dhv-ts `finalizePython` 同职责：导入按需化（F401 清零）、
//! `Ok/Err/Some` 桩类、E501 文件级豁免（ruff 按显示宽度 / flake8 按字符数）。

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext};

pub struct PythonBackend;

/// Python 关键字避让
const PY_KW: &[&str] = &[
    "class", "def", "lambda", "None", "True", "False", "import", "from", "as", "in", "is", "not",
    "and", "or", "pass", "del", "global", "nonlocal", "with", "try", "except", "finally", "raise",
    "assert", "yield", "async", "await", "print", "return", "break", "continue", "while", "for",
    "if", "else", "elif", "match", "case", "type", "int", "float", "str", "bool", "list", "dict",
    "set", "tuple",
];

fn py_ident(name: &str) -> String {
    if PY_KW.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

impl CodegenBackend for PythonBackend {
    fn lang(&self) -> &'static str {
        "python"
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        let mut out = String::new();
        out.push_str(&format!(
            "# {}\n",
            crate::sourcemap::generated_header("python")
        ));
        // 模块 docstring（ruff D100）：每项投影成一个模块文件，docstring 是首个语句。
        out.push_str("\"\"\"DHV 从 HSL 源码投射生成的 Python 模块（@dhv:generated）.\"\"\"\n");
        // 导入区占位：收尾阶段（finalize_crossrefs）按实际用量替换
        out.push_str("# __DHV_PY_IMPORTS__\n");
        match item {
            Item::Fn(f) => {
                if let Some(main) = py_emit_fn(f, 0, false) {
                    out.push_str(&main);
                } else {
                    out.push_str(&py_stub_fn(f, 0));
                }
                if f.name.name == "main" && !f.is_async {
                    out.push('\n');
                    out.push('\n');
                    out.push_str("if globals().get(\"__name__\") == \"__main__\":\n");
                    out.push_str("    main()\n");
                    out.push_str("    raise SystemExit(0)\n");
                }
            }
            Item::Struct(s) => out.push_str(&py_emit_struct(s, ctx)),
            Item::Enum(e) => out.push_str(&py_emit_enum(e)),
            Item::Trait(t) => out.push_str(&py_emit_trait(t)),
            Item::Impl(imp) => out.push_str(&py_emit_impl(imp)),
            Item::Const(c) => {
                out.push_str(&format!(
                    "{} = {}  # {}\n",
                    snake_upper(&c.name.name),
                    py_strip_outer(&emit_expr_py(&c.value)),
                    py_type(&c.ty)
                ));
            }
            Item::TypeAlias(a) => {
                out.push_str(&format!(
                    "{} = {}  # type alias\n",
                    a.name.name,
                    py_type(&a.ty)
                ));
            }
            Item::Graph(g) => out.push_str(&py_emit_graph(g)),
            Item::MacroRules(md) => {
                out.push_str(&format!(
                    "# macro_rules {}\ndef {}(*args, **kwargs):  # noqa: D103\n    ...\n",
                    md.name.name,
                    snake_case(&md.name.name)
                ));
            }
            _ => {
                return Err(format!(
                    "python 后端暂不支持 {}",
                    crate::ast::item_kind_name(item)
                ));
            }
        }
        Ok(out)
    }
}

// ────────────────────────────────────────────────────────────────
// 声明层
// ────────────────────────────────────────────────────────────────

fn py_emit_struct(s: &StructDef, ctx: &CodegenContext) -> String {
    let mut out = String::new();
    out.push_str("@dataclass\n");
    out.push_str(&format!("class {}:  # noqa: D101\n", s.name.name));
    let fields: Vec<&FieldDef> = match &s.kind {
        StructKind::Named(fs) => fs.iter().collect(),
        StructKind::Tuple(fs) => fs.iter().collect(),
        StructKind::Unit => Vec::new(),
    };
    if fields.is_empty() {
        out.push_str("    pass\n");
    }
    for f in &fields {
        let name = f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
        out.push_str(&format!(
            "    {}: {}\n",
            py_ident(&snake_case(name)),
            py_type(&f.ty)
        ));
    }
    if !fields.is_empty() {
        out.push('\n');
        out.push_str("    def __str__(self) -> str:  # noqa: D105\n");
        if matches!(s.kind, StructKind::Tuple(_)) {
            out.push_str(&py_display_return(
                &s.name.name,
                true,
                &fields
                    .iter()
                    .enumerate()
                    .map(|(i, _)| format!("f{i}"))
                    .collect::<Vec<_>>(),
                2,
            ));
        } else {
            out.push_str(&py_display_return(
                &s.name.name,
                false,
                &fields
                    .iter()
                    .map(|f| {
                        f.name
                            .as_ref()
                            .map(|n| n.name.as_str())
                            .unwrap_or("_")
                            .to_string()
                    })
                    .collect::<Vec<_>>(),
                2,
            ));
        }
    }
    // impl 方法并入类体（固有 impl 与 trait impl 一视同仁）
    for top in &ctx.all_items {
        let Item::Impl(imp) = top else { continue };
        if !impl_targets(imp, &s.name.name) {
            continue;
        }
        for ii in &imp.items {
            let ImplItem::Fn(f) = ii else { continue };
            out.push('\n');
            if !f
                .params
                .iter()
                .any(|p| matches!(p.kind, ParamKind::Self_(_)))
            {
                out.push_str("    @staticmethod\n");
            }
            let ret = f
                .ret
                .as_ref()
                .map(|t| format!(" -> {}", py_type(t)))
                .unwrap_or_else(|| " -> None".into());
            out.push_str(&format!(
                "    {}def {}({}){}:  # noqa: D102\n",
                if f.is_async { "async " } else { "" },
                py_ident(&snake_case(&f.name.name)),
                f.params.iter().map(py_param).collect::<Vec<_>>().join(", "),
                ret
            ));
            if let Some(body) = py_emit_fn_body(f, 2, f.ret.is_some()) {
                out.push_str(&body);
            } else {
                out.push_str(&py_stub_body(&f.name.name, 2));
            }
        }
    }
    out
}

/// `__str__` 的 return：tuple 变体 `Name(a, b)`；struct 变体 `Name { x: 1 }`。
/// 字段多时用隐式字符串拼接（格式化器拆不了 f-string，超宽会被 E501 抓）。
fn py_display_return(name: &str, tuple_form: bool, fields: &[String], indent: usize) -> String {
    let pad = "    ".repeat(indent);
    let parts: Vec<String> = if tuple_form {
        fields
            .iter()
            .map(|f| format!("{{_dhv_str(self.{f})}}"))
            .collect()
    } else {
        fields
            .iter()
            .map(|f| format!("{f}: {{_dhv_str(self.{f})}}"))
            .collect()
    };
    let single = if tuple_form {
        format!("f\"{name}({})\"", parts.join(", "))
    } else {
        format!("f\"{name} {{{{ {} }}}}\"", parts.join(", "))
    };
    if single.chars().count() + indent * 4 <= 100 {
        return format!("{pad}return {single}\n");
    }
    let mut out = format!("{pad}return (\n");
    for (i, part) in parts.iter().enumerate() {
        let open = if i == 0 {
            if tuple_form {
                String::new()
            } else {
                format!("{name} {{{{ ")
            }
        } else {
            String::new()
        };
        let close = if i + 1 == parts.len() {
            if tuple_form {
                ""
            } else {
                " }}"
            }
        } else {
            ""
        };
        let sep = if i + 1 == parts.len() { "" } else { ", " };
        out.push_str(&format!("{pad}    f\"{open}{part}{sep}{close}\"\n"));
    }
    out.push_str(&format!("{pad})\n"));
    out
}

fn impl_targets(imp: &ImplDef, name: &str) -> bool {
    match &imp.self_ty.kind {
        TypeKind::Path(p) => p.path.last().name == name,
        _ => false,
    }
}

fn py_emit_enum(e: &EnumDef) -> String {
    let has_fields = e
        .variants
        .iter()
        .any(|v| !matches!(&v.fields, StructKind::Unit));
    let mut out = String::new();
    if has_fields {
        out.push_str(&format!("class {}:  # noqa: D101\n", e.name.name));
        out.push_str("    # sealed — HSL enum 和类型\n");
        out.push_str("    __slots__ = ()\n");
        out.push('\n');
        for v in &e.variants {
            match &v.fields {
                StructKind::Unit => {
                    out.push_str(&format!(
                        "class {}({}):  # noqa: D101\n",
                        v.name.name, e.name.name
                    ));
                    out.push_str("    __slots__ = ()\n");
                    out.push('\n');
                    out.push_str("    def __str__(self) -> str:  # noqa: D105\n");
                    out.push_str(&format!("        return \"{}\"\n", v.name.name));
                    out.push('\n');
                    out.push('\n');
                    out.push_str(&format!(
                        "{} = {}()  # 无负载单例\n",
                        snake_upper(&v.name.name),
                        v.name.name
                    ));
                    out.push('\n');
                    out.push('\n');
                }
                StructKind::Named(fields) => {
                    out.push_str("@dataclass\n");
                    out.push_str(&format!(
                        "class {}({}):  # noqa: D101\n",
                        v.name.name, e.name.name
                    ));
                    for f in fields {
                        let name = f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                        out.push_str(&format!(
                            "    {}: {}\n",
                            py_ident(&snake_case(name)),
                            py_type(&f.ty)
                        ));
                    }
                    if fields.is_empty() {
                        out.push_str("    pass\n");
                    }
                    out.push('\n');
                    out.push_str("    def __str__(self) -> str:  # noqa: D105\n");
                    out.push_str(&py_display_return(
                        &v.name.name,
                        false,
                        &fields
                            .iter()
                            .map(|f| {
                                f.name
                                    .as_ref()
                                    .map(|n| n.name.as_str())
                                    .unwrap_or("_")
                                    .to_string()
                            })
                            .collect::<Vec<_>>(),
                        2,
                    ));
                    out.push('\n');
                    out.push('\n');
                }
                StructKind::Tuple(fields) => {
                    out.push_str("@dataclass\n");
                    out.push_str(&format!(
                        "class {}({}):  # noqa: D101\n",
                        v.name.name, e.name.name
                    ));
                    for (i, f) in fields.iter().enumerate() {
                        out.push_str(&format!("    f{i}: {}\n", py_type(&f.ty)));
                    }
                    if fields.is_empty() {
                        out.push_str("    pass\n");
                    }
                    out.push('\n');
                    out.push_str("    def __str__(self) -> str:  # noqa: D105\n");
                    out.push_str(&py_display_return(
                        &v.name.name,
                        true,
                        &(0..fields.len())
                            .map(|i| format!("f{i}"))
                            .collect::<Vec<_>>(),
                        2,
                    ));
                    out.push('\n');
                    out.push('\n');
                }
            }
        }
    } else {
        out.push_str("from enum import Enum, auto\n\n\n");
        out.push_str(&format!("class {}(Enum):  # noqa: D101\n", e.name.name));
        for v in &e.variants {
            out.push_str(&format!("    {} = auto()\n", v.name.name));
        }
    }
    out
}

fn py_emit_trait(t: &TraitDef) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "class {}(Protocol):  # noqa: D101 — HSL trait\n",
        t.name.name
    ));
    let mut emitted = false;
    for ti in &t.items {
        let (name, is_async, params, ret, body) = match ti {
            TraitItem::Fn(f) => (
                &f.name,
                f.is_async,
                &f.params,
                f.ret.as_ref(),
                f.body.clone(),
            ),
            TraitItem::FnSig(sig) => (&sig.name, sig.is_async, &sig.params, sig.ret.as_ref(), None),
            TraitItem::Const(c) => {
                emitted = true;
                out.push_str(&format!(
                    "    {}: {} = {}  # noqa: D102\n",
                    py_ident(&snake_case(&c.name.name)),
                    py_type(&c.ty),
                    py_strip_outer(&emit_expr_py(&c.value))
                ));
                continue;
            }
            TraitItem::TypeAlias(a) => {
                emitted = true;
                out.push_str(&format!(
                    "    {}: {}  # noqa: D102\n",
                    a.name.name,
                    py_type(&a.ty)
                ));
                continue;
            }
        };
        emitted = true;
        let takes_self = matches!(params.first().map(|p| &p.kind), Some(ParamKind::Self_(_)));
        if !takes_self {
            out.push_str("    @staticmethod\n");
        }
        let ret_s = ret
            .as_ref()
            .map(|t| format!(" -> {}", py_type(t)))
            .unwrap_or_else(|| " -> None".into());
        out.push_str(&format!(
            "    {}def {}({}){}:  # noqa: D102\n",
            if is_async { "async " } else { "" },
            py_ident(&snake_case(&name.name)),
            params.iter().map(py_param).collect::<Vec<_>>().join(", "),
            ret_s
        ));
        if let Some(body) = body {
            let f = FnDef {
                attrs: Vec::new(),
                is_async,
                name: name.clone(),
                generics: Default::default(),
                params: params.clone(),
                ret: ret.cloned(),
                where_clause: Vec::new(),
                body: Some(body),
                span: t.span,
            };
            if let Some(text) = py_emit_fn_body(&f, 2, ret.is_some()) {
                out.push_str(&text);
            } else {
                out.push_str(&py_stub_body(&name.name, 2));
            }
        } else {
            out.push_str("        ...\n");
        }
        out.push('\n');
    }
    if !emitted {
        out.push_str("    pass\n");
    }
    out
}

fn py_emit_impl(imp: &ImplDef) -> String {
    let mut out = String::new();
    let target = match &imp.self_ty.kind {
        TypeKind::Path(p) => p.path.last().name.clone(),
        _ => "_Target".into(),
    };
    if let Some(trait_ty) = &imp.trait_ty {
        out.push_str(&format!("# impl {} for {}\n", py_type(trait_ty), target));
    } else {
        out.push_str(&format!("# impl {target}\n"));
    }
    for ii in &imp.items {
        if let ImplItem::Fn(f) = ii {
            if let Some(text) = py_emit_fn(f, 0, false) {
                out.push_str(&text);
            } else {
                out.push_str(&py_stub_fn(f, 0));
            }
        }
    }
    out
}

fn py_emit_graph(g: &GraphDef) -> String {
    let nodes: Vec<&NodeDecl> = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Node(n) => Some(n),
            _ => None,
        })
        .collect();
    let edges: Vec<&EdgeDecl> = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Edge(e) => Some(e),
            _ => None,
        })
        .collect();
    let has_loop = g.body.iter().any(|s| {
        matches!(
            s,
            GraphStmt::Stmt(Stmt::Expr {
                expr,
                ..
            }) if matches!(expr.kind, ExprKind::Loop { .. })
        )
    });
    let reg = format!("{}_plugins", snake_case(&g.name.name));
    let run = format!("{}_run", snake_case(&g.name.name));
    let mut out = String::new();
    out.push_str("#\n");
    out.push_str(&format!(
        "# @dhv:generated — graph {} 脚手架（microkernel 尺度）· 不可手改\n",
        g.name.name
    ));
    out.push_str(&format!(
        "# 拓扑：{}\n",
        if nodes.is_empty() {
            "(无节点)".to_string()
        } else {
            nodes
                .iter()
                .map(|n| n.name.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    for e in &edges {
        out.push_str(&format!(
            "# 边：{}\n",
            e.endpoints
                .iter()
                .map(|p| p.last().name.as_str())
                .collect::<Vec<_>>()
                .join(" -> ")
        ));
    }
    out.push_str(&format!(
        "# AgentLoop：{}\n",
        if has_loop {
            "✓（编译期强制 match 全分支）"
        } else {
            "✗ G-1 违规"
        }
    ));
    out.push_str("#\n");
    out.push_str("# microkernel：节点 → Plugin 实现，边 → 事件总线订阅\n");
    out.push_str(&format!("{reg}: dict[str, Any] = {{}}  # 事件总线注册表\n"));
    for n in &nodes {
        out.push_str(&format!(
            "{reg}[\"{}\"] = None  # Plugin 注入位\n",
            n.name.name
        ));
    }
    out.push('\n');
    out.push('\n');
    out.push_str(&format!("def {run}() -> None:  # noqa: D103\n"));
    out.push_str("    while True:\n");
    out.push_str("        # 事件总线驱动 AgentLoop（边 = 订阅）\n");
    out.push_str("        break\n");
    out
}

// ────────────────────────────────────────────────────────────────
// 类型映射
// ────────────────────────────────────────────────────────────────

pub fn py_type(ty: &Type) -> String {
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
                "String" | "str" => "str".into(),
                "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
                | "u128" | "usize" => "int".into(),
                "f32" | "f64" => "float".into(),
                "char" => "str".into(),
                "Vec" => format!(
                    "list[{}]",
                    p.generic_args
                        .iter()
                        .map(map_generic)
                        .next()
                        .unwrap_or_else(|| "Any".into())
                ),
                "HashMap" => format!(
                    "dict[{}, {}]",
                    p.generic_args
                        .first()
                        .map(map_generic)
                        .unwrap_or_else(|| "str".into()),
                    p.generic_args
                        .get(1)
                        .map(map_generic)
                        .unwrap_or_else(|| "Any".into())
                ),
                "HashSet" => format!(
                    "set[{}]",
                    p.generic_args
                        .iter()
                        .map(map_generic)
                        .next()
                        .unwrap_or_else(|| "Any".into())
                ),
                "Option" => format!(
                    "{} | None",
                    p.generic_args
                        .iter()
                        .map(map_generic)
                        .next()
                        .unwrap_or_else(|| "Any".into())
                ),
                // Result<T, E> → T：错误走异常（与 dhv-ts registry 的 Result: '%T' 同口径）
                "Result" => p
                    .generic_args
                    .iter()
                    .map(map_generic)
                    .next()
                    .unwrap_or_else(|| "Any".into()),
                "Box" => p
                    .generic_args
                    .iter()
                    .map(map_generic)
                    .next()
                    .unwrap_or_else(|| "Any".into()),
                other => other.to_string(),
            }
        }
        TypeKind::Ref { inner, .. } => py_type(inner),
        TypeKind::Tuple(elems) => format!(
            "tuple[{}]",
            elems.iter().map(py_type).collect::<Vec<_>>().join(", ")
        ),
        TypeKind::Array { elem, .. } => format!("list[{}]", py_type(elem)),
        TypeKind::Slice(elem) => format!("list[{}]", py_type(elem)),
        TypeKind::FnPtr { params, ret } => {
            let args: Vec<String> = params.iter().map(py_type).collect();
            let ret_s = ret
                .as_ref()
                .map(|t| py_type(t))
                .unwrap_or_else(|| "None".into());
            format!("Callable[[{}], {}]", args.join(", "), ret_s)
        }
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "Any".into(),
        TypeKind::Paren(inner) => format!("({})", py_type(inner)),
        TypeKind::Never => "NoReturn".into(),
    }
}

fn map_generic(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => py_type(t),
        GenericArg::Const(_) => "int".into(),
    }
}

fn py_param(p: &Param) -> String {
    if let ParamKind::Self_(_) = &p.kind {
        return "self".into();
    }
    if let ParamKind::Pattern(pat) = &p.kind {
        match &pat.kind {
            PatternKind::Ident { name, .. } => {
                return format!("{}: {}", py_ident(&snake_case(&name.name)), py_type(&p.ty));
            }
            PatternKind::Wildcard => {
                return format!("_: {}", py_type(&p.ty));
            }
            _ => return format!("arg: {}", py_type(&p.ty)),
        }
    }
    "arg: Any".to_string()
}

// ────────────────────────────────────────────────────────────────
// 函数体
// ────────────────────────────────────────────────────────────────

/// 函数声明 + 活体体；未覆盖形态返回 None（调用方发 contract 桩）。
fn py_emit_fn(f: &FnDef, indent: usize, in_class: bool) -> Option<String> {
    let pad = "    ".repeat(indent);
    let ret = f
        .ret
        .as_ref()
        .map(|t| format!(" -> {}", py_type(t)))
        .unwrap_or_else(|| " -> None".into());
    let mut out = String::new();
    out.push_str(&format!(
        "{pad}{}def {}({}){}:  # noqa: {}\n",
        if f.is_async { "async " } else { "" },
        py_ident(&snake_case(&f.name.name)),
        f.params.iter().map(py_param).collect::<Vec<_>>().join(", "),
        ret,
        if in_class { "D102" } else { "D103" }
    ));
    let body = py_emit_fn_body(f, indent + 1, f.ret.is_some())?;
    out.push_str(&body);
    Some(out)
}

fn py_emit_fn_body(f: &FnDef, indent: usize, has_ret: bool) -> Option<String> {
    let body = f.body.as_ref()?;
    if !py_block_supported(body) {
        return None;
    }
    Some(emit_block_py(body, indent, !has_ret))
}

fn py_stub_fn(f: &FnDef, indent: usize) -> String {
    let pad = "    ".repeat(indent);
    let ret = f
        .ret
        .as_ref()
        .map(|t| format!(" -> {}", py_type(t)))
        .unwrap_or_else(|| " -> None".into());
    let mut out = String::new();
    out.push_str(&format!(
        "{pad}{}def {}({}){}:  # noqa: D103\n",
        if f.is_async { "async " } else { "" },
        py_ident(&snake_case(&f.name.name)),
        f.params.iter().map(py_param).collect::<Vec<_>>().join(", "),
        ret
    ));
    out.push_str(&py_stub_body(&f.name.name, indent + 1));
    out
}

fn py_stub_body(name: &str, indent: usize) -> String {
    let pad = "    ".repeat(indent);
    format!(
        "{pad}raise NotImplementedError(\n{pad}    \"dhv: {name} 未翻译 — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译\"\n{pad})\n"
    )
}

// ────────────────────────────────────────────────────────────────
// 可翻译性预检（未覆盖形态 → 单函数 contract 桩）
// ────────────────────────────────────────────────────────────────

fn py_block_supported(block: &BlockExpr) -> bool {
    for stmt in &block.stmts {
        let ok = match stmt {
            Stmt::Let(l) => {
                l.else_block.is_none()
                    && !matches!(
                        l.init.as_ref().map(|e| &e.kind),
                        Some(ExprKind::Match { .. })
                    )
                    && py_pattern_supported(&l.pattern)
                    && l.init.as_ref().map(py_expr_supported).unwrap_or(true)
            }
            Stmt::Expr { expr, .. } => match &expr.kind {
                ExprKind::Match { scrutinee, arms } => {
                    py_expr_supported(scrutinee)
                        && arms.iter().all(|a| {
                            py_pattern_supported(&a.pattern)
                                && a.guard.as_ref().map(py_expr_supported).unwrap_or(true)
                                && py_expr_supported(&a.body)
                        })
                }
                ExprKind::IfLet {
                    pattern,
                    expr,
                    then,
                    else_,
                } => {
                    py_pattern_supported(pattern)
                        && py_expr_supported(expr)
                        && py_block_supported(then)
                        && else_.as_ref().map(|e| py_expr_supported(e)).unwrap_or(true)
                }
                _ => py_expr_supported(expr),
            },
            Stmt::Item(item) => match item {
                Item::MacroCall { path, .. } => {
                    matches!(path.last().name.as_str(), "println" | "print")
                }
                _ => false,
            },
            Stmt::Empty(_) => true,
        };
        if !ok {
            return false;
        }
    }
    match block.tail.as_ref().map(|e| &e.kind) {
        None => true,
        Some(ExprKind::Match { scrutinee, arms }) => {
            py_expr_supported(scrutinee)
                && arms.iter().all(|a| {
                    py_pattern_supported(&a.pattern)
                        && a.guard.as_ref().map(py_expr_supported).unwrap_or(true)
                        && py_expr_supported(&a.body)
                })
        }
        Some(ExprKind::If { .. }) => block.tail.as_deref().map(py_expr_supported).unwrap_or(true),
        Some(_) => block.tail.as_deref().map(py_expr_supported).unwrap_or(true),
    }
}

fn py_pattern_supported(pat: &Pattern) -> bool {
    match &pat.kind {
        PatternKind::Ident { sub, .. } => sub
            .as_ref()
            .map(|p| py_pattern_supported(p))
            .unwrap_or(true),
        PatternKind::TupleStruct { elems, .. } => elems.iter().all(py_pattern_supported),
        PatternKind::Struct { fields, .. } => fields
            .iter()
            .all(|f| f.pattern.as_ref().map(py_pattern_supported).unwrap_or(true)),
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().all(py_pattern_supported)
        }
        PatternKind::Range { lo, hi, .. } => py_pattern_supported(lo) && py_pattern_supported(hi),
        PatternKind::Literal(_)
        | PatternKind::Path(_)
        | PatternKind::Wildcard
        | PatternKind::Rest => true,
    }
}

fn py_expr_supported(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::Native(_) => true,
        ExprKind::Binary { lhs, rhs, .. } => py_expr_supported(lhs) && py_expr_supported(rhs),
        ExprKind::Unary { operand, .. } => py_expr_supported(operand),
        ExprKind::Call { callee, args } => {
            py_expr_supported(callee) && args.iter().all(py_expr_supported)
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            // HashMap::insert → dict 无 insert（tally 的语料形态）：回退 contract 桩
            method.name != "insert"
                && py_expr_supported(receiver)
                && args.iter().all(py_expr_supported)
        }
        ExprKind::Field { base, .. } => py_expr_supported(base),
        ExprKind::Index { base, index } => py_expr_supported(base) && py_expr_supported(index),
        ExprKind::Slice { base, range } => {
            py_expr_supported(base)
                && range.lo.as_deref().map(py_expr_supported).unwrap_or(true)
                && range.hi.as_deref().map(py_expr_supported).unwrap_or(true)
        }
        ExprKind::Range(r) => {
            r.lo.as_deref().map(py_expr_supported).unwrap_or(true)
                && r.hi.as_deref().map(py_expr_supported).unwrap_or(true)
        }
        ExprKind::Try(inner) | ExprKind::Await(inner) => py_expr_supported(inner),
        ExprKind::Cast { expr, .. } => py_expr_supported(expr),
        ExprKind::Assign { lhs, rhs } | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            py_expr_supported(lhs) && py_expr_supported(rhs)
        }
        ExprKind::Closure { .. } => false,
        ExprKind::If { cond, then, else_ } => {
            py_expr_supported(cond)
                && py_block_supported(then)
                && else_.as_deref().map(py_expr_supported).unwrap_or(true)
        }
        ExprKind::IfLet { .. } => false,
        ExprKind::Match { .. } => false,
        ExprKind::Loop { body, .. }
        | ExprKind::While { body, .. }
        | ExprKind::WhileLet { body, .. }
        | ExprKind::For { body, .. } => py_block_supported(body),
        ExprKind::Block(b) => py_block_supported(b),
        ExprKind::AsyncBlock { body, .. } => py_block_supported(body),
        ExprKind::Break { value, .. } => value.as_deref().map(py_expr_supported).unwrap_or(true),
        ExprKind::Return(value) => value.as_deref().map(py_expr_supported).unwrap_or(true),
        ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter().all(py_expr_supported),
        ExprKind::ArrayRepeat { elem, count } => {
            py_expr_supported(elem) && py_expr_supported(count)
        }
        ExprKind::Struct { fields, spread, .. } => {
            fields
                .iter()
                .all(|f| f.value.as_ref().map(py_expr_supported).unwrap_or(true))
                && spread.as_deref().map(py_expr_supported).unwrap_or(true)
        }
        ExprKind::Macro { path, .. } => {
            matches!(
                path.last().name.as_str(),
                "format" | "println" | "print" | "vec"
            )
        }
        ExprKind::Continue { .. } => true,
    }
}

// ────────────────────────────────────────────────────────────────
// 语句块转译
// ────────────────────────────────────────────────────────────────

/// 转译语句块。no_return_tail: 循环体等不自动给 tail 加 return 的场景。
fn emit_block_py(block: &BlockExpr, indent: usize, no_return_tail: bool) -> String {
    let pad = "    ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let(l) => {
                // Some(x) 模式直译为绑定（Python 的 Option 语义 = 裸值 / None）
                if let Some(name) = py_some_bind(&l.pattern) {
                    if let Some(init) = &l.init {
                        out.push_str(&format!(
                            "{pad}{} = {}\n",
                            name,
                            py_strip_outer(&emit_expr_py(init))
                        ));
                        continue;
                    }
                }
                let pat = py_pattern(&l.pattern);
                match &l.init {
                    Some(init) => out.push_str(&format!(
                        "{pad}{} = {}\n",
                        pat,
                        py_strip_outer(&emit_expr_py(init))
                    )),
                    None => out.push_str(&format!("{pad}{} = None\n", pat)),
                }
            }
            Stmt::Expr { expr, .. } => {
                out.push_str(&emit_stmt_expr_py(expr, &pad, indent));
            }
            Stmt::Empty(_) => {}
            Stmt::Item(item) => {
                if let Item::MacroCall { path, args } = item {
                    let mname = path.last().name.as_str();
                    if mname == "println" || mname == "print" {
                        out.push_str(&format!("{pad}{}\n", py_print_macro(args)));
                        continue;
                    }
                    out.push_str(&format!("{pad}# macro {mname}!(…) — 未投射\n"));
                    continue;
                }
                out.push_str(&format!("{pad}# 局部项（未投射）\n"));
            }
        }
    }
    if let Some(tail) = &block.tail {
        if no_return_tail {
            match &tail.kind {
                ExprKind::If { .. } | ExprKind::IfLet { .. } | ExprKind::Match { .. } => {
                    out.push_str(&emit_stmt_expr_py(tail, &pad, indent));
                }
                _ => out.push_str(&format!("{pad}{}\n", emit_expr_py(tail))),
            }
        } else {
            match &tail.kind {
                ExprKind::Match { .. } => {
                    out.push_str(&emit_match_chain_py_from_expr(tail, &pad, indent, true));
                }
                ExprKind::If { .. } | ExprKind::IfLet { .. } => {
                    out.push_str(&emit_if_chain_py(tail, &pad, indent, true));
                }
                ExprKind::Return(..) | ExprKind::Break { .. } | ExprKind::Continue { .. } => {
                    out.push_str(&format!("{pad}{}\n", emit_expr_py(tail)));
                }
                _ => out.push_str(&format!(
                    "{pad}return {}\n",
                    py_strip_outer(&emit_expr_py(tail))
                )),
            }
        }
    } else {
        let has_code = out.lines().any(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        });
        if !has_code {
            out.push_str(&format!("{pad}pass\n"));
        }
    }
    out
}

fn emit_stmt_expr_py(expr: &Expr, pad: &str, indent: usize) -> String {
    match &expr.kind {
        ExprKind::If { .. } => {
            // SIM108：`if c { x = a } else { x = b }` → `x = a if c else b`
            if let Some((lhs, cond, a, b)) = ternary_assignment_py(expr) {
                return format!("{pad}{lhs} = {a} if {cond} else {b}\n");
            }
            emit_if_chain_py(expr, pad, indent, false)
        }
        ExprKind::Match { .. } => emit_match_chain_py_from_expr(expr, pad, indent, false),
        ExprKind::While { cond, body, .. } => {
            let mut out = String::new();
            out.push_str(&format!("{}while {}:\n", pad, emit_expr_py(cond)));
            out.push_str(&emit_block_py(body, indent + 1, true));
            out
        }
        ExprKind::WhileLet {
            pattern,
            expr,
            body,
            ..
        } => {
            let mut out = String::new();
            let scrut_expr = emit_expr_py(expr);
            out.push_str(&format!("{}while True:\n", pad));
            let inner = format!("{pad}    ");
            let scrut = if py_is_simple_name(&scrut_expr) {
                scrut_expr
            } else {
                out.push_str(&format!("{}_wl_0 = {}\n", inner, scrut_expr));
                "_wl_0".to_string()
            };
            let (cond, bindings) = py_match_condition(pattern, scrut);
            out.push_str(&format!("{}if {}:\n", inner, py_negate(&cond)));
            out.push_str(&format!("{}    break\n", inner));
            for b in bindings.lines().filter(|l| !l.trim().is_empty()) {
                out.push_str(&format!("{}{}\n", inner, b));
            }
            out.push_str(&emit_block_py(body, indent + 1, true));
            out
        }
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => {
            let mut out = String::new();
            out.push_str(&format!(
                "{}for {} in {}:\n",
                pad,
                py_pattern(pattern),
                emit_expr_py(iter)
            ));
            out.push_str(&emit_block_py(body, indent + 1, true));
            out
        }
        ExprKind::Loop { body, .. } => {
            let mut out = String::new();
            out.push_str(&format!("{}while True:\n", pad));
            out.push_str(&emit_block_py(body, indent + 1, true));
            out
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            let mut out = String::new();
            let scrut = emit_expr_py(expr);
            let (cond_str, bindings) = py_match_condition(pattern, scrut);
            out.push_str(&format!("{}if {}:\n", pad, cond_str));
            let mut binding_lines: Vec<String> = bindings
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_string)
                .collect();
            let inlined = inline_binding_return(then, &mut binding_lines);
            for b in &binding_lines {
                out.push_str(&format!("{}    {}\n", pad, b));
            }
            if let Some(expr) = inlined {
                out.push_str(&format!("{}    return {}\n", pad, expr));
            } else {
                out.push_str(&emit_block_py(then, indent + 1, true));
            }
            if let Some(els) = else_ {
                out.push_str(&emit_else_py(els, pad, indent, false));
            }
            out
        }
        ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. } => {
            format!("{}{}\n", pad, emit_expr_py(expr))
        }
        _ => format!("{}{}\n", pad, emit_expr_py(expr)),
    }
}

fn emit_else_py(els: &Expr, pad: &str, indent: usize, as_return: bool) -> String {
    match &els.kind {
        ExprKind::If { .. } | ExprKind::IfLet { .. } => {
            emit_if_chain_kw(els, pad, indent, as_return, "elif")
        }
        _ => {
            let mut out = String::new();
            out.push_str(&format!(
                "{}else:
",
                pad
            ));
            if let ExprKind::Block(b) = &els.kind {
                out.push_str(&emit_block_py(b, indent + 1, !as_return));
            } else {
                out.push_str(&format!(
                    "{}    {}
",
                    pad,
                    emit_expr_py(els)
                ));
            }
            out
        }
    }
}

/// 尾位置 / 语句位置的 if 链。as_return：各分支尾值 return（值语境）。
fn emit_if_chain_py(expr: &Expr, pad: &str, indent: usize, as_return: bool) -> String {
    emit_if_chain_kw(expr, pad, indent, as_return, "if")
}

fn emit_if_chain_kw(expr: &Expr, pad: &str, indent: usize, as_return: bool, kw: &str) -> String {
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => {
            let mut out = String::new();
            out.push_str(&format!(
                "{}{} {}:
",
                pad,
                kw,
                emit_expr_py(cond)
            ));
            out.push_str(&emit_block_py(then, indent + 1, !as_return));
            if let Some(els) = else_ {
                out.push_str(&emit_else_py(els, pad, indent, as_return));
            }
            out
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            let mut out = String::new();
            let scrut = emit_expr_py(expr);
            let (cond, bindings) = py_match_condition(pattern, scrut);
            out.push_str(&format!(
                "{}{} {}:
",
                pad, kw, cond
            ));
            for b in bindings.lines().filter(|l| !l.trim().is_empty()) {
                out.push_str(&format!(
                    "{}    {}
",
                    pad, b
                ));
            }
            out.push_str(&emit_block_py(then, indent + 1, !as_return));
            if let Some(els) = else_ {
                out.push_str(&emit_else_py(els, pad, indent, as_return));
            }
            out
        }
        _ => emit_stmt_expr_py(expr, pad, indent),
    }
}

/// `if c { x = a } else { x = b }` 的单赋值形态（SIM108 三元化）。
fn ternary_assignment_py(expr: &Expr) -> Option<(String, String, String, String)> {
    let ExprKind::If { cond, then, else_ } = &expr.kind else {
        return None;
    };
    let else_ = else_.as_ref()?;
    let then_assign = single_assignment(&then.stmts)?;
    let else_assign = match &else_.kind {
        ExprKind::Block(b) => single_assignment(&b.stmts)?,
        _ => return None,
    };
    let (lhs_t, rhs_t) = then_assign;
    let (lhs_e, rhs_e) = else_assign;
    if lhs_t != lhs_e {
        return None;
    }
    Some((
        lhs_t,
        py_strip_outer(&emit_expr_py(cond)),
        py_strip_outer(&emit_expr_py(&rhs_t)),
        py_strip_outer(&emit_expr_py(&rhs_e)),
    ))
}

fn single_assignment(stmts: &[Stmt]) -> Option<(String, Expr)> {
    if stmts.len() != 1 {
        return None;
    }
    let Stmt::Expr { expr, .. } = &stmts[0] else {
        return None;
    };
    let ExprKind::Assign { lhs, rhs } = &expr.kind else {
        return None;
    };
    let ExprKind::Path(p) = &lhs.kind else {
        return None;
    };
    Some((p.last().name.clone(), (**rhs).clone()))
}

// ────────────────────────────────────────────────────────────────
// match → if/elif 链
// ────────────────────────────────────────────────────────────────

fn emit_match_chain_py_from_expr(expr: &Expr, pad: &str, indent: usize, as_return: bool) -> String {
    let ExprKind::Match { scrutinee, arms } = &expr.kind else {
        return String::new();
    };
    emit_match_chain_py(scrutinee, arms, pad, indent, as_return)
}

fn emit_match_chain_py(
    scrutinee: &Expr,
    arms: &[MatchArm],
    pad: &str,
    indent: usize,
    as_return: bool,
) -> String {
    let scrutin_str = emit_expr_py(scrutinee);
    let scrut = if py_is_simple_name(py_strip_outer(&scrutin_str).as_str()) {
        py_strip_outer(&scrutin_str)
    } else {
        scrutin_str
    };
    let mut out = String::new();
    let mut last_is_catch_all = false;
    for (i, arm) in arms.iter().enumerate() {
        let (cond, bindings) = py_match_condition(&arm.pattern, scrut.clone());
        let guard = arm
            .guard
            .as_ref()
            .map(|g| format!(" and {}", emit_expr_py(g)))
            .unwrap_or_default();
        let kw = if i == 0 { "if" } else { "elif" };
        out.push_str(&format!("{}{} {}{}:\n", pad, kw, cond, guard));
        last_is_catch_all = cond == "True" && arm.guard.is_none();
        let mut binding_lines: Vec<String> = bindings
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        let inlined = match &arm.body.kind {
            ExprKind::Block(b) => inline_binding_return(b, &mut binding_lines),
            _ => None,
        };
        for b in &binding_lines {
            out.push_str(&format!("{}    {}\n", pad, b));
        }
        if let Some(expr) = inlined {
            out.push_str(&format!("{}    return {}\n", pad, expr));
        } else {
            match &arm.body.kind {
                ExprKind::Block(b) => {
                    out.push_str(&emit_block_py(b, indent + 1, !as_return));
                }
                _ if as_return => out.push_str(&format!(
                    "{}    return {}\n",
                    pad,
                    py_strip_outer(&emit_expr_py(&arm.body))
                )),
                _ => out.push_str(&format!("{}    {}\n", pad, emit_expr_py(&arm.body))),
            }
        }
    }
    if as_return && !last_is_catch_all {
        out.push_str(&format!("{pad}else:\n"));
        out.push_str(&format!(
            "{pad}    raise TypeError(\"dhv: match 不可达分支（S-6 穷尽性）\")\n"
        ));
    }
    out
}

/// 从模式生成 Python 条件和绑定赋值。
fn py_match_condition(pattern: &Pattern, scrutinee: String) -> (String, String) {
    match &pattern.kind {
        PatternKind::Wildcard => ("True".into(), String::new()),
        PatternKind::Ident {
            name, sub: None, ..
        } => (
            "True".into(),
            format!("{} = {}", py_ident(&snake_case(&name.name)), scrutinee),
        ),
        PatternKind::Ident {
            name,
            sub: Some(inner),
            ..
        } => {
            let (inner_cond, inner_bind) = py_match_condition(inner, scrutinee.clone());
            (
                inner_cond,
                format!(
                    "{} = {}\n{}",
                    py_ident(&snake_case(&name.name)),
                    scrutinee,
                    inner_bind
                ),
            )
        }
        PatternKind::Path(p) if py_is_none_path(p) => {
            (format!("{} is None", scrutinee), String::new())
        }
        PatternKind::Literal(lit) => (
            format!("{} == {}", scrutinee, py_literal(lit)),
            String::new(),
        ),
        PatternKind::Path(p) => {
            let name = p.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            if p.segments.len() >= 2 {
                (
                    format!("isinstance({}, {})", scrutinee, name),
                    String::new(),
                )
            } else {
                (format!("{} == {}", scrutinee, name), String::new())
            }
        }
        PatternKind::TupleStruct { path, elems, .. }
            if py_is_some_path(path) && elems.len() == 1 =>
        {
            match &elems[0].kind {
                PatternKind::Ident { name, .. } => (
                    format!("{} is not None", scrutinee),
                    format!("{} = {}", py_ident(&snake_case(&name.name)), scrutinee),
                ),
                _ => (format!("{} is not None", scrutinee), String::new()),
            }
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let variant = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            let bindings: Vec<String> = elems
                .iter()
                .enumerate()
                .map(|(i, e)| match &e.kind {
                    PatternKind::Ident { name, .. } => {
                        format!(
                            "{} = {}.f{}",
                            py_ident(&snake_case(&name.name)),
                            scrutinee,
                            i
                        )
                    }
                    PatternKind::Wildcard => String::new(),
                    _ => format!("# unsupported pattern at [{}]", i),
                })
                .filter(|s| !s.is_empty())
                .collect();
            (
                format!("isinstance({}, {})", scrutinee, variant),
                bindings.join("\n"),
            )
        }
        PatternKind::Struct { path, fields, .. } => {
            let class_name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            let cond = format!("isinstance({}, {})", scrutinee, class_name);
            let mut bindings: Vec<String> = Vec::new();
            for f in fields {
                let fname = snake_case(&f.name.name);
                match f.pattern.as_ref().map(|p| &p.kind) {
                    Some(PatternKind::Ident { name, .. }) => bindings.push(format!(
                        "{} = {}.{}",
                        py_ident(&snake_case(&name.name)),
                        scrutinee,
                        fname
                    )),
                    Some(PatternKind::Wildcard) => {}
                    Some(_) => {}
                    None => bindings.push(format!(
                        "{} = {}.{}",
                        py_ident(&snake_case(&fname)),
                        scrutinee,
                        fname
                    )),
                }
            }
            (cond, bindings.join("\n"))
        }
        PatternKind::Tuple { elems, .. } => {
            let bindings: Vec<String> = elems
                .iter()
                .enumerate()
                .map(|(i, e)| match &e.kind {
                    PatternKind::Ident { name, .. } => {
                        format!(
                            "{} = {}[{}]",
                            py_ident(&snake_case(&name.name)),
                            scrutinee,
                            i
                        )
                    }
                    PatternKind::Wildcard => String::new(),
                    _ => String::new(),
                })
                .filter(|s| !s.is_empty())
                .collect();
            (
                format!(
                    "isinstance({}, tuple) and len({}) == {}",
                    scrutinee,
                    scrutinee,
                    elems.len()
                ),
                bindings.join("\n"),
            )
        }
        PatternKind::Or(pats) => {
            let sub: Vec<String> = pats
                .iter()
                .map(|p| py_match_condition(p, scrutinee.clone()).0)
                .collect();
            (format!("({})", sub.join(" or ")), String::new())
        }
        PatternKind::Range { lo, hi, inclusive } => {
            let lo_s = py_literal_pattern(&lo.kind);
            let hi_s = py_literal_pattern(&hi.kind);
            let op = if *inclusive { "<=" } else { "<" };
            (
                format!("{} <= {} {} {}", lo_s, scrutinee, op, hi_s),
                String::new(),
            )
        }
        PatternKind::Rest => ("True".into(), String::new()),
    }
}

fn py_literal_pattern(kind: &PatternKind) -> String {
    match kind {
        PatternKind::Literal(lit) => py_literal(lit),
        _ => "0".into(),
    }
}

/// RET504：`x = <expr>; return x` → `return <expr>`。
/// 只对「块仅含该 return」的形态生效（其余保持逐语句翻译）。
fn inline_binding_return(block: &BlockExpr, bindings: &mut Vec<String>) -> Option<String> {
    let ret = if block.stmts.len() == 1 {
        match &block.stmts[0] {
            Stmt::Expr { expr, .. } => match &expr.kind {
                ExprKind::Return(Some(v)) => Some((**v).clone()),
                _ => None,
            },
            _ => None,
        }
    } else if block.stmts.is_empty() {
        block.tail.as_deref().and_then(|e| match &e.kind {
            ExprKind::Return(Some(v)) => Some((**v).clone()),
            _ => None,
        })
    } else {
        None
    }?;
    let ExprKind::Path(p) = &ret.kind else {
        return None;
    };
    if p.segments.len() != 1 {
        return None;
    }
    let prefix = format!("{} = ", p.segments[0].name);
    let idx = bindings.iter().position(|b| b.starts_with(&prefix))?;
    Some(bindings.remove(idx)[prefix.len()..].to_string())
}

// ────────────────────────────────────────────────────────────────
// 模式转译（let / for 绑定位置）
// ────────────────────────────────────────────────────────────────

fn py_pattern(pat: &Pattern) -> String {
    match &pat.kind {
        PatternKind::Ident { name, .. } => py_ident(&snake_case(&name.name)),
        PatternKind::Wildcard => "_".into(),
        PatternKind::Rest => "*".into(),
        PatternKind::Literal(lit) => py_literal(lit),
        PatternKind::Path(p) => p.last().name.clone(),
        PatternKind::TupleStruct { path, elems, .. } => format!(
            "{}({})",
            path.last().name,
            elems.iter().map(py_pattern).collect::<Vec<_>>().join(", ")
        ),
        PatternKind::Struct { path, fields, .. } => format!(
            "{}({})",
            path.last().name,
            fields
                .iter()
                .map(|f| {
                    let pat = f
                        .pattern
                        .as_ref()
                        .map(py_pattern)
                        .unwrap_or_else(|| py_ident(&snake_case(&f.name.name)));
                    format!("{}={}", snake_case(&f.name.name), pat)
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        PatternKind::Tuple { elems, .. } => format!(
            "({})",
            elems.iter().map(py_pattern).collect::<Vec<_>>().join(", ")
        ),
        PatternKind::Or(pats) => pats.iter().map(py_pattern).collect::<Vec<_>>().join(" | "),
        PatternKind::Range { lo, hi, inclusive } => {
            let op = if *inclusive { "..=" } else { ".." };
            format!("{} {} {}", py_pattern(lo), op, py_pattern(hi))
        }
    }
}

// ────────────────────────────────────────────────────────────────
// 表达式转译
// ────────────────────────────────────────────────────────────────

pub fn emit_expr_py(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => py_literal(lit),
        ExprKind::Path(p) => {
            let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
            if segs.len() == 1 {
                if segs[0] == "None" {
                    return "None".into();
                }
                py_ident(segs[0])
            } else {
                // 无负载变体表达式：Enum::Variant → Variant()
                format!("{}()", segs[segs.len() - 1])
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            format!(
                "({} {} {})",
                emit_expr_py(lhs),
                py_binop(*op),
                emit_expr_py(rhs)
            )
        }
        ExprKind::Unary { op, operand } => py_unop(*op, &emit_expr_py(operand)),
        ExprKind::Call { callee, args } => {
            if let ExprKind::Path(p) = &callee.kind {
                let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
                if segs.len() == 1 && segs[0] == "Some" && args.len() == 1 {
                    return emit_expr_py(&args[0]);
                }
                if segs.len() == 1 && segs[0] == "None" && args.is_empty() {
                    return "None".into();
                }
                if segs.len() == 2 && segs[0] == "Option" {
                    if segs[1] == "Some" && args.len() == 1 {
                        return emit_expr_py(&args[0]);
                    }
                    if segs[1] == "None" && args.is_empty() {
                        return "None".into();
                    }
                }
                if segs.len() >= 2 && args.is_empty() {
                    let (head, tail) = (segs[segs.len() - 2], segs[segs.len() - 1]);
                    if (head == "HashMap" || head == "BTreeMap") && tail == "new" {
                        return "{}".into();
                    }
                    if (head == "Vec" || head == "VecDeque") && tail == "new" {
                        return "[]".into();
                    }
                    if head == "String" && tail == "new" {
                        return "\"\"".into();
                    }
                    if (head == "HashSet" || head == "BTreeSet") && tail == "new" {
                        return "set()".into();
                    }
                }
                if segs.len() >= 2
                    && segs[segs.len() - 2] == "String"
                    && segs[segs.len() - 1] == "from"
                    && args.len() == 1
                {
                    if let ExprKind::Literal(l) = &args[0].kind {
                        if matches!(l.kind, LiteralKind::Str { .. }) {
                            return py_literal(l);
                        }
                    }
                    return format!("str({})", emit_expr_py(&args[0]));
                }
                // 用户类型关联函数 `T::new(...)` → 构造器 `T(...)`
                if segs.len() == 2 && segs[1] == "new" {
                    let args_s = args
                        .iter()
                        .map(|a| py_strip_outer(&emit_expr_py(a)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return format!("{}({})", segs[0], args_s);
                }
                // 枚举 tuple/struct 变体构造 `Enum::Variant(…)` → `Variant(…)`
                if segs.len() >= 2 {
                    let args_s = args
                        .iter()
                        .map(|a| py_strip_outer(&emit_expr_py(a)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return format!("{}({})", segs[segs.len() - 1], args_s);
                }
            }
            let args_str = args
                .iter()
                .map(|a| py_strip_outer(&emit_expr_py(a)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}({})", emit_expr_py(callee), args_str)
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if matches!(method.name.as_str(), "to_string" | "to_str") {
                if let ExprKind::Literal(l) = &receiver.kind {
                    if matches!(l.kind, LiteralKind::Str { .. }) {
                        return py_literal(l);
                    }
                }
            }
            py_method_expr(receiver, &method.name, args)
        }
        ExprKind::Field { base, field } => match field {
            FieldIndex::Named(id) => {
                format!("{}.{}", emit_expr_py(base), snake_case(&id.name))
            }
            FieldIndex::Index(i, _) => format!("{}[{}]", emit_expr_py(base), i),
        },
        ExprKind::Index { base, index } => {
            format!("{}[{}]", emit_expr_py(base), emit_expr_py(index))
        }
        ExprKind::Slice { base, range } => {
            let base_str = emit_expr_py(base);
            let lo = range.lo.as_deref().map(emit_expr_py).unwrap_or_default();
            let hi = range.hi.as_deref().map(emit_expr_py).unwrap_or_default();
            if range.inclusive {
                if lo.is_empty() {
                    format!("{}[:{} + 1]", base_str, hi)
                } else if hi.is_empty() {
                    format!("{}[{}:]", base_str, lo)
                } else {
                    format!("{}[{}:{} + 1]", base_str, lo, hi)
                }
            } else {
                format!("{}[{}:{}]", base_str, lo, hi)
            }
        }
        ExprKind::Range(r) => {
            let lo =
                r.lo.as_deref()
                    .map(emit_expr_py)
                    .unwrap_or_else(|| "0".into());
            let Some(hi) = r.hi.as_deref().map(emit_expr_py) else {
                return format!("range({lo}, 0)  # open range");
            };
            if r.inclusive {
                format!("range({}, {} + 1)", lo, hi)
            } else {
                format!("range({}, {})", lo, hi)
            }
        }
        ExprKind::Assign { lhs, rhs } => {
            format!(
                "{} = {}",
                emit_expr_py(lhs),
                py_strip_outer(&emit_expr_py(rhs))
            )
        }
        ExprKind::CompoundAssign { op, lhs, rhs } => {
            format!(
                "{} {}= {}",
                emit_expr_py(lhs),
                py_binop(*op),
                py_strip_outer(&emit_expr_py(rhs))
            )
        }
        ExprKind::If { cond, then, else_ } => {
            let then_s = py_strip_outer(&block_tail_py(then));
            let cond_s = {
                let c = emit_expr_py(cond);
                if c.contains(" if ") || c.contains(" else ") {
                    c
                } else {
                    py_strip_outer(&c)
                }
            };
            let else_s = match else_ {
                Some(els) => {
                    let raw = if let ExprKind::Block(b) = &els.kind {
                        block_tail_py(b)
                    } else {
                        emit_expr_py(els)
                    };
                    py_strip_outer(&raw)
                }
                None => "None".into(),
            };
            format!("({} if {} else {})", then_s, cond_s, else_s)
        }
        ExprKind::IfLet { .. } => "None  # if-let expression（语句位翻译）".into(),
        ExprKind::Match { scrutinee, .. } => format!(
            "None  # match expression（语句位翻译） /* {} */",
            emit_expr_py(scrutinee)
        ),
        ExprKind::Loop { .. } => "None  # loop expression".to_string(),
        ExprKind::While { .. } => "None  # while expression".to_string(),
        ExprKind::WhileLet { .. } => "None  # while-let expression".into(),
        ExprKind::For { .. } => "None  # for expression".into(),
        ExprKind::Closure { .. } => "None  # closure expression".into(),
        ExprKind::Return(val) => match val {
            Some(v) => format!("return {}", py_strip_outer(&emit_expr_py(v))),
            None => "return".into(),
        },
        ExprKind::Break { value, .. } => match value {
            Some(v) => format!("return {}  # break with value", emit_expr_py(v)),
            None => "break".into(),
        },
        ExprKind::Continue { .. } => "continue".into(),
        ExprKind::Block(b) => {
            if b.stmts.is_empty() {
                b.tail
                    .as_deref()
                    .map(emit_expr_py)
                    .unwrap_or_else(|| "None".into())
            } else {
                "None  # block expression（多语句块无法内联表达式位）".into()
            }
        }
        ExprKind::AsyncBlock { .. } => "None  # async block expression".into(),
        ExprKind::Array(elems) => format!(
            "[{}]",
            elems
                .iter()
                .map(|e| py_strip_outer(&emit_expr_py(e)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ExprKind::ArrayRepeat { elem, count } => {
            format!("[{}] * {}", emit_expr_py(elem), emit_expr_py(count))
        }
        ExprKind::Struct {
            path,
            fields,
            spread,
        } => {
            let class_name = path.last().name.clone();
            let fields_str = fields
                .iter()
                .map(|f| {
                    let fname = match &f.name {
                        FieldIndex::Named(id) => snake_case(&id.name),
                        FieldIndex::Index(i, _) => format!("f{}", i),
                    };
                    let val = f
                        .value
                        .as_ref()
                        .map(|v| py_strip_outer(&emit_expr_py(v)))
                        .unwrap_or_else(|| fname.clone());
                    format!("{}={}", fname, val)
                })
                .collect::<Vec<_>>()
                .join(", ");
            let spread_str = if let Some(spread) = spread {
                format!(", **{}", emit_expr_py(spread))
            } else {
                String::new()
            };
            format!("{}({}{})", class_name, fields_str, spread_str)
        }
        ExprKind::Tuple(elems) => {
            if elems.len() == 1 {
                format!("({},)", emit_expr_py(&elems[0]))
            } else {
                format!(
                    "({})",
                    elems
                        .iter()
                        .map(emit_expr_py)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        ExprKind::Await(inner) => format!("await {}", emit_expr_py(inner)),
        ExprKind::Try(inner) => emit_expr_py(inner),
        ExprKind::Cast { expr, ty } => {
            let target = py_type(ty);
            match target.as_str() {
                "int" => format!("int({})", emit_expr_py(expr)),
                "float" => format!("float({})", emit_expr_py(expr)),
                "str" => format!("str({})", emit_expr_py(expr)),
                "bool" => format!("bool({})", emit_expr_py(expr)),
                "list[int]" | "list[str]" | "list[float]" => {
                    format!("list({})", emit_expr_py(expr))
                }
                _ => format!("{}  # cast to {}", emit_expr_py(expr), target),
            }
        }
        ExprKind::Native(nb) => nb.code.trim().to_string(),
        ExprKind::Macro { path, args } => {
            let name = path.last().name.as_str();
            if name == "format" {
                return py_format_macro(args);
            }
            if name == "vec" {
                return py_vec_macro(args);
            }
            if name == "println" || name == "print" {
                return py_print_macro(args);
            }
            format!("{}_macro()", snake_case(name))
        }
    }
}

fn block_tail_py(block: &BlockExpr) -> String {
    block
        .tail
        .as_deref()
        .map(emit_expr_py)
        .unwrap_or_else(|| "None".into())
}

/// 方法调用映射：可直接落到内建 / 助手（避免 `__len__` 这类 dunder 直呼 —— pylint C2801）。
fn py_method_expr(receiver: &Expr, method: &str, args: &[Expr]) -> String {
    let recv = emit_expr_py(receiver);
    let arg_list = args
        .iter()
        .map(|a| py_strip_outer(&emit_expr_py(a)))
        .collect::<Vec<_>>()
        .join(", ");
    match method {
        "to_string" | "to_str" => format!("str({recv})"),
        "len" | "length" => format!("len({recv})"),
        "push" | "push_back" => format!("{recv}.append({arg_list})"),
        "push_front" => format!("{recv}.insert(0, {arg_list})"),
        "pop" => format!("_dhv_pop({recv})"),
        "get" => format!("_dhv_get({recv}, {arg_list})"),
        "clone" | "cloned" => format!("_dhv_clone({recv})"),
        "contains" => format!("({arg_list} in {recv})"),
        "is_empty" => format!("(len({recv}) == 0)"),
        "is_some" => format!("({recv} is not None)"),
        "is_none" => format!("({recv} is None)"),
        "unwrap" => format!("_dhv_unwrap({recv})"),
        "expect" => format!("_dhv_expect({recv}, {arg_list})"),
        "unwrap_or" => format!("({recv} if {recv} is not None else {arg_list})"),
        "unwrap_or_else" => format!("({recv} if {recv} is not None else {arg_list}())"),
        "iter" | "into_iter" | "as_str" | "as_ref" => recv,
        "keys" => format!("list({recv}.keys())"),
        "values" => format!("list({recv}.values())"),
        "entries" => format!("list({recv}.items())"),
        "remove" => format!("{recv}.pop({arg_list})"),
        "clear" => format!("{recv}.clear()"),
        "sort" => format!("{recv}.sort()"),
        "sort_by" => format!("{recv}.sort()"),
        "reverse" => format!("{recv}.reverse()"),
        "collect" => format!("list({recv})"),
        "join" => format!("{arg_list}.join({recv})"),
        "trim" => format!("{recv}.strip()"),
        "starts_with" => format!("{recv}.startswith({arg_list})"),
        "ends_with" => format!("{recv}.endswith({arg_list})"),
        "replace" => format!("{recv}.replace({arg_list})"),
        "split" => format!("{recv}.split({arg_list})"),
        "parse" | "parse_int" => format!("int({recv})"),
        "parse_float" => format!("float({recv})"),
        "to_lowercase" => format!("{recv}.lower()"),
        "to_uppercase" => format!("{recv}.upper()"),
        "abs" => format!("abs({recv})"),
        "ceil" => format!("(-int(-{recv} // 1))"),
        "floor" => format!("int({recv} // 1)"),
        "round" => format!("round({recv})"),
        "min" => format!("min({recv}, {arg_list})"),
        "max" => format!("max({recv}, {arg_list})"),
        "first" => format!("({recv}[0] if {recv} else None)"),
        "last" => format!("({recv}[-1] if {recv} else None)"),
        "map" => format!("[{arg_list}(_x) for _x in {recv}]"),
        "filter" => format!("[_x for _x in {recv} if {arg_list}(_x)]"),
        "for_each" => format!("[{arg_list}(_x) for _x in {recv}]"),
        "all" => format!("all({arg_list}(_x) for _x in {recv})"),
        "any" => format!("any({arg_list}(_x) for _x in {recv})"),
        "find" => format!("next((_x for _x in {recv} if {arg_list}(_x)), None)"),
        "position" => {
            format!("next((_i for _i, _x in enumerate({recv}) if _x == {arg_list}), None)")
        }
        "clear_all" => recv,
        "retain" => format!("_dhv_retain({recv}, {arg_list})"),
        other => format!("{recv}.{other}({arg_list})"),
    }
}

fn py_binop(op: BinaryOp) -> &'static str {
    use BinaryOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Rem => "%",
        BitAnd => "&",
        BitOr => "|",
        BitXor => "^",
        Shl => "<<",
        Shr => ">>",
        Eq => "==",
        Ne => "!=",
        Lt => "<",
        Gt => ">",
        Le => "<=",
        Ge => ">=",
        And => "and",
        Or => "or",
    }
}

fn py_unop(op: UnaryOp, operand: &str) -> String {
    use UnaryOp::*;
    match op {
        Neg => format!("(-{operand})"),
        Not => format!("(not {operand})"),
        Deref | Ref | RefMut => operand.to_string(),
    }
}

fn py_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => format!("{value:?}"),
        LiteralKind::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            let s = value.to_string();
            if s.contains('.') || s.contains('e') || s.contains('E') {
                s
            } else {
                format!("{s}.0")
            }
        }
        LiteralKind::Char(c) => format!("{c:?}"),
    }
}

/// format! → f-string（占位值经 `_dhv_str` 走 interp display 规范）。
fn py_format_macro(args: &MacroArgs) -> String {
    let mut template: Option<String> = None;
    let mut template_quote = '"';
    let mut arg_groups: Vec<Vec<TokenTree>> = Vec::new();
    let mut cur: Vec<TokenTree> = Vec::new();
    let mut seen_template = false;
    for tt in &args.tokens {
        match tt {
            TokenTree::Token(Token::Punct(p), _) if p == "," => {
                if !cur.is_empty() {
                    arg_groups.push(std::mem::take(&mut cur));
                }
            }
            TokenTree::Token(Token::Literal(l), _)
                if !seen_template && matches!(l.kind, LiteralKind::Str { .. }) =>
            {
                let raw = l.raw.as_str();
                if raw.len() >= 2 {
                    // 源字面量的引号（raw 带引号）；其余形态一律按双引号
                    template_quote = match raw.chars().next() {
                        Some('\'') => '\'',
                        _ => '"',
                    };
                    template = Some(py_str_value(l));
                }
                seen_template = true;
            }
            other => cur.push(other.clone()),
        }
    }
    if !cur.is_empty() {
        arg_groups.push(cur);
    }
    let Some(tpl) = template else {
        return "\"\"".into();
    };
    let arg_texts: Vec<String> = arg_groups
        .iter()
        .map(|g| format!("_dhv_str({})", py_token_expr(g)))
        .collect();
    // 定界引号：源字面量的引号；模板里出现它就换另一种（生成物不多出转义）。但表达式段
    // （{_dhv_str(…)}）里不能出现定界符 —— 3.12 之前 f-string 的表达式内不许出现同种
    // 引号，也没法用反斜杠绕开 —— 实参里有它就退回源引号，模板里的引号由 py_template 转义
    let other = |q: char| {
        if q == '"' {
            '\''
        } else {
            '"'
        }
    };
    let args_have = |q: char| arg_texts.iter().any(|a| a.contains(q));
    let mut quote = if tpl.contains(template_quote) {
        other(template_quote)
    } else {
        template_quote
    };
    if args_have(quote) && !args_have(template_quote) {
        quote = template_quote;
    }
    let (f_body, plain_body, placeholders) = py_template(&tpl, &arg_texts, quote);
    if placeholders == 0 {
        format!("{quote}{plain_body}{quote}")
    } else {
        format!("f{quote}{f_body}{quote}")
    }
}

fn py_print_macro(args: &MacroArgs) -> String {
    let inner = py_format_macro(args);
    format!("print({inner})")
}

/// 模板两遍扫描：f-string 形态（花括号保持双写）与 plain 形态（花括号还原成字面）。
/// 字面量段落盘前按 Python 源码转义（见 `push_py_str_char`）—— `tpl` 是**解码后**的值，
/// 直接 push 会把 `\n` 写成真实换行、把 `\\` 写成单个反斜杠（生成物语法错或值漂移）。
fn py_template(tpl: &str, args: &[String], quote: char) -> (String, String, usize) {
    let mut f_body = String::new();
    let mut plain_body = String::new();
    let mut placeholders = 0usize;
    let chars: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            // 字面花括号：f-string 里必须保持双写（`{{ok}}` 写成 `{ok}` 会被当成替换字段，
            // 运行时 NameError），普通串里还原成单个
            '{' if next == Some('{') => {
                f_body.push_str("{{");
                plain_body.push('{');
                i += 2;
            }
            '}' if next == Some('}') => {
                f_body.push_str("}}");
                plain_body.push('}');
                i += 2;
            }
            '{' if next == Some('}') => {
                if placeholders < args.len() {
                    f_body.push('{');
                    f_body.push_str(&args[placeholders]);
                    f_body.push('}');
                    placeholders += 1;
                } else {
                    f_body.push_str("{}");
                }
                plain_body.push_str("{}");
                i += 2;
            }
            '{' => {
                f_body.push_str("{{");
                plain_body.push('{');
                i += 1;
            }
            '}' => {
                f_body.push_str("}}");
                plain_body.push('}');
                i += 1;
            }
            _ => {
                push_py_str_char(&mut f_body, c, quote);
                push_py_str_char(&mut plain_body, c, quote);
                i += 1;
            }
        }
    }
    (f_body, plain_body, placeholders)
}

/// Python 字符串字面量的单字符转义：反斜杠在最前，其后换行 / 回车 / 制表 / NUL，
/// 其余 C0 与 DEL 控制字符折成 `\xNN`，最后是定界引号。
fn push_py_str_char(out: &mut String, c: char, quote: char) {
    match c {
        '\\' => out.push_str("\\\\"),
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '\0' => out.push_str("\\0"),
        c if c == quote => {
            out.push('\\');
            out.push(c);
        }
        c if (c as u32) < 0x20 || c as u32 == 0x7f => {
            out.push_str(&format!("\\x{:02x}", c as u32));
        }
        c => out.push(c),
    }
}

fn py_vec_macro(args: &MacroArgs) -> String {
    let toks: Vec<TokenTree> = if args.tokens.len() == 1 {
        match &args.tokens[0] {
            TokenTree::Delimited {
                delim: Delimiter::Bracket,
                tokens,
                ..
            } => tokens.clone(),
            _ => args.tokens.clone(),
        }
    } else {
        args.tokens.clone()
    };
    let mut semi_at: Option<usize> = None;
    for (i, tt) in toks.iter().enumerate() {
        if let TokenTree::Token(Token::Punct(p), _) = tt {
            if p == ";" {
                semi_at = Some(i);
                break;
            }
        }
    }
    if let Some(i) = semi_at {
        let elem = py_token_expr(&toks[..i]);
        let count = py_token_expr(&toks[i + 1..]);
        return format!("[{}] * ({})", elem, count);
    }
    let mut groups: Vec<Vec<TokenTree>> = Vec::new();
    let mut cur: Vec<TokenTree> = Vec::new();
    for tt in toks {
        match &tt {
            TokenTree::Token(Token::Punct(p), _) if p == "," => {
                if !cur.is_empty() {
                    groups.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(tt),
        }
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    let items: Vec<String> = groups.iter().map(|g| py_token_expr(g)).collect();
    format!("[{}]", items.join(", "))
}

/// 宏实参 token → Python 表达式文本（必要形状识别 + 通用连接）。
fn py_token_expr(tokens: &[TokenTree]) -> String {
    if tokens.len() == 4 {
        if let (
            TokenTree::Token(Token::Ident(recv), _),
            TokenTree::Token(Token::Punct(p), _),
            TokenTree::Token(Token::Ident(m), _),
            TokenTree::Delimited {
                delim: Delimiter::Paren,
                tokens: inner,
                ..
            },
        ) = (&tokens[0], &tokens[1], &tokens[2], &tokens[3])
        {
            if inner.is_empty() && (p == "." || p == "::") {
                match m.as_str() {
                    "len" => return format!("len({})", py_ident(recv)),
                    "to_string" | "to_str" => return format!("str({})", py_ident(recv)),
                    "clone" => return format!("_dhv_clone({})", py_ident(recv)),
                    _ => {}
                }
            }
        }
    }
    if tokens.len() == 4 {
        if let (
            TokenTree::Token(Token::Ident(h), _),
            TokenTree::Token(Token::Punct(p), _),
            TokenTree::Token(Token::Ident(m), _),
            TokenTree::Delimited {
                delim: Delimiter::Paren,
                tokens: inner,
                ..
            },
        ) = (&tokens[0], &tokens[1], &tokens[2], &tokens[3])
        {
            if p == "::" && h == "String" && m == "from" {
                if inner.len() == 1 {
                    if let TokenTree::Token(Token::Literal(l), _) = &inner[0] {
                        if matches!(l.kind, LiteralKind::Str { .. }) {
                            return py_literal(l);
                        }
                    }
                }
                return format!("str({})", py_token_expr(inner));
            }
        }
    }
    let mut out = String::new();
    // `A::B` 的首段是类型命名空间（枚举变体 / 关联函数）—— Python 侧变体类与
    // 函数都在模块顶层，落最后一段；记录上一段 ident 的起点以便回退。
    let mut last_ident_start: Option<usize> = None;
    let mut prev_was_path_sep = false;
    for tt in tokens {
        match tt {
            TokenTree::Token(tok, _) => match tok {
                Token::Ident(s) | Token::RawIdent(s) => {
                    if prev_was_path_sep {
                        if let Some(start) = last_ident_start {
                            out.truncate(start);
                        }
                    }
                    last_ident_start = Some(out.len());
                    out.push_str(&py_ident(s));
                    prev_was_path_sep = false;
                }
                Token::Literal(l) => {
                    if matches!(l.kind, LiteralKind::Str { .. }) {
                        out.push_str(&py_literal(l));
                    } else {
                        out.push_str(&l.raw);
                    }
                    prev_was_path_sep = false;
                }
                Token::Label(s) => {
                    out.push_str(s);
                    prev_was_path_sep = false;
                }
                Token::Punct(s) if s == "::" => {
                    prev_was_path_sep = true;
                }
                Token::Punct(s) => {
                    out.push_str(s);
                    prev_was_path_sep = false;
                }
            },
            TokenTree::Delimited {
                delim,
                tokens: inner,
                ..
            } => {
                let (open, close) = match delim {
                    Delimiter::Paren => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{", "}"),
                };
                out.push_str(open);
                out.push_str(&py_token_expr(inner));
                out.push_str(close);
            }
        }
    }
    out
}

fn py_str_value(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => value.clone(),
        _ => lit.raw.clone(),
    }
}

// ────────────────────────────────────────────────────────────────
// 工具
// ────────────────────────────────────────────────────────────────

pub fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// `snakeUpper`：`DefaultPriority` → `DEFAULT_PRIORITY`（常量 / 无负载变体单例名）。
fn snake_upper(name: &str) -> String {
    let mut out = String::new();
    let mut prev_lower_or_digit = false;
    for ch in name.chars() {
        if ch.is_uppercase() && prev_lower_or_digit {
            out.push('_');
        }
        out.extend(ch.to_uppercase());
        prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    out
}

fn py_strip_outer(s: &str) -> String {
    let t = s.trim();
    if t.len() < 2 || !t.starts_with('(') || !t.ends_with(')') {
        return t.to_string();
    }
    let inner = &t[1..t.len() - 1];
    let mut depth = 0i32;
    for ch in inner.chars() {
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => return t.to_string(),
            _ => {}
        }
    }
    inner.trim().to_string()
}

fn py_is_simple_name(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.chars()
            .next()
            .map(|c| c.is_alphabetic() || c == '_')
            .unwrap_or(false)
        && t.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn py_negate(cond: &str) -> String {
    let t = cond.trim();
    if let Some(name) = t.strip_suffix(" is not None") {
        return format!("{} is None", name);
    }
    if let Some(name) = t.strip_suffix(" is None") {
        return format!("{} is not None", name);
    }
    if t == "True" {
        return "False".into();
    }
    if t.starts_with("isinstance(") && t.ends_with(')') {
        return format!("not {t}");
    }
    format!("not ({t})")
}

fn py_is_some_path(path: &crate::ast::Path) -> bool {
    let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
    (segs.len() == 1 && segs[0] == "Some")
        || (segs.len() == 2 && segs[0] == "Option" && segs[1] == "Some")
}

fn py_is_none_path(path: &crate::ast::Path) -> bool {
    let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
    (segs.len() == 1 && segs[0] == "None")
        || (segs.len() == 2 && segs[0] == "Option" && segs[1] == "None")
}

fn py_some_bind(pat: &Pattern) -> Option<String> {
    if let PatternKind::TupleStruct { path, elems, .. } = &pat.kind {
        if py_is_some_path(path) && elems.len() == 1 {
            if let PatternKind::Ident { name, .. } = &elems[0].kind {
                return Some(py_ident(&snake_case(&name.name)));
            }
        }
    }
    None
}

// ────────────────────────────────────────────────────────────────
// 运行期助手（每个 python 产物自带一份，与 dhv-ts languagePrelude('python') 同文）
// ────────────────────────────────────────────────────────────────

/// 运行期助手（每块一段；按正文实际使用裁剪 —— pyright strict 的
/// reportUnusedFunction 会抓未引用的私有函数）。
const HELPER_UNWRAP: &str = "def _dhv_unwrap(x: Any) -> Any:  # noqa: ANN401
    if x is None:
        raise RuntimeError(\"dhv: unwrap on None\")
    return x";

const HELPER_EXPECT: &str = "def _dhv_expect(x: Any, msg: str) -> Any:  # noqa: ANN401
    if x is None:
        raise RuntimeError(f\"dhv: {msg}\")
    return x";

const HELPER_GET: &str = "def _dhv_get(c: Any, k: Any) -> Any:  # noqa: ANN401
    try:
        return c[k]
    except (IndexError, KeyError):
        return None";

const HELPER_POP: &str = "def _dhv_pop(v: Any) -> Any:  # noqa: ANN401
    return v.pop() if v else None";

const HELPER_CLONE: &str = "def _dhv_clone(x: Any) -> Any:  # noqa: ANN401
    if isinstance(x, list):
        return cast(\"list[Any]\", x)  # type: ignore[redundant-cast]
    if isinstance(x, dict):
        return cast(\"dict[Any, Any]\", x)  # type: ignore[redundant-cast]
    return x";

const HELPER_FLOAT_STR: &str = "def _dhv_float_str(x: float) -> str:
    if x == float(\"inf\"):
        return \"Infinity\"
    if x == float(\"-inf\"):
        return \"-Infinity\"
    if x - x != 0:
        return \"NaN\"
    a = -x if x < 0 else x
    if x == int(x):
        if a < 1e16:
            return str(int(x))
        if a < 1e21:
            return f\"{x:.0f}\"
        return repr(x)
    if 1e-7 <= a < 1e-4:
        s = f\"{x:.20f}\".rstrip(\"0\").rstrip(\".\")
        return s if s else \"0\"
    r = repr(x)
    if \"e\" in r:
        r = r.replace(\"e-0\", \"e-\").replace(\"e+0\", \"e+\")
    return r";

const HELPER_STR: &str = "def _dhv_str(x: Any) -> str:  # noqa: ANN401
    # interp display 规范：bool 小写；整值浮点 JS 风格（3.0 → '3'）；
    # Vec 逗号连接无括号；None → Option::None 显示；dict → HashMap { k: v }
    if x is True:
        return \"true\"
    if x is False:
        return \"false\"
    if x is None:
        return \"None\"
    if isinstance(x, float):
        return _dhv_float_str(x)
    if isinstance(x, list):
        vec_items = cast(\"list[Any]\", x)  # type: ignore[redundant-cast]
        return \", \".join(_dhv_str(v) for v in vec_items)
    if isinstance(x, dict):
        map_items = cast(\"dict[Any, Any]\", x)  # type: ignore[redundant-cast]
        return (
            \"HashMap { \"
            + \", \".join((_dhv_debug(k) + \": \" + _dhv_debug(v)) for k, v in map_items.items())
            + \" }\"
        )
    return str(x)";

const HELPER_DEBUG: &str = "def _dhv_debug(x: Any) -> str:  # noqa: ANN401
    if isinstance(x, str):
        return json.dumps(x)
    return _dhv_str(x)";

/// 按正文用量组装助手块（`_dhv_float_str` / `_dhv_str` / `_dhv_debug` 互相引用，
/// 恒为一组；其余仅在正文出现时注入）。
fn py_helpers(code: &str) -> String {
    let mut blocks: Vec<&str> = Vec::new();
    if py_word_used(code, "_dhv_unwrap") {
        blocks.push(HELPER_UNWRAP);
    }
    if py_word_used(code, "_dhv_expect") {
        blocks.push(HELPER_EXPECT);
    }
    if py_word_used(code, "_dhv_get") {
        blocks.push(HELPER_GET);
    }
    if py_word_used(code, "_dhv_pop") {
        blocks.push(HELPER_POP);
    }
    if py_word_used(code, "_dhv_clone") {
        blocks.push(HELPER_CLONE);
    }
    blocks.push(HELPER_FLOAT_STR);
    blocks.push(HELPER_STR);
    blocks.push(HELPER_DEBUG);
    let mut out = String::from("# @dhv:generated — 运行期助手（不可手改，下次编译覆盖）");
    for b in blocks {
        out.push_str(
            "


",
        );
        out.push_str(b);
    }
    out.push('\n');
    out
}

// ────────────────────────────────────────────────────────────────
// 收尾：跨文件引用 + 导入按需化 + E501 文件级豁免
// ────────────────────────────────────────────────────────────────

/// 收尾入口：由 `codegen::CodegenContext::emit` 在产出全部文件后调用（仅处理 python）。
pub fn finalize_crossrefs(files: &mut [crate::codegen::GeneratedFile]) {
    // 1. 注册表：顶层名 → 模块 stem（跨文件 from-import 的事实源）
    let mut registry: BTreeMap<String, String> = BTreeMap::new();
    for f in files.iter().filter(|f| f.lang == "python") {
        let stem = py_module_stem(&f.path);
        for name in py_top_level_defs(&f.content) {
            registry.entry(name).or_insert_with(|| stem.clone());
        }
    }

    // 2. 逐文件收尾
    for f in files.iter_mut().filter(|f| f.lang == "python") {
        let own_defs: BTreeSet<String> = py_top_level_defs(&f.content).into_iter().collect();
        let code = py_code_only(&f.content); // 剥离注释 / 字符串（保留 f-string 占位）

        // 跨文件引用（按模块分组）
        let mut needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (name, module) in &registry {
            if own_defs.contains(name) {
                continue;
            }
            if py_word_used(&code, name) {
                needed
                    .entry(module.clone())
                    .or_default()
                    .insert(name.clone());
            }
        }
        // Result / Option 变体桩（被引用且未在本文件定义、也未跨文件导入）
        let imported: BTreeSet<String> = needed.values().flatten().cloned().collect();
        let mut stubs: Vec<&str> = Vec::new();
        for v in ["Ok", "Err", "Some"] {
            if !own_defs.contains(v) && !imported.contains(v) && py_word_used(&code, v) {
                stubs.push(v);
            }
        }

        let rebuilt = py_rebuild(&f.content, &needed, &stubs, code.contains("@dataclass"));
        f.content = rebuilt;
    }
}

fn py_module_stem(path: &str) -> String {
    path.rsplit('/')
        .next()
        .map(|s| s.strip_suffix(".py").unwrap_or(s).to_string())
        .unwrap_or_default()
}

/// 顶层定义名收集：`^class X` / `^(async )?def X` / `^X: T = ` / `^X = `。
fn py_top_level_defs(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let t = line.trim_end();
        if let Some(rest) = t.strip_prefix("class ") {
            if let Some(name) = rest.split(['(', ':', ' ']).next() {
                if !name.is_empty() {
                    out.push(name.to_string());
                }
            }
        } else if let Some(rest) = t
            .strip_prefix("async def ")
            .or_else(|| t.strip_prefix("def "))
        {
            if let Some(name) = rest.split(['(', ':', ' ']).next() {
                if !name.is_empty() {
                    out.push(name.to_string());
                }
            }
        } else {
            let valid_start = t
                .chars()
                .next()
                .map(|c| c.is_alphabetic() || c == '_')
                .unwrap_or(false);
            if valid_start {
                let name_end = t
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(t.len());
                let name = &t[..name_end];
                let rest = t[name_end..].trim_start();
                if (rest.starts_with("= ") || rest.starts_with(": ") || rest == "=")
                    && !name.is_empty()
                    && name != "if"
                    && name != "while"
                    && name != "for"
                {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

#[derive(PartialEq)]
enum PyScan {
    Code,
    /// (引号, 是否 f-string)
    Str(char, bool),
    /// f-string 占位表达式（深度计数 + 宿主串引号）
    Placeholder(i32, char),
}

fn py_code_only(content: &str) -> String {
    let mut out = String::new();
    for line in content.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let mut cleaned = String::new();
        let mut state = PyScan::Code;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match state {
                PyScan::Code => {
                    if c == '#' {
                        break; // 行内注释截断（保留注释前的代码 —— 签名里的类型引用要靠它接线）
                    }
                    if c == '"' || c == '\'' {
                        state = PyScan::Str(c, false);
                        cleaned.push(' ');
                        continue;
                    }
                    if matches!(c, 'f' | 'F') && matches!(chars.peek(), Some('"' | '\'')) {
                        chars.next();
                        state = PyScan::Str('"', true);
                        cleaned.push(' ');
                        cleaned.push(' ');
                        continue;
                    }
                    if (c == 'r' || c == 'b' || c == 'R' || c == 'B')
                        && matches!(chars.peek(), Some('"' | '\'' | 'f' | 'F' | 'r' | 'b'))
                    {
                        continue;
                    }
                    cleaned.push(c);
                }
                PyScan::Str(q, is_f) => {
                    if c == '\\' {
                        chars.next();
                        cleaned.push(' ');
                        cleaned.push(' ');
                        continue;
                    }
                    if c == q {
                        state = PyScan::Code;
                        cleaned.push(' ');
                        continue;
                    }
                    if is_f {
                        match c {
                            '{' if chars.peek() == Some(&'{') => {
                                chars.next();
                                cleaned.push(' ');
                                cleaned.push(' ');
                            }
                            '{' => {
                                state = PyScan::Placeholder(1, q);
                                cleaned.push('{');
                            }
                            _ => cleaned.push(' '),
                        }
                    } else {
                        cleaned.push(' ');
                    }
                }
                PyScan::Placeholder(depth, q) => match c {
                    '{' => {
                        state = PyScan::Placeholder(depth + 1, q);
                        cleaned.push('{');
                    }
                    '}' => {
                        if depth <= 1 {
                            state = PyScan::Str(q, true);
                            cleaned.push('}');
                        } else {
                            state = PyScan::Placeholder(depth - 1, q);
                            cleaned.push('}');
                        }
                    }
                    _ => cleaned.push(c),
                },
            }
        }
        out.push_str(&cleaned);
        out.push('\n');
    }
    out
}

/// 词边界引用探测（`X.attr` 形态的 attr 不算裸名使用）。
fn py_word_used(code: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = code.as_bytes();
    let w = word.as_bytes();
    let mut i = 0;
    while i + w.len() <= bytes.len() {
        if &bytes[i..i + w.len()] == w {
            let before_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'.');
            let after = i + w.len();
            let after_ok = after >= bytes.len()
                || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// 头部重组：docstring 之后 = 指令 → future → stdlib → 跨文件导入 → 变体桩 → 正文 → 助手。
fn py_rebuild(
    content: &str,
    needed: &BTreeMap<String, BTreeSet<String>>,
    stubs: &[&str],
    uses_dataclass: bool,
) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let Some(marker) = lines
        .iter()
        .position(|l| l.trim() == "# __DHV_PY_IMPORTS__")
    else {
        return content.to_string();
    };
    // 正文代码视图（剥离注释 / 字符串，保留 f-string 占位）—— 助手裁剪与导入按需共用
    let code = py_code_only(content);
    let mut head: Vec<String> = lines[..marker].iter().map(|s| s.to_string()).collect();
    // 去掉 head 尾部空行（重排时统一控制空行）
    while head.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        head.pop();
    }
    // 正文 = marker 之后；把助手插到镜像围栏之前（保持镜像注释连续）
    let mut body: Vec<String> = lines[marker + 1..].iter().map(|s| s.to_string()).collect();
    while body.first().map(|l| l.trim().is_empty()).unwrap_or(false) {
        body.remove(0);
    }
    let mirror_at = body
        .iter()
        .position(|l| l.contains("@dhv:hsl-mirror"))
        .unwrap_or(body.len());
    let mut body_out: Vec<String> = body[..mirror_at].to_vec();
    while body_out
        .last()
        .map(|l| l.trim().is_empty())
        .unwrap_or(false)
    {
        body_out.pop();
    }
    if !body_out.is_empty() {
        body_out.push(String::new());
        body_out.push(String::new());
    }
    body_out.extend(py_helpers(&code).lines().map(|s| s.to_string()));
    if mirror_at < body.len() {
        body_out.push(String::new());
        body_out.push(String::new());
        body_out.extend(body[mirror_at..].iter().cloned());
    }

    // stdlib：json / Any / cast 由助手固定使用；dataclass / Protocol / enum 按正文用量
    let mut std_from: Vec<String> = Vec::new();
    if uses_dataclass {
        std_from.push("from dataclasses import dataclass".into());
    }
    if py_word_used(&code, "Enum") || py_word_used(&code, "auto") {
        std_from.push("from enum import Enum, auto".into());
    }
    if py_word_used(&code, "Protocol") {
        std_from.push("from typing import Any, Protocol, cast".into());
    } else {
        std_from.push("from typing import Any, cast".into());
    }

    let mut third_party: Vec<String> = Vec::new();
    for (module, names) in needed {
        let names_sorted: Vec<&String> = names.iter().collect();
        third_party.push(format!(
            "from {} import {}",
            module,
            names_sorted
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut out: Vec<String> = head;
    out.push(String::new());
    out.push("# mypy: disable-error-code=\"no-any-return\"".into());
    out.push("from __future__ import annotations".into());
    if !std_from.is_empty() || !third_party.is_empty() {
        out.push(String::new());
    }
    out.push("import json".into());
    out.extend(std_from);
    if !third_party.is_empty() {
        out.push(String::new());
        out.extend(third_party);
    }
    if !stubs.is_empty() {
        out.push(String::new());
        out.push(String::new());
        for v in stubs {
            out.push(format!("class {v}:  # noqa: D101"));
            out.push(
                "    def __init__(self, f0: Any = None) -> None:  # noqa: D107, ANN401".to_string(),
            );
            out.push("        self.f0 = f0".into());
            out.push(String::new());
        }
        out.push(String::new());
    } else {
        // isort/ruff I001：导入块之后 —— 顶层 def/class → 两空行；语句/注释 → 一空行
        let first = body_out
            .iter()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim_start().to_string());
        let needs_two = first
            .map(|l| {
                l.starts_with("def ")
                    || l.starts_with("async def ")
                    || l.starts_with("class ")
                    || l.starts_with('@')
            })
            .unwrap_or(true);
        out.push(String::new());
        if needs_two {
            out.push(String::new());
        }
    }
    out.extend(body_out);

    // E501 文件级豁免：ruff 按显示宽度（全角计 2）；flake8 按字符数
    let display_width = |s: &str| -> usize {
        s.chars()
            .map(|c| if (c as u32) > 0x1100 { 2 } else { 1 })
            .sum()
    };
    let mut directives: Vec<&str> = Vec::new();
    if out.iter().any(|l| display_width(l) > 140) {
        directives.push("# ruff: noqa: E501");
    }
    if out.iter().any(|l| l.chars().count() > 140) {
        directives.push("# flake8: noqa: E501");
    }
    if !directives.is_empty() {
        // 指令块放在 docstring 后的空行之后（black：docstring 与注释之间必须有空行）
        let doc = out.iter().position(|l| l.starts_with("\"\"\"DHV"));
        let at = doc.map(|i| i + 2).unwrap_or(0);
        for (offset, d) in directives.iter().enumerate() {
            out.insert(at + offset, (*d).to_string());
        }
    }

    let mut text = out.join("\n");
    text.push('\n');
    text
}
