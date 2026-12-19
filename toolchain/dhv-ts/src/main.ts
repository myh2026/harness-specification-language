#!/usr/bin/env bun
// ============================================================================
// dhv-ts/src/main.ts — CLI 入口
// ----------------------------------------------------------------------------
// 用法：
//   bun dhv-ts/src/main.ts check   <entry.hsl>
//   bun dhv-ts/src/main.ts run     <entry.hsl> [options]
//   bun dhv-ts/src/main.ts emit    <entry.hsl> --out DIR
//   bun dhv-ts/src/main.ts targets
//   bun dhv-ts/src/main.ts sync    <generated-file> [--root DIR]
//   bun dhv-ts/src/main.ts watch   <entry.hsl> --out DIR
// ============================================================================

import * as fs from 'node:fs';
import * as path from 'node:path';
import { loadProgram, LinkError, parseHslFile } from './linker';
import { LexError } from './lexer';
import { Interp } from './interp';
import { Host } from './host';
import { checkProgram, formatDiags } from './checker';
import { isEnum, display, debug } from './values';
import { LANGS, STATIC_LANGS } from './backends/registry';
import { emitProgram, type EmittedFile } from './backends/emit';
import { type FormatMode, type FormatOutcome, formatFailed } from './backends/format';
import { syncFile } from './backends/sync';
import { VERSION } from './version';

interface CliArgs {
  cmd: string;
  entry?: string;
  workspace: string;
  task: string;
  model: string;
  fixture?: string;
  temperature: number;
  maxTurns: number;
  maxBashCalls: number;
  maxOutputChars: number;
  allow: string[];
  scale: string;
  scaleExplicit?: boolean;
  out?: string;
  quiet: boolean;
  root?: string;
  noValidate?: boolean;
  format?: FormatMode;
}

const FORMAT_MODES: readonly FormatMode[] = ['auto', 'off', 'required'];

function parseArgs(argv: string[]): CliArgs {
  const args: CliArgs = {
    cmd: 'help',
    workspace: process.cwd(),
    task: '',
    model: 'scripted',
    temperature: 0.2,
    maxTurns: 24,
    maxBashCalls: 12,
    maxOutputChars: 4000,
    allow: ['bun', 'node', 'ls', 'cat', 'grep', 'diff'],
    scale: 'microkernel',
    quiet: false,
  };
  const rest: string[] = [];
  let i = 0;
  while (i < argv.length) {
    const a = argv[i]!;
    switch (a) {
      case 'check':
      case 'run':
      case 'emit':
      case 'help':
      case 'targets':
      case 'sync':
      case 'watch':
      case 'version':
        args.cmd = a;
        break;
      case '--version':
      case '-V':
        args.cmd = 'version';
        break;
      case '--workspace':
        args.workspace = path.resolve(argv[++i]!);
        break;
      case '--task':
        args.task = argv[++i]!;
        break;
      case '--model':
        args.model = argv[++i]!;
        break;
      case '--temperature':
        args.temperature = parseFloat(argv[++i]!);
        break;
      case '--fixture':
        args.fixture = path.resolve(argv[++i]!);
        break;
      case '--max-turns':
        args.maxTurns = parseInt(argv[++i]!, 10);
        break;
      case '--max-bash':
        args.maxBashCalls = parseInt(argv[++i]!, 10);
        break;
      case '--max-output':
        args.maxOutputChars = parseInt(argv[++i]!, 10);
        break;
      case '--allow':
        args.allow = argv[++i]!.split(',')
          .map((s) => s.trim())
          .filter(Boolean);
        break;
      case '--scale':
        args.scale = argv[++i]!;
        args.scaleExplicit = true;
        break;
      case '--out':
        args.out = path.resolve(argv[++i]!);
        break;
      case '--root':
        args.root = path.resolve(argv[++i]!);
        break;
      case '--quiet':
        args.quiet = true;
        break;
      case '--no-validate':
        args.noValidate = true;
        break;
      case '--format': {
        const v = argv[++i] as FormatMode;
        if (!FORMAT_MODES.includes(v))
          throw new Error(`--format 只接受 ${FORMAT_MODES.join(' | ')}，收到 "${v}"`);
        args.format = v;
        break;
      }
      case '--no-format':
        args.format = 'off';
        break;
      case '--help':
      case '-h':
        args.cmd = 'help';
        break;
      default:
        if (a.startsWith('--')) {
          throw new Error(`未知参数 ${a}`);
        }
        rest.push(a);
    }
    i++;
  }
  if (rest.length > 0) args.entry = path.resolve(rest[0]!);
  return args;
}

