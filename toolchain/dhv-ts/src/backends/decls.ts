// ============================================================================
// dhv-ts/src/backends/decls.ts — 项声明打印器（32 编程语言）
// ----------------------------------------------------------------------------
// 每个语言一个打印器：struct / enum / trait / impl / fn / const / typealias /
// graph 脚手架。声明层是"真实翻译"（合法目标语言语法）；函数体：
//   full/logic 语言 → body.ts 活体翻译，失败回退 contract
//   contract 语言   → @dhv:source-map 围栏内嵌 HSL 原文 + 未实现标记
// 围栏协议（与 dhv/src/sourcemap.rs 对齐，总纲 §6）：
//   {lineComment} @dhv:source-map: <module>:<line>, block: <item>
//   ... 可编辑区 ...
//   {lineComment} @dhv:end-source-map
// 内核代码以 {lineComment} @dhv:generated 标记（不可手改）。
// ============================================================================

import * as A from '../ast';
import { LangSpec } from './registry';
import { escapeRegExp, singleQuotedBody } from './escape';
import { printType } from './typrint';
import { transpileBody, TranspileError, languagePrelude, ident, localIdent } from './body';
import { VERSION } from '../version';

/** 生成物（TS / JS）模板字面量的插值起始符：拼进模板时用常量，不写 `\${`（无效的转义序列） */
const INTERP = '${';

// ---------------------------------------------------------------------------
// 上下文与工具
// ---------------------------------------------------------------------------

export interface EmitCtx {
  lang: LangSpec;
  module: string; // 逻辑模块文件（.hsl 路径，供围栏定位）
  scale: string; // monolith | microkernel
  /** 取该项的 HSL 源码行（按行界近似切片） */
  hslLinesOf(item: A.Item): string[];
  /** 项源码整体文本（去首尾空行） */
  hslSourceOf(item: A.Item): string;
  enums: Map<string, A.Item & { kind: 'enum' }>; // 全程序枚举注册表
  /** go 同 package 多文件顶级助手去重状态（v1.4.10：跨文件共享，首文件注入助手） */
  goHelpersState?: { done: boolean };
  /** v0.2.54 L-9c：emit 期跨后端漂移告警通道 */
  warn?: (msg: string) => void;
  /** 用户自定义方法面：类型名 → { 实例方法（带 self）/ 关联函数（无 self） }。body 翻译器据此
   *  按接收者类型把 `.m()` 直通（与内建同名的 get/len 不再被内建表截胡），`T::f()` → python `T.f()` */
  userImpls?: Map<string, { instance: Set<string>; statics: Set<string> }>;
  /** 全程序 trait 注册表：trait 名 → trait 项。structDecl 据此给实现类型补「未被覆盖的 trait
   *  默认方法」委托（interp 语义：实例上未覆盖的 trait 方法落到默认实现） */
  traits?: Map<string, A.Item & { kind: 'trait' }>;
  /** trait 默认方法面：trait 名 / 实现类型名 → 默认方法名 → 提供默认实现的 trait 名。
   *  body 翻译器据此分派 `T::m()` 静态调用（与 interp 同语义） */
  traitDefaults?: Map<string, Map<string, string>>;
  /** 全程序可调用名（fn / graph / const）：调用点按目标语言命名约定改写（java camelCase） */
  userFns?: Set<string>;
  /** 顶层函数名 → 返回类型（go 的 Result 是 (T, error)：返回位置的透传 / `?` 判定要用） */
  fnRets?: Map<string, A.HType | undefined>;
}

/** `Result<T, E>` 的 T；不是 Result 给 null */
function resultOkOf(ty: A.HType | undefined): A.HType | null {
  if (ty?.kind === 'path' && ty.segs.join('::') === 'Result' && ty.args?.[0]) return ty.args[0];
  return null;
}

/** cpp 顶层函数的前置声明（入口 main 与定义同调改名 hsl_main） */
function cppPrototype(p: P, fn: A.FnDef): string {
  const { head } = fnHeader(p, fn, {});
  const entry = fn.name === 'main' && fn.params.length === 0;
  return `${entry ? head.replace(/^(\S+ )main\(/, '$1hsl_main(') : head};`;
}

export interface P {
  lang: LangSpec;
  ctx: EmitCtx;
  ind: string;
  ty(t: A.HType | undefined): string;
  lc: string; // 行注释前缀
  fence(item: A.Item, name: string, body: string[] | null, indent: string): string[];
  contractFence(item: A.Item, name: string, indent: string): string[];
  unimpl(indent: string, what: string, fn?: A.FnDef): string;
  comment(indent: string, text: string): string;
  strLit(s: string): string;
  params(fn: A.FnDef, typed: boolean): string;
}

/** 注释行（带闭合尾缀的语言如 OCaml `(* ... *)`）；空注释不产生尾随空格 */
function cline(lang: LangSpec, text: string): string {
  if (text.trim() === '') {
    return lang.lineCommentClose
      ? `${lang.lineComment} ${lang.lineCommentClose}`
      : lang.lineComment;
  }
  return lang.lineCommentClose
    ? `${lang.lineComment} ${text} ${lang.lineCommentClose}`
    : `${lang.lineComment} ${text}`;
}

function makeP(ctx: EmitCtx): P {
  const lang = ctx.lang;
  const p: P = {
    lang,
    ctx,
    ind: '    ',
    ty: (t) => printType(t, lang),
    lc: lang.lineComment,
    fence: (item, name, body, indent) => {
      const line = item.span.line;
      const out: string[] = [];
      out.push(
        `${indent}${cline(lang, `@dhv:source-map: ${ctx.module}:${line}, block: ${name}${body ? ' (live)' : ''}`)}`,
      );
      if (body) {
        // 活体翻译区（内核生成，重编译覆盖；HSL 改动经 sync 回写后再 emit 更新此区）
        out.push(...body);
      }
      // HSL 源镜像 —— dhv sync 的回写依据（可编辑区：修改后 dhv sync <file>）
      out.push(
        `${indent}${cline(lang, '@dhv:hsl-mirror — HSL 源镜像（编辑此区后 dhv sync 回写源码）')}`,
      );
      const src = ctx.hslLinesOf(item);
      for (const l of src)
        out.push(
          l.length
            ? `${indent}${cline(lang, l)}`
            : lang.lineCommentClose
              ? `${indent}${lang.lineComment}${lang.lineCommentClose}`
              : '',
        );
      out.push(`${indent}${cline(lang, '@dhv:end-source-map')}`);
      return out;
    },
    contractFence: (item, name, indent) => p.fence(item, name, null, indent),
    unimpl: (indent, what, fn) => unimplFor(lang.id, indent, what, fn),
    comment: (indent, text) => `${indent}${lang.lineComment} ${text}`,
    strLit: (s) => strLitFor(lang.id, s),
    params: (fn, typed) => paramsFor(p, fn, typed),
  };
  return p;
}

function strLitFor(langId: string, s: string): string {
  const body = s
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(/\n/g, '\\n')
    .replace(/\r/g, '\\r')
    .replace(/\t/g, '\\t');
  if (langId === 'python' || langId === 'ruby' || langId === 'lua' || langId === 'julia') {
    return `'${body.replace(/'/g, "\\'")}'`;
  }
  return `"${body}"`;
}

function unimplFor(langId: string, indent: string, what: string, fn?: A.FnDef): string {
  const msg = `dhv: ${what} — HSL 逻辑在 @dhv:source-map 围栏内，运行请用 dhv-ts 或 dhv 编译`;
  switch (langId) {
    case 'python':
      return `${indent}raise NotImplementedError('${singleQuotedBody(msg)}')`;
    case 'typescript':
      return `${indent}throw new Error('${msg}');`;
    case 'javascript':
      return `${indent}throw new Error('${msg}');`;
    case 'rust':
      return `${indent}todo!("${msg}");`;
    case 'go':
      return `${indent}panic("${msg}");`;
    case 'cpp': {
      // contract 桩体只有 throw：命名形参在 -Wall -Werror 下触发 unused-parameter
      // （pattern-tour first_ok.cpp 实测）—— 先逐个 (void) 掉，再抛（诚实回退不变）
      const voids = (fn?.params ?? [])
        .filter((prm) => !prm.self)
        .map((prm) => `${indent}(void)${localIdent(patternName(prm.pat) ?? 'arg', langId)};`);
      return [...voids, `${indent}throw std::runtime_error("${msg}");`].join('\n');
    }
    case 'java':
      return `${indent}throw new UnsupportedOperationException("${msg}");`;
    case 'csharp':
      return `${indent}throw new NotImplementedException("${msg}");`;
    case 'kotlin':
      return `${indent}TODO("${msg}")`;
    case 'swift':
      return `${indent}fatalError("${msg}")`;
    case 'ruby':
      return `${indent}raise NotImplementedError, '${singleQuotedBody(msg)}'`;
    case 'php':
      return `${indent}throw new RuntimeException('${msg}');`;
    case 'lua':
      return `${indent}error('${singleQuotedBody(msg)}')`;
    case 'perl':
      return `${indent}die '${singleQuotedBody(msg)}';`;
    case 'bash':
      return `${indent}echo '${msg.replace(/'/g, "'\\''")}' >&2; return 1`;
    case 'powershell':
      return `${indent}throw '${msg}'`;
    case 'r':
      return `${indent}stop("${msg}")`;
    case 'julia':
      return `${indent}error("${msg}")`;
    case 'scala':
      return `${indent}throw new NotImplementedError("${msg}")`;
    case 'elixir':
      return `${indent}raise "${msg}"`;
    case 'erlang':
      return `${indent}erlang:error(dhv_contract).`;
    case 'haskell':
      return `${indent}error "${msg}"`;
    case 'ocaml':
      return `${indent}failwith "${msg}"`;
    case 'fsharp':
      return `${indent}failwith "${msg}"`;
    case 'zig':
      return `${indent}return error.DhvContract; // ${msg}`;
    case 'nim':
      return `${indent}raise newException(CatchableError, "${msg}")`;
    case 'crystal':
      return `${indent}raise "${msg}"`;
    case 'dart':
      return `${indent}throw UnimplementedError('${msg}');`;
    case 'groovy':
      return `${indent}throw new UnsupportedOperationException('${msg}')`;
    case 'objectivec':
      return `${indent}@throw [NSException exceptionWithName:@"DhvContract" reason:@"${msg}" userInfo:nil];`;
    case 'd':
      return `${indent}throw new Exception("${msg}");`;
    case 'vb':
      return `${indent}Throw New NotImplementedException("${msg}")`;
    default:
      return `${indent}/* ${msg} */`;
  }
}

/** 参数表打印（typed=输出类型；self 参数交给各打印器处理） */
function paramsFor(p: P, fn: A.FnDef, typed: boolean): string {
  const out: string[] = [];
  for (const prm of fn.params) {
    if (prm.self) continue; // 由调用方处理
    // Rust：HSL 的 `mut name: T` 形参在函数体内会被重新赋值（while-let 循环用
    // 变量驱动是最常见形态），不带 mut 会直接 E0384（count_down 实测）
    const mutKw =
      p.lang.id === 'rust' && (prm.mut || (prm.pat.kind === 'binding' && prm.pat.mut))
        ? 'mut '
        : '';
    // 形参是局部绑定：保留字与生成物引用的预置名都避让（与函数体内的使用点 localIdent 同调）
    const name = `${mutKw}${localIdent(patternName(prm.pat) ?? 'arg', p.lang.id)}`;
    if (typed && prm.ty) {
      out.push(typedParam(p, name, prm.ty));
    } else {
      out.push(name);
    }
  }
  return out.join(', ');
}

function typedParam(p: P, name: string, ty: A.HType): string {
  switch (p.lang.id) {
    case 'python':
      return `${name}: ${p.ty(ty)}`;
    case 'typescript':
      return `${name}: ${p.ty(ty)}`;
    case 'rust':
      return `${name}: ${p.ty(ty)}`;
    case 'go':
      return `${name} ${p.ty(ty)}`;
    case 'cpp':
      // 聚合类型按 const 引用传参：HSL 参数不可变（S-4），按值传递大对象是纯拷贝开销
      // （clang-tidy performance-unnecessary-value-param 实测）。标量 / 已带引用语义的类型照旧。
      return ty.kind === 'path' &&
        ty.segs.length === 1 &&
        ['String', 'Vec', 'HashMap'].includes(ty.segs[0]!)
        ? `const ${p.ty(ty)}& ${name}`
        : `${p.ty(ty)} ${name}`;
    case 'java':
    case 'csharp':
    case 'dart':
    case 'groovy':
      return `${p.ty(ty)} ${name}`;
    case 'kotlin':
    case 'swift':
    case 'scala':
      // 类型后置冒号语法：fun f(x: T) / func f(x: T) / def f(x: T)
      return `${name}: ${p.ty(ty)}`;
    case 'crystal':
      // crystal 的解析器要求冒号前有空格：def f(x : T)
      return `${name} : ${p.ty(ty)}`;
    case 'php':
      return `${p.ty(ty)} $${name}`;
    case 'powershell': {
      // PowerShell 的类型约束必须加方括号（[long]$x）：typrint 对内建标量已带括号，
      // 用户类型（Action）不带 —— 此前直接拼成 `Action$action`，Parser 直接报语法错
      const t = p.ty(ty);
      return `${t.startsWith('[') ? t : `[${t}]`}$${name}`;
    }
    case 'vb':
      return `ByVal ${name} As ${p.ty(ty)}`;
    case 'haskell':
      return `(${name} :: ${p.ty(ty)})`;
    case 'ocaml':
    case 'fsharp':
      return `(${name} : ${p.ty(ty)})`;
    // R / Elixir / Ruby 是动态语言：函数形参不带类型（`function(action: Action)` 是 Rscript
    // 报错；`def f(action: Action)` 被 Elixir / Ruby 解析成关键字参数，elixirc / ruby 实测）
    case 'r':
    case 'elixir':
    case 'ruby':
      return name;
    // Julia 的带类型形参是 `name::T`（`name: T` 被解析成关键字参数标签，julia include 实测）
    case 'julia':
      return `${name}::${p.ty(ty)}`;
    default:
      return `${name}: ${p.ty(ty)}`;
  }
}

export function patternName(pat: A.Pattern): string | undefined {
  if (pat.kind === 'binding') return pat.name;
  if (pat.kind === 'wildcard') return '_';
  if (pat.kind === 'path') return pat.segs[pat.segs.length - 1];
  return undefined;
}

/**
 * 形参名加 `_` 前缀（TS/JS 的「刻意未用」约定）：仅改参数列表里、类型注解之前的
 * 标识符；类型实参（`Map<string, number>`）与已带下划线的名字不动。
 */
function muffleParamNames(head: string): string {
  const open = head.indexOf('(');
  const close = head.lastIndexOf(')');
  if (open < 0 || close <= open) return head;
  const inner = head.slice(open + 1, close);
  // 按顶层逗号切段（<>、()、[] 内的逗号不是分隔符）
  const segs: string[] = [];
  let depth = 0;
  let cur = '';
  for (const ch of inner) {
    if ('<([{'.includes(ch)) depth++;
    else if ('>)]}'.includes(ch)) depth--;
    if (ch === ',' && depth === 0) {
      segs.push(cur);
      cur = '';
    } else cur += ch;
  }
  segs.push(cur);
  const muffled = segs.map((seg) => {
    const m = seg.match(/^(\s*)([A-Za-z_$][\w$]*)(\??\s*:)/);
    if (!m || m[2]!.startsWith('_')) return seg;
    return `${m[1]}_${m[2]}${seg.slice((m[1]! + m[2]!).length)}`;
  });
  return head.slice(0, open + 1) + muffled.join(',') + head.slice(close);
}

/** 顶层 fn 的声明签名前缀（含 async / 返回类型），返回 [声明头, 是否需要体] */
function fnHeader(
  p: P,
  fn: A.FnDef,
  opts: { isMethod?: boolean; selfType?: string } = {},
): { head: string; ret: string } {
  const L = p.lang.id;
  const asyncKw = fn.isAsync
    ? L === 'python'
      ? 'async '
      : L === 'rust'
        ? 'async '
        : L === 'typescript' || L === 'javascript'
          ? 'async '
          : ''
    : '';
  // 命名约定：Java / Kotlin / Haskell / C# / Scala 的方法名必须是 camelCase
  // （checkstyle MethodName、ktlint / detekt FunctionNaming、hlint Use camelCase 实测）；
  // python / rust / go 保持 snake_case。HSL 源名与围栏块名不受影响（sync 仍按原名回写）。
  // 函数名按目标语言避让保留字（HSL 函数名 `double` 投 cpp 撞关键字 —— Result 探针
  // clang++ 真机实测）；调用点（body 的 userCallName）与跨文件接线同调
  const name = ['java', 'kotlin', 'haskell', 'csharp', 'scala', 'groovy', 'dart', 'nim'].includes(L)
    ? camel(fn.name)
    : ident(fn.name, L);
  const params = p.params(fn, true);
  const selfP = opts.isMethod
    ? (L === 'rust' ? rustSelfParam(fn) : methodSelfParam(p, opts.selfType ?? 'Self')) +
      (params ? ', ' : '')
    : '';
  const retTy = fn.ret ? p.ty(fn.ret) : '';
  const unit = p.lang.types.unit ?? 'void';
  switch (L) {
    case 'python':
      return { head: `${asyncKw}def ${name}(${selfP}${params})`, ret: ` -> ${retTy || unit}` };
    case 'typescript':
    case 'javascript':
      return {
        head: `${asyncKw}function ${name}(${selfP}${params})`,
        ret: retTy ? `: ${retTy}` : '',
      };
    case 'rust':
      return {
        head: `${asyncKw}${opts.isMethod ? '' : 'pub '}fn ${name}(${selfP}${params})`,
        ret: retTy ? ` -> ${retTy}` : '',
      };
    case 'go':
      return { head: `func ${name}(${selfP}${params})`, ret: retTy ? ` ${goRet(retTy)}` : '' };
    case 'cpp':
      return { head: `${retTy || 'void'} ${name}(${selfP}${params})`, ret: '' };
    case 'java':
      return { head: `static ${retTy || 'Object'} ${name}(${selfP}${params})`, ret: '' };
    case 'csharp':
      return { head: `public static ${retTy || 'object'} ${name}(${selfP}${params})`, ret: '' };
    case 'kotlin':
      return {
        head: `${fn.isAsync ? 'suspend ' : ''}fun ${name}(${selfP}${params})`,
        ret: retTy ? `: ${retTy}` : '',
      };
    case 'swift':
      return {
        head: `func ${name}(${selfP}${params})${fn.isAsync ? ' async' : ''}`,
        ret: retTy ? ` -> ${retTy}` : '',
      };
    case 'ruby':
      return {
        head: `def ${name}(${selfP.replace(/: /g, ', ') && ''}${selfP ? 'self, ' : ''}${params})`,
        ret: '',
      };
    case 'php':
      return { head: `function ${name}(${selfP}${params})`, ret: retTy ? `: ${retTy}` : '' };
    case 'lua':
      return { head: `function ${name}(${selfP}${params})`, ret: '' };
    case 'perl':
      return { head: `sub ${name} {`, ret: '' };
    case 'bash':
      return { head: `${name}() {`, ret: '' };
    case 'powershell':
      return { head: `function ${name} {`, ret: '' };
    case 'r':
      return { head: `${name} <- function(${selfP}${params})`, ret: '' };
    case 'julia':
      return { head: `function ${name}(${selfP}${params})`, ret: retTy ? `::${retTy}` : '' };
    case 'scala':
      return { head: `def ${name}(${selfP}${params})`, ret: retTy ? `: ${retTy}` : '' };
    case 'elixir': {
      // 契约桩的函数体不使用形参：统一加 `_` 前缀（elixirc --warnings-as-errors：
      // unused variable）；接收者 self 同理
      const silent = [
        selfP,
        ...params
          .split(', ')
          .filter(Boolean)
          .map((x) => `_${x}`),
      ]
        .filter(Boolean)
        .join(', ');
      return { head: `def ${name}(${silent}) do`, ret: '' };
    }
    case 'erlang':
      return { head: `${name}(${selfP}${params}) ->`, ret: '' };
    case 'haskell':
      // 真实签名行（haskell 分支的 fnDecl 自行打印；这里仅供需要 head 的调用方）
      return { head: `${name} :: ${haskellFnSig(p, fn)}`, ret: '' };
    case 'ocaml':
      return { head: `let ${name} ${selfP}${params}`, ret: '' };
    case 'fsharp':
      return { head: `let ${name} (${selfP}${params})`, ret: '' };
    case 'zig':
      return { head: `fn ${name}(${selfP}${params})`, ret: retTy ? ` ${retTy}` : ' void' };
    case 'nim':
      return { head: `proc ${name}*(${selfP}${params})`, ret: retTy ? `: ${retTy}` : '' };
    case 'crystal':
      return { head: `def ${name}(${selfP}${params})`, ret: retTy ? ` : ${retTy}` : '' };
    case 'dart':
      return {
        head: `${fn.isAsync ? 'async ' : ''}${retTy || 'dynamic'} ${name}(${selfP}${params})`,
        ret: '',
      };
    case 'groovy':
      return { head: `${retTy || 'def'} ${name}(${selfP}${params})`, ret: '' };
    case 'objectivec':
      return { head: `${retTy || 'id'} ${name}(${selfP}${params})`, ret: '' };
    case 'd':
      return { head: `${retTy || 'void'} ${name}(${selfP}${params})`, ret: '' };
    case 'vb':
      return { head: `Function ${name}(${selfP}${params})`, ret: ` As ${retTy || 'Object'}` };
    default:
      return { head: `function ${name}(${selfP}${params})`, ret: retTy ? ` -> ${retTy}` : '' };
  }
}

