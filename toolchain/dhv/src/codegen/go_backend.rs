//! Go backend (Logic tier) - type mapping + full function body translation
//! Go 是 Tier 1 Harness 核心语言，本后端生成合法 Go 代码。
//! struct → type X struct{}; enum → const iota / interface+struct;
//! fn → func; graph → 拓扑注释（logic 级）；trait → interface; impl → 方法集。
//!
//! 语句翻译覆盖：let / if / if-let / match / while / while-let / for / loop /
//! return / break / continue / 赋值与表达式语句。无法诚实翻译的构造回退 contract
//! 桩（panic），绝不输出半截错误代码。

use std::collections::BTreeSet;

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext};

pub struct GoBackend;

impl CodegenBackend for GoBackend {
    fn lang(&self) -> &'static str {
        "go"
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        let mut out = String::new();
        out.push_str(&format!(
            "// {}\n",
            crate::sourcemap::generated_header("go")
        ));
        out.push_str("package hsl\n\n");
        let info = GoInfo::from_ctx(ctx);
        out.push_str(&go_file_prelude(ctx, item));
        match item {
            Item::Struct(s) => out.push_str(&go_struct(s)),
            Item::Enum(e) => out.push_str(&go_enum(e)),
            Item::Trait(t) => out.push_str(&go_trait(t)),
            Item::Fn(f) => out.push_str(&go_fn(f, ctx, &info)),
            Item::Graph(g) => out.push_str(&format!(
                "// graph {} — scale: {:?}；graph 语句在 logic 级不生成执行骨架\n\n",
                g.name.name, ctx.scale
            )),
            Item::Impl(imp) => out.push_str(&go_impl(imp, ctx, &info)),
            _ => {
                return Err(format!(
                    "go 后端暂不支持 {}",
                    crate::ast::item_kind_name(item)
                ))
            }
        }
        Ok(out)
    }
}

// ────────────────────────────────────────────────────────────────
// 全程序枚举形态
// ────────────────────────────────────────────────────────────────

#[derive(Default)]
struct GoInfo {
    /// 带数据枚举名 → 变体名集合
    data_enums: BTreeSet<String>,
    /// 全部带数据枚举的变体名（模式首段可能不带枚举名）
    variants: BTreeSet<String>,
}

impl GoInfo {
    fn from_ctx(ctx: &CodegenContext) -> Self {
        let mut info = GoInfo::default();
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
            if has_data {
                info.data_enums.insert(e.name.name.clone());
                for v in &e.variants {
                    info.variants.insert(v.name.name.clone());
                }
            }
        }
        info
    }
}

// ────────────────────────────────────────────────────────────────
// 类型 / 声明
// ────────────────────────────────────────────────────────────────

/// struct → type X struct { Fields... }
fn go_struct(s: &StructDef) -> String {
    let mut fields: Vec<(String, String)> = Vec::new();
    match &s.kind {
        StructKind::Named(list) => {
            for f in list {
                let name = f
                    .name
                    .as_ref()
                    .map(|n| export_name(&n.name))
                    .unwrap_or_else(|| "_".to_string());
                fields.push((name, go_type(&f.ty)));
            }
        }
        StructKind::Tuple(list) => {
            for (i, f) in list.iter().enumerate() {
                fields.push((format!("Field{}", i), go_type(&f.ty)));
            }
        }
        StructKind::Unit => {}
    }
    let mut out = format!("type {} struct {{\n", export_name(&s.name.name));
    let width = fields.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (name, ty) in fields {
        out.push_str(&format!("\t{:<width$} {}\n", name, ty, width = width));
    }
    out.push_str("}\n\n");
    out
}

/// enum → const iota + type X int（无数据）或 interface + struct 变体（带数据）
fn go_enum(e: &EnumDef) -> String {
    let mut out = String::new();
    let name = export_name(&e.name.name);
    let has_data = e
        .variants
        .iter()
        .any(|v| !matches!(&v.fields, StructKind::Unit));
    if !has_data {
        out.push_str(&format!("type {} int\n\n", name));
        out.push_str("const (\n");
        for (i, v) in e.variants.iter().enumerate() {
            let vname = export_name(&v.name.name);
            if i == 0 {
                out.push_str(&format!("\t{} {} = iota\n", vname, name));
            } else {
                out.push_str(&format!("\t{}\n", vname));
            }
        }
        out.push_str(")\n\n");
        return out;
    }
    out.push_str(&format!("type {} interface {{\n", name));
    out.push_str(&format!("\tis{}()\n", name));
    out.push_str("}\n\n");
    for v in &e.variants {
        let vname = export_name(&v.name.name);
        match &v.fields {
            StructKind::Unit => out.push_str(&format!("type {} struct {{\n}}\n", vname)),
            StructKind::Named(list) => {
                out.push_str(&format!("type {} struct {{\n", vname));
                let fields: Vec<(String, String)> = list
                    .iter()
                    .map(|f| {
                        (
                            f.name
                                .as_ref()
                                .map(|n| export_name(&n.name))
                                .unwrap_or_else(|| "_".to_string()),
                            go_type(&f.ty),
                        )
                    })
                    .collect();
                let width = fields.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
                for (fname, ty) in fields {
                    out.push_str(&format!("\t{:<width$} {}\n", fname, ty, width = width));
                }
                out.push_str("}\n");
            }
            StructKind::Tuple(list) => {
                out.push_str(&format!("type {} struct {{\n", vname));
                let fields: Vec<(String, String)> = list
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (format!("Field{}", i), go_type(&f.ty)))
                    .collect();
                let width = fields.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
                for (fname, ty) in fields {
                    out.push_str(&format!("\t{:<width$} {}\n", fname, ty, width = width));
                }
                out.push_str("}\n");
            }
        }
        out.push_str(&format!("\nfunc ({}) is{}() {{}}\n\n", vname, name));
    }
    out
}

/// trait → Go interface
fn go_trait(t: &TraitDef) -> String {
    let mut out = format!("type {} interface {{\n", export_name(&t.name.name));
    for ti in &t.items {
        match ti {
            TraitItem::FnSig(sig) => {
                let params = sig
                    .params
                    .iter()
                    .filter_map(go_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = sig
                    .ret
                    .as_ref()
                    .map(|t| format!(" {}", go_type(t)))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "\t{}({}){}\n",
                    go_local(&sig.name.name),
                    params,
                    ret
                ));
            }
            TraitItem::Fn(f) => {
                let params = f
                    .params
                    .iter()
                    .filter_map(go_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = f
                    .ret
                    .as_ref()
                    .map(|t| format!(" {}", go_type(t)))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "\t{}({}){}\n",
                    go_local(&f.name.name),
                    params,
                    ret
                ));
            }
            _ => {}
        }
    }
    out.push_str("}\n\n");
    out
}

fn go_fn(f: &FnDef, ctx: &CodegenContext, info: &GoInfo) -> String {
    let mut out = String::new();
    let params = f
        .params
        .iter()
        .filter_map(go_param)
        .collect::<Vec<_>>()
        .join(", ");
    let ret = f
        .ret
        .as_ref()
        .map(|t| format!(" {}", go_type(t)))
        .unwrap_or_default();
    let suffix = go_local(&f.name.name);
    out.push_str(&format!("func {}({}){} {{\n", suffix, params, ret));
    let Some(body) = &f.body else {
        out.push_str("\tpanic(\"dhv: 无函数体\")\n}\n\n");
        return out;
    };
    if go_body_unsupported(body, ctx).is_some() {
        out.push_str(&go_contract_body(f));
        out.push_str("}\n\n");
        return out;
    }
    out.push_str(&emit_block_go(body, 1, TailMode::Return, info, &suffix));
    out.push_str("}\n\n");
    out
}

fn go_impl(imp: &ImplDef, ctx: &CodegenContext, info: &GoInfo) -> String {
    let mut out = String::new();
    if let Some(trait_ty) = &imp.trait_ty {
        out.push_str(&format!(
            "// impl {} for {}\n",
            go_type(trait_ty),
            go_type(&imp.self_ty)
        ));
    }
    let receiver = go_type(&imp.self_ty);
    let suffix = go_local(&receiver);
    for ii in &imp.items {
        match ii {
            ImplItem::Fn(f) => {
                let params = f
                    .params
                    .iter()
                    .filter_map(go_param)
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = f
                    .ret
                    .as_ref()
                    .map(|t| format!(" {}", go_type(t)))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "func (self *{}) {}({}){} {{\n",
                    receiver,
                    go_local(&f.name.name),
                    params,
                    ret
                ));
                let Some(body) = &f.body else {
                    out.push_str("\tpanic(\"dhv: 无函数体\")\n");
                    out.push_str("}\n\n");
                    continue;
                };
                if go_body_unsupported(body, ctx).is_some() {
                    out.push_str(&go_contract_body(f));
                } else {
                    out.push_str(&emit_block_go(body, 1, TailMode::Return, info, &suffix));
                }
                out.push_str("}\n\n");
            }
            ImplItem::Const(c) => out.push_str(&format!(
                "const {} = {}\n\n",
                go_local(&c.name.name),
                emit_expr_go(&c.value, info, &suffix)
            )),
            ImplItem::TypeAlias(a) => out.push_str(&format!(
                "type {} = {}\n\n",
                go_local(&a.name.name),
                go_type(&a.ty)
            )),
        }
    }
    out
}

