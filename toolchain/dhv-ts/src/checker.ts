// ============================================================================
// dhv-ts/src/checker.ts — dhv-ts 静态检查（解释器级）
// ----------------------------------------------------------------------------
// 检查范围（完整类型推导归 dhv Rust 编译器管，此处做结构级/词法级铁律）：
//   S-2  裸 .unwrap() 警告
//   S-4  对不可变绑定赋值（作用域分析）
//   S-6  match 穷尽性（枚举注册表）+ graph AgentLoop 内 _ 通配兜底
//   S-7  未使用的 let / import
//   S-8  同作用域遮蔽
//   S-19 内建值类型（String/Vec/HashMap/Option/Result）方法面白名单 —— 未知方法
//        check 期即 error（v0.2.67 #13：原 v0.2.58 的 warning 升级，check/run
//        对齐「check 过 = run 不炸」；接收者类型可知面扩到注解/字面量/构造器/链式）
//   S-20 struct/变体字面量字段校验（未知/缺失/重复 —— 与运行期
//        evalStructExpr 同口径，提前到 check；实测：构造不存在字段 check
//        全绿、run 静默收下，类型安全闸门缺位）
//   S-21 类型注解符合性（字面量级，v0.2.73）：注解与初始化器的静态「形」
//        可判且不相容 → error（`let n: i64 = "text"` / `fn f() -> i64 { "x" }` /
//        实参 / 结构体字段 / 赋值 / Ok·Some 载荷）。此前双端对注解不符一律放行，
//        「强类型到底」只在 S-13/S-14 的字面量域生效
//   E-1  定义内重名（v0.2.73：结构体字段 / 枚举变体 / 变体字段）
//   E-3  引用不存在（v0.2.73：未知枚举变体、已知结构体上的未知字段 —— 含模式位）
//   E-4  实参/元数不符（v0.2.73：顶层函数调用、元组变体构造、元组/变体模式）
//   E-5  break / continue 不在循环内（v0.2.73；闭包/async 块重置循环深度）
//   M3   import 名未被源模块 export（静态版，与 interp 运行期 M3 同权）
//   G-1  graph 必含 AgentLoop
//   G-2  edge 端点必须已声明
//   G-3  无条件环（编译期可判定死锁）
//   G-4  孤岛节点警告
//   P-3  投射目标存在性
//   P-4  投射语言合法性
//   P-6  scale 不在入口文件（警告）
//   N-1  native 语言标识合法性
// ============================================================================

import * as A from './ast';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { LoadedProgram } from './linker';
import { getLang, isStaticLangId, resolveLangId, listLangs } from './backends/registry';
import { treeToTokens } from './interp';
import { parseExprsFromTokens } from './parser';
import { isStdPath, STD_MODULES } from './std';
import {
  STRING_METHODS,
  CHAR_METHODS,
  VEC_METHODS,
  MAP_METHODS,
  OPTION_METHODS,
  RESULT_METHODS,
} from './builtins';

export interface Diag {
  severity: 'error' | 'warning';
  code: string;
  msg: string;
  file: string;
  line: number;
  col: number;
}

// 后端语言集合来自 backends/registry（BNF v1.4 §5.2，38 后端）
const NATIVE_LANGS = new Set(listLangs().map((l) => l.id));

// ---- N-6（#23 / v0.2.71）：native typescript 空分组 "()" 词法扫描 ----
// 剥离 JS 字符串字面量与注释（内容替换为同长度空格，保留换行，防误报：
// return "Ok(())" 这类合法代码不因字面量内容触发）。
function stripJsStringsAndComments(src: string): string {
  let out = '';
  let i = 0;
  const n = src.length;
  while (i < n) {
    const c = src[i]!;
    if (c === '"' || c === "'" || c === '`') {
      const quote = c;
      out += ' ';
      i++;
      while (i < n && src[i] !== quote) {
        out += src[i] === '\n' ? '\n' : ' ';
        if (src[i] === '\\') {
          // 转义序列跳两格（占位保持长度）
          i++;
          if (i < n) out += src[i] === '\n' ? '\n' : ' ';
        }
        i++;
      }
      if (i < n) {
        out += ' ';
        i++;
      } // 收尾引号
      continue;
    }
    if (c === '/' && src[i + 1] === '/') {
      while (i < n && src[i] !== '\n') {
        out += ' ';
        i++;
      }
      continue;
    }
    if (c === '/' && src[i + 1] === '*') {
      out += '  ';
      i += 2;
      while (i < n && !(src[i] === '*' && src[i + 1] === '/')) {
        out += src[i] === '\n' ? '\n' : ' ';
        i++;
      }
      if (i < n) {
        out += '  ';
        i += 2;
      }
      continue;
    }
    out += c;
    i++;
  }
  return out;
}
// 三类非法空分组位置（箭头函数 `() =>` 与 IIFE `(() => {...})()` 白名单排除）：
// ① 嵌套空分组 `X(())` —— Ok(()) / Err(()) / Some(()) 高频现场（注意四段：
//    开-开-闭-闭；只写三段会误伤 IIFE 开头 `(()`，org 语料实测教训）；
// ② 逗号/等号后空分组 `f(x, ())` / `x = ()`（后随 => 者为箭头函数，放行）；
// ③ return 后空分组 `return ()`（后随 => 者为返回箭头函数，放行）。
const N6_EMPTY_GROUP_RE = /\(\s*\(\s*\)\s*\)|[=,]\s*\(\s*\)(?!\s*=>)|\breturn\s*\(\s*\)(?!\s*=>)/;

// v0.2.51 E-2：当前文件可见的可调用名（顶层 fn/graph/macrodef/import 名）。
// 检查器按文件串行运行，模块级游标是单线程安全的；
// 修复盲区：此前调用未定义/未 import 的函数（如 sort_desc 漏 import）
// check 全绿、run 才炸 —— 符号解析是纯静态可判定的，不应留到运行期。
let visibleCallables: Set<string> = new Set();
// 单段调用白名单：预导入构造器（两段路径形式不在本检查范围）
const CALL_WHITELIST = new Set(['Ok', 'Err', 'Some', 'None']);

// v0.2.53 L-2：import 别名 → 枚举原名映射（S-6 穷尽性对别名臂生效）。
// 修复盲区：此前 `import { Shape as S }` 后 match `S::Circle` 臂因首段 'S'
// 不在 enums 注册表而被穷尽性检查忽略 —— 别名臂完全绕过 S-6。
let enumAlias: Map<string, string> = new Map();

// v0.2.56 S-18（#L-22）：已知结构体名（值模型断层预警用）。
// 语义：native 块返回的 plain object 不带 __struct/__enum 运行时标记 →
// foreign 值 —— 字段直通可用，但 .clone()/方法/模式派发全失效（Curator
// 实录运行期 panic「foreign 没有方法 clone」）。结构体字面量注解（let :
// Vec<Entity> = native）是静态可判定的断层现场 —— 提前警告。
let knownStructs: Set<string> = new Set();

// v0.2.73 S-21 / E-3：已知枚举名（形状判定与变体存在性检查用）
let knownEnums: Set<string> = new Set();

// v0.2.60 S-20：struct 字段注册表（name → 字段名列表）与枚举变体命名字段
// 注册表（enum → variant → 字段名列表）—— 字面量校验的静态事实源。
// 只在名字可解析时校验（import 别名/宏生成等未登记情形静默跳过，
// 不制造假阳性）；类型推导仍归 dhv Rust 编译器管（本检查器是结构级铁律）。
let structFieldNames: Map<string, string[]> = new Map();
let enumVariantFieldNames: Map<string, Map<string, string[]>> = new Map();

// v0.2.67 S-19（#13）：用户 impl 方法名注册表（typeName → 方法名集合）——
// 与 interp registerItem 的注册面同源（各模块顶层 impl 项，inherent + trait
// 方法合并）。运行期只有 Option/Result（__enum 标记的枚举值）会经 impls
// 派发用户方法；String/Vec/HashMap 是原始值（无类型标记），impl 永不派发
//（实测：impl String 的方法 run 仍报「String 没有方法」）—— 因此豁免只对
// Option/Result 生效，这正是 builtinMethodFor || impls 派发的静态镜像。
let implMethods: Map<string, Set<string>> = new Map();

// ---- v0.2.73 S-21 / E-3 / E-4：类型事实注册表 ----
// 结构体字段类型（struct → 字段名 → 注解）—— 字段字面量值与字段访问的静态事实源。
let structFieldTypes: Map<string, Map<string, A.HType>> = new Map();
// 枚举变体载荷形状：{ named: 字段名 → 注解 } | { tuple: 按位注解 }
type VariantShape = { named: Map<string, A.HType> } | { tuple: A.HType[] };
let enumVariantShapes: Map<string, Map<string, VariantShape>> = new Map();
// 顶层常量名 → 静态形（具名常量作初始化器时的类型事实）
let constShapes: Map<string, Shape> = new Map();
// 当前文件可见的顶层函数签名（fn 名 / import 别名 → 参数与返回注解）—— E-4
// 实参个数与 S-21 实参/返回值检查的事实源。嵌套 fn（graph 体 / 块语句内）
// 一并收集；宏生成、std 虚拟模块、方法调用不在表内 → 不判。
interface FnSig {
  params: A.FnParam[];
  ret?: A.HType;
}
let fnSigs: Map<string, FnSig> = new Map();
// 当前函数体（fn / graph / impl·trait 方法 / 带返回注解的闭包）的返回类型注解
let curRet: A.HType | undefined;
// E-5：循环嵌套深度与可见标签（闭包 / async 块进出时清零）
let loopDepth = 0;
let loopLabels: string[] = [];

