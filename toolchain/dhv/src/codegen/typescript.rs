//! TypeScript 后端 —— 与 dhv-ts 的 full 级投射同形态（声明 / 语句 / 表达式 / 宏）。
//!
//! 产物结构对齐 dhv-ts `decls.ts` + `body.ts` 的金标准：
//!   · struct  → interface + 同名工厂函数（含 `toString` 的 `_dhvStr` 显示规范）
//!   · enum    → 判别联合 `{ kind: 'Variant'; … }` + 变体工厂 / 无负载变体单例常量
//!   · trait   → interface（async 方法包 `Promise<T>`）
//!   · fn      → 活体语句 / 表达式翻译；`body.ts` 未覆盖的形态按函数回退 contract 桩
//!   · 跨文件类型引用 → `import { A, B } from './stem';`（文件级前导，围栏之外）
//!
//! 前导（导入 + 运行期助手）与 dhv-ts 同文：`file_preamble` 在围栏之前输出，
//! 因此每个产物文件都自带一份助手，单文件可独立通过 tsc / eslint / prettier。

use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::ast::*;
use crate::codegen::{CodegenBackend, CodegenContext};

pub struct TypeScriptBackend;

#[derive(Default)]
struct TsFileCtx {
    target: String,
    projections: BTreeMap<String, String>,
    import_lines: Vec<String>,
}

thread_local! {
    static FILE_CTX: RefCell<TsFileCtx> = const { RefCell::new(TsFileCtx::new()) };
}

impl TsFileCtx {
    const fn new() -> Self {
        Self {
            target: String::new(),
            projections: BTreeMap::new(),
            import_lines: Vec::new(),
        }
    }
}

/// TypeScript 关键字避让（与 dhv-ts JS_KW 同口径的关键字子集）
const TS_KW: &[&str] = &[
    "class",
    "function",
    "typeof",
    "instanceof",
    "delete",
    "in",
    "of",
    "new",
    "this",
    "super",
    "extends",
    "default",
    "switch",
    "case",
    "do",
    "void",
    "var",
    "with",
    "debugger",
    "export",
    "import",
    "return",
    "if",
    "else",
    "for",
    "while",
    "break",
    "continue",
    "throw",
    "try",
    "catch",
    "finally",
    "async",
    "await",
    "yield",
    "const",
    "let",
    "null",
    "undefined",
    "true",
    "false",
    "type",
    "interface",
    "enum",
    "implements",
    "static",
    "public",
    "private",
    "protected",
    "readonly",
    "abstract",
    "declare",
    "from",
    "as",
    "string",
    "number",
    "boolean",
    "any",
    "unknown",
    "never",
    "symbol",
    "bigint",
    "object",
    "package",
    "module",
    "namespace",
    "require",
];

