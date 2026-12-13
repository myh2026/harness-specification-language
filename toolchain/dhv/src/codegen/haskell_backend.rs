// Haskell backend (Logic tier) —— 类型/签名真实翻译 + 函数体诚实回退契约桩
//
// 能力边界（BNF v1.5 §5.2.1：能力级是每端工具链的属性）：本后端把 HSL 的
// 类型与签名真实投射成 Haskell 2010，函数体回退到「未翻译」契约桩 —— 与
// dhv-ts 的 haskell 产物同形（`error "dhv: … 未翻译"` + 围栏内嵌 HSL 源镜像）。
// 不产出半截错误的语句翻译：hlint 对产物逐条给建议（未用 pragma / 冗余括号 /
// 语法错误都致败），猜错的表达式只会把产物整体拖红。
//
// struct  -> data（多字段，记录语法）/ newtype（单字段）/ data（unit）
// enum    -> data <Name> = <V1> T … | <V2> …  deriving (Show, Eq)
// trait   -> class <Name> <m> where（方法签名 + 默认实现 = 未翻译桩 —— 有默认实现时
//            instance 不覆盖的方法不触发 -Wmissing-methods）
// impl    -> instance <Trait> <Self> where（方法体为契约桩）
// fn      -> 顶层签名 + `name = error "dhv: … 未翻译"`
// const   -> 顶层签名 + 字面量值（非字面量初始化 -> error 桩）
// graph   -> 注释脚手架（拓扑在 @dhv:hsl-mirror 源镜像里，不产出无意义的 main）
//
// 文件前导（围栏之外，file_preamble 输出）：`module <Stem> where` + 按需导入。
// 模块头是必需的：没有它每个产物都是 module Main，多个 .hs 一起交给 ghc（--make）
// 会撞名；stdlib 导入（Data.Int / Data.Word / Data.Map / Data.Set）与跨文件类型导入
// 按「正文里真的出现的名字」生成 —— `ghc -Wall -Werror` 把未使用的导入判为错误，
// 而 HSL 源镜像在注释里，扫用量时必须排除注释行。

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext, Projections};

pub struct HaskellBackend;

/// 当前生成文件的上下文（emit_item 不带目标路径，用线程局部传递）
#[derive(Default, Clone)]
struct FileCtx {
    /// 本文件的物理路径（跨文件导入的排除基准）
    target: String,
    /// 本语言的投射登记表：项名 → 物理路径
    homes: BTreeMap<String, String>,
    /// emit_item 算好的文件前导（module + 导入），file_preamble 原样返回
    preamble: String,
}

thread_local! {
    static FILE_CTX: RefCell<FileCtx> = RefCell::new(FileCtx::default());
}

fn file_ctx() -> FileCtx {
    FILE_CTX.with(|c| c.borrow().clone())
}

/// 未翻译标记的统一文案（与 dhv-ts decls.ts 的 contractThrow 同字面量）
const STUB_HINT: &str = " 未翻译";

impl CodegenBackend for HaskellBackend {
    fn lang(&self) -> &'static str {
        "haskell"
    }

    fn set_file_context(
        &self,
        target_path: &str,
        projections: &Projections,
        _data_enums: &BTreeSet<String>,
    ) {
        let homes = projections.get("haskell").cloned().unwrap_or_default();
        FILE_CTX.with(|c| {
            let mut c = c.borrow_mut();
            c.target = target_path.to_string();
            c.homes = homes;
            c.preamble.clear();
        });
    }

    fn file_preamble(&self, _ctx: &CodegenContext, target_path: &str) -> String {
        let c = file_ctx();
        if c.target == target_path {
            c.preamble
        } else {
            String::new()
        }
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        let mut out = String::new();
        out.push_str(&format!(
            "-- {}\n",
            crate::sourcemap::generated_header("haskell")
        ));
        out.push_str("-- HSL-generated Haskell code -- do not edit manually\n\n");

        match item {
            Item::Struct(s) => out.push_str(&hs_struct(s)),
            Item::Enum(e) => out.push_str(&hs_enum(e)),
            Item::Trait(t) => out.push_str(&hs_trait(t)),
            Item::Fn(f) => out.push_str(&hs_fn(f)),
            Item::Graph(g) => out.push_str(&hs_graph(g, ctx)),
            Item::Impl(imp) => out.push_str(&hs_impl(imp)),
            Item::Const(c) => out.push_str(&hs_const(c)),
            Item::TypeAlias(a) => out.push_str(&hs_typealias(a)),
            Item::MacroRules(m) => out.push_str(&hs_macro_rules(m)),
            _ => {
                return Err(format!(
                    "haskell backend does not support {}",
                    item_kind_name(item)
                ))
            }
        }
        let preamble = hs_preamble(&out, item);
        FILE_CTX.with(|c| c.borrow_mut().preamble = preamble);
        Ok(out)
    }
}

