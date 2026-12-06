//! # 类型检查与严格性校验
//!
//! 实现编译期绝对防线（BNF §5.1 的 S1-S8）与拓扑/投射校验（G/P 系列）。
//!
//! v0.1 → v0.1.1 演进：
//! - 【修复】项名注册缺失导致 project{} 对 graph/struct/enum 等投射目标误报 P3
//! - 【修复】SymbolTable::declare 丢失 name 字段
//! - 【修复】check_graph 重复 match 分支
//! - 【新增】S1 零隐式转换（if/while 条件字面量非 bool）
//! - 【新增】S2 裸 .unwrap() Lint 警告
//! - 【新增】S4 不可变绑定赋值检查
//! - 【新增】S6 AgentLoop 内 match 禁 `_` 通配 + 枚举穷尽性校验（enum 注册表）
//! - 【新增】S7 未使用即错误（let 绑定 / import / graph node；`_` 前缀与 glob import 豁免）
//! - 【新增】S8 变量遮蔽（同作用域错误 / 跨作用域警告）
//! - 完整类型推导与 trait 求解仍留待 P3+（S3 强制错误处理需要返回类型数据流）

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diagnostics::{DiagCode, Diagnostic, Diagnostics};

/// v0.2.54 S-15：12 种整型域边界（i128 容量内判定；u128 以 i128 上界为保守子集）
pub fn int_domain_limits(name: &str) -> Option<(i128, i128)> {
    Some(match name {
        "i8" => (-128, 127),
        "i16" => (-32768, 32767),
        "i32" => (-2147483648, 2147483647),
        "i64" | "isize" => (i64::MIN as i128, i64::MAX as i128),
        "i128" => (i128::MIN, i128::MAX),
        "u8" => (0, 255),
        "u16" => (0, 65535),
        "u32" => (0, 4294967295),
        "u64" | "usize" => (0, u64::MAX as i128),
        "u128" => (0, i128::MAX), // i128 上界即为 u128 域的保守子集判定（超界必非法）
        _ => return None,
    })
}

/// v0.2.54 S-15：字面量后缀 → 域名（250u8 → "u8"）
fn int_suffix_domain(s: IntSuffix) -> Option<&'static str> {
    Some(match s {
        IntSuffix::I8 => "i8",
        IntSuffix::I16 => "i16",
        IntSuffix::I32 => "i32",
        IntSuffix::I64 => "i64",
        IntSuffix::I128 => "i128",
        IntSuffix::Isize => "isize",
        IntSuffix::U8 => "u8",
        IntSuffix::U16 => "u16",
        IntSuffix::U32 => "u32",
        IntSuffix::U64 => "u64",
        IntSuffix::U128 => "u128",
        IntSuffix::Usize => "usize",
    })
}

/// v0.2.54 S-15：单段整型注解 → 域名（非整型/多段/泛型 → None）
fn annotation_domain(ty: &Type) -> Option<String> {
    let TypeKind::Path(pt) = &ty.kind else {
        return None;
    };
    if pt.path.leading_colon || pt.path.segments.len() != 1 || !pt.generic_args.is_empty() {
        return None;
    }
    let n = &pt.path.segments[0].name;
    if int_domain_limits(n).is_some() {
        Some(n.clone())
    } else {
        None
    }
}

/// v0.2.56 S-17：cast 目标 → 域名（复用 annotation_domain 的单段路径判定）
fn domain_of_ty(ty: &Type) -> Option<String> {
    annotation_domain(ty)
}

/// v0.2.56 S-17：按域环绕折叠（truncation-aware，与 interp castValue /
/// rust as 同构）。i128 checked 防检查器自身溢出；u128 以 i128 为保守子集
/// （超出即返回 None —— 与 S-16 静态容量拒绝的口径衔接）。
fn wrap_to_domain(v: i128, dom: &str) -> Option<i128> {
    let (lo, hi) = int_domain_limits(dom)?;
    if dom == "u128" {
        // u128 域在 i128 容量之外：负数环绕会超出 i128 表示 → 保守不折叠
        return if v >= 0 { Some(v) } else { None };
    }
    let span: i128 = hi.wrapping_sub(lo).wrapping_add(1); // 2^N（≤ 2^127，i128 内安全）
                                                          // [0, 2^N) 环绕
    let m = v.rem_euclid(span);
    // 有符号域：[0, 2^(N-1)) 直通；[2^(N-1), 2^N) 平移到负半轴
    let signed = dom.starts_with('i') || dom == "isize";
    if signed && m > hi {
        Some(m - span)
    } else {
        Some(m)
    }
}

/// 绑定来源（S7 报告文案 / 豁免策略使用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    /// `let` 绑定与模式解构绑定 —— S7 追踪
    Let,
    /// 函数/闭包参数 —— S7 豁免（签名即契约）
    Param,
    /// graph 体内 node/let 声明的拓扑节点 —— S7 追踪
    GraphNode,
}

/// 符号表：作用域栈
#[derive(Debug, Default)]
pub struct SymbolTable {
    scopes: Vec<HashMap<String, Symbol>>,
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub mutable: bool,
    pub ty: TypeKind,
    pub used: bool,
    pub kind: SymbolKind,
    pub span: Span,
    /// v0.2.53 S-14：静态字面量类型事实（let 声明处记录，二元运算检查用；
    /// None = 动态值/不可判，保守放行 —— 与 dhv-ts 的 LitTy 口径一致）
    pub lit_ty: Option<SymbolLitTy>,
    /// v0.2.54 S-15：静态可折叠整数值（i128；None = 不可折叠/动态值）
    pub lit_val: Option<i128>,
    /// v0.2.54 S-15：整型域事实（注解名，如 "u8"/"i64"；来源：let 注解/字面量后缀/cast）
    pub dom: Option<String>,
    /// v0.2.67 S-19（#13）：内建值类型静态事实（let 注解优先 / 初始化器推断 /
    /// 参数注解）；std_ty_annot = 来自注解（重赋值不清洗 —— 注解是契约）
    pub std_ty: Option<StdTy>,
    pub std_ty_annot: bool,
    /// v0.2.73 S-21：静态形事实（注解优先；无注解取初始化器的形）与注解来源
    ///（ann_ty = Some 表示契约绑定：重赋值按注解检查，形不随 RHS 清洗）
    pub shape: Option<Shape>,
    pub ann_ty: Option<Type>,
}

/// v0.2.73 S-21：静态「形」（与 dhv-ts checker.ts 的 Shape 字符串编码同构）——
/// 表达式 / 注解的结构类别。可判则判、不可判 → None 保守放行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    Int,
    Float,
    Bool,
    Str,
    Char,
    /// Vec / 数组字面量（Some(n) = n 元数组字面量；None = Vec::new / vec! 等）
    Vec(Option<usize>),
    Map,
    Set,
    Option_,
    Result_,
    Closure,
    /// 单元 `()`（可进任何位置：Ok(()) / Result<(), E>）
    Unit,
    /// 元组（元素形不可判为 None）
    Tuple(Vec<Option<Shape>>),
    Struct(String),
    Enum(String),
    /// 定长数组类型 `[T; N]`（None = N 不是整数字面量）
    Arr(Option<usize>),
}

/// v0.2.73：枚举变体的载荷形状（命名字段 / 元组按位；单元变体 = 空元组）
#[derive(Debug, Clone)]
pub enum VariantShape {
    Named(Vec<(String, Type)>),
    Tuple(Vec<Type>),
}

/// v0.2.73 E-4 / S-21：函数签名（非 self 参数的 (类型, 模式名) + 返回注解）
#[derive(Debug, Clone)]
struct FnSigRec {
    params: Vec<(Type, String)>,
    ret: Option<Type>,
}

impl FnSigRec {
    fn of(f: &FnDef) -> Self {
        FnSigRec {
            params: f
                .params
                .iter()
                .filter(|p| !matches!(p.kind, ParamKind::Self_(_)))
                .map(|p| (p.ty.clone(), param_display(&p.kind)))
                .collect(),
            ret: f.ret.clone(),
        }
    }
}

fn param_display(kind: &ParamKind) -> String {
    match kind {
        ParamKind::Pattern(p) => match &p.kind {
            PatternKind::Ident {
                name, sub: None, ..
            } => name.name.clone(),
            _ => "pattern".to_string(),
        },
        ParamKind::Self_(_) => "self".to_string(),
    }
}

/// v0.2.73 E-4：元组模式的位置元素个数与是否带剩余位（pest 把 `..` 解析为独立的
/// Rest 模式元素或记在 rest_at —— 与 dhv-ts 的 `rest: boolean` 对齐）
fn tuple_pattern_arity(elems: &[Pattern], rest_at: bool) -> (usize, bool) {
    let has_rest = rest_at || elems.iter().any(|p| matches!(p.kind, PatternKind::Rest));
    (
        elems
            .iter()
            .filter(|p| !matches!(p.kind, PatternKind::Rest))
            .count(),
        has_rest,
    )
}

/// S-14 字面量类型域（与 dhv-ts LitTy 同构）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolLitTy {
    Int,
    Float,
    Bool,
    Str,
    Char,
}

// ---------------------------------------------------------------------------
// v0.2.67 S-19（#13）：内建值类型方法面 —— dhv-ts `src/builtins.ts` 的静态镜像。
// check 与 run 对齐（「check 过 = run 不炸」）：接收者静态类型可判（注解 /
// 字面量 / 构造器 / 方法链返回类型）且方法名不在运行期方法面 → check 期 error。
// 两端表面由 conformance 语料（errors/S19_*）对拍锁定，防表间漂移。
// ---------------------------------------------------------------------------

/// S-19：内建值类型（运行期 builtinMethodFor 的判别集）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdTy {
    String,
    Vec,
    HashMap,
    Option,
    Result,
}

impl StdTy {
    pub fn name(self) -> &'static str {
        match self {
            StdTy::String => "String",
            StdTy::Vec => "Vec",
            StdTy::HashMap => "HashMap",
            StdTy::Option => "Option",
            StdTy::Result => "Result",
        }
    }
    /// 诊断文案里的方法表名（与 dhv-ts checker 的 surface 命名一致）
    pub fn surface_name(self) -> &'static str {
        match self {
            StdTy::String => "STRING_METHODS",
            StdTy::Vec => "VEC_METHODS",
            StdTy::HashMap => "MAP_METHODS",
            StdTy::Option => "OPTION_METHODS",
            StdTy::Result => "RESULT_METHODS",
        }
    }
}

/// String 方法面（builtins.ts STRING_METHODS 的 36 键）
const STRING_METHOD_NAMES: &[&str] = &[
    "len",
    "is_empty",
    "push_str",
    "push",
    "as_str",
    "clone",
    "to_string",
    "trim",
    "trim_start",
    "trim_end",
    "contains",
    "starts_with",
    "ends_with",
    "replace",
    "split",
    "split_whitespace",
    "lines",
    "to_lowercase",
    "to_uppercase",
    "chars",
    "repeat",
    "strip_prefix",
    "strip_suffix",
    "find",
    "parse",
    "char_at",
    "char_count",
    "take",
    "join",
    "split_once",
    "rsplit_once",
    "clear",
    "truncate",
    "retain",
    "insert",
    "remove",
];

/// char 方法面（单字符 String 接收者的运行期回退面，CHAR_METHODS 4 键）
const CHAR_METHOD_NAMES: &[&str] = &["to_string", "is_alphabetic", "is_numeric", "clone"];

/// Vec 方法面（VEC_METHODS 53 键，含 v0.2.67 补齐的 into_iter/to_vec/next）
const VEC_METHOD_NAMES: &[&str] = &[
    "len",
    "is_empty",
    "push",
    "pop",
    "clone",
    "first",
    "last",
    "get",
    "contains",
    "join",
    "iter",
    "iter_mut",
    "into_iter",
    "to_vec",
    "next",
    "map",
    "filter",
    "for_each",
    "any",
    "all",
    "fold",
    "enumerate",
    "take",
    "skip",
    "rev",
    "sort",
    "sort_by",
    "append",
    "extend",
    "sum",
    "collect",
    "clear",
    "is_sorted",
    "sort_desc",
    "position",
    "insert",
    "remove",
    "find",
    "filter_map",
    "flat_map",
    "flatten",
    "count",
    "min",
    "max",
    "zip",
    "chain",
    "step_by",
    "reverse",
    "dedup",
    "retain",
    "truncate",
    "chunks",
];

/// HashMap 方法面（MAP_METHODS 13 键）
const MAP_METHOD_NAMES: &[&str] = &[
    "insert",
    "get",
    "contains_key",
    "len",
    "is_empty",
    "remove",
    "clear",
    "keys",
    "values",
    "clone",
    "iter",
];

/// Option 方法面（OPTION_METHODS 14 键）
const OPTION_METHOD_NAMES: &[&str] = &[
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_else",
    "is_some",
    "is_none",
    "map",
    "and_then",
    "ok_or",
    "or",
    "and",
    "cloned",
    "clone",
    "filter",
];

/// Result 方法面（RESULT_METHODS 14 键）
const RESULT_METHOD_NAMES: &[&str] = &[
    "unwrap",
    "expect",
    "is_ok",
    "is_err",
    "ok",
    "err",
    "map",
    "map_err",
    "unwrap_or",
    "clone",
    "and_then",
    "or_else",
    "unwrap_or_else",
    "unwrap_err",
];

/// S-19 判定：内建值类型上的方法是否在运行期方法面。literal_len = 字面量接收者
/// 的 UTF-16 长度（运行期 char 回退面按 ≤1 判定，builtinMethodFor 同款；多字符
/// 字面量直呼 char 方法 check 即拦）；None = 非字面量接收者 → String∪Char 并集。
fn std_method_on_surface(ty: StdTy, name: &str, literal_utf16_len: Option<usize>) -> bool {
    match ty {
        StdTy::String => {
            let in_str = STRING_METHOD_NAMES.contains(&name);
            if literal_utf16_len.map(|n| n > 1).unwrap_or(false) {
                in_str
            } else {
                in_str || CHAR_METHOD_NAMES.contains(&name)
            }
        }
        StdTy::Vec => VEC_METHOD_NAMES.contains(&name),
        StdTy::HashMap => MAP_METHOD_NAMES.contains(&name),
        StdTy::Option => OPTION_METHOD_NAMES.contains(&name),
        StdTy::Result => RESULT_METHOD_NAMES.contains(&name),
    }
}

/// S-19：std 方法的静态返回类型（与 dhv-ts checker.ts STD_METHOD_RET 同表）。
/// 只登记「返回内建值类型」的方法；返回数值/bool/负载类型（unwrap 的 T、fold
/// 的累加值等）→ None（链式追踪终止，保守防假阳性）。turbofish 改写：collect
/// 的泛型实参 String → String（默认 Vec）。
fn std_method_ret(ty: StdTy, name: &str, turbofish: Option<&str>) -> Option<StdTy> {
    match (ty, name) {
        // String 方法面
        (
            StdTy::String,
            "as_str" | "clone" | "to_string" | "trim" | "trim_start" | "trim_end" | "to_lowercase"
            | "to_uppercase" | "repeat" | "replace" | "char_at" | "take" | "remove" | "join",
        ) => Some(StdTy::String),
        (StdTy::String, "split" | "split_whitespace" | "lines" | "chars") => Some(StdTy::Vec),
        (
            StdTy::String,
            "strip_prefix" | "strip_suffix" | "find" | "split_once" | "rsplit_once",
        ) => Some(StdTy::Option),
        (StdTy::String, "parse") => Some(StdTy::Result),
        // Vec 方法面
        (
            StdTy::Vec,
            "clone" | "iter" | "iter_mut" | "into_iter" | "to_vec" | "map" | "filter" | "enumerate"
            | "take" | "skip" | "rev" | "chain" | "zip" | "flat_map" | "flatten" | "filter_map"
            | "step_by" | "chunks",
        ) => Some(StdTy::Vec),
        (StdTy::Vec, "collect") => {
            if turbofish == Some("String") {
                Some(StdTy::String)
            } else {
                Some(StdTy::Vec)
            }
        }
        (
            StdTy::Vec,
            "pop" | "first" | "last" | "get" | "min" | "max" | "find" | "position" | "next",
        ) => Some(StdTy::Option),
        (StdTy::Vec, "join") => Some(StdTy::String),
        // HashMap 方法面
        (StdTy::HashMap, "clone" | "iter" | "keys" | "values") => Some(StdTy::Vec),
        (StdTy::HashMap, "get" | "remove") => Some(StdTy::Option),
        // Option / Result 方法面
        (StdTy::Option, "map" | "filter" | "and" | "or" | "cloned" | "clone") => {
            Some(StdTy::Option)
        }
        (StdTy::Option, "ok_or") => Some(StdTy::Result),
        (StdTy::Result, "ok" | "err") => Some(StdTy::Option),
        (StdTy::Result, "map" | "map_err" | "or_else" | "clone") => Some(StdTy::Result),
        _ => None,
    }
}

/// S-19：类型注解 → 内建值类型（解包 ref/paren；`Vec<T>` 看首段 —— 与 dhv-ts stdTyOf 同构）
fn std_ty_of_type(ty: &Type) -> Option<StdTy> {
    match &ty.kind {
        TypeKind::Path(pt) => {
            if pt.path.leading_colon || pt.path.segments.is_empty() {
                return None;
            }
            match pt.path.segments[0].name.as_str() {
                "String" => Some(StdTy::String),
                "Vec" => Some(StdTy::Vec),
                "HashMap" => Some(StdTy::HashMap),
                "Option" => Some(StdTy::Option),
                "Result" => Some(StdTy::Result),
                _ => None,
            }
        }
        TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => std_ty_of_type(inner),
        _ => None,
    }
}

/// import 符号（S7 追踪；glob `import * as m` 豁免）
#[derive(Debug, Clone)]
struct ImportSym {
    name: String,
    span: Span,
    used: bool,
}

impl SymbolTable {
    pub fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }
    pub fn pop_scope(&mut self) {
        self.scopes.pop();
    }
    pub fn declare(
        &mut self,
        name: &str,
        mutable: bool,
        ty: TypeKind,
        kind: SymbolKind,
        span: Span,
    ) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(
                name.to_string(),
                Symbol {
                    name: name.to_string(),
                    mutable,
                    ty,
                    used: false,
                    kind,
                    span,
                    lit_ty: None,
                    lit_val: None,
                    dom: None,
                    std_ty: None,
                    std_ty_annot: false,
                    shape: None,
                    ann_ty: None,
                },
            );
        }
    }
    /// v0.2.73 S-21：写入形事实（ann_ty = 注解来源；None = 推断来源）
    pub fn set_shape(&mut self, name: &str, shape: Option<Shape>, ann_ty: Option<Type>) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.shape = shape;
                sym.ann_ty = ann_ty;
                return;
            }
        }
    }
    /// v0.2.73 S-21：推断来源的形随重赋值更新（注解来源不动 —— 注解是契约）
    pub fn update_inferred_shape(&mut self, name: &str, shape: Option<Shape>) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                if sym.ann_ty.is_none() {
                    sym.shape = shape;
                }
                return;
            }
        }
    }
    /// v0.2.73 S-21：查形（不标记 used）—— 外层 None = 无此符号；内层 None = 形不可判
    pub fn peek_shape(&self, name: &str) -> Option<Option<Shape>> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .map(|sym| sym.shape.clone())
    }
    /// v0.2.73 S-21：查注解来源的类型（不标记 used）
    pub fn peek_ann_ty(&self, name: &str) -> Option<&Type> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .and_then(|sym| sym.ann_ty.as_ref())
    }
    /// 查找并标记使用
    pub fn lookup(&mut self, name: &str) -> Option<&mut Symbol> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.used = true;
                return Some(sym);
            }
        }
        None
    }
    /// 只查不改（不标记 used）
    pub fn peek(&self, name: &str) -> Option<&Symbol> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }
    /// v0.2.53 S-14：只查 lit_ty 不标记 used（类型检查非使用语义）
    pub fn peek_lit_ty(&self, name: &str) -> Option<SymbolLitTy> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .and_then(|sym| sym.lit_ty)
    }
    /// v0.2.53 S-14：更新当前作用域符号的 lit_ty（let 声明处调用）
    pub fn set_lit_ty(&mut self, name: &str, lit_ty: SymbolLitTy) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.lit_ty = Some(lit_ty);
                return;
            }
        }
    }
    /// v0.2.54 S-14（v3）：重赋值更新字面量事实（None = 清除，保守放行）
    pub fn set_lit_facts(
        &mut self,
        name: &str,
        lit_ty: Option<SymbolLitTy>,
        lit_val: Option<i128>,
        dom: Option<String>,
    ) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.lit_ty = lit_ty;
                sym.lit_val = lit_val;
                sym.dom = dom;
                return;
            }
        }
    }
    /// v0.2.54 S-15：只查折叠值/域（不标记 used）
    pub fn peek_lit_val(&self, name: &str) -> Option<i128> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .and_then(|sym| sym.lit_val)
    }
    pub fn peek_dom(&self, name: &str) -> Option<String> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .and_then(|sym| sym.dom.clone())
    }
    pub fn set_lit_val(&mut self, name: &str, v: i128) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.lit_val = Some(v);
                return;
            }
        }
    }
    pub fn set_dom(&mut self, name: &str, dom: String) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.dom = Some(dom);
                return;
            }
        }
    }
    /// v0.2.67 S-19（#13）：只查 std_ty 不标记 used（类型检查非使用语义）
    pub fn peek_std_ty(&self, name: &str) -> Option<StdTy> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .and_then(|sym| sym.std_ty)
    }
    /// v0.2.67 S-19（#13）：写入 std_ty 事实（annot = 注解来源，重赋值不清洗）
    pub fn set_std_ty(&mut self, name: &str, std_ty: Option<StdTy>, annot: bool) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                sym.std_ty = std_ty;
                sym.std_ty_annot = annot;
                return;
            }
        }
    }
    /// v0.2.67 S-19（#13）：推断来源的 std_ty 随重赋值更新（注解来源不动）
    pub fn update_inferred_std_ty(&mut self, name: &str, std_ty: Option<StdTy>) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(sym) = scope.get_mut(name) {
                if !sym.std_ty_annot {
                    sym.std_ty = std_ty;
                }
                return;
            }
        }
    }
    pub fn current_scope_has(&self, name: &str) -> bool {
        self.scopes
            .last()
            .map(|s| s.contains_key(name))
            .unwrap_or(false)
    }
    pub fn outer_scope_has(&self, name: &str) -> bool {
        if self.scopes.len() < 2 {
            return false;
        }
        self.scopes[..self.scopes.len() - 1]
            .iter()
            .rev()
            .any(|s| s.contains_key(name))
    }
}

