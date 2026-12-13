// Dart 3 backend (Logic tier) —— 类型/签名真实翻译 + 函数体诚实回退契约桩
//
// 能力边界（BNF v1.5 §5.2.1：能力级是每端工具链的属性）：本后端把 HSL 的
// 类型与签名真实投射成 Dart 3，函数体回退到「未翻译」契约桩 —— 与 dhv-ts 的
// dart 产物同形（`throw UnimplementedError(...)` + 围栏内嵌 HSL 源镜像）。
// 不产出半截错误的语句翻译：产物要过 `dart analyze --fatal-infos --fatal-warnings`
// （脚手架还开了 strict-casts / strict-inference / strict-raw-types），任何一处
// 猜错的表达式都让整个产物失败，宁可如实抛未实现。
//
// struct  -> class（named：final 字段 + const 命名构造器）/ class（tuple / unit）
// enum    -> sealed class + 每变体一个子类（Dart 3 的模式匹配按子类分派）
// trait   -> abstract class（方法签名；async 方法 -> Future<T>）
// impl    -> class <Self> extends <Trait>（方法体为契约桩）
// fn      -> 顶层函数（体为契约桩）
// const   -> 顶层 const（非字面量初始化 -> 抛未实现的 getter）
// graph   -> 注释脚手架（拓扑在 @dhv:hsl-mirror 源镜像里，不产出无意义的 main）

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext, Projections};

pub struct DartBackend;

/// 未翻译标记的统一文案（与 dhv-ts decls.ts 的 contractThrow 同字面量：围栏纪律
/// 要求这行不出现换行，格式化器对字符串字面量不折行）
const STUB_HINT: &str = " — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译";

/// 当前生成文件的上下文（`emit_item` 不带目标路径，用线程局部传递）：
/// - `target`：本文件的物理路径（相对 `import` 的基准）；
/// - `homes`：本语言的投射登记表（项名 → 物理路径），跨文件接线的事实源；
/// - `preamble`：`emit_item` 算好的导入行，`file_preamble` 原样返回（围栏之外）。
#[derive(Default, Clone)]
struct FileCtx {
    target: String,
    homes: BTreeMap<String, String>,
    preamble: String,
}

thread_local! {
    static FILE_CTX: RefCell<FileCtx> = RefCell::new(FileCtx::default());
}

fn file_ctx() -> FileCtx {
    FILE_CTX.with(|c| c.borrow().clone())
}

impl CodegenBackend for DartBackend {
    fn lang(&self) -> &'static str {
        "dart"
    }

    fn set_file_context(
        &self,
        target_path: &str,
        projections: &Projections,
        _data_enums: &std::collections::BTreeSet<String>,
    ) {
        let homes = projections.get("dart").cloned().unwrap_or_default();
        FILE_CTX.with(|c| {
            let mut c = c.borrow_mut();
            c.target = target_path.to_string();
            c.homes = homes;
            c.preamble.clear();
        });
    }

    /// 文件级前导：跨文件类型接线（dart 的 import 必须在一切声明之前，
    /// 而围栏是「声明」的一部分 —— 只能放在围栏之外的内核生成区）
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
            "// {}\n",
            crate::sourcemap::generated_header("dart")
        ));
        out.push_str("// HSL-generated Dart 3 code -- do not edit manually\n\n");

        match item {
            Item::Struct(s) => out.push_str(&dart_struct(s)),
            Item::Enum(e) => out.push_str(&dart_enum(e)),
            Item::Trait(t) => out.push_str(&dart_trait(t)),
            Item::Fn(f) => out.push_str(&dart_fn(f)),
            Item::Graph(g) => out.push_str(&dart_graph(g, ctx)),
            Item::Impl(imp) => out.push_str(&dart_impl(imp)),
            Item::Const(c) => out.push_str(&dart_const(c)),
            Item::TypeAlias(a) => out.push_str(&dart_typealias(a)),
            Item::MacroRules(m) => out.push_str(&dart_macro_rules(m)),
            _ => {
                return Err(format!(
                    "dart backend does not support {}",
                    item_kind_name(item)
                ))
            }
        }
        // 声明里引用、且投射到本语言另一文件的类型 -> 相对 import
        let preamble = dart_foreign_imports(&out);
        FILE_CTX.with(|c| c.borrow_mut().preamble = preamble);
        Ok(out)
    }
}

// ──────────────────────────────────────────────────────
// Dart 3 keyword avoidance table (50+ keywords)
// ──────────────────────────────────────────────────────