export function checkProgram(program: LoadedProgram): Diag[] {
  const diags: Diag[] = [];
  const enums = new Map<string, string[]>(); // name -> variants
  knownStructs = new Set<string>();
  knownEnums = new Set<string>();
  structFieldNames = new Map<string, string[]>(); // S-20：进程内多轮 check 防脏状态
  structFieldTypes = new Map();
  enumVariantShapes = new Map();
  enumVariantFieldNames = new Map<string, Map<string, string[]>>();
  // S-19（#13）：先于任何检查收集全部模块顶层 impl 的方法名（运行期
  // registerItem 在模块加载时注册，跨模块可见 —— check 侧同序预收集）
  implMethods = new Map<string, Set<string>>();
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind === 'impl') {
        let set = implMethods.get(item.typeName);
        if (!set) {
          set = new Set<string>();
          implMethods.set(item.typeName, set);
        }
        for (const m of item.methods) set.add(m.name);
      }
    }
  }
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind === 'enum') {
        enums.set(
          item.name,
          item.variants.map((v) => v.name),
        );
        knownEnums.add(item.name);
        // S-20：登记变体命名字段（元组变体走调用语法，不参与字面量校验）
        const vm = new Map<string, string[]>();
        // S-21/E-3/E-4：变体载荷形状（命名字段注解 / 元组按位注解）
        const shapes = new Map<string, VariantShape>();
        for (const v of item.variants) {
          if (v.fields && 'tuple' in v.fields) {
            shapes.set(v.name, { tuple: v.fields.tuple });
          } else if (v.fields?.named) {
            vm.set(
              v.name,
              v.fields.named.map((f) => f.name),
            );
            shapes.set(v.name, {
              named: new Map(v.fields.named.map((f) => [f.name, f.ty] as const)),
            });
          } else {
            shapes.set(v.name, { tuple: [] });
          }
        }
        enumVariantShapes.set(item.name, shapes);
        enumVariantFieldNames.set(item.name, vm);
      }
      if (item.kind === 'struct') {
        knownStructs.add(item.name);
        structFieldNames.set(
          item.name,
          item.fields.map((f) => f.name),
        );
        structFieldTypes.set(item.name, new Map(item.fields.map((f) => [f.name, f.ty] as const)));
      }
    }
  }
  // S-21：顶层常量的静态形（注解优先；无注解取值的形）
  constShapes = new Map();
  for (const [, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind !== 'const') continue;
      const s = (item.ty ? shapeOfTy(item.ty) : null) ?? shapeOfExpr(item.value, undefined);
      if (s !== null) constShapes.set(item.name, s);
    }
  }

  // L-2：构建别名 → 原名映射（仅枚举；struct 别名不参与穷尽性）
  enumAlias = new Map<string, string>();
  for (const [file, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind !== 'import') continue;
      const entries =
        item.spec.t === 'single'
          ? [{ name: item.spec.name, alias: item.spec.alias }]
          : item.spec.t === 'items'
            ? item.spec.items.map((it) => ({ name: it.name, alias: it.alias }))
            : [];
      const srcPath = path.resolve(path.dirname(file), item.path);
      const srcAst = program.files.get(srcPath);
      if (!srcAst) continue; // 标准库虚拟模块 / 不可解析路径（M3/L-0 由别处报）
      for (const e of entries) {
        if (!e.alias) continue;
        const hit = srcAst.items.find(
          (it) => it.kind === 'enum' && (it as { name?: string }).name === e.name,
        );
        if (hit) enumAlias.set(e.alias, e.name);
      }
    }
  }

  // M3（静态）：import 名必须被源模块 export —— 与 interp linkProgram 运行期检查同权，
  // 但提前到 check 阶段（否则 emit/run 才报错，check 却全绿 —— nova 实录过的盲区）。
  const exportMap = new Map<string, Set<string>>();
  for (const [file, ast] of program.files) {
    const s = new Set<string>();
    for (const item of ast.items) {
      if (item.kind === 'import' || item.kind === 'macrodef' || item.kind === 'macrocallitem')
        continue;
      const name =
        item.kind === 'fn'
          ? item.fn.name
          : item.kind === 'graph'
            ? item.graph.name
            : item.kind === 'impl'
              ? ''
              : (item as { name?: string }).name;
      if (name && (item as { exported?: boolean }).exported) s.add(name);
    }
    exportMap.set(file, s);
  }
  for (const [file, ast] of program.files) {
    for (const item of ast.items) {
      if (item.kind !== 'import') continue;
      if (isStdPath(item.path)) continue; // 标准库虚拟模块：名字全部隐式可见
      const resolved = path.resolve(path.dirname(file), item.path);
      const exp = exportMap.get(resolved);
      if (!exp) continue; // 路径不存在已由 linker L-0 报告
      const names: string[] =
        item.spec.t === 'items'
          ? item.spec.items.map((x) => x.name)
          : item.spec.t === 'single'
            ? [item.spec.name]
            : [];
      for (const n of names) {
        if (!exp.has(n)) {
          diags.push(
            err(
              'M3',
              `import 失败："${n}" 未被 ${path.basename(resolved)} export`,
              item.span,
              file,
            ),
          );
        }
      }
    }
  }

  for (const [file, ast] of program.files) {
    const topLevel = new Set<string>();
    // v0.2.51 E-2：收集本文件可见可调用名（含 import 别名）
    visibleCallables = new Set<string>();
    for (const item of ast.items) {
      const nm = itemCallableName(item);
      if (nm) visibleCallables.add(nm);
    }
    // v0.2.73：元组结构体构造 `Pair(1, 2)` 与常量闭包 `const f = |x| x; f(1)` 也是
    // 合法的单段调用目标 —— 此前 E-2 把它们误报成「未定义的函数」（实测 Pair(1, 2)
    // 即中招）。结构体名取全程序注册表（过宽只会少报，不制造误报）
    for (const s of knownStructs) visibleCallables.add(s);
    for (const item of ast.items) {
      if (item.kind === 'const') visibleCallables.add(item.name);
    }
    for (const item of ast.items) {
      if (item.kind === 'import') {
        if (item.spec.t === 'items')
          for (const x of item.spec.items) visibleCallables.add(x.alias ?? x.name);
        if (item.spec.t === 'single') visibleCallables.add(item.spec.alias ?? item.spec.name);
      }
    }
    // 嵌套 fn（graph body / 块语句内的 fn 项）同样可调用（nova 实录：
    // graph 体内的 fn evidence_mass 等嵌套定义）。与 S-7 同款源码行扫描，
    // 方向是过宽（字符串/注释里的 fn 名进白名单）而非误报 —— 误报会阻断合法工程。
    {
      const lines = astSource(file);
      for (const line of lines) {
        const m = /\b(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(line);
        if (m) visibleCallables.add(m[1]!);
      }
    }
    // v0.2.73 E-4 / S-21：本文件可见的函数签名（顶层 fn + 嵌套 fn + import 引入的 fn）
    fnSigs = new Map();
    const collectStmts = (stmts: A.Stmt[]): void => {
      for (const st of stmts) {
        if (st.kind === 'item') collectSigItem(st.item);
        else if (st.kind === 'expr') collectExpr(st.expr);
      }
    };
    const collectExpr = (e: A.Expr | undefined): void => {
      if (!e) return;
      switch (e.kind) {
        case 'block':
        case 'asyncblock':
          collectStmts(e.stmts);
          break;
        case 'loop':
        case 'while':
        case 'whilelet':
        case 'for':
          collectExpr(e.body);
          break;
        case 'if':
        case 'iflet':
          collectExpr(e.then);
          collectExpr(e.els);
          break;
        case 'match':
          for (const arm of e.arms) collectExpr(arm.body);
          break;
        case 'closure':
          collectExpr(e.body);
          break;
        default:
          break;
      }
    };
    const collectSigItem = (item: A.Item): void => {
      if (item.kind === 'fn') {
        if (!fnSigs.has(item.fn.name))
          fnSigs.set(item.fn.name, { params: item.fn.params, ret: item.fn.ret });
        collectStmts(item.fn.body ?? []);
      } else if (item.kind === 'graph') {
        for (const gs of item.graph.body) {
          if (gs.t === 'item') collectSigItem(gs.item);
          else if (gs.t === 'stmt' && gs.stmt.kind === 'item') collectSigItem(gs.stmt.item);
        }
      } else if (item.kind === 'impl') {
        for (const m of item.methods) collectStmts(m.body ?? []);
      } else if (item.kind === 'trait') {
        for (const ti of item.items) if (ti.fn) collectStmts(ti.fn.body ?? []);
      }
    };
    for (const item of ast.items) collectSigItem(item);
    for (const item of ast.items) {
      if (item.kind !== 'import') continue;
      const entries =
        item.spec.t === 'single'
          ? [{ name: item.spec.name, alias: item.spec.alias }]
          : item.spec.t === 'items'
            ? item.spec.items.map((it) => ({ name: it.name, alias: it.alias }))
            : [];
      const srcAst = program.files.get(path.resolve(path.dirname(file), item.path));
      if (!srcAst) continue;
      for (const en of entries) {
        const hit = srcAst.items.find(
          (it): it is Extract<A.Item, { kind: 'fn' }> => it.kind === 'fn' && it.fn.name === en.name,
        );
        // 本文件同名定义优先（import 名与本地 fn 同名属遮蔽，以本地签名为准）
        if (hit && !fnSigs.has(en.alias ?? en.name))
          fnSigs.set(en.alias ?? en.name, { params: hit.fn.params, ret: hit.fn.ret });
        const c = srcAst.items.find(
          (it): it is Extract<A.Item, { kind: 'const' }> =>
            it.kind === 'const' && it.name === en.name,
        );
        if (c) {
          const s = (c.ty ? shapeOfTy(c.ty) : null) ?? shapeOfExpr(c.value, undefined);
          if (s !== null) constShapes.set(en.alias ?? en.name, s);
        }
      }
    }

    // v0.2.73 E-1：定义内重名 —— 结构体字段 / 枚举变体 / 变体字段
    for (const item of ast.items) {
      if (item.kind === 'struct') {
        const seen = new Set<string>();
        for (const f of item.fields) {
          if (seen.has(f.name))
            diags.push(err('E-1', `结构体 ${item.name} 的字段 "${f.name}" 重复`, item.span, file));
          seen.add(f.name);
        }
      }
      if (item.kind === 'enum') {
        const seen = new Set<string>();
        for (const v of item.variants) {
          if (seen.has(v.name))
            diags.push(err('E-1', `枚举 ${item.name} 的变体 "${v.name}" 重复`, item.span, file));
          seen.add(v.name);
          if (v.fields && !('tuple' in v.fields) && v.fields.named) {
            const fseen = new Set<string>();
            for (const f of v.fields.named) {
              if (fseen.has(f.name))
                diags.push(
                  err(
                    'E-1',
                    `变体 ${item.name}::${v.name} 的字段 "${f.name}" 重复`,
                    item.span,
                    file,
                  ),
                );
              fseen.add(f.name);
            }
          }
        }
      }
    }
    // P-3/P-4：project 投射
    if (ast.project) {
      for (const p of ast.project.items) {
        const name = p.target[p.target.length - 1]!;
        const item = ast.items.find(
          (it) =>
            (it.kind === 'fn'
              ? it.fn.name
              : it.kind === 'graph'
                ? it.graph.name
                : it.kind === 'blockres' ||
                    it.kind === 'struct' ||
                    it.kind === 'enum' ||
                    it.kind === 'impl' ||
                    it.kind === 'trait' ||
                    it.kind === 'const' ||
                    it.kind === 'typealias'
                  ? (it as { name: string }).name
                  : '') === name,
        );
        if (!item) {
          // 也可能是 import 引入的名字（以本地可见名为准：带 as 别名时是别名）。
          // 命名空间导入（import * as ns）只引入名字 ns 本身：目标须写成 ns::Name ——
          // v0.2.73：此前只要文件里有任一 glob 导入，所有名字都被当作「已 import」，
          // P-3 被整体架空（nova 入口有 `import * as researcher_mod`，7 个未 import 的
          // 投射目标在 dhv-ts 全绿、在 dhv(Rust) 报 P-P3 —— 双引擎不一致实测）
          const imported = ast.items.some(
            (it) =>
              it.kind === 'import' &&
              ((it.spec.t === 'items' && it.spec.items.some((x) => (x.alias ?? x.name) === name)) ||
                (it.spec.t === 'single' && (it.spec.alias ?? it.spec.name) === name) ||
                (it.spec.t === 'glob' && p.target.length >= 2 && p.target[0] === it.spec.alias)),
          );
          if (!imported) {
            diags.push(
              err('P-3', `投射目标 "${p.target.join('::')}" 未定义（或未 import）`, p.span, file),
            );
            continue;
          }
        }
        const kind = item?.kind;
        if (kind === 'blockres') {
          if (!isStaticLangId(resolveLangId(p.lang))) {
            const staticList = listLangs()
              .filter((l) => l.tier === 0)
              .map((l) => l.id)
              .join('/');
            diags.push(
              err(
                'P-4',
                `静态资源 ${name} 只能投射到 ${staticList}（得到 ${p.lang}）`,
                p.span,
                file,
              ),
            );
          }
        } else if (
          kind === 'fn' ||
          kind === 'graph' ||
          kind === 'struct' ||
          kind === 'impl' ||
          kind === 'trait'
        ) {
          if (!getLang(resolveLangId(p.lang)) || isStaticLangId(resolveLangId(p.lang))) {
            const codeList = listLangs()
              .filter((l) => l.tier !== 0)
              .map((l) => l.id)
              .join('/');
            diags.push(
              err(
                'P-4',
                `${kind} ${name} 只能投射到编程语言后端（得到 ${p.lang}；注册表：${codeList}）`,
                p.span,
                file,
              ),
            );
          }
        }
      }
    }
    // §2.15（BNF v1.5）rules 声明校验：R3 重复类型 / R4 未知类型 / R2 占位符 / 语言注册
    if (ast.project && ast.project.rules.length > 0) {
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
      const seenRuleKinds = new Set<string>();
      for (const r of ast.project.rules) {
        if (!RULE_KINDS.has(r.kind)) {
          diags.push(
            err(
              'P-5',
              `投射规则类型 "${r.kind}" 未注册（支持 graph/fn/struct/enum/trait/const/type/block/static）`,
              r.span,
              file,
            ),
          );
          continue;
        }
        if (seenRuleKinds.has(r.kind)) {
          diags.push(
            err(
              'P-5',
              `投射规则类型 "${r.kind}" 重复声明（R3：同一类型只允许一条规则）`,
              r.span,
              file,
            ),
          );
          continue;
        }
        seenRuleKinds.add(r.kind);
        for (const m of r.path.match(/\{([^}]*)\}/g) ?? []) {
          if (m !== '{name}') {
            diags.push(
              err('P-5', `投射规则路径占位符 ${m} 未注册（v1 仅支持 {name}）`, r.span, file),
            );
          }
        }
        if (!getLang(resolveLangId(r.lang))) {
          diags.push(
            err('P-4', `投射规则语言 "${r.lang}" 未注册（registry 见 targets）`, r.span, file),
          );
        }
      }
    }

    // P-6：scale 应在含 graph 的文件
    if (ast.scale && !ast.items.some((it) => it.kind === 'graph')) {
      diags.push(warn('P-6', 'scale 声明应出现在含 graph 的入口文件', ast.scale.span, file));
    }

    // 顶层重名 E-001
    for (const item of ast.items) {
      const name = itemName(item);
      if (!name) continue;
      if (topLevel.has(name)) {
        diags.push(err('E-1', `重复定义顶层项 "${name}"`, spanOf(item), file));
      }
      topLevel.add(name);
    }

    // import 使用检查（S-7）：源码行扫描（排除 import 行自身）
    const srcLines = astSource(file);
    for (const item of ast.items) {
      if (item.kind !== 'import') continue;
      const names: string[] = [];
      if (item.spec.t === 'items') for (const x of item.spec.items) names.push(x.alias ?? x.name);
      if (item.spec.t === 'single') names.push(item.spec.alias ?? item.spec.name);
      for (const n of names) {
        if (n.startsWith('_')) continue;
        const used = srcLines.some((line, idx) => {
          const trimmed = line.trim();
          if (trimmed.startsWith('import') || trimmed.startsWith('//') || trimmed.startsWith('*'))
            return false;
          void idx;
          return new RegExp(`\\b${escapeRe(n)}\\b`).test(line);
        });
        if (!used) diags.push(err('S-7', `import "${n}" 未使用`, item.span, file));
      }
      // v0.2.51 E-2：std 导入名必须在对应虚拟模块中真实存在
      // （此前 import { sort_dsc } 拼写错误要到 run 才报“不是可调用项”）
      if (isStdPath(item.path) && item.path !== 'std') {
        const mod = STD_MODULES[item.path];
        if (!mod) {
          diags.push(
            err(
              'E-2',
              `std 模块 "${item.path}" 不存在（可用：${Object.keys(STD_MODULES).join('/')}）`,
              item.span,
              file,
            ),
          );
        } else {
          for (const n of names) {
            if (n.startsWith('_')) continue;
            if (!(n in mod)) {
              diags.push(
                err(
                  'E-2',
                  `std 模块 "${item.path}" 无导出名 "${n}"（候选：${Object.keys(mod).slice(0, 12).join(', ')}…）`,
                  item.span,
                  file,
                ),
              );
            }
          }
        }
      }
    }

    // 逐项检查
    for (const item of ast.items) {
      checkItem(item, enums, diags, file);
    }
  }
  diags.sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line || a.col - b.col);
  return diags;
}