function banner(_args: CliArgs): string {
  return [
    '',
    '  ┌─────────────────────────────────────────────────┐',
    '  │  dhv-ts — HSL 参考解释器          v' + VERSION.padEnd(6) + '        │',
    '  │  Harness Specification Language · BNF v1.5.0    │',
    '  │  38 后端：32 编程语言 + 6 静态格式               │',
    '  └─────────────────────────────────────────────────┘',
    '',
  ].join('\n');
}

function usage(): void {
  console.log(banner({ cmd: 'help' } as CliArgs));
  console.log(`用法：
  bun dhv-ts/src/main.ts check <entry.hsl>
      静态检查（S/G/P/N 规则 + 模块链接）

  bun dhv-ts/src/main.ts run <entry.hsl> [options]
      解释执行（入口 = 入口文件里名为 main 的 fn —— 无需 export，BNF v1.3 §R-1；
      main 返回 Result 时：Err → stderr 一行 + 退出码 1，Ok → 退出码 0）

  bun dhv-ts/src/main.ts emit <entry.hsl> --out DIR [--scale MODE] [--no-validate] [--format auto|off|required]
      投射工程仓库：38 后端代码生成 + 静态资源 + manifest.json
      代码目标：struct/enum/trait/impl/fn/graph → 真实目标语言声明 + @dhv:source-map 围栏
      静态目标：block/static → yaml/md/json/toml/ini/xml（{{}} 插值渲染）
      --no-validate：跳过目标语言交叉语法校验
      --format：生成后调用各语言的官方格式化器（ruff format / prettier / rustfmt / gofmt …，
                表见 src/backends/formatters.tsv）
          auto      默认：PATH 上找得到就格式化，找不到在 manifest 如实记 missing
          required  找不到 = 失败（exit 1）—— CI / 矩阵门禁用
          off       不格式化（--no-format 同义）

  bun dhv-ts/src/main.ts targets
      列出全部 38 个后端语言（tier / 能力级 / 扩展名）

  bun dhv-ts/src/main.ts sync <generated-file> [--root DIR]
      双向工程：读取生成文件中 @dhv:source-map 围栏的 HSL 镜像，
      若与 .hsl 源码不同则回写（回写后重新解析校验，失败即回滚）

  bun dhv-ts/src/main.ts watch <entry.hsl> --out DIR
      监听 .hsl 源变化 → 自动 check + emit（总纲 §6 File Watcher）

  bun dhv-ts/src/main.ts --version（或 version / -V）
      单行版本：dhv-ts <版本号>（与 package.json / dhv 的 Cargo.toml / IDE 扩展同号）

options:
  --workspace DIR     Agent 工作区（默认 cwd；路径监狱限制）
  --task TEXT         任务描述
  --model NAME        scripted（确定性剧本）| deepseek（真实 LLM）
  --temperature F     采样温度（默认 0.2）
  --fixture FILE      剧本 JSON（scripted 模式）
  --max-turns N       主循环轮数上限（默认 24）
  --max-bash N        bash 调用上限（默认 12）
  --max-output N      工具输出截断字符数（默认 4000）
  --allow a,b,c       shell 首词白名单（默认 bun,node,ls,cat,grep,diff）
  --scale MODE        microkernel | monolith
  --out DIR           产物目录（默认 .hsl-runs/<timestamp>）
  --quiet             静默轨迹
`);
}