const DART_KW: &[&str] = &[
    "abstract",
    "as",
    "assert",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "covariant",
    "default",
    "deferred",
    "do",
    "dynamic",
    "else",
    "enum",
    "extends",
    "export",
    "extension",
    "external",
    "factory",
    "false",
    "final",
    "finally",
    "for",
    "function",
    "get",
    "hide",
    "if",
    "implements",
    "import",
    "in",
    "interface",
    "is",
    "late",
    "library",
    "mixin",
    "new",
    "null",
    "on",
    "operator",
    "part",
    "required",
    "rethrow",
    "return",
    "set",
    "show",
    "static",
    "super",
    "switch",
    "sync",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typedef",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

fn dart_ident(s: &str) -> String {
    if DART_KW.contains(&s) {
        format!("{s}$")
    } else {
        s.to_string()
    }
}

// ──────────────────────────────────────────────────────
// 跨文件类型接线（import）
// ──────────────────────────────────────────────────────

/// 标识符字符（跨文件类型名的整词判定用）
fn dart_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// `hay` 里是否出现整词 `needle`（`Action` 命中 `CallTool extends Action`，不命中 `ActionX`）
fn dart_contains_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = hay[start..].find(needle) {
        let idx = start + pos;
        let before_ok = hay[..idx]
            .chars()
            .next_back()
            .map(|c| !dart_ident_char(c))
            .unwrap_or(true);
        let after = idx + needle.len();
        let after_ok = hay[after..]
            .chars()
            .next()
            .map(|c| !dart_ident_char(c))
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        start = after;
    }
    false
}

/// 本文件的跨文件类型 import 块（无依赖时为空串）。
///
/// 判定以**已生成的声明文本**为准（注释行剔除）：签名里引用了别的文件的类型就必须
/// import（否则 dart analyze 报 undefined_class），而产物里没出现的名字绝不能 import
/// （unused_import 是致败的 warning）。函数体不产生名字 —— 产物是契约桩。
fn dart_foreign_imports(decls: &str) -> String {
    let ctx = file_ctx();
    let code: String = decls
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut sources: BTreeSet<String> = BTreeSet::new();
    for (name, path) in &ctx.homes {
        if *path != ctx.target && dart_contains_word(&code, name) {
            sources.insert(path.clone());
        }
    }
    let mut out = String::new();
    for src in &sources {
        out.push_str(&format!(
            "import '{}';\n",
            dart_relative_path(&ctx.target, src)
        ));
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// `from` 文件的目录 → `to` 文件的相对路径（dart 只认相对 import；同目录 = 裸文件名）
fn dart_relative_path(from: &str, to: &str) -> String {
    fn parts(p: &str) -> Vec<String> {
        p.replace('\\', "/")
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }
    let from_parts = parts(from);
    let to_parts = parts(to);
    let from_dir = from_parts.len().saturating_sub(1);
    let to_dir = to_parts.len().saturating_sub(1);
    let mut common = 0;
    while common < from_dir && common < to_dir && from_parts[common] == to_parts[common] {
        common += 1;
    }
    let mut segs: Vec<String> = Vec::new();
    for _ in common..from_dir {
        segs.push("..".into());
    }
    for seg in to_parts.iter().skip(common) {
        segs.push(seg.clone());
    }
    segs.join("/")
}

// ──────────────────────────────────────────────────────
// Type mapping (aligned with registry.ts Dart TypeMap)
// ──────────────────────────────────────────────────────

fn dart_generic_arg(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => dart_type(t),
        GenericArg::Const(c) => match &c.kind {
            ConstArgKind::Literal(lit) => lit.raw.clone(),
            ConstArgKind::Block(_) => "0".into(),
        },
    }
}

fn dart_two_generic_args(args: &[GenericArg]) -> (String, String) {
    let mut it = args.iter();
    (
        it.next()
            .map(dart_generic_arg)
            .unwrap_or_else(|| "dynamic".into()),
        it.next()
            .map(dart_generic_arg)
            .unwrap_or_else(|| "dynamic".into()),
    )
}

fn dart_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(pt) => {
            let name = pt.path.last().name.as_str();
            match name {
                "String" | "str" => "String".into(),
                "char" => "String".into(),
                "bool" => "bool".into(),
                "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64" | "usize" | "isize" => {
                    "int".into()
                }
                "i128" | "u128" => "int".into(),
                "f32" | "f64" => "double".into(),
                "Vec" => format!(
                    "List<{}>",
                    pt.generic_args
                        .first()
                        .map(dart_generic_arg)
                        .unwrap_or_else(|| "dynamic".into())
                ),
                "HashMap" | "BTreeMap" => {
                    let (k, v) = dart_two_generic_args(&pt.generic_args);
                    format!("Map<{}, {}>", k, v)
                }
                "HashSet" | "BTreeSet" => format!(
                    "Set<{}>",
                    pt.generic_args
                        .first()
                        .map(dart_generic_arg)
                        .unwrap_or_else(|| "dynamic".into())
                ),
                "Option" => format!(
                    "{}?",
                    pt.generic_args
                        .first()
                        .map(dart_generic_arg)
                        .unwrap_or_else(|| "dynamic".into())
                ),
                "Result" => {
                    // Dart 用异常而不是 Result：成功分支的类型即返回值类型
                    if !pt.generic_args.is_empty() {
                        dart_generic_arg(&pt.generic_args[0])
                    } else {
                        "dynamic".into()
                    }
                }
                "Box" => {
                    if !pt.generic_args.is_empty() {
                        dart_generic_arg(&pt.generic_args[0])
                    } else {
                        "dynamic".into()
                    }
                }
                "unit" => "void".into(),
                _ => dart_ident(name),
            }
        }
        TypeKind::Ref { inner, .. } => dart_type(inner),
        TypeKind::Tuple(elems) => {
            if elems.is_empty() {
                "void".into()
            } else if elems.len() == 1 {
                // Dart 3 的单元素 record 类型必须写成 `(T,)`
                format!("({},)", dart_type(&elems[0]))
            } else {
                // Dart 3 Record type
                let es: Vec<String> = elems.iter().map(dart_type).collect();
                format!("({})", es.join(", "))
            }
        }
        TypeKind::Array { elem, .. } => format!("List<{}>", dart_type(elem)),
        TypeKind::Slice(inner) => format!("List<{}>", dart_type(inner)),
        TypeKind::Paren(inner) => dart_type(inner),
        TypeKind::Never => "Never".into(),
        TypeKind::FnPtr { params, ret } => {
            let r = ret
                .as_ref()
                .map(|t| dart_type(t))
                .unwrap_or_else(|| "void".into());
            format!(
                "{} Function({})",
                r,
                params.iter().map(dart_type).collect::<Vec<_>>().join(", ")
            )
        }
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "dynamic".into(),
    }
}

