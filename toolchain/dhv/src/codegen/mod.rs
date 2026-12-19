//! # Codegen — 多后端源到源转译（骨架）
//!
//! 遍历 AST，按 `project {}` 投射声明把逻辑项转译为目标语言文件。
//! 后端插件按语言注册；静态资源（block/static）的 yaml/markdown/json
//! 后端在 v0.1 已完整可用，rust/python/typescript 为骨架。

pub mod contract;
pub mod contract_tier;
pub mod cpp_backend;
pub mod csharp_backend;
pub mod dart_backend;
pub mod elixir_backend;
pub mod format;
pub mod go_backend;
pub mod haskell_backend;
pub mod java_backend;
pub mod kotlin_backend;
pub mod python;
pub mod ruby_backend;
pub mod rust_backend;
pub mod scala_backend;
pub mod static_res;
pub mod swift_backend;
pub mod typescript;

use std::collections::BTreeMap;

use crate::ast::*;
use crate::sourcemap::SourceRef;

/// 单个生成文件的模型
#[derive(Debug, Clone)]
pub struct GeneratedFile {
    /// 物理路径（相对工程根）
    pub path: String,
    /// 目标语言
    pub lang: String,
    /// 文件内容（已注入 SourceMap 围栏）
    pub content: String,
    /// 是否为不可手改的内核/胶水代码
    pub is_generated_kernel: bool,
    /// 本文件承载的 HSL 逻辑项名（manifest.json 用）
    pub items: Vec<String>,
}

/// 编译尺度（影响 graph 的架构形态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scale {
    #[default]
    Monolith,
    Microkernel,
}

/// 全程序投射登记表：语言 → 项名 → 物理路径。跨文件接线的事实源：
/// 一个文件签名里引用的类型若已投射到本语言的**另一个**文件，就必须显式导入。
pub type Projections = BTreeMap<String, BTreeMap<String, String>>;

/// 一个项引用的用户类型名集合
type Refs = std::collections::BTreeSet<String>;

/// 走访一个项，收集其引用的全部用户类型名（与 dhv-ts emit.ts 的 `collectTypeRefs`
/// 同规则）：类型路径的根段、多段路径表达式 / 模式的首段、结构体字面量的路径根、
/// trait impl 的两侧。graph 不参与 —— 它的脚手架是通用骨架，类型名只出现在镜像注释里。
pub fn type_refs(item: &Item) -> std::collections::BTreeSet<String> {
    let mut out = Refs::new();
    walk_item(item, &mut out);
    out
}

fn first_segment(path: &Path) -> &str {
    path.segments
        .first()
        .map(|s| s.name.as_str())
        .unwrap_or_default()
}

fn walk_type(ty: Option<&Type>, out: &mut Refs) {
    let Some(ty) = ty else { return };
    match &ty.kind {
        TypeKind::Path(p) => {
            out.insert(first_segment(&p.path).to_string());
            for arg in &p.generic_args {
                if let GenericArg::Type(t) = arg {
                    walk_type(Some(t), out);
                }
            }
        }
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => walk_type(Some(inner), out),
        TypeKind::Tuple(items) => items.iter().for_each(|t| walk_type(Some(t), out)),
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => walk_type(Some(elem), out),
        TypeKind::FnPtr { params, ret } => {
            params.iter().for_each(|t| walk_type(Some(t), out));
            walk_type(ret.as_deref(), out);
        }
        TypeKind::DynTrait(bounds) | TypeKind::ImplTrait(bounds) => {
            for b in bounds {
                walk_type(Some(&b.ty), out);
            }
        }
        TypeKind::Never | TypeKind::Infer => {}
    }
}

fn walk_pattern(pat: Option<&Pattern>, out: &mut Refs) {
    let Some(pat) = pat else { return };
    match &pat.kind {
        // 单段路径模式是绑定或裸变体名，不构成类型引用
        PatternKind::Path(p) if p.segments.len() >= 2 => {
            out.insert(first_segment(p).to_string());
        }
        PatternKind::Ident { sub, .. } => walk_pattern(sub.as_deref(), out),
        PatternKind::Struct { path, fields, .. } => {
            out.insert(first_segment(path).to_string());
            fields
                .iter()
                .for_each(|f| walk_pattern(f.pattern.as_ref(), out));
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            out.insert(first_segment(path).to_string());
            elems.iter().for_each(|p| walk_pattern(Some(p), out));
        }
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().for_each(|p| walk_pattern(Some(p), out));
        }
        PatternKind::Range { lo, hi, .. } => {
            walk_pattern(Some(lo), out);
            walk_pattern(Some(hi), out);
        }
        PatternKind::Literal(_)
        | PatternKind::Path(_)
        | PatternKind::Wildcard
        | PatternKind::Rest => {}
    }
}

