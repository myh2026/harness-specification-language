// ============================================================================
// dhv/src/codegen/contract_tier/mod.rs — 契约层后端（与 dhv-ts decls.ts 契约层同形）
// ----------------------------------------------------------------------------
// 契约层的定义（registry.ts）：类型 / 签名真实翻译成目标语言；函数体是如实的
// 「未翻译」标记（围栏里内嵌 HSL 源镜像，运行请用 dhv-ts 或 dhv 编译）。
// 每个语言一份打印器 —— 按语言分四组维护（同组语言的声明形态相近）：
//   script  JavaScript / PHP / Lua / Perl
//   shell   Bash / PowerShell / R / Groovy
//   typed   Zig / Nim / Crystal / D / VB / Objective-C
//   ml      Erlang / OCaml / F# / Julia
// 这里的 Cx 是四组共用的打印上下文：类型打印（与 dhv-ts typrint.ts 同算法）、参数表、
// 函数头、字符串字面量、未实现标记、命名约定 —— 与 decls.ts 的对应函数逐条对齐，
// 改一处必须两侧同改。
//
// 文件形态（围栏协议与 dhv/src/sourcemap.rs 一致）：
//   {文件前导 file_preamble —— 语言强制最先出现的语句，围栏之外}
//   {行注释} @dhv:source-map: <模块>:<行>, block: <项>
//   <该项的声明>
//   {行注释} @dhv:hsl-mirror — HSL 源镜像（编辑此区后 dhv sync 回写源码）
//   …
//   {行注释} @dhv:end-source-map
//   {文件收尾 file_postscript —— 围栏之外}
// ============================================================================

// 过渡期豁免：四组打印器逐语言接入期间，共享上下文里尚未被用到的部分不算死代码；
// 四组全部移植完成后移除本行，让编译器把没人用的辅助函数清出来。
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::{CodegenBackend, CodegenContext};
use crate::ast::*;
use crate::langs::{self, LangSpec};

/// 旧「语法族」模板：尚未移植的语言暂时回落到这里（全部移植完成后删除）
use crate::codegen::contract::LegacyContractBackend as LegacyBackend;

/// FnDef / FnSig 的公共签名面：自由函数与 trait 方法签名共用同一套函数头打印
pub(crate) trait FnLike {
    fn is_async(&self) -> bool;
    fn name(&self) -> &Ident;
    fn params(&self) -> &[Param];
    fn ret(&self) -> Option<&Type>;
}

impl FnLike for FnDef {
    fn is_async(&self) -> bool {
        self.is_async
    }
    fn name(&self) -> &Ident {
        &self.name
    }
    fn params(&self) -> &[Param] {
        &self.params
    }
    fn ret(&self) -> Option<&Type> {
        self.ret.as_ref()
    }
}

impl FnLike for FnSig {
    fn is_async(&self) -> bool {
        self.is_async
    }
    fn name(&self) -> &Ident {
        &self.name
    }
    fn params(&self) -> &[Param] {
        &self.params
    }
    fn ret(&self) -> Option<&Type> {
        self.ret.as_ref()
    }
}

/// Scala / Swift / Elixir
pub mod extra;
/// Erlang / OCaml / F# / Julia
pub mod ml;
/// JavaScript / PHP / Lua / Perl
pub mod script;
/// Bash / PowerShell / R / Groovy
pub mod shell;
/// Zig / Nim / Crystal / D / VB / Objective-C
pub mod typed;

thread_local! {
    /// 当前生成文件的上下文（trait 的 emit_item / file_preamble 不带目标路径，线程局部传递）：
    /// 目标路径、本语言的投射登记表（项名 → 物理路径）、本次投射算出的文件级前后缀
    static FILE: RefCell<FileState> = const {
        RefCell::new(FileState {
            path: String::new(),
            homes: BTreeMap::new(),
            emitted: None,
        })
    };
}

/// 当前生成文件的状态（线程局部）
struct FileState {
    /// 目标物理路径（如 `gen/fsharp/Action.fs`）
    path: String,
    /// 本语言的投射登记表：项名 → 物理路径
    homes: BTreeMap<String, String>,
    /// 本次投射的文件级前后缀（emit_item 算出，file_preamble / file_postscript 取用）
    emitted: Option<Emitted>,
}