/// 文件前导：`module <Stem> where` + 按需的 stdlib 导入 + 跨文件类型导入。
///
/// 用量判定只看正文（排除 `--` 注释行）：HSL 源镜像在注释里，注释里提到类型名
/// 不构成导入理由 —— ghc -Wall -Werror 会把未使用的导入判为错误。
fn hs_preamble(body: &str, item: &Item) -> String {
    let c = file_ctx();
    let stem = std::path::Path::new(&c.target)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Hsl".into());
    let module = hs_module_name(&stem);

    let code: String = body
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let used = |name: &str| {
        let needle = name.as_bytes();
        code.match_indices(name).any(|(idx, _)| {
            let before = idx == 0 || !is_ident_byte(code.as_bytes()[idx - 1]);
            let after = idx + needle.len() >= code.len()
                || !is_ident_byte(code.as_bytes()[idx + needle.len()]);
            before && after
        })
    };

    let mut imports: Vec<String> = Vec::new();
    if used("Int64") {
        imports.push("import Data.Int (Int64)".into());
    }
    // 逐个名字成行：只用到 Word32 时一并导入 Word64 会触发 -Wunused-imports
    if used("Word32") {
        imports.push("import Data.Word (Word32)".into());
    }
    if used("Word64") {
        imports.push("import Data.Word (Word64)".into());
    }
    if used("Map") {
        imports.push("import Data.Map (Map)".into());
    }
    if used("Set") {
        imports.push("import Data.Set (Set)".into());
    }

    // 跨文件类型：本项引用、投射到另一个文件的类型 → `import <Mod> (A, B)`
    let mut by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for name in crate::codegen::type_refs(item) {
        let Some(path) = c.homes.get(&name) else {
            continue;
        };
        if *path == c.target || !used(&name) {
            continue;
        }
        by_file.entry(path.clone()).or_default().insert(name);
    }
    for (path, names) in by_file {
        let stem = std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let module = hs_module_name(&stem);
        let list = names.into_iter().collect::<Vec<_>>().join(", ");
        imports.push(format!("import {module} ({list})"));
    }

    // instance 文件豁免 -Worphans：契约层把 impl 单独投射成一个文件，类与类型的定义
    // 天然在别的模块 —— 这是契约层的形态，不是可疑代码。pragma 必须在 module 之前
    let mut out = String::new();
    if matches!(item, Item::Impl(imp) if imp.trait_ty.is_some()) {
        out.push_str("{-# OPTIONS_GHC -Wno-orphans #-}\n");
    }
    out.push_str(&format!("module {module} where\n"));
    if !imports.is_empty() {
        out.push('\n');
        for line in imports {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

/// Haskell 模块名：文件 stem 的首字母大写形式。`Main` 要避开 —— module Main 里的
/// `main` 被 GHC 当作程序入口，要求 `main :: IO t`；契约层投射的 `main` 是普通函数
/// （如 `main :: Int64`），放在 Main 模块里必然类型检查失败。
fn hs_module_name(stem: &str) -> String {
    let cleaned = hs_type_name(&stem.replace(|ch: char| !ch.is_ascii_alphanumeric(), ""));
    match cleaned.as_str() {
        "" => "Hsl".into(),
        "Main" => "MainHsl".into(),
        _ => cleaned,
    }
}

/// Haskell 标识符字符（`\w` 的子集：字母 / 数字 / `_` / `'`）
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'\''
}

// ──────────────────────────────────────────────────────
// Haskell keywords to avoid
// ──────────────────────────────────────────────────────

const HS_KW: &[&str] = &[
    "as",
    "case",
    "class",
    "data",
    "default",
    "deriving",
    "do",
    "else",
    "family",
    "forall",
    "hiding",
    "if",
    "import",
    "in",
    "infix",
    "infixl",
    "infixr",
    "instance",
    "let",
    "module",
    "newtype",
    "of",
    "pattern",
    "qualified",
    "then",
    "type",
    "where",
];

fn hs_ident(s: &str) -> String {
    if HS_KW.contains(&s) {
        format!("{s}'")
    } else {
        s.to_string()
    }
}

/// 值名（函数 / 常量 / 方法 / 形参）：Haskell 的顶层绑定与变量必须小写开头。
/// `MAX_TURNS` 这类 SCREAMING_SNAKE 常量整体降为小写，避免 `MAX_TURNS = 24` 直接
/// 变成「构造器模式绑定」的解析错误。
fn hs_value_name(name: &str) -> String {
    let lowered = if name.chars().any(char::is_lowercase) {
        let mut chars = name.chars();
        match chars.next() {
            Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    } else {
        name.chars().flat_map(char::to_lowercase).collect()
    };
    hs_ident(&lowered)
}

/// 类型名 / 构造器名：必须大写开头
fn hs_type_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn hs_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else if c == ' ' || c == '-' {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    out
}

/// 记录字段名：`_f_<结构体>_<字段>`（与 dhv-ts decls.ts 的 haskellField 同名）
fn hs_field(struct_name: &str, field: &str) -> String {
    format!(
        "_f_{}_{}",
        hs_snake(&hs_value_name(struct_name)),
        hs_snake(&hs_value_name(field))
    )
}

// ──────────────────────────────────────────────────────
// Type mapping
// ──────────────────────────────────────────────────────

fn hs_generic_arg(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => hs_type(t),
        GenericArg::Const(c) => match &c.kind {
            ConstArgKind::Literal(lit) => lit.raw.clone(),
            ConstArgKind::Block(_) => "0".into(),
        },
    }
}

fn hs_two_generic_args(args: &[GenericArg]) -> (String, String) {
    let mut it = args.iter();
    (
        it.next().map(hs_generic_arg).unwrap_or_else(|| "a".into()),
        it.next().map(hs_generic_arg).unwrap_or_else(|| "b".into()),
    )
}

fn hs_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(pt) => {
            let name = pt.path.last().name.as_str();
            match name {
                "String" | "str" => "String".into(),
                "char" => "Char".into(),
                "bool" => "Bool".into(),
                "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "usize" | "isize" => "Int".into(),
                "i64" => "Int64".into(),
                "u64" => "Word64".into(),
                "i128" | "u128" => "Integer".into(),
                "f32" => "Float".into(),
                "f64" => "Double".into(),
                "Vec" => format!(
                    "[{}]",
                    pt.generic_args
                        .first()
                        .map(hs_generic_arg)
                        .unwrap_or_else(|| "a".into())
                ),
                "HashMap" | "BTreeMap" => {
                    let (k, v) = hs_two_generic_args(&pt.generic_args);
                    format!("Map {k} {v}")
                }
                "HashSet" | "BTreeSet" => format!(
                    "Set {}",
                    pt.generic_args
                        .first()
                        .map(hs_generic_arg)
                        .unwrap_or_else(|| "a".into())
                ),
                "Option" => format!(
                    "Maybe {}",
                    pt.generic_args
                        .first()
                        .map(hs_generic_arg)
                        .unwrap_or_else(|| "a".into())
                ),
                "Result" => {
                    // Result<T, E> -> Either E T（Either 的成功分支在右）
                    if pt.generic_args.len() >= 2 {
                        let t = hs_generic_arg(&pt.generic_args[0]);
                        let e = hs_generic_arg(&pt.generic_args[1]);
                        format!("Either {e} {t}")
                    } else if !pt.generic_args.is_empty() {
                        hs_generic_arg(&pt.generic_args[0])
                    } else {
                        "Either String a".into()
                    }
                }
                "Box" => {
                    if !pt.generic_args.is_empty() {
                        hs_generic_arg(&pt.generic_args[0])
                    } else {
                        "a".into()
                    }
                }
                "unit" => "()".into(),
                _ => hs_type_name(name),
            }
        }
        TypeKind::Ref { inner, .. } => hs_type(inner),
        TypeKind::Tuple(elems) => {
            if elems.is_empty() {
                "()".into()
            } else if elems.len() == 1 {
                format!("({},)", hs_type(&elems[0]))
            } else {
                let es: Vec<String> = elems.iter().map(hs_type).collect();
                format!("({})", es.join(", "))
            }
        }
        TypeKind::Array { elem, .. } => format!("[{}]", hs_type(elem)),
        TypeKind::Slice(inner) => format!("[{}]", hs_type(inner)),
        TypeKind::Paren(inner) => hs_type(inner),
        // 发散类型：签名里用一个类型变量（不能写 forall —— 那需要显式扩展 pragma）
        TypeKind::Never => "a".into(),
        TypeKind::FnPtr { params, ret } => {
            let r = ret
                .as_ref()
                .map(|t| hs_type(t))
                .unwrap_or_else(|| "()".into());
            if params.is_empty() {
                format!("() -> {r}")
            } else {
                format!(
                    "{} -> {r}",
                    params.iter().map(hs_type).collect::<Vec<_>>().join(" -> ")
                )
            }
        }
        TypeKind::DynTrait(bounds) => bounds
            .first()
            .map(|b| hs_type(&b.ty))
            .unwrap_or_else(|| "a".into()),
        TypeKind::ImplTrait(_) | TypeKind::Infer => "a".into(),
    }
}

