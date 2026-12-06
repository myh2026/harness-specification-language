#!/usr/bin/env bun
// ============================================================================
// tests/run_value_conformance.ts — HSL 双编译器【值级】一致性回归
// ----------------------------------------------------------------------------
// 用法：bun tests/run_value_conformance.ts
//
// 背景（L-11 教训，v0.2.54 第四轮）：
//   run_conformance.sh 只对拍「check 过/不过」结论 —— dhv parser 曾把带后缀
//   整数字面量（250u8）静默解析为 0 且 check 双端全绿（值损坏），结论对拍
//   完全看不见。修复一个 bug，就要关上一类门：值级对拍把「同源 .hsl 的
//   每个字面量在两端的解析值」逐条比对（raw / 十进制值 / 后缀），
//   parse 层静默损坏（归零、舍入、后缀吞字）无处遁形。
//
// v0.2.56 三族扩展（第六轮，L-12/L-13/L-14 实锤之后）：
//   int    : `int\t<raw>\t<十进制值>[u <域>]`
//   float  : `float\t<raw>\t<IEEE754 位模式 16hex>\t<f32|f64|>` —— 位模式是
//            双端唯一可靠等价判据（Rust "inf" vs JS "Infinity"、大数指数形态
//            均不同，字符串格式化不可比）
//   string : `string\t<raw>\t<统一转义 repr>` —— unescape 层吞字/错值（L-12）
//            由此进入机器护栏
//
// 机制：
//   dhv      parse <file> --dump-values   → 上述行流（src/main.rs collect_literals）
//   dhv-ts   本脚本内嵌 AST 遍历（同序：项 → 语句 → 模式/表达式 → 宏 token）
//   比对 = 逐行严格相等（kind \t value \t suffix）
//
// v0.2.73 完整性修复（严格类型检查 tsc --noEmit 揪出）—— 此前两侧遍历都有盲区，
// 且 dhv-ts 侧有会直接崩溃的分支，而 12 个 values 语料恰好都没触发，于是长期
// 「全绿」：
//   · dhv-ts：`if` 分支把 then（表达式）当语句数组迭代（TypeError），`e.else`
//     应为 `e.els`（else 分支字面量从未参与比对）；`struct` 字面量遇简写 /
//     `..base` 字段崩溃；`iflet` / `arrayrep` / `try` / `await` / `range` /
//     `return`·`break` 带值 / 嵌套项 / impl·trait 方法体 完全没有收集；
//     `case 'export'` 是死代码（Item 没有 export 成员，exported 是布尔字段）。
//   · dhv：`while` 条件、`..base`、`[x; n]` 重复数组、闭包参数模式、impl /
//     trait 方法体不进 dump。
//   两侧同步补齐，并以 `control_flow.hsl` / `items_bodies.hsl` 等语料把这些
//   路径真正跑起来。另外补上两道防空转闸：语料目录缺失 / 文件数或字面量总数
//   低于基线即失败（此前目录不存在时打印「0 个用例」并以 0 退出）。
//
// 用例集 = dhv/tests/fixtures/values/*.hsl（专设值域语料库）
// 退出码：0 = 全部一致；1 = 任一文件或字面量不一致，或防空转闸未过。
// ============================================================================
import * as fs from 'node:fs';
import * as path from 'node:path';
import { execFileSync } from 'node:child_process';
import { parseFileSource } from '../dhv-ts/src/parser';
import type * as A from '../dhv-ts/src/ast';

const ROOT = path.resolve(import.meta.dir, '..');
// win32 上 cargo 产物是 dhv.exe —— 不带扩展名时 existsSync 为假，被误判成「dhv 未构建」
const DHV = path.join(ROOT, 'dhv/target/release', process.platform === 'win32' ? 'dhv.exe' : 'dhv');
const VALDIR = path.join(ROOT, 'dhv/tests/fixtures/values');

// ---- 防空转闸（只增不减；下调必须在提交信息里说明原因）----
const MIN_FIXTURES = 15;
const MIN_TOTAL_LITERALS = 171;

// ---- 工具：float IEEE754 位模式 / string 统一转义 repr（与 dhv escape_for_dump 同规则） ----

const fbuf = new ArrayBuffer(8);
const fview = new Float64Array(fbuf);
const uview = new BigUint64Array(fbuf);

function floatBits(v: number): string {
  fview[0] = v;
  return uview[0].toString(16).padStart(16, '0');
}

