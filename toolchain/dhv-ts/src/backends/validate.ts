// ============================================================================
// dhv-ts/src/backends/validate.ts — 生成文件交叉语法校验（Lint 第 2 层）
// ----------------------------------------------------------------------------
// 用宿主真实工具链验证生成文件的语法合法性：
//   python3 -m py_compile   → python
//   Bun.Transpiler          → typescript / javascript（进程内）
//   bash -n                 → bash
//   平衡检查（启发式）        → 其余语言（括号/引号平衡，报告为 heuristic）
// ============================================================================

import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

const execFileP = promisify(execFile);

/**
 * v0.2.72.3（H5 伴随 · 慢核适配）：宿主语法校验超时预算。
 * iSH 类受限沙箱上 python3 冷启动实测 29s（py_compile 首调，页面缓存冷 +
 * 慢内核；热态 1.3s）—— 硬编码 15s 预算在套件高负载下成为**随机失败源**
 * （if-let 用例实测：同代码 隔离跑双过、套件内双现「Command failed」）。
 * DHV_VALIDATE_TIMEOUT_MS 覆盖（默认 15000 = 历史行为；慢核/套件场景建
 * 议 60000+，run-all.ts 已内置注入）。CI（快机）不受影响。
 */
const VALIDATE_TIMEOUT_MS = (() => {
  const n = Number(process.env.DHV_VALIDATE_TIMEOUT_MS);
  return Number.isFinite(n) && n > 0 ? n : 15_000;
})();

/** 跨平台 python 启动：python3 优先，宿主无该别名（Windows 常态：只有
 *  python）时回退 python；并注入 PYTHONUTF8=1（Windows 默认 cp1252 代码页
 *  读 UTF-8 生成物会 UnicodeDecodeError —— 三平台 CI 实测）。 */
async function execPy(
  args: string[],
  opts: { timeout?: number; env?: NodeJS.ProcessEnv; maxBuffer?: number } = {},
) {
  const env = { ...process.env, PYTHONUTF8: '1', ...(opts.env ?? {}) };
  try {
    return await execFileP('python3', args, { ...opts, env });
  } catch (err) {
    if ((err as { code?: string }).code === 'ENOENT') {
      return await execFileP('python', args, { ...opts, env });
    }
    throw err;
  }
}

export interface ValidationResult {
  ok: boolean;
  tool: string;
  detail?: string;
}

export async function validateGeneratedFile(
  absPath: string,
  langId: string,
): Promise<ValidationResult> {
  try {
    switch (langId) {
      case 'python': {
        // py_compile 会在生成物旁落 __pycache__/*.pyc（投射产物被校验副作用污染：backends-demo
        // 实测 9 个 .pyc）。PYTHONPYCACHEPREFIX 把字节码缓存重定向到临时目录，校验后即删 ——
        // 命令与语义不变（仍为 python3 -m py_compile）。
        const cacheRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'dhv-pycache-'));
        try {
          await execPy(['-m', 'py_compile', absPath], {
            timeout: VALIDATE_TIMEOUT_MS,
            env: { PYTHONPYCACHEPREFIX: cacheRoot },
          });
        } finally {
          try {
            fs.rmSync(cacheRoot, { recursive: true, force: true });
          } catch {
            /* 受限内核上的清理失败不影响校验结论 */
          }
        }
        return { ok: true, tool: 'python3 -m py_compile' };
      }
      case 'typescript': {
        const code = fs.readFileSync(absPath, 'utf-8');
        const t = new Bun.Transpiler({ loader: 'ts' });
        t.transformSync(code);
        return { ok: true, tool: 'bun transpiler (ts)' };
      }
      case 'javascript': {
        const code = fs.readFileSync(absPath, 'utf-8');
        const t = new Bun.Transpiler({ loader: 'js' });
        t.transformSync(code);
        return { ok: true, tool: 'bun transpiler (js)' };
      }
      case 'bash': {
        await execFileP('bash', ['-n', absPath], { timeout: 10_000 });
        return { ok: true, tool: 'bash -n' };
      }
      default: {
        const code = fs.readFileSync(absPath, 'utf-8');
        const bal = balanceCheck(code, langId);
        return bal.ok
          ? { ok: true, tool: 'heuristic:balanced' }
          : { ok: false, tool: 'heuristic:balanced', detail: bal.detail };
      }
    }
  } catch (err) {
    const e = err as { stderr?: string; message?: string };
    const detail = (e.stderr?.trim() || e.message || '').split('\n').slice(0, 5).join(' | ');
    return { ok: false, tool: toolName(langId), detail: detail.slice(0, 400) };
  }
}