fn ts_ident(name: &str) -> String {
    if TS_KW.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

/// `snake_case` / `PascalCase` → camelCase（只用于类型派生名，如工厂函数）。
fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper_next = false;
    for ch in name.chars() {
        if ch == '_' {
            upper_next = true;
            continue;
        }
        if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// 无负载变体单例常量名（与 dhv-ts `snakeUpper` 同规则）。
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

/// TS 字符串字面量（单引号 + 转义；prettier --single-quote 口径）。
fn ts_str(value: &str) -> String {
    let mut out = String::from("'");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

/// `gen/typescript/a.ts` + `gen/typescript/b.ts` → `./b`
fn ts_import_path(from_file: &str, to_file: &str) -> String {
    let from_dirs: Vec<&str> = from_file.split('/').collect();
    let to_dirs: Vec<&str> = to_file.split('/').collect();
    let from_dir = &from_dirs[..from_dirs.len().saturating_sub(1)];
    let to_dir = &to_dirs[..to_dirs.len().saturating_sub(1)];
    let mut common = 0;
    while common < from_dir.len() && common < to_dir.len() && from_dir[common] == to_dir[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_dir.len() {
        parts.push("..".into());
    }
    for part in &to_dir[common..] {
        parts.push((*part).to_string());
    }
    let stem = to_dirs
        .last()
        .map(|f| {
            f.strip_suffix(".ts")
                .or_else(|| f.strip_suffix(".tsx"))
                .unwrap_or(f)
        })
        .unwrap_or("");
    parts.push(stem.to_string());
    let rel = parts.join("/");
    if rel.starts_with('.') {
        rel
    } else {
        format!("./{rel}")
    }
}

// ────────────────────────────────────────────────────────────────
// 运行期助手（与 dhv-ts `languagePrelude('typescript')` 同文）
// ────────────────────────────────────────────────────────────────

const TS_PRELUDE: &str = "\
// @dhv:generated — 运行期助手（不可手改，下次编译覆盖）
export function _dhvUnwrap<T>(x: T | null | undefined): T {
  if (x == null) throw new Error('dhv: unwrap on null');
  return x;
}
export function _dhvExpect<T>(x: T | null | undefined, msg: string): T {
  if (x == null) throw new Error(`dhv: ${msg}`);
  return x;
}
export function _dhvRemove<K, V>(m: Map<K, V>, k: K): V | null {
  const v = m.get(k) ?? null;
  m.delete(k);
  return v;
}
export function _dhvAndThen<T, R>(x: T | null, f: (v: T) => R | null): R | null {
  return x != null ? f(x) : null;
}
export function _dhvUnwrapOrElse<T>(x: T | null, f: () => T): T {
  return x != null ? x : f();
}
export function _dhvPop<T>(v: T[]): T | null {
  return v.length > 0 ? (v.pop() as T) : null;
}
export function _dhvLen(x: unknown): number {
  if (x instanceof Map || x instanceof Set) return x.size;
  return (x as { length: number }).length;
}
export function _dhvClone<T>(x: T): T {
  return Array.isArray(x) ? ([...x] as T) : x instanceof Map ? (new Map(x) as T) : x;
}
export function _dhvFilter<T>(x: T | null, f: (v: T) => boolean): T | null {
  return x != null && f(x) ? x : null;
}
export function _dhvParseInt(s: string, ty: string): number | null {
  const t = s.trim();
  if (!/^[+-]?\\d+$/.test(t)) return null;
  const v = Number(t);
  if (ty.startsWith('u') && v < 0) return null;
  return v;
}
export function _dhvParseFloat(s: string): number | null {
  const t = s.trim();
  if (t === '') return null;
  const f = Number(t);
  return Number.isNaN(f) ? null : f;
}
export function _dhvIdiv(a: number, b: number): number {
  return Math.trunc(a / b);
}
export function _dhvDiv(a: number, b: number): number {
  // 类型未知时运行期分流：双安全整数 → 截断整除；否则真除
  return Number.isInteger(a) && Number.isInteger(b) ? Math.trunc(a / b) : a / b;
}
export function _dhvStr(x: unknown): string {
  if (x === null || x === undefined) return 'None';
  if (Array.isArray(x)) return x.map((v) => _dhvStr(v)).join(', ');
  if (x instanceof Map)
    return `HashMap { ${[...x.entries()].map(([k, v]) => `${_dhvDebug(k)}: ${_dhvDebug(v)}`).join(', ')} }`;
  if (typeof x === 'object' && x !== null && typeof (x as { kind?: unknown }).kind === 'string') {
    const o = x as { kind: string } & Record<string, unknown>;
    const ks = Object.keys(o).filter((k) => k !== 'kind');
    if (ks.length === 0) return o.kind;
    if (ks.every((k) => /^f\\d+$/.test(k))) {
      const vs = ks
        .slice()
        .sort((a, b) => Number(a.slice(1)) - Number(b.slice(1)))
        .map((k) => _dhvStr(o[k]));
      return `${o.kind}(${vs.join(', ')})`;
    }
    return `${o.kind} { ${ks.map((k) => `${k}: ${_dhvStr(o[k])}`).join(', ')} }`;
  }
  return String(x);
}
export function _dhvDebug(x: unknown): string {
  return typeof x === 'string' ? JSON.stringify(x) : _dhvStr(x);
}
";

impl CodegenBackend for TypeScriptBackend {
    fn lang(&self) -> &'static str {
        "typescript"
    }

    fn set_file_context(
        &self,
        target_path: &str,
        projections: &crate::codegen::Projections,
        _data_enums: &std::collections::BTreeSet<String>,
    ) {
        FILE_CTX.with(|cell| {
            let mut c = cell.borrow_mut();
            c.target = target_path.to_string();
            c.projections = projections.get("typescript").cloned().unwrap_or_default();
            c.import_lines.clear();
        });
    }

    fn file_preamble(&self, _ctx: &CodegenContext, _target_path: &str) -> String {
        let mut out = String::new();
        FILE_CTX.with(|cell| {
            for line in &cell.borrow().import_lines {
                out.push_str(line);
                out.push('\n');
            }
        });
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(TS_PRELUDE);
        out
    }

    fn emit_item(&self, ctx: &CodegenContext, item: &Item) -> Result<String, String> {
        self.prepare_imports(item);
        let mut out = String::new();
        match item {
            Item::Fn(f) => {
                let ret = f
                    .ret
                    .as_ref()
                    .map(|t| format!(": {}", ts_type(t)))
                    .unwrap_or_else(|| ": void".into());
                let translatable = ts_translatable_fn(f);
                if !translatable {
                    return Ok(ts_stub_fn(f));
                }
                out.push_str(&format!(
                    "export {}function {}({}){} {{\n",
                    if f.is_async { "async " } else { "" },
                    ts_ident(&f.name.name),
                    f.params
                        .iter()
                        .filter_map(ts_param)
                        .collect::<Vec<_>>()
                        .join(", "),
                    ret
                ));
                match &f.body {
                    Some(body) => out.push_str(&emit_block_ts(body, 1, f.ret.is_some())),
                    None => out.push_str("  throw new Error('not implemented');\n"),
                }
                out.push_str("}\n");
            }
            Item::Struct(s) => {
                out.push_str(&format!("export interface {} {{\n", s.name.name));
                match &s.kind {
                    StructKind::Named(fields) => {
                        for field in fields {
                            let name = field.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                            let optional = matches!(&field.ty.kind, TypeKind::Path(p) if p.path.is_ident("Option"));
                            out.push_str(&format!(
                                "  {}{}: {};\n",
                                name,
                                if optional { "?" } else { "" },
                                ts_type(&field.ty)
                            ));
                        }
                    }
                    StructKind::Tuple(fields) => {
                        out.push_str(&format!(
                            "  readonly [{}];\n",
                            fields
                                .iter()
                                .map(|f| ts_type(&f.ty))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    StructKind::Unit => {}
                }
                out.push_str("}\n");
                if let StructKind::Named(fields) = &s.kind {
                    let factory = camel(&s.name.name);
                    let params = fields
                        .iter()
                        .map(|f| {
                            let name = f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                            format!("{name}: {}", ts_type(&f.ty))
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    if fields.is_empty() {
                        out.push_str(&format!(
                            "export function {factory}(): {} {{\n  return {{}} as {};\n}}\n",
                            s.name.name, s.name.name
                        ));
                    } else {
                        let names = fields
                            .iter()
                            .map(|f| f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let shown = fields
                            .iter()
                            .map(|f| {
                                let name = f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                                format!("{name}: ${{_dhvStr({name})}}")
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        out.push_str(&format!(
                            "export function {factory}({params}): {} {{\n",
                            s.name.name
                        ));
                        out.push_str(&format!(
                            "  return {{ {names}, toString() {{ return `{} {{ {shown} }}`; }} }} as {};\n",
                            s.name.name, s.name.name
                        ));
                        out.push_str("}\n");
                    }
                }
            }
            Item::Enum(e) => {
                out.push_str(&format!("export type {} =\n", e.name.name));
                let variants = &e.variants;
                for (i, v) in variants.iter().enumerate() {
                    let prefix = if i == 0 { "  " } else { "  | " };
                    match &v.fields {
                        StructKind::Named(fields) => {
                            let body = fields
                                .iter()
                                .map(|f| {
                                    let name =
                                        f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                                    format!("{name}: {}", ts_type(&f.ty))
                                })
                                .collect::<Vec<_>>()
                                .join("; ");
                            out.push_str(&format!(
                                "{prefix}{{ kind: '{}'; {body} }}\n",
                                v.name.name
                            ));
                        }
                        StructKind::Tuple(fields) => {
                            let body = fields
                                .iter()
                                .enumerate()
                                .map(|(i, f)| format!("f{i}: {}", ts_type(&f.ty)))
                                .collect::<Vec<_>>()
                                .join("; ");
                            out.push_str(&format!(
                                "{prefix}{{ kind: '{}'; {body} }}\n",
                                v.name.name
                            ));
                        }
                        StructKind::Unit => {
                            out.push_str(&format!("{prefix}{{ kind: '{}' }}\n", v.name.name));
                        }
                    }
                }
                out.push_str(";\n\n");
                for v in variants {
                    match &v.fields {
                        StructKind::Named(fields) => {
                            let params = fields
                                .iter()
                                .map(|f| {
                                    let name =
                                        f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_");
                                    format!("{name}: {}", ts_type(&f.ty))
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                            let names = fields
                                .iter()
                                .map(|f| f.name.as_ref().map(|n| n.name.as_str()).unwrap_or("_"))
                                .collect::<Vec<_>>()
                                .join(", ");
                            out.push_str(&format!(
                                "export function {}({}): {} {{\n  return {{ kind: '{}', {} }};\n}}\n",
                                v.name.name, params, e.name.name, v.name.name, names
                            ));
                        }
                        StructKind::Tuple(fields) => {
                            let params = fields
                                .iter()
                                .enumerate()
                                .map(|(i, f)| format!("f{i}: {}", ts_type(&f.ty)))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let names = fields
                                .iter()
                                .enumerate()
                                .map(|(i, _)| format!("f{i}"))
                                .collect::<Vec<_>>()
                                .join(", ");
                            out.push_str(&format!(
                                "export function {}({}): {} {{\n  return {{ kind: '{}', {} }};\n}}\n",
                                v.name.name, params, e.name.name, v.name.name, names
                            ));
                        }
                        StructKind::Unit => {
                            out.push_str(&format!(
                                "export const {}: {} = {{ kind: '{}' }};\n",
                                snake_upper(&v.name.name),
                                e.name.name,
                                v.name.name
                            ));
                        }
                    }
                }
            }
            Item::Trait(t) => {
                out.push_str(&format!("export interface {} {{\n", t.name.name));
                let mut empty = true;
                for ti in &t.items {
                    let sig = match ti {
                        TraitItem::Fn(f) => Some((&f.name, f.is_async, &f.params, f.ret.as_ref())),
                        TraitItem::FnSig(sig) => {
                            Some((&sig.name, sig.is_async, &sig.params, sig.ret.as_ref()))
                        }
                        TraitItem::Const(c) => {
                            empty = false;
                            out.push_str(&format!(
                                "  readonly {}: {};\n",
                                c.name.name,
                                ts_type(&c.ty)
                            ));
                            continue;
                        }
                        TraitItem::TypeAlias(ta) => {
                            empty = false;
                            out.push_str(&format!("  {};\n", ta.name.name));
                            continue;
                        }
                    };
                    if let Some((name, is_async, params, ret)) = sig {
                        empty = false;
                        let ret_s = ret.map(ts_type).unwrap_or_else(|| "void".into());
                        let ret_s = if is_async {
                            format!("Promise<{ret_s}>")
                        } else {
                            ret_s
                        };
                        out.push_str(&format!(
                            "  {}({}): {};\n",
                            ts_ident(&name.name),
                            params
                                .iter()
                                .filter_map(ts_param)
                                .collect::<Vec<_>>()
                                .join(", "),
                            ret_s
                        ));
                    }
                }
                if empty {
                    out.push_str("  // empty trait\n");
                }
                out.push_str("}\n");
            }
            Item::Impl(im) => {
                let target = match &im.self_ty.kind {
                    TypeKind::Path(pt) => pt.path.last().name.clone(),
                    _ => "_Target".into(),
                };
                out.push_str(&format!("// impl {target}\n"));
                for ii in &im.items {
                    if let ImplItem::Fn(f) = ii {
                        let ret = f
                            .ret
                            .as_ref()
                            .map(|t| format!(": {}", ts_type(t)))
                            .unwrap_or_else(|| ": void".into());
                        out.push_str(&format!(
                            "export {}function {}({}){} {{\n",
                            if f.is_async { "async " } else { "" },
                            ts_ident(&f.name.name),
                            f.params
                                .iter()
                                .filter_map(ts_param)
                                .collect::<Vec<_>>()
                                .join(", "),
                            ret
                        ));
                        match &f.body {
                            Some(body) => out.push_str(&emit_block_ts(body, 1, f.ret.is_some())),
                            None => out.push_str("  throw new Error('not implemented');\n"),
                        }
                        out.push_str("}\n");
                    }
                }
            }
            Item::Const(c) => {
                out.push_str(&format!(
                    "export const {} = {} as any;\n",
                    snake_upper(&c.name.name),
                    emit_expr_ts(&c.value)
                ));
            }
            Item::TypeAlias(t) => {
                out.push_str(&format!(
                    "export type {} = {};\n",
                    t.name.name,
                    ts_type(&t.ty)
                ));
            }
            Item::Graph(g) => {
                out.push_str(&emit_graph_ts(ctx, g));
            }
            Item::MacroRules(mr) => {
                out.push_str(&format!("// macro_rules! {}\n", mr.name.name));
            }
            _ => {
                return Err(format!(
                    "typescript 后端暂不支持 {}",
                    crate::ast::item_kind_name(item)
                ));
            }
        }
        Ok(out)
    }
}

impl TypeScriptBackend {
    /// 跨文件类型引用 → `import { A, B } from './stem';`
    fn prepare_imports(&self, item: &Item) {
        let refs = crate::codegen::type_refs(item);
        let own_name = item.name().map(|n| n.name.clone());
        let mut by_src: BTreeMap<String, Vec<String>> = BTreeMap::new();
        FILE_CTX.with(|cell| {
            let c = cell.borrow();
            for name in refs {
                if Some(&name) == own_name.as_ref() {
                    continue;
                }
                let Some(path) = c.projections.get(&name) else {
                    continue;
                };
                if path == &c.target {
                    continue;
                }
                by_src.entry(path.clone()).or_default().push(name);
            }
        });
        let mut lines = Vec::new();
        FILE_CTX.with(|cell| {
            let c = cell.borrow();
            for (src, mut names) in by_src {
                names.sort();
                names.dedup();
                lines.push(format!(
                    "import {{ {} }} from '{}';",
                    names.join(", "),
                    ts_import_path(&c.target, &src)
                ));
            }
        });
        FILE_CTX.with(|cell| cell.borrow_mut().import_lines = lines);
    }
}

fn emit_graph_ts(ctx: &CodegenContext, g: &GraphDef) -> String {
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
    let reg = format!("{}_plugins", snake_lower(&g.name.name));
    let run = format!("{}_run", snake_lower(&g.name.name));
    let mut out = String::new();
    out.push_str("//\n");
    out.push_str(&format!(
        "// @dhv:generated — graph {} 脚手架（{:?} 尺度）· 不可手改\n",
        g.name.name, ctx.scale
    ));
    out.push_str(&format!(
        "// 拓扑：{}\n",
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
            "// 边：{}\n",
            e.endpoints
                .iter()
                .map(|p| p.last().name.as_str())
                .collect::<Vec<_>>()
                .join(" -> ")
        ));
    }
    out.push_str(&format!(
        "// AgentLoop：{}\n",
        if has_loop {
            "✓（编译期强制 match 全分支）"
        } else {
            "✗ G-1 违规"
        }
    ));
    out.push_str("//\n");
    out.push_str("// microkernel：节点 → Plugin 实现，边 → 事件总线订阅\n");
    out.push_str(&format!(
        "export const {reg} = new Map<string, unknown>();\n"
    ));
    for n in &nodes {
        out.push_str(&format!(
            "{reg}.set('{}', null); // Plugin 注入位\n",
            n.name.name
        ));
    }
    out.push_str(&format!("export function {run}(): void {{\n"));
    out.push_str("  while (true) {\n");
    out.push_str("    // 事件总线驱动 AgentLoop（边 = 订阅）\n");
    out.push_str("    break;\n");
    out.push_str("  }\n");
    out.push_str("}\n");
    out
}

fn snake_lower(name: &str) -> String {
    let mut out = String::new();
    let mut prev_lower_or_digit = false;
    for ch in name.chars() {
        if ch.is_uppercase() && prev_lower_or_digit {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
        prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    out
}

// ────────────────────────────────────────────────────────────────
// 类型转译
// ────────────────────────────────────────────────────────────────

pub fn ts_type(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Path(p) => {
            let name = p
                .path
                .segments
                .last()
                .map(|s| s.name.clone())
                .unwrap_or_default();
            let inner = p.generic_args.first();
            match name.as_str() {
                "bool" => "boolean".into(),
                "String" | "str" | "char" => "string".into(),
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                | "f32" | "f64" => "number".into(),
                "Vec" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        format!("{}[]", ts_type(t))
                    } else {
                        "any[]".into()
                    }
                }
                "HashMap" => {
                    let key = p.generic_args.first().map(map_generic_ts);
                    let val = p.generic_args.get(1).map(map_generic_ts);
                    match (key, val) {
                        (Some(k), Some(v)) => format!("Map<{k}, {v}>"),
                        (Some(k), None) => format!("Map<{k}, any>"),
                        _ => "Map<string, any>".into(),
                    }
                }
                "HashSet" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        format!("Set<{}>", ts_type(t))
                    } else {
                        "Set<any>".into()
                    }
                }
                "Option" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        format!("{} | null", ts_type(t))
                    } else {
                        "any | null".into()
                    }
                }
                // Result<T, E> → T：错误走异常（与 dhv-ts registry 的 Result: '%T' 同口径）
                "Result" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        ts_type(t)
                    } else {
                        "any".into()
                    }
                }
                "Box" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        ts_type(t)
                    } else {
                        "any".into()
                    }
                }
                "FnPtr" | "Fn" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        if let TypeKind::Tuple(elems) = &t.kind {
                            if elems.len() >= 2 {
                                let ret = ts_type(&elems[elems.len() - 1]);
                                let params: Vec<String> =
                                    elems[..elems.len() - 1].iter().map(ts_type).collect();
                                return format!("({}) => {}", params.join(", "), ret);
                            }
                        }
                    }
                    "(...args: any[]) => any".into()
                }
                "Never" => "never".into(),
                "Paren" => {
                    if let Some(GenericArg::Type(t)) = inner {
                        format!("({})", ts_type(t))
                    } else {
                        "any".into()
                    }
                }
                other => other.to_string(),
            }
        }
        TypeKind::Ref { inner, .. } => ts_type(inner),
        TypeKind::Tuple(elems) => {
            if elems.is_empty() {
                "void".into()
            } else {
                format!(
                    "[{}]",
                    elems.iter().map(ts_type).collect::<Vec<_>>().join(", ")
                )
            }
        }
        TypeKind::Array { elem, .. } | TypeKind::Slice(elem) => format!("{}[]", ts_type(elem)),
        TypeKind::DynTrait(_) | TypeKind::ImplTrait(_) | TypeKind::Infer => "any".into(),
        TypeKind::FnPtr { params, ret } => {
            let ret_s = ret.as_deref().map(ts_type).unwrap_or_else(|| "void".into());
            format!(
                "({}) => {}",
                params.iter().map(ts_type).collect::<Vec<_>>().join(", "),
                ret_s
            )
        }
        TypeKind::Never => "never".into(),
        TypeKind::Paren(inner) => format!("({})", ts_type(inner)),
    }
}

fn map_generic_ts(arg: &GenericArg) -> String {
    match arg {
        GenericArg::Type(t) => ts_type(t),
        GenericArg::Const(_) => "number".into(),
    }
}

/// 参数（self 不出现；模式参数取绑定名）。
fn ts_param(p: &Param) -> Option<String> {
    if matches!(p.kind, ParamKind::Self_(_)) {
        return None;
    }
    match &p.kind {
        ParamKind::Pattern(pat) => match &pat.kind {
            PatternKind::Ident { name, .. } => {
                Some(format!("{}: {}", ts_ident(&name.name), ts_type(&p.ty)))
            }
            PatternKind::Wildcard => Some(format!("_: {}", ts_type(&p.ty))),
            _ => Some(format!("arg: {}", ts_type(&p.ty))),
        },
        ParamKind::Self_(_) => None,
    }
}

// ────────────────────────────────────────────────────────────────
// 可翻译性预检（未覆盖形态 → 单函数 contract 桩）
// ────────────────────────────────────────────────────────────────

fn ts_translatable_fn(f: &FnDef) -> bool {
    let Some(body) = &f.body else {
        return false;
    };
    ts_block_supported(body)
}

fn ts_block_supported(block: &BlockExpr) -> bool {
    for stmt in &block.stmts {
        let ok = match stmt {
            Stmt::Let(l) => {
                !matches!(
                    l.init.as_ref().map(|e| &e.kind),
                    Some(ExprKind::Match { .. })
                ) && ts_pattern_supported(&l.pattern)
                    && l.init.as_ref().map(ts_expr_supported).unwrap_or(true)
            }
            Stmt::Expr { expr, .. } => ts_expr_supported(expr),
            Stmt::Item(item) => match item {
                Item::MacroCall { path, .. } => {
                    matches!(
                        path.last().name.as_str(),
                        "println" | "print" | "format" | "vec"
                    )
                }
                _ => false,
            },
            Stmt::Empty(_) => true,
        };
        if !ok {
            return false;
        }
    }
    block.tail.as_deref().map(ts_expr_supported).unwrap_or(true)
}

fn ts_pattern_supported(pat: &Pattern) -> bool {
    match &pat.kind {
        PatternKind::TupleStruct { path, .. } | PatternKind::Struct { path, .. } => {
            !is_result_variant_path(path)
        }
        PatternKind::Path(p) => !is_result_variant_path(p),
        PatternKind::Ident { sub, .. } => sub
            .as_ref()
            .map(|p| ts_pattern_supported(p))
            .unwrap_or(true),
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().all(ts_pattern_supported)
        }
        PatternKind::Range { lo, hi, .. } => ts_pattern_supported(lo) && ts_pattern_supported(hi),
        PatternKind::Literal(_) | PatternKind::Wildcard | PatternKind::Rest => true,
    }
}

