// ============================================================================
// dhv-ts/src/backends/emit.ts — 投射编排器（总纲 §4/§5 的运行级实现）
// ----------------------------------------------------------------------------
// 遍历全程序 project{} 声明 → 按 (物理路径, 语言) 聚合逻辑项 → 调 decls 打印器
// 生成代码 / interp 渲染静态资源 → 写盘 + manifest.json + 交叉语法校验（Lint 第 2 层）
// ============================================================================

import * as fs from 'node:fs';
import * as path from 'node:path';
import * as A from '../ast';
import { LoadedProgram } from '../linker';
import { Interp } from '../interp';
import { getLang, isStaticLangId, codegenTier } from './registry';
import {
  emitFile,
  emitTypeDeclOnly,
  haskellModuleName,
  ProjectedItem,
  EmitCtx,
  camel,
} from './decls';
import { validateGeneratedFile, validateStaticGeneratedFile } from './validate';
import { escapeRegExp } from './escape';
import { FormatMode, FormatOutcome, formatAll } from './format';
import { ident } from './body';
import { VERSION } from '../version';

// ---------------------------------------------------------------------------
// 跨文件类型依赖解析（总纲 §4 物理层：投射产物之间的类型可见性）
// ---------------------------------------------------------------------------
// 机制：遍历每个投射项的 AST，收集引用的用户类型名；若该类型被投射到同语言的
// 另一个物理文件，则按目标语言的导入机制接线：
//   python  → from <stem> import A, B          （同目录平铺导入）
//   ts/js   → import { A, B } from './<rel>'   （相对路径）
//   rust    → use crate::<stem>::{A, B};       （模块组装约定）
//   go      → 无需导入（全部产物同包 hsl）
//   cpp     → 内联类型声明（ODR 兼容：与源文件定义逐字一致，多 TU 安全）
// 其余（contract 级）不接线 —— 函数体本就是围栏，签名类型名由契约纪律保障。

/** 走访一个项，收集其引用的全部用户类型名（类型路径根 + 多段路径表达式首段） */
function collectTypeRefs(item: A.Item, out: Set<string>): void {
  const walkType = (t?: A.HType): void => {
    if (!t) return;
    switch (t.kind) {
      case 'path':
        out.add(t.segs[0]!);
        for (const a of t.args ?? []) walkType(a);
        break;
      case 'ref':
      case 'paren':
        walkType(t.inner);
        break;
      case 'tuple':
        for (const i of t.items) walkType(i);
        break;
      case 'array':
      case 'slice':
        walkType(t.elem);
        break;
      case 'fnptr':
        for (const p of t.params) walkType(p);
        walkType(t.ret);
        break;
      case 'dyn':
      case 'implt':
        for (const b of t.bounds) out.add(b);
        break;
      default:
        break;
    }
  };
  const walkExpr = (e?: A.Expr): void => {
    if (!e) return;
    switch (e.kind) {
      case 'path':
        if (e.segs.length >= 2) out.add(e.segs[0]!);
        break;
      case 'binary':
        walkExpr(e.lhs);
        walkExpr(e.rhs);
        break;
      case 'unary':
        walkExpr(e.operand);
        break;
      case 'assign':
        walkExpr(e.target);
        walkExpr(e.value);
        break;
      case 'call':
        walkExpr(e.callee);
        for (const a of e.args) walkExpr(a);
        break;
      case 'method':
        walkExpr(e.recv);
        for (const a of e.args) walkExpr(a);
        for (const g of e.generics ?? []) walkType(g);
        break;
      case 'field':
        walkExpr(e.recv);
        break;
      case 'index':
        walkExpr(e.recv);
        walkExpr(e.index);
        break;
      case 'slice':
        walkExpr(e.recv);
        walkExpr(e.lo);
        walkExpr(e.hi);
        break;
      case 'range':
        walkExpr(e.lo);
        walkExpr(e.hi);
        break;
      case 'try':
      case 'await':
        walkExpr(e.expr);
        break;
      case 'cast':
        walkExpr(e.expr);
        walkType(e.ty);
        break;
      case 'tuple':
        for (const i of e.items) walkExpr(i);
        break;
      case 'array':
        for (const i of e.items) walkExpr(i);
        break;
      case 'arrayrep':
        walkExpr(e.value);
        walkExpr(e.count);
        break;
      case 'struct':
        out.add(e.segs[0]!);
        for (const f of e.fields) walkExpr(f.value ?? f.base);
        break;
      case 'closure':
        for (const p of e.params) {
          walkPat(p.pat);
          walkType(p.ty);
        }
        walkType(e.ret);
        walkExpr(e.body);
        break;
      case 'if':
        walkExpr(e.cond);
        walkExpr(e.then);
        walkExpr(e.els);
        break;
      case 'iflet':
        walkPat(e.pat);
        walkExpr(e.expr);
        walkExpr(e.then);
        walkExpr(e.els);
        break;
      case 'match':
        walkExpr(e.expr);
        for (const arm of e.arms) {
          walkPat(arm.pattern);
          walkExpr(arm.guard);
          walkExpr(arm.body);
        }
        break;
      case 'block':
      case 'asyncblock':
        for (const s of e.stmts) walkStmt(s);
        break;
      case 'loop':
        walkExpr(e.body);
        break;
      case 'while':
        walkExpr(e.cond);
        walkExpr(e.body);
        break;
      case 'whilelet':
        walkPat(e.pat);
        walkExpr(e.expr);
        walkExpr(e.body);
        break;
      case 'for':
        walkPat(e.pat);
        walkExpr(e.iter);
        walkExpr(e.body);
        break;
      case 'break':
        walkExpr(e.value);
        break;
      case 'return':
        walkExpr(e.value);
        break;
      case 'macro':
        // 宏树只收集多段路径 token（如 Action::CallTool）
        walkTokenTree(e.tree, out);
        break;
      case 'native':
      case 'unit':
        break;
      default:
        break;
    }
  };
  const walkTokenTree = (t: A.TokenTree, acc: Set<string>): void => {
    if (t.t === 'tok') return;
    const toks = t.items;
    for (let i = 0; i < toks.length; i++) {
      const cur = toks[i]!;
      if (cur.t === 'tok' && cur.tok.kind === 'ident' && i + 2 < toks.length) {
        const sep = toks[i + 1]!;
        const nxt = toks[i + 2]!;
        if (
          sep.t === 'tok' &&
          sep.tok.text === '::' &&
          nxt.t === 'tok' &&
          nxt.tok.kind === 'ident'
        ) {
          acc.add(cur.tok.text);
        }
      }
      // v0.2.51：宏实参内的结构体字面量（`Quantity {`）—— 此前宏树只收集
      // 两段路径，vec![...] / format! 实参里的结构体构造完全不接线。
      // 注意：`{...}` 在宏树中是 delim 节点（open='{'），不是 punct token
      if (cur.t === 'tok' && cur.tok.kind === 'ident') {
        const nxt = toks[i + 1];
        if (nxt && nxt.t === 'delim' && nxt.open === '{') {
          acc.add(cur.tok.text);
        }
      }
      if (cur.t === 'delim') {
        walkTokenTree(cur, acc);
      }
    }
  };
  const walkPat = (p?: A.Pattern): void => {
    if (!p) return;
    switch (p.kind) {
      case 'path':
        if (p.segs.length >= 2) out.add(p.segs[0]!);
        break;
      case 'binding':
        walkPat(p.sub);
        break;
      case 'tuple':
        for (const i of p.items) walkPat(i);
        break;
      case 'struct':
        if (p.segs.length >= 1) out.add(p.segs[0]!);
        for (const f of p.fields) walkPat(f.pat);
        break;
      case 'or':
        for (const a of p.alts) walkPat(a);
        break;
      case 'range':
        walkPat(p.lo);
        walkPat(p.hi);
        break;
      default:
        break;
    }
  };
  const walkFn = (f: A.FnDef): void => {
    for (const p of f.params) {
      walkPat(p.pat);
      walkType(p.ty);
    }
    walkType(f.ret);
    for (const s of f.body ?? []) walkStmt(s);
  };
  const walkStmt = (s: A.Stmt): void => {
    switch (s.kind) {
      case 'let':
        walkPat(s.pat);
        walkType(s.ty);
        walkExpr(s.init);
        break;
      case 'expr':
        walkExpr(s.expr);
        break;
      case 'item':
        walkItem(s.item);
        break;
      default:
        break;
    }
  };
  const walkItem = (it: A.Item): void => {
    switch (it.kind) {
      case 'struct':
        for (const f of it.fields) walkType(f.ty);
        for (const t of it.tupleFields ?? []) walkType(t);
        break;
      case 'enum':
        for (const v of it.variants) {
          if (v.fields) {
            if ('named' in v.fields) for (const f of v.fields.named) walkType(f.ty);
            else for (const t of v.fields.tuple) walkType(t);
          }
        }
        break;
      case 'trait':
        for (const ti of it.items) {
          if (ti.fn) walkFn(ti.fn);
          walkType(ti.ty);
          walkExpr(ti.value);
        }
        break;
      case 'impl':
        if (it.traitSegs?.length) out.add(it.traitSegs[0]!);
        out.add(it.typeName);
        for (const t of it.traitArgs ?? []) walkType(t);
        for (const m of it.methods) walkFn(m);
        break;
      case 'fn':
        walkFn(it.fn);
        break;
      case 'const':
        walkType(it.ty);
        walkExpr(it.value);
        break;
      case 'typealias':
        walkType(it.value);
        break;
      case 'graph':
        // graph 脚手架（monolith/microkernel）为通用插件注册表/循环骨架 ——
        // 不活体引用类型（类型名只出现在 HSL 镜像注释里），不参与依赖接线
        break;
      default:
        break;
    }
  };
  walkItem(item);
}