/// 返回类型：async 函数在 Dart 里必须包成 `Future<T>`
fn dart_ret(ty: Option<&Type>, is_async: bool) -> String {
    let base = ty.map(dart_type).unwrap_or_else(|| "void".into());
    if is_async {
        format!("Future<{}>", base)
    } else {
        base
    }
}

// ──────────────────────────────────────────────────────
// Parameters / 契约桩
// ──────────────────────────────────────────────────────

fn dart_param(p: &Param) -> Option<String> {
    match &p.kind {
        ParamKind::Self_(_) => None,
        ParamKind::Pattern(pat) => {
            let name = match &pat.kind {
                PatternKind::Ident { name, .. } => dart_ident(&name.name),
                _ => "arg".into(),
            };
            Some(format!("{} {}", dart_type(&p.ty), name))
        }
    }
}

/// 未翻译函数体：抛出如实的未实现异常（类型上 Never 可赋给任何返回类型）
fn dart_stub_body(name: &str, indent: usize) -> String {
    let ind = "  ".repeat(indent);
    format!("{ind}throw UnimplementedError(\n{ind}  'dhv: {name} 未翻译{STUB_HINT}',\n{ind});\n")
}

fn dart_field_name(f: &FieldDef, index: usize) -> String {
    match &f.name {
        Some(n) => dart_ident(&n.name),
        None => format!("${index}"),
    }
}

// ──────────────────────────────────────────────────────
// Item translation
// ──────────────────────────────────────────────────────