/// 一个投射文件的完整产物
#[derive(Clone, Default)]
pub(crate) struct Emitted {
    /// 围栏之前：语言强制最先出现的语句（php 的 `<?php`、bash 的 shebang、F# 的 module …）
    /// 与跨文件导入行。位于可编辑区之外
    pub preamble: String,
    /// 围栏之内的正文：该项的声明
    pub body: String,
    /// 围栏之后：VB 的 `End Module`、perl 的 `1;` …
    pub postscript: String,
}

/// 一组语言的入口：同一种签名的投射函数，分发表按语言 id 查表
struct Group {
    langs: &'static [&'static str],
    emit_item: fn(&Cx, &Item) -> Result<Emitted, String>,
}

static GROUPS: &[Group] = &[
    Group {
        langs: script::LANGS,
        emit_item: script::emit_item,
    },
    Group {
        langs: shell::LANGS,
        emit_item: shell::emit_item,
    },
    Group {
        langs: typed::LANGS,
        emit_item: typed::emit_item,
    },
    Group {
        langs: ml::LANGS,
        emit_item: ml::emit_item,
    },
    Group {
        langs: extra::LANGS,
        emit_item: extra::emit_item,
    },
];

fn group_of(lang: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.langs.contains(&lang))
}

pub struct ContractBackend {
    spec: LangSpec,
    legacy: LegacyBackend,
}

impl ContractBackend {
    pub fn new(spec: &LangSpec) -> Self {
        Self {
            spec: *spec,
            legacy: LegacyBackend::new(spec),
        }
    }

    /// 本后端语言的投射登记表：项名 → 物理路径
    fn homes(&self, projections: &super::Projections) -> BTreeMap<String, String> {
        projections.get(self.spec.id).cloned().unwrap_or_default()
    }
}

impl CodegenBackend for ContractBackend {
    fn lang(&self) -> &'static str {
        self.spec.id
    }

    fn set_file_context(
        &self,
        target_path: &str,
        projections: &super::Projections,
        _data_enums: &std::collections::BTreeSet<String>,
    ) {
        FILE.with(|f| {
            *f.borrow_mut() = FileState {
                path: target_path.to_string(),
                homes: self.homes(projections),
                emitted: None,
            }
        });
    }

    fn file_preamble(&self, _ctx: &CodegenContext, _target_path: &str) -> String {
        FILE.with(|f| {
            f.borrow()
                .emitted
                .as_ref()
                .map(|e| e.preamble.clone())
                .unwrap_or_default()
        })
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        match group_of(self.spec.id) {
            Some(g) => {
                let cx = Cx::current(&self.spec);
                let emitted = (g.emit_item)(&cx, item)?;
                FILE.with(|f| f.borrow_mut().emitted = Some(emitted.clone()));
                Ok(emitted.body)
            }
            None => {
                FILE.with(|f| f.borrow_mut().emitted = None);
                self.legacy.emit_item(ctx, item)
            }
        }
    }

    fn file_postscript(&self, _ctx: &CodegenContext, _target_path: &str) -> String {
        FILE.with(|f| {
            f.borrow()
                .emitted
                .as_ref()
                .map(|e| e.postscript.clone())
                .unwrap_or_default()
        })
    }
}

// ---------------------------------------------------------------------------
// 共享打印上下文（与 decls.ts 的 makeP / typrint.ts / 命名工具逐条对齐）
// ---------------------------------------------------------------------------

/// 契约层打印上下文
pub(crate) struct Cx {
    pub lang: LangSpec,
    /// 本文件的目标物理路径（如 `gen/fsharp/Action.fs`）
    pub path: String,
    /// 本文件的目标 stem（如 `Action`）
    pub stem: String,
    /// 本语言的投射登记表：项名 → 物理路径（跨文件接线用）
    pub homes: BTreeMap<String, String>,
}