function toolName(langId: string): string {
  switch (langId) {
    case 'python':
      return 'python3 -m py_compile';
    case 'typescript':
      return 'bun transpiler (ts)';
    case 'javascript':
      return 'bun transpiler (js)';
    case 'bash':
      return 'bash -n';
    default:
      return 'heuristic:balanced';
  }
}

/** 静态资源校验（emit Lint 第 2 层的静态分支）。
 *  json：JSON.parse 真解析（bun 内建，零依赖）—— 修复 v0.2.51 前「任意内容投 .json
 *  也无条件标 pass（tool=embedded）」的校验盲区（实例：backends-demo 曾把 YAML 内容
 *  投到 config/agent.json，生成物格式非法却绿灯）。
 *  其余静态格式（yaml/toml/ini/xml/markdown）：宿主无零依赖校验器，保持 embedded
 *  （原样搬运、如实标注「未校验」）。 */
export function validateStaticGeneratedFile(absPath: string, langId: string): ValidationResult {
  if (langId === 'json') {
    try {
      JSON.parse(fs.readFileSync(absPath, 'utf-8'));
      return { ok: true, tool: 'json.parse' };
    } catch (err) {
      const detail = (err as Error).message || '';
      return { ok: false, tool: 'json.parse', detail: detail.slice(0, 400) };
    }
  }
  return { ok: true, tool: 'embedded' };
}

/** 括号/引号平衡启发式（注释与字符串内忽略；识别 (* *)、' 注释等方言） */
export function balanceCheck(code: string, langId = ''): { ok: boolean; detail?: string } {
  let depth = 0;
  let inStr: string | null = null;
  let inMlComment = false; // (* ... *)（ocaml/fsharp/pascal）
  let i = 0;
  let line = 1;
  const vb = langId === 'vb';
  // 仅 OCaml/FSharp/Pascal 方言把 (* 视作块注释；go/cpp 的 (*ptr) 是解引用
  const ocamlStyleComment = langId === 'ocaml' || langId === 'fsharp' || langId === 'pascal';
  while (i < code.length) {
    const c = code[i]!;
    if (c === '\n') {
      line++;
      i++;
      continue;
    }
    if (inMlComment) {
      if (c === '*' && code[i + 1] === ')') {
        inMlComment = false;
        i += 2;
        continue;
      }
      i++;
      continue;
    }
    if (inStr) {
      if (c === '\\') {
        i += 2;
        continue;
      }
      if (c === inStr) inStr = null;
      i++;
      continue;
    }
    // vb 行注释：' 开头整行
    if (vb && c === "'") {
      while (i < code.length && code[i] !== '\n') i++;
      continue;
    }
    // (* ... *)（ocaml/fsharp/pascal 方言）
    if (ocamlStyleComment && c === '(' && code[i + 1] === '*') {
      inMlComment = true;
      i += 2;
      continue;
    }
    if (c === '"' || c === "'") {
      inStr = c;
      i++;
      continue;
    }
    // 行注释（# -- 等，仅行首位置；% 仅 erlang）。`#` 只在真正用 # 作注释的语言里成立：
    // rust 的 `#![allow(...)]` / C 的 `#include` 是属性 / 预处理指令，按注释吞掉整行会让
    // 多行属性的 `)]` 变成「多余闭合括号」（rustfmt 把单行属性折行后实测）
    const hashComment = new Set([
      'python',
      'bash',
      'r',
      'perl',
      'julia',
      'elixir',
      'crystal',
      'nim',
      'powershell',
      'ruby',
      'yaml',
      'toml',
      'ini',
    ]);
    if ((c === '#' && hashComment.has(langId)) || (c === '%' && langId === 'erlang')) {
      const lineStart = i === 0 || code[i - 1] === '\n' || /\s/.test(code[i - 1] ?? '');
      if (lineStart) {
        while (i < code.length && code[i] !== '\n') i++;
        continue;
      }
    }
    if (
      c === '-' &&
      code[i + 1] === '-' &&
      (i === 0 || code[i - 1] === '\n' || /\s/.test(code[i - 1] ?? ''))
    ) {
      while (i < code.length && code[i] !== '\n') i++;
      continue;
    }
    if (c === '/' && code[i + 1] === '/') {
      while (i < code.length && code[i] !== '\n') i++;
      continue;
    }
    if (c === '{' || c === '(' || c === '[') depth++;
    if (c === '}' || c === ')' || c === ']') depth--;
    if (depth < 0) return { ok: false, detail: `第 ${line} 行出现多余闭合括号` };
    i++;
  }
  if (inMlComment) return { ok: false, detail: '(* ... *) 注释未闭合' };
  if (depth !== 0) return { ok: false, detail: `括号不平衡（depth=${depth}）` };
  if (inStr) return { ok: false, detail: `字符串未闭合（${inStr}）` };
  return { ok: true };
}