fn is_result_variant_path(path: &Path) -> bool {
    let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
    matches!(
        segs.as_slice(),
        ["Ok"] | ["Err"] | ["Result", "Ok"] | ["Result", "Err"]
    )
}

fn ts_expr_supported(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::Native(_) => true,
        ExprKind::Binary { lhs, rhs, .. } => ts_expr_supported(lhs) && ts_expr_supported(rhs),
        ExprKind::Unary { operand, .. } => ts_expr_supported(operand),
        ExprKind::Call { callee, args } => {
            ts_expr_supported(callee) && args.iter().all(ts_expr_supported)
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            ts_expr_supported(receiver) && args.iter().all(ts_expr_supported)
        }
        ExprKind::Field { base, .. } => ts_expr_supported(base),
        ExprKind::Index { base, index } => ts_expr_supported(base) && ts_expr_supported(index),
        ExprKind::Slice { base, range } => {
            ts_expr_supported(base)
                && range.lo.as_deref().map(ts_expr_supported).unwrap_or(true)
                && range.hi.as_deref().map(ts_expr_supported).unwrap_or(true)
        }
        ExprKind::Range(r) => {
            r.lo.as_deref().map(ts_expr_supported).unwrap_or(true)
                && r.hi.as_deref().map(ts_expr_supported).unwrap_or(true)
        }
        ExprKind::Try(inner) | ExprKind::Await(inner) => ts_expr_supported(inner),
        ExprKind::Cast { expr, .. } => ts_expr_supported(expr),
        ExprKind::Assign { lhs, rhs } | ExprKind::CompoundAssign { lhs, rhs, .. } => {
            ts_expr_supported(lhs) && ts_expr_supported(rhs)
        }
        ExprKind::Closure { .. } => false,
        ExprKind::If { cond, then, else_ } => {
            ts_expr_supported(cond)
                && ts_block_supported(then)
                && else_.as_deref().map(ts_expr_supported).unwrap_or(true)
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            ts_pattern_supported(pattern)
                && ts_expr_supported(expr)
                && ts_block_supported(then)
                && else_.as_deref().map(ts_expr_supported).unwrap_or(true)
        }
        ExprKind::Match { scrutinee, arms } => {
            ts_expr_supported(scrutinee)
                && arms.iter().all(|a| {
                    ts_pattern_supported(&a.pattern)
                        && a.guard.as_ref().map(ts_expr_supported).unwrap_or(true)
                        && ts_expr_supported(&a.body)
                })
        }
        ExprKind::Loop { body, .. }
        | ExprKind::While { body, .. }
        | ExprKind::WhileLet { body, .. }
        | ExprKind::For { body, .. } => ts_block_supported(body),
        ExprKind::Block(b) => ts_block_supported(b),
        ExprKind::AsyncBlock { body, .. } => ts_block_supported(body),
        ExprKind::Break { value, .. } => value.as_deref().map(ts_expr_supported).unwrap_or(true),
        ExprKind::Return(value) => value.as_deref().map(ts_expr_supported).unwrap_or(true),
        ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter().all(ts_expr_supported),
        ExprKind::ArrayRepeat { elem, count } => {
            ts_expr_supported(elem) && ts_expr_supported(count)
        }
        ExprKind::Struct { fields, spread, .. } => {
            fields
                .iter()
                .all(|f| f.value.as_ref().map(ts_expr_supported).unwrap_or(true))
                && spread.as_deref().map(ts_expr_supported).unwrap_or(true)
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

/// 单函数回退：contract 桩（参数加 `_` 前缀满足 noUnusedParameters）。
fn ts_stub_fn(f: &FnDef) -> String {
    let ret = f
        .ret
        .as_ref()
        .map(|t| format!(": {}", ts_type(t)))
        .unwrap_or_else(|| ": void".into());
    let params = f
        .params
        .iter()
        .filter(|p| !matches!(p.kind, ParamKind::Self_(_)))
        .filter_map(|p| {
            let inner = match &p.kind {
                ParamKind::Pattern(pat) => match &pat.kind {
                    PatternKind::Ident { name, .. } => {
                        format!("_{}: {}", name.name, ts_type(&p.ty))
                    }
                    PatternKind::Wildcard => format!("_: {}", ts_type(&p.ty)),
                    _ => format!("_arg: {}", ts_type(&p.ty)),
                },
                ParamKind::Self_(_) => return None,
            };
            Some(inner)
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "export {}function {}({}){} {{\n  throw new Error(\n    'dhv: {} 未翻译 — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译',\n  );\n}}\n",
        if f.is_async { "async " } else { "" },
        ts_ident(&f.name.name),
        params,
        ret,
        f.name.name
    )
}

// ────────────────────────────────────────────────────────────────
// 语句块转译
// ────────────────────────────────────────────────────────────────

/// 名字是否在本块（含嵌套）被重新赋值（prefer-const：未重赋值用 const）
fn block_reassigns(block: &BlockExpr, name: &str) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Expr { expr, .. } => expr_reassigns(expr, name),
        Stmt::Let(l) => l
            .init
            .as_ref()
            .map(|e| expr_reassigns(e, name))
            .unwrap_or(false),
        Stmt::Item(_) | Stmt::Empty(_) => false,
    }) || block
        .tail
        .as_deref()
        .map(|e| expr_reassigns(e, name))
        .unwrap_or(false)
}