fn go_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => {
            let name = p
                .path
                .segments
                .last()
                .map(|s| s.name.clone())
                .unwrap_or_default();
            match name.as_str() {
                "bool" => "bool".to_string(),
                "String" | "str" | "char" => "string".to_string(),
                "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64"
                | "u128" | "usize" => "int".to_string(),
                "f32" | "f64" => "float64".to_string(),
                "Vec" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(go_generic)
                        .unwrap_or_else(|| "any".to_string());
                    format!("[]{}", elem)
                }
                "HashMap" => {
                    let mut it = p.generic_args.iter();
                    let k = it.next().map(go_generic).unwrap_or_else(|| "string".into());
                    let v = it.next().map(go_generic).unwrap_or_else(|| "any".into());
                    format!("map[{}]{}", k, v)
                }
                "HashSet" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(go_generic)
                        .unwrap_or_else(|| "any".to_string());
                    format!("map[{}]bool", elem)
                }
                "Option" => {
                    let elem = p
                        .generic_args
                        .first()
                        .map(go_generic)
                        .unwrap_or_else(|| "any".to_string());
                    format!("*{}", elem)
                }
                "Result" => {
                    let mut it = p.generic_args.iter();
                    let ok = it.next().map(go_generic).unwrap_or_else(|| "any".into());
                    format!("({}, error)", ok)
                }
                "Box" => p
                    .generic_args
                    .first()
                    .map(go_generic)
                    .unwrap_or_else(|| "any".to_string()),
                other => {
                    let base = export_name(other);
                    if p.generic_args.is_empty() {
                        base
                    } else {
                        format!(
                            "{}[{}]",
                            base,
                            p.generic_args
                                .iter()
                                .map(go_generic)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                }
            }
        }
        TypeKind::Ref { inner, .. } => go_type(inner),
        TypeKind::Tuple(elems) => format!(
            "struct{{ {} }}",
            elems
                .iter()
                .enumerate()
                .map(|(i, t)| format!("F{} {}", i, go_type(t)))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => format!("[]{}", go_type(elem)),
        TypeKind::FnPtr { params, ret } => {
            let params_go: Vec<String> = params.iter().map(go_type).collect();
            let ret_go = ret.as_ref().map(|t| go_type(t)).unwrap_or_default();
            format!("func({}) {}", params_go.join(", "), ret_go)
        }
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "any".into(),
        TypeKind::Paren(inner) => go_type(inner),
        TypeKind::Never => "any".into(),
    }
}

fn go_generic(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => go_type(t),
        GenericArg::Const(c) => match &c.kind {
            ConstArgKind::Literal(lit) => lit.raw.clone(),
            ConstArgKind::Block(_) => "0".into(),
        },
    }
}

fn go_param(p: &Param) -> Option<String> {
    match &p.kind {
        ParamKind::Self_(_) => None,
        ParamKind::Pattern(pat) => {
            let name = match &pat.kind {
                PatternKind::Ident { name, .. } => go_local(&name.name),
                _ => "arg".into(),
            };
            Some(format!("{} {}", name, go_type(&p.ty)))
        }
    }
}

/// Go 导出要求首字母大写
fn export_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        None => name.to_string(),
        Some(first) => first.to_uppercase().to_string() + chars.as_str(),
    }
}

fn export_capitalize(s: &str) -> String {
    export_name(s)
}

const GO_KW: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];

/// 函数 / 参数 / 局部变量名：同 package 内不需要导出，保持 HSL 原始命名
/// （宏实参按 token 逐字渲染，只有原始名才能与绑定处一一对应）。
fn go_local(name: &str) -> String {
    if GO_KW.contains(&name) {
        format!("{}_", name)
    } else {
        name.to_string()
    }
}

// ────────────────────────────────────────────────────────────────
// 可翻译性判定 —— 无法诚实翻译的构造整函数回退 contract 桩
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum GoPos {
    Value,
    Control,
}

fn go_body_unsupported(body: &BlockExpr, ctx: &CodegenContext) -> Option<String> {
    go_block_unsupported(body, ctx, GoPos::Control)
}

fn go_block_unsupported(block: &BlockExpr, ctx: &CodegenContext, tail: GoPos) -> Option<String> {
    for stmt in &block.stmts {
        if let Some(reason) = go_stmt_unsupported(stmt, ctx) {
            return Some(reason);
        }
    }
    block
        .tail
        .as_ref()
        .and_then(|e| go_expr_unsupported(e, ctx, tail))
}

fn go_stmt_unsupported(stmt: &Stmt, ctx: &CodegenContext) -> Option<String> {
    match stmt {
        Stmt::Let(l) => {
            if !matches!(&l.pattern.kind, PatternKind::Ident { .. }) {
                return Some("let 解构模式".into());
            }
            l.init
                .as_ref()
                .and_then(|e| go_expr_unsupported(e, ctx, GoPos::Value))
        }
        Stmt::Expr { expr, .. } => {
            let pos = if go_control_expr(expr) {
                GoPos::Control
            } else {
                GoPos::Value
            };
            go_expr_unsupported(expr, ctx, pos)
        }
        Stmt::Item(_) | Stmt::Empty(_) => None,
    }
}