function escapeForDump(s: string): string {
  let out = '';
  for (const ch of s) {
    const cp = ch.codePointAt(0)!;
    if (ch === '\\') out += '\\\\';
    else if (ch === '"') out += '\\"';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else if (ch === '\0') out += '\\0';
    else if (cp < 0x20) out += `\\x${cp.toString(16).padStart(2, '0')}`;
    else out += ch;
  }
  return out;
}

// ---- dhv-ts 侧：AST 遍历收集字面量（与 dhv main.rs walk 同序） ----

type LitLine = { kind: 'int' | 'float' | 'string'; value: string; suffix: string; raw: string };

function suffixMark(suffix?: string): string {
  return suffix ? `u ${suffix}` : '';
}

/** AST 字面量（表达式位） */
function pushLit(l: A.LitVal, out: LitLine[]): void {
  switch (l.t) {
    case 'int':
      out.push({ kind: 'int', value: String(l.v), suffix: suffixMark(l.suffix), raw: String(l.v) });
      break;
    case 'float':
      // v0.2.56 L-14：`1f32` 修复后走 float 分支（此前 int kind + f32 后缀漂移）
      out.push({ kind: 'float', value: floatBits(l.v), suffix: l.suffix ?? '', raw: String(l.v) });
      break;
    case 'str':
      out.push({ kind: 'string', value: escapeForDump(l.v), suffix: '', raw: l.v });
      break;
    default:
      break; // char / bool 两端一致跳过（与 dhv collect 的 _ => {} 对齐）
  }
}

/** 词法 token 的结构子集：Parser 的 Token 与 token 树里内联的 tok 形状都满足 */
type TokLike = { kind: string; text: string; value?: unknown; suffix?: string };

/** 词法 token 字面量（宏 token 树叶子 / edge 属性值 / 模式位字面量）—— 原文取 token.text */
function pushTokenLit(tok: TokLike, out: LitLine[], neg = false): void {
  const sign = neg ? '-' : '';
  const raw = sign + tok.text;
  if (tok.kind === 'int') {
    const v =
      typeof tok.value === 'bigint'
        ? neg
          ? -tok.value
          : tok.value
        : neg
          ? -Number(tok.value)
          : Number(tok.value);
    out.push({ kind: 'int', value: String(v), suffix: suffixMark(tok.suffix), raw });
  } else if (tok.kind === 'float') {
    out.push({
      kind: 'float',
      value: floatBits(neg ? -Number(tok.value) : Number(tok.value)),
      suffix: tok.suffix ?? '',
      raw,
    });
  } else if (tok.kind === 'string' || tok.kind === 'rawstr') {
    out.push({ kind: 'string', value: escapeForDump(String(tok.value)), suffix: '', raw });
  }
  // char / bool / 标识符：与 dhv 一致跳过
}