function goRet(retTy: string): string {
  // Go 的 Result 映射 (T, error) → 多返回值签名。括号必须保留：`func f() int64, error`
  // 不是合法签名（gc：「expected ';', found ','」—— Result 探针真机实测）；此前剥掉外层括号，
  // 任何返回 Result 的 go 函数都编译不过
  return retTy;
}

/** rust 方法接收者：按 HSL 的 self 形参形态还原（`mut self` 才允许 `self.x = ..` 赋值） */
function rustSelfParam(fn: A.FnDef): string {
  switch (fn.params.find((x) => x.self)?.self) {
    case 'mutvalue':
      return 'mut self';
    case 'ref':
      return '&self';
    case 'refmut':
      return '&mut self';
    default:
      return 'self';
  }
}

function methodSelfParam(p: P, selfType: string): string {
  switch (p.lang.id) {
    case 'python':
      return `self`;
    case 'typescript':
    case 'javascript':
      return `this: ${selfType}`;
    case 'rust':
      return `self: &${selfType}`;
    case 'go':
      return `self *${selfType}`;
    case 'cpp':
      return `${selfType}& self`;
    default:
      return `self`;
  }
}

// ---------------------------------------------------------------------------
// 主入口
// ---------------------------------------------------------------------------

export interface ProjectedItem {
  item: A.Item;
  module: string; // 定义所在 .hsl（可能与 ctx.module 不同——跨模块投射）
  kind: string; // item.kind
  name: string;
}

/**
 * 只打印单个类型项的声明（struct/enum/trait/typealias，无围栏无镜像）——
 * 用于 cpp 后端的跨文件类型内联（ODR 兼容：与被投射文件中的定义逐字一致）。
 * 非类型项返回空数组（调用方过滤）。
 */
export function emitTypeDeclOnly(lang: LangSpec, pi: ProjectedItem, ctx: EmitCtx): string[] {
  if (pi.kind !== 'struct' && pi.kind !== 'enum' && pi.kind !== 'trait' && pi.kind !== 'typealias')
    return [];
  const p = makeP(ctx);
  return emitItem(p, pi, [pi]);
}