/// 构造器位置的类型应用：含空格的类型（`Map k v` / `Maybe a` / `Either e t`）必须加括号，
/// 否则每个空格都会被当成下一个构造器实参
fn hs_arg_type(ty: &Type) -> String {
    let rendered = hs_type(ty);
    if rendered.contains(' ') && !rendered.starts_with('(') && !rendered.starts_with('[') {
        format!("({rendered})")
    } else {
        rendered
    }
}

// ──────────────────────────────────────────────────────
// Parameters / 契约桩
// ──────────────────────────────────────────────────────

/// 形参类型串（self 形参不出现：Haskell 的方法接收者是类变量 / 实例本身）
fn hs_param_types(params: &[Param]) -> Vec<String> {
    params
        .iter()
        .filter_map(|p| match &p.kind {
            ParamKind::Self_(_) => None,
            ParamKind::Pattern(_) => Some(hs_type(&p.ty)),
        })
        .collect()
}

fn hs_fn_sig(params: &[Param], ret: Option<&Type>) -> String {
    let mut parts = hs_param_types(params);
    parts.push(ret.map(hs_type).unwrap_or_else(|| "()".into()));
    parts.join(" -> ")
}

/// 未翻译标记（`error` 让任意返回类型都能成立）
fn hs_stub(name: &str) -> String {
    format!("error \"dhv: {name}{STUB_HINT}\"")
}

