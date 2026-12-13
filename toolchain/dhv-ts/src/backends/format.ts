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
  /** 格式化之后的收尾步（可选；表里以 `post=` 开头的单元格，空白分词）。只许做与排版口径
   *  绑定的机械清理 —— 如 python：ruff format 把可折行的长代码行折掉后，生成器按格式化前
   *  文本加的 E501 文件级豁免可能已不再需要，交给 ruff 自己的 RUF100 修复回收（以 ruff 的
   *  计量为准，这里不重实现行宽算法） */
  post: string[];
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
    const cells = line
      .split('\t')
      .map((c) => c.trim())
      .filter((c) => c.length > 0);
    const [lang, mode, tool, ...rest] = cells;
    // argv 与收尾步（post=…）同在一行：按单元格前缀分流
    const post = rest
      .filter((c) => c.startsWith('post='))
      .flatMap((c) => c.slice(5).trim().split(/\s+/));
    const argv = rest.filter((c) => !c.startsWith('post='));
    if (!lang || !mode || !tool || !MODES.has(mode) || (mode !== 'none' && argv.length === 0)) {
      throw new Error(`formatters.tsv 第 ${idx + 1} 行无法解析：${line.slice(0, 80)}`);
    }
    if (table.has(lang))
      throw new Error(`formatters.tsv：语言 ${lang} 重复出现（第 ${idx + 1} 行）`);
    table.set(lang, { lang, mode: mode as FormatterSpec['mode'], tool, argv, post });
  });
  return table;
}

/** 在 PATH（其次 toolchain/node_modules/.bin）上定位可执行文件；null = 未安装 */
function findProgram(name: string): string | null {
  const hit = Bun.which(name);
  if (hit) return hit;
  const roots = process.env.HSL_NODE_BIN
    ? [
        process.env.HSL_NODE_BIN,
        path.resolve(import.meta.dir, '..', '..', '..', 'node_modules', '.bin'),
      ]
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

interface RunResult {
  code: number | null;
  stdout: string;
  stderr: string;
}

const TIMEOUT_MS =
  Number(process.env.DHV_FORMAT_TIMEOUT_MS) > 0
    ? Number(process.env.DHV_FORMAT_TIMEOUT_MS)
    : 120_000;

function run(
  cmd: string,
  args: string[],
  opts: { cwd: string; stdin?: Buffer },
): Promise<RunResult> {
  return new Promise((resolve, reject) => {
    const batch = /\.(cmd|bat)$/i.test(cmd);
    // 整条命令外再包一层引号：cmd 的 /s 规则会剥掉首尾两个引号 —— 不包的话剩下的是
    // `D:\x\rubocop.bat" "--autocorrect" "D:\y\a.rb`，垫片根本起不来
    // （rubocop / mix / erlfmt / perltidy 的 Windows 垫片实测：此前这条路径只走过
    // bun 生成的 .exe，从未被真正的批处理执行过）
    const batchLine = `""${cmd}" ${args.map(quoteCmd).join(' ')}"`;
    // 批处理垫片必须经 cmd.exe 转发：ComSpec 只接受「绝对路径且确实存在」的取值，
    // 否则退回 System32 下的 cmd.exe —— 不让环境变量把启动程序指到任意位置
    const comspec = process.env.ComSpec ?? '';
    const shell =
      path.isAbsolute(comspec) && fs.existsSync(comspec)
        ? comspec
        : path.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'cmd.exe');
    const child = batch
      ? spawn(shell, ['/d', '/s', '/c', batchLine], {
          cwd: opts.cwd,
          windowsVerbatimArguments: true,
          stdio: ['pipe', 'pipe', 'pipe'],
        })
      : spawn(cmd, args, { cwd: opts.cwd, stdio: ['pipe', 'pipe', 'pipe'] });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`${path.basename(cmd)} 超时（>${TIMEOUT_MS} ms）`));
    }, TIMEOUT_MS);
    child.stdout.on('data', (d: Buffer) => {
      out.push(d);
    });
    child.stderr.on('data', (d: Buffer) => {
      err.push(d);
    });
    child.on('error', (e) => {
      clearTimeout(timer);
      reject(e);
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({
        code,
        stdout: Buffer.concat(out).toString('utf-8'),
        stderr: Buffer.concat(err).toString('utf-8'),
      });
    });
    if (opts.stdin) child.stdin.end(opts.stdin);
    else child.stdin.end();
  });
}

/** 诊断摘要（完整输出进不了 manifest，只留可定位的前几行） */
function excerpt(text: string): string {
  const lines = text
    .trim()
    .split('\n')
    .filter((l) => l.trim().length > 0);
  return lines.slice(0, 4).join(' | ').slice(0, 400);
}

/** 围栏标记行指纹：sync 协议依赖这些行逐行存在 */
function fenceCounts(text: string): number[] {
  return ['@dhv:generated', '@dhv:source-map:', '@dhv:hsl-mirror', '@dhv:end-source-map'].map(
    (m) => text.split('\n').filter((l) => l.includes(m)).length,
  );
}