/** 生成一个物理文件的全部内容。items 为投射到该文件的全部逻辑项。 */
export function emitFile(
  lang: LangSpec,
  items: ProjectedItem[],
  ctx: EmitCtx,
  extraHeader?: string[],
  fileStem?: string,
): string {
  const p = makeP(ctx);
  const out: string[] = [];
  const L = lang.id;

  // ---- 文件头（@dhv:generated 内核标记，不可手改）----
  // go：同 package 多文件助手去重（v1.4.10 真机 go build 实测：重复声明 = 编译错误）
  let goSkipHelpers = false;
  if (lang.id === 'go' && ctx.goHelpersState) {
    goSkipHelpers = ctx.goHelpersState.done;
    ctx.goHelpersState.done = true;
  }
  out.push(...fileHeader(p, items, goSkipHelpers, fileStem));
  if (extraHeader) {
    // v0.2.51：接线 import 置于「运行期助手」def 之前 —— 此前附加在助手之后，
    // 在「exec 裸函数体」消费形态（tests/hsl 语义级验证）下 `from color import Red`
    // 会遮蔽消费方在 exec 命名空间提供的同名桩类（isinstance 判定失效）。
    // 置于助手前既符合 import 靠近文件头的惯例，也消除遮蔽。
    const helperIdx = out.findIndex((l) => l.includes('运行期助手'));
    if (helperIdx >= 0) out.splice(helperIdx, 0, ...extraHeader, '');
    else out.push(...extraHeader);
  }

  // ---- 项按 类别排序：类型 → trait → impl → fn → graph ----
  const order: Record<string, number> = {
    struct: 0,
    enum: 1,
    typealias: 2,
    const: 3,
    trait: 4,
    impl: 5,
    fn: 6,
    graph: 7,
    blockres: 8,
  };
  const sorted = [...items].sort((a, b) => (order[a.kind] ?? 9) - (order[b.kind] ?? 9));

  const bodyLines: string[] = [];
  // Java / C# / Elixir 分流：类型项（record/sealed/interface/struct/enum）顶层合法；仅
  // fn/const/impl/graph 需宿主（Java：顶层函数/常量非法；C#：方法/常量必须属于 class；
  // Elixir：`def` 只能出现在 `defmodule` 内 —— 此前裸函数落在模块外，elixirc 报
  // 「cannot invoke def/2 outside module」）。三者同构，仅 wrapper 语法不同
  const wrapLang = L === 'java' || L === 'csharp' || L === 'elixir';
  const isTypeItem = (pi: ProjectedItem): boolean =>
    pi.kind === 'struct' || pi.kind === 'enum' || pi.kind === 'trait' || pi.kind === 'typealias';
  const typeLines: string[] = [];
  const hostLines: string[] = [];
  // cpp：函数定义按源序排列，入口 main 调「源序在后」的同文件函数时没有原型就编译不过
  // （clang++ 真机实测：use of undeclared identifier）—— 类型 / impl 之后、首个定义之前，
  // 给文件内全部顶层函数补前置声明
  let cppPrototypesDone = false;
  for (const pi of sorted) {
    if (L === 'cpp' && !cppPrototypesDone && pi.kind === 'fn') {
      cppPrototypesDone = true;
      const protos = sorted
        .filter((q) => q.kind === 'fn')
        .map((q) => cppPrototype(p, (q.item as Extract<A.Item, { kind: 'fn' }>).fn));
      if (protos.length > 0)
        bodyLines.push('', '// @dhv:generated — 前置声明（函数定义按源序排列）', ...protos);
    }
    const itemLines = emitItem(p, pi, items);
    if (wrapLang) {
      if (isTypeItem(pi)) {
        typeLines.push('', ...itemLines);
      } else {
        hostLines.push('', ...itemLines);
      }
    } else {
      bodyLines.push('', ...itemLines);
    }
  }

  // Java / C#：类型顶层声明（同包/同命名空间裸名互见，跨文件引用无需限定）+
  // 宿主 class 仅色 fn/const/impl（顶层函数/常量非法）——
  // 宿主名 Dhv<文件名 stem>（每文件唯一，防同模块多文件互撞；
  // 前缀防与顶层类型名碰撞；package-private / internal：无需匹配文件名）
  if (wrapLang && sorted.length > 0) {
    out.push(...typeLines);
    if (hostLines.length > 0 && L === 'elixir') {
      // 宿主模块名取首个非类型项的名字（与 Rust 引擎同形：describe.ex → DescribeAction）；
      // Elixir 的模块名必须是大写开头的别名
      const hosted = sorted.filter((pi) => !isTypeItem(pi));
      out.push('', `defmodule ${capitalize(camel(hosted[0]?.name ?? fileStem ?? 'Hsl'))} do`);
      for (const ln of hostLines) out.push(ln === '' ? '' : `  ${ln}`);
      out.push('end');
    } else if (hostLines.length > 0) {
      const cls = javaHostClass(fileStem ?? items[0]?.module);
      // Java：class Dhv<Stem> { ... }；C#：internal static class Dhv<Stem> { ... }
      // （static class：所有成员必须 static，与 fn/const 投射形态一致；防实例化）
      const opener = L === 'csharp' ? `internal static class ${cls} {` : `class ${cls} {`;
      out.push('', opener);
      for (const ln of hostLines) out.push(ln === '' ? '' : `    ${ln}`);
      out.push('}');
    }
  } else {
    out.push(...bodyLines);
  }
  // F#：库文件的第一个语句必须是 namespace / module 声明（dotnet build 实测 FS0222）。
  // 模块名带 Types 后缀：模块与其中的同名类型（`module Action` + `type Action`）会让
  // 引用方在 `open Action` 后把 `Action` 解析成模块、报「未定义类型」（dotnet build 实测）
  if (L === 'fsharp') {
    const stem = (fileStem ?? items[0]?.name ?? 'Hsl').replace(/\W/g, '');
    out.unshift(`module ${stem.charAt(0).toUpperCase() + stem.slice(1)}Types`, '');
  }
  // VB：命名空间级不允许独立语句（只允许 Module/Class 等声明）—— 整个文件包进 Module
  // （dotnet build 实测 BC30001「语句在命名空间中无效」）
  if (L === 'vb') {
    const stem = (fileStem ?? items[0]?.name ?? 'Hsl').replace(/\W/g, '');
    out.unshift(`Module Dhv${stem.charAt(0).toUpperCase() + stem.slice(1)}`, '');
    out.push('', 'End Module');
  }

  // 语言收尾
  if (L === 'php') {
    const text = out.join('\n');
    // `<?php` 之后必须空一行（php-cs-fixer 的 blank_line_after_opening_tag 实测）
    if (!text.startsWith('<?php')) return `<?php\n\n${text}\n`;
  }
  if (L === 'perl') out.push('1;');
  if (L === 'erlang') out.push('');

  // bash：shebang 必须是首行（shellcheck SC2148 实测：无 shebang 时不做 shell 相关检查）
  if (L === 'bash') out.unshift('#!/usr/bin/env bash', '');

  // Java / Kotlin：通配导入按实际用量展开（checkstyle AvoidStarImport、ktlint
  // no-wildcard-imports 都是默认规则）。Kotlin 的 Map/List 来自 kotlin.collections
  // 自动导入，java.util.* 整行删除即可。
  if (L === 'java' || L === 'kotlin') {
    const idx = out.indexOf(L === 'java' ? 'import java.util.*;' : 'import java.util.*');
    if (idx >= 0) {
      if (L === 'java') {
        const body = out.filter((_, i) => i !== idx).join('\n');
        const types = [
          'Map',
          'List',
          'Set',
          'Optional',
          'Objects',
          'Arrays',
          'ArrayList',
          'HashMap',
          'HashSet',
          'Collections',
        ];
        const used = types.filter((t) => new RegExp(`\\b${t}\\b`).test(body));
        out.splice(idx, 1, ...used.map((t) => `import java.util.${t};`));
      } else {
        out.splice(idx, 1);
      }
    }
  }

  // v1.4.10 go：import 按需裁剪（真机 go build 实测：未使用 import = 编译错误）。
  // import 块之后正文无 `pkg.` 引用的包从 import 中移除；全部未用则替换为空白导入。
  if (L === 'go') return trimGoImports(out);

  // haskell：stdlib 导入按正文用量注入 + 跨文件导入按正文用量裁剪
  // （-Wall 的 -Wunused-imports 把未使用的导入判为错误）
  if (L === 'haskell') return finalizeHaskell(out);

  // v0.5.4 python：导入按需化（ruff F401 清零 + Protocol F821 修复）
  if (L === 'python') return finalizePython(out);

  return (
    out
      .join('\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim() + '\n'
  );
}

/**
 * haskell 文件收尾：stdlib 导入按正文实际用量注入到 module 行之后，跨文件导入
 * （emit.ts 生成的 `import Mod (A, B)`）按正文用量裁剪名字 —— `ghc -Wall -Werror`
 * 把未使用的导入判为错误。注释行里出现同名类型（HSL 源镜像）不算用量。
 */
function finalizeHaskell(lines: string[]): string {
  const modIdx = lines.findIndex((l) => /^module \S+ where$/.test(l));
  const isImport = (l: string): boolean => /^import \S+/.test(l);
  // 正文（不含导入行）里出现的名字才算用量
  const bodyText = lines.filter((l) => !isImport(l)).join('\n');
  const used = (name: string): boolean => new RegExp(`\\b${escapeRegExp(name)}\\b`).test(bodyText);
  const kept: string[] = [];
  for (const ln of lines) {
    const m = ln.match(/^import (\S+) \((.+)\)$/);
    if (!m) {
      kept.push(ln);
      continue;
    }
    const names = m[2]!.split(', ').filter(used);
    if (names.length > 0) kept.push(`import ${m[1]} (${names.join(', ')})`);
  }
  const std: string[] = [];
  if (used('Int64')) std.push('import Data.Int (Int64)');
  // 逐个名字成行：只用到 Word32 时一并导入 Word64 会触发 -Wunused-imports
  if (used('Word32')) std.push('import Data.Word (Word32)');
  if (used('Word64')) std.push('import Data.Word (Word64)');
  if (used('Map')) std.push('import Data.Map (Map)');
  if (used('Set')) std.push('import Data.Set (Set)');
  if (modIdx >= 0 && std.length > 0) kept.splice(modIdx + 1, 0, ...std);
  return (
    kept
      .join('\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim() + '\n'
  );
}

/**
 * v0.5.4：python 导入按需化（ruff F401 清零）。
 * 头部的 `# __DHV_PY_IMPORTS__` 占位标记按正文实际用量替换为导入块：
 *   dataclass/field ← @dataclass / field( 装饰与默认值
 *   math ← math. 路径引用（std/math 映射）
 *   Any ← 无类型注解参数兜底（p.ty 之外的裸 Any）
 *   Protocol ← trait 投射 class X(Protocol)（此前从未导入 —— F821 实测）
 *   Optional/Dict/List/Callable ← 遗留形态兜底（现映射为内建泛型，通常为空）
 * 排序遵循 isort（I001）：__future__ 独立段 → stdlib 按模块名排序；
 * 随后的跨文件 import（extraHeader）与 stdlib 块之间补空行分段。
 */
function finalizePython(lines: string[]): string {
  const markerIdx = lines.indexOf('# __DHV_PY_IMPORTS__');
  if (markerIdx < 0)
    return (
      foldReturnAssignments(lines)
        .join('\n')
        .replace(/\n{3,}/g, '\n\n')
        .trim() + '\n'
    );

  // ---- 1. 抽取全部顶层 import（跨文件 extraHeader 在标记后；本函数统一收编） ----
  // from X import A, B as C  /  import X
  const importLineIdx = new Set<number>();
  const fromImports = new Map<string, Set<string>>(); // module → names（含别名原样保留）
  const plainImports = new Set<string>();
  for (let i = markerIdx + 1; i < lines.length; i++) {
    const ln = lines[i]!;
    if (ln.startsWith('    ') || ln.startsWith('\t')) continue;
    const m = ln.match(/^from ([A-Za-z_][\w.]*) import (.+)$/);
    if (m) {
      if (m[1] === '__future__') continue; // 已在头部
      if (!fromImports.has(m[1]!)) fromImports.set(m[1]!, new Set());
      for (const name of m[2]!
        .split(',')
        .map((s) => s.trim())
        .filter((s) => s.length > 0)) {
        fromImports.get(m[1]!)!.add(name);
      }
      importLineIdx.add(i);
      continue;
    }
    const m2 = ln.match(/^import ([A-Za-z_][\w.]*)$/);
    if (m2) {
      plainImports.add(m2[1]!);
      importLineIdx.add(i);
    }
  }

  // ---- 2. 用量扫描（正文 = 非 import 行；注释行剥离 —— @dhv:hsl-mirror
  // 镜像里的名字是注释不是代码，ruff 不认（main.py 实测：contract 回退文件
  // 引用全在镜像注释里 → 导入被误判「已用」→ F401）） ----
  const codeLines = lines
    .filter((_, i) => !importLineIdx.has(i))
    .map((l) => (l.trimStart().startsWith('#') ? '' : l));
  const bodyText = codeLines.join('\n');
  const nameUsed = (name: string): boolean => {
    const bare = name.replace(/\s+as\s+\w+$/i, '');
    const local = name.replace(/^.*\s+as\s+/i, '');
    const probe = bare === local ? bare : local;
    return new RegExp(`\\b${escapeRegExp(probe)}\\b`).test(bodyText);
  };

  // ---- 3. 标准库按需（dataclass/field/math/typing 族 + 助手的 json/re） ----
  // isort 口径：同一 stdlib 段内 `import x` 在前、`from x import y` 在后，各自按名升序。
  const uses = {
    dataclass: /@dataclass\b/.test(bodyText),
    field: /\bfield\s*\(/.test(bodyText),
    any: /\bAny\b/.test(bodyText),
    // 只看 `class X(Protocol)` 基类用法：裸词 Protocol 也可能是枚举变体名
    // （zcode 的 ZcodeError::Protocol —— 误判会与 typing.Protocol 撞名，F811/N818 实测）
    protocol: /\bclass \w+\(Protocol\)/.test(bodyText),
    optional: /\bOptional\b/.test(bodyText),
    dict: /\bDict\b/.test(bodyText),
    list: /\bList\b/.test(bodyText),
    callable: /\bCallable\b/.test(bodyText),
    // cast：助手把 Any 收窄成具体容器类型时用（pyright strict 的 reportUnknown* 实测：
    // isinstance(Any, list) 得到 list[Unknown]，必须 cast 成 list[Any]）
    cast: /\bcast\(/.test(bodyText),
  };
  const stdlibPlain = new Set(['json', 'math', 're']);
  const stdFrom: string[] = [];
  // UP035：Callable 的规范位置是 collections.abc（ruff 0.17 实测）
  if (uses.callable) stdFrom.push('from collections.abc import Callable');
  if (uses.dataclass || uses.field) {
    const names = [uses.dataclass ? 'dataclass' : '', uses.field ? 'field' : ''].filter(
      (s) => s.length > 0,
    );
    stdFrom.push(`from dataclasses import ${names.join(', ')}`);
  }
  const typingNames = [
    uses.any ? 'Any' : '',
    uses.dict ? 'Dict' : '',
    uses.list ? 'List' : '',
    uses.optional ? 'Optional' : '',
    uses.protocol ? 'Protocol' : '',
    // isort 口径按 ASCII 排序：大写名在前，cast（小写）必须排在最后
    uses.cast ? 'cast' : '',
  ].filter((s) => s.length > 0);
  if (typingNames.length > 0) stdFrom.push(`from typing import ${typingNames.join(', ')}`);

  // ---- 4. 跨文件导入裁剪（F401 清零）+ 同模块合并（I001/I 重复行治理） ----
  const thirdParty: string[] = [];
  for (const [mod, names] of [...fromImports.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    // 名字排序（isort I001：from X import A, B, C 需按名字升序）
    const kept = [...names]
      .filter(nameUsed)
      .sort((a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' }));
    if (kept.length > 0) thirdParty.push(`from ${mod} import ${kept.join(', ')}`);
  }
  const keptPlain = [...plainImports].filter((m) =>
    new RegExp(`\\b${escapeRegExp(m)}\\.`).test(bodyText),
  );
  const stdPlain = keptPlain.filter((m) => stdlibPlain.has(m)).sort();
  for (const m of keptPlain.filter((m) => !stdlibPlain.has(m)).sort())
    thirdParty.push(`import ${m}`);
  const std: string[] = [...stdPlain.map((m) => `import ${m}`), ...stdFrom];

  // ---- 5. prelude 变体类按需注入（F821：模式匹配引用 Result::Ok/Err、
  // Option::Some 时生成最小桩类 —— 生成物此前引用未定义名，py_compile 不查
  // 名字解析故语法校验绿，ruff F821 实测抓到）。仅当未被跨文件导入时注入。
  const importedNames = new Set([...fromImports.values()].flatMap((s) => [...s]));
  const variantStubs: string[] = [];
  for (const vn of ['Ok', 'Err', 'Some']) {
    if (importedNames.has(vn)) continue;
    if (new RegExp(`\\b${vn}\\b`).test(bodyText)) {
      // 纯 class 桩（f0 位置字段）：模式匹配 isinstance + .f0 访问即可用；
      // 不用 @dataclass —— 零 import 依赖，消费者侧的桩定义可覆盖
      variantStubs.push(
        `class ${vn}:  # noqa: D101`,
        `    def __init__(self, f0: Any = None) -> None:  # noqa: D107, ANN401`,
        `        self.f0 = f0`,
        '',
      );
    }
  }

  // ---- 6. 重组：标记位置放 stdlib 块；空行分段；跨文件块 + 变体桩紧随 ----
  const replacement: string[] = [];
  if (std.length > 0 || thirdParty.length > 0) replacement.push('');
  replacement.push(...std);
  if (std.length > 0 && thirdParty.length > 0) replacement.push('');
  replacement.push(...thirdParty);
  if (variantStubs.length > 0) {
    // __future__ 行与首语句（桩类）之间同样需要两个空行（I001）
    replacement.push('', '');
    replacement.push(...variantStubs);
  }

  const out: string[] = [];
  // ANN401（Any 注解）：运行期助手按定义接收任意类型 —— 逐行 noqa（只豁免这些 def 行）
  const withNoqa = (l: string): string =>
    /^def _dhv_\w+\(.*Any/.test(l) ? `${l}  # noqa: ANN401` : l;
  // 导入区后的空行数：紧跟注释 → 1 行（isort 实测）；首语句是 def/class → 2 行（PEP 8 / I001）
  let nextMeaningful = markerIdx + 1;
  while (
    nextMeaningful < lines.length &&
    (importLineIdx.has(nextMeaningful) || lines[nextMeaningful]!.trim() === '')
  )
    nextMeaningful++;
  const nextIsComment = (lines[nextMeaningful] ?? '').trimStart().startsWith('#');
  // ---- 入口守卫挪到文件末尾 ----
  // python 的 def 不提升：守卫紧跟在 main 的 def 之后（fnDecl 原位发射）时，main 调用
  // 「源序在后」的同文件函数就是 NameError（Result 探针真机实测：main 调 double）。
  const guardStart = lines.findIndex((l) => l.includes('入口守卫（L-15）'));
  const guardSkip = new Set<number>();
  let entryGuard: string[] = [];
  if (guardStart >= 0) {
    let guardEnd = guardStart;
    while (guardEnd < lines.length && !/^ {4}raise SystemExit/.test(lines[guardEnd]!)) guardEnd++;
    entryGuard = lines.slice(guardStart, Math.min(guardEnd, lines.length - 1) + 1);
    for (let i = guardStart; i < guardStart + entryGuard.length; i++) guardSkip.add(i);
  }
  for (let i = 0; i < lines.length; i++) {
    if (i === markerIdx) {
      out.push(...replacement);
      if (nextIsComment) out.push('');
      else out.push('', '');
      continue;
    }
    if (importLineIdx.has(i) || guardSkip.has(i)) continue; // 原位删除（已收编重组）
    const line = withNoqa(lines[i]!);
    // 空行去重（拼接处的分隔空行 + 源里的空行会叠加成 3 行）
    if (line.trim() === '' && (out.length === 0 || out[out.length - 1] === '')) continue;
    out.push(line);
  }
  if (entryGuard.length > 0) out.push('', ...entryGuard);
  // 空行归一：≥3 空行压到 2（PEP8 顶层两空行约定；E303 阈值是 3+ 空行）
  // E501（行长）只对「不可折行」的内容生效：镜像围栏是逐行保留的 HSL 源码，字符串字面量
  // 同样不可拆。所以 E501 的豁免按文件计算 —— 只有真的超宽才加文件级 noqa（否则 RUF100
  // 会报未使用）；排版本身仍由 ruff format 按 100 列保证。两个 lint 器的行宽口径不同（实测）：
  //   ruff    按显示宽度（全角字符计 2）→ `# ruff: noqa: E501`
  //   flake8  按字符数                → `# flake8: noqa: E501`
  // 这里按格式化之前的文本判定（--format off 模式下这就是最终文本）；ruff format 把可折行
  // 的长代码行折掉后，ruff 的豁免可能变为未使用 —— 由格式化后的 RUF100 清理步回收
  //（formatters.tsv 的 post 列），那里以 ruff 自己的计量为准。
  const width = (s: string): number =>
    [...s].reduce((n, ch) => n + (ch.codePointAt(0)! > 0x1100 ? 2 : 1), 0);
  const directives = [
    ...(out.some((l) => width(l) > 140) ? ['# ruff: noqa: E501'] : []),
    ...(out.some((l) => [...l].length > 140) ? ['# flake8: noqa: E501'] : []),
  ];
  if (directives.length > 0) {
    const doc = out.findIndex((l) => l.startsWith('"""DHV'));
    out.splice(doc >= 0 ? doc + 1 : 0, 0, ...directives);
  }
  return (
    foldReturnAssignments(pruneUnusedHelpers(out))
      .join('\n')
      .replace(/\n{4,}/g, '\n\n\n')
      .trim() + '\n'
  );
}

/**
 * `x = expr` 紧跟 `return x` → `return expr`（ruff RET504）。
 *
 * HSL 的 `let v = <表达式>; return v;`（模式绑定后立刻返回是最常见形态）直译会得到
 * 两条语句，ruff 判为「return 前的多余赋值」。只折叠紧邻的、同缩进的、单行右侧、
 * 且不带行尾注释的简单赋值；带注释的保持原样（注释不能丢）。
 */
function foldReturnAssignments(lines: string[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    const ln = lines[i]!;
    const m = ln.match(/^(\s*)([A-Za-z_]\w*) = (\S.*)$/);
    const nxt = lines[i + 1];
    if (m && nxt !== undefined) {
      const ret = nxt.match(/^(\s*)return ([A-Za-z_]\w*)$/);
      if (ret && ret[1] === m[1] && ret[2] === m[2] && !m[3]!.includes('#')) {
        out.push(`${m[1]}return ${m[3]}`);
        i++; // 吞掉 return 行
        continue;
      }
    }
    out.push(ln);
  }
  return out;
}

/**
 * 裁剪未被使用的运行期助手（`_dhv_*`）。
 *
 * 每个 python 产物都自带整套助手，单文件通常只用少数几个：未用的助手既冗余，也会被
 * pyright strict 的 reportUnusedFunction 判错（生成物实测 153 条）。判定口径与导入裁剪
 * 一致 —— 只看非注释代码行（镜像围栏里的名字是注释，不算使用）。助手之间互相引用
 * （_dhv_str → _dhv_float_str），所以逐块迭代到不动点。
 */
function pruneUnusedHelpers(lines: string[]): string[] {
  const defRe = /^def (_dhv_\w+)\(/;
  const blocks = (): { name: string; start: number; end: number }[] => {
    const out: { name: string; start: number; end: number }[] = [];
    for (let i = 0; i < lines.length; i++) {
      const m = lines[i]!.match(defRe);
      if (!m) continue;
      let end = i + 1;
      while (end < lines.length && !defRe.test(lines[end]!)) end++;
      out.push({ name: m[1]!, start: i, end });
    }
    return out;
  };
  for (let guard = 0; guard < 200; guard++) {
    const victim = blocks().find((b) => {
      // 该块之外的非注释代码里是否出现这个名字
      const code = lines
        .filter((_, i) => i < b.start || i >= b.end)
        .map((l) => (l.trimStart().startsWith('#') ? '' : l))
        .join('\n');
      return !new RegExp(`\\b${escapeRegExp(b.name)}\\b`).test(code);
    });
    if (!victim) break;
    let end = victim.end;
    while (end > victim.start + 1 && lines[end - 1]!.trim() === '') end--; // 连带块尾空行
    lines.splice(victim.start, end - victim.start);
  }
  return pruneUnusedImports(lines);
}

/**
 * 助手裁剪之后再裁一次导入（顺序有依赖）：导入块在助手裁剪之前按「含助手」的正文计算，
 * 助手被裁掉后它独占的导入（如 Callable / re）就变成未使用 —— pyright strict 的
 * reportUnusedImport 实测抓到这里。口径同 finalizePython：只看非注释代码行。
 *
 * 普通字符串字面量的内容不算使用，但 f-string 的插值表达式是真实代码，必须保留
 * （`f"{status_line(Running(3))}"` 整个当字符串会误判 status_line / Running 未使用，
 * 生成物 F821 实测）。
 */
function pruneUnusedImports(lines: string[]): string[] {
  const isImport = (l: string): boolean => /^(import \w|from [\w.]+ import )/.test(l);
  /** 去注释 + 去普通字符串；f-string 只保留 {…} 插值内容 */
  const codeText = (l: string): string => {
    const body = l.trimStart().startsWith('#') ? '' : l;
    return body
      .replace(/([fF])(['"])((?:\\.|(?!\2)[^\\])*)\2/g, (_m, _p, _q, inner: string) =>
        [...inner.matchAll(/\{([^{}]*)\}/g)].map((x) => x[1]).join(' '),
      )
      .replace(/'(?:[^'\\\n]|\\.)*'/g, "''")
      .replace(/"(?:[^"\\\n]|\\.)*"/g, '""');
  };
  const code = (skip: number): string =>
    lines
      .filter((_, i) => i !== skip)
      .filter((l) => !isImport(l))
      .map(codeText)
      .join('\n');
  const drop = new Set<number>();
  lines.forEach((line, i) => {
    if (!isImport(line)) return;
    if (line.includes('__future__')) return;
    const from = line.match(/^from ([A-Za-z_][\w.]*) import (.+)$/);
    const plain = line.match(/^import ([A-Za-z_][\w.]*)$/);
    if (!from && !plain) return;
    const text = code(i);
    const used = from
      ? from[2]!
          .split(',')
          .map((s) => s.trim())
          .filter((s) => s.length > 0)
          .some((name) =>
            new RegExp(`\\b${escapeRegExp(name.split(/\s+as\s+/).pop() ?? '')}\\b`).test(text),
          )
      : new RegExp(`\\b${escapeRegExp(plain![1]!)}\\.`).test(text);
    if (!used) drop.add(i);
  });
  if (drop.size === 0) return lines;
  const kept = lines.filter((_, i) => !drop.has(i));
  // 归一导入块的空行：删行后可能留下连续空行 / 块首空行（isort I001 实测）
  const importIdx = kept.map((l, i) => (isImport(l) ? i : -1)).filter((i) => i >= 0);
  if (importIdx.length === 0) return kept;
  const first = importIdx[0]!;
  const last = importIdx[importIdx.length - 1]!;
  const compact: string[] = [];
  for (const l of kept.slice(first, last + 1)) {
    if (l.trim() === '' && (compact.length === 0 || compact[compact.length - 1]!.trim() === ''))
      continue;
    compact.push(l);
  }
  const tail = kept.slice(last + 1);
  let t = 0;
  while (t < tail.length && tail[t]!.trim() === '') t++;
  // 导入块后的空行数：紧跟注释 → 1 行（isort 实测）；首个语句是 def/class → 2 行（PEP 8）
  const gap = tail[t]?.trimStart().startsWith('#') ? [''] : ['', ''];
  return [...kept.slice(0, first), ...compact, ...gap, ...tail.slice(t)];
}

/** v1.4.10：go body 尾 return 判定（跳过尾随兜底 return，防 vet unreachable） */
function goBodyEndsWithReturn(body: string[]): boolean {
  for (let i = body.length - 1; i >= 0; i--) {
    const t = body[i]!.trim();
    if (t === '' || t.startsWith('//')) continue;
    return t.startsWith('return');
  }
  return false;
}

/**
 * 尾链 if/else 全分支 return 判定（v0.2.73）：
 * `if … { return a } else if … { return b } else { return c }` 之后补零值兜底
 * 就是 unreachable code（go vet 实测）。按花括号深度切分顶层 if 链的各分支，
 * 要求每个分支的最后一条语句都是 return，才认定整条链返回。
 */
function goTailIfChainReturns(body: string[]): boolean {
  const lines = body.filter((l) => {
    const t = l.trim();
    return t !== '' && !t.startsWith('//');
  });
  if (lines.length === 0 || lines[lines.length - 1]!.trim() !== '}') return false;
  // 反向找链首：深度归零处、无缩进的 `if … {`
  let depth = 0;
  let start = -1;
  for (let i = lines.length - 1; i >= 0; i--) {
    const t = lines[i]!.trim();
    depth += (t.match(/\}/g) ?? []).length;
    depth -= (t.match(/\{/g) ?? []).length;
    if (depth === 0 && /^if\b/.test(t)) {
      start = i;
      break;
    }
    if (depth < 0) return false;
  }
  if (start < 0) return false;
  // 前向切分：先结算行首的 `}` 再判深度 —— 深度 0 的 `if/else if/else` 行是分支边界
  let d = 0;
  let branchLast = '';
  let branches = 0;
  let allReturn = true;
  for (let i = start; i < lines.length; i++) {
    const t = lines[i]!.trim();
    const leadingClose = /^\}+/.exec(t)?.[0].length ?? 0;
    const dAtStart = d - leadingClose;
    const isBoundary = dAtStart === 0 && (/^if\b/.test(t) || /^\}\s*else\b/.test(t));
    if (isBoundary && i > start) {
      if (!branchLast.startsWith('return')) allReturn = false;
      branches++;
      branchLast = '';
    }
    d += (t.match(/\{/g) ?? []).length;
    d -= (t.match(/\}/g) ?? []).length;
    if (d >= 1 && !isBoundary && !/^\}+$/.test(t)) branchLast = t;
  }
  if (!branchLast.startsWith('return')) allReturn = false;
  return branches > 0 && allReturn;
}

/** go import 按需裁剪：正文（import 块之后）无 `pkg.` 引用的包移除 */
function trimGoImports(lines: string[]): string {
  const text = lines.join('\n');
  const m = text.match(/^import \(\n((?:\t"[^"]+"\n)+)\)/m);
  if (!m) return text.replace(/\n{3,}/g, '\n\n').trim() + '\n';
  const importBlock = m[0];
  const pkgs = Array.from(m[1].matchAll(/\t"([^"]+)"/g)).map((x) => x[1]);
  const after = text.slice(text.indexOf(importBlock) + importBlock.length);
  // 助手声明若被去重跳过，本文件可能不含 fmt. 等引用 —— import 集合按正文实际引用裁剪
  const used = pkgs.filter((p) => new RegExp(`\\b${escapeRegExp(p)}\\.`).test(after));
  // 全部未用：直接省略 import 块（go：空 import 块 / 空白导入均非必要）
  const replacement =
    used.length === 0 ? '' : `import (\n${used.map((p) => `\t"${p}"`).join('\n')}\n)`;
  return (
    text
      .replace(importBlock, replacement)
      .replace(/\n{3,}/g, '\n\n')
      .trim() + '\n'
  );
}

function fileHeader(
  p: P,
  items: ProjectedItem[],
  goSkipHelpers = false,
  fileStem?: string,
): string[] {
  const { lang, ctx } = p;
  const c = (text: string): string => cline(lang, text);
  const head: string[] = [];
  head.push(c('='.repeat(70)));
  head.push(
    c(`本文件由 DHV v${VERSION} 从 HSL 源码投射生成（${lang.name} 后端 · ${ctx.scale} 尺度）`),
  );
  head.push(
    c(
      `逻辑源：${items
        .map((i) => i.module)
        .filter((v, i, a) => a.indexOf(v) === i)
        .join(', ')}`,
    ),
  );
  head.push(c('@dhv:generated — 本区块为内核标记，不可手改（下次编译覆盖）'));
  head.push(c('可编辑区：@dhv:source-map 围栏之间（修改后 dhv sync 回写 HSL 源码）'));
  head.push(
    c(
      `能力级：${lang.body === 'full' ? 'full 活体翻译' : lang.body === 'logic' ? 'logic 语句子集' : 'contract 类型契约'}（BNF v1.4 §5.2）`,
    ),
  );
  head.push(c('='.repeat(70)));

  // 语言级 import 头
  switch (lang.id) {
    case 'cpp': {
      head.push(
        '#include <cstdint>',
        '#include <string>',
        '#include <vector>',
        '#include <map>',
        '#include <unordered_map>',
        '#include <optional>',
        '#include <variant>',
        '#include <memory>',
        '#include <stdexcept>',
        '#include <iostream>',
        '#include <format>',
        '#include <algorithm>',
        '#include <cctype>',
        '#include <type_traits>',
        // std::forward（助手里的完美转发）+ 定宽整型（stoll → long long 改为 int64_t）
        '#include <utility>',
      );
      // _dhvSome / _dhvPop / _dhvFirst / _dhvLast / _dhvVecGet / _dhvInsert / _dhvRemoveAt /
      // _dhvKeys / _dhvValues / _dhvMapGet / _dhvMapRemove / String 助手（定义于 body.languagePrelude）
      // include guard 兜底单 TU 拼接场景（多文件 concat）；跨 TU 各自实例化独立符号
      head.push(...languagePrelude('cpp'));
      break;
    }
    case 'go': {
      head.unshift('package hsl', '');
      head.push(...languagePrelude('go', goSkipHelpers));
      break;
    }
    case 'java':
      head.push('import java.util.*;');
      break;
    case 'kotlin':
      head.push('import java.util.*');
      break;
    case 'csharp':
      head.push('using System;', 'using System.Collections.Generic;');
      break;
    case 'typescript': {
      // v0.2.73：不再整文件 eslint-disable —— 生成物必须真的过 ESLint（矩阵门禁）。
      head.push(...languagePrelude('typescript'));
      break;
    }
    case 'javascript': {
      head.push(...languagePrelude('javascript'));
      break;
    }
    case 'rust': {
      // v1.4.10（真机 rustc 实测）：HashMap 非 prelude 类型，统一头部导入
      // （未使用由 #![allow(unused_imports)] 豁免；Vec/Option/Result 在 prelude）
      head.push(
        // needless_return：HSL 的 if/else 链在源里就是各分支尾值，直译为显式 return
        // （保持与 @dhv:hsl-mirror 逐行对应）；改成表达式形态属后续优化
        // async_fn_in_trait：HSL 的 async trait 方法直译为 async fn（生成物内的 trait
        // 只在本 crate 使用）；其余见上一条
        '#![allow(dead_code, unused_variables, unused_imports, clippy::needless_return, clippy::redundant_field_names, non_shorthand_field_patterns, async_fn_in_trait)]',
        'use std::collections::HashMap;',
      );
      break;
    }
    case 'python': {
      // v0.5.4：导入按需化（ruff F401 清零）—— 头部只放 __future__ 与
      // 占位标记，finalizePython 扫描正文实际用量后生成导入块
      // （dataclass/field/math/Any/Protocol…）。修掉两个实测缺陷：
      //   F401×9/文件 —— typing/dataclasses/math 全量导入从不裁剪；
      //   F821 —— trait 投射 `class X(Protocol)` 但 Protocol 从未导入。
      // v0.2.73：模块 docstring（D100）+ 类型助手（D103/ANN）—— 注释行不算语句，
      // docstring 必须是模块的第一个语句。
      head.push('"""DHV 从 HSL 源码投射生成的 Python 模块（@dhv:generated）."""');
      // 运行期助手在「类型擦除点」工作（variant 载荷、Option/Result 解包都是 Any），
      // 返回 Any 是边界事实而非疏漏 —— 只关这一条，其余 strict 规则原样生效。
      head.push('# mypy: disable-error-code="no-any-return"');
      head.push('from __future__ import annotations');
      head.push('# __DHV_PY_IMPORTS__');
      head.push(...languagePrelude('python'));
      break;
    }
    case 'swift':
      head.push('import Foundation');
      break;
    case 'objectivec':
      head.push('#import <Foundation/Foundation.h>');
      break;
    case 'zig':
      head.push('const std = @import("std");');
      break;
    case 'nim':
      head.push('import std/[tables, options, json]');
      break;
    case 'crystal':
      head.push('require "json"');
      break;
    case 'julia':
      head.push('using Dates');
      break;
    case 'scala':
      head.push('import scala.collection.immutable.*', 'import scala.util.*');
      break;
    case 'erlang': {
      // Erlang 要求模块名与文件名一致（describe.erl 必须是 -module(describe)），
      // 否则 code loading / 编译产物对不上；此前按源 .hsl 模块名生成，多个文件撞名
      const mod = erlModuleName(items, fileStem);
      const fns = items.filter((i) => i.kind === 'fn');
      head.push(`-module(${mod}).`);
      if (fns.length > 0)
        head.push(
          `-export([${fns.map((i) => `${snakeLower(i.name)}/${fnArity(i.item)}`).join(', ')}]).`,
        );
      // record / 和类型对外可见（其他模块 `mod:type()` 引用）；erlc 不要求，但没有它
      // dialyzer 把这些类型当作不导出
      const types = items.filter((i) => i.kind === 'struct' || i.kind === 'enum');
      if (types.length > 0)
        head.push(`-export_type([${types.map((i) => `${snakeLower(i.name)}/0`).join(', ')}]).`);
      break;
    }
    case 'ruby':
      // RuboCop 默认开启 Style/FrozenStringLiteralComment：魔法注释必须是文件首行
      head.unshift('# frozen_string_literal: true', '');
      break;
    case 'perl':
      // Perl::Critic 最严档的两条高危策略：strict / warnings 必须先于任何代码
      head.push('use strict;', 'use warnings;');
      break;
    case 'haskell': {
      // 每个文件一个模块（module 名 = 文件 stem 的首字母大写形式）。没有模块头时
      // 每个产物都是 module Main：多个 .hs 一起交给 ghc（--make 模式）会撞名，
      // 单文件编译又要求定义 main。stdlib 导入按正文实际用量在 emitFile 尾部裁剪
      // （-Wall 的 -Wunused-imports 把未用导入判错）。
      // instance 文件豁免 -Worphans：契约层把 impl 单独投射成一个文件，类与类型
      // 的定义天然在别的模块 —— 这是契约层的形态，不是可疑代码
      if (items.some((i) => i.item.kind === 'impl' && i.item.traitSegs?.length)) {
        head.push('{-# OPTIONS_GHC -Wno-orphans #-}');
      }
      const stem = (fileStem ?? items[0]?.module ?? 'Hsl').replace(/\.hsl$/, '');
      head.push(`module ${haskellModuleName(stem)} where`, '');
      break;
    }
  }
  return head;
}

function erlModuleName(items: ProjectedItem[], fileStem?: string): string {
  // 优先用投射文件名（Erlang 的模块名 = 文件名，code loading 依赖它）
  const stem =
    fileStem ??
    items[0]?.module
      .split(/[\\/]/)
      .pop()
      ?.replace(/\.hsl$/, '');
  if (!stem) return 'hsl';
  return stem.replace(/[^A-Za-z0-9_]/g, '_').toLowerCase();
}

/** Java 宿主类名：Dhv<文件 stem PascalCase>（每文件唯一 + 前缀防与顶层类型名碰撞） */
export function javaHostClass(stem: string | undefined): string {
  const base = (stem ?? 'hsl').replace(/\.hsl$/, '').replace(/[^A-Za-z0-9_]/g, '_');
  const pascal =
    base
      .split(/[_\-\s]+/)
      .filter(Boolean)
      .map((s) => s[0]!.toUpperCase() + s.slice(1))
      .join('') || 'Module';
  return /^[A-Za-z_]/.test(pascal) ? `Dhv${pascal}` : `Dhv${pascal}`;
}
/** 由源模块路径推导 java 包裹类名（历史兼容导出） */
export function javaWrapperOf(modulePath: string | undefined): string {
  const base = (modulePath?.split(/[\\/]/).pop() ?? 'hsl').replace(/\.hsl$/, '');
  const ident = base.replace(/[^A-Za-z0-9_]/g, '_');
  const pascal =
    ident
      .split(/[_\-\s]+/)
      .filter(Boolean)
      .map((s) => s[0]!.toUpperCase() + s.slice(1))
      .join('') || 'HslModule';
  return /^[A-Za-z_]/.test(pascal) ? pascal : `Hsl${pascal}`;
}
function fnArity(item: A.Item): number {
  if (item.kind === 'fn') return item.fn.params.length;
  return 0;
}

// ---------------------------------------------------------------------------
// 单项打印
// ---------------------------------------------------------------------------

function emitItem(p: P, pi: ProjectedItem, fileItems: ProjectedItem[]): string[] {
  const { item } = pi;
  switch (item.kind) {
    case 'struct':
      return structDecl(p, item, pi, fileItems);
    case 'enum':
      return enumDecl(p, item, pi);
    case 'trait':
      return traitDecl(p, item, pi);
    case 'impl': {
      // python：impl 的方法已并入同文件 struct 的类体（见 structDecl），不再另出自由函数。
      // 固有 impl 与 trait impl 同规则（v0.2.73：trait impl 此前漏并 → 方法丢失）。
      if (
        p.lang.id === 'python' &&
        fileItems.some((f) => f.item.kind === 'struct' && f.item.name === item.typeName)
      )
        return [];
      return implDecl(p, item, pi, fileItems);
    }
    case 'fn':
      return fnDecl(p, item.fn, pi, false);
    case 'const':
      return constDecl(p, item, pi);
    case 'typealias':
      return typealiasDecl(p, item, pi);
    case 'graph':
      return graphDecl(p, item, pi);
    default:
      return [cline(p.lang, `(dhv: ${pi.kind} ${pi.name} 不投射为代码)`)];
  }
}

// ===== struct =====

function structDecl(
  p: P,
  d: A.Item & { kind: 'struct' },
  pi: ProjectedItem,
  fileItems: ProjectedItem[],
): string[] {
  const out: string[] = [];
  const name = d.name;
  const fields = d.fields;
  const lc = p.lc;
  switch (p.lang.id) {
    case 'python': {
      out.push('@dataclass');
      out.push(`class ${name}:  # noqa: D101`);
      if (fields.length === 0) out.push('    pass');
      for (const f of fields) out.push(`    ${f.name}: ${p.ty(f.ty)}`);
      // v0.2.55 L-19：interp display 规范 — struct 显示 Pt { x: 1, y: 2 }（dataclass 默认 repr 是 Pt(x=1, y=2)）
      // （f-string 字面大括号必须 {{ }} 转义）
      if (fields.length > 0) {
        out.push('    def __str__(self) -> str:  # noqa: D105');
        // 按字段分段写成隐式拼接：单个 f-string 是格式化器拆不了的一整行，字段一多就超过
        // 140 列（flake8 E501，nova 的 CompletionRequest 实测 153 列）
        out.push('        return (');
        fields.forEach((f, i) => {
          const open = i === 0 ? `${name} {{ ` : '';
          const close = i === fields.length - 1 ? ' }}' : ', ';
          out.push(`            f"${open}${f.name}: {_dhv_str(self.${f.name})}${close}"`);
        });
        out.push('        )');
      }
      // impl 方法并入类体：emit 按类型名把固有 impl 随 struct 一起投出 —— 此前按名查找只命中
      // struct，impl 选不中，方法静默丢失。无 self 的 fn 是关联函数 → @staticmethod；
      // 调用点约定见 body.ts（`x.m()` 直通 / `T::f()` → `T.f()`）。镜像取整个 impl 块（回写单元）。
      // v0.2.73：trait impl（impl Trait for T）的方法同样并入类体 —— 此前只并固有 impl，
      // 生成物调用 `card.summary()` 时类上根本没有该方法（pyright 实测 reportAttributeAccessIssue）
      const emittedMethods = new Set<string>();
      for (const fi of fileItems) {
        const impl = fi.item;
        if (impl.kind !== 'impl' || impl.typeName !== name) continue;
        for (const m of impl.methods) {
          emittedMethods.add(m.name);
          const isStatic = !m.params.some((x) => x.self);
          if (isStatic) out.push('    @staticmethod');
          // 类体内一律 D102（方法）；fnDecl 对无 self 的关联函数按顶层函数判成 D103 —— 改回。
          out.push(
            ...fnDecl(p, m, fi, !isStatic, name).map((l) =>
              l.length ? `    ${l.replace('# noqa: D103', '# noqa: D102')}` : l,
            ),
          );
        }
      }
      // v0.2.73：trait 默认实现（本类型的 impl 未覆盖）也要在类体上 —— interp 语义里实例上的
      // `x.m()` 落到 trait 默认体；此前类体没有同名方法，生成物 AttributeError。委托到 Protocol
      // 类上的默认体（单一事实源；默认体译不出时那边如实抛 NotImplementedError）。
      for (const fi of fileItems) {
        const impl = fi.item;
        if (impl.kind !== 'impl' || impl.typeName !== name || !impl.traitSegs) continue;
        const trait = p.ctx.traits?.get(impl.traitSegs.join('::'));
        if (!trait) continue;
        for (const ti of trait.items) {
          if (ti.kind !== 'fn' || !ti.fn?.body || emittedMethods.has(ti.name)) continue;
          emittedMethods.add(ti.name);
          const fn = ti.fn;
          const isStatic = !fn.params.some((x) => x.self);
          const argNames = fn.params.filter((x) => !x.self).map((x) => patternName(x.pat) ?? 'arg');
          const sig = [
            ...(isStatic ? [] : ['self']),
            ...fn.params
              .filter((x) => !x.self)
              .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`),
          ];
          if (isStatic) out.push('    @staticmethod');
          out.push(
            `    ${fn.isAsync ? 'async ' : ''}def ${fn.name}(${sig.join(', ')}) -> ${fn.ret ? p.ty(fn.ret) : 'None'}:  # noqa: D102`,
          );
          const args = [...(isStatic ? [] : ['self']), ...argNames].join(', ');
          if (tryTranspile(p, fn, false)) {
            // 默认体可活体翻译：委托到 Protocol 类上的默认体
            out.push(
              `        ${fn.isAsync ? 'return await' : 'return'} ${trait.name}.${fn.name}(${args})`,
            );
          } else {
            // 默认体译不出：Protocol 类上那一侧如实抛 NotImplementedError（pyright 据此把它判成
            // 抽象成员）—— 这里不能再委托调用（reportAbstractUsage），同样如实抛。不设
            // @dhv:source-map 围栏：可编辑区在 trait 自己的生成物里，这里只是只读桩。
            // 抛错消息里不写 trait 名：导入裁剪按「名字是否出现在代码行」判定，名字落进字符串
            // 字面量会被当成已使用（F401 实测）；trait 名写在上面那行注释里。
            out.push(
              `        # ${trait.name} 的默认实现未能活体翻译（逻辑见其生成物的 @dhv:source-map 围栏）`,
            );
            out.push(
              `        raise NotImplementedError('dhv: ${name}_${fn.name} 未翻译 —— trait 默认实现，运行请用 dhv-ts 或 dhv 编译')`,
            );
          }
        }
      }
      break;
    }
    case 'typescript': {
      out.push(`export interface ${name} {`);
      if (fields.length === 0) out.push('  // empty struct');
      for (const f of fields) out.push(`  ${f.name}: ${p.ty(f.ty)};`);
      out.push('}');
      out.push(
        `export function ${camel(name)}(${fields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')}): ${name} {`,
      );
      // v0.2.55 L-19：display 规范烘焙（Pt { x: 1, y: 2 }）；as 断言避免 excess property 检查
      if (fields.length === 0) {
        out.push(`  return {} as ${name};`);
      } else {
        const parts = fields.map((f) => `${f.name}: ${INTERP}_dhvStr(${f.name})}`).join(', ');
        out.push(
          `  return { ${fields.map((f) => f.name).join(', ')}, toString() { return \`${name} { ${parts} }\`; } } as ${name};`,
        );
      }
      out.push('}');
      break;
    }
    case 'javascript': {
      // JS 无接口：JSDoc 契约 + 工厂函数
      out.push(
        `/** @typedef {Object} ${name} HSL struct 契约：${fields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')} */`,
      );
      out.push(`export function ${camel(name)}(${fields.map((f) => f.name).join(', ')}) {`);
      // v0.2.55 L-19：display 规范烘焙（Pt { x: 1, y: 2 }）
      if (fields.length === 0) {
        out.push('  return {};');
      } else {
        const parts = fields.map((f) => `${f.name}: ${INTERP}_dhvStr(${f.name})}`).join(', ');
        out.push(
          `  return { ${fields.map((f) => f.name).join(', ')}, toString() { return \`${name} { ${parts} }\`; } };`,
        );
      }
      out.push('}');
      break;
    }
    case 'rust': {
      out.push(`#[derive(Debug, Clone, PartialEq)]`);
      out.push(`pub struct ${name} {`);
      if (fields.length === 0) out.push('}');
      for (const f of fields) out.push(`    pub ${f.name}: ${p.ty(f.ty)},`);
      if (fields.length > 0) out.push('}');
      break;
    }
    case 'go': {
      out.push(`type ${name} struct {`);
      if (fields.length === 0) out.push('}');
      for (const f of fields) out.push(`\t${f.name} ${p.ty(f.ty)}`);
      if (fields.length > 0) out.push('}');
      break;
    }
    case 'cpp': {
      out.push(`struct ${name} {`);
      // 值初始化：契约 struct 的字段在桩函数体里不会被赋值，裸声明会让 cppcheck
      // 报 uninitMemberVarNoCtor（真实警告，非 style）
      for (const f of fields) out.push(`    ${p.ty(f.ty)} ${f.name}{};`);
      out.push('};');
      break;
    }
    case 'java': {
      out.push(`record ${name}(${fields.map((f) => `${p.ty(f.ty)} ${f.name}`).join(', ')}) {}`);
      break;
    }
    case 'csharp': {
      out.push(
        `internal record ${name}(${fields.map((f) => `${p.ty(f.ty)} ${capitalize(f.name)}`).join(', ')});`,
      );
      break;
    }
    case 'kotlin': {
      out.push(
        `data class ${name}(${fields.map((f) => `val ${f.name}: ${p.ty(f.ty)}`).join(', ')})`,
      );
      break;
    }
    case 'swift': {
      out.push(`struct ${name} {`);
      for (const f of fields) out.push(`    let ${f.name}: ${p.ty(f.ty)}`);
      out.push('}');
      break;
    }
    case 'ruby': {
      out.push(
        `${name} = Struct.new(${fields.map((f) => `:${f.name}`).join(', ')}, keyword_init: true)`,
      );
      break;
    }
    case 'php': {
      // PSR-12：类声明的开花括号独占一行（php-cs-fixer braces_position 实测）
      out.push(`final class ${name}`, '{');
      out.push('    public function __construct(');
      for (const f of fields) out.push(`        public readonly ${p.ty(f.ty)} $${f.name},`);
      out.push('    ) {}');
      out.push('}');
      break;
    }
    case 'lua': {
      out.push(`${name} = {}`);
      out.push(`${name}.__index = ${name}`);
      out.push(`function ${name}.new(${fields.map((f) => f.name).join(', ')})`);
      out.push('    local self = setmetatable({}, ' + name + ')');
      for (const f of fields) out.push(`    self.${f.name} = ${f.name}`);
      out.push('    return self');
      out.push('end');
      break;
    }
    case 'julia': {
      out.push(`struct ${name}`);
      for (const f of fields) out.push(`    ${f.name}::${p.ty(f.ty)}`);
      out.push('end');
      break;
    }
    case 'scala': {
      out.push(
        `final case class ${name}(${fields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')})`,
      );
      break;
    }
    case 'haskell': {
      out.push(`data ${name} = ${name}`);
      if (fields.length > 0) {
        out.push(
          '  { ' +
            fields.map((f) => `${haskellField(name, f.name)} :: ${p.ty(f.ty)}`).join('\n  , ') +
            ' }',
        );
      }
      out.push('  deriving (Show, Eq)');
      break;
    }
    case 'ocaml': {
      out.push(`type ${lower1(name)} = {`);
      out.push(fields.map((f) => `  ${lowerSnake(f.name)} : ${p.ty(f.ty)};`).join('\n'));
      out.push('}');
      break;
    }
    case 'fsharp': {
      out.push(`type ${name} = {`);
      out.push(fields.map((f) => `  ${capitalize(f.name)} : ${p.ty(f.ty)}`).join('\n'));
      out.push('}');
      break;
    }
    case 'zig': {
      out.push(`pub const ${name} = struct {`);
      for (const f of fields) out.push(`    ${f.name}: ${p.ty(f.ty)},`);
      out.push('};');
      break;
    }
    case 'nim': {
      out.push('type');
      out.push(`  ${name}* = object`);
      for (const f of fields) out.push(`    ${f.name}* : ${p.ty(f.ty)}`);
      break;
    }
    case 'crystal': {
      out.push(`class ${name}`);
      for (const f of fields) out.push(`  property ${f.name} : ${p.ty(f.ty)}`);
      out.push(
        `  def initialize(${fields.map((f) => `@${f.name} : ${p.ty(f.ty)}`).join(', ')}); end`,
      );
      out.push('end');
      break;
    }
    case 'dart': {
      out.push(`class ${name} {`);
      for (const f of fields) out.push(`  final ${p.ty(f.ty)} ${camel(f.name)};`);
      out.push(
        `  const ${name}({${fields.map((f) => `required this.${camel(f.name)}`).join(', ')}});`,
      );
      out.push('}');
      break;
    }
    case 'groovy': {
      out.push(`@groovy.transform.Canonical`);
      out.push(`class ${name} {`);
      for (const f of fields) out.push(`    ${p.ty(f.ty)} ${f.name}`);
      out.push('}');
      break;
    }
    case 'objectivec': {
      // 引用别的类要先有前向声明（指针成员只需 @class）；标量属性用 assign、
      // 对象属性用 strong —— `strong` 用在标量上是编译错误（clang 实测）
      const fwd = objcCustomNames(
        p,
        fields.map((f) => f.ty),
      );
      if (fwd.length > 0) out.push(`@class ${fwd.join(', ')};`);
      out.push(`@interface ${name} : NSObject`);
      for (const f of fields) {
        const t = objcType(p, f.ty);
        out.push(`@property (nonatomic, ${t.object ? 'strong' : 'assign'}) ${t.text} ${f.name};`);
      }
      out.push('@end');
      break;
    }
    case 'd': {
      out.push(`struct ${name} {`);
      for (const f of fields) out.push(`    ${p.ty(f.ty)} ${f.name};`);
      out.push('}');
      break;
    }
    case 'vb': {
      out.push(`Public Structure ${name}`);
      for (const f of fields) out.push(`    Public ${capitalize(f.name)} As ${p.ty(f.ty)}`);
      out.push('End Structure');
      break;
    }
    case 'perl': {
      out.push(`package ${name};`);
      out.push(`sub new {`);
      out.push(`    my ($class, %args) = @_;`);
      out.push(
        `    my $self = { ${fields.map((f) => `${f.name} => $args{${f.name}}`).join(', ')} };`,
      );
      out.push(`    return bless $self, $class;`);
      out.push(`}`);
      break;
    }
    case 'r': {
      out.push(`${lower1(name)} <- function(${fields.map((f) => f.name).join(', ')}) {`);
      out.push(`  out <- list(${fields.map((f) => `${f.name} = ${f.name}`).join(', ')})`);
      out.push(`  class(out) <- "${name}"`);
      out.push(`  return(out)`);
      out.push(`}`);
      break;
    }
    case 'elixir': {
      out.push(`defmodule ${name} do`);
      out.push(`  defstruct [${fields.map((f) => `:${snakeAtom(f.name)}`).join(', ')}]`);
      out.push(`  def new(${fields.map((f) => snakeAtom(f.name)).join(', ')}) do`);
      out.push(
        `    %__MODULE__{${fields.map((f) => `${snakeAtom(f.name)}: ${snakeAtom(f.name)}`).join(', ')}}`,
      );
      out.push(`  end`);
      out.push('end');
      break;
    }
    case 'erlang': {
      // record + 同名类型（与 Rust 引擎同形；erlc -Werror / erlfmt -c 实测）。
      // 此前落到默认分支只留注释契约：结构体在 Erlang 产物里整个消失
      const rec = snakeLower(name);
      if (fields.length === 0) out.push(`-record(${rec}, {}).`);
      else {
        out.push(`-record(${rec}, {`);
        fields.forEach((f, i) => {
          const last = i === fields.length - 1;
          out.push(`    ${snakeLower(f.name)} :: ${erlType(p.ty(f.ty))}${last ? '' : ','}`);
        });
        out.push(`}).`);
      }
      out.push(`-type ${rec}() :: #${rec}{}.`);
      break;
    }
    default: {
      // bash/powershell 等：注释契约
      out.push(
        `${lc} struct ${name} { ${fields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')} }`,
      );
      out.push(`${lc} （${p.lang.name} 无静态结构体：按运行期约定使用）`);
    }
  }
  return out;
}

// ===== enum（和类型）=====

function enumDecl(p: P, d: A.Item & { kind: 'enum' }, _pi: ProjectedItem): string[] {
  const out: string[] = [];
  const name = d.name;
  const vs = d.variants;
  switch (p.lang.id) {
    case 'python': {
      out.push(`class ${name}:  # noqa: D101`);
      out.push('    # sealed — HSL enum 和类型');
      out.push('    __slots__ = ()');
      out.push('');
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) {
          out.push(`class ${v.name}(${name}):  # noqa: D101`);
          out.push('    __slots__ = ()');
          // v0.2.55 L-19：interp display 规范（Rust-Debug 风格）— 无负载变体 → 'Low'
          out.push(`    def __str__(self) -> str:  # noqa: D105`);
          out.push(`        return '${v.name}'`);
          out.push(`${snakeUpper(v.name)} = ${v.name}()  # 无负载单例`);
          out.push('');
        } else {
          const tupleForm = v.fields && 'tuple' in v.fields;
          out.push('@dataclass');
          out.push(`class ${v.name}(${name}):  # noqa: D101`);
          for (const f of vfields) out.push(`    ${f.name}: ${p.ty(f.ty)}`);
          // v0.2.55 L-19：interp display 规范 — South(5) / Rect { w: 3, h: 4 }
          // （f-string 字面大括号必须 {{ }} 转义，插值处不转义）
          out.push('    def __str__(self) -> str:  # noqa: D105');
          if (tupleForm) {
            const parts = vfields.map((f) => `{_dhv_str(self.${f.name})}`).join(', ');
            out.push(`        return f"${v.name}(${parts})"`);
          } else {
            const parts = vfields.map((f) => `${f.name}: {_dhv_str(self.${f.name})}`).join(', ');
            out.push(`        return f"${v.name} {{ ${parts} }}"`);
          }
          out.push('');
        }
      }
      break;
    }
    case 'typescript': {
      out.push(`export type ${name} =`);
      const parts: string[] = [];
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) parts.push(`  | { kind: '${v.name}' }`);
        else
          parts.push(
            `  | { kind: '${v.name}'; ${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join('; ')} }`,
          );
      }
      out.push(...parts);
      out.push(';');
      out.push('');
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) {
          out.push(`export const ${snakeUpper(v.name)}: ${name} = { kind: '${v.name}' };`);
        } else {
          out.push(
            `export function ${v.name}(${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')}): ${name} {`,
          );
          out.push(`  return { kind: '${v.name}', ${vfields.map((f) => f.name).join(', ')} };`);
          out.push('}');
        }
      }
      break;
    }
    // 注：js/ts 枚举的 display（South(5) / Rect { w: 3, h: 4 }）由 _dhvStr 的
    // kind-标签对象渲染实现（v0.2.55 L-19）—— 不改发射对象形状，避免破坏既有消费方。
    case 'javascript': {
      // JS：标签对象 + 构造函数（无类型语法）
      out.push(`// ${name} — HSL enum 和类型（标签对象）`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) {
          out.push(`export const ${snakeUpper(v.name)} = { kind: '${v.name}' };`);
        } else {
          out.push(`export function ${v.name}(${vfields.map((f) => f.name).join(', ')}) {`);
          out.push(`  return { kind: '${v.name}', ${vfields.map((f) => f.name).join(', ')} };`);
          out.push('}');
        }
      }
      break;
    }
    case 'rust': {
      out.push('#[derive(Debug, Clone, PartialEq)]');
      out.push(`pub enum ${name} {`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`    ${v.name},`);
        else if (v.fields && 'named' in v.fields)
          out.push(
            `    ${v.name} { ${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')} },`,
          );
        else out.push(`    ${v.name}(${vfields.map((f) => p.ty(f.ty)).join(', ')}),`);
      }
      out.push('}');
      break;
    }
    case 'go': {
      out.push(`// ${name} — HSL enum 和类型（Go 以接口 + 类型开关表达）`);
      out.push(`type ${name} interface {`);
      out.push(`\t${name}Kind() string`);
      out.push('}');
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push('');
        out.push(`type ${v.name} struct {`);
        for (const f of vfields) out.push(`\t${capitalize(f.name)} ${p.ty(f.ty)}`);
        out.push('}');
        out.push(`func (${v.name}) ${name}Kind() string { return "${v.name}" }`);
      }
      break;
    }
    case 'cpp': {
      out.push(`// ${name} — HSL enum 和类型（C++17 std::variant）`);
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(`struct ${v.name} {`);
        for (const f of vfields) out.push(`    ${p.ty(f.ty)} ${f.name}{};`);
        out.push('};');
      }
      out.push(`using ${name} = std::variant<${vs.map((v) => v.name).join(', ')}>;`);
      break;
    }
    case 'java': {
      out.push(`sealed interface ${name} permits ${vs.map((v) => v.name).join(', ')} {}`);
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(
          `record ${v.name}(${vfields.map((f) => `${p.ty(f.ty)} ${f.name}`).join(', ')}) implements ${name} {}`,
        );
      }
      break;
    }
    case 'csharp': {
      out.push(`internal abstract record ${name} {`);
      out.push(`    private ${name}() { }`);
      out.push('}');
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(
          `internal record ${v.name}(${vfields.map((f) => `${p.ty(f.ty)} ${capitalize(f.name)}`).join(', ')}) : ${name};`,
        );
      }
      break;
    }
    case 'kotlin': {
      out.push(`sealed class ${name} {`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`    object ${v.name} : ${name}()`);
        else
          out.push(
            `    data class ${v.name}(${vfields.map((f) => `val ${f.name}: ${p.ty(f.ty)}`).join(', ')}) : ${name}()`,
          );
      }
      out.push('}');
      break;
    }
    case 'swift': {
      out.push(`enum ${name} {`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`    case ${v.name}`);
        else
          out.push(
            `    case ${v.name}(${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')})`,
          );
      }
      out.push('}');
      break;
    }
    case 'scala': {
      out.push(`sealed trait ${name}`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`case object ${v.name} extends ${name}`);
        else
          out.push(
            `final case class ${v.name}(${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')}) extends ${name}`,
          );
      }
      break;
    }
    case 'haskell': {
      if (vs.length === 0) {
        // 零变体的和类型需要 EmptyDataDecls 扩展；如实标注，而不是产出 `data X =` 半截声明
        out.push(`-- enum ${name}: 无变体（Haskell 空 data 需要 EmptyDataDecls，零变体不投射）`);
        break;
      }
      out.push(`data ${name} =`);
      const parts: string[] = [];
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) parts.push(v.name);
        else parts.push(`${v.name} ${vfields.map((f) => haskellArgType(p, f.ty)).join(' ')}`);
      }
      out.push('  ' + parts.join('\n  | '));
      out.push('  deriving (Show, Eq)');
      break;
    }
    case 'ocaml': {
      out.push(`type ${lower1(name)} =`);
      const parts: string[] = [];
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) parts.push(`  | ${v.name}`);
        else if (v.fields && 'named' in v.fields)
          parts.push(
            `  | ${v.name} of { ${vfields.map((f) => `${lowerSnake(f.name)} : ${p.ty(f.ty)}`).join('; ')} }`,
          );
        else parts.push(`  | ${v.name} of ${vfields.map((f) => p.ty(f.ty)).join(' * ')}`);
      }
      out.push(parts.join('\n'));
      break;
    }
    case 'fsharp': {
      out.push(`type ${name} =`);
      const parts: string[] = [];
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) parts.push(`    | ${v.name}`);
        else if (v.fields && 'named' in v.fields)
          parts.push(
            `    | ${v.name} of ${vfields.map((f) => `${capitalize(f.name)}: ${p.ty(f.ty)}`).join(' * ')}`,
          );
        else parts.push(`    | ${v.name} of ${vfields.map((f) => p.ty(f.ty)).join(' * ')}`);
      }
      out.push(parts.join('\n'));
      break;
    }
    case 'zig': {
      out.push(`pub const ${name} = union(enum) {`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`    ${v.name},`);
        else
          out.push(
            `    ${v.name}: struct { ${vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ')} },`,
          );
      }
      out.push('};');
      break;
    }
    case 'nim': {
      out.push('type');
      out.push(`  ${name}Kind* = enum`);
      for (const v of vs) out.push(`    k${v.name}`);
      out.push(`  ${name}* = object`);
      out.push(`    case kind*: ${name}Kind`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length > 0) {
          out.push(`    of k${v.name}:`);
          for (const f of vfields) out.push(`      ${f.name}* : ${p.ty(f.ty)}`);
        }
      }
      out.push('    else:');
      out.push('      discard');
      break;
    }
    case 'julia': {
      out.push(`abstract type ${name} end`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) out.push(`struct ${v.name} <: ${name} end`);
        else {
          out.push(`struct ${v.name} <: ${name}`);
          for (const f of vfields) out.push(`    ${f.name}::${p.ty(f.ty)}`);
          out.push('end');
        }
      }
      break;
    }
    case 'elixir': {
      out.push(`defmodule ${name} do`);
      // defstruct 的字段必须写成原子（`:name`）；此前载荷字段漏了冒号 ——
      // `defstruct [:kind, name, args]` 被 Elixir 当成未定义变量，elixirc 报错
      const payload = [
        ...new Set(vs.flatMap((v) => variantFields(v).map((f) => `:${snakeAtom(f.name)}`))),
      ];
      out.push(`  defstruct [:kind${payload.length > 0 ? ', ' + payload.join(', ') : ''}]`);
      out.push(`  # 构造器`);
      for (const v of vs) {
        const vfields = variantFields(v);
        const snakeV = snakeAtom(v.name);
        if (vfields.length === 0) {
          out.push(`  def ${snakeV}, do: %__MODULE__{kind: :${snakeV}}`);
        } else {
          out.push(`  def ${snakeV}(${vfields.map((f) => snakeAtom(f.name)).join(', ')}) do`);
          out.push(
            `    %__MODULE__{kind: :${snakeV}, ${vfields.map((f) => `${snakeAtom(f.name)}: ${snakeAtom(f.name)}`).join(', ')}}`,
          );
          out.push(`  end`);
        }
      }
      out.push('end');
      break;
    }
    case 'erlang': {
      // 和类型 = 带标签的元组类型（与 Rust 引擎同形）。此前生成
      // `CALL_TOOL(name, args) -> {call_tool, name, args}.` —— 不在任何函数头之下，
      // erlc 直接报语法错误（工具缺席期间从未被实测）
      const alts = vs.map((v) => {
        const tag = snakeAtom(v.name);
        const vfields = variantFields(v);
        return vfields.length === 0
          ? tag
          : `{${tag}, ${vfields.map((f) => erlType(p.ty(f.ty))).join(', ')}}`;
      });
      out.push(`-type ${snakeLower(name)}() :: ${alts.join(' | ')}.`);
      break;
    }
    case 'ruby': {
      out.push(`# ${name} — HSL enum 和类型`);
      out.push(`class ${name}; end`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) {
          out.push(`class ${v.name} < ${name}`);
          out.push('  def self.instance = @instance ||= new');
          out.push('end');
          out.push(`${snakeUpper(v.name)} = ${v.name}.instance`);
        } else {
          out.push(`class ${v.name} < ${name}`);
          // 多个访问器必须写在同一个 attr_accessor 调用里（`attr_accessor :a, attr_accessor :b`
          // 是语法错误：ruby -c 实测）
          out.push(`  attr_accessor ${vfields.map((f) => `:${f.name}`).join(', ')}`);
          out.push(`  def initialize(${vfields.map((f) => f.name).join(', ')})`);
          for (const f of vfields) out.push(`    @${f.name} = ${f.name}`);
          out.push('  end');
          out.push('end');
        }
      }
      break;
    }
    case 'php': {
      // 基类不声明构造器：`final private function __construct() {}` 既非法（final+private）
      // 又会让子类的构造器覆盖失败（php -l 实测 Fatal error: Cannot override final method）
      out.push(`abstract class ${name}`, '{');
      out.push(`    protected function __construct() {}`);
      out.push('}');
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(`final class ${v.name} extends ${name}`, '{');
        out.push('    public function __construct(');
        for (const f of vfields) out.push(`        public readonly ${p.ty(f.ty)} $${f.name},`);
        out.push('    ) {}');
        out.push('}');
      }
      break;
    }
    case 'lua': {
      out.push(`${name} = {}`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0) {
          out.push(`${name}.${v.name} = { kind = '${v.name}' }`);
        } else {
          out.push(`function ${name}.${v.name}(${vfields.map((f) => f.name).join(', ')})`);
          out.push(
            `    return { kind = '${v.name}', ${vfields.map((f) => `${f.name} = ${f.name}`).join(', ')} }`,
          );
          out.push('end');
        }
      }
      break;
    }
    case 'dart': {
      // 基类必须有 const 构造器：子类的 `const X(...)` 会调用 super()，否则
      // dart analyze 报 "A constant constructor can't call a non-constant super constructor"
      out.push(`sealed class ${name} { const ${name}(); }`);
      for (const v of vs) {
        const vfields = variantFields(v);
        if (vfields.length === 0)
          out.push(`class ${v.name} extends ${name} { const ${v.name}(); }`);
        else {
          out.push(`class ${v.name} extends ${name} {`);
          // 字段声明行必须以 `;` 结尾（dart format / analyze 实测：Expected to find ';'）
          out.push(
            `  final ${vfields.map((f) => `${p.ty(f.ty)} ${camel(f.name)}`).join('; final ')};`,
          );
          out.push(
            `  const ${v.name}({${vfields.map((f) => `required this.${camel(f.name)}`).join(', ')}});`,
          );
          out.push('}');
        }
      }
      break;
    }
    case 'crystal': {
      out.push(`abstract class ${name}; end`);
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(`class ${v.name} < ${name}`);
        for (const f of vfields) out.push(`  property ${f.name} : ${p.ty(f.ty)}`);
        if (vfields.length > 0) {
          out.push(`  def initialize(${vfields.map((f) => `@${f.name}`).join(', ')}); end`);
        }
        out.push('end');
      }
      break;
    }
    default: {
      // 注释契约 + 运行期约定
      out.push(cline(p.lang, `enum ${name}（HSL 和类型）— ${p.lang.name} 契约:`));
      for (const v of vs) {
        const vfields = variantFields(v);
        out.push(
          cline(
            p.lang,
            `  | ${v.name}${vfields.length ? ' { ' + vfields.map((f) => `${f.name}: ${p.ty(f.ty)}`).join(', ') + ' }' : ''}`,
          ),
        );
      }
      out.push(...taggedUnionFallback(p, name, vs));
    }
  }
  return out;
}