async function cmdCheck(args: CliArgs): Promise<number> {
  if (!args.entry) {
    usage();
    return 2;
  }
  try {
    const program = loadProgram(args.entry);
    const diags = checkProgram(program);
    console.log(formatDiags(diags));
    if (diags.length === 0) console.log(`✓ ${program.order.length} 个模块全部通过检查`);
    return diags.some((d) => d.severity === 'error') ? 1 : 0;
  } catch (err) {
    // v0.2.68 L-12（issue #18）：\u{...} 词法域违例带专用码（与 dhv 同码同层）；
    // 其余 LexError 维持通用 E-0（对应 rust 通用 E0001）。
    const code = err instanceof LexError && err.code ? err.code : 'E-0';
    console.error(`error[${code}]: ${(err as Error).message}`);
    return 1;
  }
}

/**
 * 校验结果标签：经宿主工具链真实校验 → 语法✓；括号平衡启发式 / 原样搬运（embedded）
 * 如实标注，不冒充「语法✓」（此前 214 个产物全标语法✓，其中 183 个只查了括号配对）。
 */
function validationLabel(v: EmittedFile['validation']): {
  text: string;
  kind: 'tool' | 'heuristic' | 'none' | 'fail';
} {
  if (!v.ok)
    return {
      text: ` · 语法✗ ${v.tool}${v.detail ? '：' + v.detail.slice(0, 120) : ''}`,
      kind: 'fail',
    };
  if (v.tool === 'heuristic:balanced')
    return { text: ' · 括号平衡✓（未做语法校验）', kind: 'heuristic' };
  if (v.tool === 'embedded' || v.tool === 'none') return { text: ' · 未校验', kind: 'none' };
  return { text: ` · 语法✓ ${v.tool}`, kind: 'tool' };
}

async function cmdEmit(args: CliArgs): Promise<number> {
  if (!args.entry || !args.out) {
    usage();
    return 2;
  }
  const t0 = Date.now();
  const program = loadProgram(args.entry);
  const report = await emitProgram(program, args.out, {
    scale: args.scaleExplicit ? args.scale : undefined,
    validate: !args.noValidate,
    format: args.format ?? 'auto',
  });
  const entryScale = program.files.get(program.entry)?.scale?.mode;
  const scale = report.scale;
  console.log(
    `\n投射模式：scale = ${scale}${entryScale ? '' : '（未声明，默认）'} · 入口 ${path.basename(program.entry)}`,
  );
  const tally = { tool: 0, heuristic: 0, none: 0, fail: 0 };
  // 格式化计数（auto 下 missing 不是失败；required 下由 formatFailed 决定退出码）
  const fmt: Record<FormatOutcome['status'], number> = {
    formatted: 0,
    unchanged: 0,
    missing: 0,
    error: 0,
    none: 0,
    off: 0,
  };
  for (const f of report.files) {
    const v = validationLabel(f.validation);
    tally[v.kind]++;
    fmt[f.format.status]++;
    const fb = f.contract_fallbacks ? `（${f.contract_fallbacks.join(', ')} 回退 contract）` : '';
    console.log(
      `  ${f.path.padEnd(34)} ${f.lang.padEnd(12)} ${f.tier.padEnd(9)} ${String(f.bytes).padStart(7)} B  ← ${f.items.join(', ')}${fb}${v.text}${formatLabel(f.format)}`,
    );
  }
  for (const w of report.warnings) console.log(`  ⚠ ${w}`);
  // 非告警提示（如未投射到该后端的 impl 块）：如实可见，不计入退出码
  for (const n of report.notices) console.log(`  ℹ ${n}`);
  const parts = [`${tally.tool} 个通过语法校验`];
  if (tally.heuristic > 0) parts.push(`${tally.heuristic} 个仅括号平衡检查`);
  if (tally.none > 0) parts.push(`${tally.none} 个未校验`);
  if (tally.fail > 0) parts.push(`${tally.fail} 个语法失败`);
  const formatMode = args.format ?? 'auto';
  if (formatMode !== 'off') {
    const done = fmt.formatted + fmt.unchanged;
    const fps: string[] = [`${done} 个经官方格式化器`];
    if (fmt.formatted > 0) fps.push(`其中 ${fmt.formatted} 个被改写`);
    if (fmt.missing > 0) fps.push(`${fmt.missing} 个格式化器缺席`);
    if (fmt.none > 0) fps.push(`${fmt.none} 个无单文件格式化器`);
    if (fmt.error > 0) fps.push(`${fmt.error} 个格式化出错`);
    parts.push(fps.join(' · '));
  }
  const formatBad = report.files.filter((f) => formatFailed(f.format));
  const mark =
    report.files.some((f) => !f.validation.ok) ||
    report.warnings.length > 0 ||
    (formatMode === 'required' && formatBad.length > 0)
      ? '✗'
      : '✓';
  console.log(
    `\n${mark} emit 完成（--format ${formatMode}）：${report.files.length} 个文件（${parts.join(' · ')}）+ manifest.json → ${args.out}（${Date.now() - t0} ms）`,
  );
  if (formatMode === 'required' && formatBad.length > 0) {
    for (const f of formatBad)
      console.error(
        `  ✗ 格式化 ${f.format.status}：${f.path} · ${f.format.tool}${f.format.detail ? `：${f.format.detail}` : ''}`,
      );
    return 1;
  }
  if (report.warnings.length > 0) return 1;
  return report.files.some((f) => !f.validation.ok) ? 1 : 0;
}