/**
 * v0.2.51 新增：收集项内对**程序级函数/常量**的单段引用，以及**用户枚举变体**
 * 的两段引用（构造/模式匹配位置）。与 collectTypeRefs（多段路径=类型命名
 * 空间）互补：函数调用 `normalize(...)`、常量引用 `G`、变体构造
 * `Verdict::Blocked {...}` 与变体模式在 python/ts 后端都展平为跨文件裸名
 * （Blocked / FormulaOk），此前的类型接线只导入了枚举容器类本身 ——
 * 生成物运行时 NameError。rust 后端保持 Enum::Variant 限定路径，无需接线。
 */
function collectCallableRefs(
  item: A.Item,
  programCallables: Set<string>,
  knownEnums: Map<string, Array<{ name: string; unit: boolean }>>,
  fnRefs: Set<string>,
  variantRefs: Set<string>,
): void {
  const variantOf = (segs: string[] | undefined): void => {
    if (!segs || segs.length !== 2) return;
    const variants = knownEnums.get(segs[0]!);
    const hit = variants?.find((v) => v.name === segs[1]!);
    if (!hit) return;
    variantRefs.add(hit.name);
    // 无负载变体的值引用是 snakeUpper 单例（如 Verdict::Passed → PASSED）
    if (hit.unit) variantRefs.add(snakeUpperLocal(hit.name));
  };
  // 宏树内的可调用引用：ident 后跟 ( delim → 函数调用；Enum::Variant → 变体
  // 注意：`(...)` 在宏树中是 delim 节点（open='('），不是 punct token
  const walkCallableTokenTree = (t: A.TokenTree): void => {
    if (t.t === 'tok') return;
    const toks = t.items;
    for (let i = 0; i < toks.length; i++) {
      const cur = toks[i]!;
      if (cur.t === 'tok' && cur.tok.kind === 'ident') {
        const nxt = toks[i + 1];
        if (nxt && nxt.t === 'delim' && nxt.open === '(' && programCallables.has(cur.tok.text)) {
          fnRefs.add(cur.tok.text);
        }
        // 宏参数里的裸值引用（常量）：`println!("{}", RATIO * 2)` 的 RATIO 不是 `f(` 调用
        // 形态，此前漏收 —— 投射到其他文件的常量不接线 import，生成物运行期 NameError。
        // 口径与 walkExpr 的 path 分支一致（单段名命中程序级 fn/const 即收）；`T::V` 由下方处理。
        const prev = toks[i - 1];
        const followedByScope = nxt && nxt.t === 'tok' && nxt.tok.text === '::';
        const precededByScope = prev && prev.t === 'tok' && prev.tok.text === '::';
        if (programCallables.has(cur.tok.text) && !followedByScope && !precededByScope)
          fnRefs.add(cur.tok.text);
        const sep = toks[i + 1];
        const varr = toks[i + 2];
        if (
          sep &&
          sep.t === 'tok' &&
          sep.tok.text === '::' &&
          varr &&
          varr.t === 'tok' &&
          varr.tok.kind === 'ident'
        ) {
          variantOf([cur.tok.text, varr.tok.text]);
        }
      }
      if (cur.t === 'delim') walkCallableTokenTree(cur);
    }
  };
  const walkExpr = (e?: A.Expr): void => {
    if (!e) return;
    switch (e.kind) {
      case 'path':
        if (e.segs.length === 1 && programCallables.has(e.segs[0]!)) fnRefs.add(e.segs[0]!);
        if (e.segs.length === 2) variantOf(e.segs);
        break;
      case 'binary':
        walkExpr(e.lhs);
        walkExpr(e.rhs);
        break;
      case 'unary':
        walkExpr(e.operand);
        break;
      case 'assign':
        walkExpr(e.target);
        walkExpr(e.value);
        break;
      case 'call':
        walkExpr(e.callee);
        for (const a of e.args) walkExpr(a);
        break;
      case 'method':
        walkExpr(e.recv);
        for (const a of e.args) walkExpr(a);
        break;
      case 'field':
        walkExpr(e.recv);
        break;
      case 'index':
        walkExpr(e.recv);
        walkExpr(e.index);
        break;
      case 'slice':
        walkExpr(e.recv);
        walkExpr(e.lo);
        walkExpr(e.hi);
        break;
      case 'range':
        walkExpr(e.lo);
        walkExpr(e.hi);
        break;
      case 'try':
      case 'await':
        walkExpr(e.expr);
        break;
      case 'cast':
        walkExpr(e.expr);
        break;
      case 'tuple':
        for (const i of e.items) walkExpr(i);
        break;
      case 'array':
        for (const i of e.items) walkExpr(i);
        break;
      case 'arrayrep':
        walkExpr(e.value);
        walkExpr(e.count);
        break;
      case 'struct':
        variantOf(e.segs);
        for (const f of e.fields) walkExpr(f.value ?? f.base);
        break;
      case 'closure':
        for (const p of e.params) walkPat(p.pat);
        walkExpr(e.body);
        break;
      case 'if':
        walkExpr(e.cond);
        walkExpr(e.then);
        walkExpr(e.els);
        break;
      case 'iflet':
        walkPat(e.pat);
        walkExpr(e.expr);
        walkExpr(e.then);
        walkExpr(e.els);
        break;
      case 'match':
        walkExpr(e.expr);
        for (const arm of e.arms) {
          walkPat(arm.pattern);
          walkExpr(arm.guard);
          walkExpr(arm.body);
        }
        break;
      case 'block':
      case 'asyncblock':
        for (const s of e.stmts) walkStmt(s);
        break;
      case 'loop':
        walkExpr(e.body);
        break;
      case 'while':
        walkExpr(e.cond);
        walkExpr(e.body);
        break;
      case 'whilelet':
        walkPat(e.pat);
        walkExpr(e.expr);
        walkExpr(e.body);
        break;
      case 'for':
        walkPat(e.pat);
        walkExpr(e.iter);
        walkExpr(e.body);
        break;
      case 'break':
        walkExpr(e.value);
        break;
      case 'return':
        walkExpr(e.value);
        break;
      case 'macro':
        // v0.2.51：宏树内的函数调用（ident 后跟 `(`）与 Enum::Variant 对 ——
        // vec![...] / format! 实参里的构造与调用此前完全不接线
        walkCallableTokenTree(e.tree);
        break;
      case 'native':
      case 'unit':
        break;
      default:
        break;
    }
  };
  const walkPat = (p?: A.Pattern): void => {
    if (!p) return;
    switch (p.kind) {
      case 'path':
        variantOf(p.segs);
        break;
      case 'binding':
        walkPat(p.sub);
        break;
      case 'tuple':
        for (const i of p.items) walkPat(i);
        break;
      case 'struct':
        variantOf(p.segs);
        for (const f of p.fields) walkPat(f.pat);
        break;
      case 'or':
        for (const a of p.alts) walkPat(a);
        break;
      case 'range':
        walkPat(p.lo);
        walkPat(p.hi);
        break;
      default:
        break;
    }
  };
  const walkFn = (f: A.FnDef): void => {
    for (const s of f.body ?? []) walkStmt(s);
  };
  const walkStmt = (s: A.Stmt): void => {
    switch (s.kind) {
      case 'let':
        walkPat(s.pat);
        walkExpr(s.init);
        break;
      case 'expr':
        walkExpr(s.expr);
        break;
      case 'item':
        walkItem(s.item);
        break;
      default:
        break;
    }
  };
  const walkItem = (it: A.Item): void => {
    switch (it.kind) {
      case 'trait':
        for (const ti of it.items) {
          if (ti.fn) walkFn(ti.fn);
          walkExpr(ti.value);
        }
        break;
      case 'impl':
        for (const m of it.methods) walkFn(m);
        break;
      case 'fn':
        walkFn(it.fn);
        break;
      case 'const':
        walkExpr(it.value);
        break;
      default:
        break; // 类型项不含可执行体；graph 脚手架不活体引用
    }
  };
  walkItem(item);
}