/// 宏树只收多段路径（`Action::CallTool`）与结构体字面量头（`Quantity {`）—— 与 dhv-ts 同口径
fn walk_token_tree(tokens: &[TokenTree], out: &mut Refs) {
    let ident_before = |i: usize| -> Option<&str> {
        match tokens.get(i.checked_sub(1)?)? {
            TokenTree::Token(Token::Ident(name), _) => Some(name),
            _ => None,
        }
    };
    for (i, tree) in tokens.iter().enumerate() {
        match tree {
            TokenTree::Token(Token::Ident(name), _) => {
                let is_path = matches!(
                    (tokens.get(i + 1), tokens.get(i + 2)),
                    (
                        Some(TokenTree::Token(Token::Punct(sep), _)),
                        Some(TokenTree::Token(Token::Ident(_), _))
                    ) if sep == "::"
                );
                if is_path {
                    out.insert(name.clone());
                }
            }
            TokenTree::Delimited {
                tokens: inner,
                delim: Delimiter::Brace,
                ..
            } => {
                if let Some(name) = ident_before(i) {
                    out.insert(name.to_string());
                }
                walk_token_tree(inner, out);
            }
            TokenTree::Delimited { tokens: inner, .. } => walk_token_tree(inner, out),
            TokenTree::Token(_, _) => {}
        }
    }
}

fn walk_fn_like(params: &[Param], ret: Option<&Type>, body: Option<&BlockExpr>, out: &mut Refs) {
    for prm in params {
        if let ParamKind::Pattern(pat) = &prm.kind {
            walk_pattern(Some(pat), out);
        }
        walk_type(Some(&prm.ty), out);
    }
    walk_type(ret, out);
    if let Some(body) = body {
        walk_block(body, out);
    }
}

fn walk_block(block: &BlockExpr, out: &mut Refs) {
    for stmt in &block.stmts {
        walk_stmt(stmt, out);
    }
    walk_expr(block.tail.as_deref(), out);
}

fn walk_stmt(stmt: &Stmt, out: &mut Refs) {
    match stmt {
        Stmt::Let(let_) => {
            walk_pattern(Some(&let_.pattern), out);
            walk_type(let_.ty.as_ref(), out);
            walk_expr(let_.init.as_ref(), out);
            if let Some(else_block) = &let_.else_block {
                walk_block(else_block, out);
            }
        }
        Stmt::Item(item) => walk_item(item, out),
        Stmt::Expr { expr, .. } => walk_expr(Some(expr), out),
        Stmt::Empty(_) => {}
    }
}