fn dart_struct(s: &StructDef) -> String {
    let name = dart_ident(&s.name.name);
    match &s.kind {
        StructKind::Named(fields) => {
            let mut o = format!("class {name} {{\n");
            for (i, f) in fields.iter().enumerate() {
                o.push_str(&format!(
                    "  final {} {};\n",
                    dart_type(&f.ty),
                    dart_field_name(f, i)
                ));
            }
            let params: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| format!("required this.{}", dart_field_name(f, i)))
                .collect();
            if params.is_empty() {
                o.push_str(&format!("  const {name}();\n"));
            } else {
                o.push_str(&format!("  const {name}({{{}}});\n", params.join(", ")));
            }
            o.push_str("}\n\n");
            o
        }
        StructKind::Tuple(fields) => {
            let mut o = format!("class {name} {{\n");
            for (i, f) in fields.iter().enumerate() {
                o.push_str(&format!("  final {} ${i};\n", dart_type(&f.ty)));
            }
            if fields.is_empty() {
                o.push_str(&format!("  const {name}();\n"));
            } else {
                let params: Vec<String> = (0..fields.len()).map(|i| format!("this.${i}")).collect();
                o.push_str(&format!("  const {name}({});\n", params.join(", ")));
            }
            o.push_str("}\n\n");
            o
        }
        StructKind::Unit => format!("class {name} {{\n  const {name}();\n}}\n\n"),
    }
}

fn dart_enum(e: &EnumDef) -> String {
    let name = dart_ident(&e.name.name);
    // 基类必须有 const 构造器：子类的 `const X()` 会调用 super()，否则 dart analyze
    // 报「A constant constructor can't call a non-constant super constructor」
    let mut o = format!("sealed class {name} {{\n  const {name}();\n}}\n\n");
    for v in &e.variants {
        let vn = dart_ident(&v.name.name);
        match &v.fields {
            StructKind::Unit => {
                o.push_str(&format!(
                    "class {vn} extends {name} {{\n  const {vn}();\n}}\n\n"
                ));
            }
            StructKind::Named(fields) => {
                o.push_str(&format!("class {vn} extends {name} {{\n"));
                for (i, f) in fields.iter().enumerate() {
                    o.push_str(&format!(
                        "  final {} {};\n",
                        dart_type(&f.ty),
                        dart_field_name(f, i)
                    ));
                }
                let params: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| format!("required this.{}", dart_field_name(f, i)))
                    .collect();
                o.push_str(&format!("  const {vn}({{{}}});\n", params.join(", ")));
                o.push_str("}\n\n");
            }
            StructKind::Tuple(fields) => {
                o.push_str(&format!("class {vn} extends {name} {{\n"));
                for (i, f) in fields.iter().enumerate() {
                    o.push_str(&format!("  final {} ${i};\n", dart_type(&f.ty)));
                }
                let params: Vec<String> = (0..fields.len()).map(|i| format!("this.${i}")).collect();
                o.push_str(&format!("  const {vn}({});\n", params.join(", ")));
                o.push_str("}\n\n");
            }
        }
    }
    o
}

fn dart_trait(t: &TraitDef) -> String {
    let name = dart_ident(&t.name.name);
    let mut o = format!("abstract class {name} {{\n");
    for ti in &t.items {
        match ti {
            TraitItem::FnSig(sig) => o.push_str(&dart_method_sig(
                &sig.name.name,
                &sig.params,
                sig.ret.as_ref(),
                sig.is_async,
            )),
            // 默认实现同样回退契约桩：语法形态与签名一致，行为如实标未实现
            TraitItem::Fn(f) => {
                let ps: Vec<String> = f.params.iter().filter_map(dart_param).collect();
                let r = dart_ret(f.ret.as_ref(), f.is_async);
                let async_kw = if f.is_async { "async " } else { "" };
                o.push_str(&format!(
                    "  {r} {}({}) {async_kw}{{\n",
                    dart_ident(&f.name.name),
                    ps.join(", ")
                ));
                o.push_str(&dart_stub_body(&f.name.name, 2));
                o.push_str("  }\n");
            }
            TraitItem::Const(_) | TraitItem::TypeAlias(_) => {}
        }
    }
    o.push_str("}\n\n");
    o
}

fn dart_method_sig(name: &str, params: &[Param], ret: Option<&Type>, is_async: bool) -> String {
    let ps: Vec<String> = params.iter().filter_map(dart_param).collect();
    format!(
        "  {} {}({});\n",
        dart_ret(ret, is_async),
        dart_ident(name),
        ps.join(", ")
    )
}

fn dart_fn(f: &FnDef) -> String {
    let name = dart_ident(&f.name.name);
    let ps: Vec<String> = f.params.iter().filter_map(dart_param).collect();
    let async_kw = if f.is_async { "async " } else { "" };
    let mut o = format!(
        "{} {}({}) {async_kw}{{\n",
        dart_ret(f.ret.as_ref(), f.is_async),
        name,
        ps.join(", ")
    );
    o.push_str(&dart_stub_body(&f.name.name, 1));
    o.push_str("}\n\n");
    o
}

