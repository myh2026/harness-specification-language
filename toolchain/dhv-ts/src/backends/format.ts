// ============================================================================
// dhv-ts/src/backends/format.ts — 生成物的官方格式化步骤（Lint 第 1 层）
// ----------------------------------------------------------------------------
// 「HSL 的生成物必须直接通过目标语言生态的官方门禁」：生成器只负责把代码写对，排版
// 交给各语言的官方格式化器 —— 表在 formatters.tsv（双引擎共用一张表：dhv(Rust) 经
// include_str! 读同一文件），这里不重写任何格式化器的行为。
// 模式（emit --format）：
//   auto      默认。PATH 上找得到官方格式化器就格式化；找不到如实记 missing，不冒充。
//   required  找不到 = 失败（CI / 矩阵门禁用）。
//   off       不格式化（生成器裸输出）。
// 工具来源：全部来自 PATH（uv / bun / mise 激活后即在 PATH 上）；jar / phar 类工具经
// {tools} 占位符（环境变量 HSL_HQ_TOOLS）定位。
// 围栏保护：格式化后 @dhv: 标记行数必须与格式化前一致，否则回滚原文件并报错 ——
// 镜像围栏（@dhv:hsl-mirror … @dhv:end-source-map）是 dhv sync 的回写依据，不允许
// 被任何格式化器折行 / 合并 / 搬走。
// ============================================================================

import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';

export type FormatMode = 'auto' | 'off' | 'required';
export type FormatStatus = 'formatted' | 'unchanged' | 'missing' | 'error' | 'none' | 'off';

export interface FormatterSpec {
  lang: string;
  mode: 'inplace' | 'stdin' | 'none';
  tool: string;
  argv: string[];
}

export interface FormatOutcome {
  status: FormatStatus;
  tool: string;
  detail?: string;
}

const MODES: ReadonlySet<string> = new Set(['inplace', 'stdin', 'none']);

/** 解析 formatters.tsv（malformed 行直接抛错：表是双引擎契约，不允许静默跳过） */
export function loadFormatterTable(
  text: string = fs.readFileSync(path.join(import.meta.dir, 'formatters.tsv'), 'utf-8'),
): Map<string, FormatterSpec> {
  const table = new Map<string, FormatterSpec>();
  text.split('\n').forEach((raw, idx) => {
    const line = raw.replace(/\r$/, '');
    if (!line.trim() || line.startsWith('#')) return;
    const cells = line.split('\t').map((c) => c.trim()).filter((c) => c.length > 0);
    const [lang, mode, tool, ...argv] = cells;
    if (!lang || !mode || !tool || !MODES.has(mode) || (mode !== 'none' && argv.length === 0)) {
      throw new Error(`formatters.tsv 第 ${idx + 1} 行无法解析：${line.slice(0, 80)}`);
    }
    if (table.has(lang)) throw new Error(`formatters.tsv：语言 ${lang} 重复出现（第 ${idx + 1} 行）`);
    table.set(lang, { lang, mode: mode as FormatterSpec['mode'], tool, argv });
  });
  return table;
}

/** 在 PATH（其次 toolchain/node_modules/.bin）上定位可执行文件；null = 未安装 */
function findProgram(name: string): string | null {
  const hit = Bun.which(name);
  if (hit) return hit;
  const roots = process.env.HSL_NODE_BIN
    ? [process.env.HSL_NODE_BIN, path.resolve(import.meta.dir, '..', '..', '..', 'node_modules', '.bin')]
    : [path.resolve(import.meta.dir, '..', '..', '..', 'node_modules', '.bin')];
  for (const root of roots) {
    for (const ext of ['.exe', '.cmd', '']) {
      const p = path.join(root, name + ext);
      if (fs.existsSync(p)) return p;
    }
  }
  return null;
}

/** cmd.exe 批处理垫片（npm 安装的 .cmd）不能被直接 exec：经 cmd.exe /d /s /c 转发 */
function quoteCmd(arg: string): string {
  return `"${arg.replaceAll('"', '""')}"`;
}

interface RunResult { code: number | null; stdout: string; stderr: string }

const TIMEOUT_MS = Number(process.env.DHV_FORMAT_TIMEOUT_MS) > 0 ? Number(process.env.DHV_FORMAT_TIMEOUT_MS) : 120_000;

function run(cmd: string, args: string[], opts: { cwd: string; stdin?: Buffer }): Promise<RunResult> {
  return new Promise((resolve, reject) => {
    const batch = /\.(cmd|bat)$/i.test(cmd);
    const child = batch
      ? spawn(process.env.ComSpec || 'cmd.exe', ['/d', '/s', '/c', `"${cmd}" ${args.map(quoteCmd).join(' ')}`], {
        cwd: opts.cwd, windowsVerbatimArguments: true, stdio: ['pipe', 'pipe', 'pipe'],
      })
      : spawn(cmd, args, { cwd: opts.cwd, stdio: ['pipe', 'pipe', 'pipe'] });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    const timer = setTimeout(() => { child.kill(); reject(new Error(`${path.basename(cmd)} 超时（>${TIMEOUT_MS} ms）`)); }, TIMEOUT_MS);
    child.stdout.on('data', (d: Buffer) => { out.push(d); });
    child.stderr.on('data', (d: Buffer) => { err.push(d); });
    child.on('error', (e) => { clearTimeout(timer); reject(e); });
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({ code, stdout: Buffer.concat(out).toString('utf-8'), stderr: Buffer.concat(err).toString('utf-8') });
    });
    if (opts.stdin) child.stdin.end(opts.stdin);
    else child.stdin.end();
  });
}