fn walk_expr(expr: Option<&Expr>, out: &mut Refs) {
    let Some(expr) = expr else { return };
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Native(_) => {}
        // 多段路径表达式（`Action::Stop` / `Prompt::new`）的首段是类型命名空间
        ExprKind::Path(p) if p.segments.len() >= 2 => {
            out.insert(first_segment(p).to_string());
        }
        ExprKind::Path(_) => {}
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(Some(lhs), out);
            walk_expr(Some(rhs), out);
        }
        ExprKind::Unary { operand, .. } => walk_expr(Some(operand), out),
        ExprKind::Call { callee, args } => {
            walk_expr(Some(callee), out);
            args.iter().for_each(|a| walk_expr(Some(a), out));
        }
        ExprKind::MethodCall {
            receiver,
            generic_args,
            args,
            ..
        } => {
            walk_expr(Some(receiver), out);
            for arg in generic_args {
                if let GenericArg::Type(t) = arg {
                    walk_type(Some(t), out);
                }
            }
            args.iter().for_each(|a| walk_expr(Some(a), out));
        }
        ExprKind::Field { base, .. } => walk_expr(Some(base), out),
        ExprKind::Index { base, index } => {
            walk_expr(Some(base), out);
            walk_expr(Some(index), out);
        }
        ExprKind::Slice { base, range } => {
            walk_expr(Some(base), out);
            walk_expr(range.lo.as_deref(), out);
            walk_expr(range.hi.as_deref(), out);
        }
        ExprKind::Range(range) => {
            walk_expr(range.lo.as_deref(), out);
            walk_expr(range.hi.as_deref(), out);
        }
        ExprKind::Try(inner) | ExprKind::Await(inner) => walk_expr(Some(inner), out),
        ExprKind::Cast { expr, ty } => {
            walk_expr(Some(expr), out);
            walk_type(Some(ty), out);
        }
        ExprKind::Assign { lhs, rhs } | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            walk_expr(Some(lhs), out);
            walk_expr(Some(rhs), out);
        }
        ExprKind::Closure {
            params, ret, body, ..
        } => {
            walk_fn_like(params, ret.as_ref(), None, out);
            walk_expr(Some(body), out);
        }
        ExprKind::If { cond, then, else_ } => {
            walk_expr(Some(cond), out);
            walk_block(then, out);
            walk_expr(else_.as_deref(), out);
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            walk_pattern(Some(pattern), out);
            walk_expr(Some(expr), out);
            walk_block(then, out);
            walk_expr(else_.as_deref(), out);
        }
        ExprKind::Match { scrutinee, arms } => {
            walk_expr(Some(scrutinee), out);
            for arm in arms {
                walk_pattern(Some(&arm.pattern), out);
                walk_expr(arm.guard.as_ref(), out);
                walk_expr(Some(&arm.body), out);
            }
        }
        ExprKind::Loop { body, .. }
        | ExprKind::While { body, .. }
        | ExprKind::WhileLet { body, .. }
        | ExprKind::For { body, .. }
        | ExprKind::AsyncBlock { body, .. } => walk_block(body, out),
        ExprKind::Block(block) => walk_block(block, out),
        ExprKind::Break { value, .. } => walk_expr(value.as_deref(), out),
        ExprKind::Return(value) => walk_expr(value.as_deref(), out),
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            items.iter().for_each(|e| walk_expr(Some(e), out));
        }
        ExprKind::ArrayRepeat { elem, count } => {
            walk_expr(Some(elem), out);
            walk_expr(Some(count), out);
        }
        ExprKind::Struct {
            path,
            fields,
            spread,
        } => {
            out.insert(first_segment(path).to_string());
            fields.iter().for_each(|f| walk_expr(f.value.as_ref(), out));
            walk_expr(spread.as_deref(), out);
        }
        ExprKind::Macro { args, .. } => walk_token_tree(&args.tokens, out),
        ExprKind::Continue { .. } => {}
    }
}

fn walk_item(item: &Item, out: &mut Refs) {
    match item {
        Item::Struct(s) => match &s.kind {
            StructKind::Named(fields) | StructKind::Tuple(fields) => {
                fields.iter().for_each(|f| walk_type(Some(&f.ty), out));
            }
            StructKind::Unit => {}
        },
        Item::Enum(e) => {
            for v in &e.variants {
                match &v.fields {
                    StructKind::Named(fields) | StructKind::Tuple(fields) => {
                        fields.iter().for_each(|f| walk_type(Some(&f.ty), out));
                    }
                    StructKind::Unit => {}
                }
            }
        }
        Item::Trait(t) => {
            for ti in &t.items {
                match ti {
                    TraitItem::FnSig(sig) => walk_fn_like(&sig.params, sig.ret.as_ref(), None, out),
                    TraitItem::Fn(f) => {
                        walk_fn_like(&f.params, f.ret.as_ref(), f.body.as_ref(), out)
                    }
                    TraitItem::Const(c) => {
                        walk_type(Some(&c.ty), out);
                        walk_expr(Some(&c.value), out);
                    }
                    TraitItem::TypeAlias(a) => walk_type(Some(&a.ty), out),
                }
            }
        }
        Item::Impl(i) => {
            if let Some(trait_ty) = &i.trait_ty {
                walk_type(Some(trait_ty), out);
            }
            walk_type(Some(&i.self_ty), out);
            for it in &i.items {
                match it {
                    ImplItem::Fn(f) => {
                        walk_fn_like(&f.params, f.ret.as_ref(), f.body.as_ref(), out);
                    }
                    ImplItem::Const(c) => {
                        walk_type(Some(&c.ty), out);
                        walk_expr(Some(&c.value), out);
                    }
                    ImplItem::TypeAlias(a) => walk_type(Some(&a.ty), out),
                }
            }
        }
        Item::Fn(f) => walk_fn_like(&f.params, f.ret.as_ref(), f.body.as_ref(), out),
        Item::Const(c) => {
            walk_type(Some(&c.ty), out);
            walk_expr(Some(&c.value), out);
        }
        Item::TypeAlias(a) => walk_type(Some(&a.ty), out),
        // graph 脚手架是通用插件注册表 / 循环骨架，类型名只出现在镜像注释里，不参与接线
        Item::Graph(_)
        | Item::StaticResource(_)
        | Item::Import(_)
        | Item::Export(_)
        | Item::MacroRules(_)
        | Item::MacroCall { .. } => {}
    }
}

