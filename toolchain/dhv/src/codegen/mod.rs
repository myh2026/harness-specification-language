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
    /// 投射前的文件上下文（目标路径 + 程序级函数/常量所在文件 + 带数据枚举名）。
    /// 需要「文件级」信息的后端覆写（Java：顶层 fn/const 要包进与文件同名的持有类，
    /// 跨文件调用要限定持有类名 —— 默认包无法 static import）。
    fn set_file_context(
        &self,
        _target_path: &str,
        _homes: &BTreeMap<String, String>,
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
}

impl CodegenContext {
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
        backends.insert("swift".into(), Box::new(swift_backend::SwiftBackend));
        backends.insert("scala".into(), Box::new(scala_backend::ScalaBackend));
        backends.insert("dart".into(), Box::new(dart_backend::DartBackend));
        backends.insert("elixir".into(), Box::new(elixir_backend::ElixirBackend));
        backends.insert("cpp".into(), Box::new(cpp_backend::CppBackend));
        backends.insert("ruby".into(), Box::new(ruby_backend::RubyBackend));
        backends.insert("rust".into(), Box::new(rust_backend::RustBackend));
        backends.insert("go".into(), Box::new(go_backend::GoBackend));
        backends.insert("haskell".into(), Box::new(haskell_backend::HaskellBackend));
        backends.insert("python".into(), Box::new(python::PythonBackend));
        backends.insert("typescript".into(), Box::new(typescript::TypeScriptBackend));
        backends.insert("yaml".into(), Box::new(static_res::YamlBackend));
        backends.insert("markdown".into(), Box::new(static_res::MarkdownBackend));
        backends.insert("json".into(), Box::new(static_res::JsonBackend));
        // 38 后端注册表（BNF v1.5 §5.2）：3 full + 12 logic + 17 contract + 6 raw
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

        // 文件级上下文（Java）：程序级函数/常量名 → 所在文件的类名（文件 stem）；
        // 带数据的枚举（sealed interface + record 形态）—— 供变体构造/模式按类型处理。
        let mut java_homes: BTreeMap<String, String> = BTreeMap::new();
        for p in &all_projections {
            if p.lang.name == "java" {
                let stem = std::path::Path::new(&p.path)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                java_homes.insert(p.target.last().name.clone(), stem);
            }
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
            backend.set_file_context(&proj.path, &java_homes, &data_enums);
            let result = match eff_item {
                Item::StaticResource(res) => backend.emit_static_resource(self, res),
                _ => backend.emit_item(self, eff_item),
            };
            match result {
                Ok(content) => {
                    // 围栏位置与镜像按项的真实 span 生成（此前恒为入口文件第 1 行、无镜像）
                    let wrapped = crate::sourcemap::wrap_with_mirror(
                        &self.source_ref_of(eff_item, &target_name),
                        &content,
                        &proj.lang.name,
                        self.source_text_of(eff_item).as_deref(),
                    );
                    // 文件级前导 / 收尾在围栏之外：语言强制要求的最前 / 最后的语句
                    let framed = format!(
                        "{}{}{}",
                        backend.file_preamble(self, &proj.path),
                        wrapped,
                        backend.file_postscript(self, &proj.path)
                    );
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