// ──────────────────────────────────────────────────────
// Item translation
// ──────────────────────────────────────────────────────

fn hs_struct(s: &StructDef) -> String {
    let name = hs_type_name(&s.name.name);
    match &s.kind {
        StructKind::Named(fields) => {
            if fields.is_empty() {
                return format!("data {name} = {name}\n  deriving (Show, Eq)\n\n");
            }
            // 单字段 data 会被 hlint 判为「该用 newtype」
            let kw = if fields.len() == 1 { "newtype" } else { "data" };
            let rendered: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let field = match &f.name {
                        Some(n) => hs_field(&s.name.name, &n.name),
                        None => format!("_f_{}_{i}", hs_snake(&hs_value_name(&s.name.name))),
                    };
                    format!("{field} :: {}", hs_type(&f.ty))
                })
                .collect();
            let mut o = format!("{kw} {name} = {name}\n");
            o.push_str(&format!("  {{ {} }}\n", rendered.join("\n  , ")));
            o.push_str("  deriving (Show, Eq)\n\n");
            o
        }
        StructKind::Tuple(fields) => {
            let rendered: Vec<String> = fields.iter().map(|f| hs_arg_type(&f.ty)).collect();
            if rendered.is_empty() {
                format!("data {name} = {name}\n  deriving (Show, Eq)\n\n")
            } else if rendered.len() == 1 {
                format!(
                    "newtype {name} = {name} {}\n  deriving (Show, Eq)\n\n",
                    rendered[0]
                )
            } else {
                format!(
                    "data {name} = {name} {}\n  deriving (Show, Eq)\n\n",
                    rendered.join(" ")
                )
            }
        }
        StructKind::Unit => format!("data {name} = {name}\n  deriving (Show, Eq)\n\n"),
    }
}