/// 编译会话：跨文件符号 + 诊断
pub struct TypeChecker {
    pub diags: Diagnostics,
    pub symbols: SymbolTable,
    /// 文件内定义（含 import）的项名 —— P3 投射目标存在性检查
    pub declared_items: Vec<String>,
    /// enum 注册表：enum 名 → 变体名列表（S6 穷尽性校验；linker 注入跨模块条目）
    enums: HashMap<String, Vec<String>>,
    /// 静态资源清单（block/static 名）：P4 跨模块投射合法性（linker 注入）
    static_resources: HashSet<String>,
    /// 依赖模块导出项（名, 类型串）：§2.15 rules 跨模块展开（linker 注入）
    module_items: Vec<(String, String)>,
    /// v0.2.56 S-18（#L-22）：已知结构体名（值模型断层预警用 —— native
    /// 返回的 plain object 不带 __struct/__enum 运行时标记 → foreign 值）
    structs: HashSet<String>,
    /// M3: 模块导出名集合（模块显示路径 → 导出项名集合）
    module_exports: HashMap<String, HashSet<String>>,
    /// 命名 import 符号（S7 追踪）
    imports: Vec<ImportSym>,
    /// graph AgentLoop 嵌套深度（S6 强化上下文）
    in_agent_loop: usize,
    /// v0.2.67 S-19（#13）：用户 impl 方法名注册表（typeName → 方法名集合）——
    /// 与 dhv-ts interp registerItem 同源（各模块顶层 impl 项，inherent + trait
    /// 合并）。运行期只有 Option/Result（__enum 标记）经 impls 派发用户方法；
    /// String/Vec/HashMap 是原始值，impl 永不派发 → 豁免只对 Option/Result 生效。
    impl_methods: HashMap<String, HashSet<String>>,
    /// v0.2.73 S-20 / E-3 / S-21：结构体字段表（名 → (字段名, 类型)，按声明序）
    struct_fields: HashMap<String, Vec<(String, Type)>>,
    /// v0.2.73：枚举变体载荷形状（枚举名 → (变体名, 形状)，按声明序）
    variant_shapes: HashMap<String, Vec<(String, VariantShape)>>,
    /// v0.2.73：import 别名 → 枚举原名（S-6 / E-3 / 形判定对别名生效 —— 与
    /// dhv-ts checker.ts 的 enumAlias 同构；此前 dhv(Rust) 对 `S::Circle` 别名臂
    /// 的 S-6 穷尽性完全不判，双端分歧）
    enum_aliases: HashMap<String, String>,
    /// v0.2.73 E-4 / S-21：当前文件可见的函数签名（fn 名 / import 别名 → 签名）
    fn_sigs: HashMap<String, FnSigRec>,
    /// 依赖模块的 fn 签名池（原名 → 签名；import 时按原名取用）
    module_fns: HashMap<String, FnSigRec>,
    /// v0.2.73 S-21：当前文件可见的顶层常量静态形（本文件 + import 引入）
    const_shapes: HashMap<String, Shape>,
    /// 依赖模块的常量静态形池（原名 → 形）
    module_consts: HashMap<String, Shape>,
    /// v0.2.73 S-21：当前函数体（fn / graph / impl·trait 方法 / 带返回注解的闭包）
    /// 的返回类型注解 —— 体内 return / 尾表达式的检查基准
    cur_ret: Option<Type>,
    /// v0.2.73 E-5：循环嵌套深度与可见标签（闭包 / async 块进出时清零）
    loop_depth: usize,
    loop_labels: Vec<String>,
    /// v0.2.73：各文件源码（FileId → 去除 BOM 的原文）—— 宏实参按源码子串再解析为
    /// 表达式入检查（parser::parse_macro_arg_exprs）时取文本
    sources: HashMap<FileId, String>,
}

impl TypeChecker {
    pub fn new() -> Self {
        TypeChecker {
            diags: Diagnostics::new(),
            symbols: SymbolTable::default(),
            declared_items: Vec::new(),
            enums: HashMap::new(),
            static_resources: HashSet::new(),
            module_items: Vec::new(),
            structs: HashSet::new(),
            module_exports: HashMap::new(),
            imports: Vec::new(),
            in_agent_loop: 0,
            impl_methods: HashMap::new(),
            struct_fields: HashMap::new(),
            variant_shapes: HashMap::new(),
            enum_aliases: HashMap::new(),
            fn_sigs: HashMap::new(),
            module_fns: HashMap::new(),
            const_shapes: HashMap::new(),
            module_consts: HashMap::new(),
            cur_ret: None,
            loop_depth: 0,
            loop_labels: Vec::new(),
            sources: HashMap::new(),
        }
    }

    /// v0.2.73：登记文件源码（根文件 FileId = 0，依赖模块 1..，与 linker 分配同序）。
    /// BOM 与 parser::parse 同口径剥除（span 偏移相对剥除后的文本）。
    pub fn set_source(&mut self, file_id: FileId, src: &str) {
        self.sources.insert(
            file_id,
            src.strip_prefix('\u{feff}').unwrap_or(src).to_string(),
        );
    }

    /// v0.2.73：每文件状态重置（fn 签名 / 常量形 / 返回注解 / 循环深度）
    fn reset_per_file(&mut self) {
        self.fn_sigs = HashMap::new();
        self.const_shapes = HashMap::new();
        self.cur_ret = None;
        self.loop_depth = 0;
        self.loop_labels = Vec::new();
    }

    /// v0.2.73：名字解析到枚举原名（直接名或 import 别名；非枚举 → None）
    fn enum_orig(&self, name: &str) -> Option<String> {
        if self.enums.contains_key(name) {
            Some(name.to_string())
        } else {
            self.enum_aliases.get(name).cloned()
        }
    }

    /// v0.2.73：枚举变体的载荷形状（orig 为 enum_orig 的结果）
    fn variant_shape(&self, orig: &str, variant: &str) -> Option<VariantShape> {
        self.variant_shapes
            .get(orig)
            .and_then(|vs| vs.iter().find(|(n, _)| n == variant))
            .map(|(_, s)| s.clone())
    }

    /// v0.2.73：类型名是否是 impl 提供的关联函数（非变体的两段路径成员）
    fn impl_assoc_exists(&self, ty: &str, name: &str) -> bool {
        self.impl_methods
            .get(ty)
            .map(|s| s.contains(name))
            .unwrap_or(false)
    }

    /// v0.2.73：登记结构体字段表（名 → (字段名, 类型)；元组/单元结构体无具名字段）
    fn register_struct_fields(&mut self, st: &StructDef) {
        if let StructKind::Named(fields) = &st.kind {
            let list: Vec<(String, Type)> = fields
                .iter()
                .filter_map(|f| f.name.as_ref().map(|n| (n.name.clone(), f.ty.clone())))
                .collect();
            self.struct_fields
                .entry(st.name.name.clone())
                .or_insert(list);
        }
    }

    /// v0.2.73：登记枚举变体载荷形状（命名 / 元组按位；单元变体 = 空元组）
    fn register_enum_variants(&mut self, e: &EnumDef) {
        let shapes: Vec<(String, VariantShape)> = e
            .variants
            .iter()
            .map(|v| {
                let shape = match &v.fields {
                    StructKind::Named(fields) => VariantShape::Named(
                        fields
                            .iter()
                            .filter_map(|f| f.name.as_ref().map(|n| (n.name.clone(), f.ty.clone())))
                            .collect(),
                    ),
                    StructKind::Tuple(fields) => {
                        VariantShape::Tuple(fields.iter().map(|f| f.ty.clone()).collect())
                    }
                    StructKind::Unit => VariantShape::Tuple(Vec::new()),
                };
                (v.name.name.clone(), shape)
            })
            .collect();
        self.variant_shapes
            .entry(e.name.name.clone())
            .or_insert(shapes);
    }