impl Scale {
    pub fn from_mode(mode: &ScaleMode) -> Self {
        match mode {
            ScaleMode::Microkernel => Scale::Microkernel,
            _ => Scale::Monolith,
        }
    }
}

/// 后端能力 trait —— 每种目标语言一个实现
pub trait CodegenBackend {
    /// 语言标识（project 投射里的 lang）
    fn lang(&self) -> &'static str;
    /// 是否为静态资源后端（block 投射目标）
    fn is_static_backend(&self) -> bool {
        false
    }
    /// 转译一个逻辑项为文件内容
    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        let _ = (ctx, item);
        Err(format!(
            "backend `{}` 尚未实现逻辑项转译（P3-P7 路线图）",
            self.lang()
        ))
    }
    /// 投射前的文件上下文（目标路径 + 全程序投射登记表 + 带数据枚举名）。
    /// 需要「文件级」信息的后端覆写：跨文件类型接线（Java：顶层 fn/const 要包进与文件同名
    /// 的持有类，跨文件调用要限定持有类名 —— 默认包无法 static import；dart / zig / d /
    /// nim / crystal / fsharp / ocaml：签名引用的类型在别的文件，必须显式导入）。
    fn set_file_context(
        &self,
        _target_path: &str,
        _projections: &Projections,
        _data_enums: &std::collections::BTreeSet<String>,
    ) {
    }
    /// 文件级前导：围栏之前必须最先出现的内容（php 的 `<?php`、bash 的 shebang、
    /// F# 的 `module` 声明 …）。位于可编辑区之外，属于内核生成，下次编译覆盖。
    fn file_preamble(&self, _ctx: &CodegenContext, _target_path: &str) -> String {
        String::new()
    }
    /// 文件级收尾：围栏之后的内容（VB 的 `End Module`、perl 的 `1;` …）
    fn file_postscript(&self, _ctx: &CodegenContext, _target_path: &str) -> String {
        String::new()
    }
    /// 转译静态资源块（默认：原文 + 插值求值）
    fn emit_static_resource(
        &self,
        ctx: &CodegenContext,
        res: &StaticResourceDef,
    ) -> Result<String, String> {
        let mut out = String::new();
        for part in &res.content {
            match part {
                RawContentPart::Text(t) => out.push_str(t),
                RawContentPart::Interpolation { expr, .. } => {
                    // N4/N5: 编译期插值 —— 字面量/const 直接求值，运行期引用生成占位符
                    out.push_str(&ctx.eval_interp(expr));
                }
            }
        }
        Ok(out)
    }
}

/// 带 const 表的插值求值：Path 命中顶层 const 表则编译期求值（N5），否则运行期占位符
impl CodegenContext {
    pub fn eval_interp(&self, expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Literal(_) => eval_interpolation(expr),
            ExprKind::Path(p) => {
                let name = p.last().name.clone();
                if let Some(v) = self.consts.get(&name) {
                    return v.clone();
                }
                // 运行期状态引用：生成 harness 模板占位符（N5）
                format!("{{{{hsl:{name}}}}}")
            }
            ExprKind::Field { base, field } => {
                let base_name = match &base.kind {
                    ExprKind::Path(p) => p.last().name.clone(),
                    _ => return eval_interpolation(expr),
                };
                if let Some(v) = self.consts.get(&base_name) {
                    return v.clone();
                }
                let field_s = match field {
                    FieldIndex::Named(id) => id.name.clone(),
                    FieldIndex::Index(i, _) => i.to_string(),
                };
                format!("{{{{hsl:{base_name}.{field_s}}}}}")
            }
            _ => eval_interpolation(expr),
        }
    }
}