fn hs_enum(e: &EnumDef) -> String {
    let name = hs_type_name(&e.name.name);
    if e.variants.is_empty() {
        // 零变体的和类型需要 EmptyDataDecls；如实标注而不是产出半截声明
        return format!("-- enum {name}: 无变体（Haskell 空 data 需 EmptyDataDecls）\n\n");
    }
    let field_counts: Vec<usize> = e
        .variants
        .iter()
        .map(|v| match &v.fields {
            StructKind::Named(fs) | StructKind::Tuple(fs) => fs.len(),
            StructKind::Unit => 0,
        })
        .collect();
    // 单构造器单字段（且无标签）同样要被 hlint 判为 newtype
    let kw = if e.variants.len() == 1 && field_counts[0] == 1 {
        "newtype"
    } else {
        "data"
    };
    let mut parts: Vec<String> = Vec::new();
    for v in &e.variants {
        let vn = hs_type_name(&v.name.name);
        let fields: Vec<String> = match &v.fields {
            StructKind::Named(fs) | StructKind::Tuple(fs) => {
                fs.iter().map(|f| hs_arg_type(&f.ty)).collect()
            }
            StructKind::Unit => Vec::new(),
        };
        if fields.is_empty() {
            parts.push(vn);
        } else {
            parts.push(format!("{vn} {}", fields.join(" ")));
        }
    }
    let mut o = format!("{kw} {name}\n");
    let mut it = parts.into_iter();
    if let Some(first) = it.next() {
        o.push_str(&format!("  = {first}\n"));
        for rest in it {
            o.push_str(&format!("  | {rest}\n"));
        }
    }
    o.push_str("  deriving (Show, Eq)\n\n");
    o
}

fn hs_trait(t: &TraitDef) -> String {
    let name = hs_type_name(&t.name.name);
    // 类变量：HSL 的 trait 泛型参数优先，否则用 `m`（接收者）
    let var = t
        .generics
        .type_params
        .first()
        .map(|p| hs_ident(&p.name.name))
        .unwrap_or_else(|| "m".into());
    let mut o = format!("class {name} {var} where\n");
    let mut any = false;
    for ti in &t.items {
        match ti {
            TraitItem::FnSig(sig) => {
                o.push_str(&hs_class_method(
                    &name,
                    &var,
                    &sig.name.name,
                    &sig.params,
                    sig.ret.as_ref(),
                ));
                any = true;
            }
            // trait 默认实现回退契约桩：签名与行为都如实（普通实现仍需自己提供）
            TraitItem::Fn(f) => {
                o.push_str(&hs_class_method(
                    &name,
                    &var,
                    &f.name.name,
                    &f.params,
                    f.ret.as_ref(),
                ));
                any = true;
            }
            TraitItem::Const(c) => {
                o.push_str(&format!(
                    "  {} :: {}\n",
                    hs_value_name(&c.name.name),
                    hs_type(&c.ty)
                ));
                any = true;
            }
            TraitItem::TypeAlias(_) => {}
        }
    }
    if !any {
        o.push_str("  -- (no methods)\n");
    }
    o.push('\n');
    o
}

/// 类方法签名 + 默认实现（如实抛未翻译）。有默认实现时，instance 不覆盖的方法
/// 不会触发 -Wmissing-methods（-Wall 开启）—— 契约桩因此可编译。
fn hs_class_method(
    class: &str,
    var: &str,
    name: &str,
    params: &[Param],
    ret: Option<&Type>,
) -> String {
    let mut parts = vec![var.to_string()];
    parts.extend(hs_param_types(params));
    parts.push(ret.map(hs_type).unwrap_or_else(|| "()".into()));
    let meth = hs_value_name(name);
    format!(
        "  {meth} :: {}\n  {meth} = error \"dhv: {class}.{meth} 默认实现未翻译\"\n",
        parts.join(" -> ")
    )
}

