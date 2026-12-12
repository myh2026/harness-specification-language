// ============================================================================
// dhv/src/codegen/contract_tier/shell.rs — 契约层 · Shell / 统计语言组
// ----------------------------------------------------------------------------
// Bash / PowerShell / R / Groovy。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / implDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的
// 文件级前导与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言
// 回落到旧 contract.rs 模板。
//
// 文件级前导（emitFile 的对齐点）：bash 的 shebang 必须是首行（shellcheck SC2148）；
// powershell 的 UTF-8 BOM（PSScriptAnalyzer PSUseBOMForUnicodeEncodedFile）写在
// preamble 里 —— 格式化器的 stdin 回写路径按「before 是否带 BOM」保留它。
// 四种语言都是动态语言：跨文件不生成 import（与 dhv-ts 金标准一致）。
//
// 与 decls.ts 的有意偏差只有一处：R 的运行期标签构造函数拆成多行（decls.ts 把四条语句
// 用 `;` 串成一行，lintr 默认集的 semicolon_linter 直接报错 —— 这是生成物的硬门禁）。
// graph 的尺度行同理：scale 是文件级 CodegenContext 信息，契约层的 Cx 取不到，
// 注释里两种尺度并列写明（dhv-ts 按 ctx.scale 二选一）。
// ============================================================================

use super::{fn_header, lower1, pattern_name, snake_upper, Cx, Emitted, FnLike};
use crate::ast::{
    ConstDef, EnumDef, ExprKind, FieldDef, GraphDef, GraphStmt, ImplDef, Item, LiteralKind,
    NodeDecl, ParamKind, Stmt, StructDef, StructKind, TraitDef, TraitItem, Type, TypeAliasDef,
};

/// 本组已移植的语言
pub(super) const LANGS: &[&str] = &["bash", "powershell", "r", "groovy"];

/// 投射一个逻辑项：围栏外的文件级前导 / 收尾 + 围栏内的声明正文
pub(super) fn emit_item(cx: &Cx, item: &Item) -> Result<Emitted, String> {
    let mut out: Vec<String> = Vec::new();
    match item {
        Item::Struct(d) => struct_decl(cx, d, &mut out),
        Item::Enum(d) => enum_decl(cx, d, &mut out),
        Item::Trait(d) => trait_decl(cx, d, &mut out),
        Item::Impl(d) => impl_decl(cx, d, &mut out),
        Item::Fn(f) => fn_decl(cx, f, false, None, &mut out),
        Item::Const(d) => const_decl(cx, d, &mut out),
        Item::TypeAlias(d) => typealias_decl(cx, d, &mut out),
        Item::Graph(d) => graph_decl(cx, d, &mut out),
        // 其余项（macro_rules 等）：与 decls.ts 的 emitItem default 同口径 —— 注释说明不投射
        other => out.push(cx.cline(&format!(
            "(dhv: {} {} 不投射为代码)",
            item_kind(other),
            other.name().map_or("?", |n| n.name.as_str())
        ))),
    }
    Ok(Emitted {
        preamble: preamble(cx),
        body: out.join("\n"),
        postscript: String::new(),
    })
}

/// 文件级前导：语言强制最先出现的内容（围栏之外）
fn preamble(cx: &Cx) -> String {
    match cx.id() {
        // bash：shebang 必须是首行（shellcheck SC2148 实测：无 shebang 时不做 shell 相关检查）
        "bash" => "#!/usr/bin/env bash\n\n".to_string(),
        // PowerShell 5.1 以 BOM 判定 UTF-8（中文注释会按 ANSI 解码，PSUseBOMForUnicodeEncodedFile
        // 同样要求 BOM）；BOM 属于「语言强制最先出现的字节」，与 php 的 `<?php` 同一个位置
        "powershell" => "\u{feff}".to_string(),
        _ => String::new(),
    }
}