function escapeRe(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

const srcCache = new Map<string, string[]>();
function astSource(file: string): string[] {
  let lines = srcCache.get(file);
  if (!lines) {
    try {
      lines = fs.readFileSync(file, 'utf-8').split('\n');
    } catch {
      lines = [];
    }
    srcCache.set(file, lines);
  }
  return lines;
}

function itemName(item: A.Item): string | undefined {
  switch (item.kind) {
    case 'fn':
      return item.fn.name;
    case 'struct':
    case 'enum':
    case 'trait':
    case 'typealias':
    case 'blockres':
    case 'macrodef':
      return (item as { name?: string }).name;
    case 'const':
      return item.name;
    case 'graph':
      return item.graph.name;
    default:
      return undefined;
  }
}

// E-2 辅助：项的「可调用名」—— fn / graph（Graph::run）/ macrodef；
// 类型/常量不是调用目标（枚举变体经两段路径，不在本检查范围）
function itemCallableName(item: A.Item): string | undefined {
  switch (item.kind) {
    case 'fn':
      return item.fn.name;
    case 'graph':
      return item.graph.name;
    case 'macrodef':
      return (item as { name?: string }).name;
    default:
      return undefined;
  }
}
function spanOf(item: A.Item): A.Span {
  return (item as { span: A.Span }).span;
}

function checkItem(item: A.Item, enums: Map<string, string[]>, diags: Diag[], file: string): void {
  if (item.kind === 'const') {
    // v0.2.53 S-13：const 的整型域校验（与 let 同规则；const 必有值）
    if (item.ty) {
      checkIntLiteralRange(item.ty, item.value, diags, file);
      // v0.2.73 S-21：常量注解与值的符合性
      checkConform(item.value, item.ty, `常量 "${item.name}"`, undefined, diags, file);
    }
  }
  if (item.kind === 'fn' && item.fn.body) {
    // v0.2.51：函数参数进入作用域（E-2 调用检查需要；param 标记豁免 S-7）
    // v0.2.63：可变性随绑定传入（S-4 双端一致性）
    // v0.2.73 S-21：返回注解作为体内 return / 尾表达式的检查基准
    checkBody(
      item.fn.body,
      enums,
      diags,
      file,
      undefined,
      fnParamBindings(item.fn.params),
      item.fn.ret,
    );
    for (const p of item.fn.params) checkPatternShape(p.pat, diags, file, p.pat.span);
  }
  if (item.kind === 'graph') {
    checkGraph(item.graph, enums, diags, file);
  }
  if (item.kind === 'impl') {
    for (const m of item.methods) {
      if (m.body) {
        checkBody(m.body, enums, diags, file, undefined, fnParamBindings(m.params), m.ret);
      }
      for (const p of m.params) checkPatternShape(p.pat, diags, file, p.pat.span);
    }
  }
  if (item.kind === 'trait') {
    for (const ti of item.items) {
      if (ti.fn?.body) {
        checkBody(
          ti.fn.body,
          enums,
          diags,
          file,
          undefined,
          fnParamBindings(ti.fn.params),
          ti.fn.ret,
        );
      }
      if (ti.fn) for (const p of ti.fn.params) checkPatternShape(p.pat, diags, file, p.pat.span);
    }
  }
}

// ---- graph 检查（G1-G4）----
function checkGraph(
  g: A.GraphDef,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
): void {
  const declared = new Set<string>();
  for (const p of g.params) declared.add(p.name);
  const nodeNames = new Set<string>();
  const edgeList: { from: string; to: string; guarded: boolean; span: A.Span }[] = [];
  let hasLoop = false;
  for (const gs of g.body) {
    if (gs.t === 'node') {
      declared.add(gs.decl.name);
      nodeNames.add(gs.decl.name);
    } else if (gs.t === 'edge') {
      for (let i = 0; i + 1 < gs.decl.endpoints.length; i++) {
        edgeList.push({
          from: gs.decl.endpoints[i]!,
          to: gs.decl.endpoints[i + 1]!,
          guarded: !!(gs.decl.guardExpr || gs.decl.guardPattern),
          span: gs.decl.span,
        });
      }
    } else if (
      gs.t === 'stmt' &&
      gs.stmt.kind === 'expr' &&
      (gs.stmt.expr as { kind: string }).kind === 'loop'
    ) {
      hasLoop = true;
    }
  }
  // G-1
  if (!hasLoop)
    diags.push(
      err(
        'G-1',
        `graph ${g.name} 缺少 AgentLoop（graph body 必须恰含至少一个 loop）`,
        g.span,
        file,
      ),
    );
  // G-2（重新扫描，要求声明先于 edge）
  const seen = new Set<string>(g.params.map((p) => p.name));
  for (const gs of g.body) {
    if (gs.t === 'node') seen.add(gs.decl.name);
    if (gs.t === 'edge') {
      for (const ep of gs.decl.endpoints) {
        if (!seen.has(ep))
          diags.push(
            err(
              'G-2',
              `edge 端点 "${ep}" 未在 graph body 中声明（node/let，且声明须先于 edge）`,
              gs.decl.span,
              file,
            ),
          );
      }
    }
    if (gs.t === 'stmt' && gs.stmt.kind === 'let') {
      for (const n of patternNames(gs.stmt.pat)) seen.add(n);
    }
  }
  // G-3：无条件环
  const adj = new Map<string, { to: string; guarded: boolean }[]>();
  for (const e of edgeList) {
    if (!adj.has(e.from)) adj.set(e.from, []);
    adj.get(e.from)!.push({ to: e.to, guarded: e.guarded });
  }
  for (const start of adj.keys()) {
    // DFS 找回到 start 的路径，且路径上无 guard
    const stack: { node: string; anyGuard: boolean }[] = [{ node: start, anyGuard: false }];
    const visited = new Set<string>();
    while (stack.length) {
      const { node, anyGuard } = stack.pop()!;
      if (node === start && anyGuard && stack.length === 0 && visited.size > 0) continue;
      for (const e of adj.get(node) ?? []) {
        if (e.to === start) {
          if (!anyGuard && !e.guarded) {
            diags.push(
              err(
                'G-3',
                `拓扑存在无条件环：${start} -> ... -> ${start}（环上至少一条边需 on Guard 打破，G3）`,
                g.span,
                file,
              ),
            );
            stack.length = 0;
            break;
          }
          continue;
        }
        const key = node + '->' + e.to;
        if (visited.has(key)) continue;
        visited.add(key);
        stack.push({ node: e.to, anyGuard: anyGuard || e.guarded });
      }
    }
  }
  // G-4：孤岛节点
  const touched = new Set<string>();
  for (const e of edgeList) {
    touched.add(e.from);
    touched.add(e.to);
  }
  for (const n of nodeNames) {
    if (!touched.has(n))
      diags.push(
        warn(
          'G-4',
          `节点 "${n}" 没有任何 edge（孤岛节点；若为插件注入位请加注释说明）`,
          g.span,
          file,
        ),
      );
  }
  // G-8（v0.2.53）：重复边声明 —— 同 (from, to, 守卫指纹) 二次声明报错。
  // 实证：同一条 edge 复制两遍静默通过，拓扑统计（边数/覆盖率分母/变异基线）
  // 直接翻倍污染（Gauntlet 场景实测）。守卫指纹：pattern 递归序列化；expr 守卫
  // 用源码位置（同位置 + 同端点 ≡ 复制粘贴）—— 保守口径，不误报合法的
  // 「同向多守卫」并行边（Vigil 惯用法）。
  const edgeKeys = new Map<string, A.Span>();
  for (const gs of g.body) {
    if (gs.t !== 'edge') continue;
    for (let i = 0; i + 1 < gs.decl.endpoints.length; i++) {
      const guardFp = gs.decl.guardPattern
        ? patternFingerprint(gs.decl.guardPattern)
        : gs.decl.guardExpr
          ? // v0.2.62 修复：expr 守卫指纹改用「表达式结构序列化」（与 pattern
            // 指纹同思路，位置无关）。两段历史：
            //   ① span[0]/span[1] —— Span 是 {line,col,file} 对象，索引恒
            //     undefined → 所有 expr 守卫指纹相同，同端点两条不同合法守卫
            //     （x > 1 / x < 0，Vigil 惯用法）被 G-8 误杀（实测复现）。
            //   ② span.line:col —— 按源码位置，复制粘贴到下一行即漏检，
            //     与 G-8「复制粘贴检测」目标矛盾。
            // 结构指纹：同结构 ≡ 复制粘贴（G-8 拦截），不同条件 ≡ 同向多守卫
            //（合法并行边，不误报）——两个目标同时满足。
            `expr@${exprFingerprint(gs.decl.guardExpr)}`
          : 'unguarded';
      const key = `${gs.decl.endpoints[i]}->${gs.decl.endpoints[i + 1]}|${guardFp}`;
      const prev = edgeKeys.get(key);
      if (prev) {
        diags.push(
          err(
            'G-8',
            `重复边声明：${gs.decl.endpoints[i]} -> ${gs.decl.endpoints[i + 1]}${gs.decl.guardPattern ? ' on ' + patternDisplay(gs.decl.guardPattern) : ''}（拓扑统计将翻倍污染；同向多守卫请用不同 Guard 变体）`,
            gs.decl.span,
            file,
          ),
        );
      } else {
        edgeKeys.set(key, gs.decl.span);
      }
    }
  }
  // graph 体内的 match/赋值等检查（含 AgentLoop 内 _ 检查）
  // v0.2.51：graph 参数进入作用域（param 标记豁免 S-7，E-2 可见）
  // v0.2.63：参数可变性传入作用域表（GraphParam.mut）—— 此前恒 mut:true，
  // 对非 mut 参数赋值漏报 S-4（dhv(Rust) 端同源码正确拦截，双端分歧）。
  const gscope: Scope = { vars: new Map(), used: new Set() };
  for (const p of g.params) declareParam(gscope, p.name, p.mut, stdTyOf(p.ty) ?? undefined, p.ty);
  // v0.2.73 S-21 / E-5：graph 体的返回注解与循环深度边界（与 fn 体同权）
  const savedRet = curRet;
  const savedDepth = loopDepth;
  const savedLabels = loopLabels;
  curRet = g.ret;
  loopDepth = 0;
  loopLabels = [];
  for (const gs of g.body) {
    // v0.2.73：node x: T = init 与 let 同权（interp 把 node 当普通局部绑定）——
    // 此前 init 表达式完全不入检查（S-14 / S-19 / E-2 / S-21 全部绕过），
    // 节点名也不入作用域（对非 mut 节点赋值漏报 S-4；dhv(Rust) 同源码报 S4）
    if (gs.t === 'node') {
      if (gs.decl.init) {
        checkExpr(gs.decl.init, gscope, enums, diags, file, true);
        checkConform(gs.decl.init, gs.decl.ty, `节点 "${gs.decl.name}"`, gscope, diags, file);
      }
      declareParam(gscope, gs.decl.name, gs.decl.mut, stdTyOf(gs.decl.ty) ?? undefined, gs.decl.ty);
    }
    if (gs.t === 'edge' && gs.decl.guardPattern) {
      checkPatternShape(gs.decl.guardPattern, diags, file, gs.decl.span);
    }
    if (gs.t === 'stmt') {
      // let 声明由 checkStmt 内部完成（此处不再重复 declare —— 否则 S-8 误报）
      checkStmt(gs.stmt, gscope, enums, diags, file, true);
    }
    if (gs.t === 'item') checkItem(gs.item, enums, diags, file);
  }
  // v0.2.73 S-21：graph 尾表达式（最后一条 graph 语句为无分号表达式 → interp
  // 以其为 graph 返回值，见 interp callGraph 的 lastIsTail）
  const lastGs = g.body[g.body.length - 1];
  if (lastGs?.t === 'stmt') checkTail([lastGs.stmt], gscope, enums, diags, file);
  curRet = savedRet;
  loopDepth = savedDepth;
  loopLabels = savedLabels;
}

// ---- 语句/表达式检查（S2/S4/S6/S7/S8 + N1 + E2 + S19）----
/** 作用域里的一个绑定。stdTy：String/Vec/HashMap/Option/Result 静态可知的绑定（S-19 方法面校验用）；
 *  stdTyAnnot：来自注解（重赋值不清洗）还是推断（随 RHS 更新）；shape/annTy：v0.2.73 S-21 静态形与注解来源 */
interface VarInfo {
  mut: boolean;
  span: A.Span;
  param?: boolean;
  litTy?: LitTy;
  litVal?: bigint;
  dom?: string;
  stdTy?: StdTy;
  stdTyAnnot?: boolean;
  shape?: Shape | null;
  annTy?: A.HType;
}
interface Scope {
  vars: Map<string, VarInfo>;
  parent?: Scope;
  used: Set<string>;
}

/** S-19：内建值类型的静态判别集（运行期 builtinMethodFor 的镜像口径） */
type StdTy = 'String' | 'Vec' | 'HashMap' | 'Option' | 'Result';

const STD_TY_NAMES = new Set(['String', 'Vec', 'HashMap', 'Option', 'Result']);

/** 解包 ref/paren，取路径首段；命中内建值类型名则返回（Vec<T> 看首段）。 */
function stdTyOf(ty: A.HType | undefined): StdTy | null {
  let t = ty;
  for (let i = 0; i < 8 && t; i++) {
    if (t.kind === 'ref' || t.kind === 'paren') {
      t = t.inner;
      continue;
    }
    if (t.kind === 'path' && t.segs.length >= 1) {
      const head = t.segs[0]!;
      return STD_TY_NAMES.has(head) ? (head as StdTy) : null;
    }
    return null;
  }
  return null;
}

/**
 * v0.2.67 S-19（#13）：std 方法的静态返回类型表 —— 方法链接收者类型追踪用。
 * 只登记「返回内建值类型」的方法（与 builtins.ts 逐个对照）；返回数值/bool/
 * 负载类型（unwrap 的 T、fold 的累加值等）一律不登记 → 链式追踪终止（保守，
 * 假阴性可接受、假阳性不可接受）。turbofish 泛型实参可改写返回类型：
 * collect::<String>() → String（默认 Vec）、parse::<T>() 恒 Result。
 */
export const STD_METHOD_RET: Record<string, Partial<Record<StdTy, StdTy | 'infer'>>> = {
  // String 方法面（builtins.ts STRING_METHODS）
  as_str: { String: 'String' },
  clone: { String: 'String', Vec: 'Vec', HashMap: 'HashMap', Option: 'Option', Result: 'Result' },
  to_string: { String: 'String' },
  trim: { String: 'String' },
  trim_start: { String: 'String' },
  trim_end: { String: 'String' },
  to_lowercase: { String: 'String' },
  to_uppercase: { String: 'String' },
  repeat: { String: 'String' },
  replace: { String: 'String' },
  char_at: { String: 'String' },
  take: { String: 'String', Vec: 'Vec' },
  remove: { String: 'String', HashMap: 'Option' },
  join: { String: 'String', Vec: 'String' },
  split: { String: 'Vec' },
  split_whitespace: { String: 'Vec' },
  lines: { String: 'Vec' },
  chars: { String: 'Vec' },
  strip_prefix: { String: 'Option' },
  strip_suffix: { String: 'Option' },
  find: { String: 'Option', Vec: 'Option' },
  split_once: { String: 'Option' },
  rsplit_once: { String: 'Option' },
  parse: { String: 'Result' },
  // Vec 方法面（VEC_METHODS）
  iter: { Vec: 'Vec', HashMap: 'Vec' },
  iter_mut: { Vec: 'Vec' },
  into_iter: { Vec: 'Vec' },
  to_vec: { Vec: 'Vec' },
  next: { Vec: 'Option' },
  map: { Vec: 'Vec', Option: 'Option', Result: 'Result' },
  filter: { Vec: 'Vec', Option: 'Option' },
  enumerate: { Vec: 'Vec' },
  skip: { Vec: 'Vec' },
  rev: { Vec: 'Vec' },
  chain: { Vec: 'Vec' },
  zip: { Vec: 'Vec' },
  flat_map: { Vec: 'Vec' },
  flatten: { Vec: 'Vec' },
  filter_map: { Vec: 'Vec' },
  step_by: { Vec: 'Vec' },
  chunks: { Vec: 'Vec' },
  collect: { Vec: 'infer' },
  pop: { Vec: 'Option' },
  first: { Vec: 'Option' },
  last: { Vec: 'Option' },
  get: { Vec: 'Option', HashMap: 'Option' },
  min: { Vec: 'Option' },
  max: { Vec: 'Option' },
  position: { Vec: 'Option' },
  // HashMap 方法面（MAP_METHODS）
  keys: { HashMap: 'Vec' },
  values: { HashMap: 'Vec' },
  // Option / Result 方法面
  and: { Option: 'Option' },
  or: { Option: 'Option' },
  cloned: { Option: 'Option' },
  ok_or: { Option: 'Result' },
  ok: { Result: 'Option' },
  err: { Result: 'Option' },
  map_err: { Result: 'Result' },
  or_else: { Result: 'Result' },
};

/** collect 的 turbofish 改写：generics[0]=String → String，其余 → Vec */
function turbofishOf(e: A.Expr & { kind: 'method' }): string | null {
  const g = e.generics?.[0];
  if (!g || g.kind !== 'path' || g.segs.length !== 1) return null;
  return g.segs[0]!;
}

/**
 * v0.2.67 S-19（#13）：表达式静态内建值类型（可判则判，不可判 → null 保守放行）。
 * 覆盖：字面量（str/char→String，数组/arrayrep→Vec）/ 单段路径（绑定 stdTy）/
 * 构造器（Some/Ok/Err/String::from/Vec::new/HashMap::new…）/ vec!·format! 宏 /
 * 方法链（STD_METHOD_RET）/ 切片与下标 / 显式 cast / str+str 拼接。
 */
function stdTyOfExpr(e: A.Expr | undefined, scope: Scope): StdTy | null {
  if (!e) return null;
  switch (e.kind) {
    case 'lit':
      return e.lit.t === 'str' || e.lit.t === 'char' ? 'String' : null;
    case 'array':
    case 'arrayrep':
      return 'Vec';
    case 'path': {
      if (e.segs.length !== 1) return null;
      return lookupVarInfo(scope, e.segs[0]!)?.stdTy ?? null;
    }
    case 'method': {
      const recvTy = stdTyOfExpr(e.recv, scope);
      if (!recvTy) return null;
      const ret = STD_METHOD_RET[e.name]?.[recvTy];
      if (ret === undefined) return null;
      if (ret === 'infer') {
        // collect：turbofish::<String> 生成端与运行期都归一为 String（其余 → Vec）
        if (e.name === 'collect') return turbofishOf(e) === 'String' ? 'String' : 'Vec';
        return null;
      }
      return ret;
    }
    case 'call': {
      if (e.callee.kind !== 'path') return null;
      const segs = e.callee.segs;
      if (segs.length === 1) {
        if (segs[0] === 'Some') return 'Option';
        if (segs[0] === 'Ok' || segs[0] === 'Err') return 'Result';
        return null;
      }
      if (segs.length === 2) {
        const [a, b] = segs as [string, string];
        if (a === 'Option' && b === 'Some') return 'Option';
        if (a === 'Result' && (b === 'Ok' || b === 'Err')) return 'Result';
        if (a === 'String' && (b === 'from' || b === 'new' || b === 'with_capacity'))
          return 'String';
        if (a === 'Vec' && (b === 'new' || b === 'with_capacity')) return 'Vec';
        if (a === 'HashMap' && (b === 'new' || b === 'with_capacity')) return 'HashMap';
      }
      return null;
    }
    case 'macro': {
      const head = e.path[e.path.length - 1]!;
      if (head === 'vec') return 'Vec';
      if (head === 'format') return 'String';
      return null;
    }
    case 'slice': {
      const recvTy = stdTyOfExpr(e.recv, scope);
      if (recvTy === 'String') return 'String';
      if (recvTy === 'Vec') return 'Vec';
      return null;
    }
    case 'index': {
      // String 下标 → 单字符 String；Vec 下标 → 元素类型不可判
      return stdTyOfExpr(e.recv, scope) === 'String' ? 'String' : null;
    }
    case 'cast':
      return stdTyOf(e.ty);
    case 'binary': {
      // str + str 拼接 → String（其余二元结果不可判）
      if (e.op === '+') {
        const l = stdTyOfExpr(e.lhs, scope);
        const r = stdTyOfExpr(e.rhs, scope);
        return l === 'String' && r === 'String' ? 'String' : null;
      }
      return null;
    }
    default:
      return null;
  }
}

/**
 * S-19 判定：内建值类型上的方法是否在运行期方法面（与 builtinMethodFor 同表）。
 * v0.2.67（#13）：字面量接收者带长度 —— 运行期 char 回退面按 UTF-16 长度 ≤1
 * 判定（builtinMethodFor 同款），多字符字面量直呼 char 方法（"ab".is_alphabetic()）
 * check 即拦；绑定/链式接收者不可知长度 → STRING ∪ CHAR 保守并集（零假阳性）。
 */
function stdMethodOnSurface(ty: StdTy, name: string, recv?: A.Expr): boolean {
  switch (ty) {
    case 'String': {
      if (recv?.kind === 'lit' && recv.lit.t === 'str' && String(recv.lit.v).length > 1) {
        return name in STRING_METHODS;
      }
      return name in STRING_METHODS || name in CHAR_METHODS;
    }
    case 'Vec':
      return name in VEC_METHODS;
    case 'HashMap':
      return name in MAP_METHODS;
    case 'Option':
      return name in OPTION_METHODS;
    case 'Result':
      return name in RESULT_METHODS;
  }
}

/**
 * v0.2.67 S-19（#13）：用户 impl 豁免 —— 仅 Option/Result（运行期枚举值经
 * impls 注册表派发；实测 impl Option 的方法 run 可用）。String/Vec/HashMap
 * 是原始值（无 __struct/__enum 标记），impl 永不派发 → 不豁免。
 */
function implProvides(ty: StdTy, name: string): boolean {
  if (ty !== 'Option' && ty !== 'Result') return false;
  return implMethods.get(ty)?.has(name) ?? false;
}

/** 沿作用域链查找绑定（返回变量信息，含 stdTy）。 */
function lookupVarInfo(scope: Scope, name: string): VarInfo | undefined {
  let s: Scope | undefined = scope;
  while (s) {
    const v = s.vars.get(name);
    if (v) return v;
    s = s.parent;
  }
  return undefined;
}

function checkBody(
  stmts: A.Stmt[],
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
  inAgentLoop?: boolean,
  paramBindings?: Array<{ name: string; mut: boolean; stdTy?: StdTy; ty?: A.HType }>,
  retTy?: A.HType,
): void {
  const scope: Scope = { vars: new Map(), used: new Set() };
  if (paramBindings)
    for (const b of paramBindings) declareParam(scope, b.name, b.mut, b.stdTy, b.ty);
  // v0.2.73 S-21 / E-5：函数体是返回类型与循环深度的边界（嵌套 fn 体不继承外层）
  const savedRet = curRet;
  const savedDepth = loopDepth;
  const savedLabels = loopLabels;
  curRet = retTy;
  loopDepth = 0;
  loopLabels = [];
  checkStmts(stmts, scope, enums, diags, file, inAgentLoop ?? false);
  checkTail(stmts, scope, enums, diags, file);
  curRet = savedRet;
  loopDepth = savedDepth;
  loopLabels = savedLabels;
}

/**
 * 声明参数绑定：参与 S-4/E-2 作用域解析，但豁免 S-7（未使用参数是合法风格）。
 * v0.2.63：mut 按声明处传入（参数默认不可变，显式 `mut` 才可变，与 dhv(Rust)
 * 及 BNF 语义一致）—— 此前恒 mut:true，非 mut 参数被赋值时 S-4 漏报。
 * v0.2.73 S-21：注解（ty）记入 annTy / shape —— 形参作接收者、作赋值目标、
 * 作初始化器中转时的类型事实。
 */
function declareParam(scope: Scope, name: string, mut: boolean, stdTy?: StdTy, ty?: A.HType): void {
  if (name === '_' || name.startsWith('_')) return;
  if (scope.vars.has(name)) return;
  const shape = ty ? shapeOfTy(ty) : null;
  scope.vars.set(name, {
    mut,
    span: { line: 0, col: 0, file: '' },
    param: true,
    stdTy,
    stdTyAnnot: stdTy ? true : undefined,
    shape,
    annTy: ty,
  });
}

/**
 * v0.2.63：FnParam → 参数绑定（name + mut）。
 * - self 参数：mut 由 self kind 映射（mutvalue/refmut 可变，value/ref 不可变）；
 * - 普通参数：以 FnParam.mut 为准（parser 已把声明处 `mut x` 记入顶层字段）；
 * - 解构模式：patternNames 展开的全部名字共用参数级 mut（stdTy 仅限单绑定
 *   参数 —— 解构各名字类型不同，批量复制注解会误标）；
 * - v0.2.67 S-19（#13）：注解为内建值类型的参数记入 stdTy（fn 参数是
 *   方法调用接收者的最大聚集面，仅 let 口径会漏掉 fn f(s: String) { s.as_bytes() }）。
 * - v0.2.73 S-21：单绑定参数的注解原样记入 ty。
 */
function fnParamBindings(
  params: A.FnParam[],
): Array<{ name: string; mut: boolean; stdTy?: StdTy; ty?: A.HType }> {
  return params.flatMap((p) => {
    const names = patternNames(p.pat);
    const mut = p.self ? p.self === 'mutvalue' || p.self === 'refmut' : (p.mut ?? false);
    const single = p.pat.kind === 'binding';
    const stdTy = single ? (stdTyOf(p.ty) ?? undefined) : undefined;
    const ty = single ? p.ty : undefined;
    return names.map((name) => ({ name, mut, stdTy, ty }));
  });
}

function checkStmts(
  stmts: A.Stmt[],
  scope: Scope,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
  inAgentLoop: boolean,
): void {
  for (const st of stmts) checkStmt(st, scope, enums, diags, file, inAgentLoop);
  // S-7：未使用绑定（本层声明且本层及子层未用；参数豁免 —— 未使用参数是合法风格）
  if (process.env.HSL_CHECK_DEBUG)
    console.error('[S7-loop] vars:', [...scope.vars.keys()], 'used:', [...scope.used]);
  for (const [name, info] of scope.vars) {
    if (name.startsWith('_')) continue;
    if (info.param) continue;
    if (!isUsed(name, scope)) {
      diags.push(err('S-7', `绑定 "${name}" 声明后未使用（_ 前缀可豁免）`, info.span, file));
    }
  }
}

function isUsed(name: string, scope: Scope): boolean {
  if (scope.used.has(name)) return true;
  return scope.parent ? isUsed(name, scope.parent) : false;
}

function declareVar(
  scope: Scope,
  name: string,
  mut: boolean,
  diags: Diag[],
  span: A.Span,
  file: string,
): void {
  if (name === '_') return; // 通配可重复绑定
  if (name.startsWith('_') && scope.vars.has(name)) return; // _ 前缀重复绑定豁免（Rust 语义）
  if (scope.vars.has(name)) {
    diags.push(err('S-8', `同作用域遮蔽："${name}" 已声明（S8）`, span, file));
    return;
  }
  scope.vars.set(name, { mut, span });
}

function markUsed(scope: Scope, name: string): void {
  // 沿祖先链向上标记：子作用域中的使用必须让声明作用域的 S-7 检查可见
  let s: Scope | undefined = scope;
  while (s) {
    s.used.add(name);
    s = s.parent;
  }
}

function checkStmt(
  st: A.Stmt,
  scope: Scope,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
  inAgentLoop: boolean,
): void {
  switch (st.kind) {
    case 'let': {
      for (const n of patternNames(st.pat)) declareVar(scope, n, st.mut, diags, st.span, file);
      if (st.init) checkExpr(st.init, scope, enums, diags, file, inAgentLoop);
      // v0.2.58 S-19 → v0.2.67（#13）升级：内建值类型（String/Vec/HashMap/
      // Option/Result）绑定记入作用域 —— 注解优先（契约语义，重赋值不清洗）；
      // 无注解则按初始化器推断（字面量/构造器/方法链，stdTyOfExpr）。推断口径
      // 覆盖 issue #13 的无注解复现（`let s = "hello"; s.substring(1, 2)`）；
      // 追踪不到类型（native 块/函数调用等动态值）→ 不记，保守放行。
      if (st.pat.kind === 'binding') {
        const annot = stdTyOf(st.ty);
        const cur = scope.vars.get(st.pat.name);
        if (cur) {
          if (annot) {
            cur.stdTy = annot;
            cur.stdTyAnnot = true;
          } else if (st.init) {
            const inferred = stdTyOfExpr(st.init, scope);
            if (inferred) {
              cur.stdTy = inferred;
              cur.stdTyAnnot = false;
            }
          }
        }
      }
      // v0.2.53 S-14（v2）：let 声明的静态字面量类型记入作用域 ——
      // 后续 path 引用可判（`let s = "abc"; s * 3` 的 lhs 是 path 不是 lit，
      // 纯 lit 口径拦不住变量中转 —— h01 样本实录）。
      if (st.init && st.pat.kind === 'binding') {
        const t = litTypeOf(st.init, scope);
        if (t !== null) {
          const cur = scope.vars.get(st.pat.name);
          if (cur) {
            cur.litTy = t;
            // v0.2.54 S-15：整型字面量值 + 域（注解/后缀）一并入作用域 ——
            // 后续 a + 1 / a + a 的静态折叠检查与域传播都依赖这两项事实。
            if (t === 'int') {
              const v = intValOf(st.init, scope);
              if (v !== null) cur.litVal = v;
              const d =
                st.ty &&
                st.ty.kind === 'path' &&
                st.ty.segs.length === 1 &&
                INT_LIMITS[st.ty.segs[0]!]
                  ? st.ty.segs[0]!
                  : intDomainOf(st.init, scope);
              if (d) cur.dom = d;
            }
          }
        }
      }
      // v0.2.53 S-13：整型注解的字面量域校验。
      // rustc 真机对拍实证：`let x: i8 = 300` 在 check 双端放行、interp 打印 300、
      // emit rust 后 rustc 报 literal out of range —— 跨后端语义漂移（python/js
      // 放行）。静态拦截：注解为 12 种整型之一且 init 为（可带负号的）整数字面量
      // 时，值必须落在注解类型域内。非字面量/运行期动态值不判（BigInt 任意精度
      // 为既定设计，见 guide 已知限制 #48）；显式转换请用 as（S-1 零隐式转换）。
      if (st.ty && st.init) checkIntLiteralRange(st.ty, st.init, diags, file);
      // v0.2.73 S-21：注解与初始化器的静态形符合性（`let n: i64 = "text"` 此前双端放行）
      if (st.ty && st.init && st.pat.kind === 'binding') {
        checkConform(st.init, st.ty, `绑定 "${st.pat.name}"`, scope, diags, file);
      }
      // v0.2.73 S-21：绑定的静态形事实 —— 注解优先（契约，重赋值不清洗）；
      // 无注解 / 注解不可判时取初始化器的形（后续作初始化器中转 / 字段接收者）
      if (st.pat.kind === 'binding') {
        const cur = scope.vars.get(st.pat.name);
        if (cur) {
          cur.annTy = st.ty;
          const fromTy = st.ty ? shapeOfTy(st.ty) : null;
          cur.shape = fromTy ?? (st.init ? shapeOfExpr(st.init, scope) : null);
        }
      }
      // v0.2.73：模式位 E-3 / E-4 / S-20（未知变体、元数不符、未知字段）
      checkPatternShape(st.pat, diags, file, st.span);
      if (st.init && st.pat.kind === 'tuple' && !st.pat.rest) {
        const n = tupleArityOf(st.init, scope);
        if (n !== null && n !== st.pat.items.length) {
          diags.push(
            err(
              'E-4',
              `元组模式有 ${st.pat.items.length} 个元素，但右侧是 ${n} 元元组`,
              st.span,
              file,
            ),
          );
        }
      }
      // v0.2.54 S-15（let 层）：注解域 + 可折叠算术 init → 结果域检查。
      // S-13 只判纯字面量；这里下沉到折叠算术（250 + 250 对 u8）——
      // 操作数无域时 binary 层查不到，注解域在 let 处才可见。
      if (
        st.ty &&
        st.init &&
        st.init.kind === 'binary' &&
        st.ty.kind === 'path' &&
        st.ty.segs.length === 1
      ) {
        const limits = INT_LIMITS[st.ty.segs[0]!];
        if (limits && ARITH_OPS.has(st.init.op)) {
          const v = intValOf(st.init, scope);
          if (v !== null && (v < limits[0] || v > limits[1])) {
            diags.push(
              err(
                'S-15',
                `注解域算术溢出：折叠结果 ${v} 超出 ${st.ty.segs[0]} 域 [${limits[0]}, ${limits[1]}]（interp BigInt 静默越域，rust 后端环绕/panic —— 跨后端漂移；显式扩域请用 as）`,
                st.init.span,
                file,
              ),
            );
          }
        }
      }
      // v0.2.56 S-18（#L-22）：native 值模型断层预警 ——
      // let 注解提及结构体/枚举族 + init 是 native 块 + 体无 $host.make
      // → 运行期必得 foreign 值（字段直通可用，clone/方法/模式派发失效）。
      // 口径：仅判「注解 + 初始化器」同现场（静态可判定、零误报面窄）；
      // fn 返回值经变量中转的场景不判（S-14 v3 的追踪不覆盖运行期值标记）。
      if (st.ty && st.init && st.init.kind === 'native') {
        checkNativeValueModel(st.ty, st.init.body, st.span, enums, diags, file);
      }
      if (st.elseBlock) {
        const elseScope: Scope = { vars: new Map(), used: new Set(), parent: scope };
        checkStmts(st.elseBlock, elseScope, enums, diags, file, inAgentLoop);
      }
      break;
    }
    case 'expr':
      checkExpr(st.expr, scope, enums, diags, file, inAgentLoop);
      break;
    case 'item': {
      const item = st.item;
      if (item.kind === 'fn' && item.fn.body)
        checkBody(item.fn.body, enums, diags, file, inAgentLoop);
      break;
    }
    default:
      break;
  }
}

type Scope2 = Scope;
void ({} as Scope2);

// ---- v0.2.56 S-18（#L-22）：native 值模型断层预警 ----

/** 类型提及结构体/枚举族名（穿泛型实参/引用/元组；返回首个命中名） */
function typeMentionsStructOrEnum(ty: A.HType, enums: Map<string, string[]>): string | null {
  switch (ty.kind) {
    case 'path': {
      const head = ty.segs[0]!;
      if (knownStructs.has(head) || enums.has(head) || enumAlias.has(head)) return head;
      for (const a of ty.args ?? []) {
        const hit = typeMentionsStructOrEnum(a, enums);
        if (hit) return hit;
      }
      return null;
    }
    case 'ref':
    case 'paren':
      return typeMentionsStructOrEnum(ty.inner, enums);
    case 'tuple':
    case 'array':
    case 'slice': {
      const items = ty.kind === 'tuple' ? ty.items : [ty.kind === 'array' ? ty.elem : ty.elem];
      for (const it of items) {
        const hit = typeMentionsStructOrEnum(it, enums);
        if (hit) return hit;
      }
      return null;
    }
    case 'fnptr': {
      for (const p of ty.params) {
        const hit = typeMentionsStructOrEnum(p, enums);
        if (hit) return hit;
      }
      if (ty.ret) return typeMentionsStructOrEnum(ty.ret, enums);
      return null;
    }
    default:
      return null;
  }
}

/** S-18 判定：注解类型提及 struct/enum 族 + native 体无 $host.make → 警告 */
function checkNativeValueModel(
  ty: A.HType,
  nativeBody: string,
  span: A.Span,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
): void {
  if (nativeBody.includes('$host.make')) return; // 官方构造通道已使用
  const hit = typeMentionsStructOrEnum(ty, enums);
  if (!hit) return;
  diags.push(
    warn(
      'S-18',
      `native 块产物进入含结构体/枚举族 "${hit}" 的注解绑定，但 native 返回的 plain object 不带运行时 __struct/__enum 标记（foreign 值：字段直通可用，.clone()/方法/模式派发失效，#L-22）。修复取向：native 体内用 $host.make("${hit}", {...}) 构造带标记的合法值，或收窄为 I/O 拍平协议（字符串进、HSL 侧重建）`,
      span,
      file,
    ),
  );
}

// ---- v0.2.53 S-13：整型域字面量校验 ----
const INT_LIMITS: Record<string, [bigint, bigint]> = {
  i8: [-128n, 127n],
  i16: [-32768n, 32767n],
  i32: [-2147483648n, 2147483647n],
  i64: [-9223372036854775808n, 9223372036854775807n],
  i128: [-(2n ** 127n), 2n ** 127n - 1n],
  isize: [-9223372036854775808n, 9223372036854775807n],
  u8: [0n, 255n],
  u16: [0n, 65535n],
  u32: [0n, 4294967295n],
  u64: [0n, 18446744073709551615n],
  u128: [0n, 2n ** 128n - 1n],
  usize: [0n, 18446744073709551615n],
};

function checkIntLiteralRange(ty: A.HType, init: A.Expr, diags: Diag[], file: string): void {
  if (ty.kind !== 'path' || ty.segs.length !== 1) return;
  const limits = INT_LIMITS[ty.segs[0]!];
  if (!limits) return;
  // 展开一元负号（u* 域外的负值同样在此拦截）
  let expr: A.Expr = init;
  let neg = false;
  if (expr.kind === 'unary' && expr.op === '-') {
    neg = true;
    expr = expr.operand;
  }
  if (expr.kind !== 'lit' || expr.lit.t !== 'int') return;
  let v = BigInt(expr.lit.v);
  if (neg) v = -v;
  if (v < limits[0] || v > limits[1]) {
    diags.push(
      err(
        'S-13',
        `整数字面量 ${v} 超出 ${ty.segs[0]} 域 [${limits[0]}, ${limits[1]}]（rustc 后端将拒绝编译，python/js 后端静默放行 —— 跨后端漂移；显式截断请用 as）`,
        init.span,
        file,
      ),
    );
  }
}

// ==========================================================================
// v0.2.73 S-21 / E-3 / E-4：静态「形」（shape）—— 类型注解符合性的字面量级判定
// ----------------------------------------------------------------------------
// 「形」是表达式的结构类别（标量 5 类 / 容器 4 类 / 元组 / 结构体·枚举字面量 /
// 闭包 / 单元），可判则判、不可判 → null 保守放行（与 S-14 的 litTypeOf 同哲学：
// 零假阳性优先，动态值留运行期）。比 litTypeOf 多出三类事实：
//   · 容器与复合（Vec / HashMap / Option / Result / 元组 / 用户结构体·枚举）
//   · 沿作用域传播（注解优先；无注解取初始化器的形）—— `let s = "a"; let n: i64 = s`
//   · 顶层函数的返回注解 / 顶层常量 / std 方法面的确定返回形
// 完整类型推导（泛型例化、trait 求解、任意方法返回类型）不在本层。
// 编码：'int' | 'float' | 'bool' | 'str' | 'char' | 'vec' | 'map' | 'set' |
//   'option' | 'result' | 'closure' | 'unit'
//   | `vec:${n}`（n 元数组字面量）| `tuple:${n}:[形,…]` | `struct:${Name}` |
//   `enum:${Name}` | `arr:${N | '*'}`（定长/变长数组类型）
// ==========================================================================
type Shape = string;

const INT_TYS = new Set(Object.keys(INT_LIMITS));
const FLOAT_TYS = new Set(['f32', 'f64']);

/** 注解类型 → 形（不可判 / 未注册类型名 → null） */
function shapeOfTy(ty: A.HType | undefined): Shape | null {
  if (!ty) return null;
  switch (ty.kind) {
    case 'ref':
    case 'paren':
      return shapeOfTy(ty.inner);
    case 'path': {
      if (ty.segs.length !== 1) return null;
      const head = ty.segs[0]!;
      if (INT_TYS.has(head)) return 'int';
      if (FLOAT_TYS.has(head)) return 'float';
      if (head === 'bool') return 'bool';
      if (head === 'String' || head === 'str') return 'str';
      if (head === 'char') return 'char';
      if (head === 'Vec') return 'vec';
      if (head === 'HashMap' || head === 'BTreeMap') return 'map';
      if (head === 'HashSet' || head === 'BTreeSet') return 'set';
      if (head === 'Option') return 'option';
      if (head === 'Result') return 'result';
      if (knownStructs.has(head)) return `struct:${head}`;
      const orig = enumAlias.get(head) ?? head;
      if (knownEnums.has(orig)) return `enum:${orig}`;
      return null;
    }
    case 'tuple':
      return `tuple:${ty.items.length}:[${ty.items.map((it) => shapeOfTy(it) ?? '*').join(',')}]`;
    case 'array':
      return ty.len && ty.len.kind === 'lit' && ty.len.lit.t === 'int'
        ? `arr:${String(ty.len.lit.v)}`
        : 'arr:*';
    case 'slice':
      return 'vec';
    default:
      return null;
  }
}

/**
 * std 方法面的确定返回形（builtins.ts 的静态镜像；不在表内 → null）。
 *
 * 接收者形必须可判且属于 std 族才判（零误报优先）：
 *   - 接收者形不可判（native 产物 / 无注解闭包参数 / 迭代器中间值 / 无返回注解的调用）
 *     → null。主机对象的同名方法返回什么不由内建表决定。
 *   - 接收者是用户类型（struct / enum / 元组 / 闭包）→ null。`fn get(self) -> i64`
 *     这样的用户方法与 `Vec::get` 同名不是巧合而是常态（v0.2.73 回归锁定：`P::new(5).get()`
 *     曾被按 `get → option` 误报 S-21）。
 *   - 方法名限定到确实拥有它的 std 族：`get` 只在 vec / map，`pop` / `first` / `last`
 *     只在 vec，`parse` / `split*` 只在 str ……
 */
type StdFamily = 'num' | 'bool' | 'str' | 'vec' | 'map' | 'set' | 'opt' | 'res';
function stdFamily(recv: Shape | null): StdFamily | null {
  if (recv === null) return null;
  if (recv === 'int' || recv === 'float') return 'num';
  if (recv === 'bool') return 'bool';
  if (recv === 'str' || recv === 'char') return 'str';
  if (recv === 'vec' || recv.startsWith('vec:') || recv.startsWith('arr:')) return 'vec';
  if (recv === 'map') return 'map';
  if (recv === 'set') return 'set';
  if (recv === 'option') return 'opt';
  if (recv === 'result') return 'res';
  return null;
}
const SEQ: StdFamily[] = ['str', 'vec', 'map', 'set'];
const ANY_STD: StdFamily[] = ['num', 'bool', 'str', 'vec', 'map', 'set', 'opt', 'res'];
/** [方法名, 拥有该方法的接收者族, 返回形]（'recv' = 与接收者同形） */
const METHOD_SHAPE: Array<[string, StdFamily[], Shape]> = [
  ['is_empty', SEQ, 'bool'],
  ['is_some', ['opt'], 'bool'],
  ['is_none', ['opt'], 'bool'],
  ['is_ok', ['res'], 'bool'],
  ['is_err', ['res'], 'bool'],
  ['contains', SEQ, 'bool'],
  ['starts_with', ['str'], 'bool'],
  ['ends_with', ['str'], 'bool'],
  ['len', SEQ, 'int'],
  ['char_count', ['str'], 'int'],
  ['capacity', ['vec'], 'int'],
  ['to_string', ANY_STD, 'str'],
  ['as_str', ['str'], 'str'],
  ['parse', ['str'], 'result'],
  ['split', ['str'], 'vec'],
  ['split_whitespace', ['str'], 'vec'],
  ['lines', ['str'], 'vec'],
  ['chars', ['str'], 'vec'],
  ['keys', ['map'], 'vec'],
  ['values', ['map'], 'vec'],
  ['to_vec', ['vec'], 'vec'],
  ['strip_prefix', ['str'], 'option'],
  ['strip_suffix', ['str'], 'option'],
  ['find', ['str'], 'option'],
  ['split_once', ['str'], 'option'],
  ['rsplit_once', ['str'], 'option'],
  ['pop', ['vec'], 'option'],
  ['first', ['vec'], 'option'],
  ['last', ['vec'], 'option'],
  ['get', ['vec', 'map'], 'option'],
  ['ok', ['res'], 'option'],
  ['err', ['res'], 'option'],
  ['clone', ANY_STD, 'recv'],
];
function methodShape(name: string, recv: Shape | null): Shape | null {
  const fam = stdFamily(recv);
  if (fam === null) return null;
  // is_* 谓词族（is_ascii_digit / is_alphabetic / is_numeric …）：std 族接收者上一律 bool
  if (name.startsWith('is_')) return 'bool';
  const row = METHOD_SHAPE.find(([n]) => n === name);
  if (!row || !row[1].includes(fam)) return null;
  return row[2] === 'recv' ? recv : row[2];
}

/** 表达式 → 形（不可判 → null） */
function shapeOfExpr(e: A.Expr | undefined, scope?: Scope): Shape | null {
  if (!e) return null;
  switch (e.kind) {
    case 'lit':
      return e.lit.t;
    case 'unit':
      return 'unit';
    case 'unary':
      if (e.op === '!') return 'bool';
      if (e.op === '-' || e.op === '+' || e.op === '&' || e.op === '&mut')
        return shapeOfExpr(e.operand, scope);
      return null;
    case 'array':
      return `vec:${e.items.length}`;
    case 'arrayrep':
      return 'vec';
    case 'tuple':
      return `tuple:${e.items.length}:[${e.items.map((it) => shapeOfExpr(it, scope) ?? '*').join(',')}]`;
    case 'struct': {
      if (e.segs.length === 1 && knownStructs.has(e.segs[0]!)) return `struct:${e.segs[0]}`;
      if (e.segs.length === 2) {
        const orig = enumAlias.get(e.segs[0]!) ?? e.segs[0]!;
        if (knownEnums.has(orig)) return `enum:${orig}`;
      }
      return null;
    }
    case 'path': {
      if (e.segs.length === 1) {
        const n = e.segs[0]!;
        if (n === 'None') return 'option';
        if (n === 'Ok' || n === 'Err' || n === 'Some') return null;
        const info = scope ? lookupVarInfo(scope, n) : undefined;
        if (info) return info.shape ?? null;
        const c = constShapes.get(n);
        return c === undefined ? null : c;
      }
      if (e.segs.length === 2) {
        const orig = enumAlias.get(e.segs[0]!) ?? e.segs[0]!;
        if (knownEnums.has(orig)) return `enum:${orig}`;
      }
      return null;
    }
    case 'call': {
      if (e.callee.kind !== 'path') return null;
      const segs = e.callee.segs;
      if (segs.length === 1) {
        const n = segs[0]!;
        if (n === 'Some') return 'option';
        if (n === 'Ok' || n === 'Err') return 'result';
        if (n === 'None') return null;
        const sig = fnSigs.get(n);
        if (sig && !(scope && lookupLocal(scope, n))) return shapeOfTy(sig.ret);
        return null;
      }
      if (segs.length === 2) {
        const [a, b] = segs as [string, string];
        if (a === 'Option' && (b === 'Some' || b === 'None')) return 'option';
        if (a === 'Result' && (b === 'Ok' || b === 'Err')) return 'result';
        if (a === 'Vec' && (b === 'new' || b === 'with_capacity' || b === 'from')) return 'vec';
        if (a === 'String' && (b === 'from' || b === 'new' || b === 'with_capacity')) return 'str';
        if (a === 'HashMap' && (b === 'new' || b === 'with_capacity' || b === 'from')) return 'map';
        if (a === 'HashSet' && (b === 'new' || b === 'with_capacity' || b === 'from')) return 'set';
        const orig = enumAlias.get(a) ?? a;
        if (knownEnums.has(orig)) return `enum:${orig}`;
      }
      return null;
    }
    case 'method':
      return methodShape(e.name, shapeOfExpr(e.recv, scope));
    case 'cast':
      return shapeOfTy(e.ty);
    case 'binary': {
      const op = e.op;
      if (
        op === '==' ||
        op === '!=' ||
        op === '<' ||
        op === '>' ||
        op === '<=' ||
        op === '>=' ||
        op === '&&' ||
        op === '||'
      )
        return 'bool';
      const l = shapeOfExpr(e.lhs, scope);
      const r = shapeOfExpr(e.rhs, scope);
      const num = (s: Shape | null): boolean => s === 'int' || s === 'float';
      if (l === null || r === null || !num(l) || !num(r)) {
        // str + str 拼接 → str（其余非数值组合不判，S-14 另行拦截）
        return op === '+' && (l === 'str' || l === 'char') && (r === 'str' || r === 'char')
          ? 'str'
          : null;
      }
      if (op === '+' || op === '-' || op === '*' || op === '/' || op === '%') {
        if (l === 'int' && r === 'int') return 'int';
        return 'float';
      }
      return l === 'int' && r === 'int' ? 'int' : null; // 位运算 / 移位：仅整型
    }
    case 'macro': {
      const head = e.path[e.path.length - 1]!;
      if (head === 'format') return 'str';
      if (head === 'vec') return 'vec';
      return null;
    }
    case 'if':
    case 'iflet': {
      const t = shapeOfExpr(e.then, scope);
      if (!e.els || t === null) return null;
      const el = shapeOfExpr(e.els, scope);
      return t === el ? t : null;
    }
    case 'match': {
      let common: Shape | null | undefined;
      for (const arm of e.arms) {
        const s = shapeOfExpr(arm.body, scope);
        if (s === null) return null;
        if (common === undefined) common = s;
        else if (common !== s) return null;
      }
      return common ?? null;
    }
    case 'block': {
      // 块内 let 绑定的形在临时子作用域里登记（只看声明，不模拟赋值）
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      for (const st of e.stmts) {
        if (st.kind !== 'let' || st.pat.kind !== 'binding') continue;
        child.vars.set(st.pat.name, {
          mut: st.mut,
          span: st.span,
          shape: st.ty ? shapeOfTy(st.ty) : st.init ? shapeOfExpr(st.init, child) : null,
        });
      }
      const last = e.stmts[e.stmts.length - 1];
      if (last?.kind !== 'expr' || last.hasSemi === true) return null;
      const k = last.expr.kind;
      if (k === 'return' || k === 'break' || k === 'continue') return null;
      return shapeOfExpr(last.expr, child);
    }
    case 'closure':
      return 'closure';
    default:
      return null;
  }
}

/** 值形与注解形是否相容（ann 是 shapeOfTy 的非空结果） */
function shapeCompatible(value: Shape, ann: Shape): boolean {
  if (value === ann || value === 'unit' || ann === 'unit') return true;
  if (ann === 'int') return value === 'int';
  if (ann === 'float') return value === 'float';
  if (ann === 'bool') return value === 'bool';
  if (ann === 'str' || ann === 'char') return value === 'str' || value === 'char';
  if (ann === 'vec') return value === 'vec' || value.startsWith('vec:');
  if (ann.startsWith('arr:')) {
    if (value === 'vec') return true;
    return value.startsWith('vec:') && (ann === 'arr:*' || value === `vec:${ann.slice(4)}`);
  }
  if (ann === 'map' || ann === 'set' || ann === 'option' || ann === 'result' || ann === 'closure')
    return value === ann;
  if (ann.startsWith('struct:') || ann.startsWith('enum:')) return value === ann;
  if (ann.startsWith('tuple:')) {
    return value.startsWith('tuple:') && value.split('[')[0] === ann.split('[')[0];
  }
  return true;
}

function typeDisplay(ty: A.HType): string {
  switch (ty.kind) {
    case 'path':
      return (
        ty.segs.join('::') +
        (ty.args && ty.args.length ? `<${ty.args.map(typeDisplay).join(', ')}>` : '')
      );
    case 'ref':
      return `${ty.mut ? '&mut ' : '&'}${typeDisplay(ty.inner)}`;
    case 'paren':
      return `(${typeDisplay(ty.inner)})`;
    case 'tuple':
      return `(${ty.items.map(typeDisplay).join(', ')})`;
    case 'array':
      return `[${typeDisplay(ty.elem)}]`;
    case 'slice':
      return `[${typeDisplay(ty.elem)}]`;
    default:
      return '该类型';
  }
}

function shapeDisplay(v: Shape, e: A.Expr): string {
  const lit = (s: string): string =>
    e.kind === 'lit' ? `${s} ${JSON.stringify(String(e.lit.v))}` : s;
  if (v === 'int') return lit('整数');
  if (v === 'float') return lit('浮点数');
  if (v === 'bool') return lit('bool');
  if (v === 'str') return lit('字符串');
  if (v === 'char') return lit('字符');
  if (v === 'vec' || v.startsWith('vec:')) return '数组';
  if (v === 'map') return 'HashMap';
  if (v === 'set') return 'HashSet';
  if (v === 'option') return 'Option';
  if (v === 'result') return 'Result';
  if (v === 'closure') return '闭包';
  if (v.startsWith('tuple:')) return '元组';
  if (v.startsWith('struct:')) return `结构体 ${v.slice(7)} 的字面量`;
  if (v.startsWith('enum:')) return `枚举 ${v.slice(5)} 的值`;
  return v;
}

/** 字面量原文（诊断面用；字符串带引号） */
function litRaw(e: A.Expr): string {
  if (e.kind !== 'lit') return '';
  return e.lit.t === 'str' ? JSON.stringify(String(e.lit.v)) : String(e.lit.v);
}

/**
 * v0.2.73 S-1：if / while 条件是非 bool 字面量 → 零隐式转换错误。
 * 此前只有 dhv(Rust) 在 check 期报；dhv-ts 留到运行期（`if 1 {}` 能过 check），
 * 两端诊断码集合因此不同（guide 已知限制「S-1 字面量形态仅 dhv 端」）。
 */
function checkBoolCond(cond: A.Expr, kw: string, diags: Diag[], file: string): void {
  if (cond.kind !== 'lit') return;
  if (cond.lit.t === 'bool') return;
  diags.push(
    err(
      'S-1',
      `\`${kw}\` 条件必须为 bool —— 此处为字面量 \`${litRaw(cond)}\`（S-1 零隐式转换；HSL 没有隐式类型转换，非 bool 条件请显式比较，如 \`if x != 0 {}\`）`,
      cond.span,
      file,
    ),
  );
}

/**
 * v0.2.73 S-5：`?` 作用于字面量（必然不是 Result/Option）→ check 期报错。
 * 此前两端都留到运行期（`let x = 42?;` 能过 check），dhv(Rust) 的同源码
 * 也只有运行期报错。
 */
function checkTryOperand(operand: A.Expr, diags: Diag[], file: string): void {
  if (operand.kind !== 'lit') return;
  diags.push(
    err(
      'S-5',
      `"?" 只能用于 Result/Option（S-5），得到字面量 \`${litRaw(operand)}\`（S-5 错误传播要求可失败的值；字面量永远成功）`,
      operand.span,
      file,
    ),
  );
}

/**
 * v0.2.73 S-21：值表达式与类型注解的符合性 —— 两侧的形都可判且不相容 → error；
 * 相容时下沉一层载荷（元组元素 / Vec 元素 / Ok·Err·Some 的载荷）。
 */
function checkConform(
  e: A.Expr,
  ty: A.HType,
  what: string,
  scope: Scope | undefined,
  diags: Diag[],
  file: string,
): void {
  const ann = shapeOfTy(ty);
  if (ann === null) return;
  const v = shapeOfExpr(e, scope);
  if (v === null || v === 'unit') return;
  // char 细化：str 字面量入 char 注解须恰为 1 个码点（HSL 的 char 即单字符 String）
  const charLenBad =
    ann === 'char' && v === 'str' && e.kind === 'lit' && [...String(e.lit.v)].length !== 1;
  if (charLenBad || !shapeCompatible(v, ann)) {
    diags.push(
      err(
        'S-21',
        `${what}的类型注解为 ${typeDisplay(ty)}，但值是 ${shapeDisplay(v, e)}（S-21；rustc 后端编译期拒绝，interp/python/js 静默放行或产生垃圾值 —— 跨后端漂移；转换请显式 as）`,
        e.span,
        file,
      ),
    );
    return;
  }
  // 载荷下沉（注解带类型实参 / 元组元素时才判；形参里的 `*` 不可判位自动跳过）
  if (e.kind === 'tuple' && ty.kind === 'tuple' && ty.items.length === e.items.length) {
    for (let i = 0; i < e.items.length; i++)
      checkConform(e.items[i]!, ty.items[i]!, `${what}的第 ${i + 1} 个元素`, scope, diags, file);
    return;
  }
  if (e.kind === 'array') {
    const elemTy =
      ty.kind === 'path' && ty.segs[0] === 'Vec'
        ? ty.args?.[0]
        : ty.kind === 'slice' || ty.kind === 'array'
          ? ty.elem
          : undefined;
    if (elemTy)
      for (const it of e.items) checkConform(it, elemTy!, `${what}的数组元素`, scope, diags, file);
    return;
  }
  if (e.kind === 'call' && e.callee.kind === 'path') {
    const [a, b] =
      e.callee.segs.length === 2 ? (e.callee.segs as [string, string]) : [null, e.callee.segs[0]!];
    const isSome = b === 'Some' && (a === null || a === 'Option');
    const isOk = b === 'Ok' && (a === null || a === 'Result');
    const isErr = b === 'Err' && (a === null || a === 'Result');
    const slot = isSome ? 0 : isOk ? 0 : isErr ? 1 : -1;
    if (slot >= 0 && e.args.length === 1) {
      const inner = ty.kind === 'path' ? ty.args?.[slot] : undefined;
      if (inner) checkConform(e.args[0]!, inner, `${what}的 ${b} 载荷`, scope, diags, file);
    }
  }
}

/** 表达式的元组元数（元组字面量或形可知的元组值；否则 null） */
function tupleArityOf(e: A.Expr, scope?: Scope): number | null {
  if (e.kind === 'tuple') return e.items.length;
  const s = shapeOfExpr(e, scope);
  if (s?.startsWith('tuple:')) return Number(s.slice('tuple:'.length).split(':')[0]);
  return null;
}

/**
 * v0.2.73 S-21：函数体 / graph 体的尾表达式（最后一条无分号表达式语句 —— interp
 * execBlock / callGraph 以其为返回值）与返回注解的符合性。
 */
function checkTail(
  stmts: A.Stmt[],
  scope: Scope,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
): void {
  if (!curRet) return;
  const last = stmts[stmts.length - 1];
  if (!last || last.kind !== 'expr' || last.hasSemi === true) return;
  const k = last.expr.kind;
  if (k === 'return' || k === 'break' || k === 'continue') return;
  void enums;
  checkConform(last.expr, curRet, '返回值', scope, diags, file);
}

/**
 * v0.2.73：模式位的结构解析 —— E-3（未知变体）、E-4（元数不符 / 变体形态不符）、
 * S-20（结构体模式的未知 / 重复字段）。只在首段解析到已注册枚举 / 结构体时判
 *（import 别名经 enumAlias 归一；未登记名静默跳过 —— 宏生成 / 别名等不制造假阳性）。
 */
function checkPatternShape(pat: A.Pattern, diags: Diag[], file: string, span: A.Span): void {
  switch (pat.kind) {
    case 'path': {
      if (pat.segs.length === 2) {
        const [a, b] = pat.segs as [string, string];
        const orig = enumAlias.get(a) ?? a;
        const shape = enumVariantShapes.get(orig)?.get(b);
        if (!shape) {
          if (knownEnums.has(orig) && !implMethods.get(orig)?.has(b)) {
            diags.push(
              err('E-3', `枚举 ${a} 没有变体 "${b}"（已有变体：${enumsOf(orig)}）`, span, file),
            );
          }
          return;
        }
        const sub = pat.sub;
        if (sub?.kind === 'tuple') {
          if (!('tuple' in shape)) {
            diags.push(err('E-4', `"${a}::${b}" 不是元组变体，不能用位置模式解构`, span, file));
          } else if (!sub.rest && sub.items.length !== shape.tuple.length) {
            diags.push(
              err(
                'E-4',
                `变体 "${a}::${b}" 是 ${shape.tuple.length} 元元组变体，模式有 ${sub.items.length} 个元素`,
                span,
                file,
              ),
            );
          }
          for (const it of sub.items) checkPatternShape(it, diags, file, span);
        } else if (sub?.kind === 'struct') {
          if (!('named' in shape)) {
            diags.push(
              err('E-4', `"${a}::${b}" 不是命名字段变体，不能用 { 字段 } 模式解构`, span, file),
            );
          } else {
            checkStructPatternFields(
              `${a}::${b}`,
              sub.fields.map((f) => f.name),
              [...shape.named.keys()],
              diags,
              file,
              span,
              true,
            );
          }
          for (const f of sub.fields) checkPatternShape(f.pat, diags, file, span);
        }
      }
      break;
    }
    case 'struct': {
      if (pat.segs.length === 1) {
        const fields = structFieldNames.get(pat.segs[0]!);
        if (fields)
          checkStructPatternFields(
            pat.segs[0]!,
            pat.fields.map((f) => f.name),
            fields,
            diags,
            file,
            span,
            false,
          );
      } else if (pat.segs.length === 2) {
        const [a, b] = pat.segs as [string, string];
        const orig = enumAlias.get(a) ?? a;
        const shape = enumVariantShapes.get(orig)?.get(b);
        if (!shape) {
          if (knownEnums.has(orig) && !implMethods.get(orig)?.has(b)) {
            diags.push(
              err('E-3', `枚举 ${a} 没有变体 "${b}"（已有变体：${enumsOf(orig)}）`, span, file),
            );
          }
        } else if (!('named' in shape)) {
          diags.push(
            err('E-4', `"${a}::${b}" 不是命名字段变体，不能用 { 字段 } 模式解构`, span, file),
          );
        } else {
          checkStructPatternFields(
            `${a}::${b}`,
            pat.fields.map((f) => f.name),
            [...shape.named.keys()],
            diags,
            file,
            span,
            true,
          );
        }
      }
      for (const f of pat.fields) checkPatternShape(f.pat, diags, file, span);
      break;
    }
    case 'binding':
      if (pat.sub) checkPatternShape(pat.sub, diags, file, span);
      break;
    case 'tuple':
      for (const it of pat.items) checkPatternShape(it, diags, file, span);
      break;
    case 'or':
      for (const alt of pat.alts) checkPatternShape(alt, diags, file, span);
      break;
    default:
      break;
  }
}

function enumsOf(orig: string): string {
  // 变体名列表：enumVariantShapes 的键序即声明序
  return [...(enumVariantShapes.get(orig)?.keys() ?? [])].join('、');
}

/** S-20（模式位）：字段重复 / 未知字段（缺字段在模式里是合法的部分匹配，不判） */
function checkStructPatternFields(
  owner: string,
  given: string[],
  known: string[],
  diags: Diag[],
  file: string,
  span: A.Span,
  isVariant: boolean,
): void {
  const seen = new Set<string>();
  for (const n of given) {
    const kind = isVariant ? '变体模式' : '结构体模式';
    if (seen.has(n)) {
      diags.push(err('S-20', `${kind} ${owner} 的字段 "${n}" 重复`, span, file));
    }
    seen.add(n);
    if (!known.includes(n)) {
      diags.push(
        err(
          'S-20',
          `${isVariant ? '变体' : '结构体'} ${owner} 没有字段 "${n}"（已知字段：${known.join('、')}）`,
          span,
          file,
        ),
      );
    }
  }
}

// ---- v0.2.53 G-8：守卫指纹（递归序列化，足够判等） ----
/** 指纹输入：完整模式，或其子模式（TuplePat / StructPat 无 span，StructPat 无 segs） */
type FingerprintPattern = A.Pattern | A.TuplePat | A.StructPat;

function patternFingerprint(p: FingerprintPattern): string {
  switch (p.kind) {
    case 'wildcard':
      return '_';
    case 'literal':
      return `lit:${typeof p.value === 'bigint' ? p.value.toString() : JSON.stringify(p.value)}`;
    case 'binding':
      return `bind:${p.name}${p.sub ? ':' + patternFingerprint(p.sub) : ''}`;
    case 'path':
      return `path:${p.segs.join('::')}${p.sub ? ':' + patternFingerprint(p.sub) : ''}`;
    case 'tuple':
      return `tup:[${p.items.map((it) => patternFingerprint(it)).join(',')}]${p.rest ? '+rest' : ''}`;
    case 'struct':
      return `st:${'segs' in p ? p.segs.join('::') : ''}{${p.fields.map((f) => `${f.name}=${patternFingerprint(f.pat)}`).join(',')}}${p.rest ? '+rest' : ''}`;
    case 'or':
      return `or(${p.alts.map(patternFingerprint).join('|')})`;
    case 'range':
      return `rng:${patternFingerprint(p.lo)}..${p.inclusive ? '=' : ''}${patternFingerprint(p.hi)}`;
    default:
      return 'other';
  }
}

function patternDisplay(p: A.Pattern): string {
  if (p.kind === 'path') return p.segs.join('::');
  return p.kind;
}

// ---- v0.2.62 G-8：expr 守卫结构指纹（位置无关，足够判等） ----
// 结构序列化（忽略 Span）：同结构 ≡ 复制粘贴（G-8 拦截目标）；
// 不同条件（x > 1 vs x < 0）结构不同 ≡ 合法同向多守卫（不误报）。
// 守卫表达式语法面有限（BNF §3.4 edge guard），全 kind 覆盖成本可控。
function exprFingerprint(e: A.Expr): string {
  switch (e.kind) {
    case 'lit': {
      const v = e.lit.v;
      return `lit:${typeof v === 'bigint' ? v.toString() : JSON.stringify(v)}`;
    }
    case 'path':
      return `path:${e.segs.join('::')}`;
    case 'binary':
      return `bin(${e.op},${exprFingerprint(e.lhs)},${exprFingerprint(e.rhs)})`;
    case 'unary':
      return `un(${e.op},${exprFingerprint(e.operand)})`;
    case 'assign':
      return `as(${e.op},${exprFingerprint(e.target)},${exprFingerprint(e.value)})`;
    case 'call':
      return `call(${exprFingerprint(e.callee)};${e.args.map(exprFingerprint).join(',')})`;
    case 'method':
      return `mth(${exprFingerprint(e.recv)}#${e.name};${e.args.map(exprFingerprint).join(',')})`;
    case 'field':
      return `fld(${exprFingerprint(e.recv)}#${String(e.name)})`;
    case 'index':
      return `idx(${exprFingerprint(e.recv)},${exprFingerprint(e.index)})`;
    case 'slice':
      return `slc(${exprFingerprint(e.recv)},${e.lo ? exprFingerprint(e.lo) : ''},${e.hi ? exprFingerprint(e.hi) : ''},${e.inclusive ? '=' : ''})`;
    case 'try':
      return `try(${exprFingerprint(e.expr)})`;
    case 'await':
      return `awt(${exprFingerprint(e.expr)})`;
    case 'cast':
      return `cast(${exprFingerprint(e.expr)},${typeFingerprint(e.ty)})`;
    case 'tuple':
      return `tup(${e.items.map(exprFingerprint).join(',')})`;
    case 'array':
      return `arr(${e.items.map(exprFingerprint).join(',')})`;
    case 'arrayrep':
      return `arrrep(${exprFingerprint(e.value)},${exprFingerprint(e.count)})`;
    // 功能更新字段（`..base`）没有 value：指纹取 base（此前对 undefined 取指纹 ——
    // 守卫里出现 `S { x: 1, ..s }` 即 TypeError 崩检查器；严格类型检查发现）
    case 'struct':
      return `st(${e.segs.join('::')}{${e.fields.map((f) => (f.base ? `..${exprFingerprint(f.base)}` : `${f.name}=${f.value ? exprFingerprint(f.value) : ''}`)).join(',')}})`;
    case 'closure':
      return `clo(${e.params.map((p) => patternFingerprint(p.pat)).join(',')}#${exprFingerprint(e.body)})`;
    case 'if':
      return `if(${exprFingerprint(e.cond)},${exprFingerprint(e.then)},${e.els ? exprFingerprint(e.els) : ''})`;
    case 'iflet':
      return `iflet(${patternFingerprint(e.pat)},${exprFingerprint(e.expr)},${exprFingerprint(e.then)},${e.els ? exprFingerprint(e.els) : ''})`;
    // MatchArm 的字段名是 pattern（此前写成 a.pat —— 守卫里出现 match 表达式即
    // 对 undefined 取指纹、TypeError 崩检查器；严格类型检查发现）
    case 'match':
      return `match(${exprFingerprint(e.expr)};${e.arms.map((a) => `${patternFingerprint(a.pattern)}${a.guard ? `@${exprFingerprint(a.guard)}` : ''}=>${exprFingerprint(a.body)}`).join('|')})`;
    case 'block':
      return `blk(${e.stmts.map(stmtFingerprint).join(';')})`;
    case 'asyncblock':
      return `ablk(${e.stmts.map(stmtFingerprint).join(';')})`;
    case 'loop':
      return `loop(${exprFingerprint(e.body)})`;
    case 'while':
      return `while(${exprFingerprint(e.cond)},${exprFingerprint(e.body)})`;
    case 'whilelet':
      return `whilelet(${patternFingerprint(e.pat)},${exprFingerprint(e.expr)},${exprFingerprint(e.body)})`;
    case 'for':
      return `for(${patternFingerprint(e.pat)},${e.iter ? exprFingerprint(e.iter) : ''},${e.body ? exprFingerprint(e.body) : ''})`;
    case 'break':
      return `brk(${e.value ? exprFingerprint(e.value) : ''})`;
    case 'continue':
      return 'cnt';
    case 'return':
      return `ret(${e.value ? exprFingerprint(e.value) : ''})`;
    case 'range':
      return `rng(${e.lo ? exprFingerprint(e.lo) : ''},${e.hi ? exprFingerprint(e.hi) : ''},${e.inclusive ? '=' : ''})`;
    case 'macro':
      return `mac(${e.path.join('::')})`; // 宏树不做值级展开（token 级足够判等）
    case 'native':
      return `nat(${e.lang},${JSON.stringify(e.body)})`;
    case 'unit':
      return 'unit';
    default:
      return 'other';
  }
}

function typeFingerprint(t: A.HType): string {
  switch (t.kind) {
    case 'path':
      return t.segs.join('::') + (t.args ? `<${t.args.map(typeFingerprint).join(',')}>` : '');
    case 'ref':
      return `${t.mut ? '&mut' : '&'}${typeFingerprint(t.inner)}`;
    case 'tuple':
      return `(${t.items.map(typeFingerprint).join(',')})`;
    case 'array':
      return `[${typeFingerprint(t.elem)}${t.len ? ';' + exprFingerprint(t.len) : ''}]`;
    case 'slice':
      return `[${typeFingerprint(t.elem)}]`;
    case 'fnptr':
      return `fn(${t.params.map(typeFingerprint).join(',')})${t.ret ? ':' + typeFingerprint(t.ret) : ''}`;
    case 'dyn':
      return `dyn(${t.bounds.join('+')})`;
    case 'implt':
      return `impl(${t.bounds.join('+')})`;
    case 'infer':
      return '_';
    case 'never':
      return '!';
    case 'paren':
      return `(${typeFingerprint(t.inner)})`;
    default:
      return '?';
  }
}

function stmtFingerprint(s: A.Stmt): string {
  switch (s.kind) {
    case 'let':
      return `let(${patternFingerprint(s.pat)},${s.init ? exprFingerprint(s.init) : ''})`;
    case 'expr':
      return exprFingerprint(s.expr);
    case 'item':
      return `item(${itemFingerprintName(s.item)})`;
    case 'empty':
      return ';';
    default:
      return 'stmt';
  }
}

/** 项的名字（指纹用）：Item 各成员承载名字的字段不同 —— impl → typeName、fn → fn.name、
 *  graph → graph.name；import / 宏调用项没有名字，取路径。此前统一读 `.name`，对这五类
 *  项恒得 undefined（不同项指纹相同）；严格类型检查发现。 */
function itemFingerprintName(item: A.Item): string {
  switch (item.kind) {
    case 'impl':
      return `impl:${item.typeName}`;
    case 'fn':
      return item.fn.name;
    case 'graph':
      return item.graph.name;
    case 'import':
      return `import:${item.path}`;
    case 'macrocallitem':
      return `macro:${item.path.join('::')}`;
    default:
      return item.name;
  }
}

// ---- v0.2.53 S-14：二元运算符保守静态类型检查 ----
// 表达式的静态可判类型（字面量域；未知 → null 不判）
type LitTy = 'int' | 'float' | 'bool' | 'str' | 'char' | null;

// ---- v0.2.54 S-15：注解域整型算术的静态溢出检查 ----
// L-9 证据链（四运行时真机对拍）：
//   let a: i64 = 9223372036854775807; let b = a + 1; →
//     interp:     9223372036854775808（BigInt 任意精度，静默越域不环绕）
//     rust(release): 环绕 -9223372036854775808（debug: panic）
//     python:     9223372036854775808（任意精度，与 interp 一致）
//     js/ts:      字面量读入即舍入（Number 精度城外）
//   let a: u8 = 250; a + a → interp 500（越域）/ rust 环绕 244
// 域语义只能静态守门（interp 参考语义 = 任意精度不环绕；rust 后端环绕为投射差异）。
// 口径：仅当「两侧静态可折叠整数值 + 至少一侧域已知」或「let 注解域 + 可折叠算术 init」
// 才判 —— 零误报优先，动态值留运行期。

// 整型域事实来源：显式 cast 目标 / 带后缀字面量 / 作用域声明（注解或后缀）
function intDomainOf(e: A.Expr, scope?: Scope): string | null {
  if (e.kind === 'cast' && e.ty.kind === 'path' && e.ty.segs.length === 1) {
    const t = e.ty.segs[0]!;
    if (INT_LIMITS[t]) return t;
  }
  if (e.kind === 'lit' && e.lit.t === 'int' && e.lit.suffix && INT_LIMITS[e.lit.suffix])
    return e.lit.suffix;
  if (e.kind === 'path' && e.segs.length === 1 && scope) {
    let s: Scope | undefined = scope;
    while (s) {
      const hit = s.vars.get(e.segs[0]!);
      if (hit) return hit.dom ?? null;
      s = s.parent;
    }
    return null;
  }
  return null;
}

// 静态可折叠整数值（BigInt 任意精度）：lit / 一元负 / path 查作用域 litVal / 二元折叠
function intValOf(e: A.Expr, scope?: Scope): bigint | null {
  if (e.kind === 'lit' && e.lit.t === 'int') return BigInt(e.lit.v);
  if (e.kind === 'unary' && e.op === '-') {
    const v = intValOf(e.operand, scope);
    return v === null ? null : -v;
  }
  if (e.kind === 'unary' && e.op === '+') return intValOf(e.operand, scope);
  if (e.kind === 'path' && e.segs.length === 1 && scope) {
    let s: Scope | undefined = scope;
    while (s) {
      const hit = s.vars.get(e.segs[0]!);
      if (hit) return hit.litVal ?? null;
      s = s.parent;
    }
    return null;
  }
  // v0.2.56 S-17：cast 域折叠（truncation-aware）—— intValOf 此前不穿 cast，
  // `300 as u8 + 300`（折叠后 344 越域）静态漏报。cast 到整型域 = 显式截断
  // 投射（interp castValue 环绕语义同构，BigInt 精确）；cast 到 float/其他
  // = 离开整数值域 → 不折叠。
  if (e.kind === 'cast' && e.ty.kind === 'path' && e.ty.segs.length === 1) {
    const t = e.ty.segs[0]!;
    const lim = INT_LIMITS[t];
    if (!lim) return null; // f32/f64/String/bool/char → 非整数域
    const v = intValOf(e.expr, scope);
    if (v === null) return null;
    const signed = t.startsWith('i');
    const span = lim[1] - lim[0] + 1n; // 2^N
    const mod = ((v % span) + span) % span; // [0, 2^N)
    return signed && mod > lim[1] ? mod - span : mod;
  }
  if (
    e.kind === 'binary' &&
    (e.op === '+' || e.op === '-' || e.op === '*' || e.op === '/' || e.op === '%')
  ) {
    const l = intValOf(e.lhs, scope);
    const r = intValOf(e.rhs, scope);
    if (l === null || r === null) return null;
    if ((e.op === '/' || e.op === '%') && r === 0n) return null; // 除零不折叠（静态另有专项诊断）
    switch (e.op) {
      case '+':
        return l + r;
      case '-':
        return l - r;
      case '*':
        return l * r;
      case '/':
        return l / r;
      case '%':
        return l % r;
    }
  }
  return null;
}

const ARITH_OPS = new Set(['+', '-', '*', '/', '%']);

function checkDomainArith(
  e: A.Expr & { kind: 'binary' },
  scope: Scope,
  diags: Diag[],
  file: string,
): void {
  // S-15 主检查：静态可折叠 + 域已知 → 结果域检查；除零专项
  const lv = intValOf(e.lhs, scope);
  const rv = intValOf(e.rhs, scope);
  if (lv === null || rv === null) return;
  if ((e.op === '/' || e.op === '%') && rv === 0n) {
    diags.push(
      err(
        'S-15',
        `静态可证除零：${lv} ${e.op} 0（interp 运行期 HRuntimeError，rustc 后端 deny(unconditional_panic) 编译期拒绝；python ZeroDivisionError，js 静默 NaN）`,
        e.span,
        file,
      ),
    );
    return;
  }
  const dom = intDomainOf(e.lhs, scope) ?? intDomainOf(e.rhs, scope);
  if (!dom) return;
  const limits = INT_LIMITS[dom]!;
  let res: bigint;
  switch (e.op) {
    case '+':
      res = lv + rv;
      break;
    case '-':
      res = lv - rv;
      break;
    case '*':
      res = lv * rv;
      break;
    case '/':
      res = lv / rv;
      break;
    default:
      res = lv % rv;
      break;
  }
  if (res < limits[0] || res > limits[1]) {
    diags.push(
      err(
        'S-15',
        `注解域算术溢出：${lv} ${e.op} ${rv} = ${res} 超出 ${dom} 域 [${limits[0]}, ${limits[1]}]（interp BigInt 任意精度静默越域、rust 后端环绕/panic —— 跨后端漂移；显式扩域请用 as）`,
        e.span,
        file,
      ),
    );
  }
}

function litTypeOf(e: A.Expr, scope?: Scope): LitTy {
  if (e.kind === 'lit') {
    if (e.lit.t === 'int') return 'int';
    if (e.lit.t === 'float') return 'float';
    if (e.lit.t === 'bool') return 'bool';
    if (e.lit.t === 'str') return 'str';
    if (e.lit.t === 'char') return 'char';
    return null;
  }
  if (e.kind === 'unary' && (e.op === '-' || e.op === '+')) return litTypeOf(e.operand, scope);
  // v0.2.53 S-14（v2）：path 引用沿作用域查声明处记入的 litTy
  // （let s = "abc" 后，s 的静态类型事实 = str）
  if (e.kind === 'path' && e.segs.length === 1 && scope) {
    let s: Scope | undefined = scope;
    while (s) {
      const hit = s.vars.get(e.segs[0]!);
      if (hit) return hit.litTy ?? null;
      s = s.parent;
    }
    return null;
  }
  if (e.kind === 'cast' && e.ty.kind === 'path' && e.ty.segs.length === 1) {
    // 显式 cast 的目标类型可作为静态事实（as i64 / as f64 / as bool / as String）
    const t = e.ty.segs[0]!;
    if (
      t === 'i8' ||
      t === 'i16' ||
      t === 'i32' ||
      t === 'i64' ||
      t === 'i128' ||
      t === 'isize' ||
      t === 'u8' ||
      t === 'u16' ||
      t === 'u32' ||
      t === 'u64' ||
      t === 'u128' ||
      t === 'usize'
    )
      return 'int';
    if (t === 'f32' || t === 'f64') return 'float';
    if (t === 'bool') return 'bool';
    if (t === 'String' || t === 'str') return 'str';
    if (t === 'char') return 'char';
  }
  return null; // path / call / 方法链等动态值 → 不判
}

const NUMERIC_TYS = new Set<LitTy>(['int', 'float']);

function checkBinaryOpTypes(
  e: A.Expr & { kind: 'binary' },
  scope: Scope,
  diags: Diag[],
  file: string,
): void {
  const lhs = litTypeOf(e.lhs, scope);
  const rhs = litTypeOf(e.rhs, scope);
  if (lhs === null || rhs === null) return; // 静态不可判 → 保守放行
  const op = e.op;
  const at = `${lhs} ${op} ${rhs}`;
  const fail = (note: string): void => {
    diags.push(
      err(
        'S-14',
        `二元运算类型不匹配：${at}（${note}；rustc 后端编译期拒绝，python/typescript 后端静默放行或产生垃圾值 —— 跨后端漂移）`,
        e.span,
        file,
      ),
    );
  };
  // 字符串拼接：+ 且两侧同为 str 合法（Rust/JS/Python 一致）；str 与数值 + 非法
  if (op === '+') {
    if (lhs === 'str' && rhs === 'str') return;
    if ((lhs === 'str') !== (rhs === 'str')) {
      fail('str 与数值相加：仅 str+str 拼接与数值加法合法');
      return;
    }
  }
  if (op === '*' || op === '-' || op === '/' || op === '%') {
    // 算术：仅数值域（str*int 是 python 的字符串重复但非 HSL 语义 —— interp 运行期拒绝，静态提前拦）
    if (!NUMERIC_TYS.has(lhs) || !NUMERIC_TYS.has(rhs)) {
      fail('算术运算符要求两侧数值（str 重复/拼接请用显式转换或 str 方法）');
      return;
    }
    if ((lhs === 'float') !== (rhs === 'float')) {
      fail('int 与 float 混算需显式 as 转换（S1 零隐式转换）');
      return;
    }
    // v0.2.54 S-15：注解域整型算术的静态溢出/除零检查（两侧静态可折叠时）
    if (lhs === 'int' && rhs === 'int') checkDomainArith(e, scope, diags, file);
    return;
  }
  if (op === '+') {
    if (!NUMERIC_TYS.has(lhs) || !NUMERIC_TYS.has(rhs)) {
      fail('加法仅数值加法或 str+str 拼接');
      return;
    }
    if ((lhs === 'float') !== (rhs === 'float')) {
      fail('int 与 float 混算需显式 as 转换（S1 零隐式转换）');
      return;
    }
    // v0.2.54 S-15：同上
    if (lhs === 'int' && rhs === 'int') checkDomainArith(e, scope, diags, file);
    return;
  }
  // 比较运算：==/!=/</>/<=/>= —— 数值×数值 / str×str / bool×bool / char×char 合法；跨类非法
  if (op === '==' || op === '!=' || op === '<' || op === '>' || op === '<=' || op === '>=') {
    if (lhs !== rhs) {
      fail(
        '比较运算两侧类型不同（数值×字符串等跨类比较在 rustc 拒绝，python/typescript 静默给出错误结果）',
      );
      return;
    }
    return;
  }
  // 逻辑运算：&&/|| 仅 bool（int&&bool 等在 rustc 非法，js 静默真值化）
  if (op === '&&' || op === '||') {
    if (lhs !== 'bool' || rhs !== 'bool') {
      fail('逻辑运算符要求两侧 bool（js 后端静默真值化是语义漂移源）');
      return;
    }
    return;
  }
}

function checkExpr(
  e: A.Expr,
  scope: Scope,
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
  inAgentLoop: boolean,
): void {
  switch (e.kind) {
    case 'lit': {
      // v0.2.54 S-13（v2）：后缀字面量域检查（300u8 —— 注解路径 S-13 已有，
      // 后缀路径此前漏拦；lexer 记 suffix，域界 INT_LIMITS）。
      if (e.lit.t === 'int' && e.lit.suffix && INT_LIMITS[e.lit.suffix]) {
        const limits = INT_LIMITS[e.lit.suffix]!;
        const v = BigInt(e.lit.v);
        if (v < limits[0] || v > limits[1]) {
          diags.push(
            err(
              'S-13',
              `整数字面量 ${v} 超出后缀 ${e.lit.suffix} 域 [${limits[0]}, ${limits[1]}]（rustc 后端将拒绝编译，python/js 后端静默放行 —— 跨后端漂移；显式截断请用 as）`,
              e.span,
              file,
            ),
          );
        }
      }
      // v0.2.54 S-16（L-10）：超 i128 容量字面量静态拒绝 —— dhv(Rust) parser
      // 此前静默归零（值损坏比溢出更糟）双端分歧实录；静态域分析以 i128 为
      // 容量上界（与 dhv walk_expr Literal 臂同口径）。
      if (e.lit.t === 'int') {
        const v = BigInt(e.lit.v);
        if (
          v > 170141183460469231731687303715884105727n ||
          v < -170141183460469231731687303715884105728n
        ) {
          diags.push(
            err(
              'S-16',
              `整数字面量超出 i128 静态容量：${e.lit.v}（dhv(Rust) parse 静默归零为 0 —— 值损坏；interp BigInt 精确解析、rust 后端 i128 无域 —— 静态域分析以 i128 为容量上界，源字面量必须可精确表示）`,
              e.span,
              file,
            ),
          );
        }
      }
      break;
    }
    case 'path':
      for (const s of e.segs) {
        // 只有首段是变量名（后续是枚举/结构体命名空间）
        markUsed(scope, s);
      }
      // v0.2.73 E-3：枚举命名空间引用存在性 —— `Color::Purple`（未知变体）、
      // 裸类型名 `Color` 作值。只在首段是已注册枚举（或其 import 别名）时判；
      // impl 提供的关联函数（implMethods）不算变体，豁免
      if (e.segs.length === 2) {
        const orig = enumAlias.get(e.segs[0]!) ?? e.segs[0]!;
        if (knownEnums.has(orig)) {
          const v = e.segs[1]!;
          if (!enums.get(orig)!.includes(v) && !implMethods.get(orig)?.has(v)) {
            diags.push(
              err(
                'E-3',
                `枚举 ${e.segs[0]} 没有变体 "${v}"（已有变体：${enums.get(orig)!.join('、')}）`,
                e.span,
                file,
              ),
            );
          }
        }
      } else if (e.segs.length === 1) {
        const n = e.segs[0]!;
        if ((knownEnums.has(n) || enumAlias.has(n)) && !lookupLocal(scope, n)) {
          // 提示里用别名本身 n（而非背后的真实枚举名）：枚举别名同样可以 `别名::变体` 构造
          diags.push(
            err(
              'E-3',
              `"${n}" 是枚举类型名，不能作为值使用（构造值请写 ${n}::变体）`,
              e.span,
              file,
            ),
          );
        }
      }
      break;
    case 'binary':
      checkExpr(e.lhs, scope, enums, diags, file, inAgentLoop);
      checkExpr(e.rhs, scope, enums, diags, file, inAgentLoop);
      // v0.2.53 S-14：二元运算符的保守静态类型检查（字面量域）。
      // 三后端真机对拍实证（L-8）：`"abc" * 3` check 双端放行后 ——
      // interp 运行期报错 / rustc 编译期拒绝 / python 打印 abcabcabc /
      // bun 打印 NaN（静默垃圾值）。NaN 是最坏结局（静默污染数据流）。
      // 保守口径：只判「两侧都能静态判为字面量类型」的表达式（lit /
      // 一元负号包裹的 lit / 显式 cast 的目标类型）——未知类型不判，
      // 零误报优先；动态值留给运行期（S1 零隐式转换的运行期镜像）。
      checkBinaryOpTypes(e, scope, diags, file);
      break;
    case 'unary':
      checkExpr(e.operand, scope, enums, diags, file, inAgentLoop);
      break;
    case 'assign': {
      // S-4：目标可变性
      if (e.target.kind === 'path' && e.target.segs.length === 1) {
        const name = e.target.segs[0]!;
        markUsed(scope, name);
        const mut = lookupMut(scope, name);
        if (mut === false) {
          diags.push(err('S-4', `对不可变绑定 "${name}" 赋值（请用 let mut）`, e.span, file));
        }
      } else if (e.target.kind === 'field' || e.target.kind === 'index') {
        checkExpr(e.target, scope, enums, diags, file, inAgentLoop);
      }
      checkExpr(e.value, scope, enums, diags, file, inAgentLoop);
      // v0.2.54 S-14（v3）：重赋值更新字面量事实 —— 消除「先 int 后 str 重赋值」
      // 中转的假阴性（e04 实录：let mut x = 1; x = "s"; x * 2 静态漏拦）。
      // 字面量/可折叠赋值 → 记新事实（含域）；非字面量 → 清除（保守放行，
      // 运行期仍守门）。注解变量的 dom 跟随变量类型不随值变；无注解则域
      // 事实来自字面量后缀/cast，重赋值时随之更新。
      if (e.target.kind === 'path' && e.target.segs.length === 1) {
        const name = e.target.segs[0]!;
        let s: Scope | undefined = scope;
        while (s) {
          const cur = s.vars.get(name);
          if (cur) {
            if (e.op === '=') {
              const t = litTypeOf(e.value, scope);
              cur.litTy = t ?? undefined;
              // v0.2.73 S-21：注解绑定的重赋值 —— 注解是契约，违约值在 check 期
              // 拦截（此前「违约重赋值超出静态检查边界」双端放行）；无注解绑定的
              // 静态形随 RHS 更新（不可判 → 清除）
              if (cur.annTy) {
                checkConform(e.value, cur.annTy, `绑定 "${name}"`, scope, diags, file);
              } else {
                cur.shape = shapeOfExpr(e.value, scope);
              }
              // v0.2.67 S-19（#13）：推断来源的 stdTy 随 RHS 更新（可判 → 记
              // 新类型；不可判 → 清除，防「先 Vec 后 String」的陈旧事实假阳性）；
              // 注解来源不清洗（注解是契约 —— 违约重赋值本身已超出静态检查边界）
              if (!cur.stdTyAnnot) {
                cur.stdTy = stdTyOfExpr(e.value, scope) ?? undefined;
              }
              if (t === 'int') {
                cur.litVal = intValOf(e.value, scope) ?? undefined;
                const d = intDomainOf(e.value, scope) ?? cur.dom ?? undefined;
                cur.dom = d;
                // v0.2.54 S-15：赋值域检查（let mut x: u8 = 0; x = 300 ——
                // S-13 只判 let 声明，赋值路径此前漏拦）
                if (cur.litVal !== undefined && d) {
                  const limits = INT_LIMITS[d];
                  if (limits && (cur.litVal < limits[0] || cur.litVal > limits[1])) {
                    diags.push(
                      err(
                        'S-15',
                        `赋值域越界：${cur.litVal} 超出 ${d} 域 [${limits[0]}, ${limits[1]}]（interp BigInt 静默越域，rust 后端字面量编译期拒绝 —— 跨后端漂移；显式截断请用 as）`,
                        e.span,
                        file,
                      ),
                    );
                  }
                }
              } else {
                cur.litVal = undefined;
                cur.dom = undefined;
              }
            } else if (ARITH_OPS.has(e.op.slice(0, -1))) {
              // 复合赋值（+= 等）：折叠更新 litVal + 域检查（a: u8 = 250; a += 10）
              const binOp = e.op.slice(0, -1);
              const base = cur.litVal;
              const rv = intValOf(e.value, scope);
              if (base !== undefined && rv !== null) {
                if ((binOp === '/' || binOp === '%') && rv === 0n) {
                  diags.push(
                    err(
                      'S-15',
                      `静态可证除零：${base} ${binOp}= 0（interp 运行期 HRuntimeError，rustc 后端编译期拒绝；js 静默 NaN）`,
                      e.span,
                      file,
                    ),
                  );
                } else {
                  let res: bigint | null = null;
                  switch (binOp) {
                    case '+':
                      res = base + rv;
                      break;
                    case '-':
                      res = base - rv;
                      break;
                    case '*':
                      res = base * rv;
                      break;
                    case '/':
                      res = base / rv;
                      break;
                    case '%':
                      res = base % rv;
                      break;
                  }
                  if (res !== null) {
                    cur.litVal = res;
                    if (cur.dom) {
                      const limits = INT_LIMITS[cur.dom]!;
                      if (res < limits[0] || res > limits[1]) {
                        diags.push(
                          err(
                            'S-15',
                            `注解域算术溢出：${base} ${e.op} ${rv} = ${res} 超出 ${cur.dom} 域 [${limits[0]}, ${limits[1]}]（interp BigInt 静默越域，rust 后端环绕/panic —— 跨后端漂移）`,
                            e.span,
                            file,
                          ),
                        );
                      }
                    }
                  }
                }
              } else {
                // 动态值复合赋值 → 折叠值事实失效保守清除；类型事实按 RHS
                // 字面量类型对齐（a += <dyn数值> 保持 int；非数值 RHS 清除）
                cur.litVal = undefined;
                const vt = litTypeOf(e.value, scope);
                if (vt !== 'int' && vt !== null) cur.litTy = vt;
              }
            }
            break;
          }
          s = s.parent;
        }
      }
      break;
    }
    case 'call': {
      // v0.2.51 E-2：单段路径调用的符号解析 —— 未定义/未 import 的函数名
      // 此前 check 静默通过、run 才报“不是可调用项”。保守边界：
      //  · 两段路径（Type::variant / Enum::ctor）不查 —— 命名空间成员形状复杂
      //  · 局部作用域有同名绑定（闭包值/参数/match 绑定）不查
      if (e.callee.kind === 'path' && e.callee.segs.length === 1) {
        const name = e.callee.segs[0]!;
        if (!CALL_WHITELIST.has(name) && !visibleCallables.has(name) && !lookupLocal(scope, name)) {
          diags.push(
            err(
              'E-2',
              `调用了未定义的函数 "${name}"（未定义、未 import，或拼写错误）`,
              e.span,
              file,
            ),
          );
        }
        // v0.2.73 E-4 / S-21：顶层函数调用的实参个数与实参形（签名已知的函数；
        // 局部同名绑定（闭包值/参数）不是该函数 → 不判）
        if (!CALL_WHITELIST.has(name) && !lookupLocal(scope, name)) {
          const sig = fnSigs.get(name);
          if (sig) {
            const want = sig.params.filter((p) => !p.self).length;
            if (e.args.length !== want) {
              diags.push(
                err(
                  'E-4',
                  `函数 "${name}" 需要 ${want} 个实参，这里给了 ${e.args.length}`,
                  e.span,
                  file,
                ),
              );
            } else {
              for (let i = 0; i < e.args.length; i++) {
                const p = sig.params[i]!;
                if (p.ty)
                  checkConform(
                    e.args[i]!,
                    p.ty,
                    `"${name}" 的实参 ${i + 1}（形参 "${patternDisplayName(p.pat)}"）`,
                    scope,
                    diags,
                    file,
                  );
              }
            }
          }
        }
      }
      // v0.2.73 E-4 / S-21：元组变体构造 Enum::Variant(...) 的实参个数与形
      if (e.callee.kind === 'path' && e.callee.segs.length === 2) {
        const [a, b] = e.callee.segs as [string, string];
        const shape = enumVariantShapes.get(enumAlias.get(a) ?? a)?.get(b);
        if (shape && 'tuple' in shape) {
          if (e.args.length !== shape.tuple.length) {
            diags.push(
              err(
                'E-4',
                `变体 "${a}::${b}" 是 ${shape.tuple.length} 元元组变体，这里给了 ${e.args.length} 个实参`,
                e.span,
                file,
              ),
            );
          } else {
            for (let i = 0; i < e.args.length; i++)
              checkConform(
                e.args[i]!,
                shape.tuple[i]!,
                `"${a}::${b}" 的实参 ${i + 1}`,
                scope,
                diags,
                file,
              );
          }
        } else if (shape && e.args.length > 0) {
          diags.push(err('E-4', `"${a}::${b}" 不是元组变体，不接受位置实参`, e.span, file));
        }
      }
      checkExpr(e.callee, scope, enums, diags, file, inAgentLoop);
      for (const a of e.args) checkExpr(a, scope, enums, diags, file, inAgentLoop);
      break;
    }
    case 'method': {
      checkExpr(e.recv, scope, enums, diags, file, inAgentLoop);
      for (const a of e.args) checkExpr(a, scope, enums, diags, file, inAgentLoop);
      // S-2：裸 unwrap
      if (e.name === 'unwrap' && e.args.length === 0) {
        diags.push(
          warn('S-2', '裸 .unwrap()：非空默认建议使用 unwrap_or / match / ?（S2）', e.span, file),
        );
      }
      // v0.2.67 S-19（#13，升级自 v0.2.58 B-7 的 warning）：内建值类型方法面
      // 白名单 —— 接收者静态类型可判（注解/字面量/构造器/链式返回类型，stdTyOfExpr）
      // 且方法名不在运行期方法面（与 interp builtinMethodFor 同表），也不在用户
      // impl 豁免面（Option/Result 枚举值运行期经 impls 派发）→ check 期 error。
      // 历史：B-7 时代仅覆盖「单段路径 + 注解」且为 warning（check 仍 0 error
      // 通过、错误推迟到 run 才暴露 —— issue #13 实录）；本轮把 check 过 = run
      // 不炸落到方法面维度。保守边界：native/foreign 值、动态函数返回值等
      // 静态不可判接收者不判（零假阳性优先）。
      {
        const recvTy = stdTyOfExpr(e.recv, scope);
        if (
          recvTy &&
          !stdMethodOnSurface(recvTy, e.name, e.recv) &&
          !implProvides(recvTy, e.name)
        ) {
          const surface =
            recvTy === 'String'
              ? 'STRING_METHODS'
              : recvTy === 'Vec'
                ? 'VEC_METHODS'
                : recvTy === 'HashMap'
                  ? 'MAP_METHODS'
                  : recvTy === 'Option'
                    ? 'OPTION_METHODS'
                    : 'RESULT_METHODS';
          diags.push(
            err(
              'S-19',
              `接收者类型为 ${recvTy}，但运行期方法面 ${surface} 没有 "${e.name}" —— run 将报「${recvTy} 没有方法 "${e.name}"」（#13 check/run 对齐：S-19 自 v0.2.67 起为 error；正牌 API 见 BNF 附录 A / builtins.ts）`,
              e.span,
              file,
            ),
          );
        }
      }
      break;
    }
    case 'field':
      checkExpr(e.recv, scope, enums, diags, file, inAgentLoop);
      // v0.2.73 E-3：已知结构体上的未知字段 —— 接收者静态形可判为 struct:Name
      //（注解 / 结构体字面量 / 同形绑定中转）且 Name 的字段表里没有该名字。
      // 数字下标（元组结构体 .0）与不可判接收者不判
      if (typeof e.name === 'string') {
        const s = shapeOfExpr(e.recv, scope);
        if (s?.startsWith('struct:')) {
          const fields = structFieldTypes.get(s.slice(7));
          if (fields && !fields.has(e.name)) {
            diags.push(
              err(
                'E-3',
                `结构体 ${s.slice(7)} 没有字段 "${e.name}"（已知字段：${[...fields.keys()].join('、')}）`,
                e.span,
                file,
              ),
            );
          }
        }
      }
      break;
    case 'index':
      checkExpr(e.recv, scope, enums, diags, file, inAgentLoop);
      checkExpr(e.index, scope, enums, diags, file, inAgentLoop);
      break;
    case 'slice':
      checkExpr(e.recv, scope, enums, diags, file, inAgentLoop);
      if (e.lo) checkExpr(e.lo, scope, enums, diags, file, inAgentLoop);
      if (e.hi) checkExpr(e.hi, scope, enums, diags, file, inAgentLoop);
      break;
    case 'try':
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      checkTryOperand(e.expr, diags, file);
      break;
    case 'await':
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      break;
    case 'cast':
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      break;
    case 'tuple':
    case 'array':
      for (const it of e.items) checkExpr(it, scope, enums, diags, file, inAgentLoop);
      break;
    case 'arrayrep':
      checkExpr(e.value, scope, enums, diags, file, inAgentLoop);
      checkExpr(e.count, scope, enums, diags, file, inAgentLoop);
      break;
    case 'struct': {
      // v0.2.60 S-20：字段值表达式检查（既有）+ 字段面校验（新增）。
      // 与运行期 evalStructExpr 同口径：显式/简写字段按名登记；..base
      // 功能更新动态携带字段 → 缺字段检查跳过（base 可补齐），未知字段
      // 检查照常（多余名字与 base 无关，仍是类型错误）。
      const hasBase = e.fields.some((f) => f.base);
      const givenNames: string[] = [];
      for (const f of e.fields) {
        if (f.base) {
          checkExpr(f.base, scope, enums, diags, file, inAgentLoop);
          continue;
        }
        if (f.value) checkExpr(f.value, scope, enums, diags, file, inAgentLoop);
        else markUsed(scope, f.name); // 简写
        if (givenNames.includes(f.name)) {
          diags.push(err('S-20', `结构体字面量字段 "${f.name}" 重复`, e.span, file));
        }
        givenNames.push(f.name);
      }
      // 单段路径 → 结构体字面量
      if (e.segs.length === 1) {
        const def = structFieldNames.get(e.segs[0]!);
        if (def) {
          for (const n of givenNames) {
            if (!def.includes(n)) {
              diags.push(
                err(
                  'S-20',
                  `结构体 ${e.segs[0]} 没有字段 "${n}"（已知字段：${def.join('、')}）`,
                  e.span,
                  file,
                ),
              );
            }
          }
          if (!hasBase) {
            const missing = def.filter((n) => !givenNames.includes(n));
            if (missing.length > 0) {
              diags.push(
                err(
                  'S-20',
                  `结构体字面量 ${e.segs[0]} 缺少字段 ${missing.map((n) => `"${n}"`).join('、')}`,
                  e.span,
                  file,
                ),
              );
            }
          }
          // v0.2.73 S-21：字段值与字段声明的类型符合性（Config { name: 7 }）
          const ftypes = structFieldTypes.get(e.segs[0]!);
          if (ftypes) {
            for (const f of e.fields) {
              const ft = ftypes.get(f.name);
              if (f.value && ft)
                checkConform(
                  f.value,
                  ft,
                  `结构体 ${e.segs[0]} 的字段 "${f.name}"`,
                  scope,
                  diags,
                  file,
                );
            }
          }
        }
      }
      // 两段路径 → 枚举变体命名字面量（L-2：别名归一）
      if (e.segs.length === 2) {
        const [a, b] = e.segs as [string, string];
        const origA = enumAlias.get(a) ?? a;
        const vfields = enumVariantFieldNames.get(origA)?.get(b);
        if (vfields) {
          for (const n of givenNames) {
            if (!vfields.includes(n)) {
              diags.push(
                err(
                  'S-20',
                  `变体 ${a}::${b} 没有字段 "${n}"（已知字段：${vfields.join('、')}）`,
                  e.span,
                  file,
                ),
              );
            }
          }
          if (!hasBase) {
            const missing = vfields.filter((n) => !givenNames.includes(n));
            if (missing.length > 0) {
              diags.push(
                err(
                  'S-20',
                  `变体字面量 ${a}::${b} 缺少字段 ${missing.map((n) => `"${n}"`).join('、')}`,
                  e.span,
                  file,
                ),
              );
            }
          }
          // v0.2.73 S-21：变体命名字段的值类型符合性
          const vshape = enumVariantShapes.get(origA)?.get(b);
          if (vshape && 'named' in vshape) {
            for (const f of e.fields) {
              const ft = vshape.named.get(f.name);
              if (f.value && ft)
                checkConform(f.value, ft, `变体 ${a}::${b} 的字段 "${f.name}"`, scope, diags, file);
            }
          }
        }
      }
      break;
    }
    case 'closure': {
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      // v0.2.67 S-19（#13）：闭包参数注解同样记入 stdTy（|s: String| s.as_bytes()）
      //（仅单绑定参数 —— 解构各名字类型不同，批量复制注解会误标）
      for (const p of e.params) {
        const cstd = p.pat.kind === 'binding' ? (stdTyOf(p.ty) ?? undefined) : undefined;
        checkPatternShape(p.pat, diags, file, e.span);
        for (const n of patternNames(p.pat)) {
          declareVar(child, n, false, diags, e.span, file);
          const cur = child.vars.get(n);
          if (cur && cstd) {
            cur.stdTy = cstd;
            cur.stdTyAnnot = true;
          }
          // v0.2.73 S-21：单绑定参数的注解形
          if (cur && p.pat.kind === 'binding') {
            cur.shape = p.ty ? shapeOfTy(p.ty) : null;
            cur.annTy = p.ty;
          }
        }
      }
      // v0.2.73 S-21 / E-5：闭包是返回类型与循环深度的边界 —— 无返回注解的闭包
      // 体内不检查 return 形（闭包自身返回类型由推导决定，外层 fn 的注解不是基准）
      const savedRet = curRet;
      const savedDepth = loopDepth;
      const savedLabels = loopLabels;
      curRet = e.ret;
      loopDepth = 0;
      loopLabels = [];
      checkExpr(e.body, child, enums, diags, file, inAgentLoop);
      curRet = savedRet;
      loopDepth = savedDepth;
      loopLabels = savedLabels;
      break;
    }
    case 'if':
      checkExpr(e.cond, scope, enums, diags, file, inAgentLoop);
      checkBoolCond(e.cond, 'if', diags, file);
      checkExpr(e.then, scope, enums, diags, file, inAgentLoop);
      if (e.els) checkExpr(e.els, scope, enums, diags, file, inAgentLoop);
      break;
    case 'iflet': {
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      checkPatternShape(e.pat, diags, file, e.span);
      for (const n of patternNames(e.pat)) declareVar(child, n, false, diags, e.span, file);
      checkExpr(e.then, child, enums, diags, file, inAgentLoop);
      if (e.els) checkExpr(e.els, scope, enums, diags, file, inAgentLoop);
      break;
    }
    case 'match': {
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      // S-6：穷尽性
      checkExhaustiveness(e, enums, diags, file, inAgentLoop);
      for (const arm of e.arms) {
        const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
        checkPatternShape(arm.pattern, diags, file, arm.span);
        for (const n of patternNames(arm.pattern))
          declareVar(child, n, false, diags, arm.span, file);
        if (arm.guard) checkExpr(arm.guard, child, enums, diags, file, inAgentLoop);
        checkExpr(arm.body, child, enums, diags, file, inAgentLoop);
      }
      break;
    }
    case 'block': {
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      checkStmts(e.stmts, child, enums, diags, file, inAgentLoop);
      break;
    }
    case 'asyncblock': {
      // v0.2.73 E-5：async 块与闭包同权 —— 循环深度不跨越（块内 break 不指向外层循环）
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      const savedDepth = loopDepth;
      const savedLabels = loopLabels;
      loopDepth = 0;
      loopLabels = [];
      checkStmts(e.stmts, child, enums, diags, file, inAgentLoop);
      loopDepth = savedDepth;
      loopLabels = savedLabels;
      break;
    }
    case 'loop': {
      const child: Scope = { vars: new Map(), used: new Set(), parent: scope };
      loopDepth++;
      if (e.label) loopLabels.push(e.label);
      checkStmts(
        (e.body as A.Expr & { kind: 'block' }).stmts ?? [],
        child,
        enums,
        diags,
        file,
        inAgentLoop,
      );
      loopDepth--;
      if (e.label) loopLabels.pop();
      break;
    }
    case 'while':
      checkExpr(e.cond, scope, enums, diags, file, inAgentLoop);
      checkBoolCond(e.cond, 'while', diags, file);
      loopDepth++;
      if (e.label) loopLabels.push(e.label);
      checkExpr(e.body, scope, enums, diags, file, inAgentLoop);
      loopDepth--;
      if (e.label) loopLabels.pop();
      break;
    case 'whilelet':
      checkExpr(e.expr, scope, enums, diags, file, inAgentLoop);
      checkPatternShape(e.pat, diags, file, e.span);
      loopDepth++;
      if (e.label) loopLabels.push(e.label);
      checkExpr(e.body, scope, enums, diags, file, inAgentLoop);
      loopDepth--;
      if (e.label) loopLabels.pop();
      break;
    case 'for':
      checkExpr(e.iter, scope, enums, diags, file, inAgentLoop);
      checkPatternShape(e.pat, diags, file, e.span);
      loopDepth++;
      if (e.label) loopLabels.push(e.label);
      checkExpr(e.body, scope, enums, diags, file, inAgentLoop);
      loopDepth--;
      if (e.label) loopLabels.pop();
      break;
    case 'break': {
      if (e.value) checkExpr(e.value, scope, enums, diags, file, inAgentLoop);
      // v0.2.73 E-5：不在任何循环内（或标签不指向可见循环）
      if (e.label ? !loopLabels.includes(e.label) : loopDepth === 0) {
        diags.push(
          err(
            'E-5',
            e.label
              ? `break 标签 '${e.label}' 不指向任何外层循环`
              : 'break 不在循环内（loop / while / for 之外，或隔了闭包边界）',
            e.span,
            file,
          ),
        );
      }
      break;
    }
    case 'continue':
      if (e.label ? !loopLabels.includes(e.label) : loopDepth === 0) {
        diags.push(
          err(
            'E-5',
            e.label
              ? `continue 标签 '${e.label}' 不指向任何外层循环`
              : 'continue 不在循环内（loop / while / for 之外，或隔了闭包边界）',
            e.span,
            file,
          ),
        );
      }
      break;
    case 'return':
      if (e.value) {
        checkExpr(e.value, scope, enums, diags, file, inAgentLoop);
        // v0.2.73 S-21：return 值与所在函数体返回注解的符合性
        if (curRet) checkConform(e.value, curRet, '返回值', scope, diags, file);
      } else if (curRet) {
        const rs = shapeOfTy(curRet);
        if (rs !== null && rs !== 'tuple:0:[]' && rs !== 'unit') {
          diags.push(
            err(
              'S-21',
              `函数声明返回 ${typeDisplay(curRet)}，但这里的 return 不带值`,
              e.span,
              file,
            ),
          );
        }
      }
      break;
    case 'macro':
      for (const sub of macroExprs(e.tree)) {
        checkExpr(sub, scope, enums, diags, file, inAgentLoop);
      }
      break;
    case 'range':
      if (e.lo) checkExpr(e.lo, scope, enums, diags, file, inAgentLoop);
      if (e.hi) checkExpr(e.hi, scope, enums, diags, file, inAgentLoop);
      break;
    case 'native': {
      // N-1：语言标识
      if (!NATIVE_LANGS.has(e.lang)) {
        diags.push(
          err(
            'N-1',
            `native 语言 "${e.lang}" 未注册（已注册：rust/python/typescript/...）`,
            e.span,
            file,
          ),
        );
      }
      // N-1 捕获语义：native 体按名词法捕获外层变量 —— 标记使用（防 S-7 误报）
      for (const m of e.body.matchAll(/[A-Za-z_$][A-Za-z0-9_$]*/g)) {
        markUsed(scope, m[0]!);
      }
      // N-6（#23 / v0.2.71）：native typescript 体内空分组 "()" —— 不是合法
      // JS 表达式。HSL 习语 Ok(()) / Err(()) / Some(())（单元载荷）在 run 期
      // 令 new Function 构造抛 SyntaxError 裸穿透（check 全过 / run 崩溃，
      // 「check 过 = run 不炸」承诺在此破口）。词法级扫描拦截：剥离字符串
      // 字面量与注释后按三类非法位置判定（箭头函数 () => 白名单排除），
      // 不做完整 JS 解析（维持「native 体原样搬运」铁律）。python 体内的
      // Ok(()) 是合法 Python（() 为空元组），不扫描。
      if (e.lang === 'typescript' || e.lang === 'javascript') {
        const stripped = stripJsStringsAndComments(e.body);
        if (N6_EMPTY_GROUP_RE.test(stripped)) {
          diags.push(
            err(
              'N-6',
              'native typescript 体内出现空分组 "()" —— 这不是合法 JS 表达式（HSL 单元值的习惯写法）。改用 null / void 0 / $host.make("Result::Ok", [null])；Ok/Err/Some/None 垫片已在运行期注入（v0.2.71）',
              e.span,
              file,
            ),
          );
        }
      }
      break;
    }
    default:
      break;
  }
}

function lookupMut(scope: Scope, name: string): boolean | undefined {
  if (scope.vars.has(name)) return scope.vars.get(name)!.mut;
  return scope.parent ? lookupMut(scope.parent, name) : undefined;
}

/** E-2 辅助：名字是否是当前（或祖先）作用域的局部绑定 */
function lookupLocal(scope: Scope, name: string): boolean {
  if (scope.vars.has(name)) return true;
  return scope.parent ? lookupLocal(scope.parent, name) : false;
}

function checkExhaustiveness(
  e: A.Expr & { kind: 'match' },
  enums: Map<string, string[]>,
  diags: Diag[],
  file: string,
  inAgentLoop: boolean,
): void {
  // 收集 arm 的枚举/变体信息
  const enumArms = new Map<string, Set<string>>(); // enumName -> variants covered
  let hasWildcard = false;
  let totalEnumArms = 0;
  for (const arm of e.arms) {
    const infos = pathPatternInfos(arm.pattern);
    if (infos.length === 0) {
      // `_` 解析为 binding(name:'_')（Rust 语义：通配兜底 = 穷尽）
      if (
        arm.pattern.kind === 'wildcard' ||
        (arm.pattern.kind === 'binding' && arm.pattern.name === '_' && !arm.pattern.sub)
      ) {
        hasWildcard = true;
      }
      continue;
    }
    totalEnumArms++;
    for (const info of infos) {
      // L-2：别名首段解析回枚举原名（S-6 对别名臂生效）
      const resolved = (info.enumName && enumAlias.get(info.enumName)) || info.enumName;
      if (resolved && enums.has(resolved)) {
        if (!enumArms.has(resolved)) enumArms.set(resolved, new Set());
        enumArms.get(resolved)!.add(info.variant);
      }
    }
  }
  if (totalEnumArms === 0) return;
  // AgentLoop 中的 Action match 禁止 _ 兜底（S-6 铁律：编译期直面新分支）
  if (hasWildcard && inAgentLoop && enumArms.size > 0) {
    diags.push(
      err(
        'S-6',
        `graph AgentLoop 内的枚举 match 不允许 _ 通配兜底（必须显式穷尽，直面新分支）`,
        e.span,
        file,
      ),
    );
  }
  for (const [enumName, covered] of enumArms) {
    const all = enums.get(enumName) ?? [];
    const missing = all.filter((v) => !covered.has(v));
    if (missing.length > 0 && !hasWildcard) {
      diags.push(
        err('S-6', `match 不穷尽：${enumName} 缺少变体 ${missing.join(', ')}`, e.span, file),
      );
    }
  }
}

interface PatInfo {
  enumName?: string;
  variant: string;
}

function pathPatternInfos(pat: A.Pattern): PatInfo[] {
  switch (pat.kind) {
    case 'path': {
      if (pat.segs.length === 2) return [{ enumName: pat.segs[0], variant: pat.segs[1]! }];
      if (pat.segs.length === 1) {
        const n = pat.segs[0]!;
        if (n === 'Ok' || n === 'Err') return [{ enumName: 'Result', variant: n }];
        if (n === 'Some' || n === 'None') return [{ enumName: 'Option', variant: n }];
        return [];
      }
      return [];
    }
    case 'struct': {
      // Enum::Variant { fields } —— 枚举变体的结构模式（两段路径）
      if (pat.segs.length === 2) return [{ enumName: pat.segs[0], variant: pat.segs[1]! }];
      return [];
    }
    case 'or':
      return pat.alts.flatMap(pathPatternInfos);
    default:
      return [];
  }
}

function patternNames(pat: A.Pattern): string[] {
  const out: string[] = [];
  const walk = (p: A.Pattern): void => {
    switch (p.kind) {
      case 'binding':
        out.push(p.name);
        if (p.sub) walk(p.sub);
        break;
      case 'tuple':
        for (const it of p.items) walk(it);
        break;
      case 'struct':
        for (const f of p.fields) walk(f.pat);
        break;
      case 'path':
        if (p.sub?.kind === 'tuple') for (const it of p.sub.items) walk(it);
        if (p.sub?.kind === 'struct') for (const f of p.sub.fields) walk(f.pat);
        break;
      case 'or':
        for (const a of p.alts) walk(a);
        break;
      default:
        break;
    }
  };
  walk(pat);
  return out;
}

/** 诊断文案用：模式的名字（绑定模式 → 名字；其余 → 模式种类） */
function patternDisplayName(p: A.Pattern): string {
  return p.kind === 'binding' ? p.name : p.kind;
}

function macroExprs(tree: A.TokenTree): A.Expr[] {
  // 宏参数表达式提取：与解释器同构（treeToTokens + EOF 终止符 + parseExprsFromTokens），
  // 供 S-7 使用标记 / S-1 等规则下探宏实参；解析失败则跳过（宏体不阻塞检查）
  try {
    const toks = treeToTokens(tree);
    if (toks.length === 0) return [];
    toks.push({ kind: 'eof', text: '<eof>', line: 0, col: 0 });
    return parseExprsFromTokens(toks, '<macro>');
  } catch {
    return [];
  }
}

function err(code: string, msg: string, span: A.Span, file: string): Diag {
  return { severity: 'error', code, msg, file, line: span.line, col: span.col };
}
function warn(code: string, msg: string, span: A.Span, file: string): Diag {
  return { severity: 'warning', code, msg, file, line: span.line, col: span.col };
}

export function formatDiags(diags: Diag[]): string {
  const lines: string[] = [];
  for (const d of diags) {
    lines.push(`${d.severity === 'error' ? 'error' : 'warning'}[${d.code}]: ${d.msg}`);
    lines.push(`  --> ${d.file}:${d.line}:${d.col}`);
  }
  const errors = diags.filter((d) => d.severity === 'error').length;
  const warnings = diags.filter((d) => d.severity === 'warning').length;
  lines.push('');
  lines.push(`dhv-ts check: ${errors} error(s), ${warnings} warning(s)`);
  return lines.join('\n');
}