/// 插值求值：常量折叠（N5：const 上下文求值；运行期引用 → harness 占位符）
pub fn eval_interp_public(expr: &Expr) -> String {
    eval_interpolation(expr)
}

fn eval_interpolation(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => match &lit.kind {
            LiteralKind::Int { value, .. } => value.to_string(),
            LiteralKind::Float { value, .. } => value.to_string(),
            LiteralKind::Str { value, .. } => value.clone(),
            LiteralKind::Bool(b) => b.to_string(),
            LiteralKind::Char(c) => c.to_string(),
        },
        ExprKind::Path(_) | ExprKind::Field { .. } => "{{hsl:runtime}}".to_string(),
        _ => "{{hsl:unsupported}}".to_string(),
    }
}

/// const 值提取（仅字面量；非字面量初始化返回占位符）
fn const_value(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => match &lit.kind {
            LiteralKind::Int { value, .. } => value.to_string(),
            LiteralKind::Float { value, .. } => value.to_string(),
            LiteralKind::Str { value, .. } => value.clone(),
            LiteralKind::Bool(b) => b.to_string(),
            LiteralKind::Char(c) => c.to_string(),
        },
        _ => "{{hsl:nonliteral}}".to_string(),
    }
}

/// Codegen 上下文
pub struct CodegenContext {
    pub source_file: String,
    pub scale: Scale,
    /// 已注册后端
    pub backends: BTreeMap<String, Box<dyn CodegenBackend>>,
    /// 顶层 const 表（名称 → 字面量值）—— N5 编译期插值求值
    pub consts: BTreeMap<String, String>,
    /// FileId → (路径, 源码)：0 = 根文件，1.. = 依赖模块（linker 同序）。
    /// 用于把项的真实 span 还原成围栏的「文件:行」与 HSL 源镜像。
    pub file_sources: Vec<(String, String)>,
    /// 全程序 AST 项（入口文件顶层，export 已解包前的原样）。跨文件内联的事实源：
    /// cpp 后端把被签名引用、但未单独投射的类型按 AST 原地内联（ODR 兼容，与 dhv-ts 的
    /// `allTypes` 兜底同思路）。
    pub all_items: Vec<Item>,
}

impl CodegenContext {
    /// 按名查全程序 AST 里的顶层项（cpp 内联兜底用）
    pub fn find_item(&self, name: &str) -> Option<&Item> {
        self.all_items
            .iter()
            .find(|i| i.name().map(|n| n.name == name).unwrap_or(false))
    }
    /// 项在围栏里的源位置：真实模块文件 + 真实行号（此前恒为入口文件第 1 行）
    pub fn source_ref_of(&self, item: &Item, block: &str) -> SourceRef {
        let span = item.span();
        let idx = span.file as usize;
        let (path, src) = match self.file_sources.get(idx) {
            Some((p, s)) => (p.clone(), s.as_str()),
            None => (self.source_file.clone(), ""),
        };
        let line = if src.is_empty() {
            1
        } else {
            crate::diagnostics::line_col_of(src, span.start).0
        };
        SourceRef::new(self.display_path(&path), line, block)
    }

    /// 项自身的 HSL 源文本（span 覆盖范围；取不到则空）—— 围栏内的源镜像
    pub fn source_text_of(&self, item: &Item) -> Option<String> {
        let span = item.span();
        let (_, src) = self.file_sources.get(span.file as usize)?;
        let text = src.get(span.start..span.end.min(src.len()))?;
        Some(text.trim_matches('\n').to_string())
    }

    /// 围栏里展示的文件名：相对入口文件所在目录（同目录即裸文件名），否则原样
    fn display_path(&self, path: &str) -> String {
        let entry_abs = std::fs::canonicalize(&self.source_file).ok();
        let dir = entry_abs
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        if let Some(dir) = dir {
            if let Ok(rel) = std::path::Path::new(path).strip_prefix(&dir) {
                return rel.to_string_lossy().replace('\\', "/");
            }
        }
        std::path::Path::new(path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string())
    }