/** 无静态和类型的语言（perl/r/bash/powershell/objectivec/d/vb/groovy…）：运行期标签约定 */
function taggedUnionFallback(p: P, name: string, vs: A.VariantDef[]): string[] {
  const out: string[] = [];
  const lc = p.lc;
  const mk = `${lower1(name)}_variant`;
  out.push(`${lc} 运行期约定：值携带 kind 标签（字符串）+ 负载字段`);
  const id = p.lang.id;
  if (id === 'powershell') {
    out.push(`function New-${name} {`);
    out.push(`    param([string]$Kind, [hashtable]$Fields = @{})`);
    out.push(`    $Fields['kind'] = $Kind; return [PSCustomObject]$Fields`);
    out.push('}');
    for (const v of vs) {
      const vf = variantFields(v);
      if (vf.length === 0) out.push(`$${snakeUpper(v.name)} = New-${name} -Kind '${v.name}'`);
    }
  } else if (id === 'bash') {
    for (const v of vs) {
      const vf = variantFields(v);
      out.push(
        `${mk}_${lower1(v.name)}() { echo "kind=${v.name}${vf.map((f) => ` ${f.name}=$1`).join('')}"; }`,
      );
    }
  } else if (id === 'r') {
    out.push(`${mk} <- function(kind, ...) {`);
    out.push(`  out <- list(...); out$kind <- kind; class(out) <- "${name}"; return(out)`);
    out.push(`}`);
  } else if (id === 'perl') {
    out.push(
      `sub ${mk} { my ($kind, %fields) = @_; return bless { kind => $kind, %fields }, '${name}'; }`,
    );
  } else if (id === 'd') {
    out.push(`struct ${name} {`);
    out.push(`    enum Kind { ${vs.map((v) => lower1(v.name)).join(', ')} }`);
    out.push(`    Kind kind;`);
    const allFields = [...new Set(vs.flatMap((v) => variantFields(v).map((f) => f.name)))];
    for (const f of allFields) out.push(`    // ${f}: 负载字段（按 kind 生效）`);
    out.push('}');
  } else if (id === 'vb') {
    out.push(`' ${name}: kind 标签 + 负载字段的运行期对象`);
  } else if (id === 'objectivec') {
    out.push(`@interface ${name} : NSObject`);
    out.push(`@property (nonatomic, copy) NSString *kind;`);
    out.push('@end');
  }
  return out;
}