function exprLits(e: A.Expr, out: LitLine[]): void {
  switch (e.kind) {
    case 'lit':
      pushLit(e.lit, out);
      break;
    case 'macro':
      // v0.2.56：表达式级宏 token 树叶子字面量（与 dhv walk_token_tree 同序）——
      // 第五轮语料宏内无字面量未暴露，第六轮 string 扩展后失配实锤
      tokenTreeLits(e.tree, out);
      break;
    case 'binary':
      exprLits(e.lhs, out);
      exprLits(e.rhs, out);
      break;
    case 'unary':
      exprLits(e.operand, out);
      break;
    case 'try':
    case 'await':
    case 'cast':
      exprLits(e.expr, out);
      break;
    case 'call':
      exprLits(e.callee, out);
      for (const a of e.args) exprLits(a, out);
      break;
    case 'method':
      exprLits(e.recv, out);
      for (const a of e.args) exprLits(a, out);
      break;
    case 'field':
      exprLits(e.recv, out);
      break;
    case 'index':
      exprLits(e.recv, out);
      exprLits(e.index, out);
      break;
    case 'slice':
      exprLits(e.recv, out);
      if (e.lo) exprLits(e.lo, out);
      if (e.hi) exprLits(e.hi, out);
      break;
    case 'assign':
      exprLits(e.target, out);
      exprLits(e.value, out);
      break;
    case 'if':
      exprLits(e.cond, out);
      exprLits(e.then, out);
      if (e.els) exprLits(e.els, out);
      break;
    case 'iflet':
      patternLits(e.pat, out);
      exprLits(e.expr, out);
      exprLits(e.then, out);
      if (e.els) exprLits(e.els, out);
      break;
    case 'match':
      exprLits(e.expr, out);
      for (const arm of e.arms) {
        patternLits(arm.pattern, out);
        if (arm.guard) exprLits(arm.guard, out);
        exprLits(arm.body, out);
      }
      break;
    case 'block':
    case 'asyncblock':
      stmtsLits(e.stmts, out);
      break;
    case 'loop':
      exprLits(e.body, out);
      break;
    case 'while':
      exprLits(e.cond, out);
      exprLits(e.body, out);
      break;
    case 'whilelet':
      patternLits(e.pat, out);
      exprLits(e.expr, out);
      exprLits(e.body, out);
      break;
    case 'for':
      patternLits(e.pat, out);
      exprLits(e.iter, out);
      if (e.range?.hi) exprLits(e.range.hi, out);
      exprLits(e.body, out);
      break;
    case 'closure':
      for (const p of e.params) patternLits(p.pat, out);
      exprLits(e.body, out);
      break;
    case 'array':
    case 'tuple':
      for (const it of e.items) exprLits(it, out);
      break;
    case 'arrayrep':
      exprLits(e.value, out);
      exprLits(e.count, out);
      break;
    case 'struct':
      for (const f of e.fields) {
        if (f.value) exprLits(f.value, out);
        else if (f.base) exprLits(f.base, out);
      }
      break;
    case 'break':
      if (e.value) exprLits(e.value, out);
      break;
    case 'return':
      if (e.value) exprLits(e.value, out);
      break;
    case 'range':
      if (e.lo) exprLits(e.lo, out);
      if (e.hi) exprLits(e.hi, out);
      break;
    default:
      break; // path / unit / native / continue：无字面量（与 dhv 一致）
  }
}

/** 模式位的字面量：优先用保留的 token（原文 / 后缀 / float 位模式），否则退回值 */
function patternLiteral(lit: Extract<A.Pattern, { kind: 'literal' }>, out: LitLine[]): void {
  if (lit.tok) {
    pushTokenLit(lit.tok, out, lit.neg === true);
    return;
  }
  const value = lit.value;
  if (typeof value === 'bigint' || typeof value === 'number') {
    out.push({ kind: 'int', value: String(value), suffix: '', raw: String(value) });
  } else if (typeof value === 'string') {
    out.push({ kind: 'string', value: escapeForDump(value), suffix: '', raw: value });
  }
}

/** 子模式（TuplePat / StructPat 没有 span，StructPat 没有 segs） */
function patternLits(p: A.Pattern | A.TuplePat | A.StructPat, out: LitLine[]): void {
  switch (p.kind) {
    case 'literal':
      patternLiteral(p, out);
      break;
    case 'tuple':
      for (const it of p.items) patternLits(it, out);
      break;
    case 'struct':
      for (const f of p.fields) patternLits(f.pat, out);
      break;
    case 'or':
      for (const alt of p.alts) patternLits(alt, out);
      break;
    case 'range':
      patternLits(p.lo, out);
      patternLits(p.hi, out);
      break;
    case 'binding':
      if (p.sub) patternLits(p.sub, out);
      break;
    case 'path':
      // 变体模式的载荷：`Some(3)` / `Shape::Rect(1.0, 2.0)` / `Circle { r: 3.0 }`
      // （dhv 的 TupleStruct / Struct 分支一直都在走，此前的 dhv-ts 侧漏了）
      if (p.sub) patternLits(p.sub, out);
      break;
    default:
      break; // wildcard / rest
  }
}

function tokenTreeLits(tt: A.TokenTree, out: LitLine[]): void {
  if (tt.t === 'delim') {
    for (const it of tt.items) tokenTreeLits(it, out);
    return;
  }
  pushTokenLit(tt.tok, out);
}

function stmtsLits(stmts: A.Stmt[], out: LitLine[]): void {
  for (const st of stmts) {
    switch (st.kind) {
      case 'let': {
        patternLits(st.pat, out);
        if (st.init) exprLits(st.init, out);
        if (st.elseBlock) stmtsLits(st.elseBlock, out);
        break;
      }
      case 'item':
        // 块内嵌套项（fn / impl / const …）与 dhv Stmt::Item 同序下探
        itemLits(st.item, out);
        break;
      case 'expr':
        // 对齐 dhv 口径：**带分号**语句位置的宏调用 = macro_invocation_semi →
        // Item::MacroCall（dhv walk 跳过）；表达式位置（let init / match 臂 /
        // 尾表达式）的宏 = Expr::Macro（dump token 树）。
        if (!(st.expr.kind === 'macro' && st.hasSemi === true)) exprLits(st.expr, out);
        break;
      default:
        break; // empty
    }
  }
}