    pub fn new(
        source_file: impl Into<String>,
        scale: Scale,
        ast: &SourceFile,
        file_sources: Vec<(String, String)>,
    ) -> Self {
        let mut backends: BTreeMap<String, Box<dyn CodegenBackend>> = BTreeMap::new();
        backends.insert("csharp".into(), Box::new(csharp_backend::CSharpBackend));
        backends.insert("java".into(), Box::new(java_backend::JavaBackend));
        backends.insert("kotlin".into(), Box::new(kotlin_backend::KotlinBackend));
        // swift / scala / elixir / ruby 不再走旧专用后端：它们的声明形态已由契约层
        // （contract_tier::extra / ::script）按 dhv-ts decls.ts 逐语言移植，并与 TS 金标准
        // 逐行对拍。旧 *_backend.rs 保留为参考实现，不再注册。
        backends.insert("dart".into(), Box::new(dart_backend::DartBackend));
        backends.insert("cpp".into(), Box::new(cpp_backend::CppBackend));
        backends.insert("rust".into(), Box::new(rust_backend::RustBackend));
        backends.insert("go".into(), Box::new(go_backend::GoBackend));
        backends.insert("haskell".into(), Box::new(haskell_backend::HaskellBackend));
        backends.insert("python".into(), Box::new(python::PythonBackend));
        backends.insert("typescript".into(), Box::new(typescript::TypeScriptBackend));
        backends.insert("yaml".into(), Box::new(static_res::YamlBackend));
        backends.insert("markdown".into(), Box::new(static_res::MarkdownBackend));
        backends.insert("json".into(), Box::new(static_res::JsonBackend));
        // 其余语言走通用契约层。38 后端注册表（BNF v1.5 §5.2）本端实际：2 full + 5 logic
        // + 25 contract + 6 raw —— 与 langs.rs 的能力表同口径（那张表由
        // langs::tests::capability_table_matches_backend_behavior 拿真实产物钉住）。
        // javascript 不在上面：本端没有 javascript 后端，投过去的是契约桩；kotlin 后端
        // 只翻译类型与签名，函数体是桩。
        for spec in crate::langs::LANGS {
            if backends.contains_key(spec.id) {
                continue;
            }
            backends.insert(
                spec.id.into(),
                Box::new(contract_tier::ContractBackend::new(spec)),
            );
        }
        let mut ctx = CodegenContext {
            source_file: source_file.into(),
            scale,
            backends,
            consts: BTreeMap::new(),
            file_sources,
            all_items: ast
                .items
                .iter()
                .filter_map(|top| match top {
                    TopLevel::Item(item) => Some(item.clone()),
                    _ => None,
                })
                .collect(),
        };
        ctx.collect_consts(ast);
        ctx
    }

    /// 收集顶层 const（含 export const）供编译期插值求值
    fn collect_consts(&mut self, file: &SourceFile) {
        for top in &file.items {
            let TopLevel::Item(item) = top else { continue };
            let eff = match item {
                Item::Export(e) => &e.item,
                other => other,
            };
            if let Item::Const(c) = eff {
                self.consts
                    .insert(c.name.name.clone(), const_value(&c.value));
            }
        }
    }

