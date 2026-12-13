// ============================================================================
// dhv/src/codegen/contract_tier/script.rs — 契约层 · Web / 脚本语言组
// ----------------------------------------------------------------------------
// JavaScript / PHP / Lua / Perl / Ruby。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / implDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的文件级前导
// 与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言回落到
// 旧 contract.rs 模板。
//
// 文件级约定（Emitted 的 preamble / postscript，围栏之外）：
//   javascript 跨文件 struct 工厂的 import 行（相对路径、去扩展名）
//   php        `<?php`（其后空一行：php-cs-fixer 的 blank_line_after_opening_tag）
//   perl       `use strict; use warnings;`（前导）+ `1;`（收尾；perl -c / require 要求文件
//              以真值语句结束）
//   ruby       `# frozen_string_literal: true`（必须是文件首行；其后空一行）
//
// Ruby 自旧 ruby_backend.rs（Logic 层）移植而来：旧后端对译不了的构造静默丢内容
// （`let` 绑定 / 宏语句 / 路径限定名 / format! 实参 / 枚举模式），产物语法合法但运行
// 必然出错 —— 契约层的「未翻译」桩是如实的回退。旧文件保留为参考实现，不再注册。
// ============================================================================

use std::collections::BTreeMap;

use super::{
    camel, fn_header, lower1, pattern_name, snake_lower, snake_upper, Cx, Emitted, FnLike,
};
use crate::ast::*;
use crate::codegen::eval_interp_public;

/// 本组已移植的语言（空 = 全部回落旧模板）
pub(super) const LANGS: &[&str] = &["javascript", "php", "lua", "perl", "ruby"];

/// 投射一个逻辑项：围栏外的文件级前导 / 收尾 + 围栏内的声明正文
pub(super) fn emit_item(cx: &Cx, item: &Item) -> Result<Emitted, String> {
    let body = match item {
        Item::Struct(d) => struct_decl(cx, d),
        Item::Enum(d) => enum_decl(cx, d),
        Item::Trait(d) => trait_decl(cx, d),
        Item::Impl(d) => impl_decl(cx, d),
        Item::Fn(d) => fn_decl(cx, d, None),
        Item::Const(d) => const_decl(cx, d),
        Item::TypeAlias(d) => typealias_decl(cx, d),
        Item::Graph(d) => graph_decl(cx, d),
        // mod.rs 在分派前把 StaticResource 交给 emit_static_resource / 把 Export 解包；
        // 这里保留两条直调路径，语义与默认实现一致
        Item::StaticResource(d) => static_body(d),
        Item::Export(e) => return emit_item(cx, &e.item),
        Item::Import(_) => {
            return Err(format!(
                "{} 后端不投射 import 声明（跨文件接线由生成器的导入行负责）",
                cx.lang.name
            ))
        }
        Item::MacroRules(m) => {
            return Err(format!(
                "{} 后端不投射 macro_rules {}（宏无跨语言对应物）",
                cx.lang.name, m.name.name
            ))
        }
        Item::MacroCall { .. } => return Err(format!("{} 后端不投射语句级宏调用", cx.lang.name)),
    };
    Ok(Emitted {
        preamble: preamble(cx, item),
        body,
        postscript: postscript(cx),
    })
}

// ---------------------------------------------------------------------------
// 文件级前导 / 收尾（围栏之外）
// ---------------------------------------------------------------------------

fn preamble(cx: &Cx, item: &Item) -> String {
    match cx.id() {
        // PHP 的 `<?php` 必须是文件第一条语句；`<?php` 之后空一行（php-cs-fixer 的
        // blank_line_after_opening_tag 实测）
        "php" => "<?php\n\n".to_string(),
        "javascript" => js_imports(cx, item),
        // 与 perlcritic 脚手架同口径（severity 1 含 strict / warnings 两策略）：
        // 这两行必须在任何可能用到裸字 / 未声明变量的代码之前
        "perl" => "use strict;\nuse warnings;\n\n".to_string(),
        // Ruby 的字符串冻结魔法注释：只在文件首行才生效；其后空一行
        // （RuboCop 的 Layout/EmptyLineAfterMagicComment）
        "ruby" => "# frozen_string_literal: true\n\n".to_string(),
        _ => String::new(),
    }
}

fn postscript(cx: &Cx) -> String {
    // Perl 要求文件以真值语句结束（perl -c / require 均检查）
    if cx.id() == "perl" {
        "1;\n".to_string()
    } else {
        String::new()
    }
}