/** 函数定义：形参模式 → 函数体（与 dhv walk_params_lits → walk_block_lits 同序） */
function fnLits(fn: A.FnDef, out: LitLine[]): void {
  for (const p of fn.params) patternLits(p.pat, out);
  if (fn.body) stmtsLits(fn.body, out);
}

function itemLits(item: A.Item, out: LitLine[]): void {
  switch (item.kind) {
    case 'fn':
      fnLits(item.fn, out);
      break;
    case 'impl': {
      // 与 dhv ImplItem::{Fn, Const} 同序（源码顺序）—— dhv 的 items 是混合序列，
      // dhv-ts 拆成 methods / consts 两个数组，这里按 (line, col) 归并还原
      const members: { at: number[]; walk: () => void }[] = [
        ...item.methods.map((m) => ({ at: [m.span.line, m.span.col], walk: () => fnLits(m, out) })),
        ...item.consts.map((c) => ({
          at: [c.span.line, c.span.col],
          walk: () => exprLits(c.value, out),
        })),
      ].sort((x, y) => x.at[0]! - y.at[0]! || x.at[1]! - y.at[1]!);
      for (const m of members) m.walk();
      break;
    }
    case 'trait':
      for (const it of item.items) {
        if (it.kind === 'fn' && it.fn) fnLits(it.fn, out);
        else if (it.kind === 'const' && it.value) exprLits(it.value, out);
      }
      break;
    case 'const':
      exprLits(item.value, out);
      break;
    case 'enum':
      for (const v of item.variants) {
        // dhv-ts 判别式字段名为 discr（dhv 为 discriminant: Literal）—— 带 token 时
        // 原文 / 后缀同口径（`A = 250u8`），否则退回裸值
        if (v.discrTok) pushTokenLit(v.discrTok, out);
        else if (v.discr !== undefined) {
          out.push({ kind: 'int', value: String(v.discr), suffix: '', raw: String(v.discr) });
        }
      }
      break;
    case 'graph':
      for (const gs of item.graph.body) {
        if (gs.t === 'node' && gs.decl.init) exprLits(gs.decl.init, out);
        if (gs.t === 'edge') {
          if (gs.decl.guardExpr) exprLits(gs.decl.guardExpr, out);
          if (gs.decl.guardPattern) patternLits(gs.decl.guardPattern, out);
          // `with retry = 3, label = "x"` 属性值（dhv 的 attr.value 分支）
          for (const attr of gs.decl.attrs) if (attr.tok) pushTokenLit(attr.tok, out);
        }
        if (gs.t === 'stmt') stmtsLits([gs.stmt], out);
        if (gs.t === 'item') itemLits(gs.item, out);
      }
      break;
    default:
      break; // struct / typealias / blockres / import / macrodef / macrocallitem：
    // 无函数体字面量（static/block 资源体的 {{ }} 插值两端一致不入值域对拍）
  }
}

function dhvTsValues(file: string): LitLine[] {
  const src = fs.readFileSync(file, 'utf-8');
  const ast = parseFileSource(src, file);
  const out: LitLine[] = [];
  for (const item of ast.items) itemLits(item, out);
  return out;
}

// ---- dhv 侧：parse --dump-values 输出解析 ----

function dhvValues(file: string): LitLine[] {
  const stdout = execFileSync(DHV, ['parse', file, '--dump-values'], {
    encoding: 'utf-8',
    timeout: 60_000,
  });
  const out: LitLine[] = [];
  for (const line of stdout.split('\n')) {
    if (line.startsWith('int\t')) {
      // `int\t<raw>\t<value>[u 后缀]`；value 也可能是 `OVERFLOW(<raw>)`（后缀域溢出）——
      // 原样保留参与比对，不得静默丢弃（丢行 = 该字面量退出对拍面）
      const cols = line.split('\t');
      const m = /^(.*?)(?:u (i8|i16|i32|i64|i128|isize|u8|u16|u32|u64|u128|usize))?$/.exec(
        cols[2] ?? '',
      );
      if (!m) continue;
      out.push({ kind: 'int', value: m[1]!, suffix: m[2] ? `u ${m[2]}` : '', raw: cols[1] ?? '' });
    } else if (line.startsWith('float\t')) {
      // `float\t<raw>\t<bits 16hex>\t<suffix>`
      const cols = line.split('\t');
      const bits = cols[2] ?? '';
      if (!/^[0-9a-f]{16}$/.test(bits)) continue;
      out.push({ kind: 'float', value: bits, suffix: cols[3] ?? '', raw: cols[1] ?? '' });
    } else if (line.startsWith('string\t')) {
      // `string\t<raw>\t<escaped>`（escaped 不含真实 tab —— 已统一转义）
      const cols = line.split('\t');
      if (cols.length < 3) continue;
      out.push({ kind: 'string', value: cols.slice(2).join('\t'), suffix: '', raw: cols[1] ?? '' });
    }
  }
  return out;
}