fn expr_reassigns(expr: &Expr, name: &str) -> bool {
    match &expr.kind {
        ExprKind::Assign { lhs, .. } | ExprKind::CompoundAssign { lhs, .. } => {
            matches!(&lhs.kind, ExprKind::Path(p) if p.is_ident(name)) || expr_reassigns(lhs, name)
        }
        ExprKind::If { cond, then, else_ } => {
            expr_reassigns(cond, name)
                || block_reassigns(then, name)
                || else_
                    .as_deref()
                    .map(|e| expr_reassigns(e, name))
                    .unwrap_or(false)
        }
        ExprKind::IfLet {
            expr, then, else_, ..
        } => {
            expr_reassigns(expr, name)
                || block_reassigns(then, name)
                || else_
                    .as_deref()
                    .map(|e| expr_reassigns(e, name))
                    .unwrap_or(false)
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_reassigns(scrutinee, name)
                || arms.iter().any(|a| {
                    a.guard
                        .as_ref()
                        .map(|g| expr_reassigns(g, name))
                        .unwrap_or(false)
                        || expr_reassigns(&a.body, name)
                })
        }
        ExprKind::Loop { body, .. }
        | ExprKind::While { body, .. }
        | ExprKind::WhileLet { body, .. }
        | ExprKind::For { body, .. } => block_reassigns(body, name),
        ExprKind::Block(b) => block_reassigns(b, name),
        ExprKind::Binary { lhs, rhs, .. } => expr_reassigns(lhs, name) || expr_reassigns(rhs, name),
        ExprKind::Unary { operand, .. } => expr_reassigns(operand, name),
        ExprKind::Call { callee, args } => {
            expr_reassigns(callee, name) || args.iter().any(|a| expr_reassigns(a, name))
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_reassigns(receiver, name) || args.iter().any(|a| expr_reassigns(a, name))
        }
        ExprKind::Field { base, .. } => expr_reassigns(base, name),
        ExprKind::Index { base, index } => {
            expr_reassigns(base, name) || expr_reassigns(index, name)
        }
        ExprKind::Slice { base, .. } => expr_reassigns(base, name),
        ExprKind::Try(inner) | ExprKind::Await(inner) => expr_reassigns(inner, name),
        ExprKind::Cast { expr, .. } => expr_reassigns(expr, name),
        ExprKind::Return(v) | ExprKind::Break { value: v, .. } => {
            v.as_ref().map(|e| expr_reassigns(e, name)).unwrap_or(false)
        }
        ExprKind::Tuple(items) | ExprKind::Array(items) => {
            items.iter().any(|e| expr_reassigns(e, name))
        }
        ExprKind::ArrayRepeat { elem, count } => {
            expr_reassigns(elem, name) || expr_reassigns(count, name)
        }
        ExprKind::Struct { fields, spread, .. } => {
            fields.iter().any(|f| {
                f.value
                    .as_ref()
                    .map(|e| expr_reassigns(e, name))
                    .unwrap_or(false)
            }) || spread
                .as_deref()
                .map(|e| expr_reassigns(e, name))
                .unwrap_or(false)
        }
        ExprKind::Native(_)
        | ExprKind::Literal(_)
        | ExprKind::Path(_)
        | ExprKind::Continue { .. } => false,
        ExprKind::Closure { body, .. } => expr_reassigns(body, name),
        ExprKind::AsyncBlock { body, .. } => block_reassigns(body, name),
        ExprKind::Range(r) => {
            r.lo.as_deref()
                .map(|e| expr_reassigns(e, name))
                .unwrap_or(false)
                || r.hi
                    .as_deref()
                    .map(|e| expr_reassigns(e, name))
                    .unwrap_or(false)
        }
        ExprKind::Macro { .. } => false,
    }
}

/// 转译语句块。has_ret: 函数声明了返回类型（尾表达式值语义）。
fn emit_block_ts(block: &BlockExpr, indent: usize, has_ret: bool) -> String {
    let pad = "  ".repeat(indent);
    let mut out = String::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let(l) => {
                let pat = ts_pattern(&l.pattern);
                let binding = match &l.pattern.kind {
                    PatternKind::Ident { name, .. } => Some(name.name.as_str()),
                    _ => None,
                };
                let keyword = if binding
                    .map(|n| block_reassigns(block, n))
                    .unwrap_or(l.mutable)
                {
                    "let"
                } else {
                    "const"
                };
                match &l.init {
                    Some(init) => {
                        out.push_str(&format!("{pad}{keyword} {pat} = {};\n", emit_expr_ts(init)))
                    }
                    None => out.push_str(&format!("{pad}let {pat}: any;\n")),
                }
            }
            Stmt::Expr { expr, .. } => {
                out.push_str(&emit_stmt_expr_ts(expr, &pad));
            }
            Stmt::Empty(_) => {}
            Stmt::Item(item) => {
                if let Item::MacroCall { path, args } = item {
                    let name = path.last().name.as_str();
                    if name == "println" || name == "print" {
                        out.push_str(&format!("{pad}{};\n", ts_print_macro(args)));
                        continue;
                    }
                }
                out.push_str(&format!("{pad}// 局部项（未投射）\n"));
            }
        }
    }
    if let Some(tail) = &block.tail {
        match &tail.kind {
            ExprKind::If { .. } => out.push_str(&emit_if_chain_ts(tail, &pad, has_ret)),
            ExprKind::Match { .. } => {
                out.push_str(&emit_match_stmt_ts(tail, &pad, has_ret));
            }
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. } => {
                out.push_str(&format!("{pad}{};\n", emit_expr_ts(tail)));
            }
            ExprKind::Loop { .. }
            | ExprKind::While { .. }
            | ExprKind::For { .. }
            | ExprKind::WhileLet { .. } => {
                out.push_str(&emit_stmt_expr_ts(tail, &pad));
            }
            _ => {
                if has_ret {
                    out.push_str(&format!("{pad}return {};\n", emit_expr_ts(tail)));
                } else {
                    out.push_str(&emit_stmt_expr_ts(tail, &pad));
                }
            }
        }
    }
    if out.is_empty() {
        out.push_str(&format!("{pad}// empty block\n"));
    }
    out
}