function sameFence(a: number[], b: number[]): boolean {
  return a.length === b.length && a.every((n, i) => n === b[i]);
}

/** 占位符展开 + 程序定位。needTools = 命令引用 {tools} 但未设置 HSL_HQ_TOOLS；prog = null = PATH 上没有 */
function expand(
  argv: string[],
  absPath: string,
): { prog: string | null; args: string[]; needTools: boolean } {
  const toolsRoot = process.env.HSL_HQ_TOOLS;
  // {repo} = 仓库根（formatters.tsv 里需要仓库内资源时用，如 prettier 的 XML 插件）
  const repoRoot = path.resolve(import.meta.dir, '..', '..', '..', '..');
  const expanded = argv.map((a) =>
    a.replaceAll('{tools}', toolsRoot ?? '{tools}').replaceAll('{repo}', repoRoot),
  );
  const progs = expanded[0]!.split('|');
  let prog: string | null = null;
  for (const p of progs) {
    prog = findProgram(p);
    if (prog) break;
  }
  return {
    prog,
    args: expanded.slice(1).map((a) => a.replaceAll('{file}', absPath)),
    needTools: expanded.some((a) => a.includes('{tools}')),
  };
}

export async function formatFile(
  absPath: string,
  lang: string,
  table: Map<string, FormatterSpec>,
): Promise<FormatOutcome> {
  const spec = table.get(lang);
  if (!spec || spec.mode === 'none') return { status: 'none', tool: spec?.tool ?? '—' };
  const main = expand(spec.argv, absPath);
  if (main.needTools) {
    return {
      status: 'missing',
      tool: spec.tool,
      detail: '未设置环境变量 HSL_HQ_TOOLS（jar / phar 所在根目录）',
    };
  }
  if (!main.prog)
    return {
      status: 'missing',
      tool: spec.tool,
      detail: `PATH 上未找到 ${spec.argv[0]!.split('|').join(' / ')}`,
    };
  const before = fs.readFileSync(absPath);
  const beforeText = before.toString('utf-8');
  const cwd = path.dirname(absPath);
  try {
    let afterText: string;
    if (spec.mode === 'inplace') {
      const r = await run(main.prog, main.args, { cwd });
      if (r.code !== 0) {
        fs.writeFileSync(absPath, before); // 工具中途失败可能已改写文件：恢复原样，不留下半格式化产物
        return { status: 'error', tool: spec.tool, detail: excerpt(r.stderr || r.stdout) };
      }
      afterText = fs.readFileSync(absPath, 'utf-8');
    } else {
      const r = await run(main.prog, main.args, { cwd, stdin: before });
      if (r.code !== 0)
        return { status: 'error', tool: spec.tool, detail: excerpt(r.stderr || r.stdout) };
      afterText = r.stdout.replace(/\r\n/g, '\n');
      if (!afterText.trim()) return { status: 'error', tool: spec.tool, detail: '格式化器无输出' };
      // BOM 保留：stdin 模式的格式化器（Invoke-Formatter / R styler …）输出不带 BOM，
      // 而 PowerShell 5.1 靠 BOM 判定 UTF-8（中文注释变乱码 / PSUseBOMForUnicodeEncodedFile）
      if (beforeText.charCodeAt(0) === 0xfeff && afterText.charCodeAt(0) !== 0xfeff) {
        afterText = `\uFEFF${afterText}`;
      }
      if (afterText !== beforeText) fs.writeFileSync(absPath, afterText, 'utf-8');
    }
    if (spec.post.length > 0) {
      // 收尾步与格式化器同源（同一工具链）：缺席同样如实记 missing
      const post = expand(spec.post, absPath);
      if (post.needTools) {
        fs.writeFileSync(absPath, before);
        return {
          status: 'missing',
          tool: spec.tool,
          detail: '未设置环境变量 HSL_HQ_TOOLS（jar / phar 所在根目录）',
        };
      }
      if (!post.prog) {
        fs.writeFileSync(absPath, before);
        return {
          status: 'missing',
          tool: spec.tool,
          detail: `PATH 上未找到 ${spec.post[0]!.split('|').join(' / ')}（收尾步）`,
        };
      }
      const r = await run(post.prog, post.args, { cwd });
      if (r.code !== 0) {
        fs.writeFileSync(absPath, before);
        return {
          status: 'error',
          tool: spec.tool,
          detail: `收尾步失败：${excerpt(r.stderr || r.stdout)}`,
        };
      }
      afterText = fs.readFileSync(absPath, 'utf-8');
    }
    if (!sameFence(fenceCounts(beforeText), fenceCounts(afterText))) {
      fs.writeFileSync(absPath, before);
      return {
        status: 'error',
        tool: spec.tool,
        detail: '格式化器破坏了 @dhv: 围栏标记（已回滚原文件）',
      };
    }
    return { status: afterText === beforeText ? 'unchanged' : 'formatted', tool: spec.tool };
  } catch (err) {
    fs.writeFileSync(absPath, before);
    return {
      status: 'error',
      tool: spec.tool,
      detail: ((err as Error).message || '').slice(0, 400),
    };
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