// ---- 比对 ----

let pass = 0;
let fail = 0;
let totalLits = 0;
const diffs: string[] = [];

function fmtLits(lits: LitLine[]): string {
  return (
    lits
      .map((l) => `${l.kind}:${l.raw}→${l.value}${l.suffix ? ` [${l.suffix}]` : ''}`)
      .join(', ') || '（无字面量）'
  );
}

if (!fs.existsSync(DHV)) {
  console.error('dhv 未构建（先 cargo build --release）');
  process.exit(1);
}
// 防空转闸 1：语料目录必须存在且文件数不低于基线（此前目录缺失 →「0 个用例」→ 退出码 0）
const files = fs.existsSync(VALDIR)
  ? fs
      .readdirSync(VALDIR)
      .filter((f) => f.endsWith('.hsl'))
      .sort()
  : [];
if (files.length < MIN_FIXTURES) {
  console.error(
    `值级对拍语料不足：${files.length} 个 < 基线 ${MIN_FIXTURES}（目录 ${VALDIR}）—— 对拍面缩水即失败`,
  );
  process.exit(1);
}

console.log(
  `== 值级一致性（${files.length} 个用例 × 双编译器逐字面量比对：int / float / string）==`,
);
for (const f of files) {
  const full = path.join(VALDIR, f);
  let a: LitLine[];
  let b: LitLine[];
  try {
    a = dhvValues(full);
  } catch (err) {
    fail++;
    diffs.push(`${f}: dhv parse 失败（${(err as Error).message.split('\n')[0]}）`);
    continue;
  }
  try {
    b = dhvTsValues(full);
  } catch (err) {
    // 把真实错误带出来 —— 此前统一写成「dhv-ts parse 失败」，遍历器的 TypeError 也被
    // 伪装成解析失败，看不出对拍脚本自己坏了
    fail++;
    diffs.push(`${f}: dhv-ts 解析/遍历失败（${(err as Error).message.split('\n')[0]}）`);
    continue;
  }
  const aStr = a.map((l) => `${l.kind}\t${l.value}\t${l.suffix}`).join('\n');
  const bStr = b.map((l) => `${l.kind}\t${l.value}\t${l.suffix}`).join('\n');
  if (a.length !== b.length || aStr !== bStr) {
    fail++;
    diffs.push(
      `${f}: 字面量序列不一致\n  dhv    (${a.length}): ${fmtLits(a)}\n  dhv-ts (${b.length}): ${fmtLits(b)}`,
    );
  } else {
    pass++;
    totalLits += a.length;
    const kinds = a.reduce<Record<string, number>>((acc, l) => {
      acc[l.kind] = (acc[l.kind] ?? 0) + 1;
      return acc;
    }, {});
    const summary = ['int', 'float', 'string']
      .map((k) => (kinds[k] ? `${k}×${kinds[k]}` : null))
      .filter(Boolean)
      .join(' ');
    console.log(`  ✓ ${f.padEnd(40)} ${summary || '（无字面量）'} 全部一致`);
  }
}

console.log('');
if (fail > 0) {
  console.log('不一致清单：');
  for (const d of diffs) console.log(`  ✗ ${d}`);
}
console.log(`值级一致性: ${pass} 通过 · ${fail} 失败 · 比对字面量 ${totalLits} 个`);
// 防空转闸 2：实际参与比对的字面量总数不低于基线（两侧同步漏走某一分支会让总数缩水）
if (fail === 0 && totalLits < MIN_TOTAL_LITERALS) {
  console.error(
    `值级对拍字面量总数不足：${totalLits} < 基线 ${MIN_TOTAL_LITERALS} —— 对拍面缩水即失败`,
  );
  process.exit(1);
}
process.exit(fail > 0 ? 1 : 0);