    /// v0.2.73 E-4 / S-21：收集本文件可见的函数签名与常量形（顶层 fn + 嵌套 fn
    /// + import 引入的 fn / const）。宏生成、std 虚拟模块、方法调用不在表内 → 不判。
    fn collect_file_sigs(&mut self, file: &SourceFile) {
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                self.collect_fn_sig_item(item);
                if let Item::Const(c) = item {
                    if let Some(s) = self
                        .shape_of_type(&c.ty)
                        .or_else(|| self.shape_of_expr(&c.value))
                    {
                        self.const_shapes.insert(c.name.name.clone(), s);
                    }
                }
            }
        }
        for top in &file.items {
            let TopLevel::Item(Item::Import(imp)) = top else {
                continue;
            };
            let items: Vec<&ImportItem> = match &imp.spec {
                ImportSpec::Named(items) => items.iter().collect(),
                ImportSpec::Single(it) => vec![it],
                ImportSpec::Namespace { .. } => vec![],
            };
            for it in items {
                let bound = it.alias.as_ref().unwrap_or(&it.name);
                // 本文件同名定义优先（import 名与本地 fn 同名属遮蔽，以本地签名为准）
                if let Some(sig) = self.module_fns.get(&it.name.name).cloned() {
                    self.fn_sigs.entry(bound.name.clone()).or_insert(sig);
                }
                if let Some(s) = self.module_consts.get(&it.name.name).cloned() {
                    self.const_shapes.insert(bound.name.clone(), s);
                }
            }
        }
    }

    fn collect_fn_sig_item(&mut self, item: &Item) {
        match item {
            Item::Fn(f) => {
                self.fn_sigs
                    .entry(f.name.name.clone())
                    .or_insert_with(|| FnSigRec::of(f));
                if let Some(body) = &f.body {
                    self.collect_nested_fns(body);
                }
            }
            Item::Export(exp) => self.collect_fn_sig_item(&exp.item),
            Item::Graph(g) => {
                for gs in &g.body {
                    match gs {
                        GraphStmt::Item(i) => self.collect_fn_sig_item(i),
                        GraphStmt::Stmt(Stmt::Item(i)) => self.collect_fn_sig_item(i),
                        _ => {}
                    }
                }
            }
            Item::Impl(i) => {
                for it in &i.items {
                    if let ImplItem::Fn(f) = it {
                        if let Some(b) = &f.body {
                            self.collect_nested_fns(b);
                        }
                    }
                }
            }
            Item::Trait(t) => {
                for it in &t.items {
                    if let TraitItem::Fn(f) = it {
                        if let Some(b) = &f.body {
                            self.collect_nested_fns(b);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// 块内嵌套 fn 收集（nova 实录：graph 体内的 fn evidence_mass 等嵌套定义）
    fn collect_nested_fns(&mut self, b: &BlockExpr) {
        for s in &b.stmts {
            match s {
                Stmt::Item(i) => self.collect_fn_sig_item(i),
                Stmt::Expr { expr, .. } => self.collect_nested_fns_expr(expr),
                Stmt::Let(l) => {
                    if let Some(i) = &l.init {
                        self.collect_nested_fns_expr(i);
                    }
                    if let Some(e) = &l.else_block {
                        self.collect_nested_fns(e);
                    }
                }
                Stmt::Empty(_) => {}
            }
        }
        if let Some(t) = &b.tail {
            self.collect_nested_fns_expr(t);
        }
    }

    fn collect_nested_fns_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If { then, else_, .. } | ExprKind::IfLet { then, else_, .. } => {
                self.collect_nested_fns(then);
                if let Some(el) = else_ {
                    self.collect_nested_fns_expr(el);
                }
            }
            ExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.collect_nested_fns_expr(&arm.body);
                }
            }
            ExprKind::Loop { body, .. }
            | ExprKind::While { body, .. }
            | ExprKind::WhileLet { body, .. }
            | ExprKind::For { body, .. } => self.collect_nested_fns(body),
            ExprKind::Block(b) | ExprKind::AsyncBlock { body: b, .. } => self.collect_nested_fns(b),
            ExprKind::Closure { body, .. } => self.collect_nested_fns_expr(body),
            _ => {}
        }
    }

    /// v0.2.67 S-19（#13）：收集一个文件的顶层 impl 方法名（根文件与依赖模块
    /// 都在体级检查前预收集 —— 运行期 registerItem 在模块加载时注册，跨文件可见）。
    pub fn harvest_impl_methods(&mut self, file: &SourceFile) {
        for top in &file.items {
            if let TopLevel::Item(Item::Impl(imp)) = top {
                let ty_name = Self::impl_type_name(&imp.self_ty);
                if let Some(n) = ty_name {
                    let set = self.impl_methods.entry(n).or_default();
                    for it in &imp.items {
                        if let ImplItem::Fn(f) = it {
                            set.insert(f.name.name.clone());
                        }
                    }
                }
            }
        }
    }

    /// S-19（#13）：impl 目标类型名（单段路径；多段/非路径 → None 不豁免）
    fn impl_type_name(ty: &Type) -> Option<String> {
        match &ty.kind {
            TypeKind::Path(pt) => {
                if pt.path.leading_colon || pt.path.segments.len() != 1 {
                    return None;
                }
                Some(pt.path.segments[0].name.clone())
            }
            TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => Self::impl_type_name(inner),
            _ => None,
        }
    }

    /// S-19（#13）：用户 impl 豁免 —— 仅 Option/Result（运行期枚举值经 impls
    /// 注册表派发；与 dhv-ts implProvides 同构）
    fn impl_provides(&self, ty: StdTy, name: &str) -> bool {
        match ty {
            StdTy::Option | StdTy::Result => self
                .impl_methods
                .get(ty.name())
                .map(|s| s.contains(name))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// 对整个文件执行全部检查（根文件入口：含 Scale / Project / S 系列）
    pub fn check_file(&mut self, file: &SourceFile) -> &Diagnostics {
        self.reset_per_file();
        // E-1: 顶层重名检查（对齐 dhv-ts checker.ts E-001）
        self.check_e1_duplicate_items(file);
        // Pass 0: 收集项名 / enum 注册表 / import 符号
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                self.collect_item(item);
            }
        }
        // v0.2.73：函数签名 / 常量形（依赖 Pass 0 的类型注册表）
        self.collect_file_sigs(file);
        // Pass 1: 逐项检查
        self.symbols.push_scope();
        for top in &file.items {
            match top {
                TopLevel::Item(item) => self.check_item(item),
                TopLevel::Scale(decl) => self.check_scale(decl),
                TopLevel::Project(proj) => self.check_project(proj, file),
            }
        }
        self.symbols.pop_scope();
        // S7: 未使用 import
        self.report_unused_imports();
        &self.diags
    }

    /// 对依赖模块执行体级 S 系列检查（对齐 dhv-ts：先链接后逐文件检查）。
    ///
    /// 跨模块注册表（enums / static_resources / module_items / diags）保持共享，
    /// 每文件状态（symbols / imports / declared_items / in_agent_loop）独立重置。
    /// 不检查 Scale / Project（仅根文件拥有）。
    pub fn check_module_body(&mut self, module_name: &str, file: &SourceFile) {
        // 重置每文件状态
        self.symbols = SymbolTable::default();
        self.imports = Vec::new();
        self.declared_items = Vec::new();
        self.in_agent_loop = 0;
        self.reset_per_file();

        let diag_start = self.diags.items.len();

        // E-1: 顶层重名检查（对齐 dhv-ts checker.ts E-001）
        self.check_e1_duplicate_items(file);

        // Pass 0: 收集项名 / import 符号（enum 已由 harvest_module 收集）
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                self.collect_item(item);
            }
        }
        // v0.2.73：函数签名 / 常量形
        self.collect_file_sigs(file);
        // Pass 1: 逐项检查（降入 fn / graph / impl 体）
        self.symbols.push_scope();
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                self.check_item(item);
            }
        }
        self.symbols.pop_scope();
        // S7: 该模块的未使用 import
        self.report_unused_imports();

        // 为本模块产生的诊断标记文件名（多文件渲染需要）
        for d in &mut self.diags.items[diag_start..] {
            d.file_hint = module_name.to_string();
        }
    }

    // ------------------------------------------------------------------
    // E-1: 顶层重名检查（对齐 dhv-ts checker.ts E-1；v0.2.68 issue #18：
    // 此前用 NameResolution("E1") 渲染为 M-E1 —— 以 guide 第十章码表为准
    // 统一为 E-1，双端同码）
    // ------------------------------------------------------------------

    /// 检查同一文件内是否存在重复的顶层项名。
    ///
    /// 作用域：每文件独立（不跨模块），与 dhv-ts 行为一致。
    /// 首次定义静默接受，后续重复定义报错。
    /// 跳过 import / impl / macro_call（无独立项名）。
    fn check_e1_duplicate_items(&mut self, file: &SourceFile) {
        let mut seen: HashSet<String> = HashSet::new();
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                let name = match item {
                    Item::Import(_) | Item::Impl(_) | Item::MacroCall { .. } => continue,
                    Item::Export(e) => e.item.name(),
                    _ => item.name(),
                };
                let ident = match name {
                    Some(n) => n,
                    None => continue,
                };
                if seen.contains(&ident.name) {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Duplicate("1"),
                            format!("重复定义顶层项 \"{}\"", ident.name),
                            ident.span,
                        )
                        .note("首个定义已在此文件前方声明，移除此重复项或重命名"),
                    );
                } else {
                    seen.insert(ident.name.clone());
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Pass 0: 收集
    // ------------------------------------------------------------------

    /// 模块注册表收集（linker 调用，检查根文件前）：
    /// 仅收集依赖模块 **导出** 的 enum 变体与静态资源 —— 跨模块 S6/P4 语义。
    /// 不动 declared_items（P3 目标存在性仍由根文件自身 + 其 import 决定）。
    /// M3: 模块导出名收集（linker 调用，检查根文件前）
    pub fn harvest_module(&mut self, module_path: &str, file: &SourceFile) {
        // M3: 收集该模块的 export 名集合
        let mut exported: HashSet<String> = HashSet::new();
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                if let Item::Export(exp) = item {
                    if let Some(name) = exp.item.name() {
                        exported.insert(name.name.clone());
                    }
                }
            }
        }
        self.module_exports
            .insert(module_path.to_string(), exported);

        for top in &file.items {
            if let TopLevel::Item(item) = top {
                self.harvest_module_item(item);
            }
        }
    }

    fn harvest_module_item(&mut self, item: &Item) {
        match item {
            Item::Export(exp) => self.harvest_module_item(&exp.item),
            Item::Enum(e) => {
                let variants: Vec<String> =
                    e.variants.iter().map(|v| v.name.name.clone()).collect();
                self.enums.entry(e.name.name.clone()).or_insert(variants);
                // v0.2.73：变体载荷形状（别名解析 / E-3 / E-4 / S-20 / S-21 的事实源）
                self.register_enum_variants(e);
                self.module_items
                    .push((e.name.name.clone(), "enum".to_string()));
            }
            Item::StaticResource(r) => {
                self.static_resources.insert(r.name.name.clone());
                self.module_items
                    .push((r.name.name.clone(), "block".to_string()));
            }
            Item::Fn(fn_) => {
                self.module_items
                    .push((fn_.name.name.clone(), "fn".to_string()));
                // v0.2.73：依赖模块的 fn 签名池（import 引入时按原名取用）
                self.module_fns
                    .entry(fn_.name.name.clone())
                    .or_insert_with(|| FnSigRec::of(fn_));
            }
            Item::Struct(st) => {
                self.structs.insert(st.name.name.clone());
                self.module_items
                    .push((st.name.name.clone(), "struct".to_string()));
                // v0.2.73：字段表（依赖模块的结构体同样参与字段存在性 / 字段类型检查）
                self.register_struct_fields(st);
            }
            Item::Trait(t) => self
                .module_items
                .push((t.name.name.clone(), "trait".to_string())),
            Item::Const(c) => {
                self.module_items
                    .push((c.name.name.clone(), "const".to_string()));
                // v0.2.73：常量静态形池
                if let Some(s) = self.shape_of_type(&c.ty) {
                    self.module_consts.entry(c.name.name.clone()).or_insert(s);
                }
            }
            Item::TypeAlias(a) => self
                .module_items
                .push((a.name.name.clone(), "type".to_string())),
            Item::Graph(g) => self
                .module_items
                .push((g.name.name.clone(), "graph".to_string())),
            _ => {}
        }
    }

    /// M3: import 名必须被源模块 export（对齐 dhv-ts checker.ts M3）
    pub fn check_m3_imports(&mut self, file_name: &str, file: &SourceFile) {
        let root_dir = std::path::Path::new(file_name)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));

        for top in &file.items {
            if let TopLevel::Item(Item::Import(imp)) = top {
                if imp.from.is_empty() {
                    continue; // std virtual modules
                }

                // 解析模块路径（与 linker::resolve 同逻辑）
                let resolved = match root_dir.join(&imp.from).canonicalize() {
                    Ok(p) => p.display().to_string(),
                    Err(_) => continue, // M2 already reported by linker
                };

                let exported = match self.module_exports.get(&resolved) {
                    Some(s) => s,
                    None => continue, // module not in export map
                };

                // 收集导入的原始名（跳过 namespace/glob import）
                let names: Vec<&Ident> = match &imp.spec {
                    ImportSpec::Named(items) => items.iter().map(|it| &it.name).collect(),
                    ImportSpec::Single(it) => vec![&it.name],
                    ImportSpec::Namespace { .. } => vec![], // glob: skip
                };

                for name in names {
                    if !exported.contains(&name.name) {
                        let module_short = std::path::Path::new(&resolved)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| imp.from.clone());
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::NameResolution("M3"),
                                format!(
                                    "import 失败：`{}` 未被 {} export",
                                    name.name, module_short
                                ),
                                name.span,
                            )
                            .note(format!(
                                "在 {} 中添加 `export {}` 使其对本模块可见",
                                module_short, name.name
                            )),
                        );
                    }
                }
            }
        }
    }

    fn collect_item(&mut self, item: &Item) {
        match item {
            Item::Enum(e) => {
                self.declared_items.push(e.name.name.clone());
                let variants: Vec<String> =
                    e.variants.iter().map(|v| v.name.name.clone()).collect();
                self.enums.insert(e.name.name.clone(), variants);
                // v0.2.73：变体载荷形状（E-3 / E-4 / S-20 / S-21 的事实源）
                self.register_enum_variants(e);
            }
            // v0.2.56 S-18：根文件（与依赖模块体级检查）的 struct 注册 ——
            // harvest_module 只覆盖依赖闭包（不含根），collect_item 才是每文件
            // 必经的收集点（与 dhv-ts checkProgram 全文件收集对齐）。
            Item::Struct(s) => {
                self.declared_items.push(s.name.name.clone());
                self.structs.insert(s.name.name.clone());
                // v0.2.73：字段表
                self.register_struct_fields(s);
            }
            Item::Import(imp) => {
                // `A as B` → B 入表；S7 追踪别名
                let items: Vec<&ImportItem> = match &imp.spec {
                    ImportSpec::Named(items) => items.iter().collect(),
                    ImportSpec::Single(it) => vec![it],
                    ImportSpec::Namespace { .. } => vec![],
                };
                for it in items {
                    let bound = it.alias.as_ref().unwrap_or(&it.name);
                    self.declared_items.push(bound.name.clone());
                    self.imports.push(ImportSym {
                        name: bound.name.clone(),
                        span: bound.span,
                        used: false,
                    });
                    // v0.2.73：枚举别名映射（`import { Shape as S }` 后 S::Circle 臂
                    // 参与 S-6 穷尽性、S-20 字面量字段、E-3 变体存在性 —— 与
                    // dhv-ts enumAlias 同构；别名即使与原名相同也无害）
                    if self.enums.contains_key(&it.name.name) {
                        self.enum_aliases
                            .insert(bound.name.clone(), it.name.name.clone());
                    }
                }
                if let ImportSpec::Namespace { alias } = &imp.spec {
                    // glob import：注册名（P3 可见）但豁免 S7
                    self.declared_items.push(alias.name.clone());
                }
            }
            _ => {
                if let Some(name) = item.name() {
                    self.declared_items.push(name.name.clone());
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Pass 1: 项级检查
    // ------------------------------------------------------------------

    fn check_item(&mut self, item: &Item) {
        match item {
            Item::Graph(g) => self.check_graph(g),
            Item::Fn(f) => self.check_fn(f),
            Item::Impl(i) => {
                if let Some(t) = &i.trait_ty {
                    self.walk_type(t);
                }
                self.walk_type(&i.self_ty);
                for it in &i.items {
                    match it {
                        ImplItem::Fn(f) => self.check_fn(f),
                        ImplItem::Const(c) => {
                            self.walk_type(&c.ty);
                            self.walk_expr(&c.value);
                        }
                        ImplItem::TypeAlias(a) => {
                            self.walk_type(&a.ty);
                        }
                    }
                }
            }
            Item::Struct(s) => {
                if let StructKind::Named(fields) | StructKind::Tuple(fields) = &s.kind {
                    // v0.2.73 E-1：定义内重名 —— 结构体字段
                    let mut seen: HashSet<&str> = HashSet::new();
                    for f in fields {
                        if let Some(n) = &f.name {
                            if !seen.insert(n.name.as_str()) {
                                self.diags.push(
                                    Diagnostic::error(
                                        DiagCode::Duplicate("1"),
                                        format!(
                                            "结构体 {} 的字段 \"{}\" 重复",
                                            s.name.name, n.name
                                        ),
                                        f.span,
                                    )
                                    .note(format!("重命名其中一个 `{}` 字段以消除冲突", n.name)),
                                );
                            }
                        }
                    }
                    for f in fields {
                        self.walk_type(&f.ty);
                    }
                }
            }
            Item::Enum(e) => {
                // v0.2.73 E-1：定义内重名 —— 枚举变体 / 变体字段
                let mut seen: HashSet<&str> = HashSet::new();
                for v in &e.variants {
                    if !seen.insert(v.name.name.as_str()) {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Duplicate("1"),
                                format!("枚举 {} 的变体 \"{}\" 重复", e.name.name, v.name.name),
                                v.span,
                            )
                            .note(format!("重命名其中一个 `{}` 变体以消除冲突", v.name.name)),
                        );
                    }
                    if let StructKind::Named(fields) = &v.fields {
                        let mut fseen: HashSet<&str> = HashSet::new();
                        for f in fields {
                            if let Some(n) = &f.name {
                                if !fseen.insert(n.name.as_str()) {
                                    self.diags.push(Diagnostic::error(
                                        DiagCode::Duplicate("1"),
                                        format!(
                                            "变体 {}::{} 的字段 \"{}\" 重复",
                                            e.name.name, v.name.name, n.name
                                        ),
                                        f.span,
                                    ));
                                }
                            }
                        }
                    }
                    if let StructKind::Named(fields) | StructKind::Tuple(fields) = &v.fields {
                        for f in fields {
                            self.walk_type(&f.ty);
                        }
                    }
                }
            }
            Item::Trait(t) => {
                for b in &t.supertraits {
                    self.walk_type(&b.ty);
                }
                for it in &t.items {
                    match it {
                        TraitItem::FnSig(sig) => {
                            for p in &sig.params {
                                self.walk_type(&p.ty);
                            }
                            if let Some(ret) = &sig.ret {
                                self.walk_type(ret);
                            }
                        }
                        TraitItem::Fn(f) => self.check_fn(f),
                        TraitItem::Const(c) => {
                            self.walk_type(&c.ty);
                            self.walk_expr(&c.value);
                        }
                        TraitItem::TypeAlias(a) => {
                            self.walk_type(&a.ty);
                        }
                    }
                }
            }
            Item::Const(c) => {
                self.walk_type(&c.ty);
                self.walk_expr(&c.value);
                // v0.2.53 S-13：const 整型域字面量校验（与 let 同规则；双编译器一致）
                self.check_int_literal_range(&c.ty, &c.value);
                // v0.2.73 S-21：常量注解与值的形符合性
                let what = format!("常量 \"{}\"", c.name.name);
                self.check_conform(&c.value, &c.ty, &what);
            }
            Item::TypeAlias(a) => {
                self.walk_type(&a.ty);
            }
            Item::Export(exp) => self.check_item(&exp.item),
            Item::StaticResource(r) => {
                // block/static 体内 {{expr}} 插值 — 标记导入使用（对齐 dhv-ts regex 扫描）
                for part in &r.content {
                    if let RawContentPart::Interpolation { expr, .. } = part {
                        self.walk_expr(expr);
                    }
                }
            }
            Item::Import(_) | Item::MacroRules(_) => {}
            // 语句级宏调用（println!(..); 等）：实参 token 树里的标识符按名使用，
            // 防 S7 误报（agent.hsl `println!("...", p.total_len())` 类形态）
            Item::MacroCall { args, .. } => {
                self.mark_macro_arg_idents(args);
                // v0.2.73：带分号的 `println!(..);` 在块内解析为语句级宏调用项（而非
                // 表达式）—— 宏实参的表达式检查必须也挂在这里才覆盖最常见的形态
                self.walk_macro_args(args);
            }
        }
    }

    /// 宏实参 token 树里的标识符按名使用（S7 使用标记；保守过宽，不制造误报）
    fn mark_macro_arg_idents(&mut self, args: &MacroArgs) {
        let mut words = Vec::new();
        collect_token_idents(&args.tokens, &mut words);
        for word in words {
            let _ = self.symbols.lookup(&word);
            self.mark_import_used(&word);
        }
    }

    /// v0.2.73：宏实参按「逗号分隔的表达式列表」入检查（与 dhv-ts checker.ts 的
    /// macroExprs 同构）—— 此前 dhv(Rust) 对 `println!("{}", add(1))` 里的实参个数 /
    /// S-14 / S-19 / S-21 全部失明，只有标识符使用标记。实参文本从源码切片（定界符
    /// 之间），子串再解析的 span 经 parser 的 SPAN_BASE 指回源文件位置；非表达式列表
    /// 形态（`vec![x; n]`、模式宏、生成项的宏）→ 不解析、不检查。
    fn walk_macro_args(&mut self, args: &MacroArgs) {
        let s = args.span.start + 1;
        let e = args.span.end.saturating_sub(1);
        let args_text = self
            .sources
            .get(&args.span.file)
            .and_then(|src| (s <= e && e <= src.len()).then(|| src[s..e].to_string()));
        let Some(text) = args_text else { return };
        let Some(exprs) = crate::parser::parse_macro_arg_exprs(args.span.file, &text, s) else {
            return;
        };
        for x in &exprs {
            self.walk_expr(x);
        }
    }

    /// v0.2.67 S-19（#13）：参数注解的内建值类型记入符号表（fn/graph/闭包参数
    /// 是方法调用接收者的最大聚集面；仅 ident 模式 —— 解构模式不追）
    fn set_param_std_ty(&mut self, ty: &Type, pat: &Pattern) {
        if let (Some(std_ty), PatternKind::Ident { name, .. }) = (std_ty_of_type(ty), &pat.kind) {
            self.symbols.set_std_ty(&name.name, Some(std_ty), true);
        }
    }

    /// v0.2.73 S-21：参数注解的形记入符号表（单绑定模式；解构各名字类型不同不追）
    fn set_param_shape(&mut self, ty: &Type, pat: &Pattern) {
        if let PatternKind::Ident { name, .. } = &pat.kind {
            let shape = self.shape_of_type(ty);
            self.symbols.set_shape(&name.name, shape, Some(ty.clone()));
        }
    }

    /// v0.2.73 S-21 / E-5：函数体边界的上下文保存（返回注解 / 循环深度 / 标签）
    fn save_body_ctx(&self) -> (Option<Type>, usize, Vec<String>) {
        (
            self.cur_ret.clone(),
            self.loop_depth,
            self.loop_labels.clone(),
        )
    }

    fn restore_body_ctx(&mut self, saved: (Option<Type>, usize, Vec<String>)) {
        self.cur_ret = saved.0;
        self.loop_depth = saved.1;
        self.loop_labels = saved.2;
    }

    /// v0.2.73 S-21：函数体尾表达式（块的值）与返回注解的符合性
    fn check_body_tail(&mut self, body: &BlockExpr) {
        let Some(tail) = &body.tail else { return };
        if matches!(
            tail.kind,
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. }
        ) {
            return;
        }
        if let Some(ret) = self.cur_ret.clone() {
            self.check_conform(tail, &ret, "返回值");
        }
    }

    /// S1/S2/S4/S7/S8: 函数体检查
    fn check_fn(&mut self, f: &FnDef) {
        self.symbols.push_scope();
        for p in &f.params {
            self.walk_type(&p.ty);
            if let ParamKind::Pattern(pat) = &p.kind {
                // v0.2.73：参数模式的结构解析（E-3 / E-4 / S-20）
                self.check_pattern_shape(pat);
                self.walk_pattern(pat, SymbolKind::Param);
                // v0.2.67 S-19（#13）：参数注解 std_ty（fn f(s: String) { s.as_bytes() }）
                self.set_param_std_ty(&p.ty, pat);
                // v0.2.73 S-21：参数注解的形
                self.set_param_shape(&p.ty, pat);
            }
        }
        if let Some(ret) = &f.ret {
            self.walk_type(ret);
        }
        // v0.2.73 S-21 / E-5：函数体是返回类型与循环深度的边界（嵌套 fn 体不继承外层）
        let saved = self.save_body_ctx();
        self.cur_ret = f.ret.clone();
        self.loop_depth = 0;
        self.loop_labels.clear();
        if let Some(body) = &f.body {
            self.walk_block_inner(body);
            self.check_body_tail(body);
        }
        self.restore_body_ctx(saved);
        self.pop_scope_report();
    }

    /// G1-G6 拓扑校验 + graph 体内 S 系列检查
    fn check_graph(&mut self, graph: &GraphDef) {
        let span = graph.span;
        // 遍历参数类型和返回类型（S7 导入使用标记）
        for p in &graph.params {
            self.walk_type(&p.ty);
            if let ParamKind::Pattern(pat) = &p.kind {
                // v0.2.73：参数模式的结构解析 + 注解的形
                self.check_pattern_shape(pat);
                self.walk_pattern(pat, SymbolKind::Param);
                // v0.2.67 S-19（#13）：graph 参数注解 std_ty
                self.set_param_std_ty(&p.ty, pat);
                self.set_param_shape(&p.ty, pat);
            }
        }
        if let Some(ret) = &graph.ret {
            self.walk_type(ret);
        }
        self.symbols.push_scope();
        // v0.2.73 S-21 / E-5：graph 体的返回注解与循环深度边界（与 fn 体同权）
        let saved_ctx = self.save_body_ctx();
        self.cur_ret = graph.ret.clone();
        self.loop_depth = 0;
        self.loop_labels.clear();
        let mut has_agent_loop = false;
        let mut declared_nodes: Vec<String> = Vec::new();
        let mut node_spans: HashMap<String, Span> = HashMap::new();

        // Pass A: 注册 node/let 声明（G2 端点表 + S7 追踪）
        for stmt in &graph.body {
            match stmt {
                GraphStmt::Node(n) => {
                    declared_nodes.push(n.name.name.clone());
                    node_spans.insert(n.name.name.clone(), n.name.span);
                    self.symbols.declare(
                        &n.name.name,
                        n.mutable,
                        n.ty.kind.clone(),
                        SymbolKind::GraphNode,
                        n.name.span,
                    );
                    // v0.2.67 S-19（#13）：node 声明注解 std_ty（node buf: Vec<String> = ...）
                    if let Some(std_ty) = std_ty_of_type(&n.ty) {
                        self.symbols.set_std_ty(&n.name.name, Some(std_ty), true);
                    }
                    if let Some(init) = &n.init {
                        self.walk_expr(init);
                    }
                    // v0.2.73 S-21：node 注解与 init 的形符合性（node 与 let 同权）+ 节点绑定形事实
                    if let Some(init) = &n.init {
                        let what = format!("节点 \"{}\"", n.name.name);
                        self.check_conform(init, &n.ty, &what);
                    }
                    {
                        let from_ty = self.shape_of_type(&n.ty);
                        let init_shape = n.init.as_ref().and_then(|i| self.shape_of_expr(i));
                        let ann = Some(n.ty.clone());
                        self.symbols
                            .set_shape(&n.name.name, from_ty.or(init_shape), ann);
                    }
                    self.walk_type(&n.ty);
                }
                GraphStmt::Let(l) => {
                    if let PatternKind::Ident { name, .. } = &l.pattern.kind {
                        declared_nodes.push(name.name.clone());
                    }
                    self.check_let(l);
                }
                _ => {}
            }
        }

        // Pass B: 边与语句
        let mut edge_nodes: HashSet<String> = HashSet::new();
        let mut edge_list: Vec<(String, String, bool)> = Vec::new(); // (from, to, guarded) — G-3 用
                                                                     // G-8（v0.2.53）：重复边声明判重 —— 同 (from, to, 守卫指纹) 二次声明报错。
                                                                     // 实证：同一条 edge 复制两遍静默通过，拓扑统计（边数/覆盖率分母/变异基线）
                                                                     // 直接翻倍污染。守卫指纹：pattern 用 Debug 序列化；expr 守卫用源码位置
                                                                     // （同位置 + 同端点 ≡ 复制粘贴）—— 保守口径，不误报合法的同向多守卫并行边。
        let mut edge_seen: std::collections::HashMap<String, Span> =
            std::collections::HashMap::new();
        for stmt in &graph.body {
            match stmt {
                GraphStmt::Edge(edge) => {
                    let guarded = edge.on.is_some();
                    for i in 0..edge.endpoints.len().saturating_sub(1) {
                        let from = edge.endpoints[i].last().name.clone();
                        let to = edge.endpoints[i + 1].last().name.clone();
                        let guard_fp = match &edge.on {
                            Some(EdgeGuard::Pattern(p)) => {
                                format!("pat:{}", pattern_fingerprint(&p.kind))
                            }
                            Some(EdgeGuard::Expr(e)) => {
                                format!("expr@{}:{}", e.span.start, e.span.end)
                            }
                            None => "unguarded".to_string(),
                        };
                        let key = format!("{from}->{to}|{guard_fp}");
                        if edge_seen.contains_key(&key) {
                            self.diags.push(
                                Diagnostic::error(
                                    DiagCode::Topology("G8"),
                                    format!("重复边声明：{from} -> {to}（拓扑统计将翻倍污染；同向多守卫请用不同 Guard 变体）"),
                                    edge.span,
                                )
                                .note("同 (from, to, 守卫) 的边重复声明会使拓扑统计/覆盖率分母翻倍"),
                            );
                        } else {
                            edge_seen.insert(key, edge.span);
                        }
                        edge_list.push((from, to, guarded));
                    }
                    for ep in &edge.endpoints {
                        let last = ep.last().name.clone();
                        let _ = self.symbols.lookup(&last); // 端点引用即使用
                        edge_nodes.insert(last.clone());
                        if !declared_nodes.contains(&last) {
                            self.diags.push(
                                Diagnostic::error(
                                    DiagCode::Topology("G2"),
                                    format!("edge 端点 `{last}` 未在 graph 体内声明（需先 node/let 声明）"),
                                    ep.span,
                                )
                                .note(format!("在此 graph 内添加声明：`node {last}: <类型>;`")),
                            );
                        }
                    }
                    match &edge.on {
                        Some(EdgeGuard::Pattern(p)) => {
                            // v0.2.73：守卫模式的结构解析（G-5 的可判定子集：未知变体）
                            self.check_pattern_shape(p);
                            self.walk_pattern(p, SymbolKind::Let);
                        }
                        Some(EdgeGuard::Expr(e)) => self.walk_expr(e),
                        None => {}
                    }
                }
                GraphStmt::Stmt(Stmt::Expr { expr, .. }) => {
                    if let ExprKind::Loop { label, body, .. } = &expr.kind {
                        has_agent_loop = true;
                        self.in_agent_loop += 1;
                        // v0.2.73 E-5：AgentLoop 也是循环（体内 break/continue 合法）
                        self.loop_depth += 1;
                        if let Some(l) = label {
                            self.loop_labels.push(l.name.clone());
                        }
                        self.walk_block_inner(body);
                        if label.is_some() {
                            self.loop_labels.pop();
                        }
                        self.loop_depth -= 1;
                        self.in_agent_loop -= 1;
                    } else {
                        self.walk_expr(expr);
                    }
                }
                GraphStmt::Stmt(s) => self.walk_stmt(s),
                GraphStmt::Item(i) => self.check_item(i),
                GraphStmt::Node(_) | GraphStmt::Let(_) => {} // Pass A 已处理
            }
        }

        // v0.2.73 S-21：graph 尾表达式（最后一条 graph 语句为无分号表达式 →
        // interp 以其为 graph 返回值，见 interp callGraph 的 lastIsTail）
        if let Some(GraphStmt::Stmt(Stmt::Expr {
            expr,
            has_semi: false,
        })) = graph.body.last()
        {
            if !matches!(
                expr.kind,
                ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. }
            ) {
                if let Some(ret) = self.cur_ret.clone() {
                    let what = "返回值";
                    self.check_conform(expr, &ret, what);
                }
            }
        }
        self.restore_body_ctx(saved_ctx);

        // G-3: 无条件环检测（编译期可判定死锁）
        let mut adj: HashMap<String, Vec<(String, bool)>> = HashMap::new();
        for (from, to, guarded) in &edge_list {
            adj.entry(from.clone())
                .or_default()
                .push((to.clone(), *guarded));
        }
        for start in adj.keys() {
            // DFS 寻找回连 start 的路径，且路径上无 guard
            let mut stack: Vec<(String, bool)> = vec![(start.clone(), false)];
            let mut visited: HashSet<String> = HashSet::new();
            while let Some((node, any_guard)) = stack.pop() {
                // 回到起点但路径上有 guard → 跳过（不是无条件环）
                if node == *start && any_guard && stack.is_empty() && !visited.is_empty() {
                    continue;
                }
                if let Some(edges) = adj.get(&node) {
                    for (to, guarded) in edges {
                        if to == start {
                            if !any_guard && !guarded {
                                self.diags.push(
                                    Diagnostic::error(
                                        DiagCode::Topology("G3"),
                                        format!("拓扑存在无条件环：{} -> ... -> {}", start, start),
                                        span,
                                    )
                                    .note("无条件环意味着运行时必然死锁；给环上至少一条 edge 添加 `on Guard` 条件"),
                                );
                                stack.clear();
                                break;
                            }
                            continue;
                        }
                        let key = format!("{}->{}", node, to);
                        if visited.contains(&key) {
                            continue;
                        }
                        visited.insert(key);
                        stack.push((to.clone(), any_guard || *guarded));
                    }
                }
            }
        }

        // G4: 孤岛节点警告（声明了 node 但无任何 edge 引用）
        for n in &declared_nodes {
            if !edge_nodes.contains(n) {
                if let Some(&sp) = node_spans.get(n) {
                    self.diags.push(
                        Diagnostic::warning(
                            DiagCode::Topology("G4"),
                            format!("节点 `{n}` 没有任何 edge（孤岛节点）"),
                            sp,
                        )
                        .note("若为插件注入位请添加注释说明；否则检查是否遗漏了连接此节点的 edge"),
                    );
                }
            }
        }

        // G1: 必须至少一个 AgentLoop
        if !has_agent_loop {
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Topology("G1"),
                    format!(
                        "graph `{}` 必须包含至少一个 `loop`（Agent 核心循环）",
                        graph.name
                    ),
                    span,
                )
                .note("Agent 循环是 graph 的语义核心：loop + match Action 强制处理所有分支"),
            );
        }
        self.pop_scope_report();
    }

    fn check_scale(&mut self, decl: &ScaleDecl) {
        if let ScaleMode::Custom(mode) = &decl.mode {
            self.diags.push(
                Diagnostic::warning(
                    DiagCode::Projection("P6"),
                    format!("scale 模式 `{mode}` 未在编译器注册，将回退为 monolith"),
                    decl.span,
                )
                .note("已注册模式: monolith | microkernel"),
            );
        }
    }

    /// P1-P4 投射一致性
    fn check_project(&mut self, proj: &ProjectBlock, file: &SourceFile) {
        let mut seen_paths: HashMap<String, String> = HashMap::new();
        for p in &proj.projections {
            // P2: 路径唯一
            if let Some(existing) = seen_paths.get(&p.path) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Projection("P2"),
                        format!(
                            "物理路径 `{}` 被两个投射项占据：`{existing}` 与 `{}`",
                            p.path,
                            p.target.last().name
                        ),
                        p.span,
                    )
                    .note(format!(
                        "为 `{}` 选择不同的目标路径以避免冲突",
                        p.target.last().name
                    )),
                );
            } else {
                seen_paths.insert(p.path.clone(), p.target.last().name.clone());
            }
            // P3: 目标项必须存在
            let target_name = p.target.last().name.clone();
            if !self.declared_items.contains(&target_name) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Projection("P3"),
                        format!("投射目标 `{target_name}` 在本文件中未定义（或未 import）"),
                        p.span,
                    )
                    .note(format!(
                        "确认 `{target_name}` 已在本文件定义，或通过 `import` 引入"
                    )),
                );
            } else {
                self.mark_import_used(&target_name);
            }
            // P4: block 只能投射静态后端；逻辑项只能投射代码后端
            // 静态资源判定：本文件直接定义 + 依赖模块导出（linker 注入注册表）
            let is_block_target = self.static_resources.contains(&target_name)
                || file
                    .items
                    .iter()
                    .any(|t| matches!(t, TopLevel::Item(Item::StaticResource(r)) if r.name.name == target_name));
            let lang = p.lang.name.as_str();
            // P-4：后端合法性查 38 语言注册表（BNF v1.4 §5.2）
            match crate::langs::resolve(lang) {
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Projection("P4"),
                            format!("未注册的后端语言 `{lang}`（注册表见 dhv targets / BNF v1.4 §5.2，共 38 个）"),
                            p.span,
                        )
                        .note("运行 `dhv targets` 查看全部合法后端 id"),
                    );
                }
                Some(spec) => {
                    if is_block_target && spec.tier != 0 {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Projection("P4"),
                                format!("block/static 资源 `{target_name}` 只能投射到静态格式后端 yaml/markdown/json/toml/ini/xml（当前: {lang}）"),
                                p.span,
                            )
                            .note(format!("将 `{target_name}` 的目标后端改为 yaml / json / toml / markdown / ini / xml 之一")),
                        );
                    }
                    if !is_block_target && spec.tier == 0 {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Projection("P4"),
                                format!("代码项 `{target_name}` 不能投射到静态格式 `{lang}`（需编程语言后端）"),
                                p.span,
                            )
                            .note(format!("将 `{target_name}` 的目标后端改为编程语言，如 rust / python / typescript 等")),
                        );
                    }
                }
            }
        }

        // ------------------------------------------------------------------
        // §2.15（BNF v1.5）投射规则组：声明校验 + 跨文件展开校验
        // ------------------------------------------------------------------
        self.check_projection_rules(proj, file, &mut seen_paths);
    }

    /// rules 规则组：R2 占位符 / R3 重复类型 / R4 未知类型 / R1 显式遮蔽 / P2 路径唯一 / P4 层级
    fn check_projection_rules(
        &mut self,
        proj: &ProjectBlock,
        file: &SourceFile,
        seen_paths: &mut HashMap<String, String>,
    ) {
        use std::collections::BTreeMap;
        const KNOWN: [&str; 9] = [
            "graph", "fn", "struct", "enum", "trait", "const", "type", "block", "static",
        ];
        // 声明校验
        let mut kind_rules: BTreeMap<String, &ProjectionRule> = BTreeMap::new();
        for rule in &proj.rules {
            if !KNOWN.contains(&rule.kind.as_str()) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Projection("P5"),
                        format!(
                            "投射规则类型 `{}` 未注册（支持：graph/fn/struct/enum/trait/const/type/block/static）",
                            rule.kind
                        ),
                        rule.span,
                    )
                    .note("R4：规则类型必须是 graph/fn/struct/enum/trait/const/type/block/static 之一（block 与 static 同义）"),
                );
                continue;
            }
            if kind_rules.contains_key(&rule.kind) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Projection("P5"),
                        format!(
                            "投射规则类型 `{}` 重复声明（R3：同一类型只允许一条规则）",
                            rule.kind
                        ),
                        rule.span,
                    )
                    .note(format!(
                        "R3：每种类型只能有一条规则；删除重复的 `{}` 规则或合并路径",
                        rule.kind
                    )),
                );
                continue;
            }
            // R2：占位符白名单 {name}
            let mut rest = rule.path.as_str();
            while let Some(start) = rest.find('{') {
                if let Some(end) = rest[start..].find('}') {
                    let ph = &rest[start + 1..start + end];
                    if ph != "name" {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Projection("P5"),
                                format!(
                                    "投射规则路径占位符 `{{{ph}}}` 未注册（v1 仅支持 {{name}}）"
                                ),
                                rule.span,
                            )
                            .note("R2：路径模板 v1 仅支持 {name} 占位符，其他占位符暂未注册"),
                        );
                    }
                    rest = &rest[start + end + 1..];
                } else {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Projection("P5"),
                            "投射规则路径模板缺少闭合 `}`".to_string(),
                            rule.span,
                        )
                        .note("检查路径模板中的 `{` 是否有对应的 `}`"),
                    );
                    break;
                }
            }
            kind_rules.insert(rule.kind.clone(), rule);
        }
        if kind_rules.is_empty() {
            return;
        }
        // 展开池：根文件项在前，依赖模块导出项在后（同名时根文件优先）
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut pool: Vec<(String, String)> = Vec::new(); // (name, kind)
        for top in &file.items {
            if let TopLevel::Item(item) = top {
                if let (Some(name), Some(kind)) = (item.name(), item_kind(item)) {
                    if seen_names.insert(name.name.clone()) {
                        pool.push((name.name.clone(), kind.to_string()));
                    }
                }
            }
        }
        for (name, kind) in self.module_items.clone() {
            if seen_names.insert(name.clone()) {
                pool.push((name, kind));
            }
        }
        // 显式映射名集合（R1 遮蔽原则：显式映射优先）
        let explicit: HashSet<String> = proj
            .projections
            .iter()
            .map(|p| p.target.last().name.clone())
            .collect();
        for (name, kind) in pool {
            if explicit.contains(&name) {
                continue;
            }
            // impl / import / macro 无名项或不参与自动投射的类型
            let rule_kind = normalize_kind(&kind);
            let Some(rule) = kind_rules.get(&rule_kind) else {
                continue;
            };
            let path = rule.path.replace("{name}", &name);
            // P2 路径唯一
            if let Some(existing) = seen_paths.get(&path) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Projection("P2"),
                        format!(
                        "物理路径 `{}` 被两个投射项占据：`{existing}` 与 `{name}`（rules 展开）",
                        path
                    ),
                        rule.span,
                    )
                    .note(format!(
                        "为 {name} 或 rules 路径模板选择不同的目标以避免冲突"
                    )),
                );
            } else {
                seen_paths.insert(path.clone(), name.clone());
            }
            // P4 层级
            match crate::langs::resolve(rule.lang.name.as_str()) {
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Projection("P4"),
                            format!(
                                "未注册的后端语言 `{}`（rules 展开，项 {name}）",
                                rule.lang.name
                            ),
                            rule.span,
                        )
                        .note("运行 dhv targets 查看全部合法后端 id"),
                    );
                }
                Some(spec) => {
                    let is_block = rule_kind == "block";
                    if is_block && spec.tier != 0 {
                        self.diags.push(Diagnostic::error(
                            DiagCode::Projection("P4"),
                            format!(
                                "block/static 资源 `{name}` 只能投射到静态格式后端（rules 展开，当前: {0}）",
                                rule.lang.name
                            ),
                            rule.span,
                        ).note("将 rules 的 lang 改为 yaml / json / toml / markdown / ini / xml 之一"));
                    }
                    if !is_block && spec.tier == 0 {
                        self.diags.push(Diagnostic::error(
                            DiagCode::Projection("P4"),
                            format!(
                                "代码项 `{name}` 不能投射到静态格式 `{0}`（rules 展开，需编程语言后端）",
                                rule.lang.name
                            ),
                            rule.span,
                        ).note("将 rules 的 lang 改为编程语言，如 rust / python / typescript 等"));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // 语句 / 表达式遍历（S 系列检查主体）
    // ------------------------------------------------------------------

    /// v0.2.53 S-13：整型域字面量校验。
    /// rustc 真机对拍实证：`let x: i8 = 300` 在 check 双端放行、emit rust 后
    /// rustc 报 literal out of range —— 跨后端语义漂移（python/js 静默放行）。
    /// 静态拦截：注解为 12 种整型之一且 init 为（可带负号的）整数字面量时，
    /// 值必须落在注解类型域内。非字面量不判（BigInt 任意精度为既定设计）。
    fn check_int_literal_range(&mut self, ty: &Type, init: &Expr) {
        let TypeKind::Path(pt) = &ty.kind else { return };
        if pt.path.leading_colon || pt.path.segments.len() != 1 || !pt.generic_args.is_empty() {
            return;
        }
        let name = &pt.path.segments[0].name;
        let Some((lo, hi)) = int_domain_limits(name) else {
            return;
        };
        // 展开一元负号（u* 域外负值同样在此拦截）
        let (neg, inner): (bool, &Expr) = match &init.kind {
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
            } => (true, &**operand),
            _ => (false, init),
        };
        let ExprKind::Literal(lit) = &inner.kind else {
            return;
        };
        let LiteralKind::Int {
            value, overflow, ..
        } = &lit.kind
        else {
            return;
        };
        // v0.2.54 L-10：超 i128 容量字面量（S-16 另拒）此处不再误判域内
        if *overflow {
            return;
        }
        let v: i128 = if neg {
            -(*value as i128)
        } else {
            *value as i128
        };
        if v < lo || v > hi {
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S13"),
                    format!("整数字面量 {v} 超出 {name} 域 [{lo}, {hi}]（rustc 后端将拒绝编译，python/js 后端静默放行 —— 跨后端漂移；显式截断请用 as）"),
                    init.span,
                ),
            );
        }
    }

    /// v0.2.67 S-19（#13）：表达式的静态内建值类型（与 dhv-ts checker.ts
    /// stdTyOfExpr 同构）。覆盖：字面量（str/char→String，数组→Vec）/ 单段
    /// 路径（绑定 std_ty）/ 构造器（Some/Ok/Err/String::from/Vec::new/
    /// HashMap::new）/ vec!·format! 宏 / 方法链（std_method_ret，含 collect
    /// turbofish 改写）/ 切片与下标 / 显式 cast / str+str 拼接。不可判 → None
    ///（保守放行，零假阳性优先）。
    fn std_ty_of_expr(&self, e: &Expr) -> Option<StdTy> {
        match &e.kind {
            ExprKind::Literal(l) => match &l.kind {
                LiteralKind::Str { .. } | LiteralKind::Char(_) => Some(StdTy::String),
                _ => None,
            },
            ExprKind::Array(_) | ExprKind::ArrayRepeat { .. } => Some(StdTy::Vec),
            ExprKind::Path(p) if p.segments.len() == 1 && !p.leading_colon => {
                self.symbols.peek_std_ty(&p.segments[0].name)
            }
            ExprKind::MethodCall {
                receiver,
                method,
                generic_args,
                ..
            } => {
                let recv_ty = self.std_ty_of_expr(receiver)?;
                let turbofish = generic_args.iter().find_map(|g| match g {
                    GenericArg::Type(t) => {
                        let TypeKind::Path(pt) = &t.kind else {
                            return None;
                        };
                        if pt.path.segments.len() == 1 && !pt.path.leading_colon {
                            Some(pt.path.segments[0].name.clone())
                        } else {
                            None
                        }
                    }
                    _ => None,
                });
                std_method_ret(recv_ty, &method.name, turbofish.as_deref())
            }
            ExprKind::Call { callee, .. } => {
                let ExprKind::Path(p) = &callee.kind else {
                    return None;
                };
                if p.leading_colon {
                    return None;
                }
                let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
                match segs.as_slice() {
                    ["Some"] => Some(StdTy::Option),
                    ["Ok"] | ["Err"] => Some(StdTy::Result),
                    ["Option", "Some"] => Some(StdTy::Option),
                    ["Result", "Ok"] | ["Result", "Err"] => Some(StdTy::Result),
                    ["String", "from" | "new" | "with_capacity"] => Some(StdTy::String),
                    ["Vec", "new" | "with_capacity"] => Some(StdTy::Vec),
                    ["HashMap", "new" | "with_capacity"] => Some(StdTy::HashMap),
                    _ => None,
                }
            }
            ExprKind::Macro { path, .. } => {
                let head = path.segments.last().map(|s| s.name.as_str()).unwrap_or("");
                match head {
                    "vec" => Some(StdTy::Vec),
                    "format" => Some(StdTy::String),
                    _ => None,
                }
            }
            ExprKind::Slice { base, .. } => match self.std_ty_of_expr(base)? {
                StdTy::String => Some(StdTy::String),
                StdTy::Vec => Some(StdTy::Vec),
                _ => None,
            },
            ExprKind::Index { base, .. } => {
                // String 下标 → 单字符 String；Vec 下标 → 元素类型不可判
                match self.std_ty_of_expr(base) {
                    Some(StdTy::String) => Some(StdTy::String),
                    _ => None,
                }
            }
            ExprKind::Cast { ty, .. } => std_ty_of_type(ty),
            ExprKind::Binary {
                op: BinaryOp::Add,
                lhs,
                rhs,
                ..
            } => {
                // str + str 拼接 → String（其余二元结果不可判）
                match (self.std_ty_of_expr(lhs), self.std_ty_of_expr(rhs)) {
                    (Some(StdTy::String), Some(StdTy::String)) => Some(StdTy::String),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// v0.2.73 S-21：类型注解 → 形（不可判 / 未注册类型名 → None）。与 dhv-ts
    /// checker.ts shapeOfTy 同构：解包 ref/paren；标量 5 类 / Vec·HashMap·HashSet /
    /// Option·Result / 用户结构体·枚举（含 import 别名）/ 元组 / 定长数组·切片。
    fn shape_of_type(&self, ty: &Type) -> Option<Shape> {
        match &ty.kind {
            TypeKind::Ref { inner, .. } | TypeKind::Paren(inner) => self.shape_of_type(inner),
            TypeKind::Path(pt) => {
                if pt.path.leading_colon || pt.path.segments.len() != 1 {
                    return None;
                }
                let head = pt.path.segments[0].name.as_str();
                Some(match head {
                    _ if int_domain_limits(head).is_some() => Shape::Int,
                    "f32" | "f64" => Shape::Float,
                    "bool" => Shape::Bool,
                    "String" | "str" => Shape::Str,
                    "char" => Shape::Char,
                    "Vec" => Shape::Vec(None),
                    "HashMap" | "BTreeMap" => Shape::Map,
                    "HashSet" | "BTreeSet" => Shape::Set,
                    "Option" => Shape::Option_,
                    "Result" => Shape::Result_,
                    _ => {
                        if self.structs.contains(head) {
                            Shape::Struct(head.to_string())
                        } else if let Some(orig) = self.enum_orig(head) {
                            Shape::Enum(orig)
                        } else {
                            return None;
                        }
                    }
                })
            }
            TypeKind::Tuple(items) => {
                if items.is_empty() {
                    Some(Shape::Unit)
                } else {
                    Some(Shape::Tuple(
                        items.iter().map(|t| self.shape_of_type(t)).collect(),
                    ))
                }
            }
            TypeKind::Array { len, .. } => {
                let n = match &len.kind {
                    ConstArgKind::Literal(l) => match &l.kind {
                        LiteralKind::Int {
                            value,
                            overflow: false,
                            ..
                        } => Some(*value as usize),
                        _ => None,
                    },
                    _ => None,
                };
                Some(Shape::Arr(n))
            }
            TypeKind::Slice(_) => Some(Shape::Vec(None)),
            _ => None,
        }
    }

    /// v0.2.73 S-21：表达式 → 形（不可判 → None）。与 dhv-ts shapeOfExpr 同构 ——
    /// 比 expr_lit_ty 多出容器/复合类别、沿作用域传播（绑定形事实）、顶层函数
    /// 返回注解 / 顶层常量 / std 方法面的确定返回形 / 分支同形合并。
    fn shape_of_expr(&self, e: &Expr) -> Option<Shape> {
        self.shape_of_expr_sc(e, &HashMap::new())
    }

    fn shape_of_expr_sc(&self, e: &Expr, local: &HashMap<String, Option<Shape>>) -> Option<Shape> {
        let se = |x: &Expr| self.shape_of_expr_sc(x, local);
        match &e.kind {
            ExprKind::Literal(l) => Some(match &l.kind {
                LiteralKind::Int { .. } => Shape::Int,
                LiteralKind::Float { .. } => Shape::Float,
                LiteralKind::Bool(_) => Shape::Bool,
                LiteralKind::Str { .. } => Shape::Str,
                LiteralKind::Char(_) => Shape::Char,
            }),
            ExprKind::Unary { op, operand } => match op {
                UnaryOp::Not => Some(Shape::Bool),
                UnaryOp::Neg => se(operand),
                UnaryOp::Ref | UnaryOp::RefMut => se(operand),
                UnaryOp::Deref => None,
            },
            ExprKind::Array(items) => Some(Shape::Vec(Some(items.len()))),
            ExprKind::ArrayRepeat { .. } => Some(Shape::Vec(None)),
            ExprKind::Tuple(items) => {
                if items.is_empty() {
                    Some(Shape::Unit)
                } else {
                    Some(Shape::Tuple(items.iter().map(se).collect()))
                }
            }
            ExprKind::Struct { path, .. } => {
                if path.leading_colon {
                    return None;
                }
                match path.segments.len() {
                    1 if self.structs.contains(&path.segments[0].name) => {
                        Some(Shape::Struct(path.segments[0].name.clone()))
                    }
                    2 => self.enum_orig(&path.segments[0].name).map(Shape::Enum),
                    _ => None,
                }
            }
            ExprKind::Path(p) => {
                if p.leading_colon {
                    return None;
                }
                match p.segments.len() {
                    1 => {
                        let n = &p.segments[0].name;
                        match n.as_str() {
                            "None" => Some(Shape::Option_),
                            "Ok" | "Err" | "Some" => None,
                            _ => {
                                if let Some(s) = local.get(n.as_str()) {
                                    return s.clone();
                                }
                                if let Some(s) = self.symbols.peek_shape(n) {
                                    return s;
                                }
                                self.const_shapes.get(n.as_str()).cloned()
                            }
                        }
                    }
                    2 => self.enum_orig(&p.segments[0].name).map(Shape::Enum),
                    _ => None,
                }
            }
            ExprKind::Call { callee, .. } => {
                let ExprKind::Path(p) = &callee.kind else {
                    return None;
                };
                if p.leading_colon {
                    return None;
                }
                let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
                match segs.as_slice() {
                    ["Some"] => Some(Shape::Option_),
                    ["Ok" | "Err"] => Some(Shape::Result_),
                    ["Option", "Some" | "None"] => Some(Shape::Option_),
                    ["Result", "Ok" | "Err"] => Some(Shape::Result_),
                    ["Vec", "new" | "with_capacity" | "from"] => Some(Shape::Vec(None)),
                    ["String", "from" | "new" | "with_capacity"] => Some(Shape::Str),
                    ["HashMap", "new" | "with_capacity" | "from"] => Some(Shape::Map),
                    ["HashSet", "new" | "with_capacity" | "from"] => Some(Shape::Set),
                    [n] => {
                        // 局部同名绑定（闭包值/参数）不是该函数 → 不判
                        if self.symbols.peek(n).is_some() {
                            return None;
                        }
                        self.fn_sigs
                            .get(*n)
                            .and_then(|s| s.ret.as_ref())
                            .and_then(|t| self.shape_of_type(t))
                    }
                    [a, _] => self.enum_orig(a).map(Shape::Enum),
                    _ => None,
                }
            }
            ExprKind::MethodCall {
                receiver, method, ..
            } => method_shape(&method.name, se(receiver).as_ref()),
            ExprKind::Cast { ty, .. } => self.shape_of_type(ty),
            ExprKind::Binary { op, lhs, rhs } => {
                use BinaryOp::*;
                if matches!(op, Eq | Ne | Lt | Gt | Le | Ge | And | Or) {
                    return Some(Shape::Bool);
                }
                let l = se(lhs);
                let r = se(rhs);
                let num = |s: &Option<Shape>| matches!(s, Some(Shape::Int) | Some(Shape::Float));
                if !num(&l) || !num(&r) {
                    // str + str 拼接 → str（其余非数值组合不判，S-14 另行拦截）
                    return if matches!(op, Add)
                        && matches!(l, Some(Shape::Str) | Some(Shape::Char))
                        && matches!(r, Some(Shape::Str) | Some(Shape::Char))
                    {
                        Some(Shape::Str)
                    } else {
                        None
                    };
                }
                if matches!(op, Add | Sub | Mul | Div | Rem) {
                    // 两侧 int → int；任一侧 float → float
                    return Some(if l == Some(Shape::Int) && r == Some(Shape::Int) {
                        Shape::Int
                    } else {
                        Shape::Float
                    });
                }
                // 位运算 / 移位：仅两侧 int 可判
                Some(Shape::Int).filter(|_| l == r && l == Some(Shape::Int))
            }
            ExprKind::Macro { path, .. } => match path.last().name.as_str() {
                "format" => Some(Shape::Str),
                "vec" => Some(Shape::Vec(None)),
                _ => None,
            },
            ExprKind::If { then, else_, .. } | ExprKind::IfLet { then, else_, .. } => {
                let t = self.shape_of_block(then, local);
                match (t, else_) {
                    (Some(t), Some(el)) if se(el) == Some(t.clone()) => Some(t),
                    _ => None,
                }
            }
            ExprKind::Match { arms, .. } => {
                let mut common: Option<Shape> = None;
                for arm in arms {
                    let s = se(&arm.body)?;
                    match &common {
                        None => common = Some(s),
                        Some(c) if *c == s => {}
                        _ => return None,
                    }
                }
                common
            }
            ExprKind::Block(b) => self.shape_of_block(b, local),
            ExprKind::Closure { .. } => Some(Shape::Closure),
            _ => None,
        }
    }

    /// 块的形 = 尾表达式的形（块内 let 绑定的形在临时表里登记；不模拟赋值）
    fn shape_of_block(
        &self,
        b: &BlockExpr,
        outer: &HashMap<String, Option<Shape>>,
    ) -> Option<Shape> {
        let tail = b.tail.as_deref()?;
        if matches!(
            tail.kind,
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. }
        ) {
            return None;
        }
        let mut local: HashMap<String, Option<Shape>> = outer.clone();
        for st in &b.stmts {
            let Stmt::Let(l) = st else { continue };
            let PatternKind::Ident {
                name, sub: None, ..
            } = &l.pattern.kind
            else {
                continue;
            };
            let shape = match &l.ty {
                Some(t) => self.shape_of_type(t),
                None => l
                    .init
                    .as_ref()
                    .and_then(|i| self.shape_of_expr_sc(i, &local)),
            };
            local.insert(name.name.clone(), shape);
        }
        self.shape_of_expr_sc(tail, &local)
    }

    /// v0.2.73 S-21：值表达式与类型注解的符合性 —— 两侧的形都可判且不相容 →
    /// error；相容时下沉一层载荷（元组元素 / 数组元素 / Ok·Err·Some 的载荷）。
    fn check_conform(&mut self, e: &Expr, ty: &Type, what: &str) {
        let Some(ann) = self.shape_of_type(ty) else {
            return;
        };
        let Some(v) = self.shape_of_expr(e) else {
            return;
        };
        if matches!(v, Shape::Unit) {
            return;
        }
        // char 细化：str 字面量入 char 注解须恰为 1 个码点（HSL 的 char 即单字符 String）
        let char_len_bad = ann == Shape::Char
            && v == Shape::Str
            && matches!(&e.kind, ExprKind::Literal(l) if matches!(&l.kind, LiteralKind::Str { value, .. } if value.chars().count() != 1));
        if char_len_bad || !shape_compatible(&v, &ann) {
            let shown = type_display(ty);
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S21"),
                    format!(
                        "{what}的类型注解为 {shown}，但值是 {}（S-21；rustc 后端编译期拒绝，interp/python/js 静默放行或产生垃圾值 —— 跨后端漂移；转换请显式 as）",
                        shape_display(&v, e)
                    ),
                    e.span,
                )
                .note("完整类型推导不在本层：仅当注解与值的静态形都可判时才判；转换请显式 `as`，浮点注解请写浮点字面量（5.0）"),
            );
            return;
        }
        // 载荷下沉（注解带类型实参 / 元组元素时才判；形参里的不可判位自动跳过）
        match (&e.kind, &ty.kind) {
            (ExprKind::Tuple(items), TypeKind::Tuple(tys)) if items.len() == tys.len() => {
                for (i, (it, tt)) in items.iter().zip(tys.iter()).enumerate() {
                    self.check_conform(it, tt, &format!("{what}的第 {} 个元素", i + 1));
                }
            }
            (ExprKind::Array(items), _) => {
                let elem_ty: Option<&Type> = match &ty.kind {
                    TypeKind::Path(pt)
                        if pt.path.segments.first().map(|s| s.name.as_str()) == Some("Vec") =>
                    {
                        pt.generic_args.iter().find_map(|g| match g {
                            GenericArg::Type(t) => Some(t),
                            _ => None,
                        })
                    }
                    TypeKind::Slice(inner) | TypeKind::Array { elem: inner, .. } => {
                        Some(inner.as_ref())
                    }
                    _ => None,
                };
                if let Some(et) = elem_ty {
                    let et = et.clone();
                    for it in items {
                        self.check_conform(it, &et, &format!("{what}的数组元素"));
                    }
                }
            }
            (ExprKind::Call { callee, args }, _) if args.len() == 1 => {
                let ExprKind::Path(p) = &callee.kind else {
                    return;
                };
                if p.leading_colon {
                    return;
                }
                let ctor = match p.segments.len() {
                    1 => p.segments[0].name.as_str(),
                    2 => p.segments[1].name.as_str(),
                    _ => return,
                };
                let slot = match (ctor, p.segments.len()) {
                    ("Some", _) if p.segments.len() == 1 || p.segments[0].name == "Option" => 0,
                    ("Ok", _) if p.segments.len() == 1 || p.segments[0].name == "Result" => 0,
                    ("Err", _) if p.segments.len() == 1 || p.segments[0].name == "Result" => 1,
                    _ => return,
                };
                let inner = match &ty.kind {
                    TypeKind::Path(pt) => pt
                        .generic_args
                        .iter()
                        .filter_map(|g| match g {
                            GenericArg::Type(t) => Some(t.clone()),
                            _ => None,
                        })
                        .nth(slot),
                    _ => None,
                };
                if let Some(inner) = inner {
                    self.check_conform(&args[0], &inner, &format!("{what}的 {ctor} 载荷"));
                }
            }
            _ => {}
        }
    }

    /// v0.2.53 S-14：表达式的静态字面量类型（lit / 一元负号包裹 / 显式 cast 目标 /
    /// 单段 path 查符号表 lit_ty）—— 与 dhv-ts litTypeOf 同构。不可判 → None。
    fn expr_lit_ty(&self, e: &Expr) -> Option<SymbolLitTy> {
        match &e.kind {
            ExprKind::Literal(l) => match &l.kind {
                LiteralKind::Int { .. } => Some(SymbolLitTy::Int),
                LiteralKind::Float { .. } => Some(SymbolLitTy::Float),
                LiteralKind::Bool(_) => Some(SymbolLitTy::Bool),
                LiteralKind::Str { .. } => Some(SymbolLitTy::Str),
                LiteralKind::Char(_) => Some(SymbolLitTy::Char),
            },
            ExprKind::Unary {
                op: UnaryOp::Neg | UnaryOp::Not,
                operand,
                ..
            } => self.expr_lit_ty(operand),
            ExprKind::Cast { ty, .. } => {
                // 显式 cast 目标类型可作为静态事实
                let TypeKind::Path(pt) = &ty.kind else {
                    return None;
                };
                if pt.path.leading_colon || pt.path.segments.len() != 1 {
                    return None;
                }
                match pt.path.segments[0].name.as_str() {
                    "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32"
                    | "u64" | "u128" | "usize" => Some(SymbolLitTy::Int),
                    "f32" | "f64" => Some(SymbolLitTy::Float),
                    "bool" => Some(SymbolLitTy::Bool),
                    "String" | "str" => Some(SymbolLitTy::Str),
                    "char" => Some(SymbolLitTy::Char),
                    _ => None,
                }
            }
            ExprKind::Path(p) if p.segments.len() == 1 && !p.leading_colon => {
                self.symbols.peek_lit_ty(&p.segments[0].name)
            }
            _ => None,
        }
    }

    /// v0.2.54 S-15：整型域事实（cast 目标 / 带后缀字面量 / 作用域声明）—— 与 dhv-ts intDomainOf 同构
    fn int_domain_of(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Cast { ty, .. } => {
                let TypeKind::Path(pt) = &ty.kind else {
                    return None;
                };
                if pt.path.leading_colon || pt.path.segments.len() != 1 {
                    return None;
                }
                let n = &pt.path.segments[0].name;
                if int_domain_limits(n).is_some() {
                    return Some(n.clone());
                }
                None
            }
            ExprKind::Literal(l) => match &l.kind {
                // 后缀字面量（250u8）；overflow 字面量无域（S-16 另拒）
                LiteralKind::Int {
                    suffix: Some(s),
                    overflow: false,
                    ..
                } => int_suffix_domain(*s).map(|d| d.to_string()),
                _ => None,
            },
            ExprKind::Path(p) if p.segments.len() == 1 && !p.leading_colon => {
                self.symbols.peek_dom(&p.segments[0].name)
            }
            _ => None,
        }
    }

    /// v0.2.54 S-15：静态可折叠整数值（i128 checked 运算，防检查器自身溢出 panic）
    /// v0.2.56 S-17：cast 域折叠（truncation-aware）—— 此前不穿 cast，
    /// `300 as u8 + 300`（折叠后 344 越域）静态漏报；与 dhv-ts intValOf 同构。
    fn expr_int_val(&self, e: &Expr) -> Option<i128> {
        match &e.kind {
            ExprKind::Literal(l) => match &l.kind {
                LiteralKind::Int {
                    value,
                    overflow: false,
                    ..
                } => Some(*value),
                _ => None,
            },
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
                ..
            } => self
                .expr_int_val(operand)
                .map(|v| v.checked_neg())
                .flatten(),
            ExprKind::Path(p) if p.segments.len() == 1 && !p.leading_colon => {
                self.symbols.peek_lit_val(&p.segments[0].name)
            }
            // v0.2.56 S-17：cast 到整型域 = 显式截断投射（环绕，与 interp
            // castValue / rust as 同构）；cast 到 float/String/bool/char → None。
            ExprKind::Cast { expr, ty, .. } => {
                let dom = domain_of_ty(ty)?;
                let v = self.expr_int_val(expr)?;
                wrap_to_domain(v, &dom)
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                use BinaryOp::*;
                if !matches!(op, Add | Sub | Mul | Div | Rem) {
                    return None;
                }
                let l = self.expr_int_val(lhs)?;
                let r = self.expr_int_val(rhs)?;
                let res = match op {
                    Add => l.checked_add(r),
                    Sub => l.checked_sub(r),
                    Mul => l.checked_mul(r),
                    Div => {
                        if r == 0 {
                            return None;
                        } // 除零不折叠（静态另有专项诊断）
                        l.checked_div(r)
                    }
                    Rem => {
                        if r == 0 {
                            return None;
                        }
                        l.checked_rem(r)
                    }
                    _ => return None,
                };
                res // 折叠自身溢出 i128 → None（保守；dhv-ts BigInt 精确折叠但两侧零误报口径一致 —— 超容量的源字面量已由 S-16 拒绝）
            }
            _ => None,
        }
    }

    /// v0.2.54 S-15：静态折叠 + 域已知 → 溢出/除零检查（与 dhv-ts checkDomainArith 同口径）
    fn check_domain_arith(&mut self, op: BinaryOp, lhs: &Expr, rhs: &Expr, span: Span) {
        use BinaryOp::*;
        let (Some(lv), Some(rv)) = (self.expr_int_val(lhs), self.expr_int_val(rhs)) else {
            return;
        };
        if matches!(op, Div | Rem) && rv == 0 {
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S15"),
                    format!(
                        "静态可证除零：{lv} {} 0（interp 运行期 HRuntimeError，rustc 后端 deny(unconditional_panic) 编译期拒绝；python ZeroDivisionError，js 静默 NaN）",
                        op.as_str()
                    ),
                    span,
                ),
            );
            return;
        }
        let dom = self.int_domain_of(lhs).or_else(|| self.int_domain_of(rhs));
        let Some(dom) = dom else { return };
        let Some((lo, hi)) = int_domain_limits(&dom) else {
            return;
        };
        let res: Option<i128> = match op {
            Add => lv.checked_add(rv),
            Sub => lv.checked_sub(rv),
            Mul => lv.checked_mul(rv),
            Div => lv.checked_div(rv),
            Rem => lv.checked_rem(rv),
            _ => return,
        };
        if let Some(res) = res {
            if res < lo || res > hi {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Strictness("S15"),
                        format!(
                            "注解域算术溢出：{lv} {} {rv} = {res} 超出 {dom} 域 [{lo}, {hi}]（interp BigInt 任意精度静默越域、rust 后端环绕/panic —— 跨后端漂移；显式扩域请用 as）",
                            op.as_str()
                        ),
                        span,
                    ),
                );
            }
        }
    }

    /// v0.2.53 S-14：二元运算类型检查（与 dhv-ts checkBinaryOpTypes 同口径）
    fn check_binary_op_types(
        &mut self,
        op: BinaryOp,
        lt: SymbolLitTy,
        rt: SymbolLitTy,
        span: Span,
    ) {
        use BinaryOp::*;
        use SymbolLitTy::*;
        let fail = |diags: &mut Diagnostics, note: &str| {
            diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S14"),
                    format!(
                        "二元运算类型不匹配：{} {} {}（{}；rustc 后端编译期拒绝，python/typescript 后端静默放行或产生垃圾值 —— 跨后端漂移）",
                        lit_ty_name(lt), op.as_str(), lit_ty_name(rt), note
                    ),
                    span,
                ),
            );
        };
        let numeric = |t: SymbolLitTy| matches!(t, Int | Float);
        match op {
            Add => {
                // str+str 拼接合法；其余要求同域数值
                if lt == Str && rt == Str {
                    return;
                }
                if (lt == Str) != (rt == Str) {
                    fail(
                        &mut self.diags,
                        "str 与数值相加：仅 str+str 拼接与数值加法合法",
                    );
                    return;
                }
                if !numeric(lt) || !numeric(rt) {
                    fail(&mut self.diags, "加法仅数值加法或 str+str 拼接");
                    return;
                }
                if (lt == Float) != (rt == Float) {
                    fail(
                        &mut self.diags,
                        "int 与 float 混算需显式 as 转换（S1 零隐式转换）",
                    );
                    return;
                }
            }
            Sub | Mul | Div | Rem => {
                if !numeric(lt) || !numeric(rt) {
                    fail(
                        &mut self.diags,
                        "算术运算符要求两侧数值（str 重复/拼接请用显式转换或 str 方法）",
                    );
                    return;
                }
                if (lt == Float) != (rt == Float) {
                    fail(
                        &mut self.diags,
                        "int 与 float 混算需显式 as 转换（S1 零隐式转换）",
                    );
                    return;
                }
            }
            Eq | Ne | Lt | Gt | Le | Ge => {
                if lt != rt {
                    fail(&mut self.diags, "比较运算两侧类型不同（数值×字符串等跨类比较在 rustc 拒绝，python/typescript 静默给出错误结果）");
                    return;
                }
            }
            And | Or => {
                if lt != Bool || rt != Bool {
                    fail(
                        &mut self.diags,
                        "逻辑运算符要求两侧 bool（js 后端静默真值化是语义漂移源）",
                    );
                    return;
                }
            }
            BitAnd | BitOr | BitXor | Shl | Shr => {
                // 位运算：仅整型域（与 rustc 一致；python 宽松但静态拦截漂移）
                if lt != Int || rt != Int {
                    fail(&mut self.diags, "位运算符要求两侧整型");
                    return;
                }
            }
        }
    }

    fn check_let(&mut self, l: &LetStmt) {
        if let Some(ty) = &l.ty {
            self.walk_type(ty);
        }
        if let Some(init) = &l.init {
            self.walk_expr(init);
        }
        // v0.2.53 S-13：整型域字面量校验（跨后端漂移拦截，与 dhv-ts 同规则）
        if let (Some(ty), Some(init)) = (&l.ty, &l.init) {
            self.check_int_literal_range(ty, init);
        }
        if let Some(els) = &l.else_block {
            self.walk_block_inner(els);
        }
        // 声明先于 lit_ty 记录（set_lit_ty 按名查符号表 —— 符号必须已注册；
        // 首版把 S-14 记录放在 declare_binding 之前 → 查无此名静默失效，
        // dhv-ts 报而 dhv 不报的双端不一致 —— conformance 对拍实录）
        let init_lit_ty = l.init.as_ref().and_then(|init| self.expr_lit_ty(init));
        if let PatternKind::Ident { name, .. } = &l.pattern.kind {
            self.declare_binding(name, l.mutable, SymbolKind::Let);
            // v0.2.67 S-19（#13）：内建值类型静态事实 —— 注解优先（契约语义，
            // 重赋值不清洗）；无注解则按初始化器推断（字面量/构造器/方法链，
            // std_ty_of_expr —— 覆盖 `let s = "hello"; s.substring(1, 2)` 类
            // 无注解复现）。追踪不到 → None 保守放行。
            let std_ty = l.ty.as_ref().and_then(std_ty_of_type);
            let (std_ty, annot) = match std_ty {
                Some(t) => (Some(t), true),
                None => (l.init.as_ref().and_then(|i| self.std_ty_of_expr(i)), false),
            };
            self.symbols.set_std_ty(&name.name, std_ty, annot);
            // v0.2.73 S-21：注解与初始化器的形符合性 + 绑定形事实（注解优先；
            // 无注解 / 注解不可判取初始化器的形 —— 后续作初始化器中转 / 字段接收者）
            if let (Some(ty), Some(init)) = (&l.ty, &l.init) {
                let what = format!("绑定 \"{}\"", name.name);
                self.check_conform(init, ty, &what);
            }
            {
                let from_ty = l.ty.as_ref().and_then(|t| self.shape_of_type(t));
                let init_shape = l.init.as_ref().and_then(|i| self.shape_of_expr(i));
                let ann_ty = l.ty.clone();
                self.symbols
                    .set_shape(&name.name, from_ty.or(init_shape), ann_ty);
            }
            // v0.2.53 S-14（v2）：let 声明的静态字面量类型记入符号表 ——
            // 后续 path 引用可判（变量中转场景）。
            // v0.2.54 S-14（v3）+ S-15：赋值更新已追踪（见 Assign 臂）；整型
            // 记录还带折叠值 lit_val 与域 dom（注解/后缀来源）。
            if let Some(t) = init_lit_ty {
                self.symbols.set_lit_ty(&name.name, t);
                if t == SymbolLitTy::Int {
                    if let Some(v) = l.init.as_ref().and_then(|init| self.expr_int_val(init)) {
                        self.symbols.set_lit_val(&name.name, v);
                    }
                    let d =
                        l.ty.as_ref()
                            .and_then(annotation_domain)
                            .or_else(|| l.init.as_ref().and_then(|init| self.int_domain_of(init)));
                    if let Some(d) = d {
                        self.symbols.set_dom(&name.name, d);
                    }
                }
            }
        } else {
            self.walk_pattern(&l.pattern, SymbolKind::Let);
        }
        // v0.2.73：模式位的结构解析（E-3 未知变体 / E-4 变体元数 / S-20 模式字段）
        self.check_pattern_shape(&l.pattern);
        // v0.2.73 E-4：元组模式与初始化器元数（右侧是元组字面量或形可知的元组值；
        // `..` 剩余位豁免 —— 在 pest 里是独立的 Rest 模式元素或记在 rest_at）
        if let (PatternKind::Tuple { elems, rest_at }, Some(init)) = (&l.pattern.kind, &l.init) {
            let (want, has_rest) = tuple_pattern_arity(elems, rest_at.is_some());
            if let Some(Shape::Tuple(items)) = self.shape_of_expr(init) {
                if !has_rest && items.len() != want {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Reference("4"),
                            format!("元组模式有 {want} 个元素，但右侧是 {} 元元组", items.len()),
                            l.span,
                        )
                        .note("元组模式的元素个数必须与右侧元组一致（剩余位用 `..`）"),
                    );
                }
            }
        }
        // v0.2.54 S-15（let 层）：注解域 + 可折叠算术 init → 结果域检查。
        // S-13 只判纯字面量；这里下沉到折叠算术（250 + 250 对 u8）——
        // 操作数无域时 binary 层查不到，注解域在 let 处才可见。
        if let (Some(ty), Some(init)) = (&l.ty, &l.init) {
            if let ExprKind::Binary { op, .. } = &init.kind {
                if matches!(
                    op,
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem
                ) {
                    if let Some(name) = annotation_domain(ty) {
                        if let Some((lo, hi)) = int_domain_limits(&name) {
                            if let Some(v) = self.expr_int_val(init) {
                                if v < lo || v > hi {
                                    self.diags.push(
                                        Diagnostic::error(
                                            DiagCode::Strictness("S15"),
                                            format!("注解域算术溢出：折叠结果 {v} 超出 {name} 域 [{lo}, {hi}]（interp BigInt 静默越域，rust 后端环绕/panic —— 跨后端漂移；显式扩域请用 as）"),
                                            init.span,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        // v0.2.56 S-18（#L-22）：native 值模型断层预警 ——
        // let 注解提及结构体/枚举族 + init 是 native 块 + 体无 $host.make
        // → 运行期必得 foreign 值（字段直通可用，clone/方法/模式派发失效，
        // Curator 实录运行期 panic）。与 dhv-ts checker 同口径（对拍锁定）。
        if let (Some(ty), Some(init)) = (&l.ty, &l.init) {
            if let ExprKind::Native(nb) = &init.kind {
                if !nb.code.contains("$host.make") {
                    if let Some(name) = self.type_mentions_struct_or_enum(ty) {
                        self.diags.push(
                            Diagnostic::warning(
                                DiagCode::Strictness("S18"),
                                format!(
                                    "native 块产物进入含结构体/枚举族 `{name}` 的注解绑定，但 native 返回的 plain object 不带运行时 __struct/__enum 标记（foreign 值：字段直通可用，.clone()/方法/模式派发失效，#L-22）。修复取向：native 体内用 $host.make(\"{name}\", {{...}}) 构造带标记的合法值，或收窄为 I/O 拍平协议（字符串进、HSL 侧重建）"
                                ),
                                l.span,
                            ),
                        );
                    }
                }
            }
        }
    }

    /// v0.2.56 S-18：类型提及结构体/枚举族名（穿泛型实参/引用/元组；返回首个命中）。
    /// 只判头段名（`Vec<Entity>` 看 `Vec` 与泛型实参 `Entity` 两层）。
    fn type_mentions_struct_or_enum(&self, ty: &Type) -> Option<String> {
        match &ty.kind {
            TypeKind::Path(pt) => {
                if let Some(head) = pt.path.segments.first() {
                    if self.structs.contains(&head.name) || self.enums.contains_key(&head.name) {
                        return Some(head.name.clone());
                    }
                }
                for arg in &pt.generic_args {
                    if let GenericArg::Type(inner) = arg {
                        if let Some(hit) = self.type_mentions_struct_or_enum(inner) {
                            return Some(hit);
                        }
                    }
                }
                None
            }
            TypeKind::Ref { inner, .. } | TypeKind::Slice(inner) | TypeKind::Paren(inner) => {
                self.type_mentions_struct_or_enum(inner)
            }
            TypeKind::Tuple(elems) => elems
                .iter()
                .find_map(|t| self.type_mentions_struct_or_enum(t)),
            TypeKind::Array { elem, .. } => self.type_mentions_struct_or_enum(elem),
            TypeKind::FnPtr { params, ret } => {
                for p in params {
                    if let Some(hit) = self.type_mentions_struct_or_enum(p) {
                        return Some(hit);
                    }
                }
                ret.as_ref()
                    .and_then(|r| self.type_mentions_struct_or_enum(r))
            }
            _ => None,
        }
    }

    fn walk_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let(l) => self.check_let(l),
            Stmt::Item(i) => self.check_item(i),
            Stmt::Expr { expr, .. } => self.walk_expr(expr),
            Stmt::Empty(_) => {}
        }
    }

    /// 进入块级作用域（含 S7 收尾报告）
    fn walk_block_inner(&mut self, b: &BlockExpr) {
        self.symbols.push_scope();
        for s in &b.stmts {
            self.walk_stmt(s);
        }
        if let Some(tail) = &b.tail {
            self.walk_expr(tail);
        }
        self.pop_scope_report();
    }

    fn walk_expr(&mut self, e: &Expr) {
        match &e.kind {
            // v0.2.54 S-16（L-10）：超 i128 容量字面量静态拒绝 —— 此前 parser
            // 静默归零（值损坏比溢出更糟），dhv-ts BigInt 精确而 dhv 归零的
            // 双端分歧实录。表达式位置的字面量一律拒绝（与 dhv-ts 同口径）。
            // S-13（v2）：后缀字面量域检查（300u8 —— 注解路径已有，后缀漏拦）。
            ExprKind::Literal(l) => {
                if let LiteralKind::Int {
                    value,
                    suffix,
                    overflow,
                } = &l.kind
                {
                    if *overflow {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Strictness("S16"),
                                format!(
                                    "整数字面量超出 i128 静态容量：{}（parse 静默归零为 0 —— 值损坏；dhv-ts BigInt 精确解析、rust 后端 i128 无域 —— 静态域分析以 i128 为容量上界，源字面量必须可精确表示）",
                                    l.raw
                                ),
                                e.span,
                            ),
                        );
                    } else if let Some(s) = suffix {
                        if let Some(dom) = int_suffix_domain(*s) {
                            if let Some((lo, hi)) = int_domain_limits(dom) {
                                if *value < lo || *value > hi {
                                    self.diags.push(
                                        Diagnostic::error(
                                            DiagCode::Strictness("S13"),
                                            format!("整数字面量 {value} 超出后缀 {dom} 域 [{lo}, {hi}]（rustc 后端将拒绝编译，python/js 后端静默放行 —— 跨后端漂移；显式截断请用 as）"),
                                            e.span,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ExprKind::Macro { args, .. } => {
                // 实参 token 树里的标识符按名使用（println!("...", n) 的 n 等），防 S7 误报
                self.mark_macro_arg_idents(args);
                // v0.2.73：宏实参按表达式列表入检查
                self.walk_macro_args(args);
            }
            ExprKind::Native(nb) => {
                // N1（v0.1 范围）：native 块按原文引用外层符号（变量捕获语义）。
                // 词法扫描其中的标识符并标记使用，避免 S7 对捕获变量误报；
                // 完整的"已声明 + 类型可平凡传递 + #[allow]"校验在 P3+ 接入类型推导。
                // N1: native 块语言标识校验
                if crate::langs::resolve(&nb.lang.name).is_none() {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::NativeSafety("1"),
                            format!(
                                "native 语言 `{}` 未注册（已注册语言见 dhv targets）",
                                nb.lang.name
                            ),
                            nb.span,
                        )
                        .note("native 块语言标识必须是已注册后端 id 或 host（harness 宿主语言）"),
                    );
                }
                // N6（#23 / v0.2.71）：native typescript/javascript 体内空分组 "()"
                // —— 不是合法 JS 表达式（HSL 习语 Ok(()) / Err(()) / Some(()) 的
                // 单元载荷写法）。dhv-ts run 期 new Function 构造抛 SyntaxError 裸
                // 穿透的实录（check 全过 / run 崩溃）。与 dhv-ts checker 的 N-6
                // 词法扫描对齐：剥字符串/注释后按三类非法位置判定（箭头函数
                // `() =>` 白名单排除）。python 体内 Ok(()) 是合法 Python（空元组），
                // 不扫描。双端一致性：诊断码集合对拍（conformance §7）依赖两端
                // 对同一语料出同一码。
                if nb.lang.name == "typescript" || nb.lang.name == "javascript" {
                    let stripped = strip_js_strings_and_comments(&nb.code);
                    if n6_empty_group_hit(&stripped).is_some() {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::NativeSafety("6"),
                                "native typescript 体内出现空分组 \"()\" —— 这不是合法 JS 表达式（HSL 单元值的习惯写法）。改用 null / void 0 / $host.make(\"Result::Ok\", [null])；Ok/Err/Some/None 垫片已在 dhv-ts 运行期注入（v0.2.71）"
                                    .to_string(),
                                nb.span,
                            )
                            .note("issue #23：check 期显式拒绝（诚实边界），避免 check 全过 / run 崩溃"),
                        );
                    }
                }
                for word in nb.code.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    if word.is_empty() {
                        continue;
                    }
                    let _ = self.symbols.lookup(word);
                    self.mark_import_used(word);
                }
            }
            ExprKind::Path(p) => {
                self.mark_path_used(p);
                // v0.2.73 E-3：枚举命名空间引用存在性（`Color::Purple` / 裸类型名作值）
                self.check_path_variant(p, e.span);
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                self.walk_expr(lhs);
                self.walk_expr(rhs);
                // v0.2.53 S-14：二元运算保守静态类型检查（与 dhv-ts 同口径；
                // 三后端真机对拍实证 L-8：str*int 在 rustc 拒绝 / python abcabcabc /
                // ts NaN 静默垃圾值 —— interp 运行期拒绝，静态提前拦）
                let lt = self.expr_lit_ty(lhs);
                let rt = self.expr_lit_ty(rhs);
                if let (Some(lt), Some(rt)) = (lt, rt) {
                    self.check_binary_op_types(*op, lt, rt, e.span);
                }
                // v0.2.54 S-15：两侧 int 且静态可折叠 → 注解域溢出/除零检查
                if matches!((lt, rt), (Some(SymbolLitTy::Int), Some(SymbolLitTy::Int)))
                    && matches!(
                        op,
                        BinaryOp::Add
                            | BinaryOp::Sub
                            | BinaryOp::Mul
                            | BinaryOp::Div
                            | BinaryOp::Rem
                    )
                {
                    self.check_domain_arith(*op, lhs, rhs, e.span);
                }
            }
            ExprKind::Unary { operand, .. } => self.walk_expr(operand),
            ExprKind::Call { callee, args } => {
                self.walk_expr(callee);
                for a in args {
                    self.walk_expr(a);
                }
                // v0.2.73 E-4 / S-21：实参个数与实参形
                //（顶层函数：签名已知的 fn；局部同名绑定不是该函数 → 不判。
                //  元组变体构造 Enum::Variant(...)：元数与按位形）
                if let ExprKind::Path(p) = &callee.kind {
                    if !p.leading_colon && p.segments.len() == 1 {
                        let name = &p.segments[0].name;
                        let whitelisted = matches!(name.as_str(), "Ok" | "Err" | "Some" | "None");
                        if !whitelisted && self.symbols.peek(name).is_none() {
                            if let Some(sig) = self.fn_sigs.get(name).cloned() {
                                let want = sig.params.len();
                                if args.len() != want {
                                    self.diags.push(
                                        Diagnostic::error(
                                            DiagCode::Reference("4"),
                                            format!("函数 \"{name}\" 需要 {want} 个实参，这里给了 {}", args.len()),
                                            e.span,
                                        )
                                        .note(format!("查看 `{name}` 的参数列表；多出的实参在解释器里会被静默丢弃")),
                                    );
                                } else {
                                    for (i, (a, (pt, pname))) in
                                        args.iter().zip(sig.params.iter()).enumerate()
                                    {
                                        let what = format!(
                                            "\"{name}\" 的实参 {}（形参 \"{pname}\"）",
                                            i + 1
                                        );
                                        self.check_conform(a, pt, &what);
                                    }
                                }
                            }
                        }
                    } else if !p.leading_colon && p.segments.len() == 2 {
                        let a = &p.segments[0].name;
                        let b = &p.segments[1].name;
                        if let Some(orig) = self.enum_orig(a) {
                            match self.variant_shape(&orig, b) {
                                Some(VariantShape::Tuple(ts)) => {
                                    if args.len() != ts.len() {
                                        self.diags.push(
                                            Diagnostic::error(
                                                DiagCode::Reference("4"),
                                                format!(
                                                    "变体 \"{a}::{b}\" 是 {} 元元组变体，这里给了 {} 个实参",
                                                    ts.len(),
                                                    args.len()
                                                ),
                                                e.span,
                                            ),
                                        );
                                    } else {
                                        for (i, (arg, tt)) in args.iter().zip(ts.iter()).enumerate()
                                        {
                                            let what = format!("\"{a}::{b}\" 的实参 {}", i + 1);
                                            self.check_conform(arg, tt, &what);
                                        }
                                    }
                                }
                                Some(_) => {
                                    if !args.is_empty() {
                                        self.diags.push(Diagnostic::error(
                                            DiagCode::Reference("4"),
                                            format!("\"{a}::{b}\" 不是元组变体，不接受位置实参"),
                                            e.span,
                                        ));
                                    }
                                }
                                None => {}
                            }
                        }
                    }
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                // S2: 裸 .unwrap() —— 非空默认铁律下的逃生口滥用
                if method.name == "unwrap" {
                    self.diags.push(
                        Diagnostic::warning(
                            DiagCode::Strictness("S2"),
                            "裸 `.unwrap()` 在生产 harness 中被禁止（S2 非空默认）".to_string(),
                            method.span,
                        )
                        .note("请使用 `unwrap_or*` / `match` / `?` 显式处理 None 情形"),
                    );
                }
                self.walk_expr(receiver);
                for a in args {
                    self.walk_expr(a);
                }
                // v0.2.67 S-19（#13）：内建值类型方法面白名单 —— 接收者静态类型
                // 可判（注解/字面量/构造器/链式返回类型，std_ty_of_expr）且方法名
                // 不在运行期方法面（dhv-ts builtinMethodFor 的镜像表），也不在
                // 用户 impl 豁免面（Option/Result 枚举值运行期经 impls 派发）→
                // check 期 error。此前双端对未知方法放行（issue #13：substring/
                // as_bytes 等 check 0 error 通过、run 才报「String 没有方法」）。
                // 保守边界：native/foreign 值、动态函数返回值等不判（零假阳性优先）。
                let recv_ty = self.std_ty_of_expr(receiver);
                if let Some(ty) = recv_ty {
                    let literal_len = match &receiver.kind {
                        // 字面量接收者的 UTF-16 长度（运行期 char 回退面按 ≤1 判定）
                        ExprKind::Literal(l) => match &l.kind {
                            LiteralKind::Str { value, .. } => Some(value.encode_utf16().count()),
                            LiteralKind::Char(_) => Some(1),
                            _ => None,
                        },
                        _ => None,
                    };
                    if !std_method_on_surface(ty, &method.name, literal_len)
                        && !self.impl_provides(ty, &method.name)
                    {
                        self.diags.push(
                            Diagnostic::error(
                                DiagCode::Strictness("S19"),
                                format!(
                                    "接收者类型为 {}，但运行期方法面 {} 没有 \"{}\" —— run 将报「{} 没有方法 \"{}\"」（#13 check/run 对齐：S-19 自 v0.2.67 起为 error；正牌 API 见 BNF 附录 A / builtins.ts）",
                                    ty.name(), ty.surface_name(), method.name, ty.name(), method.name
                                ),
                                method.span,
                            )
                            .note("方法面以 dhv-ts builtins.ts（BNF 附录 A 参考）为准 —— 拼写错误请改用正牌方法；自定义 impl 只对 Option/Result 枚举值生效"),
                        );
                    }
                }
            }
            ExprKind::Field { base, field } => {
                self.walk_expr(base);
                // v0.2.73 E-3：已知结构体上的未知字段 —— 接收者静态形可判为
                // Struct(Name) 且 Name 的字段表里没有该名字（元组下标 .0 不判）
                if let FieldIndex::Named(id) = field {
                    if let Some(Shape::Struct(sname)) = self.shape_of_expr(base) {
                        if let Some(def) = self.struct_fields.get(&sname) {
                            if !def.iter().any(|(n, _)| n == &id.name) {
                                let known: Vec<String> =
                                    def.iter().map(|(n, _)| n.clone()).collect();
                                self.diags.push(Diagnostic::error(
                                    DiagCode::Reference("3"),
                                    format!(
                                        "结构体 {sname} 没有字段 \"{}\"（已知字段：{}）",
                                        id.name,
                                        join_plain(&known)
                                    ),
                                    id.span,
                                ));
                            }
                        }
                    }
                }
            }
            ExprKind::Index { base, index } => {
                self.walk_expr(base);
                self.walk_expr(index);
            }
            ExprKind::Range(range) => {
                if let Some(lo) = &range.lo {
                    self.walk_expr(lo);
                }
                if let Some(hi) = &range.hi {
                    self.walk_expr(hi);
                }
            }
            ExprKind::Slice { base, range } => {
                self.walk_expr(base);
                if let Some(lo) = &range.lo {
                    self.walk_expr(lo);
                }
                if let Some(hi) = &range.hi {
                    self.walk_expr(hi);
                }
            }
            // v0.2.73 S5：`?` 作用于字面量（必然不是 Result/Option）→ check 期报错。
            // 此前两端都留到运行期（`let x = 42?;` 能过 check）。
            ExprKind::Try(inner) => {
                if let ExprKind::Literal(lit) = &inner.kind {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Strictness("S5"),
                            format!(
                                "\"?\" 只能用于 Result/Option（S5），得到字面量 `{}`",
                                lit.raw
                            ),
                            inner.span,
                        )
                        .note("`?` 是错误传播：操作数必须是可失败的 Result/Option；字面量永远成功"),
                    );
                }
                self.walk_expr(inner);
            }
            ExprKind::Await(inner) => self.walk_expr(inner),
            ExprKind::Cast { expr, ty } => {
                self.walk_expr(expr);
                self.walk_type(ty);
            }
            ExprKind::Assign { lhs, rhs } | ExprKind::CompoundAssign { lhs, rhs, .. } => {
                self.check_assign_target(lhs); // S4
                self.walk_expr(lhs);
                self.walk_expr(rhs);
                // v0.2.54 S-14（v3）：重赋值更新字面量事实 —— 消除「先 int 后 str
                // 重赋值」中转的假阴性（e04 实录：let mut x = 1; x = "s"; x * 2
                // 静态漏拦）。字面量赋值 → 记新事实；非字面量 → 清除（保守放行）。
                // 复合赋值 → 折叠更新 + 域检查（与 dhv-ts 同口径）。
                if let ExprKind::Path(p) = &lhs.kind {
                    if p.segments.len() == 1 && !p.leading_colon {
                        let name = &p.segments[0].name;
                        let is_plain = matches!(&e.kind, ExprKind::Assign { .. });
                        if is_plain {
                            // v0.2.73 S-21：注解绑定的重赋值 —— 注解是契约，违约值在
                            // check 期拦截（此前「违约重赋值超出静态检查边界」双端放行）；
                            // 无注解绑定的形随 RHS 更新（不可判 → 清除）
                            match self.symbols.peek_ann_ty(name).cloned() {
                                Some(ann) => {
                                    let what = format!("绑定 \"{name}\"");
                                    self.check_conform(rhs, &ann, &what);
                                }
                                None => {
                                    let ns = self.shape_of_expr(rhs);
                                    self.symbols.update_inferred_shape(name, ns);
                                }
                            }
                            let t = self.expr_lit_ty(rhs);
                            let v = self.expr_int_val(rhs);
                            let dom = if t == Some(SymbolLitTy::Int) {
                                self.int_domain_of(rhs)
                                    .or_else(|| self.symbols.peek_dom(name))
                            } else {
                                None
                            };
                            // v0.2.54 S-15：赋值域检查（let mut x: u8 = 0; x = 300
                            // —— S-13 只判 let 声明，赋值路径此前漏拦）
                            if let (Some(v), Some(dom)) = (v, dom.as_deref()) {
                                if let Some((lo, hi)) = int_domain_limits(dom) {
                                    if v < lo || v > hi {
                                        self.diags.push(
                                            Diagnostic::error(
                                                DiagCode::Strictness("S15"),
                                                format!("赋值域越界：{v} 超出 {dom} 域 [{lo}, {hi}]（interp BigInt 静默越域，rust 后端字面量编译期拒绝 —— 跨后端漂移；显式截断请用 as）"),
                                                e.span,
                                            ),
                                        );
                                    }
                                }
                            }
                            self.symbols.set_lit_facts(name, t, v, dom);
                            // v0.2.67 S-19（#13）：推断来源的 std_ty 随 RHS 更新
                            //（可判 → 记新类型；不可判 → 清除，防「先 Vec 后
                            // String」的陈旧事实假阳性）；注解来源不清洗（注解
                            // 是契约 —— 违约重赋值本身已超出静态检查边界）。
                            let new_std_ty = self.std_ty_of_expr(rhs);
                            self.symbols.update_inferred_std_ty(name, new_std_ty);
                        } else {
                            // 复合赋值（a += n）：折叠更新 lit_val；域检查
                            let bin_op = match &e.kind {
                                ExprKind::CompoundAssign { op, .. } => *op,
                                _ => BinaryOp::Add,
                            };
                            let base = self.symbols.peek_lit_val(name);
                            let rv = self.expr_int_val(rhs);
                            if let (Some(base), Some(rv)) = (base, rv) {
                                let res: Option<i128> = match bin_op {
                                    BinaryOp::Add => base.checked_add(rv),
                                    BinaryOp::Sub => base.checked_sub(rv),
                                    BinaryOp::Mul => base.checked_mul(rv),
                                    BinaryOp::Div => {
                                        if rv == 0 {
                                            self.diags.push(
                                                Diagnostic::error(
                                                    DiagCode::Strictness("S15"),
                                                    format!("静态可证除零：{base} {}= 0（interp 运行期 HRuntimeError，rustc 后端编译期拒绝；js 静默 NaN）", bin_op.as_str()),
                                                    e.span,
                                                ),
                                            );
                                            None
                                        } else {
                                            base.checked_div(rv)
                                        }
                                    }
                                    BinaryOp::Rem => {
                                        if rv == 0 {
                                            self.diags.push(
                                                Diagnostic::error(
                                                    DiagCode::Strictness("S15"),
                                                    format!("静态可证除零：{base} {}= 0（interp 运行期 HRuntimeError，rustc 后端编译期拒绝；js 静默 NaN）", bin_op.as_str()),
                                                    e.span,
                                                ),
                                            );
                                            None
                                        } else {
                                            base.checked_rem(rv)
                                        }
                                    }
                                    _ => None,
                                };
                                if let Some(res) = res {
                                    self.symbols.set_lit_val(name, res);
                                    if let Some(dom) = self.symbols.peek_dom(name) {
                                        if let Some((lo, hi)) = int_domain_limits(&dom) {
                                            if res < lo || res > hi {
                                                self.diags.push(
                                                    Diagnostic::error(
                                                        DiagCode::Strictness("S15"),
                                                        format!("注解域算术溢出：{base} {}= {rv} = {res} 超出 {dom} 域 [{lo}, {hi}]（interp BigInt 静默越域，rust 后端环绕/panic —— 跨后端漂移）", bin_op.as_str()),
                                                        e.span,
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                }
                            } else {
                                // 动态值复合赋值 → 折叠值事实失效保守清除（类型/域事实保留）
                                let t = self.symbols.peek_lit_ty(name);
                                let dom = self.symbols.peek_dom(name);
                                self.symbols.set_lit_facts(name, t, None, dom);
                            }
                        }
                    }
                }
            }
            ExprKind::Closure {
                params, ret, body, ..
            } => {
                self.symbols.push_scope();
                for p in params {
                    self.walk_type(&p.ty); // S7: 类型注解中的导入使用标记
                    if let ParamKind::Pattern(pat) = &p.kind {
                        // v0.2.73：闭包参数模式的结构解析 + 注解的形
                        self.check_pattern_shape(pat);
                        self.walk_pattern(pat, SymbolKind::Param);
                        // v0.2.67 S-19（#13）：闭包参数注解 std_ty（|s: String| s.as_bytes()）
                        self.set_param_std_ty(&p.ty, pat);
                        self.set_param_shape(&p.ty, pat);
                    }
                }
                if let Some(r) = ret {
                    self.walk_type(r);
                }
                // v0.2.73 S-21 / E-5：闭包是返回类型与循环深度的边界 —— 无返回注解的
                // 闭包体内不检查 return 形（闭包自身返回类型由推导决定）
                let saved = self.save_body_ctx();
                self.cur_ret = ret.clone();
                self.loop_depth = 0;
                self.loop_labels.clear();
                self.walk_expr(body);
                self.restore_body_ctx(saved);
                self.pop_scope_report();
            }
            ExprKind::If { cond, then, else_ } => {
                self.check_bool_cond(cond, "if"); // S1
                self.walk_expr(cond);
                self.walk_block_inner(then);
                if let Some(el) = else_ {
                    self.walk_expr(el);
                }
            }
            ExprKind::IfLet {
                pattern,
                expr,
                then,
                else_,
            } => {
                self.walk_expr(expr);
                self.symbols.push_scope();
                // v0.2.73：模式位的结构解析
                self.check_pattern_shape(pattern);
                self.walk_pattern(pattern, SymbolKind::Let);
                for s in &then.stmts {
                    self.walk_stmt(s);
                }
                if let Some(tail) = &then.tail {
                    self.walk_expr(tail);
                }
                self.pop_scope_report();
                if let Some(el) = else_ {
                    self.walk_expr(el);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.walk_expr(scrutinee);
                self.check_match_exhaustive(arms); // S6
                for arm in arms {
                    self.symbols.push_scope();
                    // v0.2.73：模式位的结构解析（未知变体 / 变体元数 / 模式字段）
                    self.check_pattern_shape(&arm.pattern);
                    self.walk_pattern(&arm.pattern, SymbolKind::Let);
                    if let Some(g) = &arm.guard {
                        self.walk_expr(g);
                    }
                    self.walk_expr(&arm.body);
                    self.pop_scope_report();
                }
            }
            ExprKind::Loop { label, body, .. } => {
                // 注意：S6 的 in_agent_loop 仅由 graph 体内的 loop（check_graph）置位，
                // 与 dhv-ts 的 inAgentLoop 语义一致 —— 普通 fn 体内的 loop 不触发 S6。
                // v0.2.73 E-5：循环深度 +1（体内 break/continue 合法）
                self.loop_depth += 1;
                if let Some(l) = label {
                    self.loop_labels.push(l.name.clone());
                }
                self.walk_block_inner(body);
                if label.is_some() {
                    self.loop_labels.pop();
                }
                self.loop_depth -= 1;
            }
            ExprKind::While {
                label, cond, body, ..
            } => {
                self.check_bool_cond(cond, "while"); // S1
                self.walk_expr(cond);
                self.loop_depth += 1;
                if let Some(l) = label {
                    self.loop_labels.push(l.name.clone());
                }
                self.walk_block_inner(body);
                if label.is_some() {
                    self.loop_labels.pop();
                }
                self.loop_depth -= 1;
            }
            ExprKind::WhileLet {
                label,
                pattern,
                expr,
                body,
                ..
            } => {
                self.walk_expr(expr);
                self.symbols.push_scope();
                self.check_pattern_shape(pattern);
                self.walk_pattern(pattern, SymbolKind::Let);
                self.loop_depth += 1;
                if let Some(l) = label {
                    self.loop_labels.push(l.name.clone());
                }
                for s in &body.stmts {
                    self.walk_stmt(s);
                }
                if let Some(tail) = &body.tail {
                    self.walk_expr(tail);
                }
                self.loop_depth -= 1;
                if label.is_some() {
                    self.loop_labels.pop();
                }
                self.pop_scope_report();
            }
            ExprKind::For {
                label,
                pattern,
                iter,
                body,
                ..
            } => {
                self.walk_expr(iter);
                self.symbols.push_scope();
                self.check_pattern_shape(pattern);
                self.walk_pattern(pattern, SymbolKind::Let);
                self.loop_depth += 1;
                if let Some(l) = label {
                    self.loop_labels.push(l.name.clone());
                }
                for s in &body.stmts {
                    self.walk_stmt(s);
                }
                if let Some(tail) = &body.tail {
                    self.walk_expr(tail);
                }
                self.loop_depth -= 1;
                if label.is_some() {
                    self.loop_labels.pop();
                }
                self.pop_scope_report();
            }
            ExprKind::Block(b) => self.walk_block_inner(b),
            ExprKind::AsyncBlock { body, .. } => {
                // v0.2.73 E-5：async 块与闭包同权 —— 循环深度不跨越
                let saved = self.save_body_ctx();
                self.loop_depth = 0;
                self.loop_labels.clear();
                self.walk_block_inner(body);
                self.restore_body_ctx(saved);
            }
            ExprKind::Break { label, value } => {
                if let Some(v) = value {
                    self.walk_expr(v);
                }
                // v0.2.73 E-5：不在任何循环内（或标签不指向可见循环）
                self.check_loop_jump(label.as_ref(), "break", e.span);
            }
            ExprKind::Continue { label } => {
                self.check_loop_jump(label.as_ref(), "continue", e.span);
            }
            ExprKind::Return(v) => {
                if let Some(v) = v {
                    self.walk_expr(v);
                    // v0.2.73 S-21：return 值与所在函数体返回注解的符合性
                    if let Some(ret) = self.cur_ret.clone() {
                        self.check_conform(v, &ret, "返回值");
                    }
                } else if let Some(ret) = self.cur_ret.clone() {
                    // 不带值的 return 与非单元返回注解不符
                    if let Some(rs) = self.shape_of_type(&ret) {
                        if !matches!(rs, Shape::Unit) {
                            let shown = type_display(&ret);
                            self.diags.push(Diagnostic::error(
                                DiagCode::Strictness("S21"),
                                format!("函数声明返回 {shown}，但这里的 return 不带值"),
                                e.span,
                            ));
                        }
                    }
                }
            }
            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                for el in elems {
                    self.walk_expr(el);
                }
            }
            ExprKind::ArrayRepeat { elem, count } => {
                self.walk_expr(elem);
                self.walk_expr(count);
            }
            ExprKind::Struct {
                path,
                fields,
                spread,
            } => {
                self.mark_path_used(path);
                let mut given: Vec<(String, Span)> = Vec::new();
                for f in fields {
                    match (&f.name, &f.value) {
                        (FieldIndex::Named(id), Some(v)) => {
                            self.walk_expr(v);
                            given.push((id.name.clone(), f.span));
                        }
                        // 简写字段 `Report { verdict, .. }`：字段名即对外层绑定的使用
                        // （对齐 dhv-ts：shorthand 字段 markUsed）
                        (FieldIndex::Named(id), None) => {
                            let _ = self.symbols.lookup(&id.name);
                            self.mark_import_used(&id.name);
                            given.push((id.name.clone(), f.span));
                        }
                        (FieldIndex::Index(..), value) => {
                            if let Some(v) = value {
                                self.walk_expr(v);
                            }
                        }
                    }
                }
                if let Some(sp) = spread {
                    self.walk_expr(sp);
                }
                // v0.2.73 S-20（dhv-ts v0.2.60 的移植）：字面量字段校验 —— 重复 /
                // 未知 / 缺失（..base 可动态补齐，缺字段检查跳过）。实测：构造不
                // 存在字段 dhv(Rust) check 通过、run 静默收下，双端分歧。
                for i in 1..given.len() {
                    let (n, sp) = &given[i];
                    if given[..i].iter().any(|(pn, _)| pn == n) {
                        self.diags.push(Diagnostic::error(
                            DiagCode::Strictness("S20"),
                            format!("结构体字面量字段 \"{n}\" 重复"),
                            *sp,
                        ));
                    }
                }
                let has_base = spread.is_some();
                if !path.leading_colon {
                    let names: Vec<String> = given.iter().map(|(n, _)| n.clone()).collect();
                    match path.segments.len() {
                        1 => {
                            let sname = &path.segments[0].name;
                            if let Some(def) = self.struct_fields.get(sname).cloned() {
                                self.check_literal_fields(
                                    &format!("结构体 {sname}"),
                                    &format!("结构体字面量 {sname}"),
                                    &names,
                                    &def,
                                    has_base,
                                    e.span,
                                );
                                // v0.2.73 S-21：字段值与字段声明的类型符合性
                                for f in fields {
                                    let (FieldIndex::Named(id), Some(v)) = (&f.name, &f.value)
                                    else {
                                        continue;
                                    };
                                    if let Some((_, ft)) = def.iter().find(|(dn, _)| dn == &id.name)
                                    {
                                        let what = format!("结构体 {sname} 的字段 \"{}\"", id.name);
                                        self.check_conform(v, ft, &what);
                                    }
                                }
                            }
                        }
                        2 => {
                            let a = &path.segments[0].name;
                            let b = &path.segments[1].name;
                            if let Some(orig) = self.enum_orig(a) {
                                if let Some(VariantShape::Named(vfields)) =
                                    self.variant_shape(&orig, b)
                                {
                                    self.check_literal_fields(
                                        &format!("变体 {a}::{b}"),
                                        &format!("变体字面量 {a}::{b}"),
                                        &names,
                                        &vfields,
                                        has_base,
                                        e.span,
                                    );
                                    for f in fields {
                                        let (FieldIndex::Named(id), Some(v)) = (&f.name, &f.value)
                                        else {
                                            continue;
                                        };
                                        if let Some((_, ft)) =
                                            vfields.iter().find(|(dn, _)| dn == &id.name)
                                        {
                                            let what =
                                                format!("变体 {a}::{b} 的字段 \"{}\"", id.name);
                                            self.check_conform(v, ft, &what);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // v0.2.73：S-20 / E-3 / E-4 / E-5 结构解析（与 dhv-ts checker.ts 同口径）
    // ------------------------------------------------------------------

    /// E-5：break / continue 必须在循环内（无标签：任意外层循环；有标签：指向可见的
    /// 带标签循环）。闭包 / async 块进出时循环深度清零（loop_labels 同步）。
    fn check_loop_jump(&mut self, label: Option<&Ident>, kw: &str, span: Span) {
        let ok = match label {
            Some(l) => self.loop_labels.iter().any(|x| x == &l.name),
            None => self.loop_depth > 0,
        };
        if !ok {
            let msg = match label {
                Some(l) => format!("{kw} 标签 '{}{}' 不指向任何外层循环", '\'', l.name),
                None => format!("{kw} 不在循环内（loop / while / for 之外，或隔了闭包边界）"),
            };
            self.diags
                .push(Diagnostic::error(DiagCode::Reference("5"), msg, span).note(
                "break / continue 只能出现在 loop / while / for 体内；闭包体内的写法需改用 return",
            ));
        }
    }

    /// E-3：枚举命名空间引用存在性 —— `Color::Purple`（未知变体）、裸类型名 `Color`
    /// 作值。只在首段是已注册枚举（或其 import 别名）时判；impl 提供的关联函数
    ///（impl_methods）不算变体，豁免。
    fn check_path_variant(&mut self, p: &Path, span: Span) {
        if p.leading_colon {
            return;
        }
        match p.segments.len() {
            2 => {
                let a = &p.segments[0].name;
                if let Some(orig) = self.enum_orig(a) {
                    let v = &p.segments[1].name;
                    let known = self
                        .enums
                        .get(&orig)
                        .map(|vs| vs.iter().any(|x| x == v))
                        .unwrap_or(false);
                    if !known && !self.impl_assoc_exists(&orig, v) {
                        let all = self.enums.get(&orig).cloned().unwrap_or_default();
                        self.diags.push(Diagnostic::error(
                            DiagCode::Reference("3"),
                            format!(
                                "枚举 {a} 没有变体 \"{v}\"（已有变体：{}）",
                                join_plain(&all)
                            ),
                            span,
                        ));
                    }
                }
            }
            1 => {
                let n = &p.segments[0].name;
                let is_enum = self.enums.contains_key(n.as_str())
                    || self.enum_aliases.contains_key(n.as_str());
                if is_enum && self.symbols.peek(n).is_none() {
                    self.diags.push(Diagnostic::error(
                        DiagCode::Reference("3"),
                        format!("\"{n}\" 是枚举类型名，不能作为值使用（构造值请写 {n}::变体）"),
                        span,
                    ));
                }
            }
            _ => {}
        }
    }

    /// S-20：结构体 / 变体命名字段字面量的未知 / 缺失字段（..base 可动态补齐，
    /// 缺字段检查跳过）。owner = "结构体 Point" / "变体 E::V"；lit = "结构体字面量
    /// Point" / "变体字面量 E::V"（与 dhv-ts 文案同构）。
    fn check_literal_fields(
        &mut self,
        owner: &str,
        lit: &str,
        given: &[String],
        def: &[(String, Type)],
        has_base: bool,
        span: Span,
    ) {
        let known: Vec<String> = def.iter().map(|(n, _)| n.clone()).collect();
        for n in given {
            if !known.contains(n) {
                self.diags.push(Diagnostic::error(
                    DiagCode::Strictness("S20"),
                    format!(
                        "{owner} 没有字段 \"{n}\"（已知字段：{}）",
                        join_plain(&known)
                    ),
                    span,
                ));
            }
        }
        if !has_base {
            let missing: Vec<String> = known
                .iter()
                .filter(|k| !given.contains(*k))
                .cloned()
                .collect();
            if !missing.is_empty() {
                self.diags.push(Diagnostic::error(
                    DiagCode::Strictness("S20"),
                    format!("{lit} 缺少字段 {}", join_quoted(&missing)),
                    span,
                ));
            }
        }
    }

    /// S-20（模式位）/ E-3 / E-4：结构体模式 `Point { x, z }` / `Enum::V { f }` ——
    /// 变体存在性、变体形态、字段重复 / 未知（缺字段在模式里是合法的部分匹配，不判）。
    fn check_struct_pattern(&mut self, path: &Path, fields: &[StructPatternField], span: Span) {
        if path.leading_colon {
            return;
        }
        let given: Vec<String> = fields.iter().map(|f| f.name.name.clone()).collect();
        match path.segments.len() {
            1 => {
                let known: Vec<String> = self
                    .struct_fields
                    .get(&path.segments[0].name)
                    .map(|def| def.iter().map(|(n, _)| n.clone()).collect())
                    .unwrap_or_default();
                if !known.is_empty() || self.structs.contains(&path.segments[0].name) {
                    self.check_pattern_fields(
                        &format!("结构体模式 {}", path.segments[0].name),
                        "结构体",
                        &path.segments[0].name,
                        &given,
                        &known,
                        span,
                    );
                }
            }
            2 => {
                let a = &path.segments[0].name;
                let b = &path.segments[1].name;
                let Some(orig) = self.enum_orig(a) else {
                    return;
                };
                match self.variant_shape(&orig, b) {
                    None => {
                        if !self.impl_assoc_exists(&orig, b) {
                            let all = self.enums.get(&orig).cloned().unwrap_or_default();
                            self.diags.push(Diagnostic::error(
                                DiagCode::Reference("3"),
                                format!(
                                    "枚举 {a} 没有变体 \"{b}\"（已有变体：{}）",
                                    join_plain(&all)
                                ),
                                span,
                            ));
                        }
                    }
                    Some(VariantShape::Tuple(_)) => {
                        self.diags.push(Diagnostic::error(
                            DiagCode::Reference("4"),
                            format!("\"{a}::{b}\" 不是命名字段变体，不能用 {{ 字段 }} 模式解构"),
                            span,
                        ));
                    }
                    Some(VariantShape::Named(vfields)) => {
                        let known: Vec<String> = vfields.iter().map(|(n, _)| n.clone()).collect();
                        self.check_pattern_fields(
                            &format!("变体模式 {a}::{b}"),
                            "变体",
                            &format!("{a}::{b}"),
                            &given,
                            &known,
                            span,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// S-20（模式位）：字段重复 / 未知字段。kind = "结构体模式" / "变体模式"；
    /// noun = "结构体" / "变体"；owner = 类型 / 变体的显示名。
    fn check_pattern_fields(
        &mut self,
        kind: &str,
        noun: &str,
        owner: &str,
        given: &[String],
        known: &[String],
        span: Span,
    ) {
        let mut seen: HashSet<&str> = HashSet::new();
        for n in given {
            if !seen.insert(n.as_str()) {
                self.diags.push(Diagnostic::error(
                    DiagCode::Strictness("S20"),
                    format!("{kind} {owner} 的字段 \"{n}\" 重复"),
                    span,
                ));
            }
            if !known.contains(n) {
                self.diags.push(Diagnostic::error(
                    DiagCode::Strictness("S20"),
                    format!(
                        "{noun} {owner} 没有字段 \"{n}\"（已知字段：{}）",
                        join_plain(known)
                    ),
                    span,
                ));
            }
        }
    }

    /// E-4：元组结构 / 变体位置模式的元数 `Shape::Rect(a, b, c)`（rest 位 `..` 豁免）
    fn check_tuple_struct_pattern(
        &mut self,
        path: &Path,
        arity: usize,
        has_rest: bool,
        span: Span,
    ) {
        if path.leading_colon || path.segments.len() != 2 {
            return;
        }
        let a = &path.segments[0].name;
        let b = &path.segments[1].name;
        let Some(orig) = self.enum_orig(a) else {
            return;
        };
        match self.variant_shape(&orig, b) {
            None => {
                if !self.impl_assoc_exists(&orig, b) {
                    let all = self.enums.get(&orig).cloned().unwrap_or_default();
                    self.diags.push(Diagnostic::error(
                        DiagCode::Reference("3"),
                        format!(
                            "枚举 {a} 没有变体 \"{b}\"（已有变体：{}）",
                            join_plain(&all)
                        ),
                        span,
                    ));
                }
            }
            Some(VariantShape::Tuple(ts)) => {
                if !has_rest && arity != ts.len() {
                    self.diags.push(Diagnostic::error(
                        DiagCode::Reference("4"),
                        format!(
                            "变体 \"{a}::{b}\" 是 {} 元元组变体，模式有 {arity} 个元素",
                            ts.len()
                        ),
                        span,
                    ));
                }
            }
            Some(_) => {
                self.diags.push(Diagnostic::error(
                    DiagCode::Reference("4"),
                    format!("\"{a}::{b}\" 不是元组变体，不能用位置模式解构"),
                    span,
                ));
            }
        }
    }

    /// v0.2.73：模式位的结构解析入口（递归子模式）
    fn check_pattern_shape(&mut self, pat: &Pattern) {
        match &pat.kind {
            PatternKind::Ident { sub: Some(s), .. } => self.check_pattern_shape(s),
            PatternKind::Tuple { elems, .. } => {
                for p in elems {
                    self.check_pattern_shape(p);
                }
            }
            PatternKind::Or(alts) => {
                for p in alts {
                    self.check_pattern_shape(p);
                }
            }
            _ => {}
        }
    }

    /// S1: if/while 条件为非 bool 字面量 → 零隐式转换错误
    fn check_bool_cond(&mut self, cond: &Expr, kw: &str) {
        if let ExprKind::Literal(lit) = &cond.kind {
            if !matches!(lit.kind, LiteralKind::Bool(_)) {
                self.diags.push(
                    Diagnostic::error(
                        DiagCode::Strictness("S1"),
                        format!(
                            "`{kw}` 条件必须为 bool —— 此处为字面量 `{}`（S1 零隐式转换）",
                            lit.raw
                        ),
                        cond.span,
                    )
                    .note("HSL 没有隐式类型转换：非 bool 条件请显式比较，如 `if x != 0 {}`"),
                );
            }
        }
    }

    /// S4: 对不可变绑定赋值 → 编译错误
    fn check_assign_target(&mut self, lhs: &Expr) {
        if let ExprKind::Path(p) = &lhs.kind {
            if !p.leading_colon && p.segments.len() == 1 {
                let name = p.segments[0].name.clone();
                let immutable = self
                    .symbols
                    .lookup(&name)
                    .map(|s| !s.mutable)
                    .unwrap_or(false);
                if immutable {
                    let span = p.segments[0].span;
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Strictness("S4"),
                            format!("不能对不可变绑定 `{name}` 赋值（S4 不可变优先）"),
                            span,
                        )
                        .note(format!("需要可变请声明 `let mut {name}`")),
                    );
                }
            }
        }
    }

    /// S6: 穷尽性 + AgentLoop 禁 `_` 通配
    fn check_match_exhaustive(&mut self, arms: &[MatchArm]) {
        let in_loop = self.in_agent_loop > 0;
        let mut covered: HashMap<String, HashSet<String>> = HashMap::new();
        let mut wildcard_span: Option<Span> = None;
        for arm in arms {
            if pattern_has_wildcard(&arm.pattern.kind) {
                wildcard_span = Some(arm.pattern.span);
            }
            let mut refs: Vec<(String, String)> = Vec::new();
            collect_variant_refs(&arm.pattern.kind, &mut refs);
            for (head, var) in refs {
                // v0.2.73：import 别名首段解析回枚举原名（`import { Shape as S }` 后
                // S::Circle 臂参与穷尽性 —— 与 dhv-ts L-2 同构）
                let head = self.enum_aliases.get(&head).cloned().unwrap_or(head);
                covered.entry(head).or_default().insert(var);
            }
        }
        // AgentLoop 内 `_` 通配兜底 → 直面新分支（BND §5.1 S6）
        // 触发条件对齐 dhv-ts：本 match 至少含一个**已注册枚举**头段时才禁止 `_`
        // （Option/Result/字符串字面量匹配的 `_` 兜底合法，不在此列）
        let has_enum_arm = covered
            .iter()
            .any(|(head, _)| self.enums.contains_key(head));
        if in_loop {
            if let Some(span) = wildcard_span {
                if has_enum_arm {
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Strictness("S6"),
                            "graph AgentLoop 内的枚举 match 不允许 `_` 通配兜底（必须显式穷尽，直面新分支）".to_string(),
                            span,
                        )
                        .note("S6 强制显式列出所有变体：新增枚举变体时编译器逼你直面新分支"),
                    );
                }
            }
        }
        // AgentLoop 外 `_` 通配视为穷尽覆盖（Rust 语义，BNF v1.4.1 §S-6 修正）
        if !in_loop && wildcard_span.is_some() {
            return;
        }
        // 注册表内的枚举 → 穷尽性校验
        for (enum_name, vars) in covered {
            if let Some(defined) = self.enums.get(&enum_name) {
                let missing: Vec<&String> = defined.iter().filter(|v| !vars.contains(*v)).collect();
                if !missing.is_empty() {
                    let list = missing
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.diags.push(
                        Diagnostic::error(
                            DiagCode::Strictness("S6"),
                            format!("match 对 `{enum_name}` 不穷尽，缺少变体: {list}"),
                            arms.first().map(|a| a.span).unwrap_or_default(),
                        )
                        .note("S6：所有 match 必须穷尽；新增变体会使此处编译失败（这是特性）"),
                    );
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // 类型 / 模式遍历（import 使用标记）
    // ------------------------------------------------------------------

    fn walk_type(&mut self, t: &Type) {
        match &t.kind {
            TypeKind::Path(pt) => {
                self.mark_path_used(&pt.path);
                for arg in &pt.generic_args {
                    if let GenericArg::Type(ty) = arg {
                        self.walk_type(ty);
                    }
                }
            }
            TypeKind::Ref { inner, .. } | TypeKind::Slice(inner) | TypeKind::Paren(inner) => {
                self.walk_type(inner)
            }
            TypeKind::Tuple(elems) => {
                for ty in elems {
                    self.walk_type(ty);
                }
            }
            TypeKind::Array { elem, .. } => self.walk_type(elem),
            TypeKind::FnPtr { params, ret } => {
                for ty in params {
                    self.walk_type(ty);
                }
                if let Some(r) = ret {
                    self.walk_type(r);
                }
            }
            TypeKind::DynTrait(bounds) | TypeKind::ImplTrait(bounds) => {
                for b in bounds {
                    self.walk_type(&b.ty);
                }
            }
            TypeKind::Never | TypeKind::Infer => {}
        }
    }

    fn walk_pattern(&mut self, pat: &Pattern, kind: SymbolKind) {
        match &pat.kind {
            PatternKind::Literal(_) | PatternKind::Wildcard | PatternKind::Rest => {}
            PatternKind::Ident { mutable, name, .. } => {
                // 裸 `None` 是预导入单元变体（Some/None/Ok/Err 简写归一化），
                // 不构成绑定 —— 按路径使用处理，防 S7/S8 误报
                if name.name == "None" {
                    self.mark_import_used("None");
                    return;
                }
                self.declare_binding(name, *mutable, kind);
            }
            PatternKind::Range { lo, hi, .. } => {
                self.walk_pattern(lo, kind);
                self.walk_pattern(hi, kind);
            }
            PatternKind::Struct { path, fields, .. } => {
                self.mark_path_used(path);
                // v0.2.73 S-20 / E-3 / E-4：结构体模式（Point { x, z } / Enum::V { f }）
                self.check_struct_pattern(path, fields, pat.span);
                for f in fields {
                    if let Some(p) = &f.pattern {
                        self.walk_pattern(p, SymbolKind::Let);
                    }
                }
            }
            PatternKind::TupleStruct {
                path,
                elems,
                rest_at,
            } => {
                self.mark_path_used(path);
                // v0.2.73 E-4：元组结构 / 变体模式的元数（`..` 剩余位在 pest 里是
                // 独立的 Rest 模式元素，或记在 rest_at —— 两种形态都算「有剩余位」）
                let (arity, has_rest) = tuple_pattern_arity(elems, rest_at.is_some());
                self.check_tuple_struct_pattern(path, arity, has_rest, pat.span);
                for p in elems {
                    self.walk_pattern(p, SymbolKind::Let);
                }
            }
            PatternKind::Tuple { elems, .. } => {
                for p in elems {
                    self.walk_pattern(p, SymbolKind::Let);
                }
            }
            PatternKind::Path(p) => {
                self.mark_path_used(p);
                // v0.2.73 E-3：单元变体模式的存在性（match c { Color::Blue => .. }）
                self.check_path_variant(p, pat.span);
            }
            PatternKind::Or(pats) => {
                for p in pats {
                    self.walk_pattern(p, kind);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // 符号登记 / 使用标记 / 作用域收尾
    // ------------------------------------------------------------------

    /// S8: 同作用域遮蔽错误 / 跨作用域遮蔽警告；随后登记符号
    fn declare_binding(&mut self, name: &Ident, mutable: bool, kind: SymbolKind) {
        if self.symbols.current_scope_has(&name.name) {
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S8"),
                    format!(
                        "绑定 `{}` 在同一作用域内重复声明（S8：同作用域遮蔽为错误）",
                        name.name
                    ),
                    name.span,
                )
                .note(format!("重命名其中一个 `{}` 绑定以消除冲突", name.name)),
            );
        } else if kind == SymbolKind::Let && self.symbols.outer_scope_has(&name.name) {
            self.diags.push(
                Diagnostic::warning(
                    DiagCode::Strictness("S8"),
                    format!(
                        "绑定 `{}` 遮蔽了外层作用域同名绑定（S8：跨作用域遮蔽警告）",
                        name.name
                    ),
                    name.span,
                )
                .note(format!(
                    "如非有意遮蔽，建议将内层 `{}` 重命名为不同名称以避免混淆",
                    name.name
                )),
            );
        }
        self.symbols
            .declare(&name.name, mutable, TypeKind::Infer, kind, name.span);
    }

    fn mark_path_used(&mut self, path: &Path) {
        if path.segments.is_empty() {
            return;
        }
        let head = path.segments[0].name.clone();
        let _ = self.symbols.lookup(&head);
        self.mark_import_used(&head);
    }

    fn mark_import_used(&mut self, name: &str) {
        for imp in &mut self.imports {
            if imp.name == name {
                imp.used = true;
            }
        }
    }

    /// S7: 作用域收尾 —— 未使用的 let / graph node 即错误（`_` 前缀豁免）
    fn pop_scope_report(&mut self) {
        if let Some(scope) = self.symbols.scopes.last() {
            let unused: Vec<(String, Span, SymbolKind)> = scope
                .values()
                .filter(|s| !s.used && !s.name.starts_with('_'))
                .map(|s| (s.name.clone(), s.span, s.kind))
                .collect();
            for (name, span, kind) in unused {
                let msg = match kind {
                    SymbolKind::GraphNode => format!(
                        "graph 节点 `{name}` 声明后未使用（S7：未使用即错误；`_` 前缀豁免）"
                    ),
                    SymbolKind::Let => {
                        format!("未使用的绑定 `{name}`（S7：未使用即错误；`_` 前缀豁免）")
                    }
                    SymbolKind::Param => continue,
                };
                self.diags.push(
                    Diagnostic::error(DiagCode::Strictness("S7"), msg, span).note(format!(
                        "如确认不需要此绑定，请以 `_` 开头命名（如 `_{name}`）以豁免 S7 检查"
                    )),
                );
            }
        }
        self.symbols.pop_scope();
    }

    /// S7: 未使用 import（glob 豁免）
    fn report_unused_imports(&mut self) {
        let unused: Vec<(String, Span)> = self
            .imports
            .iter()
            .filter(|i| !i.used)
            .map(|i| (i.name.clone(), i.span))
            .collect();
        for (name, span) in unused {
            self.diags.push(
                Diagnostic::error(
                    DiagCode::Strictness("S7"),
                    format!("import `{name}` 导入后未使用（S7：未使用即错误）"),
                    span,
                )
                .note("删除未使用的导入；如需显式保留请以 `_` 开头命名别名"),
            );
        }
    }
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// 模式分析自由函数（S6）
// ---------------------------------------------------------------------------

/// 顶层（含 or-pattern 分支）是否出现 `_` 通配
fn pattern_has_wildcard(pk: &PatternKind) -> bool {
    match pk {
        PatternKind::Wildcard => true,
        PatternKind::Or(pats) => pats.iter().any(|p| pattern_has_wildcard(&p.kind)),
        _ => false,
    }
}

/// 收集模式引用的枚举变体 (enum_head, variant_name)（仅多段路径）
fn collect_variant_refs(pk: &PatternKind, out: &mut Vec<(String, String)>) {
    match pk {
        PatternKind::Or(pats) => {
            for p in pats {
                collect_variant_refs(&p.kind, out);
            }
        }
        PatternKind::Struct { path, .. } | PatternKind::TupleStruct { path, .. } => {
            if path.segments.len() >= 2 {
                out.push((
                    path.segments[0].name.clone(),
                    path.segments[path.segments.len() - 1].name.clone(),
                ));
            }
        }
        PatternKind::Path(p) => {
            if p.segments.len() >= 2 {
                out.push((
                    p.segments[0].name.clone(),
                    p.segments[p.segments.len() - 1].name.clone(),
                ));
            }
        }
        _ => {}
    }
}

/// 递归收集宏实参 token 树中的标识符（S7 使用标记用）
fn collect_token_idents(tts: &[TokenTree], out: &mut Vec<String>) {
    for tt in tts {
        match tt {
            TokenTree::Token(tok, _) => {
                if let Token::Ident(name) = tok {
                    out.push(name.clone());
                }
            }
            TokenTree::Delimited { tokens, .. } => collect_token_idents(tokens, out),
        }
    }
}

/// §2.15：项 → 规则匹配类型串（ItemKind → rules kind）
fn item_kind(item: &Item) -> Option<&'static str> {
    match item {
        Item::Graph(_) => Some("graph"),
        Item::Fn(_) => Some("fn"),
        Item::Struct(_) => Some("struct"),
        Item::Enum(_) => Some("enum"),
        Item::Trait(_) => Some("trait"),
        Item::Const(_) => Some("const"),
        Item::TypeAlias(_) => Some("type"),
        Item::StaticResource(_) => Some("block"),
        Item::Export(exp) => item_kind(&exp.item),
        _ => None,
    }
}

/// 规则 kind 归一：block / static 同义（StaticResource）
fn normalize_kind(kind: &str) -> String {
    if kind == "static" {
        "block".to_string()
    } else {
        kind.to_string()
    }
}

// ============================================================================
// v0.2.53 G-8 辅助：守卫模式语义指纹（只取语义字段，剥除 span ——
// 同语义不同位置的 pattern 必须得到相同指纹，Debug 序列化含 span 不可用）
// ============================================================================
fn pattern_fingerprint(p: &PatternKind) -> String {
    match p {
        PatternKind::Literal(l) => match &l.kind {
            LiteralKind::Int { value, .. } => format!("lit:{value}"),
            LiteralKind::Float { value, .. } => format!("litf:{value}"),
            LiteralKind::Str { value, .. } => format!("lits:{value}"),
            LiteralKind::Char(c) => format!("litc:{c}"),
            LiteralKind::Bool(b) => format!("litb:{b}"),
        },
        PatternKind::Ident { name, sub, .. } => {
            format!(
                "bind:{}",
                name.name.clone()
                    + &sub
                        .as_ref()
                        .map(|s| format!(":{}", pattern_fingerprint(&s.kind)))
                        .unwrap_or_default()
            )
        }
        PatternKind::Wildcard => "_".to_string(),
        PatternKind::Rest => "..".to_string(),
        PatternKind::Range { lo, hi, inclusive } => format!(
            "rng:{}..{}{}",
            pattern_fingerprint(&lo.kind),
            if *inclusive { "=" } else { "" },
            pattern_fingerprint(&hi.kind)
        ),
        PatternKind::Struct { path, fields, rest } => format!(
            "st:{}{{{}}}{}",
            path.segments
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join("::"),
            fields
                .iter()
                .map(|f| format!(
                    "{}={}",
                    f.name.name,
                    f.pattern
                        .as_ref()
                        .map(|p| pattern_fingerprint(&p.kind))
                        .unwrap_or_else(|| "shorthand".into())
                ))
                .collect::<Vec<_>>()
                .join(","),
            if *rest { "+rest" } else { "" }
        ),
        PatternKind::TupleStruct {
            path,
            elems,
            rest_at,
        } => format!(
            "tup:{}[{}]{}",
            path.segments
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join("::"),
            elems
                .iter()
                .map(|e| pattern_fingerprint(&e.kind))
                .collect::<Vec<_>>()
                .join(","),
            rest_at.map(|i| format!("+r{i}")).unwrap_or_default()
        ),
        PatternKind::Tuple { elems, rest_at } => format!(
            "tp:[{}]{}",
            elems
                .iter()
                .map(|e| pattern_fingerprint(&e.kind))
                .collect::<Vec<_>>()
                .join(","),
            rest_at.map(|i| format!("+r{i}")).unwrap_or_default()
        ),
        PatternKind::Path(path) => format!(
            "path:{}",
            path.segments
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join("::")
        ),
        PatternKind::Or(alts) => format!(
            "or({})",
            alts.iter()
                .map(|a| pattern_fingerprint(&a.kind))
                .collect::<Vec<_>>()
                .join("|")
        ),
    }
}

/// v0.2.53 S-14：字面量类型名（诊断文案用）
fn lit_ty_name(t: crate::typecheck::SymbolLitTy) -> &'static str {
    use crate::typecheck::SymbolLitTy::*;
    match t {
        Int => "int",
        Float => "float",
        Bool => "bool",
        Str => "str",
        Char => "char",
    }
}

// ============================================================================
// v0.2.73 S-21 辅助（与 dhv-ts checker.ts 的 methodShape / shapeCompatible /
// typeDisplay / shapeDisplay 同构）
// ============================================================================

/// std 方法面的确定返回形（builtins.ts 的静态镜像；不在表内 → None）。
///
/// 接收者形必须可判且属于 std 族才判（零误报优先，与 dhv-ts methodShape 同构）：
///   - 接收者形不可判（native 产物 / 无注解闭包参数 / 迭代器中间值）→ None。
///   - 接收者是用户类型（struct / enum / 元组 / 闭包）→ None。`fn get(self) -> i64`
///     这样的用户方法与 `Vec::get` 同名是常态（v0.2.73 回归锁定：`P::new(5).get()`
///     曾被按 `get → option` 误报 S-21）。
///   - 方法名限定到确实拥有它的 std 族：`get` 只在 vec / map，`pop` / `first` / `last`
///     只在 vec，`parse` / `split*` 只在 str ……
#[derive(Clone, Copy, PartialEq, Eq)]
enum StdFamily {
    Num,
    Bool,
    Str,
    Vec,
    Map,
    Set,
    Opt,
    Res,
}

fn std_family(recv: Option<&Shape>) -> Option<StdFamily> {
    use Shape::*;
    match recv? {
        Int | Float => Some(StdFamily::Num),
        Bool => Some(StdFamily::Bool),
        Str | Char => Some(StdFamily::Str),
        Shape::Vec(_) | Shape::Arr(_) => Some(StdFamily::Vec),
        Map => Some(StdFamily::Map),
        Set => Some(StdFamily::Set),
        Option_ => Some(StdFamily::Opt),
        Result_ => Some(StdFamily::Res),
        Closure | Unit | Tuple(_) | Struct(_) | Enum(_) => None,
    }
}

const SEQ: &[StdFamily] = &[
    StdFamily::Str,
    StdFamily::Vec,
    StdFamily::Map,
    StdFamily::Set,
];
const ANY_STD: &[StdFamily] = &[
    StdFamily::Num,
    StdFamily::Bool,
    StdFamily::Str,
    StdFamily::Vec,
    StdFamily::Map,
    StdFamily::Set,
    StdFamily::Opt,
    StdFamily::Res,
];
/// 方法名 → (拥有该方法的接收者族, 返回形)；返回形 None = 与接收者同形
fn method_table(name: &str) -> Option<(&'static [StdFamily], Option<Shape>)> {
    use Shape::*;
    Some(match name {
        "is_empty" => (SEQ, Some(Bool)),
        "is_some" | "is_none" => (&[StdFamily::Opt], Some(Bool)),
        "is_ok" | "is_err" => (&[StdFamily::Res], Some(Bool)),
        "contains" => (SEQ, Some(Bool)),
        "starts_with" | "ends_with" => (&[StdFamily::Str], Some(Bool)),
        "len" => (SEQ, Some(Int)),
        "char_count" => (&[StdFamily::Str], Some(Int)),
        "capacity" => (&[StdFamily::Vec], Some(Int)),
        "to_string" => (ANY_STD, Some(Str)),
        "as_str" => (&[StdFamily::Str], Some(Str)),
        "parse" => (&[StdFamily::Str], Some(Result_)),
        "split" | "split_whitespace" | "lines" | "chars" => {
            (&[StdFamily::Str], Some(Shape::Vec(None)))
        }
        "keys" | "values" => (&[StdFamily::Map], Some(Shape::Vec(None))),
        "to_vec" => (&[StdFamily::Vec], Some(Shape::Vec(None))),
        "strip_prefix" | "strip_suffix" | "find" | "split_once" | "rsplit_once" => {
            (&[StdFamily::Str], Some(Option_))
        }
        "pop" | "first" | "last" => (&[StdFamily::Vec], Some(Option_)),
        "get" => (&[StdFamily::Vec, StdFamily::Map], Some(Option_)),
        "ok" | "err" => (&[StdFamily::Res], Some(Option_)),
        "clone" => (ANY_STD, None),
        _ => return None,
    })
}

fn method_shape(name: &str, recv: Option<&Shape>) -> Option<Shape> {
    let fam = std_family(recv)?;
    // is_* 谓词族（is_ascii_digit / is_alphabetic / is_numeric …）：std 族接收者上一律 bool
    if name.starts_with("is_") {
        return Some(Shape::Bool);
    }
    let (fams, ret) = method_table(name)?;
    if !fams.contains(&fam) {
        return None;
    }
    Some(ret.unwrap_or_else(|| recv.cloned().expect("std 族接收者必有形")))
}

/// 值形与注解形是否相容（ann 是 shape_of_type 的非空结果）
fn shape_compatible(value: &Shape, ann: &Shape) -> bool {
    use Shape::*;
    if value == ann || matches!(value, Unit) || matches!(ann, Unit) {
        return true;
    }
    match ann {
        Int => matches!(value, Int),
        Float => matches!(value, Float),
        Bool => matches!(value, Bool),
        Str | Char => matches!(value, Str | Char),
        Vec(None) => matches!(value, Shape::Vec(_)),
        Shape::Vec(Some(_)) => false, // 注解侧不会出现（仅值侧的数组字面量）
        Arr(n) => match value {
            Shape::Vec(None) => true,
            Shape::Vec(Some(m)) => n.map_or(true, |n| n == *m),
            _ => false,
        },
        Map | Set | Option_ | Result_ | Closure => value == ann,
        Struct(_) | Enum(_) => value == ann,
        Tuple(items) => matches!(value, Tuple(v) if v.len() == items.len()),
        Unit => true,
    }
}

fn type_display(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(pt) => {
            let segs: Vec<&str> = pt.path.segments.iter().map(|s| s.name.as_str()).collect();
            let args: Vec<String> = pt
                .generic_args
                .iter()
                .filter_map(|g| match g {
                    GenericArg::Type(t) => Some(type_display(t)),
                    _ => None,
                })
                .collect();
            if args.is_empty() {
                segs.join("::")
            } else {
                format!("{}<{}>", segs.join("::"), args.join(", "))
            }
        }
        TypeKind::Ref { mutable, inner } => {
            format!(
                "{}{}",
                if *mutable { "&mut " } else { "&" },
                type_display(inner)
            )
        }
        TypeKind::Paren(inner) => format!("({})", type_display(inner)),
        TypeKind::Tuple(items) => format!(
            "({})",
            items
                .iter()
                .map(type_display)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => format!("[{}]", type_display(elem)),
        _ => "该类型".to_string(),
    }
}

fn shape_display(v: &Shape, e: &Expr) -> String {
    let lit = |s: &str| -> String {
        match &e.kind {
            ExprKind::Literal(l) => match &l.kind {
                LiteralKind::Str { value, .. } => format!("{s} {:?}", value),
                LiteralKind::Char(c) => format!("{s} {:?}", c.to_string()),
                _ => format!("{s} {:?}", l.raw),
            },
            _ => s.to_string(),
        }
    };
    match v {
        Shape::Int => lit("整数"),
        Shape::Float => lit("浮点数"),
        Shape::Bool => lit("bool"),
        Shape::Str => lit("字符串"),
        Shape::Char => lit("字符"),
        Shape::Vec(_) => "数组".to_string(),
        Shape::Map => "HashMap".to_string(),
        Shape::Set => "HashSet".to_string(),
        Shape::Option_ => "Option".to_string(),
        Shape::Result_ => "Result".to_string(),
        Shape::Closure => "闭包".to_string(),
        Shape::Unit => "()".to_string(),
        Shape::Tuple(_) => "元组".to_string(),
        Shape::Struct(n) => format!("结构体 {n} 的字面量"),
        Shape::Enum(n) => format!("枚举 {n} 的值"),
        Shape::Arr(_) => "定长数组".to_string(),
    }
}

fn join_quoted(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join("、")
}

fn join_plain(names: &[String]) -> String {
    names.join("、")
}

// ============================================================================
// N-6（#23 / v0.2.71）：native typescript 空分组 "()" 词法扫描（与 dhv-ts
// checker.ts 的 stripJsStringsAndComments / N6_EMPTY_GROUP_RE 语义对齐 ——
// 双端诊断码集合一致性对拍（conformance §7）依赖同一语料出同一码）。
// ----------------------------------------------------------------------------

/// 剥离 JS 字符串字面量与注释（内容替换为同长度空白，保留换行）。
/// 防误报：`return "Ok(())"` 这类合法代码不因字面量内容触发。
fn strip_js_strings_and_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    while i < n {
        let c = bytes[i] as char;
        if c == '"' || c == '\'' || c == '`' {
            let quote = c;
            out.push(' ');
            i += 1;
            while i < n && (bytes[i] as char) != quote {
                out.push(if bytes[i] as char == '\n' { '\n' } else { ' ' });
                if bytes[i] as char == '\\' {
                    // 转义序列跳两格（占位保持长度）
                    i += 1;
                    if i < n {
                        out.push(if bytes[i] as char == '\n' { '\n' } else { ' ' });
                    }
                }
                i += 1;
            }
            if i < n {
                out.push(' ');
                i += 1; // 收尾引号
            }
            continue;
        }
        if c == '/' && i + 1 < n && bytes[i + 1] as char == '/' {
            while i < n && bytes[i] as char != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && bytes[i + 1] as char == '*' {
            out.push_str("  ");
            i += 2;
            while i < n && !(bytes[i] as char == '*' && i + 1 < n && bytes[i + 1] as char == '/') {
                out.push(if bytes[i] as char == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            if i < n {
                out.push_str("  ");
                i += 2;
            }
            continue;
        }
        out.push(src[i..].chars().next().unwrap_or(' '));
        i += 1;
    }
    out
}

/// 三类非法空分组位置（返回命中与否；箭头函数 `() =>` 与 IIFE `(() => {...})()`
/// 白名单排除）：
/// ① 嵌套空分组 `X(())` —— Ok(()) / Err(()) / Some(()) 高频现场（四段：开-开-
///    闭-闭；只写三段会误伤 IIFE 开头 `(()`，org 语料实测教训）；
/// ② 逗号/等号后空分组 `f(x, ())` / `x = ()`（后随 => 者为箭头函数，放行）；
/// ③ return 后空分组 `return ()`（后随 => 者为返回箭头函数，放行）。
fn n6_empty_group_hit(stripped: &str) -> Option<String> {
    let chars: Vec<char> = stripped.chars().collect();
    let n = chars.len();
    let is_ws = |c: char| c == ' ' || c == '\t' || c == '\n' || c == '\r';
    // 通用扫描：从位置 i 开始匹配 `(` ws* `(` ws* `)` ws* `)`（四段嵌套空分组）
    let mut i = 0usize;
    while i < n {
        if chars[i] == '(' {
            let mut j = i + 1;
            while j < n && is_ws(chars[j]) {
                j += 1;
            }
            if j < n && chars[j] == '(' {
                let mut k = j + 1;
                while k < n && is_ws(chars[k]) {
                    k += 1;
                }
                if k < n && chars[k] == ')' {
                    let mut l = k + 1;
                    while l < n && is_ws(chars[l]) {
                        l += 1;
                    }
                    if l < n && chars[l] == ')' {
                        return Some("()".to_string());
                    }
                }
            }
        }
        i += 1;
    }
    // ② 逗号/等号后空分组（负向预查 => ）；③ return 后空分组（同预查）
    let is_empty_group_at = |pos: usize| -> bool {
        // pos 指向 '('：其后（跳空白）紧跟 ')'
        let mut k = pos + 1;
        while k < n && is_ws(chars[k]) {
            k += 1;
        }
        k < n && chars[k] == ')'
    };
    let followed_by_arrow = |close: usize| -> bool {
        // close 指向 ')'：其后（跳空白）是 =>
        let mut m = close + 1;
        while m < n && is_ws(chars[m]) {
            m += 1;
        }
        m + 1 < n && chars[m] == '=' && chars[m + 1] == '>'
    };
    let mut i = 0usize;
    while i < n {
        if chars[i] == ',' || chars[i] == '=' {
            // 跳过 ==（相等比较）
            if chars[i] == '=' && i + 1 < n && chars[i + 1] == '=' {
                i += 2;
                continue;
            }
            let mut j = i + 1;
            while j < n && is_ws(chars[j]) {
                j += 1;
            }
            if j < n && chars[j] == '(' && is_empty_group_at(j) {
                // 白名单：`() =>`（箭头函数）
                let mut k = j + 1;
                while k < n && is_ws(chars[k]) {
                    k += 1;
                }
                if !followed_by_arrow(k) {
                    return Some("()".to_string());
                }
            }
        }
        i += 1;
    }
    let lower: String = stripped.to_lowercase();
    let mut from = 0usize;
    while let Some(pos) = lower[from..].find("return") {
        let at = from + pos;
        let before_ok = at == 0 || !chars[at - 1].is_alphanumeric() && chars[at - 1] != '_';
        let after = at + 6;
        if before_ok && after < n {
            let mut j = after;
            while j < n && is_ws(chars[j]) {
                j += 1;
            }
            if j < n && chars[j] == '(' && is_empty_group_at(j) {
                // close 位置 = j+1 起跳过空白后的 ')'（is_empty_group_at 已保证存在）
                let mut k = j + 1;
                while k < n && is_ws(chars[k]) {
                    k += 1;
                }
                if !followed_by_arrow(k) {
                    return Some("()".to_string());
                }
            }
        }
        from = at + 6;
    }
    None
}