/** 格式化结果标签（与 validationLabel 同风格：工具真跑过 / 如实标注，不冒充） */
function formatLabel(f: FormatOutcome): string {
  switch (f.status) {
    case 'formatted':
      return ` · 格式✓ ${f.tool}（已改写）`;
    case 'unchanged':
      return ` · 格式✓ ${f.tool}`;
    case 'missing':
      return ` · 未格式化（缺 ${f.tool}${f.detail && !f.detail.startsWith('PATH') ? `：${f.detail}` : ''}）`;
    case 'error':
      return ` · 格式✗ ${f.tool}${f.detail ? `：${f.detail.slice(0, 100)}` : ''}`;
    case 'none':
      return '';
    case 'off':
      return '';
  }
}

async function cmdTargets(): Promise<number> {
  console.log(banner({ cmd: 'help' } as CliArgs));
  console.log(
    `后端语言注册表（BNF v1.5 §5.2）—— ${LANGS.length} 编程语言 + ${STATIC_LANGS.length} 静态格式\n`,
  );
  const tiers: [string, string, typeof LANGS][] = [
    ['Tier 1', 'Harness 核心（活体/语句子集翻译优先）', LANGS.filter((l) => l.tier === 1)],
    ['Tier 2', '脚本与动态', LANGS.filter((l) => l.tier === 2)],
    ['Tier 3', '函数式', LANGS.filter((l) => l.tier === 3)],
    ['Tier 4', '系统与现代', LANGS.filter((l) => l.tier === 4)],
    ['Static', '静态资源格式', STATIC_LANGS as unknown as typeof LANGS],
  ];
  for (const [label, desc, langs] of tiers) {
    console.log(`  ${label} · ${desc}`);
    for (const l of langs) {
      const cap =
        l.body === 'full'
          ? 'full 活体翻译'
          : l.body === 'logic'
            ? 'logic 语句子集'
            : l.body === 'raw'
              ? '原文+插值'
              : 'contract 类型契约';
      const extra = [
        l.nativeRuntime ? 'native 可执行' : '',
        l.validateWith ? `语法校验:${l.validateWith}` : '',
        l.projectsImpl ? 'impl 方法可投射' : '',
      ]
        .filter(Boolean)
        .join(' · ');
      console.log(
        `    ${l.id.padEnd(13)} ${l.name.padEnd(13)} ${l.ext.padEnd(5)} ${cap.padEnd(14)}${extra ? '  ' + extra : ''}${l.note ? '  — ' + l.note : ''}`,
      );
    }
    console.log('');
  }
  console.log(
    `  project { Item -> "path${path.sep}file.ext" : <lang-id> } 中的 <lang-id> 取 id 列。`,
  );
  console.log(
    `  别名：ts→typescript · js→javascript · py→python · md→markdown · yml→yaml · c++→cpp · sh/bash→bash`,
  );
  return 0;
}