impl Cx {
    /// 取当前生成文件的上下文（mod.rs 在投射前经 set_file_context 设置）
    fn current(lang: &LangSpec) -> Self {
        FILE.with(|f| {
            let f = f.borrow();
            let stem = std::path::Path::new(&f.path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Self {
                lang: *lang,
                path: f.path.clone(),
                stem,
                homes: f.homes.clone(),
            }
        })
    }

    /// 单测用：不经线程局部上下文，直接构造一个「位于 `stem` 文件」的打印上下文
    #[cfg(test)]
    pub(crate) fn for_test(lang: &str, stem: &str) -> Self {
        Self {
            lang: *langs::resolve(lang).expect("语言已注册"),
            path: format!("gen/{lang}/{stem}.x"),
            stem: stem.to_string(),
            homes: BTreeMap::new(),
        }
    }

    /// 本项引用、且已投射到本语言**另一个文件**的类型：(类型名, 那个文件的路径)，按类型名
    /// 排序。与 dhv-ts importHeaderForTypeDeps 的收集规则同构 —— 各语言打印器据此生成
    /// 自己的导入行（d 的 `import x : T;`、nim 的 `from x import T`、F# 的 `open XTypes` …）。
    pub fn foreign_types(&self, item: &Item) -> Vec<(String, String)> {
        let own = item.name().map(|n| n.name.as_str()).unwrap_or_default();
        super::type_refs(item)
            .into_iter()
            .filter(|name| name != own)
            .filter_map(|name| {
                self.homes
                    .get(&name)
                    .filter(|path| **path != self.path)
                    .map(|path| (name, path.clone()))
            })
            .collect()
    }

    pub fn id(&self) -> &'static str {
        self.lang.id
    }