/// javascript 的跨文件类型接线（与 dhv-ts importHeaderForTypeDeps 的 js 分支同规则）：
/// `import { X } from './stem';` —— 相对路径、去扩展名，按源文件分组、名字升序。
///
/// 契约层的签名类型只出现在 JSDoc 注释里（没有活体翻译的语句消费它们），裸导入会被
/// eslint no-unused-vars 判「定义未使用」。生成物对「刻意未用」的约定是下划线前缀
/// （varsIgnorePattern `^_`），所以导入绑定写成 `X as _X`：模块级导出名仍是 `X`。
fn js_imports(cx: &Cx, item: &Item) -> String {
    let mut by_src: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, path) in cx.foreign_types(item) {
        by_src.entry(path).or_default().push(camel(&name));
    }
    let mut out = String::new();
    for (path, mut names) in by_src {
        names.sort();
        names.dedup();
        let spec = import_spec(&cx.path, &path);
        let bound = names
            .iter()
            .map(|n| format!("{n} as _{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("import {{ {bound} }} from '{spec}';\n"));
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// 相对导入路径（与 dhv-ts 的 tsImportPath 同算法）：相对导入方所在目录、去 `.js`、
/// 无 `../` 前缀时补 `./`
fn import_spec(from_file: &str, to_file: &str) -> String {
    let from: Vec<&str> = from_file.split('/').collect();
    let to: Vec<&str> = to_file.split('/').collect();
    let from_dir = from.len().saturating_sub(1);
    let mut common = 0;
    while common < from_dir && common + 1 < to.len() && from[common] == to[common] {
        common += 1;
    }
    let mut parts: Vec<String> = (common..from_dir).map(|_| "..".to_string()).collect();
    parts.extend(to[common..].iter().map(|s| (*s).to_string()));
    let mut rel = parts.join("/");
    if let Some(stem) = rel.strip_suffix(".js") {
        rel = stem.to_string();
    }
    if rel.starts_with('.') {
        rel
    } else {
        format!("./{rel}")
    }
}

// ---------------------------------------------------------------------------
// 结构体 / 枚举
// ---------------------------------------------------------------------------

/// 字段视图：具名字段直出；元组字段合成 `f0/f1…`（与 decls.ts 的 variantFields 同约定，
/// 保证元组载荷不丢失）
fn fields_of(kind: &StructKind) -> Vec<(String, &Type)> {
    match kind {
        StructKind::Named(fields) => fields
            .iter()
            .map(|f| {
                let name = f
                    .name
                    .as_ref()
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| "field".to_string());
                (name, &f.ty)
            })
            .collect(),
        StructKind::Tuple(fields) => fields
            .iter()
            .enumerate()
            .map(|(i, f)| (format!("f{i}"), &f.ty))
            .collect(),
        StructKind::Unit => Vec::new(),
    }
}

fn names_of(fields: &[(String, &Type)]) -> String {
    fields
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn struct_decl(cx: &Cx, d: &StructDef) -> String {
    let name = &d.name.name;
    let fields = fields_of(&d.kind);
    let params = names_of(&fields);
    let mut out: Vec<String> = Vec::new();
    match cx.id() {
        "javascript" => {
            // JS 无接口：JSDoc 契约 + 工厂函数（无类）
            let doc = fields
                .iter()
                .map(|(n, t)| format!("{n}: {}", cx.ty(t)))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!(
                "/** @typedef {{Object}} {name} HSL struct 契约：{doc} */"
            ));
            out.push(format!("export function {}({params}) {{", camel(name)));
            if fields.is_empty() {
                out.push("    return {};".to_string());
            } else {
                out.push(format!("    return {{ {params} }};"));
            }
            out.push("}".to_string());
        }
        "php" => {
            // PSR-12：类声明的开花括号独占一行（php-cs-fixer braces_position 实测）
            out.push(format!("final class {name}"));
            out.push("{".to_string());
            out.push("    public function __construct(".to_string());
            for (n, t) in &fields {
                out.push(format!("        public readonly {} ${n},", cx.ty(t)));
            }
            out.push("    ) {}".to_string());
            out.push("}".to_string());
        }
        "lua" => {
            out.push(format!("{name} = {{}}"));
            out.push(format!("{name}.__index = {name}"));
            out.push(format!("function {name}.new({params})"));
            out.push(format!("    local self = setmetatable({{}}, {name})"));
            for (n, _) in &fields {
                out.push(format!("    self.{n} = {n}"));
            }
            out.push("    return self".to_string());
            out.push("end".to_string());
        }
        "perl" => {
            out.push(format!("package {name};"));
            out.push("sub new {".to_string());
            out.push("    my ($class, %args) = @_;".to_string());
            if fields.is_empty() {
                out.push("    my $self = {};".to_string());
            } else {
                let pairs = fields
                    .iter()
                    .map(|(n, _)| format!("{n} => $args{{{n}}}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push(format!("    my $self = {{ {pairs} }};"));
            }
            out.push("    return bless $self, $class;".to_string());
            out.push("}".to_string());
        }
        "ruby" => {
            // Ruby 的 Struct（keyword_init: true）：字段即关键字形参，访问器由 Struct 生成
            // （decls.ts 同形）。无字段时不能留空的实参位
            //（`Struct.new(, keyword_init: true)` 是语法错误）
            let mut args: Vec<String> = fields.iter().map(|(n, _)| format!(":{n}")).collect();
            args.push("keyword_init: true".to_string());
            out.push(format!("{name} = Struct.new({})", args.join(", ")));
        }
        other => unreachable!("script 组不含语言 {other}"),
    }
    out.join("\n")
}

fn enum_decl(cx: &Cx, d: &EnumDef) -> String {
    let name = &d.name.name;
    let mut out: Vec<String> = Vec::new();
    match cx.id() {
        "javascript" => {
            // JS：标签对象 + 变体工厂（无类型语法）
            out.push(format!("// {name} — HSL enum 和类型（标签对象）"));
            for v in &d.variants {
                let fields = fields_of(&v.fields);
                let vname = &v.name.name;
                if fields.is_empty() {
                    out.push(format!(
                        "export const {} = {{ kind: '{vname}' }};",
                        snake_upper(vname)
                    ));
                } else {
                    out.push(format!("export function {vname}({}) {{", names_of(&fields)));
                    out.push(format!(
                        "    return {{ kind: '{vname}', {} }};",
                        names_of(&fields)
                    ));
                    out.push("}".to_string());
                }
            }
        }
        "php" => {
            // 基类不声明构造器：`final private function __construct() {}` 既非法
            // （final+private）又会让子类的构造器覆盖失败
            out.push(format!("abstract class {name}"));
            out.push("{".to_string());
            out.push("    protected function __construct() {}".to_string());
            out.push("}".to_string());
            for v in &d.variants {
                let fields = fields_of(&v.fields);
                out.push(format!("final class {} extends {name}", v.name.name));
                out.push("{".to_string());
                out.push("    public function __construct(".to_string());
                for (n, t) in &fields {
                    out.push(format!("        public readonly {} ${n},", cx.ty(t)));
                }
                out.push("    ) {}".to_string());
                out.push("}".to_string());
            }
        }
        "lua" => {
            // 无静态和类型：表常量 + 变体工厂（载荷字段直出）
            out.push(format!("{name} = {{}}"));
            for v in &d.variants {
                let fields = fields_of(&v.fields);
                let vname = &v.name.name;
                if fields.is_empty() {
                    out.push(format!("{name}.{vname} = {{ kind = '{vname}' }}"));
                } else {
                    out.push(format!("function {name}.{vname}({})", names_of(&fields)));
                    let pairs = fields
                        .iter()
                        .map(|(n, _)| format!("{n} = {n}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push(format!("    return {{ kind = '{vname}', {pairs} }}"));
                    out.push("end".to_string());
                }
            }
        }
        "perl" => {
            // 无静态和类型：注释契约 + 运行期 kind 标签约定（decls.ts 的 taggedUnionFallback）
            out.push(cx.cline(&format!("enum {name}（HSL 和类型）— Perl 契约:")));
            for v in &d.variants {
                let fields = fields_of(&v.fields);
                let payload = if fields.is_empty() {
                    String::new()
                } else {
                    let list = fields
                        .iter()
                        .map(|(n, t)| format!("{n}: {}", cx.ty(t)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(" {{ {list} }}")
                };
                out.push(cx.cline(&format!("  | {}{payload}", v.name.name)));
            }
            out.push(cx.cline("运行期约定：值携带 kind 标签（字符串）+ 负载字段"));
            let mk = format!("{}_variant", lower1(name));
            out.push(format!(
                "sub {mk} {{ my ($kind, %fields) = @_; \
                 return bless {{ kind => $kind, %fields }}, '{name}'; }}"
            ));
        }
        "ruby" => {
            // 类层级的和类型（decls.ts 同形）：数据变体继承基类、带访问器与构造器；
            // 单元变体是基类下的单例类（`.instance`）+ 常量别名
            out.push(format!("# {name} — HSL enum 和类型"));
            out.push(format!("class {name}; end"));
            for v in &d.variants {
                let fields = fields_of(&v.fields);
                let vname = &v.name.name;
                if fields.is_empty() {
                    out.push(format!("class {vname} < {name}"));
                    out.push("  def self.instance = @instance ||= new".to_string());
                    out.push("end".to_string());
                    out.push(format!("{} = {vname}.instance", snake_upper(vname)));
                } else {
                    out.push(format!("class {vname} < {name}"));
                    // 多个访问器写在同一个 attr_accessor 调用里（逐个 `attr_accessor :a, attr_accessor :b`
                    // 是语法错误：ruby -c 实测）
                    let syms: Vec<String> = fields.iter().map(|(n, _)| format!(":{n}")).collect();
                    out.push(format!("  attr_accessor {}", syms.join(", ")));
                    out.push(format!("  def initialize({})", names_of(&fields)));
                    for (n, _) in &fields {
                        out.push(format!("    @{n} = {n}"));
                    }
                    out.push("  end".to_string());
                    out.push("end".to_string());
                }
            }
        }
        other => unreachable!("script 组不含语言 {other}"),
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// trait / impl
// ---------------------------------------------------------------------------

/// trait 方法（带默认体的 Fn 与纯签名 FnSig 同形打印）
enum Method<'a> {
    Fn(&'a FnDef),
    Sig(&'a FnSig),
}

impl FnLike for Method<'_> {
    fn is_async(&self) -> bool {
        match self {
            Method::Fn(f) => f.is_async,
            Method::Sig(s) => s.is_async,
        }
    }
    fn name(&self) -> &Ident {
        match self {
            Method::Fn(f) => &f.name,
            Method::Sig(s) => &s.name,
        }
    }
    fn params(&self) -> &[Param] {
        match self {
            Method::Fn(f) => &f.params,
            Method::Sig(s) => &s.params,
        }
    }
    fn ret(&self) -> Option<&Type> {
        match self {
            Method::Fn(f) => f.ret.as_ref(),
            Method::Sig(s) => s.ret.as_ref(),
        }
    }
}

fn trait_decl(cx: &Cx, d: &TraitDef) -> String {
    let name = &d.name.name;
    let methods: Vec<Method> = d
        .items
        .iter()
        .filter_map(|it| match it {
            TraitItem::Fn(f) => Some(Method::Fn(f)),
            TraitItem::FnSig(s) => Some(Method::Sig(s)),
            TraitItem::Const(_) | TraitItem::TypeAlias(_) => None,
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    match cx.id() {
        "javascript" => {
            // JS：JSDoc 契约（运行期鸭子类型）
            out.push(format!(
                "/** @interface {name} — HSL trait 契约（JS 运行期鸭子类型）"
            ));
            for m in &methods {
                let args = param_names(m, false).join(", ");
                let asyn = if m.is_async() { " [async]" } else { "" };
                out.push(format!(" * {}({args}){asyn}", m.name().name));
            }
            out.push(" */".to_string());
        }
        "php" => {
            // PSR-12：接口的开花括号独占一行（php-cs-fixer braces_position 实测）
            out.push(format!("interface {name}"));
            out.push("{".to_string());
            for m in &methods {
                let header = fn_header(cx, m, false, "");
                out.push(format!("    public {}{};", header.head, header.ret));
            }
            out.push("}".to_string());
        }
        "ruby" => {
            // module 即鸭子类型的接口：方法带「未翻译」桩体（Ruby 没有抽象方法语法）。
            // 说明注释独占一行（`module X  # …` 触发 RuboCop 的 Style/CommentedKeyword）
            out.push(format!("# {name} — HSL trait"));
            out.push(format!("module {name}"));
            for m in &methods {
                out.push(format!(
                    "  def {}({})",
                    m.name().name,
                    param_names(m, false).join(", ")
                ));
                out.push(format!(
                    "    raise NotImplementedError, '{}#{}'",
                    name,
                    m.name().name
                ));
                out.push("  end".to_string());
            }
            out.push("end".to_string());
        }
        _ => {
            // Lua / Perl：无静态类型系统 —— 方法契约注释
            out.push(cx.cline(&format!("trait {name}（HSL trait）— 方法契约:")));
            for m in &methods {
                let args = m
                    .params()
                    .iter()
                    .filter(|p| !is_self(p))
                    .map(|p| format!("{}: {}", param_name(p), cx.ty(&p.ty)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = m
                    .ret()
                    .map(|t| format!(" -> {}", cx.ty(t)))
                    .unwrap_or_default();
                out.push(cx.cline(&format!("  · {}({args}){ret}", m.name().name)));
            }
        }
    }
    out.join("\n")
}

fn impl_decl(cx: &Cx, d: &ImplDef) -> String {
    let type_name = type_path_name(&d.self_ty);
    let trait_note = d
        .trait_ty
        .as_ref()
        .map(|t| format!(" for {}", path_text_of_type(t)))
        .unwrap_or_default();
    let methods: Vec<&FnDef> = d
        .items
        .iter()
        .filter_map(|it| match it {
            ImplItem::Fn(f) => Some(f),
            ImplItem::Const(_) | ImplItem::TypeAlias(_) => None,
        })
        .collect();
    let mut out: Vec<String> = Vec::new();
    match cx.id() {
        "javascript" => {
            for m in &methods {
                out.push(fn_decl(cx, *m, Some(&type_name)));
            }
        }
        "php" => {
            for m in &methods {
                let params = m
                    .params
                    .iter()
                    .filter(|p| !is_self(p))
                    .map(|p| format!("{} ${}", cx.ty(&p.ty), param_name(p)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let ret = m
                    .ret
                    .as_ref()
                    .map(|t| format!(": {}", cx.ty(t)))
                    .unwrap_or_default();
                out.push(format!(
                    "function {type_name}_{}({params}){ret}",
                    m.name.name
                ));
                out.push("{".to_string());
                out.push(cx.unimpl("    ", &format!("{type_name}_{} 未翻译", m.name.name), None));
                out.push("}".to_string());
            }
        }
        "ruby" => {
            // 重新打开类（Ruby 没有 impl 块）：接收者隐式为 self，形参里不出现 self；
            // 方法体是如实的「未翻译」桩
            out.push(cx.cline(&format!("{type_name} — HSL impl{trait_note}")));
            out.push(format!("class {type_name}"));
            for m in &methods {
                out.push(format!(
                    "  def {}({})",
                    m.name.name,
                    param_names(*m, false).join(", ")
                ));
                out.push(cx.unimpl(
                    "    ",
                    &format!("{type_name}_{} 未翻译", m.name.name),
                    Some(*m as &dyn FnLike),
                ));
                out.push("  end".to_string());
            }
            out.push("end".to_string());
        }
        _ => {
            // Lua / Perl：无 impl 语法 —— 契约注释 + 自由函数桩（decls.ts 的 default 分支）
            out.push(cx.cline(&format!("impl {type_name}{trait_note} — 方法:")));
            for m in &methods {
                out.push(cx.cline(&format!("  · {}（见围栏 HSL 源）", m.name.name)));
            }
            for m in &methods {
                out.push(fn_decl(cx, *m, Some(&type_name)));
            }
        }
    }
    out.join("\n")
}

fn type_path_name(t: &Type) -> String {
    match &t.kind {
        TypeKind::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.name.clone())
            .unwrap_or_default(),
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => type_path_name(inner),
        _ => String::new(),
    }
}

fn path_text_of_type(t: &Type) -> String {
    match &t.kind {
        TypeKind::Path(p) => p
            .path
            .segments
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join("::"),
        _ => type_path_name(t),
    }
}

// ---------------------------------------------------------------------------
// 函数
// ---------------------------------------------------------------------------

fn is_self(p: &Param) -> bool {
    matches!(p.kind, ParamKind::Self_(_))
}

fn param_name(p: &Param) -> String {
    match &p.kind {
        ParamKind::Pattern(pat) => pattern_name(pat).unwrap_or_else(|| "arg".to_string()),
        ParamKind::Self_(_) => "self".to_string(),
    }
}

/// 非 self 形参名；`underscore` = JS 契约桩的「刻意未用」约定（muffleParamNames）
fn param_names(f: &impl FnLike, underscore: bool) -> Vec<String> {
    f.params()
        .iter()
        .filter(|p| !is_self(p))
        .map(|p| {
            let n = param_name(p);
            if underscore && !n.starts_with('_') {
                format!("_{n}")
            } else {
                n
            }
        })
        .collect()
}

/// 函数（`self_type` 非空 = impl 方法，JS 的契约桩按方法处理：self 作首形参）
fn fn_decl(cx: &Cx, f: &impl FnLike, self_type: Option<&str>) -> String {
    let fence_name = match self_type {
        Some(t) => format!("{}_{}", t, f.name().name),
        None => f.name().name.clone(),
    };
    let what = format!("{fence_name} 未翻译");
    let mut out: Vec<String> = Vec::new();
    match cx.id() {
        "javascript" => {
            let mut args = Vec::new();
            if self_type.is_some() {
                args.push("self".to_string());
            }
            args.extend(param_names(f, true));
            let asyn = if f.is_async() { "async " } else { "" };
            out.push(format!(
                "export {asyn}function {}({}) {{",
                f.name().name,
                args.join(", ")
            ));
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        "php" => {
            // PSR-12：函数的开花括号独占一行（php-cs-fixer braces_position 实测）
            let header = fn_header(cx, f, false, "");
            out.push(format!("{}{}", header.head, header.ret));
            out.push("{".to_string());
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        "lua" => {
            out.push(format!(
                "function {}({})",
                f.name().name,
                param_names(f, false).join(", ")
            ));
            out.push(cx.unimpl("    ", &what, None));
            out.push("end".to_string());
        }
        "perl" => {
            let args = param_names(f, false)
                .iter()
                .map(|n| format!("${n}"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("sub {} {{", f.name().name));
            out.push(format!("    my ({args}) = @_;"));
            out.push(cx.unimpl("    ", &what, None));
            out.push("}".to_string());
        }
        "ruby" => {
            // def … end；形参不带类型（Ruby 没有参数类型标注语法；`def f(x: T)` 是必填
            // 关键字参数，按位置调用会出错），桩体是如实的「未翻译」回退
            out.push(format!(
                "def {}({})",
                f.name().name,
                param_names(f, false).join(", ")
            ));
            out.push(cx.unimpl("  ", &what, Some(f as &dyn FnLike)));
            out.push("end".to_string());
        }
        other => unreachable!("script 组不含语言 {other}"),
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// 常量 / 类型别名
// ---------------------------------------------------------------------------

fn const_decl(cx: &Cx, d: &ConstDef) -> String {
    let val = const_value(&d.value);
    let ty = cx.ty(&d.ty);
    match cx.id() {
        "javascript" => format!(
            "export const {} = {};",
            snake_upper(&d.name.name),
            val.unwrap_or_else(|| "undefined".to_string())
        ),
        "php" => format!(
            "const {} = {};",
            d.name.name.to_uppercase(),
            val.unwrap_or_else(|| "null".to_string())
        ),
        "lua" => format!(
            "{} = {}  -- {ty}",
            d.name.name,
            val.unwrap_or_else(|| "nil".to_string())
        ),
        "perl" => cx.cline(&format!(
            "const {}: {ty} = {}（契约）",
            d.name.name,
            val.unwrap_or_else(|| "?".to_string())
        )),
        // Ruby 常量必须大写开头（snakeUpper）；类型落在行尾注释里
        "ruby" => format!(
            "{} = {}  # {ty}",
            snake_upper(&d.name.name),
            val.unwrap_or_else(|| "nil".to_string())
        ),
        other => unreachable!("script 组不含语言 {other}"),
    }
}

/// 字面量常量值（与 decls.ts 的 exprLitText 同规则；非字面量 → None）
fn const_value(e: &Expr) -> Option<String> {
    let ExprKind::Literal(lit) = &e.kind else {
        return None;
    };
    Some(match &lit.kind {
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            let s = value.to_string();
            // f64 整值（`1.0` → "1"）必须补 `.0`：否则 rust / php 的浮点常量退化成整数
            if s.contains(['.', 'e', 'E']) {
                s
            } else {
                format!("{s}.0")
            }
        }
        LiteralKind::Bool(b) => b.to_string(),
        LiteralKind::Str { value, .. } => json_string(value),
        LiteralKind::Char(c) => json_string(&c.to_string()),
    })
}

/// JSON 风格的字符串字面量（双引号 + 转义）—— decls.ts 的 constDecl 对所有语言都用
/// JSON.stringify（php / lua / javascript 的字符串语法都接受）
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn typealias_decl(cx: &Cx, d: &TypeAliasDef) -> String {
    let ty = cx.ty(&d.ty);
    match cx.id() {
        "javascript" => format!("// typealias {} = {ty}", d.name.name),
        _ => cx.cline(&format!("typealias {} = {ty}", d.name.name)),
    }
}

// ---------------------------------------------------------------------------
// graph / 静态资源
// ---------------------------------------------------------------------------

fn graph_decl(cx: &Cx, d: &GraphDef) -> String {
    let name = &d.name.name;
    let nodes: Vec<&str> = d
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Node(n) => Some(n.name.name.as_str()),
            _ => None,
        })
        .collect();
    let edges: Vec<String> = d
        .body
        .iter()
        .filter_map(|s| match s {
            GraphStmt::Edge(e) => {
                let chain = e
                    .endpoints
                    .iter()
                    .map(path_text)
                    .collect::<Vec<_>>()
                    .join(" -> ");
                let guard = if e.on.is_some() { "（guard）" } else { "" };
                Some(format!("边：{chain}{guard}"))
            }
            _ => None,
        })
        .collect();
    let has_loop = d.body.iter().any(|s| {
        matches!(
            s,
            GraphStmt::Stmt(Stmt::Expr { expr, .. })
                if matches!(expr.kind, ExprKind::Loop { .. })
        )
    });
    let mut out: Vec<String> = Vec::new();
    out.push(cx.cline(""));
    out.push(cx.cline(&format!("@dhv:generated — graph {name} 脚手架 · 不可手改")));
    let topology = if nodes.is_empty() {
        "(无节点)".to_string()
    } else {
        nodes.join(", ")
    };
    out.push(cx.cline(&format!("拓扑：{topology}")));
    for edge in &edges {
        out.push(cx.cline(edge));
    }
    let loop_note = if has_loop {
        "✓（编译期强制 match 全分支）"
    } else {
        "✗ G-1 违规"
    };
    out.push(cx.cline(&format!("AgentLoop：{loop_note}")));
    out.push(cx.cline(""));
    out.push(cx.cline("graph 体见围栏 HSL 源镜像（契约层不生成节点骨架）"));
    if cx.id() == "javascript" {
        // TS 的 graphDecl 在 js 会生成 run 骨架；契约层没有活体翻译的节点体，
        // 入口函数如实标记未翻译
        out.push(cx.cline(""));
        out.push(format!("export function {}_run() {{", snake_lower(name)));
        out.push(cx.unimpl("    ", &format!("graph_{name} 未翻译"), None));
        out.push("}".to_string());
    }
    out.join("\n")
}

fn path_text(p: &Path) -> String {
    p.segments
        .iter()
        .map(|s| s.name.as_str())
        .collect::<Vec<_>>()
        .join("::")
}

/// 静态资源（mod.rs 走 emit_static_resource；这里只覆盖直调路径）：原文 + 编译期插值
fn static_body(d: &StaticResourceDef) -> String {
    let mut out = String::new();
    for part in &d.content {
        match part {
            RawContentPart::Text(t) => out.push_str(t),
            RawContentPart::Interpolation { expr, .. } => out.push_str(&eval_interp_public(expr)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::TopLevel;

    fn item_of(src: &str) -> Item {
        let file = crate::parser::parse(0, src).expect("解析应成功");
        file.items
            .into_iter()
            .find_map(|top| match top {
                TopLevel::Item(item) => Some(item),
                TopLevel::Scale(_) | TopLevel::Project(_) => None,
            })
            .expect("语料应含一个顶层项")
    }

    fn emit(lang: &str, src: &str) -> Emitted {
        let cx = Cx::for_test(lang, "probe");
        emit_item(&cx, &item_of(src)).expect("投射应成功")
    }

    #[test]
    fn javascript_struct_is_a_typedef_plus_factory() {
        let out = emit(
            "javascript",
            "struct Prompt { system: String, user: String }",
        );
        assert!(out.preamble.is_empty());
        assert!(out.postscript.is_empty());
        assert!(out.body.contains(
            "/** @typedef {Object} Prompt HSL struct 契约：system: string, user: string */"
        ));
        assert!(out.body.contains("export function Prompt(system, user) {"));
        assert!(out.body.contains("return { system, user };"));
        // JS 没有类语法：契约只由 JSDoc + 工厂函数表达
        assert!(!out.body.contains("class "));
    }

    #[test]
    fn php_open_tag_is_a_preamble_and_braces_stand_alone() {
        let out = emit("php", "struct Prompt { system: String }");
        assert_eq!(out.preamble, "<?php\n\n");
        assert!(out.body.starts_with("final class Prompt\n{"));
        assert!(out.body.contains("public readonly string $system,"));
    }

    #[test]
    fn lua_gets_a_metatable_constructor_and_perl_a_blessed_ref() {
        let lua = emit("lua", "struct Prompt { system: String }");
        assert!(lua.body.starts_with("Prompt = {}\nPrompt.__index = Prompt"));
        assert!(lua.body.contains("local self = setmetatable({}, Prompt)"));
        assert!(lua.body.ends_with("end"));
        let perl = emit("perl", "struct Prompt { system: String }");
        assert!(perl.body.starts_with("package Prompt;"));
        assert!(perl.body.contains("return bless $self, $class;"));
        // Perl 文件必须以真值语句结束（perl -c 要求）
        assert_eq!(perl.postscript, "1;\n");
    }

    #[test]
    fn enums_take_each_languages_native_shape() {
        let js = emit("javascript", "enum Mode { Fast, Slow { ms: i64 } }");
        assert!(js.body.contains("export const FAST = { kind: 'Fast' };"));
        assert!(js.body.contains("export function Slow(ms) {"));
        let php = emit("php", "enum Mode { Fast }");
        assert!(php.body.contains("abstract class Mode\n{"));
        assert!(php.body.contains("final class Fast extends Mode"));
        let lua = emit("lua", "enum Mode { Fast }");
        assert!(lua.body.contains("Mode.Fast = { kind = 'Fast' }"));
        // Perl 无静态和类型：注释契约 + 运行期 kind 标签约定
        let perl = emit("perl", "enum Mode { Slow { ms: i64 } }");
        assert!(perl.body.contains("#   | Slow { ms: Int }"));
        assert!(perl.body.contains("sub mode_variant {"));
    }

    #[test]
    fn traits_and_impls_are_signature_only() {
        let php = emit("php", "trait Runner { fn run(self, cfg: Config) -> bool; }");
        assert!(php.body.starts_with("interface Runner\n{"));
        assert!(php
            .body
            .contains("    public function run(Config $cfg): bool;"));
        let lua = emit("lua", "trait Runner { fn run(self); }");
        assert!(lua.body.contains("-- trait Runner（HSL trait）— 方法契约:"));
        assert!(lua.body.contains("--   · run()"));

        let impl_src = "impl Runner for Holder { fn run(self, cfg: Config) -> bool { true } }";
        let js = emit("javascript", impl_src);
        assert!(js.body.contains("export function run(self, _cfg) {"));
        assert!(js.body.contains("throw new Error('dhv: Holder_run 未翻译"));
        let php = emit("php", impl_src);
        assert!(php
            .body
            .contains("function Holder_run(Config $cfg): bool\n{"));
        let lua = emit("lua", impl_src);
        assert!(lua.body.contains("-- impl Holder for Runner — 方法:"));
        assert!(lua.body.contains("function run(cfg)"));
        let perl = emit("perl", impl_src);
        assert!(perl.body.contains("sub run {\n    my ($cfg) = @_;"));
    }

    #[test]
    fn consts_and_typealiases_match_the_reference_forms() {
        let ratio = emit("javascript", "const RATIO: f64 = 1.0;");
        assert!(ratio.body.contains("export const RATIO = 1.0;"));
        let label = emit("php", "const LABEL: String = \"dhv\";");
        assert!(label.body.contains("const LABEL = \"dhv\";"));
        let lua = emit("lua", "const MAX_RETRIES: i64 = 3;");
        assert!(lua.body.contains("MAX_RETRIES = 3  -- number"));
        let perl = emit("perl", "const LABEL: String = \"dhv\";");
        assert!(perl.body.contains("# const LABEL: Str = \"dhv\"（契约）"));
        let alias = emit("javascript", "type Alias = Vec<String>;");
        assert!(alias.body.contains("// typealias Alias = Array"));
    }

    #[test]
    fn javascript_imports_foreign_struct_factories() {
        let mut cx = Cx::for_test("javascript", "holder");
        cx.path = "gen/javascript/holder.js".to_string();
        cx.homes
            .insert("Config".to_string(), "gen/javascript/config.js".to_string());
        let out = emit_item(&cx, &item_of("struct Holder { cfg: Config }")).expect("投射应成功");
        // 导入绑定带下划线前缀：签名类型只出现在 JSDoc 注释里，裸导入会被
        // eslint no-unused-vars 判「定义未使用」
        assert!(out
            .preamble
            .contains("import { Config as _Config } from './config';"));
        assert!(out.preamble.ends_with("\n\n"));
    }

    fn rejection(cx: &Cx, item: &Item) -> String {
        match emit_item(cx, item) {
            Err(err) => err,
            Ok(_) => panic!("该项不应投射为代码"),
        }
    }

    #[test]
    fn unprojectable_items_are_rejected_with_a_reason() {
        let cx = Cx::for_test("lua", "probe");
        let import = Item::Import(ImportDecl {
            spec: ImportSpec::Named(Vec::new()),
            from: "../x.hsl".to_string(),
            span: Span::default(),
        });
        let err = rejection(&cx, &import);
        assert!(err.contains("Lua"), "{err}");
        let err = rejection(&cx, &item_of("macro_rules! m { () => {} }"));
        assert!(err.contains("macro_rules"), "{err}");
    }

    #[test]
    fn ruby_magic_comment_is_the_preamble_and_structs_are_keyword_structs() {
        let out = emit("ruby", "struct Prompt { system: String, user: String }");
        // 魔法注释必须是文件首行（其后空一行：Layout/EmptyLineAfterMagicComment）
        assert_eq!(out.preamble, "# frozen_string_literal: true\n\n");
        assert!(out.postscript.is_empty());
        assert_eq!(
            out.body,
            "Prompt = Struct.new(:system, :user, keyword_init: true)"
        );
        // 无字段时不能留空的实参位（`Struct.new(, keyword_init: true)` 是语法错误）
        assert_eq!(
            emit("ruby", "struct Marker;").body,
            "Marker = Struct.new(keyword_init: true)"
        );
        assert_eq!(
            emit("ruby", "struct Marker {}").body,
            "Marker = Struct.new(keyword_init: true)"
        );
    }

    #[test]
    fn ruby_enum_is_a_class_hierarchy_with_singleton_units() {
        let out = emit(
            "ruby",
            "enum Action { CallTool { name: String, args: Vec<String> }, Stop }",
        );
        assert!(
            out.body.starts_with(
                "# Action — HSL enum 和类型\nclass Action; end\nclass CallTool < Action\n"
            ),
            "{}",
            out.body
        );
        // 多个访问器在同一个 attr_accessor 调用里
        assert!(
            out.body.contains(
                "  attr_accessor :name, :args\n  def initialize(name, args)\n    @name = name\n    @args = args\n  end\nend\n"
            ),
            "{}",
            out.body
        );
        assert!(
            out.body.ends_with(
                "class Stop < Action\n  def self.instance = @instance ||= new\nend\nSTOP = Stop.instance"
            ),
            "{}",
            out.body
        );
    }

    #[test]
    fn ruby_functions_are_untyped_honest_stubs() {
        let out = emit(
            "ruby",
            "fn clamp_turns(turns: i64, lo: i64, hi: i64) -> i64 { turns }",
        );
        // 形参不带类型：`def f(x: T)` 在 Ruby 里是必填关键字参数，按位置调用会出错
        assert!(
            out.body.starts_with("def clamp_turns(turns, lo, hi)\n"),
            "{}",
            out.body
        );
        assert!(
            out.body
                .contains("  raise NotImplementedError, 'dhv: clamp_turns 未翻译"),
            "{}",
            out.body
        );
        assert!(out.body.ends_with("\nend"), "{}", out.body);
    }

    #[test]
    fn ruby_traits_and_impls_are_modules_and_reopened_classes() {
        let out = emit(
            "ruby",
            "trait Runner { fn run(self, cfg: Config) -> bool; }",
        );
        assert_eq!(
            out.body,
            "# Runner — HSL trait\nmodule Runner\n  def run(cfg)\n    raise NotImplementedError, 'Runner#run'\n  end\nend"
        );
        // impl：重新打开类；self 是隐式接收者，不出现在形参里
        let out = emit(
            "ruby",
            "impl Runner for Holder { fn run(self, cfg: Config) -> bool { true } }",
        );
        assert!(
            out.body
                .starts_with("# Holder — HSL impl for Runner\nclass Holder\n  def run(cfg)\n"),
            "{}",
            out.body
        );
        assert!(
            out.body
                .contains("    raise NotImplementedError, 'dhv: Holder_run 未翻译"),
            "{}",
            out.body
        );
        assert!(out.body.ends_with("\n  end\nend"), "{}", out.body);
    }

    #[test]
    fn ruby_consts_are_uppercase_with_the_type_in_a_comment() {
        assert_eq!(
            emit("ruby", "const max_turns: i64 = 24;").body,
            "MAX_TURNS = 24  # Integer"
        );
        assert_eq!(
            emit("ruby", "type Alias = String;").body,
            "# typealias Alias = String"
        );
    }

    #[test]
    fn ruby_graph_is_a_comment_scaffold() {
        let graph_src = r#"
            graph Demo {
                node planner: Planner = Planner::new();
                loop {
                    break;
                }
            }
        "#;
        let out = emit("ruby", graph_src);
        assert!(out
            .body
            .contains("# @dhv:generated — graph Demo 脚手架 · 不可手改"));
        assert!(out.body.contains("# 拓扑：planner"), "{}", out.body);
        // 注释脚手架：没有可执行体（旧后端会生成丢内容的 `def main_graph`）
        assert!(!out.body.contains("def "), "{}", out.body);
    }
}