fn emit_stmt_expr_ts(expr: &Expr, pad: &str) -> String {
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => {
            let mut out = String::new();
            out.push_str(&format!("{}if ({}) {{\n", pad, emit_expr_ts(cond)));
            out.push_str(&emit_block_ts(then, pad.len() / 2 + 1, false));
            if let Some(els) = else_ {
                if let ExprKind::If { .. } = &els.kind {
                    out.push_str("} else ");
                    out.push_str(&emit_stmt_expr_ts(els, pad));
                } else {
                    out.push_str("} else {\n");
                    if let ExprKind::Block(b) = &els.kind {
                        out.push_str(&emit_block_ts(b, pad.len() / 2 + 1, false));
                    } else {
                        out.push_str(&format!("{}  {};\n", pad, emit_expr_ts(els)));
                    }
                    out.push_str(&format!("{}}}\n", pad));
                }
            } else {
                out.push_str(&format!("{}}}\n", pad));
            }
            out
        }
        ExprKind::Match { .. } => emit_match_stmt_ts(expr, pad, false),
        ExprKind::While { cond, body, .. } => {
            let mut out = String::new();
            out.push_str(&format!("{}while ({}) {{\n", pad, emit_expr_ts(cond)));
            out.push_str(&emit_block_ts(body, pad.len() / 2 + 1, false));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::WhileLet {
            pattern,
            expr,
            body,
            ..
        } => emit_while_let_ts(pattern, expr, body, pad),
        ExprKind::For {
            pattern,
            iter,
            body,
            ..
        } => {
            let mut out = String::new();
            let pat = ts_pattern(pattern);
            if let ExprKind::Range(r) = &iter.kind {
                let lo =
                    r.lo.as_deref()
                        .map(emit_expr_ts)
                        .unwrap_or_else(|| "0".into());
                let hi =
                    r.hi.as_deref()
                        .map(emit_expr_ts)
                        .unwrap_or_else(|| "Number.MAX_SAFE_INTEGER".into());
                let cmp = if r.inclusive { "<=" } else { "<" };
                out.push_str(&format!(
                    "{}for (let {} = {}; {} {} {}; {}++) {{\n",
                    pad, pat, lo, pat, cmp, hi, pat
                ));
            } else {
                out.push_str(&format!(
                    "{}for (const {} of {}) {{\n",
                    pad,
                    pat,
                    emit_expr_ts(iter)
                ));
            }
            out.push_str(&emit_block_ts(body, pad.len() / 2 + 1, false));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::Loop { body, .. } => {
            let mut out = String::new();
            out.push_str(&format!("{}while (true) {{\n", pad));
            out.push_str(&emit_block_ts(body, pad.len() / 2 + 1, false));
            out.push_str(&format!("{}}}\n", pad));
            out
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            let (cond, bindings) = ts_match_condition(pattern, emit_expr_ts(expr), true);
            let mut out = String::new();
            out.push_str(&format!("{}if ({}) {{\n", pad, cond));
            for b in bindings.iter().filter(|b| !b.trim().is_empty()) {
                out.push_str(&format!("{}  {b}\n", pad));
            }
            out.push_str(&emit_block_ts(then, pad.len() / 2 + 1, false));
            if let Some(els) = else_ {
                if let ExprKind::If { .. } = &els.kind {
                    out.push_str("} else ");
                    out.push_str(&emit_stmt_expr_ts(els, pad));
                } else {
                    out.push_str("} else {\n");
                    if let ExprKind::Block(b) = &els.kind {
                        out.push_str(&emit_block_ts(b, pad.len() / 2 + 1, false));
                    } else {
                        out.push_str(&format!("{}  {};\n", pad, emit_expr_ts(els)));
                    }
                    out.push_str(&format!("{}}}\n", pad));
                }
            } else {
                out.push_str(&format!("{}}}\n", pad));
            }
            out
        }
        ExprKind::Assign { .. } | ExprKind::CompoundAssign { .. } => {
            format!("{}{};\n", pad, emit_expr_ts(expr))
        }
        _ => format!("{}{};\n", pad, emit_expr_ts(expr)),
    }
}

/// 尾位置 if / if-let 链：各分支 return。
fn emit_if_chain_ts(expr: &Expr, pad: &str, as_return: bool) -> String {
    match &expr.kind {
        ExprKind::If { cond, then, else_ } => {
            let mut out = String::new();
            out.push_str(&format!("{}if ({}) {{\n", pad, emit_expr_ts(cond)));
            out.push_str(&emit_block_ts(then, pad.len() / 2 + 1, as_return));
            if let Some(els) = else_ {
                if let ExprKind::If { .. } = &els.kind {
                    out.push_str("} else ");
                    out.push_str(&emit_if_chain_ts(els, pad, as_return));
                } else {
                    out.push_str(pad);
                    out.push_str("} else {\n");
                    if let ExprKind::Block(b) = &els.kind {
                        out.push_str(&emit_block_ts(b, pad.len() / 2 + 1, as_return));
                    } else if as_return {
                        out.push_str(&format!("{}  return {};\n", pad, emit_expr_ts(els)));
                    } else {
                        out.push_str(&format!("{}  {};\n", pad, emit_expr_ts(els)));
                    }
                    out.push_str(&format!("{}}}\n", pad));
                }
            } else {
                out.push_str(&format!("{}}}\n", pad));
            }
            out
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            let (cond, bindings) = ts_match_condition(pattern, emit_expr_ts(expr), true);
            let mut out = String::new();
            out.push_str(&format!("{}if ({}) {{\n", pad, cond));
            for b in bindings.iter().filter(|b| !b.trim().is_empty()) {
                out.push_str(&format!("{}  {b}\n", pad));
            }
            out.push_str(&emit_block_ts(then, pad.len() / 2 + 1, as_return));
            if let Some(els) = else_ {
                if let ExprKind::If { .. } = &els.kind {
                    out.push_str("} else ");
                    out.push_str(&emit_if_chain_ts(els, pad, as_return));
                } else {
                    out.push_str(pad);
                    out.push_str("} else {\n");
                    if let ExprKind::Block(b) = &els.kind {
                        out.push_str(&emit_block_ts(b, pad.len() / 2 + 1, as_return));
                    } else if as_return {
                        out.push_str(&format!("{}  return {};\n", pad, emit_expr_ts(els)));
                    } else {
                        out.push_str(&format!("{}  {};\n", pad, emit_expr_ts(els)));
                    }
                    out.push_str(&format!("{}}}\n", pad));
                }
            } else {
                out.push_str(&format!("{}}}\n", pad));
            }
            out
        }
        _ => emit_stmt_expr_ts(expr, pad),
    }
}

fn emit_match_stmt_ts(expr: &Expr, pad: &str, as_return: bool) -> String {
    let ExprKind::Match { scrutinee, arms } = &expr.kind else {
        return String::new();
    };
    let discr = emit_expr_ts(scrutinee);
    let uses_kind = arms.iter().any(|a| pattern_has_variant(&a.pattern));
    let switch_val = if uses_kind {
        format!("{discr}.kind")
    } else {
        discr.clone()
    };
    let mut out = String::new();
    out.push_str(&format!("{}switch ({switch_val}) {{\n", pad));
    for arm in arms {
        let (_, bindings) = ts_match_condition(&arm.pattern, discr.clone(), false);
        let case = ts_case_label(&arm.pattern);
        out.push_str(&format!("{}  {case}: {{\n", pad));
        for b in bindings.iter().filter(|b| !b.trim().is_empty()) {
            out.push_str(&format!("{}    {b}\n", pad));
        }
        match &arm.body.kind {
            ExprKind::Block(b) => {
                out.push_str(&emit_block_ts(b, pad.len() / 2 + 2, as_return));
            }
            _ if as_return => {
                out.push_str(&format!("{}    return {};\n", pad, emit_expr_ts(&arm.body)));
            }
            _ => {
                out.push_str(&format!("{}    {};\n", pad, emit_expr_ts(&arm.body)));
            }
        }
        out.push_str(&format!("{}    break;\n", pad));
        out.push_str(&format!("{}  }}\n", pad));
    }
    out.push_str(&format!("{}}}\n", pad));
    out
}

/// switch 的 case 标签（判别值；非字面量模式用 `default` 兜底）。
fn ts_case_label(pat: &Pattern) -> String {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Ident { .. } | PatternKind::Rest => "default".into(),
        PatternKind::Literal(lit) => format!("case {}", ts_literal(lit)),
        PatternKind::Path(p) => format!("case '{}'", p.last().name),
        PatternKind::TupleStruct { path, .. } => format!("case '{}'", path.last().name),
        PatternKind::Struct { path, .. } => format!("case '{}'", path.last().name),
        PatternKind::Or(pats) => ts_case_label(pats.first().unwrap_or(pat)),
        PatternKind::Range { .. } | PatternKind::Tuple { .. } => "default".into(),
    }
}

fn emit_while_let_ts(pattern: &Pattern, scrutinee: &Expr, body: &BlockExpr, pad: &str) -> String {
    let scrut = emit_expr_ts(scrutinee);
    let simple = matches!(scrutinee.kind, ExprKind::Path(_));
    let mut out = String::new();
    out.push_str(&format!("{}while (true) {{\n", pad));
    let (cond, binding) = if let Some(bind) = some_pattern_bind(pattern) {
        if simple {
            (format!("{scrut} != null"), format!("{bind} = {scrut}"))
        } else {
            let tmp = "_wl_0";
            out.push_str(&format!("{}  const {tmp} = {scrut};\n", pad));
            (format!("{tmp} != null"), format!("{bind} = {tmp}"))
        }
    } else {
        // 其它模式（枚举变体）：用 kind 判别
        let (cond, binds) = ts_match_condition(pattern, scrut.clone(), true);
        let binding = binds.join(" ");
        (cond, binding)
    };
    out.push_str(&format!("{}  if (!({cond})) break;\n", pad));
    if !binding.is_empty() {
        out.push_str(&format!("{}  const {binding};\n", pad));
    }
    out.push_str(&emit_block_ts(body, pad.len() / 2 + 1, false));
    out.push_str(&format!("{}}}\n", pad));
    out
}

/// `Some(x)` → Some(x) 的绑定名（Option 在 TS 语义 = 裸值/ null）。
fn some_pattern_bind(pat: &Pattern) -> Option<String> {
    if let PatternKind::TupleStruct { path, elems, .. } = &pat.kind {
        let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
        let is_some = matches!(segs.as_slice(), ["Some"] | ["Option", "Some"]);
        if is_some && elems.len() == 1 {
            if let PatternKind::Ident { name, .. } = &elems[0].kind {
                return Some(name.name.clone());
            }
        }
    }
    None
}

// ────────────────────────────────────────────────────────────────
// 模式 → 条件 + 绑定
// ────────────────────────────────────────────────────────────────

fn pattern_has_variant(pat: &Pattern) -> bool {
    match &pat.kind {
        PatternKind::Path(p) => p.segments.len() >= 2,
        PatternKind::Struct { path, .. } | PatternKind::TupleStruct { path, .. } => {
            path.segments.len() >= 2 || !matches!(path.segments.as_slice(), [_])
        }
        PatternKind::Ident { sub, .. } => sub
            .as_ref()
            .map(|p| pattern_has_variant(p))
            .unwrap_or(false),
        PatternKind::Tuple { elems, .. } | PatternKind::Or(elems) => {
            elems.iter().any(pattern_has_variant)
        }
        PatternKind::Range { lo, hi, .. } => pattern_has_variant(lo) || pattern_has_variant(hi),
        PatternKind::Literal(_) | PatternKind::Wildcard | PatternKind::Rest => false,
    }
}