    /// 行注释前缀
    pub fn lc(&self) -> &'static str {
        self.lang.line_comment
    }

    /// 注释行（带闭合尾缀的语言如 OCaml `(* … *)`）；空注释不产生尾随空格
    pub fn cline(&self, text: &str) -> String {
        match self.lang.comment_close {
            Some(close) if text.trim().is_empty() => {
                format!("{} {}", self.lang.line_comment, close)
            }
            Some(close) => format!("{} {text} {close}", self.lang.line_comment),
            None if text.trim().is_empty() => self.lang.line_comment.to_string(),
            None => format!("{} {text}", self.lang.line_comment),
        }
    }

    /// unit 类型 `()` 在目标语言里的写法（类型表没有就 `void`）
    pub fn unit(&self) -> &'static str {
        self.map_lookup("unit").unwrap_or("void")
    }

    fn map_lookup(&self, head: &str) -> Option<&'static str> {
        langs::type_map_for(self.id())
            .iter()
            .find(|(k, _)| *k == head)
            .map(|(_, v)| *v)
    }

    /// HSL 类型 → 目标语言类型串（与 dhv-ts typrint.ts 的 printType 同算法）
    pub fn ty(&self, t: &Type) -> String {
        match &t.kind {
            TypeKind::Path(p) => {
                let name = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join("::");
                // unit 类型 `()` 必须按目标语言映射，否则投射出字面量 `()`
                if name == "()" {
                    return self.unit().to_string();
                }
                let args: Vec<String> = p
                    .generic_args
                    .iter()
                    .map(|a| match a {
                        GenericArg::Type(t) => self.ty(t),
                        GenericArg::Const(c) => const_arg_text(c),
                    })
                    .collect();
                self.apply_type_map(&name, &args)
            }
            TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => self.ty(inner),
            TypeKind::Tuple(items) => {
                if items.is_empty() {
                    return self.unit().to_string();
                }
                let parts: Vec<String> = items.iter().map(|t| self.ty(t)).collect();
                format!("({})", parts.join(", "))
            }
            TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => {
                self.apply_type_map("Vec", &[self.ty(elem)])
            }
            TypeKind::FnPtr { params, ret } => {
                let ps: Vec<String> = params.iter().map(|t| self.ty(t)).collect();
                let r = ret
                    .as_ref()
                    .map(|t| self.ty(t))
                    .unwrap_or_else(|| self.unit().to_string());
                match self.id() {
                    "rust" => format!("fn({}) -> {r}", ps.join(", ")),
                    "typescript" | "javascript" => format!("({}) => {r}", ps.join(", ")),
                    _ => format!("{r} (*)({})", ps.join(", ")),
                }
            }
            TypeKind::DynTrait(bounds) => {
                let text = bounds
                    .iter()
                    .map(|b| self.ty(&b.ty))
                    .collect::<Vec<_>>()
                    .join(" + ");
                if self.id() == "rust" {
                    format!("dyn {text}")
                } else {
                    text
                }
            }
            TypeKind::ImplTrait(bounds) => bounds
                .iter()
                .map(|b| self.ty(&b.ty))
                .collect::<Vec<_>>()
                .join(" + "),
            TypeKind::Infer => {
                if self.id() == "rust" {
                    "_".into()
                } else {
                    "any".into()
                }
            }
            TypeKind::Never => {
                if self.id() == "rust" {
                    "!".into()
                } else {
                    "never".into()
                }
            }
        }
    }

    /// 类型表查找 + 占位符替换（与 dhv-ts typrint.ts 的 applyTypeMap 同算法）
    fn apply_type_map(&self, name: &str, args: &[String]) -> String {
        let head = name.split("::").next().unwrap_or(name);
        if let Some(mapped) = self.map_lookup(head) {
            let arity = generic_arity(head);
            if arity == 0 || !mapped.contains('%') {
                return mapped.to_string();
            }
            let arg = |i: usize| args.get(i).cloned().unwrap_or_else(|| "any".into());
            let mut out = mapped.to_string();
            if arity == 1 {
                out = out.replace("%T", &arg(0));
            }
            if arity == 2 {
                // Result 的映射习惯是 %T %E（先值后错）
                let (a0, a1) = (arg(0), arg(1));
                out = out.replace("%K", &a0);
                out = out.replace("%V", &a1);
                out = out.replace("%T", &a0);
                out = out.replace("%E", &a1);
            }
            return out;
        }
        // 未映射的自定义类型：拼接泛型参数。
        // OCaml 的类型标识符必须小写（`(x : Action)` 是语法错误）—— 首字母下沉
        let decl = if self.id() == "ocaml" {
            lower1(name)
        } else {
            name.to_string()
        };
        if args.is_empty() {
            return decl;
        }
        if self.id() == "go" {
            format!("{decl}[{}]", args.join(", "))
        } else {
            format!("{decl}<{}>", args.join(", "))
        }
    }

    /// 字符串字面量（与 dhv-ts 的 strLitFor 同转义规则）
    pub fn str_lit(&self, s: &str) -> String {
        let body = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t");
        if matches!(self.id(), "python" | "ruby" | "lua" | "julia") {
            return format!("'{}'", body.replace('\'', "\\'"));
        }
        format!("\"{body}\"")
    }

    /// 契约桩体：如实的「未翻译」标记（与 dhv-ts 的 unimplFor 同文案）
    pub fn unimpl(&self, indent: &str, what: &str, f: Option<&dyn FnLike>) -> String {
        let msg =
            format!("dhv: {what} — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译");
        let esc = |s: &str| s.replace('\'', "\\'");
        match self.id() {
            "python" => format!("{indent}raise NotImplementedError('{}')", esc(&msg)),
            "typescript" | "javascript" => {
                format!("{indent}throw new Error('{}');", esc(&msg))
            }
            "rust" => format!("{indent}todo!(\"{msg}\");"),
            "go" => format!("{indent}panic(\"{msg}\");"),
            "cpp" => {
                // 契约桩体只有 throw：命名形参在 -Wall -Werror 下触发 unused-parameter ——
                // 先逐个 (void) 掉，再抛
                let mut out = String::new();
                if let Some(f) = f {
                    for prm in f.params() {
                        if let ParamKind::Pattern(pat) = &prm.kind {
                            let name = pattern_name(pat).unwrap_or_else(|| "arg".into());
                            out.push_str(&format!("{indent}(void){name};\n"));
                        }
                    }
                }
                out.push_str(&format!("{indent}throw std::runtime_error(\"{msg}\");"));
                out
            }
            "java" => format!("{indent}throw new UnsupportedOperationException(\"{msg}\");"),
            "csharp" => format!("{indent}throw new NotImplementedException(\"{msg}\");"),
            "kotlin" => format!("{indent}TODO(\"{msg}\")"),
            "swift" => format!("{indent}fatalError(\"{msg}\")"),
            "ruby" => format!("{indent}raise NotImplementedError, '{}'", esc(&msg)),
            "php" => format!("{indent}throw new RuntimeException('{}');", esc(&msg)),
            "lua" => format!("{indent}error('{}')", esc(&msg)),
            "perl" => format!("{indent}die '{}';", esc(&msg)),
            "bash" => {
                format!("{indent}echo '{}' >&2; return 1", msg.replace('\'', "'\\''"))
            }
            "powershell" => format!("{indent}throw '{msg}'"),
            "r" => format!("{indent}stop(\"{msg}\")"),
            "julia" => format!("{indent}error(\"{msg}\")"),
            "scala" => format!("{indent}throw new NotImplementedError(\"{msg}\");"),
            "elixir" => format!("{indent}raise \"{msg}\""),
            "erlang" => format!("{indent}erlang:error(dhv_contract)."),
            "haskell" => format!("{indent}error \"{msg}\""),
            "ocaml" | "fsharp" => format!("{indent}failwith \"{msg}\""),
            "zig" => format!("{indent}return error.DhvContract; // {msg}"),
            "nim" => format!("{indent}raise newException(CatchableError, \"{msg}\")"),
            "crystal" => format!("{indent}raise \"{msg}\""),
            "d" => format!("{indent}throw new Exception(\"{msg}\");"),
            "dart" => format!("{indent}throw UnimplementedError('{}');", esc(&msg)),
            "groovy" => format!(
                "{indent}throw new UnsupportedOperationException('{}')",
                esc(&msg)
            ),
            "objectivec" => format!(
                "{indent}@throw [NSException exceptionWithName:@\"DhvContract\" reason:@\"{msg}\" userInfo:nil];"
            ),
            "vb" => format!("{indent}Throw New NotImplementedException(\"{msg}\")"),
            _ => format!("{indent}/* {msg} */"),
        }
    }

    /// 参数表打印（输出类型；self 参数交给各打印器处理）
    pub fn params(&self, f: &impl FnLike) -> String {
        f.params()
            .iter()
            .filter(|prm| !matches!(prm.kind, ParamKind::Self_(_)))
            .map(|prm| {
                let name = match &prm.kind {
                    ParamKind::Pattern(pat) => pattern_name(pat).unwrap_or_else(|| "arg".into()),
                    ParamKind::Self_(_) => unreachable!("self 形参已过滤"),
                };
                typed_param(self, &name, &prm.ty)
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// 函数头：声明行前缀（含 async / 返回类型），`ret` 是返回类型后缀
pub(crate) struct Header {
    pub head: String,
    pub ret: String,
}

/// 带类型的单个形参（与 dhv-ts 的 typedParam 同分支）
pub(crate) fn typed_param(cx: &Cx, name: &str, ty: &Type) -> String {
    let t = cx.ty(ty);
    match cx.id() {
        "python" | "typescript" | "javascript" | "rust" => format!("{name}: {t}"),
        "go" => format!("{name} {t}"),
        "cpp" => {
            // 聚合类型按 const 引用传参：HSL 参数不可变（S-4），按值传递大对象是纯拷贝开销
            // （clang-tidy performance-unnecessary-value-param 实测）
            let aggregate = match &ty.kind {
                TypeKind::Path(p) => {
                    p.path.segments.len() == 1
                        && matches!(
                            p.path.segments[0].name.as_str(),
                            "String" | "Vec" | "HashMap"
                        )
                }
                _ => false,
            };
            if aggregate {
                format!("const {t}& {name}")
            } else {
                format!("{t} {name}")
            }
        }
        "java" | "csharp" | "dart" | "groovy" => format!("{t} {name}"),
        // 类型后置冒号语法：fun f(x: T) / func f(x: T) / def f(x: T)
        "kotlin" | "swift" | "scala" => format!("{name}: {t}"),
        // crystal 的解析器要求冒号前有空格：def f(x : T)
        "crystal" => format!("{name} : {t}"),
        "php" => format!("{t} ${name}"),
        "powershell" => {
            // 类型约束必须加方括号（[long]$x）：typrint 对内建标量已带括号，用户类型不带
            if t.starts_with('[') {
                format!("{t}${name}")
            } else {
                format!("[{t}]${name}")
            }
        }
        "vb" => format!("ByVal {name} As {t}"),
        "haskell" => format!("({name} :: {t})"),
        "ocaml" | "fsharp" => format!("({name} : {t})"),
        // R / Ruby 是动态语言：函数形参不带类型（R：`function(action: Action)` 是语法错误；
        // Ruby：`def f(x: T)` 是必填关键字参数，按位置调用会出错）
        "r" | "ruby" => name.to_string(),
        _ => format!("{name}: {t}"),
    }
}

/// 模式里的绑定名（与 dhv-ts 的 patternName 同规则）
pub(crate) fn pattern_name(pat: &Pattern) -> Option<String> {
    match &pat.kind {
        PatternKind::Ident { name, .. } => Some(name.name.clone()),
        PatternKind::Wildcard => Some("_".into()),
        PatternKind::Path(p) => Some(p.last().name.clone()),
        _ => None,
    }
}

/// 顶层 fn 的声明签名前缀（含 async / 返回类型）。`self_type` 仅在 is_method 时参与
pub(crate) fn fn_header(cx: &Cx, f: &impl FnLike, is_method: bool, self_type: &str) -> Header {
    let l = cx.id();
    let async_kw = if f.is_async() && matches!(l, "python" | "rust" | "typescript" | "javascript") {
        "async "
    } else {
        ""
    };
    // 命名约定：Java / Kotlin / Haskell / C# / Scala / Groovy / Dart 的函数名必须是 camelCase
    // （checkstyle MethodName、ktlint / detekt FunctionNaming 实测）；
    // python / rust / go 保持 snake_case。HSL 源名与围栏块名不受影响（sync 仍按原名回写）。
    let name = if matches!(
        l,
        "java" | "kotlin" | "haskell" | "csharp" | "scala" | "groovy" | "dart"
    ) {
        camel(&f.name().name)
    } else {
        f.name().name.clone()
    };
    let params = cx.params(f);
    let self_p = if is_method {
        let self_txt = if l == "rust" {
            rust_self_param(f)
        } else {
            method_self_param(cx, self_type)
        };
        if params.is_empty() {
            self_txt
        } else {
            format!("{self_txt}, ")
        }
    } else {
        String::new()
    };
    let ret_ty = f.ret().map(|t| cx.ty(t)).unwrap_or_default();
    let or = |fallback: &str| {
        if ret_ty.is_empty() {
            fallback.to_string()
        } else {
            ret_ty.clone()
        }
    };
    let optional = |prefix: &str| {
        if ret_ty.is_empty() {
            String::new()
        } else {
            format!("{prefix}{ret_ty}")
        }
    };
    let (head, ret) = match l {
        "python" => (
            format!("{async_kw}def {name}({self_p}{params})"),
            format!(" -> {}", or(cx.unit())),
        ),
        "typescript" | "javascript" => (
            format!("{async_kw}function {name}({self_p}{params})"),
            optional(": "),
        ),
        "rust" => (
            format!(
                "{async_kw}{}fn {name}({self_p}{params})",
                if is_method { "" } else { "pub " }
            ),
            optional(" -> "),
        ),
        "go" => (
            format!("func {name}({self_p}{params})"),
            if ret_ty.is_empty() {
                String::new()
            } else {
                format!(" {}", go_ret(&ret_ty))
            },
        ),
        "cpp" => (
            format!("{} {name}({self_p}{params})", or("void")),
            String::new(),
        ),
        "java" => (
            format!("static {} {name}({self_p}{params})", or("Object")),
            String::new(),
        ),
        "csharp" => (
            format!("public static {} {name}({self_p}{params})", or("object")),
            String::new(),
        ),
        "kotlin" => (
            format!(
                "{}fun {name}({self_p}{params})",
                if f.is_async() { "suspend " } else { "" }
            ),
            optional(": "),
        ),
        "swift" => (
            format!(
                "func {name}({self_p}{params}){}",
                if f.is_async() { " async" } else { "" }
            ),
            optional(" -> "),
        ),
        // ruby 的方法头不带类型：self 形参在这里不出现（ruby 的 self 是隐式接收者）
        "ruby" => (format!("def {name}({params})"), String::new()),
        "php" => (format!("function {name}({self_p}{params})"), optional(": ")),
        "lua" => (format!("function {name}({self_p}{params})"), String::new()),
        "perl" => (format!("sub {name} {{"), String::new()),
        "bash" => (format!("{name}() {{"), String::new()),
        "powershell" => (format!("function {name} {{"), String::new()),
        "r" => (
            format!("{name} <- function({self_p}{params})"),
            String::new(),
        ),
        "julia" => (format!("function {name}({self_p}{params})"), optional("::")),
        "scala" => (format!("def {name}({self_p}{params})"), optional(": ")),
        "elixir" => (format!("def {name}({self_p}{params}) do"), String::new()),
        "erlang" => (format!("{name}({self_p}{params}) ->"), String::new()),
        "haskell" => (format!("{name} :: HSLFn"), String::new()), // 签名行独立处理
        "ocaml" => (format!("let {name} {self_p}{params}"), String::new()),
        "fsharp" => (format!("let {name} ({self_p}{params})"), String::new()),
        "zig" => (
            format!("fn {name}({self_p}{params})"),
            format!(" {}", or("void")),
        ),
        "nim" => (format!("proc {name}*({self_p}{params})"), optional(": ")),
        "crystal" => (format!("def {name}({self_p}{params})"), optional(" : ")),
        "dart" => (
            format!(
                "{}{} {name}({self_p}{params})",
                if f.is_async() { "async " } else { "" },
                or("dynamic")
            ),
            String::new(),
        ),
        "groovy" => (
            format!("{} {name}({self_p}{params})", or("def")),
            String::new(),
        ),
        "objectivec" => (
            format!("{} {name}({self_p}{params})", or("id")),
            String::new(),
        ),
        "d" => (
            format!("{} {name}({self_p}{params})", or("void")),
            String::new(),
        ),
        "vb" => (
            format!("Function {name}({self_p}{params})"),
            format!(" As {}", or("Object")),
        ),
        _ => (
            format!("function {name}({self_p}{params})"),
            optional(" -> "),
        ),
    };
    Header { head, ret }
}

/// rust 方法接收者：按 HSL 的 self 形参形态还原（`mut self` 才允许 `self.x = ..` 赋值）
fn rust_self_param(f: &impl FnLike) -> String {
    let kind = f.params().iter().find_map(|p| match &p.kind {
        ParamKind::Self_(k) => Some(*k),
        ParamKind::Pattern(_) => None,
    });
    match kind {
        Some(SelfKind::Mut) => "mut self".into(),
        Some(SelfKind::Ref) => "&self".into(),
        Some(SelfKind::RefMut) => "&mut self".into(),
        _ => "self".into(),
    }
}

/// 非方法语言里 `self` 形参的写法
fn method_self_param(cx: &Cx, self_type: &str) -> String {
    match cx.id() {
        "python" => "self".into(),
        "typescript" | "javascript" => format!("this: {self_type}"),
        "rust" => format!("self: &{self_type}"),
        "go" => format!("self *{self_type}"),
        "cpp" => format!("{self_type}& self"),
        _ => "self".into(),
    }
}

/// Go 的 Result 映射 `(T, error)` → 多返回值签名
fn go_ret(ret_ty: &str) -> String {
    ret_ty
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(ret_ty)
        .to_string()
}

/// 泛型容器参数个数（与 dhv-ts typrint.ts 的 GENERIC_ARITY 同表）
fn generic_arity(head: &str) -> usize {
    match head {
        "Vec" | "HashSet" | "Option" | "Box" | "Rc" | "Arc" => 1,
        "HashMap" | "BTreeMap" | "Result" => 2,
        _ => 0,
    }
}

fn const_arg_text(c: &ConstArg) -> String {
    match &c.kind {
        ConstArgKind::Literal(lit) => literal_text(lit),
        ConstArgKind::Block(_) => "_".into(),
    }
}

/// 字面量原文（常量泛型实参用）
pub(crate) fn literal_text(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => value.to_string(),
        LiteralKind::Str { value, .. } => value.clone(),
        LiteralKind::Bool(b) => b.to_string(),
        LiteralKind::Char(c) => c.to_string(),
    }
}

// ---------------------------------------------------------------------------
// 命名约定（与 decls.ts 文件尾部的命名工具同规则）
// ---------------------------------------------------------------------------

pub(crate) fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
    }
}