/** 变体字段：命名变体直出；元组变体合成 f0/f1… 字段名（保证负载不丢失） */
function variantFields(v: A.VariantDef): A.FieldDef[] {
  if (v.fields && 'named' in v.fields) return v.fields.named;
  if (v.fields && 'tuple' in v.fields) {
    return v.fields.tuple.map((ty, i) => ({ name: `f${i}`, ty, attrs: [] }));
  }
  return [];
}

// ===== trait =====

function traitDecl(p: P, d: A.Item & { kind: 'trait' }, pi: ProjectedItem): string[] {
  const out: string[] = [];
  const name = d.name;
  const methods = d.items.filter(
    (it): it is A.TraitItem & { fn: A.FnDef } => it.kind === 'fn' || (it.kind === 'sig' && !!it.fn),
  );
  switch (p.lang.id) {
    case 'python': {
      out.push(`class ${name}(Protocol):  # noqa: D101 — HSL trait`);
      if (methods.length === 0) out.push('    pass');
      for (const m of methods) {
        // 无 self 的 trait 方法是关联函数 → @staticmethod（与 impl 侧并入类体的口径一致；
        // 此前一律补 self：Protocol 的 complete(self, request) 对不上实现类的 staticmethod）
        const isStatic = !m.fn.params.some((x) => x.self);
        if (isStatic) out.push('    @staticmethod');
        if (m.kind === 'fn' && !!m.fn.body) {
          // 默认实现（带方法体）：与 impl 方法同一活体翻译路径（fnDecl；译不出则如实抛
          // NotImplementedError）。此前不论有无方法体一律降成 `...` 桩 —— 默认方法体静默
          // 丢失，调用返回 None。
          out.push(
            ...fnDecl(
              p,
              m.fn,
              { item: d, module: pi.module, kind: 'trait', name },
              !isStatic,
              name,
            ).map((l) => (l.length ? `    ${l.replace('# noqa: D103', '# noqa: D102')}` : l)),
          );
          continue;
        }
        const args = [
          ...(isStatic ? [] : ['self']),
          ...m.fn.params
            .filter((x) => !x.self)
            .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`),
        ];
        const ret = m.fn.ret ? p.ty(m.fn.ret) : 'None';
        // 桩写成两行：单行 `def …: …  # noqa` 超宽时 black 会改写而 ruff format 不会，两个格式化器结论不一致。
        // 桩后自带空行：`...` 之后 ruff format 不补方法间空行而 black 会补（E301 同理）
        out.push(
          `    ${m.fn.isAsync ? 'async ' : ''}def ${m.fn.name}(${args.join(', ')}) -> ${ret}:  # noqa: D102`,
        );
        out.push('        ...');
        out.push('');
      }
      break;
    }
    case 'typescript': {
      out.push(`export interface ${name} {`);
      if (methods.length === 0) out.push('  // empty trait');
      for (const m of methods) {
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'unknown'}`)
          .join(', ');
        const ret = m.fn.ret ? p.ty(m.fn.ret) : 'void';
        out.push(`  ${m.fn.name}(${params}): ${m.fn.isAsync ? 'Promise<' + ret + '>' : ret};`);
      }
      out.push('}');
      break;
    }
    case 'javascript': {
      // JS：JSDoc 契约（运行期鸭子类型）
      out.push(`/** @interface ${name} — HSL trait 契约（JS 运行期鸭子类型）`);
      for (const m of methods) {
        out.push(
          ` * ${m.fn.name}(${m.fn.params
            .filter((x) => !x.self)
            .map((x) => patternName(x.pat) ?? 'arg')
            .join(', ')})${m.fn.isAsync ? ' [async]' : ''}`,
        );
      }
      out.push(' */');
      break;
    }
    case 'rust': {
      out.push(`pub trait ${name} {`);
      if (methods.length === 0) out.push('}');
      for (const m of methods) {
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : '()'}`)
          .join(', ');
        const ret = m.fn.ret ? ` -> ${p.ty(m.fn.ret)}` : '';
        const asyn = m.fn.isAsync ? 'async ' : '';
        out.push(`    ${asyn}fn ${m.fn.name}(&self${params ? ', ' + params : ''})${ret};`);
      }
      if (methods.length > 0) out.push('}');
      break;
    }
    case 'go': {
      out.push(`type ${name} interface {`);
      if (methods.length === 0) out.push('}');
      for (const m of methods) {
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'} ${x.ty ? p.ty(x.ty) : 'any'}`)
          .join(', ');
        const rets: string[] = [];
        if (m.fn.ret) rets.push(p.ty(m.fn.ret));
        out.push(`\t${m.fn.name}(${params})${rets.length ? ' ' + rets.join(', ') : ''}`);
      }
      if (methods.length > 0) out.push('}');
      break;
    }
    case 'cpp': {
      out.push(`class ${name} {  // HSL trait → 抽象类`);
      out.push('public:');
      out.push(`    virtual ~${name}() = default;`);
      for (const m of methods) {
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => `${x.ty ? p.ty(x.ty) : 'auto'} ${patternName(x.pat) ?? 'arg'}`)
          .join(', ');
        const ret = m.fn.ret ? p.ty(m.fn.ret) : 'void';
        out.push(`    virtual ${ret} ${m.fn.name}(${params}) = 0;`);
      }
      out.push('};');
      break;
    }
    case 'java':
      out.push(
        `interface ${name} {`,
        ...methods.map(
          (m) =>
            `    ${m.fn.ret ? p.ty(m.fn.ret) : 'Object'} ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${x.ty ? p.ty(x.ty) : 'Object'} ${patternName(x.pat) ?? 'arg'}`)
              .join(', ')}) throws Exception;`,
        ),
        '}',
      );
      break;
    case 'csharp':
      out.push(
        `internal interface ${name} {`,
        ...methods.map(
          (m) =>
            `    ${m.fn.ret ? p.ty(m.fn.ret) : 'void'} ${capitalize(m.fn.name)}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${x.ty ? p.ty(x.ty) : 'object'} ${patternName(x.pat) ?? 'arg'}`)
              .join(', ')});`,
        ),
        '}',
      );
      break;
    case 'kotlin':
      out.push(
        `interface ${name} {`,
        ...methods.map(
          (m) =>
            `    ${m.fn.isAsync ? 'suspend ' : ''}fun ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
              .join(', ')})${m.fn.ret ? `: ${p.ty(m.fn.ret)}` : ''}`,
        ),
        '}',
      );
      break;
    case 'swift':
      out.push(
        `protocol ${name} {`,
        ...methods.map(
          (m) =>
            `    func ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
              .join(
                ', ',
              )})${m.fn.isAsync ? ' async' : ''}${m.fn.ret ? ` -> ${p.ty(m.fn.ret)}` : ''}`,
        ),
        '}',
      );
      break;
    case 'scala':
      out.push(
        `trait ${name} {`,
        ...methods.map(
          (m) =>
            `  def ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
              .join(', ')})${m.fn.ret ? `: ${p.ty(m.fn.ret)}` : ''}`,
        ),
        '}',
      );
      break;
    case 'haskell': {
      // 类方法给出真实签名（类变量作接收者），并带默认实现（如实抛未翻译）——
      // 有默认实现时 instance 不定义该方法也不触发 -Wmissing-methods（-Wall 开启）
      out.push(`class ${name} m where`);
      if (methods.length === 0) out.push('  -- (no methods)');
      for (const m of methods) {
        const sig = [
          'm',
          ...m.fn.params.filter((x) => !x.self).map((x) => haskellArgType(p, x.ty)),
          m.fn.ret ? p.ty(m.fn.ret) : '()',
        ].join(' -> ');
        const meth = snakeLower(m.fn.name);
        out.push(`  ${meth} :: ${sig}`);
        out.push(`  ${meth} = error "dhv: ${name}.${meth} 默认实现未翻译"`);
      }
      break;
    }
    case 'ruby': {
      // 注释独占一行（`module X  # …` 会触发 RuboCop 的 Style/CommentedKeyword，且属于
      // 不安全修正、不会被自动改掉）；桩体换行书写，不依赖格式化器展开单行方法
      out.push(`# ${name} — HSL trait`);
      out.push(`module ${name}`);
      for (const m of methods) {
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => patternName(x.pat) ?? 'arg')
          .join(', ');
        out.push(`  def ${m.fn.name}(${params})`);
        out.push(`    raise NotImplementedError, '${name}#${m.fn.name}'`);
        out.push('  end');
      }
      out.push('end');
      break;
    }
    case 'php':
      // PSR-12：接口的开花括号独占一行（php-cs-fixer braces_position 实测）
      out.push(
        `interface ${name}`,
        '{',
        ...methods.map(
          (m) =>
            `    public function ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${x.ty ? p.ty(x.ty) : 'mixed'} $${patternName(x.pat) ?? 'arg'}`)
              .join(', ')})${m.fn.ret ? `: ${p.ty(m.fn.ret)}` : ''};`,
        ),
        '}',
      );
      break;
    case 'dart': {
      out.push(`abstract interface class ${name} {`);
      for (const m of methods) {
        const baseRet = m.fn.ret ? p.ty(m.fn.ret) : 'void';
        const retTy = m.fn.isAsync ? `Future<${baseRet}>` : baseRet;
        const params = m.fn.params
          .filter((x) => !x.self)
          .map((x) => `${x.ty ? p.ty(x.ty) : 'dynamic'} ${patternName(x.pat) ?? 'arg'}`)
          .join(', ');
        out.push(`  ${retTy} ${camel(m.fn.name)}(${params});`);
      }
      out.push('}');
      break;
    }
    case 'julia': {
      out.push(`abstract type ${name} end`);
      for (const m of methods) out.push(`# ${name}::${m.fn.name} — 由具体类型实现`);
      break;
    }
    case 'crystal': {
      out.push(`module ${name}`);
      for (const m of methods)
        out.push(
          `  abstract def ${m.fn.name}(${m.fn.params
            .filter((x) => !x.self)
            .map((x) => patternName(x.pat) ?? 'arg')
            .join(', ')})`,
        );
      out.push('end');
      break;
    }
    default: {
      out.push(cline(p.lang, `trait ${name}（HSL trait）— 方法契约:`));
      for (const m of methods)
        out.push(
          cline(
            p.lang,
            `  · ${m.fn.name}(${m.fn.params
              .filter((x) => !x.self)
              .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
              .join(', ')})${m.fn.ret ? ' -> ' + p.ty(m.fn.ret) : ''}`,
          ),
        );
    }
  }
  return out;
}