fn dart_graph(g: &GraphDef, ctx: &CodegenContext) -> String {
    let mut o = format!("// graph {} -- scale: {:?}\n", g.name.name, ctx.scale);
    let nodes: Vec<String> = g
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Node(n) => Some(n.name.name.clone()),
            _ => None,
        })
        .collect();
    if nodes.is_empty() {
        o.push_str("// topology: (no nodes)\n");
    } else {
        o.push_str(&format!("// nodes: {}\n", nodes.join(", ")));
    }
    let mut edges = 0usize;
    for s in &g.body {
        if let GraphStmt::Edge(e) = s {
            edges += 1;
            let ep: Vec<String> = e.endpoints.iter().map(|p| p.last().name.clone()).collect();
            o.push_str(&format!("// edge: {}\n", ep.join(" -> ")));
        }
    }
    if edges == 0 {
        o.push_str("// edge: (none)\n");
    }
    o.push_str("// graph 体不投射为 Dart 代码：HSL 逻辑在 @dhv:hsl-mirror 源镜像内\n");
    o.push('\n');
    o
}

fn dart_impl(imp: &ImplDef) -> String {
    let sn = dart_type(&imp.self_ty);
    let tn = imp.trait_ty.as_ref().map(dart_type);
    let mut o = match &tn {
        Some(tn) => format!("class {sn} extends {tn} {{\n"),
        None => format!("class {sn} {{\n"),
    };
    for item in &imp.items {
        match item {
            ImplItem::Fn(f) => {
                let fn_ = dart_ident(&f.name.name);
                let ps: Vec<String> = f.params.iter().filter_map(dart_param).collect();
                let async_kw = if f.is_async { "async " } else { "" };
                o.push_str(&format!(
                    "  {} {}({}) {async_kw}{{\n",
                    dart_ret(f.ret.as_ref(), f.is_async),
                    fn_,
                    ps.join(", ")
                ));
                o.push_str(&dart_stub_body(&f.name.name, 2));
                o.push_str("  }\n");
            }
            ImplItem::Const(c) => {
                let ty = dart_type(&c.ty);
                if let ExprKind::Literal(lit) = &c.value.kind {
                    o.push_str(&format!(
                        "  static const {} {} = {};\n",
                        ty,
                        dart_ident(&c.name.name),
                        dart_literal(lit)
                    ));
                } else {
                    o.push_str(&format!(
                        "  static {} get {} => throw UnimplementedError('dhv: {} 未翻译{STUB_HINT}');\n",
                        ty,
                        dart_ident(&c.name.name),
                        c.name.name
                    ));
                }
            }
            ImplItem::TypeAlias(_) => {}
        }
    }
    o.push_str("}\n\n");
    o
}

fn dart_const(c: &ConstDef) -> String {
    let name = dart_ident(&c.name.name);
    let ty = dart_type(&c.ty);
    match &c.value.kind {
        ExprKind::Literal(lit) => format!("const {} {} = {};\n\n", ty, name, dart_literal(lit)),
        _ => format!(
            "{ty} get {name} => throw UnimplementedError('dhv: {} 未翻译{STUB_HINT}');\n\n",
            c.name.name
        ),
    }
}

fn dart_typealias(a: &TypeAliasDef) -> String {
    let mut aliased = dart_type(&a.ty);
    if aliased == "void" {
        aliased = "()".into();
    }
    format!("typedef {} = {};\n\n", dart_ident(&a.name.name), aliased)
}

fn dart_macro_rules(m: &MacroRulesDefinition) -> String {
    format!(
        "// macro_rules {} -- not directly translatable to Dart\n\n",
        dart_ident(&m.name.name)
    )
}

// ──────────────────────────────────────────────────────
// Literals
// ──────────────────────────────────────────────────────

fn dart_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => {
            format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
        }
        LiteralKind::Bool(b) => {
            if *b {
                "true".into()
            } else {
                "false".into()
            }
        }
        LiteralKind::Int { value, .. } => {
            let s = value.to_string();
            if *value < 0 {
                format!("({s})")
            } else {
                s
            }
        }
        LiteralKind::Float { value, .. } => {
            let s = value.to_string();
            if s.contains('.') {
                s
            } else {
                format!("{s}.0")
            }
        }
        LiteralKind::Char(c) => format!("'{c}'"),
    }
}