pub(crate) fn lower1(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        None => String::new(),
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
    }
}

/// `snake_case` → `snakeCase`（`_x` → `X`；`_` 后面不是小写字母 / 数字时原样）
pub(crate) fn camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper_next = false;
    for ch in s.chars() {
        if upper_next {
            upper_next = false;
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                out.extend(ch.to_uppercase());
                continue;
            }
        }
        if ch == '_' {
            upper_next = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// `camelCase` → `camel_case`
pub(crate) fn snake_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev: Option<char> = None;
    for ch in s.chars() {
        if ch.is_ascii_uppercase()
            && prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
        {
            out.push('_');
        }
        out.push(ch);
        prev = Some(ch);
    }
    out.to_lowercase()
}

/// `camelCase` → `CAMEL_CASE`
pub(crate) fn snake_upper(s: &str) -> String {
    snake_lower(s).to_uppercase()
}

/// Haskell 记录字段名：`_f_<struct>_<field>`
pub(crate) fn haskell_field(strukt: &str, field: &str) -> String {
    format!("_f_{}_{}", snake_lower(strukt), snake_lower(field))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cx(lang: &str, stem: &str) -> Cx {
        Cx::for_test(lang, stem)
    }

    fn path(name: &str, args: &[&str]) -> Type {
        Type {
            kind: TypeKind::Path(PathType {
                path: Path {
                    leading_colon: false,
                    segments: name
                        .split("::")
                        .map(|s| Ident::new(s, Span::default()))
                        .collect(),
                    span: Span::default(),
                },
                generic_args: args
                    .iter()
                    .map(|a| GenericArg::Type(path(a, &[])))
                    .collect(),
            }),
            span: Span::default(),
        }
    }

    fn unit_ty() -> Type {
        Type {
            kind: TypeKind::Tuple(Vec::new()),
            span: Span::default(),
        }
    }

    #[test]
    fn type_printing_follows_the_shared_type_maps() {
        let py = cx("python", "x");
        assert_eq!(py.ty(&path("String", &[])), "str");
        assert_eq!(py.ty(&path("Vec", &["i64"])), "list[int]");
        assert_eq!(
            py.ty(&path("HashMap", &["String", "i64"])),
            "dict[str, int]"
        );
        assert_eq!(py.ty(&path("Option", &["Prompt"])), "Prompt | None");
        let rs = cx("rust", "x");
        assert_eq!(
            rs.ty(&path("Result", &["String", "Error"])),
            "Result<String, Error>"
        );
        assert_eq!(rs.ty(&path("()", &[])), "()");
        assert_eq!(rs.ty(&unit_ty()), "()");
        assert_eq!(cx("typescript", "x").ty(&unit_ty()), "void");
        // 未映射的自定义类型：go 用方括号，其余尖括号；ocaml 首字母下沉
        assert_eq!(cx("go", "x").ty(&path("Foo", &["i64"])), "Foo[int64]");
        assert_eq!(cx("zig", "x").ty(&path("Action", &[])), "Action");
        assert_eq!(cx("ocaml", "x").ty(&path("Action", &[])), "action");
    }

    #[test]
    fn unimpl_marks_every_language_honestly() {
        for lang in langs::LANGS.iter().filter(|l| l.tier != 0) {
            let text = cx(lang.id, "x").unimpl("", "do_it", None);
            // erlang 的原子错误不带文案（与 dhv-ts 同）；其余语言都点名未翻译的项
            let named = lang.id != "erlang" && text.contains("do_it");
            assert!(named || lang.id == "erlang", "{}: {text}", lang.id);
            assert!(!text.trim().is_empty(), "{}: 桩体为空", lang.id);
        }
        assert_eq!(
            cx("erlang", "x").unimpl("  ", "f", None),
            "  erlang:error(dhv_contract)."
        );
        // cpp 的契约桩先把命名形参逐个 (void) 掉
        let f = FnSig {
            is_async: false,
            name: Ident::new("f", Span::default()),
            generics: GenericParams::default(),
            params: vec![Param {
                kind: ParamKind::Pattern(Pattern {
                    kind: PatternKind::Ident {
                        mutable: false,
                        name: Ident::new("turns", Span::default()),
                        sub: None,
                    },
                    span: Span::default(),
                }),
                ty: path("i64", &[]),
                span: Span::default(),
            }],
            ret: None,
            span: Span::default(),
        };
        let cpp = cx("cpp", "x").unimpl("", "f", Some(&f));
        assert!(cpp.starts_with("(void)turns;\n"), "{cpp}");
    }

    #[test]
    fn naming_helpers_match_dhv_ts() {
        assert_eq!(camel("clamp_turns"), "clampTurns");
        assert_eq!(camel("describe_action"), "describeAction");
        assert_eq!(camel("already"), "already");
        assert_eq!(capitalize("prompt"), "Prompt");
        assert_eq!(lower1("Prompt"), "prompt");
        assert_eq!(snake_lower("callTool"), "call_tool");
        assert_eq!(snake_upper("callTool"), "CALL_TOOL");
        assert_eq!(snake_lower("CallTool"), "call_tool");
        assert_eq!(
            haskell_field("ToolResult", "okCount"),
            "_f_tool_result_ok_count"
        );
    }
}