async function cmdSync(args: CliArgs): Promise<number> {
  if (!args.entry) {
    usage();
    return 2;
  }
  const root = args.root ?? path.dirname(path.resolve(args.entry));
  const t0 = Date.now();
  const result = syncFile(args.entry, root);
  console.log(`\n${result.file}`);
  console.log(
    `  围栏：${result.blocks.length} 个 · 回写：${result.written.length} 处 · 错误：${result.errors.length} 个（${Date.now() - t0} ms）`,
  );
  for (const b of result.blocks) {
    const changed = result.written.some((w) => w.module === b.module && w.block === b.block);
    console.log(
      `    ${changed ? '↩ 回写' : '  无变化'} ${b.module}:${b.line} block:${b.block}（镜像 ${b.mirror.length} 行）`,
    );
  }
  for (const e of result.errors) console.log(`    ✗ ${e}`);
  if (result.written.length > 0) {
    console.log(`\n✓ 已回写 ${result.written.length} 处 HSL 源码 —— 运行 emit 重新生成活体翻译区`);
  }
  return result.errors.length > 0 ? 1 : 0;
}

async function cmdWatch(args: CliArgs): Promise<number> {
  if (!args.entry || !args.out) {
    usage();
    return 2;
  }
  console.log(banner(args));
  console.log(`  watch 模式（总纲 §6 File Watcher）`);
  console.log(`  入口    ${args.entry}`);
  console.log(`  产物    ${args.out}`);
  console.log(`  监听 .hsl 变化 → check + emit；Ctrl-C 退出\n`);

  const runOnce = async (reason: string): Promise<void> => {
    const t0 = Date.now();
    try {
      const program = loadProgram(args.entry!);
      const diags = checkProgram(program);
      const errs = diags.filter((d) => d.severity === 'error');
      if (errs.length > 0) {
        console.log(
          `\n[${new Date().toLocaleTimeString()}] ${reason} → check 失败（${errs.length} errors，不 emit）`,
        );
        console.log(formatDiags(errs).split('\n').slice(0, 12).join('\n'));
        return;
      }
      const report = await emitProgram(program, args.out!, { validate: false });
      console.log(
        `\n[${new Date().toLocaleTimeString()}] ${reason} → check ✓ · emit ${report.files.length} 文件（${Date.now() - t0} ms）`,
      );
    } catch (err) {
      console.log(
        `\n[${new Date().toLocaleTimeString()}] ${reason} → 失败：${(err as Error).message}`,
      );
    }
  };

  await runOnce('初始');
  // 收集所有依赖的 .hsl 文件
  const watchFiles = new Set<string>();
  const collect = (entry: string): void => {
    const abs = path.resolve(entry);
    if (watchFiles.has(abs)) return;
    watchFiles.add(abs);
    try {
      const ast = parseHslFile(abs);
      for (const item of ast.items) {
        if (item.kind === 'import') collect(path.resolve(path.dirname(abs), item.path));
      }
    } catch {
      /* 解析失败忽略 */
    }
  };
  collect(args.entry);
  let timer: ReturnType<typeof setTimeout> | null = null;
  const watchers = [...watchFiles].map((f) =>
    fs.watch(f, () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        void runOnce(`变更 ${path.basename(f)}`);
      }, 250);
    }),
  );
  console.log(`\n  监听 ${watchFiles.size} 个 .hsl 文件中…`);
  await new Promise(() => {
    /* 永续 */
  });
  void watchers;
  return 0;
}