/** posix 相对路径（去扩展名），保证以 ./ 开头 —— ts/js import 专用 */
function tsImportPath(fromFile: string, toFile: string): string {
  const rel = path.posix
    .normalize(path.posix.relative(path.posix.dirname(fromFile), toFile))
    .replace(/\.[tj]s$/, '');
  return rel.startsWith('.') ? rel : `./${rel}`;
}

/** 与 backends/body.ts snakeUpper 同义（无负载变体的单例常量名） */
function snakeUpperLocal(s: string): string {
  return s.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toUpperCase();
}

/**
 * rust 模块路径约定：crate::<相对 crate 根的目录链>::<stem>。
 * v0.2.73：base = 该语言全部产物的最深公共目录（= 脚手架 crate 根），
 * 此前用相对产物根的全路径（`gen/rust/x.rs` → `crate::gen::rust::x`），
 * 脚手架的 crate 根在 `gen/rust/`，`crate::gen` 不存在 —— 真机 rustc E0433。
 */
function rustModulePath(targetFile: string, base = ''): string | null {
  const rel =
    base && targetFile.startsWith(base + '/') ? targetFile.slice(base.length + 1) : targetFile;
  const parts = rel.replace(/\.rs$/, '').split('/').filter(Boolean);
  if (parts.length === 0) return null;
  for (const p of parts) if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(p)) return null;
  return parts.join('::');
}

/** 该语言全部产物的最深公共目录（rust 脚手架的 crate 根） */
function commonDirOf(files: string[]): string {
  const dirs = files.map((f) => f.split('/').slice(0, -1));
  if (dirs.length === 0) return '';
  let common = dirs[0]!;
  for (const d of dirs.slice(1)) {
    let i = 0;
    while (i < common.length && i < d.length && common[i] === d[i]) i++;
    common = common.slice(0, i);
  }
  return common.join('/');
}

/**
 * v0.2.51 新增：计算一个物理文件的跨文件**函数/常量/枚举变体**依赖接线行。
 * 与 importHeaderForTypeDeps 同构（同目录接线 / 跨目录诚实告警），覆盖
 * 活体函数调用其他投射函数（如 inspect_payload 调 normalize）、常量引用
 * （如 recompute 用 G）、枚举变体构造与模式（如 judge 里裸名 Blocked）
 * —— 此前此类引用生成后即 NameError。
 * 变体接线仅限 python/ts/js（展平为裸名）；rust 保持 Enum::Variant
 * 限定路径、go 同包可见，均无需（也不应）接线。
 * 保守边界：不产出新的「未投射函数/变体」告警（contract 围栏体内的
 * 引用会造成误报；未投射名的告警留给运行期与 dhv Rust 编译器）。
 */