/** 诊断摘要（完整输出进不了 manifest，只留可定位的前几行） */
function excerpt(text: string): string {
  const lines = text.trim().split('\n').filter((l) => l.trim().length > 0);
  return lines.slice(0, 4).join(' | ').slice(0, 400);
}

/** 围栏标记行指纹：sync 协议依赖这些行逐行存在 */
function fenceCounts(text: string): number[] {
  return ['@dhv:generated', '@dhv:source-map:', '@dhv:hsl-mirror', '@dhv:end-source-map']
    .map((m) => text.split('\n').filter((l) => l.includes(m)).length);
}

function sameFence(a: number[], b: number[]): boolean {
  return a.length === b.length && a.every((n, i) => n === b[i]);
}

export async function formatFile(
  absPath: string,
  lang: string,
  table: Map<string, FormatterSpec>,
): Promise<FormatOutcome> {
  const spec = table.get(lang);
  if (!spec || spec.mode === 'none') return { status: 'none', tool: spec?.tool ?? '—' };
  const toolsRoot = process.env.HSL_HQ_TOOLS;
  // {repo} = 仓库根（formatters.tsv 里需要仓库内资源时用，如 prettier 的 XML 插件）
  const repoRoot = path.resolve(import.meta.dir, '..', '..', '..', '..');
  const argv = spec.argv.map((a) => a
    .replaceAll('{tools}', toolsRoot ?? '{tools}')
    .replaceAll('{repo}', repoRoot));
  if (argv.some((a) => a.includes('{tools}'))) {
    return { status: 'missing', tool: spec.tool, detail: '未设置环境变量 HSL_HQ_TOOLS（jar / phar 所在根目录）' };
  }
  const progs = argv[0]!.split('|');
  let prog: string | null = null;
  for (const p of progs) {
    prog = findProgram(p);
    if (prog) break;
  }
  if (!prog) return { status: 'missing', tool: spec.tool, detail: `PATH 上未找到 ${progs.join(' / ')}` };
  const args = argv.slice(1).map((a) => a.replaceAll('{file}', absPath));
  const before = fs.readFileSync(absPath);
  const beforeText = before.toString('utf-8');
  const cwd = path.dirname(absPath);
  try {
    let afterText: string;
    if (spec.mode === 'inplace') {
      const r = await run(prog, args, { cwd });
      if (r.code !== 0) return { status: 'error', tool: spec.tool, detail: excerpt(r.stderr || r.stdout) };
      afterText = fs.readFileSync(absPath, 'utf-8');
    } else {
      const r = await run(prog, args, { cwd, stdin: before });
      if (r.code !== 0) return { status: 'error', tool: spec.tool, detail: excerpt(r.stderr || r.stdout) };
      afterText = r.stdout.replace(/\r\n/g, '\n');
      if (!afterText.trim()) return { status: 'error', tool: spec.tool, detail: '格式化器无输出' };
      if (afterText !== beforeText) fs.writeFileSync(absPath, afterText, 'utf-8');
    }
    if (!sameFence(fenceCounts(beforeText), fenceCounts(afterText))) {
      fs.writeFileSync(absPath, before);
      return { status: 'error', tool: spec.tool, detail: '格式化器破坏了 @dhv: 围栏标记（已回滚原文件）' };
    }
    return { status: afterText === beforeText ? 'unchanged' : 'formatted', tool: spec.tool };
  } catch (err) {
    fs.writeFileSync(absPath, before);
    return { status: 'error', tool: spec.tool, detail: ((err as Error).message || '').slice(0, 400) };
  }
}

/**
 * 批量格式化（有界并发：各语言的格式化器互不相干，JVM 类工具冷启动慢）。
 * mode = off 时直接返回空表。
 */
export async function formatAll(
  files: { abs: string; lang: string }[],
  mode: FormatMode,
  concurrency = 4,
): Promise<Map<string, FormatOutcome>> {
  const results = new Map<string, FormatOutcome>();
  if (mode === 'off') return results;
  const table = loadFormatterTable();
  let next = 0;
  const worker = async (): Promise<void> => {
    while (next < files.length) {
      const f = files[next++]!;
      results.set(f.abs, await formatFile(f.abs, f.lang, table));
    }
  };
  await Promise.all(Array.from({ length: Math.min(concurrency, files.length) }, worker));
  return results;
}

/** required 模式的失败条件：missing 或 error（none = 该语言没有单文件格式化器，不算失败） */
export function formatFailed(o: FormatOutcome | undefined): boolean {
  return o?.status === 'missing' || o?.status === 'error';
}