fn go_control_expr(expr: &Expr) -> bool {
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

fn go_expr_unsupported(expr: &Expr, ctx: &CodegenContext, pos: GoPos) -> Option<String> {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::Native(_) => None,
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Assign { lhs, rhs }
        | ExprKind::CompoundAssign { lhs, rhs, .. } => go_expr_unsupported(lhs, ctx, GoPos::Value)
            .or_else(|| go_expr_unsupported(rhs, ctx, GoPos::Value)),
        ExprKind::Unary { operand, .. } => go_expr_unsupported(operand, ctx, GoPos::Value),
        ExprKind::Call { callee, args } => {
            go_expr_unsupported(callee, ctx, GoPos::Value).or_else(|| {
                args.iter()
                    .find_map(|a| go_expr_unsupported(a, ctx, GoPos::Value))
            })
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if go_method_needs_helper(&method.name) {
                return Some(format!("方法 `{}` 需要运行期助手", method.name));
            }
            go_expr_unsupported(receiver, ctx, GoPos::Value).or_else(|| {
                args.iter()
                    .find_map(|a| go_expr_unsupported(a, ctx, GoPos::Value))
            })
        }
        ExprKind::Field { base, .. } => go_expr_unsupported(base, ctx, GoPos::Value),
        ExprKind::Index { base, index } => go_expr_unsupported(base, ctx, GoPos::Value)
            .or_else(|| go_expr_unsupported(index, ctx, GoPos::Value)),
        ExprKind::Slice { base, range } => go_expr_unsupported(base, ctx, GoPos::Value)
            .or_else(|| {
                range
                    .lo
                    .as_deref()
                    .and_then(|e| go_expr_unsupported(e, ctx, GoPos::Value))
            })
            .or_else(|| {
                range
                    .hi
                    .as_deref()
                    .and_then(|e| go_expr_unsupported(e, ctx, GoPos::Value))
            }),
        ExprKind::Range(_) => Some("范围表达式".into()),
        ExprKind::Try(_) => Some("`?` 错误传播".into()),
        ExprKind::Await(_) => Some("await".into()),
        ExprKind::Cast { expr: inner, .. } => go_expr_unsupported(inner, ctx, GoPos::Value),
        ExprKind::Closure { .. } => Some("闭包".into()),
        ExprKind::If { cond, then, else_ } => {
            if pos == GoPos::Value {
                return Some("if 作为子表达式".into());
            }
            go_expr_unsupported(cond, ctx, GoPos::Value)
                .or_else(|| go_block_unsupported(then, ctx, GoPos::Control))
                .or_else(|| else_.as_deref().and_then(|e| go_else_unsupported(e, ctx)))
        }
        ExprKind::IfLet {
            pattern,
            expr: cond,
            then,
            else_,
        } => {
            if pos == GoPos::Value {
                return Some("if let 作为子表达式".into());
            }
            go_pattern_unsupported(pattern, ctx)
                .or_else(|| go_expr_unsupported(cond, ctx, GoPos::Value))
                .or_else(|| go_block_unsupported(then, ctx, GoPos::Control))
                .or_else(|| else_.as_deref().and_then(|e| go_else_unsupported(e, ctx)))
        }
        ExprKind::Match { scrutinee, arms } => {
            if pos == GoPos::Value {
                return Some("match 作为子表达式".into());
            }
            go_expr_unsupported(scrutinee, ctx, GoPos::Value).or_else(|| {
                arms.iter().find_map(|arm| {
                    go_pattern_unsupported(&arm.pattern, ctx)
                        .or_else(|| {
                            arm.guard
                                .as_ref()
                                .and_then(|g| go_expr_unsupported(g, ctx, GoPos::Value))
                        })
                        .or_else(|| go_expr_unsupported(&arm.body, ctx, GoPos::Control))
                })
            })
        }
        ExprKind::While { cond, body, .. } => {
            if pos == GoPos::Value {
                return Some("循环作为子表达式".into());
            }
            go_expr_unsupported(cond, ctx, GoPos::Value)
                .or_else(|| go_block_unsupported(body, ctx, GoPos::Control))
        }
        ExprKind::WhileLet {
            pattern,
            expr: scrut,
            body,
            ..
        } => {
            if pos == GoPos::Value {
                return Some("循环作为子表达式".into());
            }
            go_pattern_unsupported(pattern, ctx)
                .or_else(|| go_expr_unsupported(scrut, ctx, GoPos::Value))
                .or_else(|| go_block_unsupported(body, ctx, GoPos::Control))
        }
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => {
            if pos == GoPos::Value {
                return Some("循环作为子表达式".into());
            }
            if !matches!(
                &pattern.kind,
                PatternKind::Ident { .. } | PatternKind::Wildcard
            ) {
                return Some("for 模式解构".into());
            }
            if matches!(&iter.kind, ExprKind::Range(_)) {
                return Some("for 范围迭代".into());
            }
            go_expr_unsupported(iter, ctx, GoPos::Value)
                .or_else(|| go_block_unsupported(body, ctx, GoPos::Control))
        }
        ExprKind::Loop { body, .. } => {
            if pos == GoPos::Value {
                return Some("循环作为子表达式".into());
            }
            go_block_unsupported(body, ctx, GoPos::Control)
        }
        ExprKind::Block(block) => {
            if pos == GoPos::Value {
                Some("块作为子表达式".into())
            } else {
                go_block_unsupported(block, ctx, GoPos::Control)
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
            .and_then(|v| go_expr_unsupported(v, ctx, GoPos::Value)),
        ExprKind::Tuple(items) | ExprKind::Array(items) => items
            .iter()
            .find_map(|e| go_expr_unsupported(e, ctx, GoPos::Value)),
        ExprKind::ArrayRepeat { elem, count } => go_expr_unsupported(elem, ctx, GoPos::Value)
            .or_else(|| go_expr_unsupported(count, ctx, GoPos::Value)),
        ExprKind::Struct { fields, spread, .. } => {
            if spread.is_some() {
                return Some("结构体展开".into());
            }
            fields.iter().find_map(|f| {
                f.value
                    .as_ref()
                    .and_then(|v| go_expr_unsupported(v, ctx, GoPos::Value))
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
    }
}

fn go_else_unsupported(else_: &Expr, ctx: &CodegenContext) -> Option<String> {
    match &else_.kind {
        ExprKind::Block(block) => go_block_unsupported(block, ctx, GoPos::Control),
        ExprKind::If { .. } | ExprKind::IfLet { .. } => {
            go_expr_unsupported(else_, ctx, GoPos::Control)
        }
        _ => go_expr_unsupported(else_, ctx, GoPos::Value),
    }
}

fn go_method_needs_helper(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "and_then"
            | "filter"
            | "or"
            | "unwrap_or_else"
            | "unwrap_or"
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
            | "contains"
            | "contains_key"
            | "sort"
            | "reverse"
    )
}

fn go_pattern_unsupported(pat: &Pattern, ctx: &CodegenContext) -> Option<String> {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Rest | PatternKind::Literal(_) => None,
        PatternKind::Ident { sub: Some(sub), .. } => go_pattern_unsupported(sub, ctx),
        PatternKind::Ident { sub: None, .. } => None,
        PatternKind::Tuple { .. } => Some("元组模式".into()),
        PatternKind::Range { .. } => Some("范围模式".into()),
        PatternKind::Or(pats) => {
            if pats.iter().any(go_pattern_has_bind) {
                return Some("带绑定的 or 模式".into());
            }
            pats.iter().find_map(|p| go_pattern_unsupported(p, ctx))
        }
        PatternKind::Path(p) => {
            let last = p.last().name.as_str();
            if p.segments.len() == 1 && (last == "Ok" || last == "Err") {
                return Some("Result 模式".into());
            }
            if p.segments.len() >= 2 {
                let root = &p.segments[0].name;
                if root == "Result" {
                    return Some("Result 模式".into());
                }
            }
            None
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let last = path.last().name.as_str();
            if root == "Result" || last == "Ok" || last == "Err" {
                return Some("Result 模式".into());
            }
            if root == "Option" || last == "Some" || last == "None" {
                if elems.len() != 1 {
                    return Some("Option 模式载荷数量异常".into());
                }
                if !matches!(
                    &elems[0].kind,
                    PatternKind::Ident { .. } | PatternKind::Wildcard
                ) {
                    return Some("Option 模式的嵌套载荷".into());
                }
                return go_pattern_unsupported(&elems[0], ctx);
            }
            for elem in elems {
                if !matches!(
                    &elem.kind,
                    PatternKind::Ident { .. } | PatternKind::Wildcard
                ) {
                    return Some("元组变体模式的嵌套载荷".into());
                }
            }
            let _ = ctx;
            None
        }
        PatternKind::Struct { path, fields, .. } => {
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let last = path.last().name.as_str();
            if root == "Result" || last == "Ok" || last == "Err" {
                return Some("Result 模式".into());
            }
            for f in fields {
                if let Some(inner) = &f.pattern {
                    if !matches!(
                        &inner.kind,
                        PatternKind::Ident { .. } | PatternKind::Wildcard
                    ) {
                        return Some("结构体变体字段的嵌套模式".into());
                    }
                }
            }
            None
        }
    }
}

fn go_pattern_has_bind(pat: &Pattern) -> bool {
    match &pat.kind {
        PatternKind::Ident { .. } => true,
        PatternKind::TupleStruct { elems, .. } => elems.iter().any(go_pattern_has_bind),
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().any(go_pattern_has_bind)
        }
        PatternKind::Struct { fields, .. } => fields
            .iter()
            .any(|f| f.pattern.as_ref().is_some_and(go_pattern_has_bind)),
        PatternKind::Range { lo, hi, .. } => go_pattern_has_bind(lo) || go_pattern_has_bind(hi),
        PatternKind::Literal(_)
        | PatternKind::Path(_)
        | PatternKind::Wildcard
        | PatternKind::Rest => false,
    }
}

fn go_contract_body(f: &FnDef) -> String {
    format!(
        "\tpanic(\"dhv: {} 未翻译 — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译\")\n",
        f.name.name
    )
}

// ────────────────────────────────────────────────────────────────
// 运行期助手 / import 扫描
// ────────────────────────────────────────────────────────────────

#[derive(Default)]
struct GoScan {
    fmt: bool,
    os: bool,
    some: bool,
    pop: bool,
    vec_get: bool,
}

fn go_scan_body(body: &BlockExpr) -> GoScan {
    let mut scan = GoScan::default();
    for stmt in &body.stmts {
        go_scan_stmt(stmt, &mut scan);
    }
    if let Some(tail) = &body.tail {
        go_scan_expr(tail, &mut scan);
    }
    scan
}

fn go_scan_stmt(stmt: &Stmt, scan: &mut GoScan) {
    match stmt {
        Stmt::Let(l) => {
            if let Some(init) = &l.init {
                go_scan_expr(init, scan);
            }
        }
        Stmt::Expr { expr, .. } => go_scan_expr(expr, scan),
        Stmt::Item(_) | Stmt::Empty(_) => {}
    }
}

fn go_scan_expr(expr: &Expr, scan: &mut GoScan) {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::Native(_) => {}
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Assign { lhs, rhs }
        | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            go_scan_expr(lhs, scan);
            go_scan_expr(rhs, scan);
        }
        ExprKind::Unary { operand, .. } => go_scan_expr(operand, scan),
        ExprKind::Call { callee, args } => {
            if let ExprKind::Path(p) = &callee.kind {
                if p.last().name == "Some" {
                    scan.some = true;
                }
            }
            go_scan_expr(callee, scan);
            for a in args {
                go_scan_expr(a, scan);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            match method.name.as_str() {
                "pop" => scan.pop = true,
                "get" => scan.vec_get = true,
                "to_string" => scan.fmt = true,
                _ => {}
            }
            go_scan_expr(receiver, scan);
            for a in args {
                go_scan_expr(a, scan);
            }
        }
        ExprKind::Field { base, .. } => go_scan_expr(base, scan),
        ExprKind::Index { base, index } => {
            go_scan_expr(base, scan);
            go_scan_expr(index, scan);
        }
        ExprKind::Slice { base, range } => {
            go_scan_expr(base, scan);
            if let Some(lo) = &range.lo {
                go_scan_expr(lo, scan);
            }
            if let Some(hi) = &range.hi {
                go_scan_expr(hi, scan);
            }
        }
        ExprKind::Range(range) => {
            if let Some(lo) = &range.lo {
                go_scan_expr(lo, scan);
            }
            if let Some(hi) = &range.hi {
                go_scan_expr(hi, scan);
            }
        }
        ExprKind::Try(inner) | ExprKind::Await(inner) => go_scan_expr(inner, scan),
        ExprKind::Cast { expr: inner, .. } => go_scan_expr(inner, scan),
        ExprKind::Closure { body, .. } => go_scan_expr(body, scan),
        ExprKind::If { cond, then, else_ } => {
            go_scan_expr(cond, scan);
            go_scan_block(then, scan);
            if let Some(e) = else_ {
                go_scan_expr(e, scan);
            }
        }
        ExprKind::IfLet {
            expr: cond,
            then,
            else_,
            ..
        } => {
            go_scan_expr(cond, scan);
            go_scan_block(then, scan);
            if let Some(e) = else_ {
                go_scan_expr(e, scan);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            go_scan_expr(scrutinee, scan);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    go_scan_expr(g, scan);
                }
                go_scan_expr(&arm.body, scan);
            }
        }
        ExprKind::Loop { body, .. } | ExprKind::AsyncBlock { body, .. } => {
            go_scan_block(body, scan)
        }
        ExprKind::While { cond, body, .. } => {
            go_scan_expr(cond, scan);
            go_scan_block(body, scan);
        }
        ExprKind::WhileLet {
            expr: scrut, body, ..
        } => {
            go_scan_expr(scrut, scan);
            go_scan_block(body, scan);
        }
        ExprKind::For { iter, body, .. } => {
            go_scan_expr(iter, scan);
            go_scan_block(body, scan);
        }
        ExprKind::Block(block) => go_scan_block(block, scan),
        ExprKind::Break { value, .. } => {
            if let Some(v) = value {
                go_scan_expr(v, scan);
            }
        }
        ExprKind::Return(value) => {
            if let Some(v) = value {
                go_scan_expr(v, scan);
            }
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            for e in items {
                go_scan_expr(e, scan);
            }
        }
        ExprKind::ArrayRepeat { elem, count } => {
            go_scan_expr(elem, scan);
            go_scan_expr(count, scan);
        }
        ExprKind::Struct { fields, spread, .. } => {
            for f in fields {
                if let Some(v) = &f.value {
                    go_scan_expr(v, scan);
                }
            }
            if let Some(s) = spread {
                go_scan_expr(s, scan);
            }
        }
        ExprKind::Macro { path, .. } => match path.segments.last().map(|s| s.name.as_str()) {
            Some("format" | "println" | "print") => scan.fmt = true,
            Some("eprintln") => {
                scan.fmt = true;
                scan.os = true;
            }
            _ => {}
        },
        ExprKind::Continue { .. } => {}
    }
}