async function cmdRun(args: CliArgs): Promise<number> {
  if (!args.entry) {
    usage();
    return 2;
  }
  const outdir =
    args.out ??
    path.resolve(process.cwd(), '.hsl-runs', new Date().toISOString().replace(/[:.]/g, '-'));
  fs.mkdirSync(outdir, { recursive: true });

  const host = new Host({
    workspace: args.workspace,
    task: args.task,
    model: args.model,
    fixturePath: args.fixture,
    temperature: args.temperature,
    maxTurns: args.maxTurns,
    maxBashCalls: args.maxBashCalls,
    maxOutputChars: args.maxOutputChars,
    allow: args.allow,
    scale: args.scale,
    outdir,
    quiet: args.quiet,
  });

  const interp = new Interp({
    hostApi: host.api,
    stdout: (line) => process.stdout.write(line + '\n'),
    stderr: (line) => process.stderr.write(line + '\n'),
    scale: args.scale,
  });

  if (!args.quiet) {
    console.log(banner(args));
    console.log(`  入口      ${path.relative(process.cwd(), args.entry)}`);
    console.log(
      `  模型      ${args.model}${args.fixture ? '（剧本 ' + path.basename(args.fixture) + '）' : ''}`,
    );
    console.log(`  工作区    ${args.workspace}`);
    console.log(`  任务      ${args.task || '(未指定)'}`);
    console.log(
      `  尺度      ${args.scale}（G6：${args.scale === 'microkernel' ? '边事件 → 事件总线' : '边事件 → 直接调用轨迹'}）`,
    );
    console.log(`  产物目录  ${outdir}`);
    console.log('');
  }

  try {
    const program = loadProgram(args.entry);
    for (const f of program.order) interp.addModule(f, program.files.get(f)!);
    await interp.linkProgram();

    // 入口约定：入口文件中名为 main 的 fn（入口文件自身可见即可，无需 export）
    const entryAst = program.files.get(program.entry)!;
    const mainItem = entryAst.items.find((it) => it.kind === 'fn' && it.fn.name === 'main');
    if (!mainItem || mainItem.kind !== 'fn') {
      throw new Error(`入口文件没有 fn main()（运行约定：BNF v1.3 §R-1）`);
    }
    host.emit('run_start', {
      entry: args.entry,
      model: args.model,
      task: args.task,
      scale: args.scale,
    });
    const t0 = Date.now();
    const result = await interp.callFn(mainItem.fn, [], program.entry);
    const elapsed = Date.now() - t0;
    host.emit('run_end', { elapsed_ms: elapsed, ok: !isErrResult(result) });

    if (isErrResult(result)) {
      const errPayload = (result as { payload?: { tuple?: unknown[] } })?.payload?.tuple?.[0];
      console.error(`\n✗ harness 返回 Err：${displayErr(errPayload)}`);
      host.flushArtifacts();
      writeRunJson(outdir, {
        ok: false,
        error: displayErr(errPayload),
        elapsed_ms: elapsed,
        model: args.model,
        task: args.task,
      });
      printArtifacts(outdir);
      return 1;
    }
    const okPayload = (result as { payload?: { tuple?: unknown[] } })?.payload?.tuple?.[0];
    console.log(`\n✓ harness 返回 Ok（${elapsed} ms）`);
    if (okPayload !== undefined) {
      console.log(
        debug(okPayload).length > 2000 ? debug(okPayload).slice(0, 2000) + ' …' : debug(okPayload),
      );
    }
    host.flushArtifacts();
    writeRunJson(outdir, {
      ok: true,
      elapsed_ms: elapsed,
      model: args.model,
      task: args.task,
      events: host.events.length,
    });
    printArtifacts(outdir);
    return 0;
  } catch (err) {
    const e = err as Error;
    console.error(`\n✗ 运行期错误：${e.message}`);
    if (process.env.HSL_DEBUG) console.error(e.stack);
    host.emit('run_panic', { message: e.message });
    host.flushArtifacts();
    writeRunJson(outdir, { ok: false, panic: e.message, model: args.model, task: args.task });
    printArtifacts(outdir);
    return 1;
  }
}