/// 生成 match / if-let 的条件与绑定。`if_let`：if-let 用 `scrut?.kind`（可选链）。
fn ts_match_condition(pat: &Pattern, scrutinee: String, if_let: bool) -> (String, Vec<String>) {
    match &pat.kind {
        PatternKind::Wildcard => ("true".into(), Vec::new()),
        PatternKind::Ident { name, sub, .. } => {
            let base = format!("const {} = {};", ts_ident(&name.name), scrutinee);
            match sub {
                Some(inner) => {
                    let (cond, binds) = ts_match_condition(inner, scrutinee, if_let);
                    let mut all = vec![base];
                    all.extend(binds);
                    (cond, all)
                }
                None => ("true".into(), vec![base]),
            }
        }
        PatternKind::Literal(lit) => (format!("{} === {}", scrutinee, ts_literal(lit)), Vec::new()),
        PatternKind::Path(p) => {
            let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
            if matches!(segs.as_slice(), ["None"] | ["Option", "None"]) {
                (format!("{scrutinee} == null"), Vec::new())
            } else if segs.len() >= 2 {
                let variant = segs[segs.len() - 1];
                let acc = if if_let {
                    format!("{scrutinee}?.kind")
                } else {
                    format!("{scrutinee}.kind")
                };
                (format!("{acc} === '{variant}'"), Vec::new())
            } else {
                (format!("{} === {}", scrutinee, ts_str(segs[0])), Vec::new())
            }
        }
        PatternKind::TupleStruct { path, elems, .. } => {
            let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
            if matches!(segs.as_slice(), ["Some"] | ["Option", "Some"]) && elems.len() == 1 {
                let mut binds = Vec::new();
                if let PatternKind::Ident { name, .. } = &elems[0].kind {
                    binds.push(format!("const {} = {};", ts_ident(&name.name), scrutinee));
                }
                return (format!("{scrutinee} != null"), binds);
            }
            let variant = segs.last().copied().unwrap_or("");
            let acc = if if_let {
                format!("{scrutinee}?.kind")
            } else {
                format!("{scrutinee}.kind")
            };
            let mut binds = Vec::new();
            for (i, e) in elems.iter().enumerate() {
                if let PatternKind::Ident { name, .. } = &e.kind {
                    binds.push(format!(
                        "const {} = {}.f{};",
                        ts_ident(&name.name),
                        scrutinee,
                        i
                    ));
                }
            }
            (format!("{acc} === '{variant}'"), binds)
        }
        PatternKind::Struct { path, fields, .. } => {
            let variant = path.last().name.clone();
            let acc = if if_let {
                format!("{scrutinee}?.kind")
            } else {
                format!("{scrutinee}.kind")
            };
            let mut binds = Vec::new();
            for f in fields {
                let fname = f.name.name.as_str();
                match f.pattern.as_ref().map(|p| &p.kind) {
                    Some(PatternKind::Ident { name, .. }) => binds.push(format!(
                        "const {} = {}.{};",
                        ts_ident(&name.name),
                        scrutinee,
                        fname
                    )),
                    Some(PatternKind::Wildcard) | None => binds.push(format!(
                        "const {} = {}.{};",
                        ts_ident(fname),
                        scrutinee,
                        fname
                    )),
                    _ => {}
                }
            }
            (format!("{acc} === '{variant}'"), binds)
        }
        PatternKind::Tuple { elems, .. } => {
            let mut binds = Vec::new();
            for (i, e) in elems.iter().enumerate() {
                if let PatternKind::Ident { name, .. } = &e.kind {
                    binds.push(format!(
                        "const {} = {}[{}];",
                        ts_ident(&name.name),
                        scrutinee,
                        i
                    ));
                }
            }
            (
                format!(
                    "Array.isArray({scrutinee}) && {scrutinee}.length === {}",
                    elems.len()
                ),
                binds,
            )
        }
        PatternKind::Or(pats) => {
            let conds: Vec<String> = pats
                .iter()
                .map(|p| ts_match_condition(p, scrutinee.clone(), if_let).0)
                .collect();
            (format!("({})", conds.join(" || ")), Vec::new())
        }
        PatternKind::Range { lo, hi, inclusive } => {
            let op = if *inclusive { "<=" } else { "<" };
            (
                format!(
                    "{} <= {} {} {}",
                    ts_pattern(lo),
                    scrutinee,
                    op,
                    ts_pattern(hi)
                ),
                Vec::new(),
            )
        }
        PatternKind::Rest => ("true".into(), Vec::new()),
    }
}

/// let / 参数位置的模式（无判别语义；用于 for-of 变量等）。
fn ts_pattern(pat: &Pattern) -> String {
    match &pat.kind {
        PatternKind::Ident { name, .. } => ts_ident(&name.name),
        PatternKind::Wildcard => "_".into(),
        PatternKind::Rest => "...rest".into(),
        PatternKind::Literal(lit) => ts_literal(lit),
        PatternKind::Path(p) => p.last().name.clone(),
        PatternKind::TupleStruct { path, elems, .. } => {
            format!(
                "{}_deconstruct([{}])",
                camel(&path.last().name),
                elems.iter().map(ts_pattern).collect::<Vec<_>>().join(", ")
            )
        }
        PatternKind::Struct { path, fields, .. } => format!(
            "{}_deconstruct({{ {} }})",
            camel(&path.last().name),
            fields
                .iter()
                .map(|f| {
                    let pat = f
                        .pattern
                        .as_ref()
                        .map(ts_pattern)
                        .unwrap_or_else(|| f.name.name.clone());
                    format!("{}: {pat}", f.name.name)
                })
                .collect::<Vec<_>>()
                .join(", ")
        ),
        PatternKind::Tuple { elems, .. } => format!(
            "[{}]",
            elems.iter().map(ts_pattern).collect::<Vec<_>>().join(", ")
        ),
        PatternKind::Or(pats) => pats.iter().map(ts_pattern).collect::<Vec<_>>().join(" | "),
        PatternKind::Range { lo, hi, inclusive } => {
            let op = if *inclusive { "<=" } else { "<" };
            format!("{} {} {}", ts_pattern(lo), op, ts_pattern(hi))
        }
    }
}

// ────────────────────────────────────────────────────────────────
// 表达式转译
// ────────────────────────────────────────────────────────────────