// ===== impl =====

function implDecl(
  p: P,
  d: A.Item & { kind: 'impl' },
  pi: ProjectedItem,
  _fileItems: ProjectedItem[],
): string[] {
  const out: string[] = [];
  const typeName = d.typeName;
  const traitNote = d.traitSegs ? ` for ${d.traitSegs.join('::')}` : '';
  switch (p.lang.id) {
    case 'python': {
      // 若 struct 同文件：方法并入类体（由 merge 处理，此处独立文件时输出自由函数）
      for (const m of d.methods) {
        out.push(...fnDecl(p, m, pi, true, typeName));
      }
      break;
    }
    case 'typescript':
    case 'javascript': {
      for (const m of d.methods) out.push(...fnDecl(p, m, pi, true, typeName));
      break;
    }
    case 'rust': {
      out.push(`impl${traitNote ? ' ' + d.traitSegs!.join('::') + ' for ' : ' '}${typeName} {`);
      for (const m of d.methods) {
        // 无 self 的 fn 是关联函数（不加接收者参数）；impl 内成员一律 pub（跨模块 `crate::..`
        // 路径要可见）。此前恒按方法处理：关联函数被加上 `self: &T`，rustc 必拒。
        const hasSelf = m.params.some((x) => x.self);
        out.push(
          ...fnDecl(p, m, pi, hasSelf, typeName).map(
            (l) => `    ${l.replace(/^(async )?fn /, '$1pub fn ')}`,
          ),
        );
      }
      out.push('}');
      break;
    }
    case 'go': {
      // 方法接收者
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'} ${x.ty ? p.ty(x.ty) : 'any'}`)
          .join(', ');
        const rets = m.ret ? ` ${goRet(p.ty(m.ret))}` : '';
        out.push(`func (self *${typeName}) ${m.name}(${params})${rets} {`);
        out.push(...tryBody(p, m, pi, typeName));
        out.push('}');
      }
      break;
    }
    case 'cpp': {
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => `${x.ty ? p.ty(x.ty) : 'auto'} ${patternName(x.pat) ?? 'arg'}`)
          .join(', ');
        const ret = m.ret ? p.ty(m.ret) : 'void';
        out.push(`${ret} ${typeName}::${m.name}(${params}) {`);
        out.push(...tryBody(p, m, pi, typeName));
        out.push('}');
      }
      break;
    }
    case 'swift': {
      out.push(`extension ${typeName} {`);
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
          .join(', ');
        out.push(
          `    func ${m.name}(${params})${m.isAsync ? ' async' : ''}${m.ret ? ` -> ${p.ty(m.ret)}` : ''} {`,
        );
        out.push(...tryBody(p, m, pi, typeName).map((l) => '        ' + l));
        out.push('    }');
      }
      out.push('}');
      break;
    }
    case 'kotlin': {
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`)
          .join(', ');
        out.push(`fun ${typeName}.${m.name}(${params})${m.ret ? `: ${p.ty(m.ret)}` : ''} {`);
        out.push(...tryBody(p, m, pi, typeName));
        out.push('}');
      }
      break;
    }
    case 'ruby': {
      // 注释独占一行：`class X  # …` 触发 RuboCop 的 Style/CommentedKeyword（不安全修正）
      out.push(`# ${typeName} — HSL impl${traitNote}`);
      out.push(`class ${typeName}`);
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => patternName(x.pat) ?? 'arg')
          .join(', ');
        out.push(`  def ${m.name}(${params})`);
        out.push(...tryBody(p, m, pi, typeName));
        out.push('  end');
      }
      out.push('end');
      break;
    }
    case 'php': {
      for (const m of d.methods) {
        const params = m.params
          .filter((x) => !x.self)
          .map((x) => `${x.ty ? p.ty(x.ty) : 'mixed'} $${patternName(x.pat) ?? 'arg'}`)
          .join(', ');
        out.push(`function ${typeName}_${m.name}(${params})`, '{');
        out.push(...tryBody(p, m, pi, typeName));
        out.push('}');
      }
      break;
    }
    case 'scala': {
      out.push(`object ${typeName}Ops {  // HSL impl${traitNote}`);
      for (const m of d.methods) {
        const params = [
          `self: ${typeName}`,
          ...m.params
            .filter((x) => !x.self)
            .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'Any'}`),
        ].join(', ');
        out.push(`  def ${m.name}(${params})${m.ret ? `: ${p.ty(m.ret)}` : ''} = {`);
        out.push(...tryBody(p, m, pi, typeName).map((l) => '    ' + l));
        out.push('  }');
      }
      out.push('}');
      break;
    }
    case 'haskell': {
      if (d.traitSegs) {
        out.push(`instance ${d.traitSegs.join('::')} ${typeName} where`);
        for (const m of d.methods) {
          // 实例方法用无参绑定（`name = error …`）而不是模式绑定：多形参方法的
          // `name _ = …` 只覆盖一个模式，-Wall 的 -Wincomplete-patterns 会判错
          out.push(`  ${snakeLower(m.name)} = error "dhv: ${typeName}.${m.name} 未翻译"`);
        }
      } else {
        for (const m of d.methods) {
          // 固有 impl 的方法按顶层函数投射（Haskell 没有类外方法），签名带具体接收者
          const sig = [
            typeName,
            ...m.params.filter((x) => !x.self).map((x) => haskellArgType(p, x.ty)),
            m.ret ? p.ty(m.ret) : '()',
          ].join(' -> ');
          out.push(
            `${snakeLower(typeName)}_${snakeLower(m.name)} :: ${sig}`,
            `${snakeLower(typeName)}_${snakeLower(m.name)} = error "dhv: ${typeName}.${m.name} 未翻译"`,
          );
        }
      }
      break;
    }
    case 'julia': {
      for (const m of d.methods) {
        const params = [
          `self::${typeName}`,
          ...m.params
            .filter((x) => !x.self)
            .map((x) => `${patternName(x.pat) ?? 'arg'}::${x.ty ? p.ty(x.ty) : 'Any'}`),
        ].join(', ');
        out.push(`function ${m.name}(${params})`);
        out.push(...tryBody(p, m, pi, typeName));
        out.push('end');
      }
      break;
    }
    default: {
      out.push(cline(p.lang, `impl ${typeName}${traitNote} — 方法:`));
      for (const m of d.methods) out.push(cline(p.lang, `  · ${m.name}（见围栏 HSL 源）`));
      for (const m of d.methods) {
        out.push(...fnDecl(p, m, pi, false, typeName));
      }
    }
  }
  return out;
}

// ===== fn =====

/**
 * 尝试活体翻译函数体；译不出返回 null（fnDecl 的唯一判定点）。`report = false` 用于只问
 * 「能否翻译」的预判（如实现类型是否给 trait 默认方法补委托）：不重复上报 emit 期告警。
 */
function tryTranspile(p: P, fn: A.FnDef, report: boolean): string[] | null {
  if (!((p.lang.body === 'full' || p.lang.body === 'logic') && fn.body)) return null;
  try {
    return transpileBody(
      fn,
      p.lang,
      {
        ty: p.ty,
        enums: p.ctx.enums,
        strLit: p.strLit,
        warn: report ? p.ctx.warn : undefined,
        userImpls: p.ctx.userImpls,
        traits: p.ctx.traits,
        traitDefaults: p.ctx.traitDefaults,
        userFns: p.ctx.userFns,
        fnRets: p.ctx.fnRets,
      },
      p.ind,
    );
  } catch (err) {
    if (!(err instanceof TranspileError)) throw err;
    if (report && process.env.DHV_DEBUG_BODY) console.error(`[body] ${fn.name} -> ${err.message}`);
    return null;
  }
}

export function fnDecl(
  p: P,
  fn: A.FnDef,
  pi: ProjectedItem,
  isMethod: boolean,
  selfType?: string,
): string[] {
  const out: string[] = [];
  const L = p.lang.id;
  const { head, ret } = fnHeader(p, fn, { isMethod, selfType });
  const name =
    isMethod &&
    selfType &&
    ['python', 'typescript', 'javascript'].includes(L) === false &&
    ['java', 'csharp'].includes(L)
      ? fn.name
      : fn.name;

  // full/logic 语言尝试活体翻译
  const body = tryTranspile(p, fn, true);

  // 围栏块名：方法（含并入类体的关联函数）带类型名前缀，避免不同类型的同名方法在 sync 回写时撞名
  const fenceName = selfType ? `${selfType}_${fn.name}` : fn.name;

  // v0.2.55 L-15 修复：活体翻译可执行后端（python/typescript/javascript）此前投射
  // `fn main` 只生成函数定义、无入口调用 —— 生成物运行「成功」（exit 0）但零输出零
  // 副作用（语法校验绿灯完全看不见行为为空；rust 后端 L-6 已有入口语义，三个
  // full 后端从未对齐）。入口形态（fn main 无参，与 R-1 入口约定一致；带参 main
  // 不是入口形态，不触发）在文件级追加入口守卫：直接运行时执行 main()，退出码 =
  // 返回值（与 dhv run 语义对齐）。被 import/exec 消费时惰性：python 用
  // globals().get('__name__')（exec 命名空间缺 __name__ 锭也不 NameError）；
  // js/ts 用 import.meta.url 与 argv[1] 真实路径比对（ESM 无 __main__ 惯例）。
  const isEntryForm = !isMethod && fn.name === 'main' && fn.params.length === 0;

  switch (L) {
    case 'python': {
      // D102/D103：文档的权威位置是 HSL 源码（镜像围栏即源码本身），生成物不另写 docstring
      // —— 逐 def 行 noqa（只豁免这一行，其余 D 规则照常）。
      out.push(`${head}${ret}:  # noqa: ${isMethod ? 'D102' : 'D103'}`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      else if (fn.ret && !/None|->\s*$/.test(ret)) {
        /* python 隐式返回尾表达式 */
      }
      if (isEntryForm) {
        out.push('');
        out.push(
          '# @dhv:generated — 入口守卫（L-15）：直接运行本文件 = 执行 main()，退出码 = 返回值；',
        );
        out.push(
          '# 被 import / exec 消费时不触发（globals().get 防 exec 命名空间缺 __name__ 锭）。',
        );
        out.push("if globals().get('__name__') == '__main__':");
        // 无返回值的入口：先调用再以 0 退出 —— `SystemExit(main())` 把 None 当值用，
        // mypy strict 报 func-returns-value（生成物实测）。
        if (!fn.ret || /^None\b/.test(p.ty(fn.ret))) {
          out.push(`    ${fn.name}()`);
          out.push('    raise SystemExit(0)');
        } else {
          out.push(`    raise SystemExit(${fn.name}())`);
        }
      }
      break;
    }
    case 'typescript': {
      // contract 桩体只有 throw：命名形参在 tsc noUnusedParameters / eslint 下报未使用
      // （first_ok.ts 实测）—— 桩体时把参数名改成 `_x`（TS 的「刻意未用」约定）
      out.push(`export ${body === null ? muffleParamNames(head) : head}${ret} {`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      if (isEntryForm) {
        out.push('');
        out.push(
          '// @dhv:generated — 入口守卫（L-15）：仅直接运行本文件时执行 main()，退出码 = 返回值；',
        );
        out.push('// 被 import 消费时不触发（import.meta.url 与实际入口比对）。');
        out.push("import { pathToFileURL } from 'node:url';");
        out.push("import { realpathSync } from 'node:fs';");
        out.push('let _dhv_is_entry = false;');
        out.push('try {');
        out.push("  _dhv_is_entry = typeof process !== 'undefined' && !!process.argv[1]");
        out.push('    && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;');
        out.push('} catch { /* eval/REPL 消费形态：非直接运行 */ }');
        out.push('if (_dhv_is_entry) {');
        out.push(`  const _dhv_rc = ${fn.name}();`);
        out.push('  if (_dhv_rc !== 0) process.exit(_dhv_rc);');
        out.push('}');
      }
      break;
    }
    case 'javascript': {
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => {
          const n = patternName(x.pat) ?? 'arg';
          return body === null && !n.startsWith('_') ? `_${n}` : n;
        });
      const allParams = isMethod && selfType ? ['self', ...params] : params;
      out.push(`export ${fn.isAsync ? 'async ' : ''}function ${name}(${allParams.join(', ')}) {`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      if (isEntryForm) {
        out.push('');
        out.push(
          '// @dhv:generated — 入口守卫（L-15）：仅直接运行本文件时执行 main()，退出码 = 返回值；',
        );
        out.push('// 被 import 消费时不触发（import.meta.url 与实际入口比对）。');
        out.push("import { pathToFileURL } from 'node:url';");
        out.push("import { realpathSync } from 'node:fs';");
        out.push('let _dhv_is_entry = false;');
        out.push('try {');
        out.push("  _dhv_is_entry = typeof process !== 'undefined' && !!process.argv[1]");
        out.push('    && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;');
        out.push('} catch { /* eval/REPL 消费形态：非直接运行 */ }');
        out.push('if (_dhv_is_entry) {');
        out.push(`  const _dhv_rc = ${fn.name}();`);
        out.push('  if (_dhv_rc !== 0) process.exit(_dhv_rc);');
        out.push('}');
      }
      break;
    }
    case 'rust': {
      // v0.2.53 修复（rustc 真机实测）：Rust 的 fn main 签名受 Termination trait 约束
      // （i64 不实现 —— 合法集仅 ()/bool/i32/u8-u32/ExitCode/Result 等）。
      // HSL 入口约定 fn main() -> i64（R-1，无参）投 rust 时改名 hsl_main +
      // 生成进程级 wrapper（exit code = 返回值截断 i32，语义与 interp run 对齐）。
      // 带参数的 main 不属入口形态（R-1 之外），保持原样不触发本规则。
      const isEntry = !isMethod && fn.name === 'main' && !!fn.ret && fn.params.length === 0;
      const head2 = isEntry ? head.replace(/fn main\(/, 'fn hsl_main(') : head;
      out.push(`${head2}${ret} {`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      if (isEntry) {
        // Result 入口：Err → stderr 一行 + 退出码 1，Ok → 0（dhv-ts run 的口径 —— Ok 的载荷
        // 不参与退出码）。`hsl_main() as i32` 对 Result 不成立。
        const ok = resultOkOf(fn.ret);
        const errTy = fn.ret?.kind === 'path' ? fn.ret.args?.[1] : undefined;
        const errIsString = errTy?.kind === 'path' && errTy.segs.join('::') === 'String';
        if (ok) {
          out.push(
            '// @dhv:generated — 入口包装：Err → stderr + 退出码 1，Ok → 0（与 dhv-ts run 同口径）',
          );
          out.push('fn main() {');
          out.push('    if let Err(e) = hsl_main() {');
          out.push(errIsString ? '        eprintln!("dhv: Err({e})");' : '        let _ = e;');
          out.push('        std::process::exit(1);');
          out.push('    }');
          out.push('}');
        } else out.push('fn main() { std::process::exit(hsl_main() as i32); }');
      }
      break;
    }
    case 'go': {
      // 入口形态（fn main 无参）：go 的 main 拿不到返回值语义 —— 改名 hsl_main + 包装器：
      // Result → Err 时 stderr 一行 + 退出码 1，Ok → 0（与 dhv-ts run 同口径）；
      // 整型返回 → 退出码 = 返回值（与 rust 后端 / python·ts·js 入口守卫同口径）；单元返回不包装。
      const isEntryForm = !isMethod && fn.name === 'main' && fn.params.length === 0;
      const okTy = isEntryForm ? resultOkOf(fn.ret) : null;
      const isUnitRet = !fn.ret || (fn.ret.kind === 'path' && fn.ret.segs.join('') === '()');
      const wrap = isEntryForm && (okTy !== null || !isUnitRet);
      out.push(`${wrap ? head.replace(/^func main\(/, 'func hsl_main(') : head}${ret} {`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) {
        out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      } else if (fn.ret && !goBodyEndsWithReturn(body) && !goTailIfChainReturns(body)) {
        // v1.4.10（真机 go vet 实测）：body 尾已是 return 时再补零值兜底 = unreachable code。
        // v0.2.73：尾链 if/else 全分支 return 同样算「已返回」（此前漏判 → vet unreachable）。
        // Result 的签名是 (T, error)：兜底必须两个值（此前 `return nil` 编译不过）。
        const ok = resultOkOf(fn.ret);
        out.push(
          ok ? `\treturn _dhvZero[${p.ty(ok)}](), nil` : '\treturn' + ` ${goZero(p.ty(fn.ret))}`,
        );
      } else if (!fn.ret && !goBodyEndsWithReturn(body) && !goTailIfChainReturns(body)) {
        out.push('\treturn');
      }
      out.push('}');
      if (wrap) {
        out.push('');
        out.push(
          okTy
            ? '// @dhv:generated — 入口包装：Err → stderr + 退出码 1，Ok → 0（与 dhv-ts run 同口径）'
            : '// @dhv:generated — 入口包装：退出码 = 返回值',
        );
        out.push('func main() {');
        out.push('\t_dhv_rc, _dhv_err := hsl_main()');
        out.push('\tif _dhv_err != nil {');
        out.push('\t\tfmt.Fprintln(os.Stderr, _dhv_err)');
        out.push('\t\tos.Exit(1)');
        out.push('\t}');
        out.push(okTy ? '\t_ = _dhv_rc' : '\tos.Exit(int(_dhv_rc))');
        out.push('}');
      }
      break;
    }
    case 'cpp': {
      // 入口形态（fn main 无参）：C++ 的 main 必须返回 int —— 改名 hsl_main + 包装器：
      // 退出码 = 返回值；Result 的 Err 即异常 → stderr 一行 + 退出码 1（与 dhv-ts run 同口径）。
      // 此前 `int64_t main()` / `void main()` 直接编译不过（clang++：「'main' must return 'int'」）。
      const isEntryForm = !isMethod && fn.name === 'main' && fn.params.length === 0;
      const okTy = isEntryForm ? resultOkOf(fn.ret) : null;
      const isUnitRet = !fn.ret || (fn.ret.kind === 'path' && fn.ret.segs.join('') === '()');
      out.push(`${isEntryForm ? head.replace(/^(\S+ )main\(/, '$1hsl_main(') : head} {`);
      out.push(...p.fence(pi.item, fenceName, body, p.ind));
      if (body === null) out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      if (isEntryForm) {
        out.push('');
        out.push('// @dhv:generated — 入口包装（C++ 的 main 必须返回 int）：退出码 = 返回值；');
        out.push('// Err 即异常 → stderr 一行 + 退出码 1（与 dhv-ts run 同口径）');
        out.push('int main() {');
        out.push('    try {');
        out.push(
          okTy || isUnitRet
            ? '        hsl_main();'
            : '        return static_cast<int>(hsl_main());',
        );
        out.push('    } catch (const std::exception& e) {');
        out.push('        std::cerr << e.what() << std::endl;');
        out.push('        return 1;');
        out.push('    } catch (...) {');
        out.push('        return 1;');
        out.push('    }');
        out.push('    return 0;');
        out.push('}');
      }
      break;
    }
    case 'swift':
    case 'kotlin':
    case 'scala':
    case 'dart':
    case 'groovy': {
      if (L === 'scala') {
        out.push(`${head}${ret} = {`);
        out.push(...p.fence(pi.item, fenceName, null, p.ind));
        out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
        out.push('}');
      } else if (L === 'kotlin') {
        out.push(`${head}${ret} {`);
        out.push(...p.fence(pi.item, fenceName, null, p.ind));
        out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
        out.push('}');
      } else if (L === 'dart') {
        const retTy = fn.ret ? p.ty(fn.ret) : 'dynamic';
        const params = fn.params
          .filter((x) => !x.self)
          .map((x) => `${x.ty ? p.ty(x.ty) : 'dynamic'} ${patternName(x.pat) ?? 'arg'}`)
          .join(', ');
        out.push(`${retTy} ${fn.name}(${params}) {`);
        out.push(...p.fence(pi.item, fenceName, null, p.ind));
        out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
        out.push('}');
      } else {
        out.push(`${head}${ret} {`);
        out.push(...p.fence(pi.item, fenceName, null, p.ind));
        out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
        out.push('}');
      }
      break;
    }
    case 'ruby': {
      out.push(`${head}`);
      out.push(...p.fence(pi.item, fenceName, null, p.ind));
      out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('end');
      break;
    }
    case 'php': {
      // PSR-12：函数的开花括号独占一行（php-cs-fixer braces_position 实测）
      out.push(`${head}${ret}`, '{');
      out.push(...p.fence(pi.item, fenceName, null, p.ind));
      out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      break;
    }
    case 'lua': {
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => patternName(x.pat) ?? 'arg')
        .join(', ');
      out.push(`function ${fn.name}(${params})`);
      out.push(...p.fence(pi.item, fenceName, null, p.ind));
      out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('end');
      break;
    }
    case 'perl': {
      out.push(head);
      out.push(
        `    my (${fn.params
          .filter((x) => !x.self)
          .map((x) => '$' + (patternName(x.pat) ?? 'arg'))
          .join(', ')}) = @_;`,
      );
      out.push(...p.fence(pi.item, fenceName, null, p.ind));
      out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('}');
      break;
    }
    case 'bash': {
      out.push(head);
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'powershell': {
      out.push(head);
      // p.ty 对内建标量返回 `[long]`；用户类型（Action）不带方括号 —— 这里统一补，
      // 否则生成 `Action$action`（Parser 实测语法错）
      const psType = (ty: A.HType | undefined): string => {
        if (!ty) return '[object]';
        const t = p.ty(ty);
        return t.startsWith('[') ? t : `[${t}]`;
      };
      out.push(
        `    param(${fn.params
          .filter((x) => !x.self)
          .map((x) => `${psType(x.ty)}$${patternName(x.pat) ?? 'arg'}`)
          .join(', ')})`,
      );
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'r': {
      out.push(`${head} {`);
      out.push(...p.fence(pi.item, fenceName, null, '  '));
      out.push(p.unimpl('  ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'elixir': {
      out.push(head);
      out.push(...p.fence(pi.item, fenceName, null, '  '));
      out.push(p.unimpl('  ', `${fenceName} 未翻译`));
      out.push('end');
      break;
    }
    case 'erlang': {
      out.push(
        `${snakeLower(name)}(${fn.params
          .filter((x) => !x.self)
          .map((x) => snakeLower(patternName(x.pat) ?? 'Arg'))
          .join(', ')}) ->`,
      );
      out.push(...p.fence(pi.item, fenceName, null, ''));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      break;
    }
    case 'haskell': {
      // 真实签名 + 未翻译桩（-Wall 的 -Wmissing-signatures 要求顶层绑定带签名；
      // 桩用无参绑定 `name = error …`，多形参也不会触发 -Wincomplete-patterns）
      const sigName = snakeLower(fn.name);
      out.push(`${sigName} :: ${haskellFnSig(p, fn)}`);
      out.push(`${sigName} = error "dhv: ${fenceName} 未翻译"`);
      out.push(...p.fence(pi.item, fenceName, null, ''));
      break;
    }
    case 'ocaml': {
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `(${patternName(x.pat) ?? 'arg'} : ${x.ty ? p.ty(x.ty) : 'obj'})`)
        .join(' ');
      out.push(`let ${fn.name} ${params} =`);
      out.push(...p.fence(pi.item, fenceName, null, '  '));
      out.push(p.unimpl('  ', `${fenceName} 未翻译`));
      break;
    }
    case 'fsharp': {
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `(${patternName(x.pat) ?? 'arg'} : ${x.ty ? p.ty(x.ty) : 'obj'})`)
        .join(' ');
      out.push(`let ${fn.name} ${params} =`);
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      break;
    }
    case 'zig': {
      const argNames = fn.params.filter((x) => !x.self).map((x) => patternName(x.pat) ?? 'arg');
      out.push(
        `pub fn ${fn.name}(${fn.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'anytype'}`)
          .join(', ')})${fn.ret ? ` ${p.ty(fn.ret)}` : ' void'} {`,
      );
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      // zig 把「未使用的函数参数」判为编译错误（实测 zig build-obj）：桩体显式丢弃参数
      for (const n of argNames) out.push(`    _ = ${n};`);
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'nim': {
      // Nim 官方命名风格是 camelCase：`--styleCheck:error` 下 snake_case 的 proc 名
      // 直接判定为错误（nim check 实测）
      out.push(
        `proc ${camel(fn.name)}*(${fn.params
          .filter((x) => !x.self)
          .map((x) => `${patternName(x.pat) ?? 'arg'}: ${x.ty ? p.ty(x.ty) : 'auto'}`)
          .join(', ')})${fn.ret ? `: ${p.ty(fn.ret)}` : ''} =`,
      );
      out.push(...p.fence(pi.item, fenceName, null, '  '));
      out.push(p.unimpl('  ', `${fenceName} 未翻译`));
      break;
    }
    case 'java': {
      const retTy = fn.ret ? p.ty(fn.ret) : 'Object';
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `${x.ty ? p.ty(x.ty) : 'Object'} ${patternName(x.pat) ?? 'arg'}`)
        .join(', ');
      out.push(
        `static ${fn.isAsync ? 'java.util.concurrent.CompletableFuture<' + retTy + '>' : retTy} ${camel(fn.name)}(${params}) throws Exception {`,
      );
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'csharp': {
      const retTy = fn.ret ? p.ty(fn.ret) : 'void';
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `${x.ty ? p.ty(x.ty) : 'object'} ${patternName(x.pat) ?? 'arg'}`)
        .join(', ');
      out.push(
        `public static ${fn.isAsync ? 'async System.Threading.Tasks.Task<' + retTy + '>' : retTy} ${capitalize(fn.name)}(${params}) {`,
      );
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'objectivec': {
      // 形参之间必须有逗号；自定义类型（结构体 / 枚举）在 C 里是指针，先 @class 前向声明；
      // 不加 static —— 契约函数在文件里没有调用点，-Wunused-function 在 -Wall -Werror 下判错
      const retT = fn.ret ? objcType(p, fn.ret) : { text: 'void', object: false };
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `${objcType(p, x.ty).text} ${patternName(x.pat) ?? 'arg'}`);
      const fwd = objcCustomNames(p, [fn.ret, ...fn.params.map((x) => x.ty)]);
      if (fwd.length > 0) out.push(`@class ${fwd.join(', ')};`);
      out.push(`${retT.text} ${fn.name}(${params.join(', ')}) {`);
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'd': {
      const retTy = fn.ret ? p.ty(fn.ret) : 'void';
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `${x.ty ? p.ty(x.ty) : 'auto'} ${patternName(x.pat) ?? 'arg'}`)
        .join(', ');
      out.push(`${retTy} ${fn.name}(${params}) {`);
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('}');
      break;
    }
    case 'vb': {
      const retTy = fn.ret ? p.ty(fn.ret) : 'Object';
      const params = fn.params
        .filter((x) => !x.self)
        .map((x) => `ByVal ${patternName(x.pat) ?? 'arg'} As ${x.ty ? p.ty(x.ty) : 'Object'}`)
        .join(', ');
      out.push(`Function ${capitalize(fn.name)}(${params}) As ${retTy}`);
      out.push(...p.fence(pi.item, fenceName, null, '    '));
      out.push(p.unimpl('    ', `${fenceName} 未翻译`));
      out.push('End Function');
      break;
    }
    // Crystal / Julia 是 end 结尾的块语言：此前与 swift/groovy 共用 `{ … }` 分支，
    // 生成 `def f(x) : Int64 {` —— Crystal 没有花括号函数体，语法直接非法
    // （container 矩阵的 crystal build 会当场红）
    case 'crystal':
    case 'julia': {
      out.push(`${head}${ret}`);
      out.push(...p.fence(pi.item, fenceName, null, p.ind));
      out.push(p.unimpl(p.ind, `${fenceName} 未翻译`, fn));
      out.push('end');
      break;
    }
    default: {
      out.push(cline(p.lang, `fn ${fn.name} — 见围栏 HSL 源`));
      out.push(...p.contractFence(pi.item, fenceName, ''));
    }
  }
  void name;
  return out;
}

function goZero(ty: string): string {
  if (ty === 'string') return '""';
  if (/^(int|uint|float|size)/.test(ty) || /^(int|uint|float)\d+/.test(ty)) return '0';
  if (ty === 'bool') return 'false';
  if (ty.startsWith('*')) return 'nil';
  if (ty.startsWith('[]') || ty.startsWith('map[')) return 'nil';
  return 'nil';
}

/** impl 方法体（contract 语言统一走 fnDecl 的 fence 路径） */
function tryBody(p: P, fn: A.FnDef, pi: ProjectedItem, selfType: string): string[] {
  if ((p.lang.body === 'full' || p.lang.body === 'logic') && fn.body) {
    try {
      const lines = transpileBody(
        fn,
        p.lang,
        {
          ty: p.ty,
          enums: p.ctx.enums,
          strLit: p.strLit,
          warn: p.ctx.warn,
          userImpls: p.ctx.userImpls,
          traits: p.ctx.traits,
          traitDefaults: p.ctx.traitDefaults,
          userFns: p.ctx.userFns,
          fnRets: p.ctx.fnRets,
        },
        p.ind,
      );
      return p.fence(pi.item, `${selfType}_${fn.name}`, lines, p.ind);
    } catch {
      /* fallthrough */
    }
  }
  return p.fence(pi.item, `${selfType}_${fn.name}`, null, p.ind);
}

// ===== const / typealias =====

function constDecl(p: P, d: A.Item & { kind: 'const' }, _pi: ProjectedItem): string[] {
  const out: string[] = [];
  const val = exprLitText(d.value);
  const ty = d.ty ? p.ty(d.ty) : '';
  switch (p.lang.id) {
    case 'python':
      out.push(`${snakeUpper(d.name)} = ${val ?? 'None'}  # ${ty}`);
      break;
    case 'typescript':
      out.push(`export const ${snakeUpper(d.name)} = ${val ?? 'undefined'} as any;`);
      break;
    case 'javascript':
      out.push(`export const ${snakeUpper(d.name)} = ${val ?? 'undefined'};`);
      break;
    case 'rust':
      out.push(`pub const ${d.name.toUpperCase()}: ${ty || 'i64'} = ${val ?? '0'};`);
      break;
    case 'go':
      out.push(`const ${d.name} = ${val ?? 'nil'}  // ${ty}`);
      break;
    case 'cpp':
      out.push(`static const ${ty || 'int64_t'} ${d.name} = ${val ?? '0'};`);
      break;
    case 'java':
      out.push(`static final ${ty || 'Object'} ${d.name.toUpperCase()} = ${val ?? 'null'};`);
      break;
    case 'csharp':
      out.push(`internal const ${ty || 'object'} ${d.name} = ${val ?? 'null'};`);
      break;
    case 'kotlin':
      out.push(`const val ${d.name.toUpperCase()}: ${ty || 'Any'} = ${val ?? 'TODO()'};`);
      break;
    case 'swift':
      out.push(`let ${snakeUpper(d.name)}: ${ty || 'Any'} = ${val ?? 'TODO()'}`);
      break;
    case 'haskell':
      out.push(`${snakeLower(d.name)} :: ${haskellConstType(p, d)}`);
      out.push(`${snakeLower(d.name)} = ${val ?? `error "dhv: ${d.name} 未翻译"`}`);
      break;
    case 'erlang':
      out.push(`-define(${snakeUpper(d.name)}, ${val ?? 'undefined'}).`);
      break;
    case 'elixir':
      out.push(`@${snakeLower(d.name)} ${val ?? 'nil'}  # ${ty}`);
      break;
    case 'vb':
      out.push(`Const ${d.name} As ${ty || 'Object'} = ${val ?? 'Nothing'}`);
      break;
    case 'lua':
      out.push(`${d.name} = ${val ?? 'nil'}  -- ${ty}`);
      break;
    case 'ruby':
      out.push(`${snakeUpper(d.name)} = ${val ?? 'nil'}  # ${ty}`);
      break;
    case 'php':
      out.push(`const ${d.name.toUpperCase()} = ${val ?? 'null'};`);
      break;
    default:
      out.push(cline(p.lang, `const ${d.name}: ${ty} = ${val ?? '?'}（契约）`));
  }
  return out;
}

function typealiasDecl(p: P, d: A.Item & { kind: 'typealias' }, _pi: ProjectedItem): string[] {
  const out: string[] = [];
  const ty = p.ty(d.value);
  switch (p.lang.id) {
    case 'python':
      out.push(`${d.name} = ${ty}  # type alias`);
      break;
    case 'typescript':
      out.push(`export type ${d.name} = ${ty};`);
      break;
    case 'javascript':
      out.push(`// typealias ${d.name} = ${ty}`);
      break;
    case 'rust':
      out.push(`pub type ${d.name} = ${ty};`);
      break;
    case 'go':
      out.push(`type ${d.name} = ${ty}`);
      break;
    case 'cpp':
      out.push(`using ${d.name} = ${ty};`);
      break;
    case 'csharp':
      out.push(`using ${d.name} = ${ty};`);
      break;
    case 'kotlin':
      out.push(`typealias ${d.name} = ${ty}`);
      break;
    case 'swift':
      out.push(`typealias ${d.name} = ${ty}`);
      break;
    case 'scala':
      out.push(`type ${d.name} = ${ty}`);
      break;
    case 'ocaml':
    case 'fsharp':
      out.push(`type ${lower1(d.name)} = ${ty}`);
      break;
    case 'haskell':
      out.push(`type ${d.name} = ${ty}`);
      break;
    case 'julia':
      out.push(`const ${d.name} = ${ty}`);
      break;
    case 'dart':
      out.push(`typedef ${d.name} = ${ty};`);
      break;
    case 'zig':
      out.push(`pub const ${d.name} = ${ty};`);
      break;
    case 'nim':
      out.push(`type ${d.name}* = ${ty}`);
      break;
    case 'd':
      out.push(`alias ${d.name} = ${ty};`);
      break;
    case 'vb':
      out.push(`' typealias ${d.name} = ${ty}`);
      break;
    default:
      out.push(cline(p.lang, `typealias ${d.name} = ${ty}`));
  }
  return out;
}

// ===== graph 脚手架 =====

function graphDecl(p: P, d: A.Item & { kind: 'graph' }, pi: ProjectedItem): string[] {
  const out: string[] = [];
  const g = d.graph;
  const nodes = g.body.filter((s) => s.t === 'node').map((s) => s.decl as A.NodeDecl);
  const edges = g.body.filter((s) => s.t === 'edge').map((s) => s.decl as A.EdgeDecl);
  const hasLoop = g.body.some(
    (s) => s.t === 'stmt' && s.stmt.kind === 'expr' && s.stmt.expr.kind === 'loop',
  );
  const lg = p.lang;

  out.push(cline(lg, ''));
  out.push(cline(lg, `@dhv:generated — graph ${g.name} 脚手架（${p.ctx.scale} 尺度）· 不可手改`));
  out.push(cline(lg, `拓扑：${nodes.map((n) => n.name).join(', ') || '(无节点)'}`));
  for (const e of edges) {
    const guard = e.guardExpr ? '（guard）' : '';
    out.push(cline(lg, `边：${e.endpoints.join(' -> ')}${guard}`));
  }
  out.push(cline(lg, `AgentLoop：${hasLoop ? '✓（编译期强制 match 全分支）' : '✗ G-1 违规'}`));
  out.push(cline(lg, ''));

  // 尺度形态
  if (p.ctx.scale === 'microkernel') {
    out.push(cline(p.lang, 'microkernel：节点 → Plugin 实现，边 → 事件总线订阅'));
    out.push(...microkernelScaffold(p, g.name, nodes));
  } else {
    out.push(cline(p.lang, 'monolith：节点 → 函数，边 → 直接调用'));
    out.push(...monolithScaffold(p, g.name, nodes));
  }
  // 围栏 HSL 全文
  out.push('');
  out.push(...p.contractFence(pi.item, `graph_${g.name}`, ''));
  return out;
}

function monolithScaffold(p: P, name: string, nodes: A.NodeDecl[]): string[] {
  const out: string[] = [];
  const L = p.lang.id;
  const fnName = `${snakeLower(name)}_run`;
  if (L === 'python') {
    out.push(`def ${fnName}() -> None:  # noqa: D103`);
    out.push(`    ${cline(p.lang, '节点实例化（monolith：局部变量）')}`);
    for (const n of nodes) out.push(`    ${n.name} = None  # ${p.ty(n.ty)}`);
    out.push(`    while True:`);
    out.push(`        ${cline(p.lang, 'AgentLoop：match Action — 全分支处理（S-6）')}`);
    out.push(`        break`);
  } else if (L === 'typescript' || L === 'javascript') {
    out.push(`export function ${fnName}(): void {`);
    for (const n of nodes) out.push(`  let ${n.name}: any = null; // ${p.ty(n.ty)}`);
    out.push(`  while (true) {`);
    out.push(`    // AgentLoop：match Action — 全分支处理（S-6）`);
    out.push(`    break;`);
    out.push(`  }`);
    out.push(`}`);
  } else if (L === 'rust') {
    out.push(`pub fn ${fnName}() {`);
    for (const n of nodes) out.push(`    let mut ${n.name}: ${p.ty(n.ty)} = todo!();`);
    out.push(`    loop {`);
    out.push(`        // AgentLoop：match Action — 全分支处理（S-6）`);
    out.push(`        break;`);
    out.push(`    }`);
    out.push(`}`);
  } else if (L === 'go') {
    out.push(`func ${fnName}() {`);
    for (const n of nodes) out.push(`\tvar ${n.name} ${p.ty(n.ty)}`);
    out.push(`\tfor {`);
    out.push(`\t\t_ = ${nodes[0]?.name ?? '_'} // AgentLoop`);
    out.push(`\t\tbreak`);
    out.push(`\t}`);
    out.push(`}`);
  } else if (L === 'cpp') {
    out.push(`void ${fnName}() {`);
    for (const n of nodes) out.push(`    ${p.ty(n.ty)} ${n.name};`);
    out.push(`    while (true) {`);
    out.push(`        // AgentLoop：match Action — 全分支处理（S-6）`);
    out.push(`        break;`);
    out.push(`    }`);
    out.push(`}`);
  } else {
    out.push(cline(p.lang, `${fnName}()：节点局部化 + while 循环 + 全分支 match（见围栏 HSL）`));
  }
  return out;
}

function microkernelScaffold(p: P, name: string, nodes: A.NodeDecl[]): string[] {
  const out: string[] = [];
  const L = p.lang.id;
  const regName = `${snakeLower(name)}_plugins`;
  if (L === 'python') {
    out.push(`${regName}: dict[str, Any] = {}  # 事件总线注册表`);
    for (const n of nodes) out.push(`${regName}['${n.name}'] = None  # Plugin 注入位`);
    out.push(`def ${snakeLower(name)}_run() -> None:  # noqa: D103`);
    out.push(`    while True:`);
    out.push(`        ${cline(p.lang, '事件总线驱动 AgentLoop（边 = 订阅）')}`);
    out.push(`        break`);
  } else if (L === 'typescript' || L === 'javascript') {
    out.push(`export const ${regName} = new Map<string, unknown>();`);
    for (const n of nodes) out.push(`${regName}.set('${n.name}', null); // Plugin 注入位`);
    out.push(`export function ${snakeLower(name)}_run(): void {`);
    out.push(`  while (true) {`);
    out.push(`    // 事件总线驱动 AgentLoop（边 = 订阅）`);
    out.push(`    break;`);
    out.push(`  }`);
    out.push(`}`);
  } else if (L === 'rust') {
    out.push(`pub struct ${name}Plugin {`);
    out.push(`    pub name: String,`);
    out.push(`    pub on_event: fn(evt: &str, payload: &str) -> String,`);
    out.push(`}`);
    out.push(`pub fn ${snakeLower(name)}_run() {`);
    // 骨架占位：图体在源镜像围栏内由用户填充，空图时 bus 未用、循环立即 break ——
    // 这两条 lint 针对的是占位形态本身（clippy unused_mut / never_loop 实测）
    out.push(`    #[allow(unused_mut, unused_variables)]`);
    out.push(`    let mut bus: Vec<${name}Plugin> = Vec::new();`);
    for (const n of nodes)
      out.push(`    bus.push(${name}Plugin { name: "${n.name}".into(), on_event: todo!() });`);
    out.push(`    #[allow(clippy::never_loop)]`);
    out.push(`    loop {`);
    out.push(`        // 事件总线驱动 AgentLoop`);
    out.push(`        break;`);
    out.push(`    }`);
    out.push(`}`);
  } else if (L === 'go') {
    out.push(`type ${name}Plugin interface {`);
    out.push(`\tName() string`);
    out.push(`\tOnEvent(evt string, payload any) any`);
    out.push(`}`);
    out.push(`var ${regName} = map[string]${name}Plugin{}`);
    for (const n of nodes) out.push(`// ${regName}["${n.name}"] = /* Plugin 注入位 */`);
  } else {
    out.push(cline(p.lang, `事件总线 + Plugin 注册表（${nodes.map((n) => n.name).join(', ')}）`));
  }
  return out;
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

function exprLitText(e: A.Expr): string | undefined {
  if (e.kind === 'lit') {
    if (e.lit.t === 'int') return String(e.lit.v);
    // v0.2.70（ML 语料对拍驱动）：f64 整值 const 字面量（如 `1.0`）此前经
    // String(v) 归一为 `1`，rust 后端 `pub const M: f64 = 1;` 触发 rustc
    // E0308（mismatched types）。dhv（Rust）侧用 lit.raw 保留 `1.0` ——
    // 双端对齐：无 `.`/`e` 的浮点表示补 `.0` 后缀（LitVal 不存原文，
    // dhv-ts parser 只保留数值）。
    if (e.lit.t === 'float') {
      const s = String(e.lit.v);
      return /[.eE]/.test(s) ? s : s + '.0';
    }
    if (e.lit.t === 'bool') return e.lit.v ? 'true' : 'false';
    if (e.lit.t === 'str') return JSON.stringify(e.lit.v);
  }
  return undefined;
}

export function capitalize(s: string): string {
  return s ? s[0]!.toUpperCase() + s.slice(1) : s;
}
export function lower1(s: string): string {
  return s ? s[0]!.toLowerCase() + s.slice(1) : s;
}
export function camel(s: string): string {
  return s.replace(/_([a-z0-9])/g, (_, c: string) => c.toUpperCase());
}
function snakeUpper(s: string): string {
  return s.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toUpperCase();
}
function snakeLower(s: string): string {
  return s.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase();
}
function lowerSnake(s: string): string {
  return s.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase();
}
function snakeAtom(s: string): string {
  return s.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase();
}
/** Erlang 类型标注：注册表给出的内建类型原样；裸标识符是自定义类型 → `name()`（本模块类型） */
function erlType(t: string): string {
  const s = t.trim();
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(s) ? `${snakeLower(s)}()` : s;
}
function haskellField(struct: string, field: string): string {
  return `_f_${snakeLower(struct)}_${snakeLower(field)}`;
}
/**
 * Haskell 模块名：文件 stem 的首字母大写形式。`Main` 要避开 —— module Main 里的
 * `main` 被 GHC 当作程序入口，要求 `main :: IO t`；契约层投射的 `main` 是普通函数
 * （如 `main :: Int64`），放在 Main 模块里必然类型检查失败。
 */
export function haskellModuleName(stem: string): string {
  const cleaned = stem.replace(/\W/g, '');
  const name = cleaned.charAt(0).toUpperCase() + cleaned.slice(1);
  if (!name) return 'Hsl';
  return name === 'Main' ? 'MainHsl' : name;
}

/**
 * Objective-C 类型串：Objective-C 没有值语义的自定义类型 —— 结构体 / 枚举投射成
 * NSObject 子类，签名与属性里必须是指针（`Action *`）。Option / Result / Box 在
 * Objective-C 里没有对应容器，退化为内层类型。返回的 object 决定属性用 strong
 * 还是 assign（标量属性上写 strong 是编译错误）。
 */
function objcType(p: P, ty?: A.HType): { text: string; object: boolean } {
  if (!ty) return { text: 'id', object: true };
  if (
    ty.kind === 'path' &&
    ['Option', 'Result', 'Box'].includes(ty.segs[0]!) &&
    (ty.args?.length ?? 0) > 0
  ) {
    return objcType(p, ty.args![0]);
  }
  const head = ty.kind === 'path' ? ty.segs[0]! : '';
  const mapped = (p.lang.types as Record<string, string | undefined>)[head];
  if (ty.kind === 'path' && mapped === undefined) {
    // 自定义类型（可能带泛型实参）：Objective-C 的类型层没有泛型用户类型 —— 指向
    // 类本身，泛型实参见 HSL 源围栏
    const name = ty.segs[ty.segs.length - 1]!;
    return { text: `${name} *`, object: true };
  }
  const text = p.ty(ty);
  return { text, object: text.includes('*') || text.trim() === 'id' };
}

/** 声明里引用的自定义类型名（需要 `@class` 前向声明；内建映射类型不算） */
function objcCustomNames(p: P, types: (A.HType | undefined)[]): string[] {
  const names = new Set<string>();
  const walk = (ty?: A.HType): void => {
    if (!ty) return;
    if (ty.kind === 'path') {
      const mapped = (p.lang.types as Record<string, string | undefined>)[ty.segs[0]!];
      if (mapped === undefined) names.add(ty.segs[ty.segs.length - 1]!);
      for (const a of ty.args ?? []) walk(a);
      return;
    }
    if (ty.kind === 'ref' || ty.kind === 'paren') {
      walk(ty.inner);
      return;
    }
    if (ty.kind === 'tuple') for (const i of ty.items) walk(i);
    if (ty.kind === 'array' || ty.kind === 'slice') walk(ty.elem);
  };
  for (const t of types) walk(t);
  return [...names].sort();
}

/**
 * 构造器位置的类型：含空格的类型应用（`Map k v` / `Maybe a` / `Either e t`）必须加括号，
 * 否则每个空格都被当成下一个构造器实参（GHC 实测：`CallTool String Map String String`
 * 把 Map 之后的两个参数并进 Action）。与 Rust 引擎 hs_arg_type 同规则。
 */
function haskellArgType(p: P, ty: A.HType | undefined): string {
  if (!ty) return '()';
  const t = p.ty(ty);
  return /\s/.test(t) && !/^[([{]/.test(t) ? `(${t})` : t;
}
/** 顶层函数的完整签名（含返回类型；无返回值 = `()`） */
function haskellFnSig(p: P, fn: A.FnDef): string {
  const parts = fn.params.filter((x) => !x.self).map((x) => haskellArgType(p, x.ty));
  parts.push(fn.ret ? p.ty(fn.ret) : '()');
  return parts.join(' -> ');
}
/** 常量没有显式类型注解时的字面量类型（-Wall 的 -Wmissing-signatures 要求每个顶层绑定有签名） */
function haskellConstType(p: P, d: A.Item & { kind: 'const' }): string {
  if (d.ty) return p.ty(d.ty);
  const e = d.value;
  if (e.kind === 'lit') {
    if (e.lit.t === 'str') return 'String';
    if (e.lit.t === 'bool') return 'Bool';
    if (e.lit.t === 'float') return 'Double';
    if (e.lit.t === 'int') return 'Integer';
  }
  return 'Integer';
}