fn hs_fn(f: &FnDef) -> String {
    let name = hs_value_name(&f.name.name);
    format!(
        "{name} :: {}\n{name} = {}\n\n",
        hs_fn_sig(&f.params, f.ret.as_ref()),
        hs_stub(&f.name.name)
    )
}

fn hs_graph(g: &GraphDef, ctx: &CodegenContext) -> String {
    let mut o = format!("-- graph {} -- scale: {:?}\n", g.name.name, ctx.scale);
    let nodes: Vec<String> = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Node(n) => Some(n.name.name.clone()),
            _ => None,
        })
        .collect();
    if nodes.is_empty() {
        o.push_str("-- topology: (no nodes)\n");
    } else {
        o.push_str(&format!("-- nodes: {}\n", nodes.join(", ")));
    }
    for s in &g.body {
        if let GraphStmt::Edge(e) = s {
            let ep: Vec<String> = e.endpoints.iter().map(|p| p.last().name.clone()).collect();
            o.push_str(&format!("-- edge: {}\n", ep.join(" -> ")));
        }
    }
    o.push_str("-- graph 体不投射为 Haskell 代码：HSL 逻辑在 @dhv:hsl-mirror 源镜像内\n");
    o.push('\n');
    o
}

fn hs_impl(imp: &ImplDef) -> String {
    let self_name = hs_type(&imp.self_ty);
    let mut o = String::new();
    match &imp.trait_ty {
        Some(t) => {
            o.push_str(&format!("instance {} {} where\n", hs_type(t), self_name));
            let mut any = false;
            for item in &imp.items {
                match item {
                    ImplItem::Fn(f) => {
                        o.push_str(&format!(
                            "  {} = {}\n",
                            hs_value_name(&f.name.name),
                            hs_stub(&f.name.name)
                        ));
                        any = true;
                    }
                    ImplItem::Const(c) => {
                        o.push_str(&format!(
                            "  {} = {}\n",
                            hs_value_name(&c.name.name),
                            hs_literal_or_stub(&c.name.name, &c.value)
                        ));
                        any = true;
                    }
                    ImplItem::TypeAlias(_) => {}
                }
            }
            if !any {
                o.push_str("  -- (no members)\n");
            }
        }
        // 固有 impl（无 trait）：方法按顶层函数投射（Haskell 没有「类外方法」）
        None => {
            o.push_str(&format!(
                "-- impl {self_name}（固有实现：方法按顶层函数投射）\n"
            ));
            for item in &imp.items {
                match item {
                    ImplItem::Fn(f) => o.push_str(&hs_fn(f)),
                    ImplItem::Const(c) => o.push_str(&hs_const(c)),
                    ImplItem::TypeAlias(a) => o.push_str(&hs_typealias(a)),
                }
            }
        }
    }
    o.push('\n');
    o
}

fn hs_const(c: &ConstDef) -> String {
    let name = hs_value_name(&c.name.name);
    format!(
        "{name} :: {}\n{name} = {}\n\n",
        hs_type(&c.ty),
        hs_literal_or_stub(&c.name.name, &c.value)
    )
}

/// 常量 / 实例常量的值：字面量直出，其余如实回退 `error` 桩
fn hs_literal_or_stub(name: &str, value: &Expr) -> String {
    match &value.kind {
        ExprKind::Literal(lit) => hs_literal(lit),
        _ => hs_stub(name),
    }
}

fn hs_typealias(a: &TypeAliasDef) -> String {
    format!(
        "type {} = {}\n\n",
        hs_type_name(&a.name.name),
        hs_type(&a.ty)
    )
}

fn hs_macro_rules(m: &MacroRulesDefinition) -> String {
    format!(
        "-- macro_rules {} -- not directly translatable to Haskell\n\n",
        hs_value_name(&m.name.name)
    )
}

// ──────────────────────────────────────────────────────
// Literals
// ──────────────────────────────────────────────────────

fn hs_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => {
            format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
        }
        LiteralKind::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => value.to_string(),
        LiteralKind::Char(c) => format!("'{c}'"),
    }
}