fn go_scan_block(block: &BlockExpr, scan: &mut GoScan) {
    for stmt in &block.stmts {
        go_scan_stmt(stmt, scan);
    }
    if let Some(tail) = &block.tail {
        go_scan_expr(tail, scan);
    }
}

fn go_helpers(scan: &GoScan, suffix: &str) -> String {
    if !scan.some && !scan.pop && !scan.vec_get {
        return String::new();
    }
    let mut out = String::from("// @dhv:generated — 运行期助手（不可手改，下次编译覆盖）\n");
    if scan.some {
        out.push_str(&format!(
            "func _dhvSome{suffix}[T any](v T) *T {{\n\treturn &v\n}}\n\n"
        ));
    }
    if scan.pop {
        out.push_str(&format!(
            "func _dhvPop{suffix}[T any](v *[]T) *T {{\n\tif len(*v) == 0 {{\n\t\treturn nil\n\t}}\n\tn := len(*v) - 1\n\tx := (*v)[n]\n\t*v = (*v)[:n]\n\treturn &x\n}}\n\n"
        ));
    }
    if scan.vec_get {
        out.push_str(&format!(
            "func _dhvVecGet{suffix}[T any](v []T, i int) *T {{\n\tif i < 0 || i >= len(v) {{\n\t\treturn nil\n\t}}\n\treturn &v[i]\n}}\n\n"
        ));
    }
    out
}