function importHeaderForFnDeps(
  agg: { lang: string; items: ProjectedItem[] },
  relPath: string,
  rustBase: string,
  fnLoc: Map<string, Map<string, { path: string }>>,
  variantLoc: Map<string, Map<string, { path: string }>>,
  programCallables: Set<string>,
  knownEnums: Map<string, Array<{ name: string; unit: boolean }>>,
  ctx: EmitCtx,
  warnings: string[],
): { lines: string[]; unusedVariants: Set<string> } {
  const langId = agg.lang;
  const tier = codegenTier(ctx.lang);
  if (tier === 'contract' || tier === 'static') return { lines: [], unusedVariants: new Set() };

  const fnRefs = new Set<string>();
  const variantRefs = new Set<string>();
  for (const pi of agg.items)
    collectCallableRefs(pi.item, programCallables, knownEnums, fnRefs, variantRefs);

  const localNames = new Set(agg.items.map((i) => i.name));
  // 本文件枚举项的变体是本地可见的（变体类/工厂生成在同一文件）
  const localVariants = new Set<string>();
  for (const pi of agg.items) {
    // ProjectedItem 的 kind 是投射侧标签，TS 无法据此窄化 item 联合；此处按
    // kind === 'enum' 的语义前提取变体表（运行期由投射侧保证）。
    if (pi.kind === 'enum')
      for (const v of (pi.item as Extract<A.Item, { kind: 'enum' }>).variants)
        localVariants.add(v.name);
  }
  // 变体接线仅展平裸名的语言；fn/常量接线全活体语言适用
  const flattensVariants =
    langId === 'python' || langId === 'typescript' || langId === 'javascript';

  const bySrc = new Map<string, string[]>();
  const addWired = (name: string, loc: { path: string } | undefined): void => {
    if (!loc) return;
    if (loc.path === relPath) return; // 同文件本地可见
    if (!bySrc.has(loc.path)) bySrc.set(loc.path, []);
    if (!bySrc.get(loc.path)!.includes(name)) bySrc.get(loc.path)!.push(name);
  };
  for (const name of [...fnRefs].sort()) {
    if (localNames.has(name)) continue;
    const loc = fnLoc.get(langId)?.get(name);
    if (!loc) {
      // v0.2.55 L-16 修复（诚实协议补角）：本语言未投射的被引用可调用项此前静默
      // 漏接 —— 生成物引用未定义名，import 期/运行期 ReferenceError 才暴露
      // （与 X-1 类型未投射、X-2 跨目录不可接线的口径对齐：emit 期即告警）。
      warnings.push(
        `X-5：${relPath} 引用函数/常量 ${name} 未投射到 ${langId}（生成物将引用未定义名，运行期报错 —— 请在 project{} 中补投该目标）`,
      );
      continue;
    }
    addWired(name, loc);
  }
  if (flattensVariants) {
    for (const name of [...variantRefs].sort()) {
      if (localVariants.has(name)) continue;
      // v0.2.55 L-20c 修复：js/ts 无负载变体只有 snakeUpper 导出（LOW/MID 常量）——
      // 原名（Low/Mid）无对应导出，import 即模块加载 SyntaxError（match 探针实录：
      // `import { Low } ... Export named 'Low' not found`）。python 有同名类
      // （class Low）✓ 不受影响。判据：variantOf 对单元变体双注册（原名 + snakeUpper），
      // 若 snakeUpper 形态也在引用集 → ts/js 跳过原名（snakeUpper 孪生会被单独接线）。
      if (
        (langId === 'typescript' || langId === 'javascript') &&
        name !== snakeUpperLocal(name) &&
        variantRefs.has(snakeUpperLocal(name))
      ) {
        continue;
      }
      const loc = variantLoc.get(langId)?.get(name);
      if (!loc) {
        warnings.push(
          `X-5：${relPath} 引用枚举变体 ${name} 未投射到 ${langId}（生成物将引用未定义名，运行期报错 —— 请在 project{} 中补投该枚举）`,
        );
        continue;
      }
      addWired(name, loc);
    }
  }
  if (bySrc.size === 0) return { lines: [], unusedVariants: new Set() };

  const srcEntries = [...bySrc.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  // 接线名与定义名同调（fnHeader 的函数名按目标语言避让保留字）
  const wired = (names: string[]): string => names.map((n) => ident(n, langId)).join(', ');
  const out: string[] = [];
  switch (langId) {
    case 'python': {
      for (const [src, names] of srcEntries) {
        const stem = path.posix.basename(src).replace(/\.py$/, '');
        if (path.posix.dirname(src) === path.posix.dirname(relPath)) {
          out.push(`from ${stem} import ${wired(names)}`);
        } else {
          warnings.push(
            `X-2：${relPath} 引用函数/常量/变体 ${names.join(', ')}（位于 ${src}，跨目录 python 导入需手动接线）`,
          );
        }
      }
      break;
    }
    case 'typescript':
    case 'javascript': {
      for (const [src, names] of srcEntries) {
        out.push(`import { ${wired(names)} } from '${tsImportPath(relPath, src)}';`);
      }
      break;
    }
    case 'rust': {
      for (const [src, names] of srcEntries) {
        const mod = rustModulePath(src, rustBase);
        if (mod) out.push(`use crate::${mod}::{${wired(names)}};`);
        else
          warnings.push(
            `X-3：${relPath} 引用函数/常量 ${names.join(', ')}（${src} 不是合法 rust 模块路径，需手动 use 接线）`,
          );
      }
      break;
    }
    case 'go': {
      // 同包（hsl）免导入；跨目录 = 跨包，诚实告警
      for (const [src, names] of srcEntries) {
        if (path.posix.dirname(src) !== path.posix.dirname(relPath)) {
          warnings.push(
            `X-4：${relPath} 引用函数/常量 ${names.join(', ')}（位于 ${src}，跨目录 go 包需手动接线）`,
          );
        }
      }
      break;
    }
    default:
      break; // cpp 内联兜底路径同类型接线（fn 依赖罕见，留空）
  }
  return { lines: out, unusedVariants: new Set() };
}

/**
 * Java / C# 跨文件类型引用告警（Task 20 引入 Java；Task 21 扩展 C#）：
 * 类型已顶层声明（Java 同包裸名互见 / C# 同命名空间裸名互见，无需限定名），
 * 但被引用而未投射到该语言的类型仍是未定义名 —— 诚实 X-1 告警。
 */
function warnTopLevelTypeRefs(
  agg: { lang: string; items: ProjectedItem[] },
  relPath: string,
  typeLoc: Map<string, Map<string, { path: string; pi: ProjectedItem }>>,
  allTypes: Map<string, ProjectedItem>,
  warnings: string[],
): void {
  const refs = new Set<string>();
  for (const pi of agg.items) collectTypeRefs(pi.item, refs);
  const localNames = new Set(agg.items.map((i) => i.name));
  const langTypes = typeLoc.get(agg.lang);
  for (const name of refs) {
    if (localNames.has(name)) continue;
    if (langTypes?.has(name)) continue; // 已投射（可能在他文件，同包/命名空间裸名可见）
    if (allTypes.has(name)) {
      const langLabel = agg.lang === 'java' ? 'Java' : 'C#';
      warnings.push(
        `X-1：类型 ${name} 被 ${relPath} 引用但未投射到 ${langLabel}（生成物引用未定义名）`,
      );
    }
  }
}

/**
 * 计算一个物理文件的跨文件类型依赖接线行（置于文件头 prelude 之后、项声明之前）。
 * 只对 full/logic 级语言接线；contract 级不接线（围栏纪律）。
 */
function collectDelegatedDefaultRefs(
  items: ProjectedItem[],
  traits: EmitCtx['traits'],
  out: Set<string>,
): void {
  if (!traits) return;
  // python：实现类型的类体会补「未被覆盖的 trait 默认方法」（委托或如实桩），其签名类型随之
  // 出现在本文件 —— 纳入类型接线 / X-1 判定（否则 F821：签名里的类型未定义，nova 实测）。
  // 只收签名（合成空函数体）：默认体自己的类型依赖属于 trait 所在文件。
  const defined = new Set<string>();
  const traitImpls: (A.Item & { kind: 'impl' })[] = [];
  for (const pi of items) {
    if (pi.item.kind !== 'impl') continue;
    for (const m of pi.item.methods) defined.add(m.name);
    if (pi.item.traitSegs?.length) traitImpls.push(pi.item);
  }
  for (const impl of traitImpls) {
    const trait = traits.get(impl.traitSegs!.join('::'));
    if (!trait) continue;
    for (const ti of trait.items) {
      if (ti.kind !== 'fn' || !ti.fn?.body || defined.has(ti.name)) continue;
      collectTypeRefs(
        { kind: 'fn', fn: { ...ti.fn, body: [] }, attrs: [], exported: false, span: ti.fn.span },
        out,
      );
    }
  }
}

/**
 * 计算一个物理文件的跨文件类型依赖接线行（置于文件头 prelude 之后、项声明之前）。
 * 只对 full/logic 级语言接线；contract 级不接线（围栏纪律）。
 */
function importHeaderForTypeDeps(
  agg: { lang: string; items: ProjectedItem[] },
  relPath: string,
  rustBase: string,
  typeLoc: Map<string, Map<string, { path: string; pi: ProjectedItem }>>,
  allTypes: Map<string, ProjectedItem>,
  ctx: EmitCtx,
  warnings: string[],
): string[] {
  const langId = agg.lang;
  const lang = ctx.lang;
  const tier = codegenTier(lang);
  // 可表达跨文件类型导入的 contract 级后端：签名里引用别的文件的类型必须接线，
  // 否则目标语言直接报「未声明标识符」（zig build-obj / dmd / nim / crystal 实测）。
  // 其余 contract / static 后端不接线（围栏纪律）。
  const CONTRACT_IMPORTABLE: ReadonlySet<string> = new Set([
    'zig',
    'd',
    'nim',
    'crystal',
    'dart',
    'fsharp',
    'ocaml',
    'haskell',
  ]);
  if (tier === 'static') return [];
  if (tier === 'contract' && !CONTRACT_IMPORTABLE.has(langId)) return [];

  // 收集本文件全部项引用的类型名
  const refs = new Set<string>();
  for (const pi of agg.items) collectTypeRefs(pi.item, refs);
  if (langId === 'python') collectDelegatedDefaultRefs(agg.items, ctx.traits, refs);

  const localNames = new Set(agg.items.map((i) => i.name));
  const langTypes = typeLoc.get(langId);
  const out: string[] = [];
  const noted = new Set<string>(); // 已处理（含警告）的类型名

  // 源文件分组：targetPath → 类型名列表（排序稳定）
  const bySrc = new Map<string, string[]>();
  for (const name of [...refs].sort()) {
    if (localNames.has(name) || noted.has(name)) continue;
    const loc = langTypes?.get(name);
    if (!loc) {
      // 类型未被投射到该语言：cpp 可从 AST 内联兜底；其余语言诚实告警。
      // v0.2.73：覆盖面从「5 种 full 级语言」扩到「全部非静态后端」—— zig / d / nim /
      // crystal 等 contract 级后端的签名同样引用类型名，未投射时目标语言直接报未声明
      // 标识符（zig build-obj 实测），此前完全不告警。
      if (langId === 'cpp' && allTypes.has(name)) continue; // 走内联路径
      if (allTypes.has(name)) {
        warnings.push(
          `X-1：类型 ${name} 被 ${relPath} 引用但未投射到 ${lang.name}（生成物引用未定义名）`,
        );
        noted.add(name);
      }
      continue;
    }
    if (loc.path === relPath) continue; // 同文件，已本地定义
    if (!bySrc.has(loc.path)) bySrc.set(loc.path, []);
    bySrc.get(loc.path)!.push(name);
    noted.add(name);
  }

  // ---- 按语言生成接线行 ----
  if (bySrc.size === 0 && langId !== 'cpp') return [];

  const srcEntries = [...bySrc.entries()].sort((a, b) => a[0].localeCompare(b[0]));
  switch (langId) {
    case 'python': {
      for (const [src, names] of srcEntries) {
        const stem = path.posix.basename(src).replace(/\.py$/, '');
        if (path.posix.dirname(src) === path.posix.dirname(relPath)) {
          out.push(`from ${stem} import ${names.join(', ')}`);
        } else {
          // 跨目录：python 平铺导入不可达 —— 诚实告警，不生成错误导入
          warnings.push(
            `X-2：${relPath} 引用 ${names.join(', ')}（位于 ${src}，跨目录 python 导入需手动接线）`,
          );
        }
      }
      break;
    }
    case 'typescript':
    case 'javascript': {
      // v0.2.55 L-20 修复（js）：枚举名/类型别名在 js 无值导出（只有变体工厂与
      // struct 工厂是值导出）—— 此前 `import { Dir } from './dir'` 引用不存在的
      // 导出 = 生成物模块加载即 SyntaxError。js 按投射项 kind 过滤：enum/typealias
      // 跳过（枚举名只在 TS 有类型层导出）。struct 工厂与导入名同名 ✓ 保留。
      // v0.2.55 L-20d 修复（js+ts）：snake 名 struct 的值导出是 camel 工厂
      // （agent_config → agentConfig）—— import 原名必炸（entry_struct 语料实录）。
      // structLit 已镜像 camel 约定（body.ts L-20），此处 import 同步镜像。
      for (const [src, names] of srcEntries) {
        const exported = names.flatMap((n) => {
          const pi = typeLoc.get(langId)?.get(n)?.pi;
          if (langId === 'javascript' && (pi?.kind === 'enum' || pi?.kind === 'typealias'))
            return [];
          if (pi?.kind === 'struct' && camel(n) !== n) return [camel(n)];
          return [n];
        });
        if (exported.length > 0)
          out.push(`import { ${exported.join(', ')} } from '${tsImportPath(relPath, src)}';`);
      }
      break;
    }
    case 'rust': {
      for (const [src, names] of srcEntries) {
        const mod = rustModulePath(src, rustBase);
        if (mod) out.push(`use crate::${mod}::{${names.join(', ')}};`);
        else
          warnings.push(
            `X-3：${relPath} 引用 ${names.join(', ')}（${src} 不是合法 rust 模块路径，需手动 use 接线）`,
          );
      }
      break;
    }
    case 'go': {
      // 同包（hsl）免导入；跨目录 = 跨包，诚实告警
      for (const [src, names] of srcEntries) {
        if (path.posix.dirname(src) !== path.posix.dirname(relPath)) {
          warnings.push(
            `X-4：${relPath} 引用 ${names.join(', ')}（位于 ${src}，跨目录 go 包需手动接线）`,
          );
        }
        // 同目录：go 同包类型直接可见，无需任何导入行
      }
      break;
    }
    case 'zig': {
      // zig 没有「选择性导入」语法：一个名字一行 `const T = @import("rel").T;`。
      // 路径相对导入方文件所在目录（实测 zig build-obj：未导入的跨文件类型直接
      // "use of undeclared identifier"）
      for (const [src, names] of srcEntries) {
        const rel = path.posix.relative(path.posix.dirname(relPath), src);
        for (const n of names) out.push(`const ${n} = @import("${rel}").${n};`);
      }
      break;
    }
    case 'd': {
      // d 的选择性导入：`import <模块> : A, B;`。模块名 = 文件相对「编译单元根」的路径
      // 去扩展名、分隔符换成点；矩阵用 `dmd -I {分组目录}` 编译，故同目录 = 文件主干。
      // 跨目录时模块前缀取决于 -I 根，无法从产物路径唯一确定 —— 诚实告警。
      for (const [src, names] of srcEntries) {
        if (path.posix.dirname(src) !== path.posix.dirname(relPath)) {
          warnings.push(
            `X-5：${relPath} 引用 ${names.join(', ')}（位于 ${src}，跨目录 d 模块名取决于 -I 根，需手动接线）`,
          );
          continue;
        }
        out.push(`import ${path.posix.basename(src).replace(/\.d$/, '')} : ${names.join(', ')};`);
      }
      break;
    }
    case 'nim': {
      // nim：`from <模块> import A, B`（同目录模块名 = 文件名主干；跨目录同理需手工路径）
      for (const [src, names] of srcEntries) {
        if (path.posix.dirname(src) !== path.posix.dirname(relPath)) {
          warnings.push(
            `X-5：${relPath} 引用 ${names.join(', ')}（位于 ${src}，跨目录 nim 模块名需手动接线）`,
          );
          continue;
        }
        out.push(
          `from ${path.posix.basename(src).replace(/\.nim$/, '')} import ${names.join(', ')}`,
        );
      }
      break;
    }
    case 'crystal': {
      // crystal：require 整文件，顶层类型互相可见。本地文件必须带 "./" 前缀
      // （裸 "action" 走 lib 搜索路径，编译期找不到 —— crystal 语义）
      for (const [src] of srcEntries) {
        out.push(
          `require "./${path.posix.relative(path.posix.dirname(relPath), src).replace(/\.cr$/, '')}"`,
        );
      }
      break;
    }
    case 'dart': {
      // dart：相对 import（同目录 = 文件名）；analyzer 对未导入的跨文件类型报 undefined_class
      for (const [src] of srcEntries) {
        out.push(`import '${path.posix.relative(path.posix.dirname(relPath), src)}';`);
      }
      break;
    }
    case 'fsharp': {
      // fsharp：每个文件是独立 module（`module <Stem>Types`），跨文件类型需 open 该 module
      // （dotnet build 报 FS0039 未定义类型 —— 实测）
      for (const [src] of srcEntries) {
        const stem = path.posix.basename(src).replace(/\.fs$/, '');
        out.push(`open ${stem.charAt(0).toUpperCase()}${stem.slice(1)}Types`);
      }
      break;
    }
    case 'ocaml': {
      // ocaml：每个 .ml 是独立编译单元（module <Capitalized stem>），跨文件类型需 open
      // （ocamlc 报 Unbound type constructor —— 实测）
      for (const [src] of srcEntries) {
        const stem = path.posix.basename(src).replace(/\.ml$/, '');
        out.push(`open ${stem.charAt(0).toUpperCase()}${stem.slice(1)}`);
      }
      break;
    }
    case 'haskell': {
      // haskell：每个产物是一个 module（module 名 = 文件 stem 的首字母大写形式），
      // 跨文件类型 → import <Mod> (A, B)。未使用的名字由 finalizeHaskell 按正文
      // 用量裁掉（-Wall 的 -Wunused-imports 把未用导入判错）
      for (const [src, names] of srcEntries) {
        const stem = path.posix.basename(src).replace(/\.hs$/, '');
        // 模块名与 decls.ts 的 haskellModuleName 同规则（Main → MainHsl）
        out.push(`import ${haskellModuleName(stem)} (${names.join(', ')})`);
      }
      break;
    }
    case 'cpp': {
      // 内联类型声明（ODR 兼容：与被投射文件中的定义逐字一致）
      const inlined = new Set<string>();
      for (const [src, names] of srcEntries) {
        out.push(`// ---- 跨文件类型依赖（投射自 ${src}，ODR 兼容内联）----`);
        for (const n of names) {
          const pi = typeLoc.get('cpp')?.get(n)?.pi;
          if (pi) {
            out.push(...emitTypeDeclOnly(lang, pi, ctx));
            inlined.add(n);
          }
        }
      }
      // 未投射类型兜底：从全程序 AST 内联
      const unproj = [...refs].filter(
        (n) => !localNames.has(n) && !inlined.has(n) && !noted.has(n) && allTypes.has(n),
      );
      if (unproj.length > 0) {
        out.push(
          `// ---- 跨文件类型依赖（源 ${unproj
            .map((n) => allTypes.get(n)!.module)
            .filter((v, i, a) => a.indexOf(v) === i)
            .join(', ')}，未单独投射，内联声明）----`,
        );
        for (const n of unproj.sort()) {
          const pi = allTypes.get(n)!;
          out.push(...emitTypeDeclOnly(lang, pi, ctx));
        }
      }
      break;
    }
    default:
      return [];
  }
  if (out.length > 0) out.push('');
  return out;
}

/**
 * TS/JS：按实际用法裁剪 import 名单（未用者整行删除）。判定只看非注释、非 import 行 ——
 * `// @dhv:hsl-mirror` 围栏里的名字是注释，不算使用。
 */
/**
 * `let x = …` → `const x = …`（eslint prefer-const）。
 *
 * HSL 的 `let mut x = …` 直译成 `let`，但很多「mut」只用于调用变更方法（`cur.pop()`），
 * 绑定本身从不重新赋值 —— eslint 判为「该用 const」。判定：整个文件里该名字没有
 * 简单赋值 / 复合赋值 / 自增自减 / for-of 迭代目标，就是把声明改成 const。
 * 同名变量在多处声明时按文件级保守判定（任一处被重赋值 → 全部保持 let），不会误改。
 */
function preferConst(text: string): string {
  const lines = text.split('\n');
  const reassigned = new Set<string>();
  const decl = /^\s*let ([A-Za-z_$][\w$]*)\s*=/;
  for (const line of lines) {
    const code = line.trimStart().startsWith('//') ? '' : line;
    for (const m of code.matchAll(/(?<![\w$.])([A-Za-z_$][\w$]*)\s*(?:[+\-*/%]?=(?!=)|\+\+|--)/g)) {
      reassigned.add(m[1]!);
    }
    for (const m of code.matchAll(/for\s*\(\s*(?:const|let|var)?\s*([A-Za-z_$][\w$]*)\s+of\b/g)) {
      reassigned.add(m[1]!);
    }
  }
  return lines
    .map((line) => {
      const m = line.match(decl);
      if (!m) return line;
      // `let x = …` 自身也命中赋值正则，需排除声明本身的这次「赋值」
      const name = m[1]!;
      const escName = escapeRegExp(name); // 标识符可含 `$`：按字面量匹配，不当行尾锚点
      const selfDecl = new RegExp(`^\\s*let ${escName}\\s*=`);
      const other = lines.some(
        (l) =>
          l !== line &&
          !l.trimStart().startsWith('//') && // 镜像围栏是注释，不是代码
          !selfDecl.test(l) &&
          new RegExp(`(?<![\\w$.])${escName}\\s*(?:[+\\-*/%]?=(?!=)|\\+\\+|--)`).test(l),
      );
      return other ? line : line.replace(/^(\s*)let /, '$1const ');
    })
    .join('\n');
}

function pruneTsImports(text: string): string {
  const lines = text.split('\n');
  const isImport = (l: string): boolean => /^import .* from '.+';$/.test(l);
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    const m = line.match(/^import \{ (.+) \} from '(.+)';$/);
    if (!m) {
      out.push(line);
      continue;
    }
    const code = lines
      .filter((_, j) => j !== i)
      .filter((l) => !isImport(l))
      .map((l) => (l.trimStart().startsWith('//') ? '' : l))
      // 字符串字面量里的同名文本不算使用（TS 把枚举变体译成字符串 tag：case 'CallTool'
      // 会让 CallTool 这个 import 看起来「被使用」，而它实际只是字符串内容）。
      // 模板字符串的 ${…} 插值是真实代码，必须保留（否则 `${_dhvStr(x)}` 里的引用被误删）
      .map((l) =>
        l
          .replace(/`(?:[^`\\\n]|\\.)*`/g, (tpl) =>
            [...tpl.matchAll(/\$\{([^}]*)\}/g)].map((x) => x[1]).join(' '),
          )
          .replace(/'(?:[^'\\\n]|\\.)*'/g, "''")
          .replace(/"(?:[^"\\\n]|\\.)*"/g, '""'),
      )
      .join('\n');
    const kept = m[1]!
      .split(',')
      .map((s) => s.trim())
      .filter((n) => n.length > 0 && new RegExp(`\\b${escapeRegExp(n)}\\b`).test(code));
    if (kept.length > 0) out.push(`import { ${kept.join(', ')} } from '${m[2]}';`);
  }
  return out.join('\n');
}

export interface EmittedFile {
  path: string; // 相对 outDir
  lang: string;
  bytes: number;
  items: string[];
  tier: string; // full / logic / contract / static（语言能力级）
  // full/logic 语言中实际回退 contract 的块名（诚实边界：tier 是语言能力级，
  // 本字段记录该文件内未活体翻译的项 —— CI 可断言 !contract_fallbacks）
  contract_fallbacks?: string[];
  validation: { ok: boolean; tool: string; detail?: string };
  // v0.2.73：官方格式化器结果（auto 模式下工具缺席 = missing，如实进 manifest）
  format: FormatOutcome;
}

export interface EmitReport {
  outDir: string;
  scale: string;
  entry: string;
  files: EmittedFile[];
  warnings: string[];
  /** 非告警提示（不影响退出码）：如 impl 块未投射到某后端 */
  notices: string[];
}

/** 从生成文本中提取实际回退 contract 的块名（各语言未实现标记均含 "dhv: <name> 未翻译"） */
function contractFallbacksOf(text: string): string[] | undefined {
  const names = [...text.matchAll(/dhv: ([A-Za-z_][A-Za-z0-9_]*) 未翻译/g)].map((m) => m[1]!);
  const uniq = [...new Set(names)];
  return uniq.length > 0 ? uniq : undefined;
}

/** 项的 HSL 源码行（按相邻项行界近似切片） */
function buildItemLineMap(ast: A.File): Map<A.Item, string[]> {
  // split(/\r?\n/)：CRLF 源文件（Windows 检出 / autocrlf）的行尾 \r 不能带进镜像围栏 ——
  // 否则生成物在围栏内混入 CRLF，各语言格式化器的行尾检查（RuboCop EndOfLine 等）必报
  const lines = fs.readFileSync(ast.file, 'utf-8').split(/\r?\n/);
  const sorted = [...ast.items]
    .filter((i) => i.span?.line)
    .sort((a, b) => a.span.line - b.span.line);
  const map = new Map<A.Item, string[]>();
  sorted.forEach((item, i) => {
    const start = item.span.line - 1;
    const end = i + 1 < sorted.length ? sorted[i + 1]!.span.line - 1 : lines.length;
    const slice = lines.slice(start, Math.max(start + 1, end)).filter(
      (l, idx, arr) =>
        // 去掉尾部空行
        idx < arr.length - 1 || l.trim().length > 0,
    );
    // 修剪尾部纯空行（保留中间空行）
    while (slice.length > 1 && slice[slice.length - 1]!.trim() === '') slice.pop();
    map.set(item, slice);
  });
  return map;
}

export async function emitProgram(
  program: LoadedProgram,
  outDir: string,
  opts: { scale?: string; validate?: boolean; format?: FormatMode } = {},
): Promise<EmitReport> {
  const warnings: string[] = [];
  const notices: string[] = [];
  const interp = new Interp({ hostApi: null, stdout: () => {}, stderr: () => {} });
  for (const f of program.order) interp.addModule(f, program.files.get(f)!);
  await interp.linkProgram();

  // 枚举注册表（全程序）
  const enums = new Map<string, A.Item & { kind: 'enum' }>();
  for (const [, ast] of program.files) {
    for (const item of ast.items) if (item.kind === 'enum') enums.set(item.name, item);
  }

  // scale：入口文件声明 > 选项 > microkernel
  const entryAst = program.files.get(program.entry)!;
  const scale = opts.scale ?? entryAst.scale?.mode ?? 'microkernel';

  // 项源码行映射
  const lineMaps = new Map<string, Map<A.Item, string[]>>();
  for (const [f, ast] of program.files) lineMaps.set(f, buildItemLineMap(ast));

  // 收集投射：物理路径 → { lang, items[] }
  interface Agg {
    lang: string;
    items: ProjectedItem[];
    span: A.Span;
  }
  const byPath = new Map<string, Agg>();
  const entryDir = path.dirname(program.entry);

  // 同模块内该类型的全部 impl（固有 impl 在前，trait impl 在后）。struct 与 `impl T` 同名 `T` ——
  // 按名查找只能命中其一（此前 find 永远命中 struct，impl 选不中，方法静默丢失），故随类型一起带出。
  // v0.2.73：trait impl（`impl Summary for TaskCard`）同样随类型带出 —— 此前被过滤掉，
  // 生成物里 `card.summary()` 直接 AttributeError（pyright reportAttributeAccessIssue 实测）。
  const implsOf = (ast: A.File, typeName: string, exclude: A.Item): A.Item[] =>
    ast.items
      .filter((it) => it !== exclude && it.kind === 'impl' && it.typeName === typeName)
      .sort(
        (a, b) =>
          Number(Boolean((a as A.Item & { kind: 'impl' }).traitSegs?.length)) -
          Number(Boolean((b as A.Item & { kind: 'impl' }).traitSegs?.length)),
      );

  const resolveTarget = (
    name: string,
    fromAst: A.File,
  ): { item: A.Item; module: string; impls: A.Item[] } | null => {
    // 本文件
    const local = fromAst.items.find(
      (it) =>
        (it.kind === 'fn'
          ? it.fn.name
          : it.kind === 'graph'
            ? it.graph.name
            : it.kind === 'impl'
              ? it.typeName
              : (it as { name?: string }).name) === name,
    );
    if (local) return { item: local, module: fromAst.file, impls: implsOf(fromAst, name, local) };
    // import 链跨模块（P3 允许经 import 投射）
    for (const [mf, mAst] of program.files) {
      if (mf === fromAst.file) continue;
      const found = mAst.items.find(
        (it) =>
          (it.kind === 'fn' ||
            it.kind === 'graph' ||
            it.kind === 'blockres' ||
            it.kind === 'struct' ||
            it.kind === 'enum' ||
            it.kind === 'trait' ||
            it.kind === 'impl' ||
            it.kind === 'const' ||
            it.kind === 'typealias') &&
          (it.kind === 'fn'
            ? it.fn.name
            : it.kind === 'graph'
              ? it.graph.name
              : it.kind === 'impl'
                ? it.typeName
                : (it as { name: string }).name) === name &&
          it.exported,
      );
      if (found) return { item: found, module: mf, impls: implsOf(mAst, name, found) };
    }
    return null;
  };

  // 用户自定义方法面（全程序 impl）：类型 → { 实例方法 / 关联函数 }。body 翻译器据此按接收者
  // 类型把 `x.m()` 直通、`T::f()` 译为 python `T.f()`。
  const userImpls = new Map<string, { instance: Set<string>; statics: Set<string> }>();
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind !== 'impl') continue;
      const face = userImpls.get(item.typeName) ?? {
        instance: new Set<string>(),
        statics: new Set<string>(),
      };
      for (const m of item.methods)
        (m.params.some((x) => x.self) ? face.instance : face.statics).add(m.name);
      userImpls.set(item.typeName, face);
    }
  }

  // trait 方法面（全程序）：trait 定义注册表 + 「trait 名 / 实现类型名 → 默认方法名 → 提供默认
  // 实现的 trait 名」。body 翻译器据此分派 `T::m()` 静态调用（与 interp 同语义），structDecl
  // 据此给实现类型补未被覆盖的默认方法委托 —— 此前 trait 默认体在生成物里静默丢失。
  const traits = new Map<string, A.Item & { kind: 'trait' }>();
  for (const [, ast] of program.files) {
    for (const item of ast.items) if (item.kind === 'trait') traits.set(item.name, item);
  }
  const hasDefault = (t: A.Item & { kind: 'trait' }, name: string): boolean =>
    t.items.some((it) => it.name === name && it.kind === 'fn' && !!it.fn?.body);
  const traitDefaults = new Map<string, Map<string, string>>();
  const addDefault = (owner: string, method: string, trait: string): void => {
    const face = traitDefaults.get(owner) ?? new Map<string, string>();
    if (!face.has(method)) face.set(method, trait);
    traitDefaults.set(owner, face);
  };
  for (const [tname, t] of traits) {
    for (const it of t.items) if (hasDefault(t, it.name)) addDefault(tname, it.name, tname);
  }
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind !== 'impl' || !item.traitSegs) continue;
      const t = traits.get(item.traitSegs.join('::'));
      if (!t) continue;
      for (const it of t.items)
        if (hasDefault(t, it.name)) addDefault(item.typeName, it.name, t.name);
    }
  }

  /** 固有 impl 随 struct 投射：projectsImpl 后端带出；其余 full/logic 后端如实提示（不再静默丢弃） */
  const attachImpls = (
    items: ProjectedItem[],
    resolved: { item: A.Item; module: string; impls: A.Item[] },
    langId: string,
  ): void => {
    if (resolved.item.kind !== 'struct') return;
    const langSpec = getLang(langId);
    for (const impl of resolved.impls) {
      if (impl.kind !== 'impl') continue; // resolved.impls 为 A.Item[]，按 impl 项语义使用
      if (langSpec?.projectsImpl) {
        items.push({ item: impl, module: resolved.module, kind: 'impl', name: resolved.item.name });
      } else if (
        (langSpec?.body === 'full' || langSpec?.body === 'logic') &&
        impl.methods.length > 0
      ) {
        notices.push(
          `impl ${resolved.item.name}（${impl.methods.map((m) => m.name).join(' / ')}）未投射到 ${langId} —— 该后端暂不翻译用户自定义方法`,
        );
      }
    }
  };

  for (const f of program.order) {
    const ast = program.files.get(f)!;
    if (!ast.project) continue;
    for (const p of ast.project.items) {
      const name = p.target.join('::');
      const resolved = resolveTarget(name, ast);
      if (!resolved) {
        warnings.push(`P-3：投射目标 "${name}" 未定义（${path.relative(entryDir, f)}）`);
        continue;
      }
      const langId = p.lang;
      const lang = getLang(langId);
      if (!lang) {
        warnings.push(`P-4：未注册的后端语言 "${langId}"（${name}）`);
        continue;
      }
      const agg = byPath.get(p.path) ?? { lang: langId, items: [], span: p.span };
      if (agg.lang !== langId) {
        warnings.push(`P-5：物理文件 ${p.path} 被投射为多种语言（${agg.lang} vs ${langId}）`);
        continue;
      }
      agg.items.push({
        item: resolved.item,
        module: resolved.module,
        kind: resolved.item.kind,
        name,
      });
      attachImpls(agg.items, resolved, langId);
      byPath.set(p.path, agg);
    }
  }

  // §2.15（BNF v1.5）rules 展开：显式映射优先（R1），其余命名项按类型规则批量投射
  {
    const RULE_KINDS = new Set([
      'graph',
      'fn',
      'struct',
      'enum',
      'trait',
      'const',
      'type',
      'block',
      'static',
    ]);
    const kindToRule = (kind: string) => (kind === 'blockres' ? 'block' : kind);
    const rulesByKind = new Map<string, A.ProjectionRule>();
    for (const f of program.order) {
      const ast = program.files.get(f)!;
      if (!ast.project) continue;
      for (const r of ast.project.rules) {
        if (!RULE_KINDS.has(r.kind)) {
          warnings.push(`P-5：投射规则类型 "${r.kind}" 未注册（${path.relative(entryDir, f)}）`);
          continue;
        }
        if (rulesByKind.has(r.kind)) {
          warnings.push(`P-5：投射规则类型 "${r.kind}" 重复声明（R3：同一类型只允许一条规则）`);
          continue;
        }
        for (const m of r.path.match(/\{([^}]*)\}/g) ?? []) {
          if (m !== '{name}') {
            warnings.push(`P-5：投射规则路径占位符 ${m} 未注册（v1 仅支持 {name}）`);
          }
        }
        rulesByKind.set(r.kind, r);
      }
    }
    if (rulesByKind.size > 0) {
      const explicit = new Set<string>();
      for (const f of program.order) {
        const ast = program.files.get(f)!;
        if (!ast.project) continue;
        for (const p of ast.project.items) explicit.add(p.target[p.target.length - 1]!);
      }
      for (const f of program.order) {
        const ast = program.files.get(f)!;
        for (const it of ast.items) {
          if (
            it.kind === 'impl' ||
            it.kind === 'import' ||
            it.kind === 'macrodef' ||
            it.kind === 'macrocallitem'
          )
            continue;
          const name =
            it.kind === 'fn'
              ? it.fn.name
              : it.kind === 'graph'
                ? it.graph.name
                : (it as { name: string }).name;
          if (explicit.has(name)) continue;
          const ruleKind = kindToRule(it.kind);
          const rule = rulesByKind.get(ruleKind);
          if (!rule) continue;
          const outPath = rule.path.replaceAll('{name}', name);
          if (byPath.has(outPath)) {
            warnings.push(`P-2：物理文件 ${outPath} 被 rules 展开重复占据（项 ${name}）`);
            continue;
          }
          const ruleItems: ProjectedItem[] = [{ item: it, module: ast.file, kind: it.kind, name }];
          attachImpls(
            ruleItems,
            { item: it, module: ast.file, impls: implsOf(ast, name, it) },
            rule.lang,
          );
          byPath.set(outPath, { lang: rule.lang, items: ruleItems, span: rule.span });
        }
      }
    }
  }

  // 生成
  const files: EmittedFile[] = [];
  // v1.4.10：go 同 package 助手去重共享状态（首个 go 文件注入助手，其余仅 import）
  const goHelpersState = { done: false };

  // ---- 跨文件类型依赖：类型位置索引（lang → 类型名 → 物理文件） ----
  const typeLoc = new Map<string, Map<string, { path: string; pi: ProjectedItem }>>();
  for (const [relPath, agg] of byPath) {
    if (isStaticLangId(agg.lang)) continue;
    for (const pi of agg.items) {
      if (
        pi.kind === 'struct' ||
        pi.kind === 'enum' ||
        pi.kind === 'trait' ||
        pi.kind === 'typealias'
      ) {
        if (!typeLoc.has(agg.lang)) typeLoc.set(agg.lang, new Map());
        typeLoc.get(agg.lang)!.set(pi.name, { path: relPath, pi });
      }
    }
  }
  // 全程序类型注册表（cpp 内联兜底：类型未被投射时仍可从 AST 内联声明）
  const allTypes = new Map<string, ProjectedItem>();
  for (const [mf, ast] of program.files) {
    for (const item of ast.items) {
      if (
        item.kind === 'struct' ||
        item.kind === 'enum' ||
        item.kind === 'trait' ||
        item.kind === 'typealias'
      ) {
        allTypes.set(item.name, { item, module: mf, kind: item.kind, name: item.name });
      }
    }
  }

  // ---- v0.2.51：跨文件函数/常量依赖：位置索引（lang → 名 → 物理文件）----
  // 类型接线自 v0.2.4 存在；函数/常量此前未接线 —— 活体翻译的函数体调用其他
  // 投射函数（inspect_payload 调 normalize）或引用投射常量（recompute 用 G）
  // 时，生成物直接 NameError。同 honest 协议：同目录接线，跨目录告警。
  const fnLoc = new Map<string, Map<string, { path: string }>>();
  for (const [relPath, agg] of byPath) {
    if (isStaticLangId(agg.lang)) continue;
    for (const pi of agg.items) {
      if (pi.kind === 'fn' || pi.kind === 'const') {
        if (!fnLoc.has(agg.lang)) fnLoc.set(agg.lang, new Map());
        fnLoc.get(agg.lang)!.set(pi.name, { path: relPath });
      }
    }
  }
  const programCallables = new Set<string>();
  // 顶层函数返回类型（body 翻译器的 go Result 透传 / `?` 判定要用，见 BodyCtx.fnRets）
  const programFnRets = new Map<string, A.HType | undefined>();
  const knownEnums = new Map<string, Array<{ name: string; unit: boolean }>>();
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind === 'fn') {
        programCallables.add(item.fn.name);
        programFnRets.set(item.fn.name, item.fn.ret);
      }
      if (item.kind === 'const') programCallables.add(item.name);
      if (item.kind === 'enum') {
        knownEnums.set(
          item.name,
          item.variants.map((v) => ({
            name: v.name,
            unit:
              !v.fields ||
              ('named' in v.fields ? v.fields.named.length === 0 : v.fields.tuple.length === 0),
          })),
        );
      }
    }
  }
  // 变体位置索引（lang → 变体名/单例名 → 枚举文件）—— python/ts 展平裸名需要
  const variantLoc = new Map<string, Map<string, { path: string }>>();
  for (const [relPath, agg] of byPath) {
    if (isStaticLangId(agg.lang)) continue;
    for (const pi of agg.items) {
      if (pi.kind === 'enum') {
        if (!variantLoc.has(agg.lang)) variantLoc.set(agg.lang, new Map());
        for (const v of (pi.item as Extract<A.Item, { kind: 'enum' }>).variants) {
          variantLoc.get(agg.lang)!.set(v.name, { path: relPath });
          const unit =
            !v.fields ||
            ('named' in v.fields ? v.fields.named.length === 0 : v.fields.tuple.length === 0);
          if (unit) variantLoc.get(agg.lang)!.set(snakeUpperLocal(v.name), { path: relPath });
        }
      }
    }
  }

  // 每种语言的 crate / 产物根：全部产物的最深公共目录（rust 跨文件 use 的模块根）
  const langBases = new Map<string, string>();
  {
    const byLang = new Map<string, string[]>();
    for (const [rel, a] of byPath) {
      if (isStaticLangId(a.lang)) continue;
      byLang.set(a.lang, [...(byLang.get(a.lang) ?? []), rel]);
    }
    for (const [lang, files] of byLang) langBases.set(lang, commonDirOf(files));
  }

  for (const [relPath, agg] of byPath) {
    const abs = path.resolve(outDir, relPath);
    fs.mkdirSync(path.dirname(abs), { recursive: true });
    const langBase = langBases.get(agg.lang) ?? '';
    let text: string;
    if (isStaticLangId(agg.lang)) {
      // 静态资源：blockres 渲染（{{}} 插值已固化）
      const blockItem = agg.items[0]!.item;
      if (blockItem.kind !== 'blockres') {
        warnings.push(`P-4：${relPath} 为静态目标但项 ${agg.items[0]!.name} 不是 block/static`);
        continue;
      }
      const hit = interp.modules.get(agg.items[0]!.module)?.env.lookup(blockItem.name);
      text =
        typeof hit?.value === 'string'
          ? hit.value
          : await interp.renderBlockres(
              hit?.value as { __blockres: true; item: A.Item; module: string },
            );
      // markdown：块内容在 HSL 里按代码缩进书写，投射后去公共缩进（否则标题行带 4 空格
      // 变成代码块 —— markdownlint MD041 实测「首行必须是 h1」）
      if (agg.lang === 'markdown') {
        const lines = text.split('\n');
        const indents = lines
          .filter((l) => l.trim().length > 0)
          .map((l) => /^\s*/.exec(l)![0].length);
        const cut = indents.length > 0 ? Math.min(...indents) : 0;
        text = lines.map((l) => (l.trim().length > 0 ? l.slice(cut) : l)).join('\n');
      }
    } else {
      // 代码目标：decls 打印器
      const lang = getLang(agg.lang)!;
      const ctxModule = path.relative(entryDir, agg.items[0]!.module);
      const firstModuleAst = program.files.get(agg.items[0]!.module)!;
      // hslLinesOf：跨模块项按各自源文件切片
      const perItemLines = new Map<A.Item, string[]>();
      for (const pi of agg.items) {
        const lm = lineMaps.get(pi.module);
        if (lm?.has(pi.item)) perItemLines.set(pi.item, lm.get(pi.item)!);
      }
      // 跨模块类型项的源码行（供内联声明用，类型声明不使用围栏，无镜像也安全）
      for (const [, tl] of typeLoc) {
        for (const { pi } of tl.values()) {
          if (!perItemLines.has(pi.item)) {
            const lm = lineMaps.get(pi.module);
            if (lm?.has(pi.item)) perItemLines.set(pi.item, lm.get(pi.item)!);
          }
        }
      }
      const ctx = {
        lang,
        module: ctxModule,
        scale,
        enums,
        hslLinesOf: (item: A.Item) =>
          perItemLines.get(item) ?? [`${firstModuleAst.items.length ? '' : ''}`],
        hslSourceOf: (item: A.Item) => (perItemLines.get(item) ?? []).join('\n'),
        // v1.4.10：go 同 package 多文件顶级助手去重（真机 go build 实测修复）
        goHelpersState,
        // v0.2.54 L-9c：BodyEmitter 字面量精度告警通道（→ manifest warnings）
        warn: (m: string) => {
          warnings.push(`${relPath}：${m}`);
        },
        userImpls,
        traits,
        traitDefaults,
        userFns: programCallables,
        fnRets: programFnRets,
      };
      // ---- 跨文件依赖接线：类型（v0.2.4）+ 函数/常量/枚举变体（v0.2.51）----
      const fnDepHeader = importHeaderForFnDeps(
        agg,
        relPath,
        langBase,
        fnLoc,
        variantLoc,
        programCallables,
        knownEnums,
        ctx,
        warnings,
      );
      const extraHeader = [
        ...importHeaderForTypeDeps(agg, relPath, langBase, typeLoc, allTypes, ctx, warnings),
        ...fnDepHeader.lines,
      ];
      text = emitFile(
        lang,
        agg.items,
        ctx,
        extraHeader.length > 0 ? extraHeader : undefined,
        path.posix.basename(relPath, path.posix.extname(relPath)),
      );
      // TS/JS：按实际用法裁剪 import 名单 —— 变体名 / 类型名是按源码引用接线的，翻译后
      // 可能完全用不到（TS 翻译把枚举变体译成字符串 tag，实测 TS6192「All imports ...
      // unused」）。镜像围栏是注释，不参与判定。
      if (agg.lang === 'typescript' || agg.lang === 'javascript') {
        text = preferConst(pruneTsImports(text));
      }
      // Java / C# 跨文件类型告警：类型已顶层（同包/命名空间裸名互见），未投射类型诚实 X-1
      if (agg.lang === 'java' || agg.lang === 'csharp') {
        warnTopLevelTypeRefs(agg, relPath, typeLoc, allTypes, warnings);
      }
    }
    // PowerShell 5.1 读取无 BOM 的 UTF-8 文件会按 ANSI 解码（中文注释变乱码，
    // PSScriptAnalyzer 的 PSUseBOMForUnicodeEncodedFile 同样要求 BOM）
    const writeText = agg.lang === 'powershell' ? `\uFEFF${text}` : text;
    fs.writeFileSync(abs, writeText, 'utf-8');
    const langTier = codegenTier(getLang(agg.lang)!);
    files.push({
      path: relPath,
      lang: agg.lang,
      bytes: Buffer.byteLength(writeText, 'utf-8'),
      items: agg.items.map((i) => (i.kind === 'impl' ? `${i.name} (impl)` : i.name)),
      tier: langTier,
      // 诚实边界：full/logic 文件内逐块回退检测（标记形如 "dhv: <name> 未翻译"）
      ...(langTier === 'full' || langTier === 'logic'
        ? { contract_fallbacks: contractFallbacksOf(text) }
        : {}),
      validation: { ok: true, tool: 'none' },
      format: { status: 'off', tool: '—' },
    });
  }

  // 官方格式化（Lint 第 1 层）：写盘之后、交叉语法校验之前 —— 校验看到的必须是
  // 最终落盘的内容。auto（默认）找不到工具如实记 missing；required 缺席 = 失败。
  const formatMode: FormatMode = opts.format ?? 'auto';
  const formatResults = await formatAll(
    files.map((f) => ({ abs: path.resolve(outDir, f.path), lang: f.lang })),
    formatMode,
  );
  for (const file of files) {
    const abs = path.resolve(outDir, file.path);
    file.format = formatResults.get(abs) ?? { status: 'off', tool: '—' };
    file.bytes = fs.statSync(abs).size;
  }

  // 交叉语法校验（Lint 第 2 层：目标语言真实工具链）
  // 静态格式：json 用 JSON.parse 真解析（v0.2.52 起，修复「YAML 内容投 .json 也标 pass」的校验盲区）；
  // 其余静态格式（yaml/toml/ini/xml/markdown）无宿主校验器可用，保持 embedded（原样搬运，如实标注）。
  if (opts.validate !== false) {
    for (const file of files) {
      if (file.tier === 'static') {
        file.validation = validateStaticGeneratedFile(path.resolve(outDir, file.path), file.lang);
        continue;
      }
      const abs = path.resolve(outDir, file.path);
      file.validation = await validateGeneratedFile(abs, file.lang);
    }
  }

  // manifest
  const manifest = {
    dhv: `dhv-ts ${VERSION}`,
    entry: path.basename(program.entry),
    scale,
    backends: 38,
    generated_at: new Date().toISOString(),
    files: files.map((f) => ({
      path: f.path,
      lang: f.lang,
      tier: f.tier,
      bytes: f.bytes,
      items: f.items,
      ...(f.contract_fallbacks ? { contract_fallbacks: f.contract_fallbacks } : {}),
      syntax_check: f.validation.ok ? 'pass' : 'fail',
      syntax_tool: f.validation.tool,
      syntax_detail: f.validation.detail,
      format_status: f.format.status,
      format_tool: f.format.tool,
      format_detail: f.format.detail,
    })),
    warnings,
    ...(notices.length > 0 ? { notices } : {}),
    protocol: {
      fence: '@dhv:source-map / @dhv:hsl-mirror / @dhv:end-source-map',
      sync: '编辑围栏内 HSL 镜像 → dhv sync <file> 回写 .hsl → dhv emit 重新生成',
      honesty: {
        full: '活体语句翻译（python/typescript/javascript）',
        logic: '语句子集翻译（rust/go/cpp），不可翻译时回退 contract',
        contract: '类型契约 + 签名真实翻译，函数体围栏内嵌 HSL 源镜像 + 未实现标记',
        contract_fallbacks:
          'tier 是语言能力级；本字段列出 full/logic 文件内实际回退 contract 的块名（无此字段 = 全部活体）',
      },
    },
  };
  // outDir 兜底创建：无 project{} / 零投射文件时 byPath 为空，上面的
  // per-file mkdir 不会执行 —— manifest 先写即 ENOENT（实测：emit 无投射
  // 文件的源到不存在目录直接炸）。这里统一确保目录存在（幂等）。
  fs.mkdirSync(path.resolve(outDir), { recursive: true });
  fs.writeFileSync(
    path.resolve(outDir, 'manifest.json'),
    JSON.stringify(manifest, null, 2),
    'utf-8',
  );

  return { outDir, scale, entry: program.entry, files, warnings, notices };
}