pub fn emit_expr_ts(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Literal(lit) => ts_literal(lit),
        ExprKind::Path(p) => {
            let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
            match segs.as_slice() {
                [] => String::new(),
                ["None"] | ["Option", "None"] => "null".into(),
                ["true"] => "true".into(),
                ["false"] => "false".into(),
                [name] => ts_ident(name),
                [.., last] => {
                    // 多段路径：枚举无负载变体 → 单例常量（Enum::Variant → VARIANT）
                    snake_upper(last)
                }
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            format!(
                "({} {} {})",
                emit_expr_ts(lhs),
                ts_binop(*op),
                emit_expr_ts(rhs)
            )
        }
        ExprKind::Unary { op, operand } => ts_unop(*op, &emit_expr_ts(operand)),
        ExprKind::Call { callee, args } => {
            // 内建构造：Some/None/Ok/Err、String::from、容器 new
            if let ExprKind::Path(p) = &callee.kind {
                let segs: Vec<&str> = p.segments.iter().map(|s| s.name.as_str()).collect();
                if matches!(segs.as_slice(), ["Some"] | ["Option", "Some"]) && args.len() == 1 {
                    return emit_expr_ts(&args[0]);
                }
                if matches!(segs.as_slice(), ["None"] | ["Option", "None"]) && args.is_empty() {
                    return "null".into();
                }
                if matches!(segs.as_slice(), ["Ok"] | ["Result", "Ok"]) && args.len() == 1 {
                    return emit_expr_ts(&args[0]);
                }
                if matches!(segs.as_slice(), ["Err"] | ["Result", "Err"]) && args.len() == 1 {
                    return format!("new Error(String({}))", emit_expr_ts(&args[0]));
                }
                if segs.len() >= 2 && args.is_empty() {
                    let (head, tail) = (segs[segs.len() - 2], segs[segs.len() - 1]);
                    if (head == "HashMap" || head == "BTreeMap") && tail == "new" {
                        return "new Map()".into();
                    }
                    if (head == "HashSet" || head == "BTreeSet") && tail == "new" {
                        return "new Set()".into();
                    }
                    if (head == "Vec" || head == "VecDeque") && tail == "new" {
                        return "[]".into();
                    }
                    if head == "String" && tail == "new" {
                        return "''".into();
                    }
                }
                if segs.len() == 2 && segs[0] == "String" && segs[1] == "from" && args.len() == 1 {
                    return format!("String({})", emit_expr_ts(&args[0]));
                }
                // 用户类型关联函数 `T::new(...)` → 工厂 `T(...)`
                if segs.len() == 2 && segs[1] == "new" {
                    let args_s = args
                        .iter()
                        .map(|a| strip_outer(&emit_expr_ts(a)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return format!("{}({args_s})", camel(segs[0]));
                }
                // 枚举 tuple/struct 变体构造 `Enum::Variant(…)` → 变体工厂
                if segs.len() >= 2 {
                    let args_s = args
                        .iter()
                        .map(|a| strip_outer(&emit_expr_ts(a)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return format!("{}({args_s})", segs[segs.len() - 1]);
                }
            }
            let args_s = args
                .iter()
                .map(|a| strip_outer(&emit_expr_ts(a)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{}({args_s})", emit_expr_ts(callee))
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => ts_method_expr(receiver, &method.name, args),
        ExprKind::Field { base, field } => {
            let f = match field {
                FieldIndex::Named(id) => id.name.clone(),
                FieldIndex::Index(i, _) => format!("f{i}"),
            };
            format!("{}.{}", emit_expr_ts(base), f)
        }
        ExprKind::Index { base, index } => {
            format!("{}[{}]", emit_expr_ts(base), emit_expr_ts(index))
        }
        ExprKind::Slice { base, range } => {
            let base_str = emit_expr_ts(base);
            let lo = range.lo.as_deref().map(emit_expr_ts).unwrap_or_default();
            let hi = range.hi.as_deref().map(emit_expr_ts).unwrap_or_default();
            if range.inclusive {
                if lo.is_empty() {
                    format!("{base_str}.slice(0, {} + 1)", hi)
                } else if hi.is_empty() {
                    format!("{base_str}.slice({lo})")
                } else {
                    format!("{base_str}.slice({lo}, {hi} + 1)")
                }
            } else {
                format!("{base_str}.slice({lo}, {hi})")
            }
        }
        ExprKind::Range(r) => {
            let lo =
                r.lo.as_deref()
                    .map(emit_expr_ts)
                    .unwrap_or_else(|| "0".into());
            let Some(hi) = r.hi.as_deref().map(emit_expr_ts) else {
                return format!("/* open range from {lo} */[]");
            };
            if r.inclusive {
                format!("Array.from({{ length: {hi} - {lo} + 1 }}, (_, i) => {lo} + i)")
            } else {
                format!("Array.from({{ length: {hi} - {lo} }}, (_, i) => {lo} + i)")
            }
        }
        ExprKind::Assign { lhs, rhs } => {
            format!(
                "{} = {}",
                emit_expr_ts(lhs),
                strip_outer(&emit_expr_ts(rhs))
            )
        }
        ExprKind::CompoundAssign { op, lhs, rhs } => {
            format!(
                "{} {}= {}",
                emit_expr_ts(lhs),
                ts_binop(*op),
                strip_outer(&emit_expr_ts(rhs))
            )
        }
        ExprKind::If { cond, then, else_ } => {
            let then_val = block_tail_ts(then);
            let else_val = else_
                .as_ref()
                .map(|els| {
                    if let ExprKind::Block(b) = &els.kind {
                        block_tail_ts(b)
                    } else {
                        emit_expr_ts(els)
                    }
                })
                .unwrap_or_else(|| "undefined".into());
            format!("({} ? {} : {})", emit_expr_ts(cond), then_val, else_val)
        }
        ExprKind::IfLet {
            pattern,
            expr,
            then,
            else_,
        } => {
            let (cond, bindings) = ts_match_condition(pattern, emit_expr_ts(expr), true);
            let then_val = block_tail_ts(then);
            let else_val = else_
                .as_ref()
                .map(|els| {
                    if let ExprKind::Block(b) = &els.kind {
                        block_tail_ts(b)
                    } else {
                        emit_expr_ts(els)
                    }
                })
                .unwrap_or_else(|| "undefined".into());
            if bindings.is_empty() {
                format!("(({cond}) ? {then_val} : {else_val})")
            } else {
                format!(
                    "((() => {{ if ({cond}) {{ {}; return {then_val}; }} return {else_val}; }})())",
                    bindings.join(" ")
                )
            }
        }
        ExprKind::Match { scrutinee, .. } => {
            format!(
                "(() => {{ switch ({}) {{ /* match expression */ }} return undefined; }})()",
                emit_expr_ts(scrutinee)
            )
        }
        ExprKind::Loop { body, .. } => {
            format!(
                "(() => {{ while (true) {{ {} }} }})()",
                emit_block_ts(body, 0, false).trim()
            )
        }
        ExprKind::While { cond, body, .. } => {
            format!(
                "(() => {{ while ({}) {{ {} }} }})()",
                emit_expr_ts(cond),
                emit_block_ts(body, 0, false).trim()
            )
        }
        ExprKind::WhileLet { .. } => "undefined /* while-let expression */".into(),
        ExprKind::For { .. } => "undefined /* for expression */".into(),
        ExprKind::Closure {
            params,
            body,
            is_async,
            ..
        } => {
            let async_str = if *is_async { "async " } else { "" };
            let names: Vec<String> = params
                .iter()
                .map(|p| match &p.kind {
                    ParamKind::Pattern(pat) => match &pat.kind {
                        PatternKind::Ident { name, .. } => ts_ident(&name.name),
                        PatternKind::Wildcard => "_".into(),
                        _ => "arg".into(),
                    },
                    ParamKind::Self_(_) => "this".into(),
                })
                .collect();
            format!(
                "{async_str}({}) => {}",
                names.join(", "),
                emit_expr_ts(body)
            )
        }
        ExprKind::Return(val) => match val {
            Some(v) => format!("return {}", emit_expr_ts(v)),
            None => "return".into(),
        },
        ExprKind::Break { label, value } => {
            let label_str = label
                .as_ref()
                .map(|l| format!("{} ", l.name))
                .unwrap_or_default();
            match value {
                Some(v) => format!("break {label_str}/* value: {} */", emit_expr_ts(v)),
                None => format!("break {label_str}"),
            }
        }
        ExprKind::Continue { label } => {
            let label_str = label
                .as_ref()
                .map(|l| format!("{} ", l.name))
                .unwrap_or_default();
            format!("continue {label_str}")
        }
        ExprKind::Block(b) => {
            let tail = b
                .tail
                .as_deref()
                .map(emit_expr_ts)
                .unwrap_or_else(|| "undefined".into());
            let stmts = b
                .stmts
                .iter()
                .map(|s| match s {
                    Stmt::Let(l) => {
                        let pat = ts_pattern(&l.pattern);
                        match &l.init {
                            Some(init) => {
                                format!("const {pat} = {}; ", emit_expr_ts(init))
                            }
                            None => String::new(),
                        }
                    }
                    Stmt::Expr { expr, .. } => format!("{}; ", emit_expr_ts(expr)),
                    Stmt::Empty(_) => String::new(),
                    Stmt::Item(_) => "// item; ".into(),
                })
                .collect::<String>();
            format!("(() => {{ {stmts}return {tail}; }})()")
        }
        ExprKind::AsyncBlock { body, .. } => {
            let tail = body
                .tail
                .as_deref()
                .map(emit_expr_ts)
                .unwrap_or_else(|| "undefined".into());
            format!(
                "(async () => {{ {} return {tail}; }})()",
                body.stmts
                    .iter()
                    .map(|s| match s {
                        Stmt::Let(l) => match &l.init {
                            Some(init) => {
                                format!(
                                    "const {} = {}; ",
                                    ts_pattern(&l.pattern),
                                    emit_expr_ts(init)
                                )
                            }
                            None => String::new(),
                        },
                        Stmt::Expr { expr, .. } => format!("{}; ", emit_expr_ts(expr)),
                        Stmt::Empty(_) => String::new(),
                        Stmt::Item(_) => "// item; ".into(),
                    })
                    .collect::<String>()
            )
        }
        ExprKind::Array(elems) => format!(
            "[{}]",
            elems
                .iter()
                .map(|e| strip_outer(&emit_expr_ts(e)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ExprKind::ArrayRepeat { elem, count } => format!(
            "Array.from({{ length: {} }}, () => {})",
            emit_expr_ts(count),
            emit_expr_ts(elem)
        ),
        ExprKind::Struct {
            path,
            fields,
            spread,
        } => {
            let segs: Vec<&str> = path.segments.iter().map(|s| s.name.as_str()).collect();
            let is_variant = segs.len() >= 2;
            let mut parts = Vec::new();
            if is_variant {
                parts.push(format!("kind: '{}'", segs[segs.len() - 1]));
            }
            for f in fields {
                let fname = match &f.name {
                    FieldIndex::Named(id) => id.name.clone(),
                    FieldIndex::Index(i, _) => format!("f{i}"),
                };
                let val = f
                    .value
                    .as_ref()
                    .map(emit_expr_ts)
                    .unwrap_or_else(|| fname.clone());
                parts.push(format!("{fname}: {val}"));
            }
            if let Some(spread) = spread {
                parts.push(format!("...{}", emit_expr_ts(spread)));
            }
            format!("{{ {} }}", parts.join(", "))
        }
        ExprKind::Tuple(elems) => {
            if elems.len() == 1 {
                format!("[{}] as const", emit_expr_ts(&elems[0]))
            } else {
                format!(
                    "[{}] as const",
                    elems
                        .iter()
                        .map(emit_expr_ts)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        ExprKind::Await(inner) => format!("await {}", emit_expr_ts(inner)),
        ExprKind::Try(inner) => emit_expr_ts(inner),
        ExprKind::Cast { expr, ty } => {
            let target = ts_type(ty);
            match target.as_str() {
                "number" => format!("Number({})", emit_expr_ts(expr)),
                "string" => format!("String({})", emit_expr_ts(expr)),
                "boolean" => format!("Boolean({})", emit_expr_ts(expr)),
                other => format!("{} as {}", emit_expr_ts(expr), other),
            }
        }
        ExprKind::Native(nb) => nb.code.trim().to_string(),
        ExprKind::Macro { path, args } => {
            let name = path.last().name.as_str();
            if name == "format" {
                return ts_format_macro(args);
            }
            if name == "println" || name == "print" {
                return ts_print_macro(args);
            }
            if name == "vec" {
                return ts_vec_macro(args);
            }
            format!("{}_macro()", camel(name))
        }
    }
}

fn block_tail_ts(block: &BlockExpr) -> String {
    block
        .tail
        .as_deref()
        .map(emit_expr_ts)
        .unwrap_or_else(|| "undefined".into())
}

/// 方法调用映射（与 dhv-ts body.ts 的 python/typescript 方法表同口径的必要子集）。
fn ts_method_expr(receiver: &Expr, method: &str, args: &[Expr]) -> String {
    let recv = emit_expr_ts(receiver);
    let arg_list = args
        .iter()
        .map(|a| strip_outer(&emit_expr_ts(a)))
        .collect::<Vec<_>>()
        .join(", ");
    match method {
        "to_string" | "to_str" => format!("String({recv})"),
        "len" | "length" => format!("_dhvLen({recv})"),
        "push" | "push_back" | "push_front" => format!("{recv}.push({arg_list})"),
        "pop" => format!("_dhvPop({recv})"),
        "contains" => format!("{recv}.includes({arg_list})"),
        "clone" => format!("_dhvClone({recv})"),
        "iter" | "into_iter" | "as_str" | "as_ref" => recv,
        "is_empty" => format!("_dhvLen({recv}) === 0"),
        "is_some" => format!("({recv} != null)"),
        "is_none" => format!("({recv} == null)"),
        "unwrap" => format!("_dhvUnwrap({recv})"),
        "expect" => format!("_dhvExpect({recv}, {arg_list})"),
        "unwrap_or" => format!("({recv} ?? {arg_list})"),
        "unwrap_or_else" => format!("_dhvUnwrapOrElse({recv}, {arg_list})"),
        "unwrap_or_default" => format!("({recv} ?? undefined)"),
        "and_then" => format!("_dhvAndThen({recv}, {arg_list})"),
        "filter" => format!("_dhvFilter({recv}, {arg_list})"),
        "get" => format!("{recv}.get({arg_list})"),
        "insert" => format!("{recv}.set({arg_list})"),
        "remove" => format!("_dhvRemove({recv}, {arg_list})"),
        "keys" => format!("[...{recv}.keys()]"),
        "values" => format!("[...{recv}.values()]"),
        "entries" => format!("[...{recv}.entries()]"),
        "collect" => format!("[...{recv}]"),
        "join" => format!("{recv}.join({arg_list})"),
        "trim" => format!("{recv}.trim()"),
        "starts_with" => format!("{recv}.startsWith({arg_list})"),
        "ends_with" => format!("{recv}.endsWith({arg_list})"),
        "replace" => format!("{recv}.replaceAll({arg_list})"),
        "split" => format!("{recv}.split({arg_list})"),
        "parse" | "parse_int" => format!("_dhvParseInt({recv}, 'i64')"),
        "parse_float" => format!("_dhvParseFloat({recv})"),
        "to_lowercase" => format!("{recv}.toLowerCase()"),
        "to_uppercase" => format!("{recv}.toUpperCase()"),
        "abs" => format!("Math.abs({recv})"),
        "ceil" => format!("Math.ceil({recv})"),
        "floor" => format!("Math.floor({recv})"),
        "round" => format!("Math.round({recv})"),
        "min" => format!("Math.min({recv}, {arg_list})"),
        "max" => format!("Math.max({recv}, {arg_list})"),
        "first" => format!("({recv}.length > 0 ? {recv}[0] : null)"),
        "last" => format!("({recv}.length > 0 ? {recv}[{recv}.length - 1] : null)"),
        "sort" => format!("{recv}.sort()"),
        "reverse" => format!("[...{recv}].reverse()"),
        "map" => format!("{recv}.map({arg_list})"),
        "for_each" => format!("{recv}.forEach({arg_list})"),
        "all" => format!("{recv}.every({arg_list})"),
        "any" => format!("{recv}.some({arg_list})"),
        "find" => format!("{recv}.find({arg_list})"),
        "fold" => format!("{recv}.reduce({arg_list})"),
        "clear" => format!("{recv}.clear()"),
        "to_vec" => format!("[...{recv}]"),
        "chars" => format!("[...{recv}]"),
        "char_at" => format!("{recv}.charAt({arg_list})"),
        "retain" => format!("{recv}.filter({arg_list})"),
        other => format!("{recv}.{other}({arg_list})"),
    }
}

fn ts_binop(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Eq => "===",
        BinaryOp::Ne => "!==",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        _ => op.as_str(),
    }
}

fn ts_unop(op: UnaryOp, operand: &str) -> String {
    match op {
        UnaryOp::Not => format!("!{operand}"),
        UnaryOp::Neg => format!("-{operand}"),
        UnaryOp::Ref | UnaryOp::RefMut | UnaryOp::Deref => operand.to_string(),
    }
}

fn ts_literal(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => ts_str(value),
        LiteralKind::Bool(b) => b.to_string(),
        LiteralKind::Int { value, .. } => value.to_string(),
        LiteralKind::Float { value, .. } => {
            let s = value.to_string();
            if s.contains('.') || s.contains('e') || s.contains('E') {
                s
            } else {
                format!("{s}.0")
            }
        }
        LiteralKind::Char(c) => ts_str(&c.to_string()),
    }
}

/// 顶层括号剥离（避免 prettier 之外的双层括号；不剥元组）。
fn strip_outer(s: &str) -> String {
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

// ────────────────────────────────────────────────────────────────
// 宏
// ────────────────────────────────────────────────────────────────

fn ts_format_macro(args: &MacroArgs) -> String {
    let mut template: Option<String> = None;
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
                template = Some(literal_str_value(l));
                seen_template = true;
            }
            other => cur.push(other.clone()),
        }
    }
    if !cur.is_empty() {
        arg_groups.push(cur);
    }
    let Some(tpl) = template else {
        return "''".into();
    };
    let arg_texts: Vec<String> = arg_groups
        .iter()
        .map(|g| format!("_dhvStr({})", ts_token_expr(g)))
        .collect();
    let (body, placeholders) = format_template(&tpl, &arg_texts, "${");
    if placeholders == 0 {
        // 无占位 → 普通单引号串：拿解码后的模板只做花括号还原，再整体过 ts_str。
        // 不能拿 body 再过一遍 ts_str —— body 已按模板字面量口径转义过，会二次转义
        ts_str(&plain_template(&tpl))
    } else {
        format!("`{body}`")
    }
}

fn ts_print_macro(args: &MacroArgs) -> String {
    let inner = ts_format_macro(args);
    format!("console.log({inner})")
}

fn ts_vec_macro(args: &MacroArgs) -> String {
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
        let elem = ts_token_expr(&toks[..i]);
        let count = ts_token_expr(&toks[i + 1..]);
        return format!("Array.from({{ length: {count} }}, () => {elem})");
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
    let items: Vec<String> = groups.iter().map(|g| ts_token_expr(g)).collect();
    format!("[{}]", items.join(", "))
}

/// 宏实参 token → TS 表达式文本（识别 `x.len()` / `String::from(x)` / 字段链）。
fn ts_token_expr(tokens: &[TokenTree]) -> String {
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
                    "len" => return format!("_dhvLen({})", ts_ident(recv)),
                    "to_string" | "to_str" => return format!("String({})", ts_ident(recv)),
                    "clone" => return format!("_dhvClone({})", ts_ident(recv)),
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
                            return literal_str_value(l);
                        }
                    }
                }
                return format!("String({})", ts_token_expr(inner));
            }
        }
    }
    let mut out = String::new();
    // `A::B` 的首段是类型命名空间 —— 变体工厂 / 无负载变体常量都在模块顶层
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
                    let rendered = ts_ident(s);
                    out.push_str(&rendered);
                    prev_was_path_sep = false;
                }
                Token::Literal(l) => {
                    if matches!(l.kind, LiteralKind::Str { .. }) {
                        out.push_str(&ts_str(&literal_str_value(l)));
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
                out.push_str(&ts_token_expr(inner));
                out.push_str(close);
            }
        }
    }
    out
}

fn literal_str_value(lit: &Literal) -> String {
    match &lit.kind {
        LiteralKind::Str { value, .. } => value.clone(),
        _ => lit.raw.clone(),
    }
}

/// 模板两遍扫描：`{}` 占位 + `{{`/`}}` 转义。返回（文本, 占位数）。
/// `placeholder_prefix` 为 "${"（TS 模板）或 "{"（python f-string 由调用方自行拼）。
fn format_template(template: &str, args: &[String], placeholder_prefix: &str) -> (String, usize) {
    let mut body = String::new();
    let mut placeholders = 0usize;
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '{' if next == Some('{') => {
                body.push('{');
                i += 2;
            }
            '}' if next == Some('}') => {
                body.push('}');
                i += 2;
            }
            '{' if next == Some('}') => {
                if placeholders < args.len() {
                    if placeholder_prefix == "${" {
                        body.push_str("${");
                    } else {
                        body.push('{');
                    }
                    body.push_str(&args[placeholders]);
                    body.push('}');
                    placeholders += 1;
                } else {
                    body.push_str("{}");
                }
                i += 2;
            }
            '`' if placeholder_prefix == "${" => {
                body.push_str("\\`");
                i += 1;
            }
            '$' if placeholder_prefix == "${" => {
                body.push_str("\\$");
                i += 1;
            }
            // 模板字面量里反斜杠是转义序列的起点：解码后的 `C:\tmp` 必须折回 `C:\\tmp`
            // （否则 `\t` 被目标语言解释成制表符，`\u` / `\x` 这类直接语法错）
            '\\' if placeholder_prefix == "${" => {
                body.push_str("\\\\");
                i += 1;
            }
            // 换行 / 回车折成转义序列：裸换行在模板里合法，但生成物不该被拆成多行
            '\n' | '\r' if placeholder_prefix == "${" => {
                body.push_str(if c == '\n' { "\\n" } else { "\\r" });
                i += 1;
            }
            _ => {
                body.push(c);
                i += 1;
            }
        }
    }
    (body, placeholders)
}

/// 模板的花括号还原（`{{` → `{`，`}}` → `}`），不做任何转义 —— 给普通字符串形态用。
fn plain_template(template: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if (c == '{' || c == '}') && chars.peek() == Some(&c) {
            chars.next();
        }
        out.push(c);
    }
    out
}