/// 文件级前置：import 与运行期助手必须在顶层声明之前（Go 不允许函数内 import）。
/// 逐文件扫描当前项（fn / impl 方法体），只生成真正用到的 import 与助手。
fn go_file_prelude(ctx: &CodegenContext, item: &Item) -> String {
    let mut scan = GoScan::default();
    let mut suffix = String::new();
    match item {
        Item::Fn(f) => {
            if let Some(body) = &f.body {
                if go_body_unsupported(body, ctx).is_none() {
                    scan = go_scan_body(body);
                    suffix = go_local(&f.name.name);
                }
            }
        }
        Item::Impl(imp) => {
            suffix = go_local(&go_type(&imp.self_ty));
            for ii in &imp.items {
                if let ImplItem::Fn(f) = ii {
                    if let Some(body) = &f.body {
                        if go_body_unsupported(body, ctx).is_none() {
                            scan.merge(&go_scan_body(body));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    let mut out = String::new();
    if scan.fmt || scan.os {
        out.push_str("import (\n");
        if scan.fmt {
            out.push_str("\t\"fmt\"\n");
        }
        if scan.os {
            out.push_str("\t\"os\"\n");
        }
        out.push_str(")\n\n");
    }
    out.push_str(&go_helpers(&scan, &suffix));
    out
}

impl GoScan {
    fn merge(&mut self, other: &GoScan) {
        self.fmt |= other.fmt;
        self.os |= other.os;
        self.some |= other.some;
        self.pop |= other.pop;
        self.vec_get |= other.vec_get;
    }
}

// ────────────────────────────────────────────────────────────────
// 语句块转译
// ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailMode {
    Return,
    Stmt,
}

fn emit_block_go(
    block: &BlockExpr,
    indent: usize,
    mode: TailMode,
    info: &GoInfo,
    suffix: &str,
) -> String {
    let pad = "\t".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let(l) => out.push_str(&emit_let_go(l, &pad, info, suffix)),
            Stmt::Expr { expr, .. } => out.push_str(&emit_stmt_expr_go(expr, indent, info, suffix)),
            Stmt::Empty(_) | Stmt::Item(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        match mode {
            TailMode::Return => out.push_str(&emit_tail_go(tail, indent, info, suffix)),
            TailMode::Stmt => {
                if go_control_expr(tail) {
                    out.push_str(&emit_stmt_expr_go(tail, indent, info, suffix));
                } else {
                    out.push_str(&emit_discard_go(tail, &pad, info, suffix));
                }
            }
        }
    }
    out
}

fn emit_let_go(l: &LetStmt, pad: &str, info: &GoInfo, suffix: &str) -> String {
    let name = match &l.pattern.kind {
        PatternKind::Ident { name, .. } => go_local(&name.name),
        _ => "bound".into(),
    };
    match &l.init {
        Some(init) => {
            let val = emit_expr_go(init, info, suffix);
            match &l.ty {
                // 声明的类型与字面量的默认类型一致时省略类型（staticcheck ST1023）
                Some(ty) if go_redundant_type(ty, init) => {
                    format!("{}var {} = {}\n", pad, name, val)
                }
                Some(ty) => format!("{}var {} {} = {}\n", pad, name, go_type(ty), val),
                None => format!("{}{} := {}\n", pad, name, val),
            }
        }
        None => match &l.ty {
            Some(ty) => format!("{}var {} {}\n", pad, name, go_type(ty)),
            None => format!("{}var {} any\n", pad, name),
        },
    }
}

/// 声明的类型与字面量的 Go 默认类型一致 → `var x T = lit` 里的 T 冗余（staticcheck ST1023）
fn go_redundant_type(ty: &Type, init: &Expr) -> bool {
    let ExprKind::Literal(lit) = &init.kind else {
        return false;
    };
    matches!(
        (go_type(ty).as_str(), &lit.kind),
        ("int", LiteralKind::Int { .. })
            | ("string", LiteralKind::Str { .. })
            | ("bool", LiteralKind::Bool(_))
            | ("float64", LiteralKind::Float { .. })
    )
}

fn emit_tail_go(expr: &Expr, indent: usize, info: &GoInfo, suffix: &str) -> String {
    let pad = "\t".repeat(indent);
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => emit_if_go(
            cond,
            then,
            else_.as_deref(),
            indent,
            TailMode::Return,
            info,
            suffix,
        ),
        ExprKind::IfLet {
            pattern,
            expr: scrut,
            then,
            else_,
        } => emit_iflet_go(
            pattern,
            scrut,
            then,
            else_.as_deref(),
            indent,
            TailMode::Return,
            info,
            suffix,
        ),
        ExprKind::Match { scrutinee, arms } => {
            emit_match_go(scrutinee, arms, indent, true, info, suffix)
        }
        ExprKind::Block(block) => emit_block_go(block, indent, TailMode::Return, info, suffix),
        ExprKind::Loop { .. }
        | ExprKind::While { .. }
        | ExprKind::WhileLet { .. }
        | ExprKind::For { .. } => emit_stmt_expr_go(expr, indent, info, suffix),
        _ => format!("{}return {}\n", pad, emit_expr_go(expr, info, suffix)),
    }
}

fn emit_discard_go(expr: &Expr, pad: &str, info: &GoInfo, suffix: &str) -> String {
    match &expr.kind {
        ExprKind::Call { .. } | ExprKind::MethodCall { .. } | ExprKind::Macro { .. } => {
            format!("{}{}\n", pad, emit_expr_go(expr, info, suffix))
        }
        ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. } => {
            format!("{}{}\n", pad, emit_expr_go(expr, info, suffix))
        }
        _ => format!("{}_ = {}\n", pad, emit_expr_go(expr, info, suffix)),
    }
}

fn emit_stmt_expr_go(expr: &Expr, indent: usize, info: &GoInfo, suffix: &str) -> String {
    let pad = "\t".repeat(indent);
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => emit_if_go(
            cond,
            then,
            else_.as_deref(),
            indent,
            TailMode::Stmt,
            info,
            suffix,
        ),
        ExprKind::IfLet {
            pattern,
            expr: scrut,
            then,
            else_,
        } => emit_iflet_go(
            pattern,
            scrut,
            then,
            else_.as_deref(),
            indent,
            TailMode::Stmt,
            info,
            suffix,
        ),
        ExprKind::Match { scrutinee, arms } => {
            emit_match_go(scrutinee, arms, indent, false, info, suffix)
        }
        ExprKind::While { cond, body, .. } => {
            let mut out = format!("{}for {} {{\n", pad, go_cond(cond, info, suffix));
            out.push_str(&emit_block_go(
                body,
                indent + 1,
                TailMode::Stmt,
                info,
                suffix,
            ));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::WhileLet {
            pattern,
            expr: scrut,
            body,
            ..
        } => emit_whilelet_go(pattern, scrut, body, indent, info, suffix),
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => {
            let name = match &pattern.kind {
                PatternKind::Ident { name, .. } => go_local(&name.name),
                _ => "_".into(),
            };
            let mut out = format!(
                "{}for _, {} := range {} {{\n",
                pad,
                name,
                emit_expr_go(iter, info, suffix)
            );
            out.push_str(&emit_block_go(
                body,
                indent + 1,
                TailMode::Stmt,
                info,
                suffix,
            ));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Loop { body, .. } => {
            let mut out = format!("{}for {{\n", pad);
            out.push_str(&emit_block_go(
                body,
                indent + 1,
                TailMode::Stmt,
                info,
                suffix,
            ));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Block(block) => {
            let mut out = format!("{}{{\n", pad);
            out.push_str(&emit_block_go(
                block,
                indent + 1,
                TailMode::Stmt,
                info,
                suffix,
            ));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Return(value) => match value {
            Some(v) => format!("{}return {}\n", pad, emit_expr_go(v, info, suffix)),
            None => format!("{}return\n", pad),
        },
        ExprKind::Break { .. } => format!("{}break\n", pad),
        ExprKind::Continue { .. } => format!("{}continue\n", pad),
        _ => emit_discard_go(expr, &pad, info, suffix),
    }
}

fn emit_if_go(
    cond: &Expr,
    then: &BlockExpr,
    else_: Option<&Expr>,
    indent: usize,
    mode: TailMode,
    info: &GoInfo,
    suffix: &str,
) -> String {
    let pad = "\t".repeat(indent);
    let mut out = format!("{}if {} {{\n", pad, go_cond(cond, info, suffix));
    out.push_str(&emit_block_go(then, indent + 1, mode, info, suffix));
    match else_ {
        Some(els) => match &els.kind {
            ExprKind::If {
                cond: c,
                then: t,
                else_: e,
            } => {
                out.push_str(&format!("{}}} else ", pad));
                let nested = emit_if_go(c, t, e.as_deref(), indent, mode, info, suffix);
                out.push_str(nested.trim_start_matches(&pad));
            }
            ExprKind::IfLet {
                pattern,
                expr: scrut,
                then: t,
                else_: e,
            } => {
                out.push_str(&format!("{}}} else ", pad));
                let nested =
                    emit_iflet_go(pattern, scrut, t, e.as_deref(), indent, mode, info, suffix);
                out.push_str(nested.trim_start_matches(&pad));
            }
            ExprKind::Block(block) => {
                out.push_str(&format!("{}}} else {{\n", pad));
                out.push_str(&emit_block_go(block, indent + 1, mode, info, suffix));
                out.push_str(&format!("{}}}\n", pad));
            }
            _ => {
                out.push_str(&format!("{}}} else {{\n", pad));
                let inner = "\t".repeat(indent + 1);
                match mode {
                    TailMode::Return => out.push_str(&format!(
                        "{}return {}\n",
                        inner,
                        emit_expr_go(els, info, suffix)
                    )),
                    TailMode::Stmt => {
                        out.push_str(&emit_discard_go(els, &inner, info, suffix));
                    }
                }
                out.push_str(&format!("{}}}\n", pad));
            }
        },
        None => out.push_str(&format!("{}}}\n", pad)),
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_iflet_go(
    pattern: &Pattern,
    scrut: &Expr,
    then: &BlockExpr,
    else_: Option<&Expr>,
    indent: usize,
    mode: TailMode,
    info: &GoInfo,
    suffix: &str,
) -> String {
    let pad = "\t".repeat(indent);
    let inner = "\t".repeat(indent + 1);
    let mut out = String::new();
    let scrut_str = emit_expr_go(scrut, info, suffix);
    match go_pattern_kind(pattern, &scrut_str, info, suffix) {
        GoPatKind::OptionSome(inner_name) => {
            out.push_str(&format!(
                "{}if _il_0 := {}; _il_0 != nil {{\n",
                pad, scrut_str
            ));
            if let Some(name) = inner_name {
                out.push_str(&format!("{}{} := *_il_0\n", inner, name));
            }
        }
        GoPatKind::OptionNone => {
            out.push_str(&format!(
                "{}if _il_0 := {}; _il_0 == nil {{\n",
                pad, scrut_str
            ));
        }
        GoPatKind::Variant(variant, binds) => {
            let bind_to = if binds.is_empty() { "_" } else { "_v" };
            out.push_str(&format!(
                "{}if {}, ok := {}.({}); ok {{\n",
                pad, bind_to, scrut_str, variant
            ));
            for b in &binds {
                out.push_str(&format!("{}{}\n", inner, b));
            }
        }
        GoPatKind::Bind(name) => {
            out.push_str(&format!("{}{{\n", pad));
            out.push_str(&format!("{}{} := {}\n", inner, name, scrut_str));
        }
        GoPatKind::Wildcard => {
            out.push_str(&format!("{}{{\n", pad));
        }
    }
    out.push_str(&emit_block_go(then, indent + 1, mode, info, suffix));
    match else_ {
        Some(els) => {
            out.push_str(&format!("{}}} else {{\n", pad));
            match &els.kind {
                ExprKind::Block(block) => {
                    out.push_str(&emit_block_go(block, indent + 1, mode, info, suffix));
                }
                _ => match mode {
                    TailMode::Return => out.push_str(&format!(
                        "{}return {}\n",
                        inner,
                        emit_expr_go(els, info, suffix)
                    )),
                    TailMode::Stmt => out.push_str(&emit_discard_go(els, &inner, info, suffix)),
                },
            }
            out.push_str(&format!("{}}}\n", pad));
        }
        None => out.push_str(&format!("{}}}\n", pad)),
    }
    out
}

fn emit_whilelet_go(
    pattern: &Pattern,
    scrut: &Expr,
    body: &BlockExpr,
    indent: usize,
    info: &GoInfo,
    suffix: &str,
) -> String {
    let pad = "\t".repeat(indent);
    let inner = "\t".repeat(indent + 1);
    let mut out = format!("{}for {{\n", pad);
    out.push_str(&format!(
        "{}_wl_0 := {}\n",
        inner,
        emit_expr_go(scrut, info, suffix)
    ));
    match go_pattern_kind(pattern, "_wl_0", info, suffix) {
        GoPatKind::OptionSome(name) => {
            out.push_str(&format!("{}if _wl_0 == nil {{\n", inner));
            out.push_str(&format!("{}	break\n", inner));
            out.push_str(&format!("{}}}\n", inner));
            if let Some(name) = name {
                out.push_str(&format!("{}{} := *_wl_0\n", inner, name));
            }
        }
        GoPatKind::OptionNone => {
            out.push_str(&format!("{}if _wl_0 != nil {{\n", inner));
            out.push_str(&format!("{}	break\n", inner));
            out.push_str(&format!("{}}}\n", inner));
        }
        GoPatKind::Variant(variant, binds) => {
            let bind_to = if binds.is_empty() { "_" } else { "_v" };
            out.push_str(&format!(
                "{}{}, ok := _wl_0.({})\n",
                inner, bind_to, variant
            ));
            out.push_str(&format!("{}if !ok {{\n", inner));
            out.push_str(&format!("{}	break\n", inner));
            out.push_str(&format!("{}}}\n", inner));
            for b in &binds {
                out.push_str(&format!("{}{}\n", inner, b));
            }
        }
        GoPatKind::Bind(name) => {
            out.push_str(&format!("{}{} := _wl_0\n", inner, name));
        }
        GoPatKind::Wildcard => {}
    }
    out.push_str(&emit_block_go(
        body,
        indent + 1,
        TailMode::Stmt,
        info,
        suffix,
    ));
    out.push_str(&format!("{}}}\n", pad));
    out
}

fn emit_match_go(
    scrutinee: &Expr,
    arms: &[MatchArm],
    indent: usize,
    as_return: bool,
    info: &GoInfo,
    suffix: &str,
) -> String {
    let pad = "\t".repeat(indent);
    let inner = "\t".repeat(indent + 1);
    let mut out = String::new();
    let scrut = emit_expr_go(scrutinee, info, suffix);
    let target = if go_is_place(scrutinee) {
        scrut
    } else {
        out.push_str(&format!("{}_scrut := {}\n", pad, scrut));
        "_scrut".to_string()
    };
    let variant_style = arms.iter().any(|a| go_pattern_is_variant(&a.pattern, info));
    if variant_style {
        out.push_str(&format!("{}switch _v := {}.(type) {{\n", pad, target));
        let mut has_default = false;
        for arm in arms {
            match &arm.pattern.kind {
                PatternKind::Wildcard => {
                    out.push_str(&format!("{}default:\n", pad));
                    has_default = true;
                }
                PatternKind::Ident { .. } => {
                    out.push_str(&format!("{}default:\n", pad));
                    has_default = true;
                }
                PatternKind::Path(p) => {
                    let variant = export_name(&p.last().name);
                    out.push_str(&format!("{}case {}:\n", pad, variant));
                }
                PatternKind::Struct { path, fields, .. } => {
                    let variant = export_name(&path.last().name);
                    out.push_str(&format!("{}case {}:\n", pad, variant));
                    for f in fields {
                        let field = export_capitalize(&f.name.name);
                        match &f.pattern {
                            Some(field_pat) => match &field_pat.kind {
                                PatternKind::Ident { name, .. } => {
                                    out.push_str(&format!(
                                        "{}{} := _v.{}\n",
                                        inner,
                                        go_local(&name.name),
                                        field
                                    ));
                                }
                                PatternKind::Wildcard => {}
                                _ => {}
                            },
                            None => out.push_str(&format!(
                                "{}{} := _v.{}\n",
                                inner,
                                go_local(&f.name.name),
                                field
                            )),
                        }
                    }
                }
                PatternKind::TupleStruct { path, elems, .. } => {
                    let variant = export_name(&path.last().name);
                    out.push_str(&format!("{}case {}:\n", pad, variant));
                    for (i, elem) in elems.iter().enumerate() {
                        if let PatternKind::Ident { name, .. } = &elem.kind {
                            out.push_str(&format!(
                                "{}{} := _v.Field{}\n",
                                inner,
                                go_local(&name.name),
                                i
                            ));
                        }
                    }
                }
                PatternKind::Or(pats) => {
                    let cases: Vec<String> = pats
                        .iter()
                        .map(|p| match &p.kind {
                            PatternKind::Path(path) => export_name(&path.last().name),
                            _ => String::from("_"),
                        })
                        .collect();
                    out.push_str(&format!("{}case {}:\n", pad, cases.join(", ")));
                }
                _ => {
                    out.push_str(&format!("{}default:\n", pad));
                    has_default = true;
                }
            }
            if as_return {
                out.push_str(&emit_arm_return_go(&arm.body, indent + 1, info, suffix));
            } else {
                out.push_str(&emit_discard_go(&arm.body, &inner, info, suffix));
            }
        }
        if !has_default {
            out.push_str(&format!("{}default:\n", pad));
            out.push_str(&format!("{}panic(\"dhv: match 未覆盖分支\")\n", inner));
        }
        out.push_str(&format!("{}}}\n", pad));
        return out;
    }
    let mut open = false;
    let mut wildcard = false;
    for arm in arms {
        let (cond, binds) = go_pattern_cond(&arm.pattern, &target, info, suffix);
        match &cond {
            Some(c) => {
                if open {
                    out.push_str(&format!("{}}} else if {} {{\n", pad, c));
                } else {
                    out.push_str(&format!("{}if {} {{\n", pad, c));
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
            out.push_str(&format!("{}{}\n", inner, b));
        }
        if as_return {
            out.push_str(&emit_arm_return_go(&arm.body, indent + 1, info, suffix));
        } else {
            out.push_str(&emit_discard_go(&arm.body, &inner, info, suffix));
        }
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
        out.push_str(&format!("{}panic(\"dhv: match 未覆盖分支\")\n", pad));
    }
    out
}

fn emit_arm_return_go(body: &Expr, indent: usize, info: &GoInfo, suffix: &str) -> String {
    let pad = "\t".repeat(indent);
    match &body.kind {
        ExprKind::Block(block) => emit_block_go(block, indent, TailMode::Return, info, suffix),
        ExprKind::If { .. } | ExprKind::IfLet { .. } | ExprKind::Match { .. } => {
            emit_tail_go(body, indent, info, suffix)
        }
        _ => format!("{}return {}\n", pad, emit_expr_go(body, info, suffix)),
    }
}

fn go_is_place(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Path(_) => true,
        ExprKind::Field { base, .. } => go_is_place(base),
        ExprKind::Index { base, .. } => go_is_place(base),
        ExprKind::Unary {
            op: UnaryOp::Deref,
            operand,
        } => go_is_place(operand),
        _ => false,
    }
}

// ────────────────────────────────────────────────────────────────
// 模式 → Go 形态
// ────────────────────────────────────────────────────────────────

enum GoPatKind {
    OptionSome(Option<String>),
    OptionNone,
    Variant(String, Vec<String>),
    Bind(String),
    Wildcard,
}

fn go_pattern_kind(pat: &Pattern, _scrut: &str, info: &GoInfo, _suffix: &str) -> GoPatKind {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Rest => GoPatKind::Wildcard,
        PatternKind::Ident { name, .. } => GoPatKind::Bind(go_local(&name.name)),
        PatternKind::Path(p) => {
            let last = p.last().name.as_str();
            let root = p.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option =
                root == "Option" || (p.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option && last == "None" {
                return GoPatKind::OptionNone;
            }
            if is_option && last == "Some" {
                return GoPatKind::OptionSome(None);
            }
            if info.variants.contains(last) {
                return GoPatKind::Variant(export_name(last), Vec::new());
            }
            GoPatKind::Variant(export_name(last), Vec::new())
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let last = path.last().name.as_str();
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option = root == "Option"
                || (path.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option && last == "Some" {
                let name = elems.first().and_then(|p| match &p.kind {
                    PatternKind::Ident { name, .. } if name.name != "_" => {
                        Some(go_local(&name.name))
                    }
                    _ => None,
                });
                return GoPatKind::OptionSome(name);
            }
            let mut binds = Vec::new();
            for (i, elem) in elems.iter().enumerate() {
                if let PatternKind::Ident { name, .. } = &elem.kind {
                    binds.push(format!("{} := _v.Field{}", go_local(&name.name), i));
                }
            }
            GoPatKind::Variant(export_name(last), binds)
        }
        PatternKind::Struct { path, fields, .. } => {
            let mut binds = Vec::new();
            for f in fields {
                let field = export_capitalize(&f.name.name);
                match &f.pattern {
                    Some(field_pat) => match &field_pat.kind {
                        PatternKind::Ident { name, .. } => {
                            binds.push(format!("{} := _v.{}", go_local(&name.name), field));
                        }
                        PatternKind::Wildcard => {
                            binds.push(format!("{} := _v.{}", field, field));
                        }
                        _ => {}
                    },
                    None => {
                        binds.push(format!("{} := _v.{}", go_local(&f.name.name), field));
                    }
                }
            }
            GoPatKind::Variant(export_name(&path.last().name), binds)
        }
        _ => GoPatKind::Wildcard,
    }
}

fn go_pattern_is_variant(pat: &Pattern, info: &GoInfo) -> bool {
    match &pat.kind {
        PatternKind::Struct { path, .. } | PatternKind::TupleStruct { path, .. } => {
            let last = path.last().name.as_str();
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            root != "Option" && info.variants.contains(last)
        }
        PatternKind::Path(p) => {
            let last = p.last().name.as_str();
            info.variants.contains(last)
        }
        PatternKind::Or(pats) => pats.iter().any(|p| go_pattern_is_variant(p, info)),
        _ => false,
    }
}

fn go_pattern_cond(
    pat: &Pattern,
    scrut: &str,
    info: &GoInfo,
    _suffix: &str,
) -> (Option<String>, Vec<String>) {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Rest => (None, Vec::new()),
        PatternKind::Ident { name, .. } => {
            (None, vec![format!("{} := {}", go_local(&name.name), scrut)])
        }
        PatternKind::Literal(lit) => (
            Some(format!("{} == {}", scrut, go_literal(lit))),
            Vec::new(),
        ),
        PatternKind::Path(p) => {
            let last = p.last().name.as_str();
            let root = p.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option =
                root == "Option" || (p.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option && last == "None" {
                return (Some(format!("{} == nil", scrut)), Vec::new());
            }
            if is_option && last == "Some" {
                return (Some(format!("{} != nil", scrut)), Vec::new());
            }
            if info.variants.contains(last) {
                return (Some(format!("_ = {}", scrut)), Vec::new());
            }
            (
                Some(format!("{} == {}", scrut, export_name(last))),
                Vec::new(),
            )
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let last = path.last().name.as_str();
            let root = path.segments.first().map(|s| s.name.as_str()).unwrap_or("");
            let is_option = root == "Option"
                || (path.segments.len() == 1 && (last == "Some" || last == "None"));
            if is_option && last == "Some" {
                let binds = elems
                    .first()
                    .map(|p| match &p.kind {
                        PatternKind::Ident { name, .. } if name.name != "_" => {
                            vec![format!("{} := *{}", go_local(&name.name), scrut)]
                        }
                        _ => Vec::new(),
                    })
                    .unwrap_or_default();
                return (Some(format!("{} != nil", scrut)), binds);
            }
            let mut binds = Vec::new();
            for (i, elem) in elems.iter().enumerate() {
                if let PatternKind::Ident { name, .. } = &elem.kind {
                    binds.push(format!("{} := {}.Field{}", go_local(&name.name), scrut, i));
                }
            }
            (Some(format!("_ = {}", scrut)), binds)
        }
        PatternKind::Struct {
            fields, path: _, ..
        } => {
            let mut binds = Vec::new();
            for f in fields {
                let field = export_capitalize(&f.name.name);
                match &f.pattern {
                    Some(field_pat) => match &field_pat.kind {
                        PatternKind::Ident { name, .. } => {
                            binds.push(format!("{} := {}.{}", go_local(&name.name), scrut, field));
                        }
                        PatternKind::Wildcard => {
                            binds.push(format!("{} := {}.{}", field, scrut, field));
                        }
                        _ => {}
                    },
                    None => {
                        binds.push(format!("{} := {}.{}", go_local(&f.name.name), scrut, field));
                    }
                }
            }
            (Some(format!("_ = {}", scrut)), binds)
        }
        PatternKind::Tuple { .. } => (None, Vec::new()),
        PatternKind::Or(pats) => {
            let mut conds = Vec::new();
            let mut binds = Vec::new();
            for p in pats {
                let (c, mut b) = go_pattern_cond(p, scrut, info, _suffix);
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

// ────────────────────────────────────────────────────────────────
// 表达式转译
// ────────────────────────────────────────────────────────────────

fn emit_expr_go(expr: &Expr, info: &GoInfo, suffix: &str) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => go_literal(lit),
        ExprKind::Path(p) => go_path_expr(p, info),
        ExprKind::Binary { op, lhs, rhs } => format!(
            "({} {} {})",
            emit_expr_go(lhs, info, suffix),
            go_binary_op(op),
            emit_expr_go(rhs, info, suffix)
        ),
        ExprKind::Unary { op, operand } => {
            let e = emit_expr_go(operand, info, suffix);
            match op {
                UnaryOp::Neg => format!("-{}", e),
                UnaryOp::Not => format!("!{}", e),
                UnaryOp::Deref => format!("(*{})", e),
                UnaryOp::Ref | UnaryOp::RefMut => format!("&{}", e),
            }
        }
        ExprKind::Call { callee, args } => {
            let rendered: Vec<String> = args
                .iter()
                .map(|a| emit_expr_go(a, info, suffix))
                .collect();
            if let ExprKind::Path(p) = &callee.kind {
                let last = p.last().name.as_str();
                if last == "Some" {
                    return format!("_dhvSome{}({})", suffix, rendered.join(", "));
                }
                if last == "None" {
                    return String::from("nil");
                }
                if p.segments.len() == 2
                    && p.segments[0].name == "String"
                    && p.segments[1].name == "from"
                {
                    return rendered
                        .first()
                        .cloned()
                        .unwrap_or_else(|| String::from("\"\""));
                }
                return format!("{}({})", go_local(last), rendered.join(", "));
            }
            format!(
                "{}({})",
                emit_expr_go(callee, info, suffix),
                rendered.join(", ")
            )
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            let recv = emit_expr_go(receiver, info, suffix);
            let a: Vec<String> = args
                .iter()
                .map(|x| emit_expr_go(x, info, suffix))
                .collect();
            go_std_method(&recv, &method.name, &a, receiver, suffix)
        }
        ExprKind::Field { base, field } => {
            let f = match field {
                FieldIndex::Named(id) => export_name(&id.name),
                FieldIndex::Index(i, _) => format!("Field{}", i),
            };
            format!("{}.{}", emit_expr_go(base, info, suffix), f)
        }
        ExprKind::Index { base, index } => format!(
            "{}[{}]",
            emit_expr_go(base, info, suffix),
            emit_expr_go(index, info, suffix)
        ),
        ExprKind::Slice { base, range } => {
            let base_str = emit_expr_go(base, info, suffix);
            let lo = range
                .lo
                .as_ref()
                .map(|e| emit_expr_go(e, info, suffix))
                .unwrap_or_default();
            let hi = range
                .hi
                .as_ref()
                .map(|e| emit_expr_go(e, info, suffix))
                .unwrap_or_default();
            if range.inclusive && !hi.is_empty() {
                format!("{}[{}:{}+1]", base_str, lo, hi)
            } else if hi.is_empty() {
                format!("{}[{}:]", base_str, lo)
            } else {
                format!("{}[{}:{}]", base_str, lo, hi)
            }
        }
        ExprKind::Assign { lhs, rhs } => format!(
            "{} = {}",
            emit_expr_go(lhs, info, suffix),
            emit_expr_go(rhs, info, suffix)
        ),
        ExprKind::CompoundAssign { op, lhs, rhs } => format!(
            "{} {}= {}",
            emit_expr_go(lhs, info, suffix),
            go_binary_op(op),
            emit_expr_go(rhs, info, suffix)
        ),
        ExprKind::If { .. } | ExprKind::IfLet { .. } | ExprKind::Match { .. } => {
            String::from("/* control-flow expression */")
        }
        ExprKind::Loop { .. } | ExprKind::While { .. } | ExprKind::WhileLet { .. }
        | ExprKind::For { .. } => String::from("/* loop expression */"),
        ExprKind::Closure { .. } => String::from("/* closure */"),
        ExprKind::Return(value) => match value {
            Some(v) => format!("return {}", emit_expr_go(v, info, suffix)),
            None => String::from("return"),
        },
        ExprKind::Break { value, .. } => match value {
            Some(v) => format!("break /* {} */", emit_expr_go(v, info, suffix)),
            None => String::from("break"),
        },
        ExprKind::Continue { .. } => String::from("continue"),
        ExprKind::Array(elems) => format!(
            "[]any{{{}}}",
            elems
                .iter()
                .map(|e| emit_expr_go(e, info, suffix))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ExprKind::ArrayRepeat { elem, count } => format!(
            "func() []any {{ out := make([]any, {}); for i := range out {{ out[i] = {} }}; return out }}()",
            emit_expr_go(count, info, suffix),
            emit_expr_go(elem, info, suffix)
        ),
        ExprKind::Struct {
            path,
            fields,
            spread,
        } => {
            let name = export_name(&path.last().name);
            let fields_str = fields
                .iter()
                .map(|f| {
                    let fname = match &f.name {
                        FieldIndex::Named(id) => export_name(&id.name),
                        FieldIndex::Index(i, _) => format!("Field{}", i),
                    };
                    let val = f
                        .value
                        .as_ref()
                        .map(|v| emit_expr_go(v, info, suffix))
                        .unwrap_or_else(|| fname.clone());
                    format!("{}: {}", fname, val)
                })
                .collect::<Vec<_>>()
                .join(", ");
            let spread_str = if spread.is_some() {
                String::from(", /* .. */")
            } else {
                String::new()
            };
            format!("{}{{{}{} }}", name, fields_str, spread_str)
        }
        ExprKind::Tuple(elems) => format!(
            "[]any{{{}}}",
            elems
                .iter()
                .map(|e| emit_expr_go(e, info, suffix))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ExprKind::Block(block) => {
            let mut out = String::from("func() any {\n");
            out.push_str(&emit_block_go(
                block,
                1,
                TailMode::Return,
                info,
                suffix,
            ));
            out.push_str("}()");
            out
        }
        ExprKind::AsyncBlock { body, .. } => {
            let mut out = String::from("func() any {\n");
            out.push_str(&emit_block_go(
                body,
                1,
                TailMode::Return,
                info,
                suffix,
            ));
            out.push_str("}()");
            out
        }
        ExprKind::Range(_) => String::from("/* range */"),
        ExprKind::Try(inner) => emit_expr_go(inner, info, suffix),
        ExprKind::Await(inner) => format!("(<-{})", emit_expr_go(inner, info, suffix)),
        ExprKind::Cast { expr, ty } => {
            format!("{}({})", go_type(ty), emit_expr_go(expr, info, suffix))
        }
        ExprKind::Macro { path, args, .. } => {
            let name = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
            let groups = go_split_top_commas(&args.tokens);
            let mut rendered: Vec<String> = groups.iter().map(|g| go_tokens(g)).collect();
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
            match (name, fmt) {
                ("format", Some(f)) => format!(
                    "fmt.Sprintf({}{})",
                    go_str_lit(&go_format_string(&f)),
                    if rendered.is_empty() {
                        String::new()
                    } else {
                        format!(", {}", rendered.join(", "))
                    }
                ),
                ("println", _) => format!("fmt.Println({})", rendered.join(", ")),
                ("print", _) => format!("fmt.Print({})", rendered.join(", ")),
                ("eprintln", _) => format!("fmt.Fprintln(os.Stderr, {})", rendered.join(", ")),
                ("dbg", _) => rendered.join(", "),
                ("vec", _) => format!("[]any{{{}}}", rendered.join(", ")),
                (name, _) => format!(
                    "func() any {{ panic(\"dhv: 宏 {} 未翻译\") }}()",
                    name
                ),
            }
        }
        ExprKind::Native(block) => block.code.trim().to_string(),
    }
}

fn go_path_expr(p: &Path, info: &GoInfo) -> String {
    let last = p.last().name.as_str();
    if p.segments.len() == 1 {
        return match last {
            "None" => String::from("nil"),
            "self" => String::from("self"),
            "true" => String::from("true"),
            "false" => String::from("false"),
            _ if info.variants.contains(last) => format!("{}{{}}", export_name(last)),
            _ => go_local(last),
        };
    }
    let root = p.segments.first().map(|s| s.name.as_str()).unwrap_or("");
    if root == "Option" && last == "None" {
        return String::from("nil");
    }
    if info.variants.contains(last) {
        return format!("{}{{}}", export_name(last));
    }
    export_name(last)
}

fn go_std_method(recv: &str, name: &str, args: &[String], receiver: &Expr, suffix: &str) -> String {
    let a0 = || args.first().map(|s| s.as_str()).unwrap_or("");
    match name {
        "len" | "size" => format!("int64(len({}))", recv),
        "is_empty" | "empty" => format!("len({}) == 0", recv),
        "push" | "push_back" => format!("{}.append({})", recv, a0()),
        "pop" => format!("_dhvPop{}(&{})", suffix, recv),
        "get" => format!("_dhvVecGet{}({}, int({}))", suffix, recv, a0()),
        "clone" => recv.to_string(),
        "to_string" => match &receiver.kind {
            ExprKind::Literal(lit) => match &lit.kind {
                LiteralKind::Str { value, .. } => go_str_lit(value),
                _ => format!("fmt.Sprintf(\"%v\", {})", recv),
            },
            _ => format!("fmt.Sprintf(\"%v\", {})", recv),
        },
        "unwrap" => format!("(*{})", recv),
        _ => {
            if args.is_empty() {
                format!("{}.{}()", recv, go_local(name))
            } else {
                format!("{}.{}({})", recv, go_local(name), args.join(", "))
            }
        }
    }
}

/// fmt 格式串：HSL `{}` / `{:?}` → Go `%v`（字面 `%` 转义为 `%%`）
fn go_format_string(fmt: &str) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut spec = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    spec.push(c);
                }
                if let Some(rest) = spec.strip_prefix(':') {
                    if let Some(prec) = rest.strip_suffix('f') {
                        if !prec.is_empty() && prec.chars().all(|c| c.is_ascii_digit()) {
                            out.push_str(&format!("%.{}f", prec));
                            continue;
                        }
                    }
                }
                out.push_str("%v");
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out
}

/// token 树按顶层逗号切成实参组
fn go_split_top_commas(tokens: &[TokenTree]) -> Vec<Vec<TokenTree>> {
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

/// token 树 → Go 实参文本（包括 HSL 惯用法 `.len()` → `len(...)`）
fn go_tokens(tokens: &[TokenTree]) -> String {
    let mut out = String::new();
    let mut prev = String::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some(rendered) = go_tokens_transform(tokens, &mut i) {
            if !out.is_empty() && !matches!(prev.as_str(), "(" | "[" | "." | "") {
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
                (format!("{o}{}{c}", go_tokens(tokens)), true)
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

fn go_tokens_transform(tokens: &[TokenTree], i: &mut usize) -> Option<String> {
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
    // recv . len ( ) → int64(len(recv))
    if let (Some(recv), Some("."), Some("len"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_ident(*i + 2),
        peek_paren(*i + 3),
    ) {
        if inner.is_empty() {
            *i += 4;
            return Some(format!("int64(len({}))", go_local(recv)));
        }
    }
    // recv . to_string ( ) → recv（字符串语境）
    if let (Some(recv), Some("."), Some("to_string"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_ident(*i + 2),
        peek_paren(*i + 3),
    ) {
        if inner.is_empty() {
            *i += 4;
            return Some(go_local(recv));
        }
    }
    // String :: from ( ... ) → 参数本身
    if let (Some("String"), Some(":"), Some(":"), Some("from"), Some(inner)) = (
        peek_ident(*i),
        peek_punct(*i + 1),
        peek_punct(*i + 2),
        peek_ident(*i + 3),
        peek_paren(*i + 4),
    ) {
        *i += 5;
        return Some(go_tokens(inner));
    }
    // Some ( ... ) → _dhvSome(...)（宏实参里无法带入文件级后缀，用内联指针）
    if let (Some("Some"), Some(inner)) = (peek_ident(*i), peek_paren(*i + 1)) {
        *i += 2;
        return Some(format!("_dhvSome({})", go_tokens(inner)));
    }
    if peek_ident(*i) == Some("None") {
        *i += 1;
        return Some(String::from("nil"));
    }
    None
}

/// Go 的控制条件去掉整个表达式外层的冗余括号（gofmt 会重写 `if (a > b) {`）
fn go_cond(expr: &Expr, info: &GoInfo, suffix: &str) -> String {
    let rendered = emit_expr_go(expr, info, suffix);
    if rendered.starts_with('(') && rendered.ends_with(')') {
        rendered[1..rendered.len() - 1].to_string()
    } else {
        rendered
    }
}

fn go_binary_op(op: &BinaryOp) -> &'static str {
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

fn go_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        LiteralKind::Str { value, .. } => go_str_lit(value),
        LiteralKind::Char(c) => format!("'{}'", c),
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => value.to_string(),
    }
}

fn go_str_lit(s: &str) -> String {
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