fn item_kind(item: &Item) -> &'static str {
    match item {
        Item::Struct(_) => "struct",
        Item::Enum(_) => "enum",
        Item::Trait(_) => "trait",
        Item::Impl(_) => "impl",
        Item::Fn(_) => "fn",
        Item::Const(_) => "const",
        Item::TypeAlias(_) => "type alias",
        Item::Graph(_) => "graph",
        Item::StaticResource(_) => "static/block",
        Item::Import(_) => "import",
        Item::Export(_) => "export",
        Item::MacroRules(_) => "macro_rules",
        Item::MacroCall { .. } => "macro call",
    }
}

// ---------------------------------------------------------------------------
// 字段表
// ---------------------------------------------------------------------------

/// 结构体的具名字段（与 dhv-ts 的 StructDef.fields 同口径：元组字段不进声明表）
fn named_fields(kind: &StructKind) -> Vec<(String, Type)> {
    match kind {
        StructKind::Named(fields) => fields.iter().map(field_pair).collect(),
        StructKind::Tuple(_) | StructKind::Unit => Vec::new(),
    }
}

/// 枚举变体字段：具名直出；元组变体合成 f0/f1…（与 decls.ts 的 variantFields 同规则）
fn payload_fields(kind: &StructKind) -> Vec<(String, Type)> {
    match kind {
        StructKind::Named(fields) => fields.iter().map(field_pair).collect(),
        StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(i, f)| (format!("f{i}"), f.ty.clone()))
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

fn field_pair(f: &FieldDef) -> (String, Type) {
    let name = f
        .name
        .as_ref()
        .map_or_else(|| "arg".into(), |n| n.name.clone());
    (name, f.ty.clone())
}

/// `name: type` 列表（注释契约 / 负载展示共用）
fn typed_list(cx: &Cx, fields: &[(String, Type)]) -> String {
    fields
        .iter()
        .map(|(name, ty)| format!("{name}: {}", cx.ty(ty)))
        .collect::<Vec<_>>()
        .join(", ")
}

// ============================================================================
// struct
// ============================================================================

fn struct_decl(cx: &Cx, d: &StructDef, out: &mut Vec<String>) {
    let name = &d.name.name;
    let fields = named_fields(&d.kind);
    match cx.id() {
        // R：结构体 = 构造函数 + class 标签（S3 风格）
        "r" => {
            let args = fields
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("{} <- function({args}) {{", lower1(name)));
            let pairs = fields
                .iter()
                .map(|(n, _)| format!("{n} = {n}"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("  out <- list({pairs})"));
            out.push(format!("  class(out) <- \"{name}\""));
            out.push("  return(out)".to_string());
            out.push("}".to_string());
        }
        // Groovy：@Canonical 生成构造器 / equals / hashCode / toString
        "groovy" => {
            out.push("@groovy.transform.Canonical".to_string());
            out.push(format!("class {name} {{"));
            for (field, ty) in &fields {
                out.push(format!("    {} {field}", cx.ty(ty)));
            }
            out.push("}".to_string());
        }
        // bash / powershell：注释契约（无静态结构体）
        _ => {
            out.push(cx.cline(&format!("struct {name} {{ {} }}", typed_list(cx, &fields))));
            out.push(cx.cline(&format!(
                "（{} 无静态结构体：按运行期约定使用）",
                cx.lang.name
            )));
        }
    }
}

// ============================================================================
// enum（和类型）
// ============================================================================

fn enum_decl(cx: &Cx, d: &EnumDef, out: &mut Vec<String>) {
    let name = &d.name.name;
    out.push(cx.cline(&format!(
        "enum {name}（HSL 和类型）— {} 契约:",
        cx.lang.name
    )));
    for v in &d.variants {
        let fields = payload_fields(&v.fields);
        let payload = if fields.is_empty() {
            String::new()
        } else {
            format!(" {{ {} }}", typed_list(cx, &fields))
        };
        out.push(cx.cline(&format!("  | {}{payload}", v.name.name)));
    }
    // 运行期标签约定（与 decls.ts 的 taggedUnionFallback 同口径）
    out.push(cx.cline("运行期约定：值携带 kind 标签（字符串）+ 负载字段"));
    match cx.id() {
        "powershell" => {
            out.push(format!("function New-{name} {{"));
            out.push("    param([string]$Kind, [hashtable]$Fields = @{})".to_string());
            out.push("    $Fields['kind'] = $Kind; return [PSCustomObject]$Fields".to_string());
            out.push("}".to_string());
            for v in &d.variants {
                if payload_fields(&v.fields).is_empty() {
                    out.push(format!(
                        "${} = New-{name} -Kind '{}'",
                        snake_upper(&v.name.name),
                        v.name.name
                    ));
                }
            }
        }
        "bash" => {
            let mk = format!("{}_variant", lower1(name));
            for v in &d.variants {
                let payload = payload_fields(&v.fields)
                    .iter()
                    .map(|(f, _)| format!(" {f}=$1"))
                    .collect::<Vec<_>>()
                    .join("");
                out.push(format!(
                    "{mk}_{}() {{ echo \"kind={}{payload}\"; }}",
                    lower1(&v.name.name),
                    v.name.name
                ));
            }
        }
        "r" => {
            // 每条语句独占一行：lintr 的 semicolon_linter 是默认集
            out.push(format!(
                "{}_variant <- function(kind, ...) {{",
                lower1(name)
            ));
            out.push("  out <- list(...)".to_string());
            out.push("  out$kind <- kind".to_string());
            out.push(format!("  class(out) <- \"{name}\""));
            out.push("  return(out)".to_string());
            out.push("}".to_string());
        }
        // groovy：无运行期标签脚手架（decls.ts 的 taggedUnionFallback 没有 groovy 分支）
        _ => {}
    }
}

// ============================================================================
// trait
// ============================================================================

fn trait_decl(cx: &Cx, d: &TraitDef, out: &mut Vec<String>) {
    out.push(cx.cline(&format!("trait {}（HSL trait）— 方法契约:", d.name.name)));
    for item in &d.items {
        match item {
            TraitItem::FnSig(f) => out.push(cx.cline(&method_contract(cx, f))),
            TraitItem::Fn(f) => out.push(cx.cline(&method_contract(cx, f))),
            // 关联常量 / 类型别名不在方法契约行里（与 decls.ts 的 methods 过滤同口径）
            TraitItem::Const(_) | TraitItem::TypeAlias(_) => {}
        }
    }
}

/// trait 方法：`  · name(param: T, …) -> R`
fn method_contract(cx: &Cx, f: &impl FnLike) -> String {
    let params = f
        .params()
        .iter()
        .filter(|p| !matches!(p.kind, ParamKind::Self_(_)))
        .map(|p| {
            let name = match &p.kind {
                ParamKind::Pattern(pat) => pattern_name(pat).unwrap_or_else(|| "arg".into()),
                ParamKind::Self_(_) => "self".into(),
            };
            format!("{name}: {}", cx.ty(&p.ty))
        })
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

fn impl_decl(cx: &Cx, d: &ImplDef, out: &mut Vec<String>) {
    let type_name = type_path_text(&d.self_ty);
    let trait_note = d
        .trait_ty
        .as_ref()
        .map(|t| format!(" for {}", type_path_text(t)))
        .unwrap_or_default();
    out.push(cx.cline(&format!("impl {type_name}{trait_note} — 方法:")));
    let methods = d
        .items
        .iter()
        .filter_map(|it| match it {
            crate::ast::ImplItem::Fn(f) => Some(f),
            _ => None,
        })
        .collect::<Vec<_>>();
    for m in &methods {
        out.push(cx.cline(&format!("  · {}（见围栏 HSL 源）", m.name.name)));
    }
    // 动态语言没有方法宿主：impl 方法按自由函数投射（与 decls.ts 的 implDecl default 同口径）
    for m in &methods {
        fn_decl(cx, *m, false, Some(&type_name), out);
    }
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

fn fn_decl(
    cx: &Cx,
    f: &impl FnLike,
    is_method: bool,
    self_type: Option<&str>,
    out: &mut Vec<String>,
) {
    let header = fn_header(cx, f, is_method, self_type.unwrap_or("Self"));
    // 桩体的项名：方法带类型前缀（与 decls.ts 的 fenceName 同规则）
    let what = match self_type {
        Some(t) => format!("{t}_{}", f.name().name),
        None => f.name().name.clone(),
    };
    let what = format!("{what} 未翻译");
    match cx.id() {
        // bash：`name() { … }`（形参不带类型；契约桩先 echo 到 stderr 再 return 1）
        "bash" => {
            out.push(header.head);
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        // powershell：函数头 + 首条语句 `param(...)`，类型约束必须带方括号
        "powershell" => {
            out.push(header.head);
            out.push(format!("    param({})", cx.params(f)));
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        // R：`name <- function(args) { … }`（styler / lintr 口径的 2 空格缩进）
        "r" => {
            out.push(format!("{} {{", header.head));
            out.push(cx.unimpl("  ", &what, None));
            out.push("}".to_string());
        }
        // groovy：返回类型缺失时是 `def name(args) { … }`（函数名 camelCase）
        "groovy" => {
            out.push(format!("{}{} {{", header.head, header.ret));
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        _ => {}
    }
}

// ============================================================================
// const / typealias
// ============================================================================

fn const_decl(cx: &Cx, d: &ConstDef, out: &mut Vec<String>) {
    let ty = cx.ty(&d.ty);
    let val = expr_lit_text(cx, d);
    out.push(cx.cline(&format!("const {}: {ty} = {val}（契约）", d.name.name)));
}

/// 字面量原文（与 decls.ts 的 exprLitText 同规则：整值浮点补 `.0`，字符串加引号，
/// 非字面量 / char 落 `?`）
fn expr_lit_text(cx: &Cx, d: &ConstDef) -> String {
    let ExprKind::Literal(lit) = &d.value.kind else {
        return "?".to_string();
    };
    match &lit.kind {
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            let text = value.to_string();
            if text.contains(['.', 'e', 'E']) {
                text
            } else {
                format!("{text}.0")
            }
        }
        LiteralKind::Str { value, .. } => cx.str_lit(value),
        LiteralKind::Bool(b) => b.to_string(),
        LiteralKind::Char(_) => "?".to_string(),
    }
}

fn typealias_decl(cx: &Cx, d: &TypeAliasDef, out: &mut Vec<String>) {
    out.push(cx.cline(&format!("typealias {} = {}", d.name.name, cx.ty(&d.ty))));
}

// ============================================================================
// graph
// ============================================================================

fn graph_decl(cx: &Cx, g: &GraphDef, out: &mut Vec<String>) {
    let name = &g.name.name;
    let nodes = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Node(n) => Some(n),
            _ => None,
        })
        .collect::<Vec<&NodeDecl>>();
    let edges = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Edge(e) => Some(e),
            _ => None,
        })
        .collect::<Vec<_>>();
    // AgentLoop = graph 体内的 loop 语句（D6）
    let has_loop = g.body.iter().any(|s| {
        matches!(
            s,
            GraphStmt::Stmt(Stmt::Expr { expr, .. }) if matches!(expr.kind, ExprKind::Loop { .. })
        )
    });
    out.push(cx.cline(""));
    out.push(cx.cline(&format!("@dhv:generated — graph {name} 脚手架 · 不可手改")));
    let topology = if nodes.is_empty() {
        "(无节点)".to_string()
    } else {
        nodes
            .iter()
            .map(|n| n.name.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push(cx.cline(&format!("拓扑：{topology}")));
    for e in &edges {
        let guard = if e.on.is_some() { "（guard）" } else { "" };
        let path = e
            .endpoints
            .iter()
            .map(|p| p.last().name.clone())
            .collect::<Vec<_>>()
            .join(" -> ");
        out.push(cx.cline(&format!("边：{path}{guard}")));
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
        super::snake_lower(name)
    )));
}