    /// 按 project 投射声明驱动整个生成
    pub fn emit(&self, file: &SourceFile) -> Result<Vec<GeneratedFile>, Vec<String>> {
        let mut errors = Vec::new();
        let mut outputs = Vec::new();

        let project = file.items.iter().find_map(|t| match t {
            TopLevel::Project(p) => Some(p),
            _ => None,
        });
        let Some(project) = project else {
            return Ok(outputs); // 无投射声明：纯类型库文件
        };

        // §2.15（BNF v1.5）rules 展开：显式映射优先（R1），其余命名项按类型规则批量投射
        let mut all_projections: Vec<crate::ast::Projection> = project.projections.clone();
        {
            let explicit: std::collections::HashSet<String> = project
                .projections
                .iter()
                .map(|p| p.target.last().name.clone())
                .collect();
            let kind_of = |item: &crate::ast::Item| -> Option<String> {
                match item {
                    crate::ast::Item::Graph(_) => Some("graph".into()),
                    crate::ast::Item::Fn(_) => Some("fn".into()),
                    crate::ast::Item::Struct(_) => Some("struct".into()),
                    crate::ast::Item::Enum(_) => Some("enum".into()),
                    crate::ast::Item::Trait(_) => Some("trait".into()),
                    crate::ast::Item::Const(_) => Some("const".into()),
                    crate::ast::Item::TypeAlias(_) => Some("type".into()),
                    crate::ast::Item::StaticResource(_) => Some("block".into()),
                    crate::ast::Item::Export(exp) => {
                        // 复用闭包：先装盒再递归展开（项数量有限，可接受）
                        match &exp.item {
                            crate::ast::Item::Graph(_) => Some("graph".into()),
                            crate::ast::Item::Fn(_) => Some("fn".into()),
                            crate::ast::Item::Struct(_) => Some("struct".into()),
                            crate::ast::Item::Enum(_) => Some("enum".into()),
                            crate::ast::Item::Trait(_) => Some("trait".into()),
                            crate::ast::Item::Const(_) => Some("const".into()),
                            crate::ast::Item::TypeAlias(_) => Some("type".into()),
                            crate::ast::Item::StaticResource(_) => Some("block".into()),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            };
            for top in &file.items {
                let crate::ast::TopLevel::Item(item) = top else {
                    continue;
                };
                let Some(name) = item.name().cloned() else {
                    continue;
                };
                if explicit.contains(&name.name) {
                    continue;
                }
                let Some(kind) = kind_of(item) else { continue };
                // block / static 同义（R4 归一）
                let Some(rule) = project
                    .rules
                    .iter()
                    .find(|r| r.kind == kind || (kind == "block" && r.kind == "static"))
                else {
                    continue;
                };
                let path = rule.path.replace("{name}", &name.name);
                // P2 路径唯一（显式与展开之间、展开与展开之间）
                if all_projections.iter().any(|p| p.path == path) {
                    errors.push(format!(
                        "P2：物理路径 `{path}` 被两个投射项占据（rules 展开，项 `{}`）",
                        name.name
                    ));
                    continue;
                }
                all_projections.push(crate::ast::Projection {
                    target: crate::ast::Path {
                        leading_colon: false,
                        segments: vec![name.clone()],
                        span: name.span,
                    },
                    path,
                    lang: rule.lang.clone(),
                    span: rule.span,
                });
            }
        }

        // 文件级上下文：全程序投射登记表（语言 → 项名 → 物理路径），供后端做跨文件接线
        // （Java 据此限定持有类名；dart / zig / d / nim / crystal / fsharp / ocaml 据此生成
        // 导入行）；带数据的枚举（sealed interface + record 形态）—— 供变体构造 / 模式按类型处理。
        let mut projections = Projections::new();
        for p in &all_projections {
            projections
                .entry(p.lang.name.clone())
                .or_default()
                .insert(p.target.last().name.clone(), p.path.clone());
        }
        let mut data_enums: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for top in &file.items {
            let TopLevel::Item(item) = top else { continue };
            let eff = match item {
                Item::Export(e) => &e.item,
                other => other,
            };
            if let Item::Enum(e) = eff {
                if e.variants
                    .iter()
                    .any(|v| !matches!(v.fields, StructKind::Unit))
                {
                    data_enums.insert(e.name.name.clone());
                }
            }
        }

        for proj in &all_projections {
            let target_name = proj.target.last().name.clone();
            // 找到目标项
            let Some(top) = file.items.iter().find(|t| {
                matches!(t, TopLevel::Item(item) if item.name().map(|n| n.name == target_name).unwrap_or(false))
            }) else {
                errors.push(format!("投射目标 `{target_name}` 未找到"));
                continue;
            };
            let TopLevel::Item(item) = top else { continue };

            let Some(backend) = self.backends.get(&proj.lang.name) else {
                errors.push(format!(
                    "语言 `{}` 未注册（已注册: {}）",
                    proj.lang.name,
                    self.backends.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
                continue;
            };

            // export 只影响可见性（模块导出语义），不改变投射内容 —— 解包后投射内部项
            // （v0.2.10 修复：此前 Item::Export 直接落入后端 _ 分支报"暂不支持 export"）
            let eff_item = match item {
                Item::Export(exported) => &exported.item,
                other => other,
            };
            backend.set_file_context(&proj.path, &projections, &data_enums);
            let result = match eff_item {
                Item::StaticResource(res) => backend.emit_static_resource(self, res),
                _ => backend.emit_item(self, eff_item),
            };
            match result {
                Ok(content) => {
                    // 静态格式（yaml / json / toml / ini / xml / markdown）是**数据**而不是
                    // 代码：不注入 source-map 围栏 —— 围栏注释在 JSON / INI / XML 里不是
                    // 合法语法（json-tool / prettier 实测），与 dhv-ts 的静态后端一致。
                    // 代码后端才需要围栏（dhv sync 的回写依据）。
                    let framed = if backend.is_static_backend() {
                        let body = content.trim_end();
                        format!("{}\n", body)
                    } else {
                        // 围栏位置与镜像按项的真实 span 生成
                        let wrapped = crate::sourcemap::wrap_with_mirror(
                            &self.source_ref_of(eff_item, &target_name),
                            &content,
                            &proj.lang.name,
                            self.source_text_of(eff_item).as_deref(),
                        );
                        // 文件级前导 / 收尾在围栏之外：语言强制要求的最前 / 最后的语句
                        format!(
                            "{}{}{}",
                            backend.file_preamble(self, &proj.path),
                            wrapped,
                            backend.file_postscript(self, &proj.path)
                        )
                    };
                    outputs.push(GeneratedFile {
                        path: proj.path.clone(),
                        lang: proj.lang.name.clone(),
                        content: framed,
                        is_generated_kernel: false,
                        items: vec![target_name.clone()],
                    });
                }
                Err(e) => errors.push(e),
            }
        }
        // v0.2.65：python 产物跨文件引用收尾 —— import 注入 + Ok/Err 桩类
        //（一项一文件的裸跨引用 → F821 实测；与 dhv-ts finalizePython 同思路）
        python::finalize_crossrefs(&mut outputs);
        if errors.is_empty() {
            Ok(outputs)
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod type_refs_tests {
    use super::*;

    /// 走查规则：类型位置、多段路径、结构体字面量、模式、trait impl 两侧都算引用；
    /// 单段路径（绑定 / 裸函数名）与 graph 不算。
    /// 解析与走查都在大栈线程里跑：测试线程默认栈放不下「match + 宏调用」这种函数的
    /// 递归下降深度（CLI 主线程 8 MB 栈无此问题，真实管线走子进程，不受影响）。
    #[test]
    fn type_refs_follow_the_dhv_ts_collection_rules() {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(type_refs_collection_rules)
            .expect("起大栈线程")
            .join()
            .expect("走查不应 panic");
    }

    fn type_refs_collection_rules() {
        let src = r#"
            struct Prompt { system: String }
            enum Action { CallTool { name: String }, Stop }
            trait Provider { fn generate(&self, p: Prompt) -> Result<String, String>; }
            impl Provider for Prompt {
                fn generate(&self, p: Prompt) -> String { String::from("x") }
            }
            fn describe(action: Action, other: Prompt) -> String {
                let p = Prompt { system: String::from("a") };
                match action {
                    Action::CallTool { name } => format!("{}", name),
                    Action::Stop => String::from("stop"),
                    _ => other.system.clone(),
                }
            }
            const K: i64 = 3;
        "#;
        let file = crate::parser::parse(0, src).unwrap_or_else(|d| panic!("解析失败：{d:?}"));
        let mut fn_refs = Vec::new();
        let mut impl_refs = Vec::new();
        let mut const_refs = Vec::new();
        let mut struct_refs = Vec::new();
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                match item {
                    Item::Fn(_) => fn_refs = type_refs(item).into_iter().collect(),
                    Item::Impl(_) => impl_refs = type_refs(item).into_iter().collect(),
                    Item::Const(_) => const_refs = type_refs(item).into_iter().collect(),
                    Item::Struct(_) => struct_refs = type_refs(item).into_iter().collect(),
                    _ => {}
                }
            }
        }
        // 形参类型 + 结构体字面量 + 多段路径（String::from）+ 结构体模式
        assert_eq!(fn_refs, ["Action", "Prompt", "String"]);
        // trait impl 两侧 + 方法签名与函数体
        assert_eq!(impl_refs, ["Prompt", "Provider", "String"]);
        assert_eq!(const_refs, ["i64"]);
        assert_eq!(struct_refs, ["String"]);
    }
}