function isErrResult(v: unknown): boolean {
  return isEnum(v) && v.__enum === 'Result' && v.variant === 'Err';
}

function displayErr(e: unknown): string {
  if (e === null || e === undefined) return '(unit)';
  if (typeof e === 'object' && '__struct' in (e as object)) {
    const s = e as { __struct: string; message?: unknown; kind?: unknown };
    if (s.message !== undefined)
      return `${s.__struct} { kind: ${display(s.kind)}, message: ${display(s.message)} }`;
  }
  return display(e);
}

/**
 * 运行产物清单：只列产物目录里真实存在的文件。此前写死「report.md · transcript.jsonl ·
 * events.jsonl · run.json」—— 运行时自己写的只有 events.jsonl 与 run.json，另外两个是
 * 示例程序经 $host.artifacts 写出来的（sentry/docs/RUNTIME-NOTES.md 实录：「是愿景不是清单」）。
 */
function printArtifacts(outdir: string): void {
  let files: string[] = [];
  try {
    files = fs
      .readdirSync(outdir, { recursive: true })
      .filter((f): f is string => typeof f === 'string')
      .filter((f) => fs.statSync(path.join(outdir, f)).isFile())
      .map((f) => f.split(path.sep).join('/'))
      .sort();
  } catch {
    /* 目录不可读：如实报告为空 */
  }
  console.log(
    `\n产物：${outdir}${files.length > 0 ? `（${files.join(' · ')}）` : '（空：运行时没有写出任何文件）'}`,
  );
}

function writeRunJson(outdir: string, data: Record<string, unknown>): void {
  try {
    fs.writeFileSync(
      path.resolve(outdir, 'run.json'),
      JSON.stringify({ ts: new Date().toISOString(), ...data }, null, 2),
      'utf-8',
    );
  } catch {
    /* 尽力而为 */
  }
}

// ---- main ----
// cliMain：可编程入口（返回退出码而非 process.exit）——供宿主进程内调用
// （ORG 单二进制分发的嵌入执行面：嵌套 check / 嵌套 run 的无 bun 兜底）。
// 命令行直跑仍走 import.meta.main 守卫，行为与旧版完全一致。
/** 版本：单行、机读友好（`dhv-ts --version` → `dhv-ts <版本号>`）。dhv（Rust）的 --version 由 clap 自带 */
function cmdVersion(): number {
  console.log(`dhv-ts ${VERSION}`);
  return 0;
}

export async function cliMain(cliArgv: string[]): Promise<number> {
  try {
    const args = parseArgs(cliArgv);
    if (args.cmd === 'version') return cmdVersion();
    if (args.cmd === 'check') return await cmdCheck(args);
    if (args.cmd === 'run') return await cmdRun(args);
    if (args.cmd === 'emit') return await cmdEmit(args);
    if (args.cmd === 'targets') return await cmdTargets();
    if (args.cmd === 'sync') return await cmdSync(args);
    if (args.cmd === 'watch') return await cmdWatch(args);
    usage();
    return 2;
  } catch (err) {
    if (err instanceof LinkError) {
      console.error(`error[L-0]: ${err.message}`);
    } else if (err instanceof LexError && err.code) {
      // v0.2.68 L-12（issue #18）：\u{...} 词法域专用码（与 dhv 同码同层）
      console.error(`error[${err.code}]: ${err.message}`);
    } else {
      console.error(`error[E-0]: ${(err as Error).message}`);
      // DHV_DEBUG_STACK=1：内部异常打印调用栈（E-0 是兜底码，定位需要栈）
      if (process.env.DHV_DEBUG_STACK) console.error((err as Error).stack);
    }
    return 1;
  }
}

if (import.meta.main) {
  process.exit(await cliMain(process.argv.slice(2)));
}
