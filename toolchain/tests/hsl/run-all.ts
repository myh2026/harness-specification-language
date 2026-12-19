#!/usr/bin/env bun
// ============================================================================
// tests/hsl/run-all.ts — HSL/DHV 工具链严格测试套件（发布级）
// ----------------------------------------------------------------------------
// 用法：bun tests/hsl/run-all.ts
// 覆盖：回归基线 / 静态检查规则（正反例）/ 38 后端 emit / 双向 sync /
//       模糊测试（随机 token 汤 / Unicode / 病态输入）/ CLI 边界 / 压力测试
// ============================================================================

import * as fs from 'node:fs';
import * as path from 'node:path';
import * as os from 'node:os';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { parseFileSource } from '../../dhv-ts/src/parser';
import { balanceCheck } from '../../dhv-ts/src/backends/validate';
import { Host, findShellControlOperator } from '../../dhv-ts/src/host';
import { STD_METHOD_RET } from '../../dhv-ts/src/checker';
import { loadFormatterTable } from '../../dhv-ts/src/backends/format';
import {
  STRING_METHODS,
  CHAR_METHODS,
  VEC_METHODS,
  MAP_METHODS,
  OPTION_METHODS,
  RESULT_METHODS,
} from '../../dhv-ts/src/builtins';

const ROOT = path.resolve(import.meta.dir, '../..');
const DHV = path.join(ROOT, 'dhv-ts/src/main.ts');
// v0.2.72.3（H5 伴随 · 慢核适配）：emit 宿主语法校验预算放大 —— iSH 类沙箱
// python3 冷启动实测 29s（py_compile 首调；热态 1.3s），库默认 15s 在套件高
// 负载下会造成**随机失败**（if-let 用例实测：同代码隔离跑双过、套件内双现）。
// 60s 对快机（CI）无感；受限内核从此确定性通过。
process.env.DHV_VALIDATE_TIMEOUT_MS ??= '60000';
// iSH 类受限沙箱：Bun rmSync(recursive) 恒 EPERM → 手工遍历兜底（v0.2.72.1）
function rmrf(t: string): void {
  try {
    fs.rmSync(t, { recursive: true, force: true });
    return;
  } catch {
    /* 降级 */
  }
  try {
    const walk = (p: string): void => {
      const st = fs.lstatSync(p);
      if (st.isDirectory()) {
        for (const e of fs.readdirSync(p)) walk(path.join(p, e));
        fs.rmdirSync(p);
      } else fs.unlinkSync(p);
    };
    walk(t);
  } catch {
    /* 尽力而为 */
  }
}

const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'hsl-test-'));

/**
 * 解析可用的 python 解释器（带缓存）。
 * Windows 上裸 `python3` 常命中 WindowsApps 的 109 字节转发存根：每次启动 ~800ms，
 * 高负载下偶发挂起 → 套件里 spawnSync 报 ETIMEDOUT（环境性假红）。
 * 与 dhv-ts 运行时的 execPy（native.ts / validate.ts）同思路：优先真实解释器。
 */
let pyExeCache: string | undefined;
function pyExe(): string {
  if (pyExeCache) return pyExeCache;
  const candidates = process.platform === 'win32' ? ['python', 'python3'] : ['python3', 'python'];
  for (const c of candidates) {
    try {
      const real = execFileSync(c, ['-c', 'import sys; print(sys.executable)'], {
        encoding: 'utf-8',
        timeout: 20_000,
        env: { ...process.env, PYTHONUTF8: '1' },
      }).trim();
      if (real && !/WindowsApps/i.test(real)) {
        pyExeCache = c;
        return c;
      }
    } catch {
      /* 尝试下一个候选 */
    }
  }
  pyExeCache = candidates[0]!;
  return pyExeCache;
}

/** 内嵌进生成 Python 源码的路径统一转正斜杠（Windows 反斜杠会触发 \U 等转义错误） */
function fwd(p: string): string {
  return p.split(path.sep).join('/');
}

/**
 * 语义验证只 exec 生成 Python 的函数段（跳过导入头：类型由各用例注入桩）。
 * 生成物头部带 `from __future__ import annotations`（PEP 563：注解不求值），
 * 切片必须沿用同一编译旗标 —— 否则注解里的 Any / 项目类型名会在 def 时被求值而 NameError。
 */
const PY_ANNOTATIONS_FLAG = `__import__('__future__').annotations.compiler_flag`;

interface Case {
  name: string;
  group: string;
  fn: () => Promise<void> | void;
}

const cases: Case[] = [];
let passed = 0;
let failed = 0;
const failures: { group: string; name: string; err: string }[] = [];

function test(group: string, name: string, fn: () => Promise<void> | void): void {
  cases.push({ group, name, fn });
}
function assert(cond: unknown, msg: string): asserts cond {
  if (!cond) throw new Error(msg);
}
function assertEq(a: unknown, b: unknown, msg: string): void {
  if (a !== b) throw new Error(`${msg}: ${String(a)} !== ${String(b)}`);
}
function run(
  args: string[],
  opts: { cwd?: string } = {},
): { code: number; stdout: string; stderr: string } {
  // v0.2.73：emit 默认走官方格式化（--format auto），产物文本随机器上装了哪些工具而变；
  // 套件断言的是生成器裸输出 —— emit 一律显式 --format off，格式化另有专组用例。
  const final =
    args[0] === 'emit' && !args.some((a) => a === '--format' || a === '--no-format')
      ? [...args, '--format', 'off']
      : args;
  try {
    const stdout = execFileSync('bun', [DHV, ...final], {
      cwd: opts.cwd ?? ROOT,
      encoding: 'utf-8',
      timeout: 120_000,
    }) as string;
    return { code: 0, stdout, stderr: '' };
  } catch (e) {
    const err = e as { status?: number; stdout?: string; stderr?: string };
    return { code: err.status ?? 1, stdout: err.stdout ?? '', stderr: err.stderr ?? '' };
  }
}

// ---------------------------------------------------------------------------
// 1. 回归基线
// ---------------------------------------------------------------------------
test('回归', 'smoke run（核心构件 + native 双语言）', () => {
  const r = run(['run', 'dhv-ts/examples/smoke.hsl', '--quiet']);
  assertEq(r.code, 0, `smoke 应通过（exit=${r.code}）`);
  assert(r.stdout.includes('smoke ✓'), 'smoke 缺少完成标记');
});

test('回归', 'std-tour run（10 个标准库全巡览）', () => {
  const r = run(['run', 'dhv-ts/examples/std-tour.hsl', '--quiet']);
  assertEq(r.code, 0, `std-tour 应通过（exit=${r.code}）`);
  assert(r.stdout.includes('std-tour ✓'), 'std-tour 缺少完成标记');
  assert(r.stdout.includes('levenshtein(kitten/sitting) = 3'), 'levenshtein 结果错误');
  assert(r.stdout.includes('gcd(12,18) = 6'), 'gcd 结果错误');
});

test('回归', 'pattern-tour run（if-let/while-let 模式扩展巡览）', () => {
  const r = run(['run', 'dhv-ts/examples/pattern-tour.hsl', '--quiet']);
  assertEq(r.code, 0, `pattern-tour 应通过（exit=${r.code}）\n${r.stdout}`);
  assert(r.stdout.includes('circle r=3'), '枚举 tuple 变体 if-let 错');
  assert(r.stdout.includes('square w=4'), '多 if-let 分支错');
  assert(r.stdout.includes('rect 2x5'), '多字段 tuple 变体错');
  assert(r.stdout.includes('point (1,2)'), 'struct 变体 if-let 错');
  assert(r.stdout.includes('unit'), '无负载变体 if-let 错');
  assert(r.stdout.includes('non-point'), 'if-let fallthrough 错');
  assert(r.stdout.includes('drain=15'), 'while-let + Vec.pop 错');
  assert(r.stdout.includes('first_ok=42'), '嵌套 while-let + if-let Result::Ok 错');
});

test('回归', 'pattern-tour check + emit（32 后端文件全过语法校验）', () => {
  const cr = run(['check', 'dhv-ts/examples/pattern-tour.hsl']);
  assertEq(cr.code, 0, `check 应通过：${cr.stdout}`);
  const dir = path.join(TMP, 'pt');
  fs.mkdirSync(dir, { recursive: true });
  const er = run(['emit', 'dhv-ts/examples/pattern-tour.hsl', '--out', dir]);
  assertEq(er.code, 0, `emit 应通过：${er.stdout}`);
  assert(
    er.stdout.includes('32 个文件'),
    `应投射 32 个文件（v0.2.6 新增 drain → cpp/go）：${er.stdout}`,
  );
  assert(
    !er.stdout.includes('语法✗'),
    `不应有语法失败：${er.stdout
      .split('\n')
      .filter((l) => l.includes('语法✗'))
      .join('\n')}`,
  );
  // 宿主工具链校验数如实统计（此前一律标「通过语法校验」，含仅做括号平衡检查的文件）
  assert(
    er.stdout.includes('个通过语法校验') && er.stdout.includes('仅括号平衡检查'),
    `校验分级应如实汇总：${er.stdout}`,
  );
  // cpp/go if-let/while-let 活体化验证：describe/classify/count_down/drain 应为 live
  for (const f of [
    'describe.cpp',
    'classify.cpp',
    'count_down.cpp',
    'drain.cpp',
    'count_down.go',
    'classify.go',
    'describe.go',
    'drain.go',
  ]) {
    const p = path.join(dir, 'gen', f.includes('.go') ? 'go' : 'cpp', f);
    const src = fs.readFileSync(p, 'utf-8');
    assert(!src.includes('未翻译'), `${f} 应为活体翻译（非 contract 回退）`);
    assert(src.includes('(live)'), `${f} 应带 (live) 标记`);
  }
  // first_ok.cpp 含 Result::Ok 模式 —— cpp 无变体通道，诚实回退 contract
  const fk = fs.readFileSync(path.join(dir, 'gen', 'cpp', 'first_ok.cpp'), 'utf-8');
  assert(fk.includes('未翻译'), 'first_ok.cpp 的 Result 模式应诚实回退 contract（宁缺毋滥）');
});

test('回归', 'nova check（2000+ 行旗舰项目 · 15 模块）', () => {
  const r = run(['check', 'examples/nova/nova.hsl']);
  assertEq(r.code, 0, `nova 应 0 error（exit=${r.code}）\n${r.stdout}`);
});

test('回归', 'dsh check（10 模块）', () => {
  const r = run(['check', 'examples/dsh/dsh.hsl']);
  assertEq(r.code, 0, `dsh check 应通过`);
});

test('回归', 'nextReview 耗尽抛错（v0.2.60：审查判定不可静默伪造 accept）', () => {
  const dir = path.join(TMP, 'rev-exhaust');
  fs.mkdirSync(dir, { recursive: true });
  const hsl = path.join(dir, 'rev.hsl');
  const fix = path.join(dir, 'fix.json');
  fs.writeFileSync(
    hsl,
    `fn main() -> Result<(), String> {\n    let first: String = native typescript {\n        return await $host.fixture.nextReview();\n    };\n    println!("first: {}", first);\n    let second: String = native typescript {\n        return await $host.fixture.nextReview();\n    };\n    println!("second: {}", second);\n    Ok(())\n}\n`,
    'utf-8',
  );
  fs.writeFileSync(
    fix,
    `{ "acts": [], "reviews": ["{\\"verdict\\":\\"revise\\",\\"note\\":\\"first\\"}"], "tracks": {} }\n`,
    'utf-8',
  );
  const r = run(['run', hsl, '--fixture', fix, '--quiet']);
  // 第一次调用拿剧本条目、第二次耗尽：此前静默返回 {"verdict":"accept"}（验收
  // 闸门伪造证据），v0.2.60 起与 nextAct / fixture.next(track) 同口径抛错
  assert(r.code !== 0, `reviews 耗尽应运行失败（exit=${r.code}）`);
  const out = r.stdout + r.stderr;
  assert(out.includes('fixture reviews 已耗尽'), `应含耗尽诊断：${out.slice(0, 200)}`);
  assert(out.includes('不可静默伪造'), `应说明语义：${out.slice(0, 200)}`);
  assert(out.includes('first:'), '第一次调用应先消费剧本条目');
});

test('回归', 'fs.list 深度可配（v0.2.60：默认 8 层，原 2 层硬编码深层静默不可见）', () => {
  const dir = path.join(TMP, 'fs-depth');
  const ws = path.join(dir, 'ws');
  fs.mkdirSync(path.join(ws, 'a/b/c/d'), { recursive: true });
  fs.writeFileSync(path.join(ws, 'a/b/c/d/deep.txt'), 'deep', 'utf-8');
  fs.writeFileSync(path.join(ws, 'a/b/mid.txt'), 'mid', 'utf-8');
  const hsl = path.join(dir, 'list.hsl');
  fs.writeFileSync(
    hsl,
    `fn main() -> Result<(), String> {\n    let files: String = native typescript {\n        return $host.fs.list(".", 8);\n    };\n    println!("{}", files);\n    Ok(())\n}\n`,
    'utf-8',
  );
  const r = run(['run', hsl, '--workspace', fwd(ws), '--quiet']);
  assertEq(r.code, 0, `fs.list 应 Ok（exit=${r.code}）\n${r.stdout.slice(-300)}`);
  // 第 4 层文件此前对 harness 静默不可见（2 层硬编码截断）
  assert(r.stdout.includes('a/b/c/d/deep.txt'), `默认深度应见 4 层文件：${r.stdout.slice(-300)}`);
  assert(r.stdout.includes('a/b/mid.txt'), '2 层内文件照常可见');
  // depth=2 显式复现旧语义（浅层快照仍可选）
  const hsl2 = path.join(dir, 'list2.hsl');
  fs.writeFileSync(
    hsl2,
    `fn main() -> Result<(), String> {\n    let files: String = native typescript {\n        return $host.fs.list(".", 2);\n    };\n    println!("{}", files);\n    Ok(())\n}\n`,
    'utf-8',
  );
  const r2 = run(['run', hsl2, '--workspace', fwd(ws), '--quiet']);
  assertEq(r2.code, 0, `depth=2 应 Ok（exit=${r2.code}）`);
  assert(!r2.stdout.includes('deep.txt'), 'depth=2 应保持浅层（深层不可见）');
  assert(r2.stdout.includes('a/b/'), 'depth=2 应列出 2 层目录条目');
});

test('回归', '路径监狱 symlink 实解析（v0.2.60：词法归一可被 ws 内符号链穿越）', () => {
  // 平台前置守卫：本用例的两个攻击向量都由符号链构造，而 Windows 普通开发者账户
  // （未开启开发者模式 / 非管理员）没有 SeCreateSymbolicLinkPrivilege ——
  // fs.symlinkSync 直接抛 EPERM，用例在 setup 阶段就崩，失败原因是环境权限而不是
  // 监狱逻辑（极易误判成安全回归）。CI 的 windows-latest runner 以管理员运行、
  // 能建链，所以上游 CI 全绿，而普通 Windows 检出必红一条（175/176）——
  // 这个「CI 绿 / 本地红」的可复现性缺口正是本守卫要消除的。
  const capProbe = path.join(TMP, 'symlink-capability-probe');
  fs.mkdirSync(capProbe, { recursive: true });
  try {
    fs.symlinkSync(capProbe, path.join(capProbe, 'probe-link'), 'dir');
  } catch {
    console.log(
      '  ⊘ 跳过：当前平台/权限不允许创建符号链（Windows 需开发者模式或管理员权限），无法构造攻击向量',
    );
    return;
  }
  const dir = path.join(TMP, 'jail-symlink');
  const ws = path.join(dir, 'ws');
  const outside = path.join(dir, 'outside');
  fs.mkdirSync(ws, { recursive: true });
  fs.mkdirSync(outside, { recursive: true });
  fs.writeFileSync(path.join(outside, 'secret.txt'), 'SECRET', 'utf-8');
  // 两个攻击向量：读外部（etclink -> /etc）· 写外部（outlink -> outside）
  fs.symlinkSync('/etc', path.join(ws, 'etclink'));
  fs.symlinkSync(outside, path.join(ws, 'outlink'));
  fs.writeFileSync(path.join(ws, 'inside.txt'), 'hello', 'utf-8');
  const hsl = path.join(dir, 'jail.hsl');
  fs.writeFileSync(
    hsl,
    `fn main() -> Result<(), String> {\n    let leaked: String = native typescript {\n        try { return await $host.fs.read("etclink/hostname"); }\n        catch (e) { return "BLOCKED: " + String(e && e.message || e); }\n    };\n    println!("read => {}", leaked);\n    let wrote: String = native typescript {\n        try { $host.fs.write("outlink/pwned.txt", "escaped"); return "WROTE OUTSIDE"; }\n        catch (e) { return "BLOCKED: " + String(e && e.message || e); }\n    };\n    println!("write => {}", wrote);\n    let ok: String = native typescript {\n        return $host.fs.read("inside.txt");\n    };\n    println!("inside => {}", ok);\n    let created: u32 = native typescript {\n        return $host.fs.write("newdir/newfile.txt", "jail ok");\n    };\n    println!("created => {}", created);\n    Ok(())\n}\n`,
    'utf-8',
  );
  const r = run(['run', hsl, '--workspace', fwd(ws), '--quiet']);
  assertEq(r.code, 0, `合法轮应 Ok（exit=${r.code}）\n${r.stdout.slice(-400)}`);
  // 攻击被拦（错误信息含 symlink 实解析证据），且外部未被写入
  assert(
    r.stdout.includes('BLOCKED') && r.stdout.includes('symlink'),
    `符号链穿越应被拦截：${r.stdout.slice(-400)}`,
  );
  assert(!r.stdout.includes('WROTE OUTSIDE'), '写外部应失败');
  assert(!fs.existsSync(path.join(outside, 'pwned.txt')), '监狱外不应出现新文件');
  // 合法操作不误伤：内部读 + 新目录写入（walk-up 最近存在祖先路径）
  assert(r.stdout.includes('inside => hello'), '监狱内读不受影响');
  assert(fs.existsSync(path.join(ws, 'newdir/newfile.txt')), '新路径创建不受影响');
});

test('回归', 'dsh scripted 端到端（剧本 Agent 真实跑通）', () => {
  // 工作区副本隔离：scripted run 会真实修改 workspace/stats.ts
  // （历史事故：直接对仓库内 workspace 执行 → 污染入库 → fixture old_text 漂移）。
  const wsCopy = path.join(TMP, 'dsh-ws');
  fs.cpSync(path.join(ROOT, 'examples/dsh/workspace'), wsCopy, { recursive: true });
  const r = run([
    'run',
    'examples/dsh/dsh.hsl',
    '--fixture',
    'examples/dsh/fixtures/fix-variance.json',
    '--task',
    '修复 stats.ts 方差',
    '--workspace',
    fwd(wsCopy),
    '--quiet',
  ]);
  assertEq(r.code, 0, `dsh scripted 应 Ok（exit=${r.code}）\n${r.stdout.slice(-500)}`);
  // 修复真实发生：副本中的 stats.ts 应含 n-1 分母与 median 实现
  const fixed = fs.readFileSync(path.join(wsCopy, 'stats.ts'), 'utf-8');
  assert(fixed.includes('xs.length - 1'), 'scripted run 后 stats.ts 应为样本方差（n-1）');
  assert(fixed.includes('export function median'), 'scripted run 后 stats.ts 应实现 median');
});

test('回归', 'dsh scripted 端到端 · CRLF 工作区（Windows autocrlf 回归，v0.2.57）', () => {
  // Windows 宿主 git autocrlf 会把工作区文件转为 \r\n，fixture 的 old_text 是
  // LF —— 此前 fsEdit 精确匹配静默失败（run 仍绿灯，edit failures:1 是唯一痕迹，
  // 三平台 CI 的 windows-latest job 实测抓到）。fsEdit 现按 LF 归一化重试并保持
  // 原文件主导行尾写回；本用例在全部平台复现该场景锁定修复。
  const wsCopy = path.join(TMP, 'dsh-ws-crlf');
  fs.cpSync(path.join(ROOT, 'examples/dsh/workspace'), wsCopy, { recursive: true });
  for (const f of ['stats.ts', 'stats.test.ts']) {
    const p = path.join(wsCopy, f);
    fs.writeFileSync(p, fs.readFileSync(p, 'utf-8').replace(/\r?\n/g, '\r\n'), 'utf-8');
  }
  const r = run([
    'run',
    'examples/dsh/dsh.hsl',
    '--fixture',
    'examples/dsh/fixtures/fix-variance.json',
    '--task',
    '修复 stats.ts 方差（CRLF 工作区）',
    '--workspace',
    fwd(wsCopy),
    '--quiet',
  ]);
  assertEq(r.code, 0, `CRLF 工作区 dsh scripted 应 Ok（exit=${r.code}）\n${r.stdout.slice(-500)}`);
  const fixed = fs.readFileSync(path.join(wsCopy, 'stats.ts'), 'utf-8');
  assert(fixed.includes('xs.length - 1'), 'CRLF 工作区：edit 应经 LF 归一化命中（样本方差 n-1）');
  assert(fixed.includes('export function median'), 'CRLF 工作区：median 应已实现');
  // 写回保持 CRLF 主导风格（不被迫整体转 LF）
  assert((fixed.match(/\r\n/g) ?? []).length > 0, 'CRLF 文件写回应保持 \\r\\n 主导行尾');
});

test('回归', '? 的 From 显式转换通道（ProviderError → HarnessError）', () => {
  const dir = path.join(TMP, 'from');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'from.hsl'),
    `struct ProviderError { message: String }
struct HarnessError { message: String }
impl From<ProviderError> for HarnessError {
    fn from(e: ProviderError) -> HarnessError {
        HarnessError { message: String::from("wrapped: ") + e.message }
    }
}
fn flaky(fail: bool) -> Result<i64, ProviderError> {
    if fail { Err(ProviderError { message: String::from("boom") }) } else { Ok(42) }
}
fn run(fail: bool) -> Result<i64, HarnessError> {
    let v = flaky(fail)?;
    Ok(v + 1)
}
fn main() {
    let bad = run(true);
    match bad {
        Result::Ok(n) => println!("ok {}", n),
        Result::Err(e) => println!("from-converted: {}", e.message),
    }
}`,
  );
  const r = run(['run', path.join(dir, 'from.hsl'), '--quiet']);
  assertEq(r.code, 0, `From 回归应通过：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('from-converted: wrapped: boom'), `? 应经 From 转换错误值：${r.stdout}`);
});

test('回归', 'backends-demo check + run', () => {
  const r1 = run(['check', 'examples/backends-demo/agent.hsl']);
  assertEq(r1.code, 0, `backends-demo check`);
  const r2 = run(['run', 'examples/backends-demo/agent.hsl', '--quiet']);
  assertEq(r2.code, 0, `backends-demo run`);
  assert(r2.stdout.includes('1 / 2 工具调用成功'), 'summarize 输出错误');
});

test('回归', 'translator-tour run（v0.2.2 扩充方法映射巡览）', () => {
  const r = run(['run', 'dhv-ts/examples/translator-tour.hsl', '--quiet']);
  assertEq(r.code, 0, `translator-tour 应通过（exit=${r.code}）\n${r.stdout.slice(-300)}`);
  assert(r.stdout.includes('sorted = [1, 2, 3] is_sorted? true'), `sort/is_sorted：${r.stdout}`);
  assert(r.stdout.includes('first negative at 2'), `position Option 语义：${r.stdout}`);
  assert(r.stdout.includes('find harness at 7'), `find Option 语义：${r.stdout}`);
  assert(r.stdout.includes('and_then = 10'), `and_then：${r.stdout}`);
  assert(r.stdout.includes('expect = 42'), `expect：${r.stdout}`);
  assert(r.stdout.includes('char_count = 21'), `char_count：${r.stdout}`);
  assert(r.stdout.includes('translator-tour ✓'), '缺完成标记');
});

test('回归', 'String::new / Vec::new / HashMap::new 构造 + mut 检查', () => {
  const r = run([
    'run',
    writeTmp(`fn main() {
    let mut s = String::new();
    s.push_str("hello");
    let mut v: Vec<i64> = Vec::new();
    v.push(1);
    let m: HashMap<String, i64> = HashMap::new();
    println!("s={}" , s);
    println!("v={:?}", v);
    println!("m={}", m.len());
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, `构造器应可用：${r.stdout}${r.stderr}`);
  assert(
    r.stdout.includes('s=hello') && r.stdout.includes('v=[1]') && r.stdout.includes('m=0'),
    `输出：${r.stdout}`,
  );
});

test('回归', 'S-6 通配 _ 兜底 = 穷尽（AgentLoop 外，Rust 语义）', () => {
  const out = checkSrc(`enum Action { Go, Stop }
fn f(a: Action) -> i64 {
    match a {
        Action::Go => 1,
        _ => 0,
    }
}
fn main() { println!("{}", f(Action::Go)); }`);
  assert(out.includes('0 error'), `AgentLoop 外 _ 应视为穷尽：${out.slice(0, 200)}`);
});

test('回归', 'S-6 缺变体且无 _ → 仍报错（AgentLoop 外）', () => {
  const out = checkSrc(`enum Action { Go, Stop }
fn f(a: Action) -> i64 {
    match a {
        Action::Go => 1,
    }
}
fn main() {}`);
  assert(out.includes('S-6') && out.includes('Stop'), `缺变体应报错：${out.slice(0, 200)}`);
});

// ---------------------------------------------------------------------------
// 1b. LLM 网关（v0.2.58 上游化的测试补位 + v0.2.61 流式车道）
// ---------------------------------------------------------------------------
// 背景：v0.2.58 从 ORG vendored 副本上游化 DHV_LLM_GATEWAY 网关路由，但
// 测试未随行 —— 本组一并补齐（鉴权/模型路由/超时/思考量）与 v0.2.61 的
// 流式车道（SSE 逐块解析 + llm-stream.jsonl 增量落盘 + reset 标记 +
// llm_stream_done 事件）。全部本地 mock（Bun.serve 随机端口）—— 不出网。
// ---------------------------------------------------------------------------
let gwServer: ReturnType<typeof Bun.serve> | null = null;
const gwSaved: Record<string, string | undefined> = {};
const GW_VARS = ['DHV_LLM_GATEWAY', 'DHV_LLM_API_KEY', 'DHV_LLM_MODEL', 'DHV_LLM_THINKING'];

function gwTeardown(): void {
  for (const v of GW_VARS) {
    if (gwSaved[v] === undefined) delete process.env[v];
    else process.env[v] = gwSaved[v]!;
  }
  gwServer?.stop(true);
  gwServer = null;
}

function makeGatewayHost(outdir: string): Host {
  return new Host({
    workspace: TMP,
    task: 'gateway probe',
    model: 'deepseek',
    temperature: 0.1,
    maxTurns: 1,
    maxBashCalls: 0,
    maxOutputChars: 4096,
    allow: [],
    scale: 'solo',
    outdir,
    quiet: true,
  });
}

test('网关', '非流式：鉴权头 + model 字段贯通（DHV_LLM_API_KEY / DHV_LLM_MODEL）', async () => {
  for (const v of GW_VARS) gwSaved[v] = process.env[v];
  const seen: { auth: string | null; model: unknown }[] = [];
  gwServer = Bun.serve({
    port: 0,
    async fetch(req) {
      const body = (await req.json()) as Record<string, unknown>;
      seen.push({ auth: req.headers.get('authorization'), model: body.model });
      return Response.json({
        choices: [{ message: { content: `pong:${String(body.model ?? 'default')}` } }],
      });
    },
  });
  process.env.DHV_LLM_GATEWAY = `http://127.0.0.1:${gwServer.port}/v1`;
  process.env.DHV_LLM_API_KEY = 'sk-test-key';
  process.env.DHV_LLM_MODEL = 'test-model-x';
  const host = makeGatewayHost(path.join(TMP, 'gw-basic'));
  const llm = host.api.llm as { complete: (r: unknown) => Promise<string> };
  const out = await llm.complete({
    messages: [{ role: 'user', content: 'ping' }],
    temperature: 0.1,
    maxTokens: 32,
  });
  assertEq(out, 'pong:test-model-x', '网关应回显 model 字段（贯通证据）');
  assertEq(seen[0]!.auth, 'Bearer sk-test-key', '鉴权头应为 Bearer DHV_LLM_API_KEY');
  assertEq(seen[0]!.model, 'test-model-x', 'model 字段应来自 DHV_LLM_MODEL');
  gwTeardown();
});

test(
  '网关',
  '流式：SSE reasoning/content 双通道落盘 + 完整正文返回 + reset + llm_stream_done',
  async () => {
    for (const v of GW_VARS) gwSaved[v] = process.env[v];
    delete process.env.DHV_LLM_THINKING;
    const outdir = path.join(TMP, 'gw-stream');
    fs.mkdirSync(outdir, { recursive: true });
    gwServer = Bun.serve({
      port: 0,
      async fetch(req) {
        const body = (await req.json()) as Record<string, unknown>;
        assert(body.stream === true, '流式车道请求体必须带 stream:true');
        const frames: string[] = [];
        const push = (delta: Record<string, unknown>): void => {
          frames.push(`data: ${JSON.stringify({ choices: [{ delta, finish_reason: null }] })}\n\n`);
        };
        push({ reasoning_content: '思' });
        push({ reasoning_content: '考' });
        push({ content: '你' });
        push({ content: '好' });
        frames.push(
          `data: ${JSON.stringify({ choices: [{ delta: {}, finish_reason: 'stop' }], usage: { total_tokens: 7 } })}\n\n`,
        );
        frames.push('data: [DONE]\n\n');
        const stream = new ReadableStream({
          async start(controller) {
            for (const f of frames) {
              controller.enqueue(new TextEncoder().encode(f));
              await new Promise((r) => setTimeout(r, 3));
            }
            controller.close();
          },
        });
        return new Response(stream, { headers: { 'Content-Type': 'text/event-stream' } });
      },
    });
    process.env.DHV_LLM_GATEWAY = `http://127.0.0.1:${gwServer.port}/v1`;
    const host = makeGatewayHost(outdir);
    const llm = host.api.llm as { complete: (r: unknown) => Promise<string> };
    const out = await llm.complete({
      messages: [{ role: 'user', content: 'ping' }],
      temperature: 0.1,
      maxTokens: 32,
      stream: true,
      track: 'direct:expert-a',
    });
    assertEq(out, '你好', '流式返回值应为完整正文（拼接）');
    const lines = fs
      .readFileSync(path.join(outdir, 'llm-stream.jsonl'), 'utf-8')
      .split('\n')
      .filter((l) => l.length > 0)
      .map((l) => JSON.parse(l) as { track: string; kind: string; delta: string });
    const kinds = lines.map((l) => l.kind);
    assertEq(kinds[0], 'reset', '流开始应有 reset 标记');
    assertEq(kinds.filter((k) => k === 'reasoning').length, 2, 'reasoning 增量应逐块落盘');
    assertEq(kinds.filter((k) => k === 'content').length, 2, 'content 增量应逐块落盘');
    assertEq(
      lines
        .filter((l) => l.kind === 'content')
        .map((l) => l.delta)
        .join(''),
      '你好',
      'content 增量应保序拼接',
    );
    assert(
      lines.every((l) => l.track === 'direct:expert-a'),
      'track 归因应贯通到每条增量',
    );
    const done = (
      host as unknown as { events: { name: string; data: Record<string, unknown> }[] }
    ).events.find((e) => e.name === 'llm_stream_done');
    assert(done !== undefined, '应发 llm_stream_done 事件');
    assertEq(done!.data.chars, '你好'.length, 'done 事件 chars = 正文长度');
    assertEq(done!.data.reasoning_chars, '思考'.length, 'done 事件 reasoning_chars = 思考长度');
    assertEq(
      (done!.data.usage as Record<string, unknown>).total_tokens,
      7,
      'done 事件应带尾包 usage',
    );
    gwTeardown();
  },
);

test('网关', '流式：空正文（推理吃满预算）→ 抛错带 reasoning_chars 诊断面', async () => {
  for (const v of GW_VARS) gwSaved[v] = process.env[v];
  const outdir = path.join(TMP, 'gw-empty');
  fs.mkdirSync(outdir, { recursive: true });
  gwServer = Bun.serve({
    port: 0,
    async fetch() {
      const stream = new ReadableStream({
        async start(controller) {
          controller.enqueue(
            new TextEncoder().encode(
              `data: ${JSON.stringify({ choices: [{ delta: { reasoning_content: '只有思考' }, finish_reason: null }] })}\n\n`,
            ),
          );
          controller.enqueue(
            new TextEncoder().encode(
              `data: ${JSON.stringify({ choices: [{ delta: {}, finish_reason: 'length' }], usage: {} })}\n\n`,
            ),
          );
          controller.enqueue(new TextEncoder().encode('data: [DONE]\n\n'));
          controller.close();
        },
      });
      return new Response(stream, { headers: { 'Content-Type': 'text/event-stream' } });
    },
  });
  process.env.DHV_LLM_GATEWAY = `http://127.0.0.1:${gwServer.port}/v1`;
  const host = makeGatewayHost(outdir);
  const llm = host.api.llm as { complete: (r: unknown) => Promise<string> };
  let err: Error | null = null;
  try {
    await llm.complete({ messages: [{ role: 'user', content: 'x' }], stream: true, track: 't' });
  } catch (e) {
    err = e as Error;
  }
  assert(err !== null, '空正文流应抛错');
  assert(err!.message.includes('empty completion'), `错误应可诊断：${err!.message}`);
  assert(err!.message.includes('reasoning_chars=4'), `应带思考量归因：${err!.message}`);
  gwTeardown();
});

test(
  '网关',
  '思考量控制：thinking=off → thinking 字段；low/medium/high → reasoning_effort',
  async () => {
    for (const v of GW_VARS) gwSaved[v] = process.env[v];
    const seen: Record<string, unknown>[] = [];
    gwServer = Bun.serve({
      port: 0,
      async fetch(req) {
        const body = (await req.json()) as Record<string, unknown>;
        seen.push(body);
        return Response.json({ choices: [{ message: { content: 'ok' } }] });
      },
    });
    process.env.DHV_LLM_GATEWAY = `http://127.0.0.1:${gwServer.port}/v1`;
    const host = makeGatewayHost(path.join(TMP, 'gw-thinking'));
    const llm = host.api.llm as { complete: (r: unknown) => Promise<string> };
    await llm.complete({ messages: [{ role: 'user', content: 'a' }], thinking: 'off' });
    await llm.complete({ messages: [{ role: 'user', content: 'b' }], thinking: 'high' });
    assertEq(
      JSON.stringify(seen[0]!.thinking),
      '{"type":"disabled"}',
      'thinking=off 应映射 thinking.type=disabled',
    );
    assertEq(seen[1]!.reasoning_effort, 'high', 'thinking=high 应映射 reasoning_effort');
    gwTeardown();
  },
);

// ---------------------------------------------------------------------------
// 2. 静态检查规则（正反例）
// ---------------------------------------------------------------------------
let caseCounter = 0;
function checkSrc(src: string): string {
  const p = path.join(TMP, `case-${caseCounter++}.hsl`);
  fs.writeFileSync(p, src, 'utf-8');
  // v0.2.56：合并 stderr —— 词法层错误（E-0，如 L-12 unicode 越域）输出到
  // stderr，此前只取 stdout 会漏（失败用例看不到错误详情）
  const r = run(['check', p]);
  return r.stdout + r.stderr;
}

/** v0.2.73：写临时源并 `run --quiet`，返回 stdout+stderr（运行期修复用例用） */
function runSrc(src: string): string {
  const p = path.join(TMP, `run-${caseCounter++}.hsl`);
  fs.writeFileSync(p, src, 'utf-8');
  const r = run(['run', p, '--quiet']);
  return r.stdout + r.stderr;
}

test('检查规则', 'P-3：命名空间导入不等于「所有名字已 import」（投射目标须在入口文件可见）', () => {
  // v0.2.73：此前只要入口文件里有任一 `import * as ns`，所有名字都被当作「已 import」，
  // P-3 被整体架空（dhv(Rust) 报 P-P3、dhv-ts 全绿 —— nova 入口实测双引擎不一致）
  const dir = path.join(TMP, 'p3-glob');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'm.hsl'),
    'export fn helper() -> i64 { 1 }\nfn main() {}\n',
    'utf-8',
  );
  const check = (project: string): string => {
    const p = path.join(dir, 'entry.hsl');
    fs.writeFileSync(
      p,
      `import * as ns from "./m.hsl";\nfn main() {}\nproject {\n${project}\n}\n`,
      'utf-8',
    );
    const r = run(['check', p]);
    return r.stdout + r.stderr;
  };
  const bad = check('    helper -> "gen/python/helper.py" : python,');
  assert(
    bad.includes('P-3') && bad.includes('helper'),
    `未按名字 import 的投射目标应报 P-3：${bad.slice(0, 400)}`,
  );
  const ok = check('    ns::helper -> "gen/python/helper.py" : python,');
  assert(!ok.includes('P-3'), `经命名空间限定的投射目标不应报 P-3：${ok.slice(0, 400)}`);
});

test('检查规则', 'S-6 穷尽性：AgentLoop 内 _ 通配兜底报错', () => {
  const out = checkSrc(
    `enum Action { Go, Stop }\ngraph G { loop { let a = Action::Go; match a { Action::Go => continue, _ => break, } } }\nfn main() {}`,
  );
  assert(out.includes('S-6'), `AgentLoop _ 应触发 S-6：${out.slice(0, 200)}`);
});
test('检查规则', 'S-7 未使用 let 报错', () => {
  const out = checkSrc(`fn main() { let unused_var = 5; println!("x"); }`);
  assert(out.includes('S-7'), `unused_var 应触发 S-7：${out.slice(0, 200)}`);
});
test('检查规则', 'S-7 _ 前缀豁免', () => {
  const out = checkSrc(`fn main() { let _ignored = 5; println!("x"); }`);
  assert(out.includes('0 error'), `_ 前缀应豁免：${out.slice(0, 200)}`);
});
test('检查规则', 'S-8 同作用域遮蔽报错', () => {
  const out = checkSrc(`fn main() { let x = 1; let x = 2; println!("{}", x); }`);
  assert(out.includes('S-8'), `重复声明应触发 S-8：${out.slice(0, 200)}`);
});
// ---- v0.2.60 S-20：struct/变体字面量字段校验（实测：未知字段 check 全绿、run 静默收下）----
test('检查规则', 'S-20 结构体字面量未知字段报错', () => {
  const out = checkSrc(
    `struct Point { x: i64, y: i64 }\nfn main() { let p = Point { x: 1, y: 2, z: 999 }; println!("{}", p.x); }`,
  );
  assert(
    out.includes('S-20') && out.includes('没有字段 "z"'),
    `未知字段 z 应触发 S-20：${out.slice(0, 200)}`,
  );
});
test('检查规则', 'S-20 结构体字面量缺字段报错（提前到 check，运行期兜底不再是首道闸门）', () => {
  const out = checkSrc(
    `struct Point { x: i64, y: i64 }\nfn main() { let p = Point { x: 1 }; println!("{}", p.x); }`,
  );
  assert(
    out.includes('S-20') && out.includes('缺少字段'),
    `缺字段 y 应触发 S-20：${out.slice(0, 200)}`,
  );
});
test('检查规则', 'S-20 字面量字段重复报错', () => {
  const out = checkSrc(
    `struct Point { x: i64, y: i64 }\nfn main() { let p = Point { x: 1, x: 2, y: 3 }; println!("{}", p.x); }`,
  );
  assert(
    out.includes('S-20') && out.includes('重复'),
    `重复字段 x 应触发 S-20：${out.slice(0, 200)}`,
  );
});
test('检查规则', 'S-20 枚举变体命名字面量未知/缺字段报错', () => {
  const out = checkSrc(
    `enum Shape { Circle { r: f64 }, Rect { w: f64, h: f64 } }\nfn main() { let s = Shape::Rect { w: 1.0, h: 2.0, depth: 9.0 }; match s { Shape::Rect { w, h, .. } => println!("{} {}", w, h), _ => println!("other") } }`,
  );
  assert(
    out.includes('S-20') && out.includes('没有字段 "depth"'),
    `变体未知字段应触发 S-20：${out.slice(0, 200)}`,
  );
  const out2 = checkSrc(
    `enum Shape { Circle { r: f64 }, Rect { w: f64, h: f64 } }\nfn main() { let s = Shape::Rect { w: 1.0 }; match s { Shape::Rect { w, h, .. } => println!("{} {}", w, h), _ => println!("other") } }`,
  );
  assert(
    out2.includes('S-20') && out2.includes('缺少字段 "h"'),
    `变体缺字段应触发 S-20：${out2.slice(0, 200)}`,
  );
});
test('检查规则', 'S-20 ..base 功能更新不误报（base 动态补齐字段，缺字段检查跳过）', () => {
  const out = checkSrc(
    `struct Point { x: i64, y: i64 }\nfn main() { let p = Point { x: 1, y: 2 }; let q = Point { y: 5, ..p }; println!("{} {}", p.x, q.y); }`,
  );
  assert(out.includes('0 error'), `..base 合法更新应零报错：${out.slice(0, 200)}`);
});
test('检查规则', 'S-20 未登记名不误报（宏生成/import 别名等留运行期，静态不制造假阳性）', () => {
  const out = checkSrc(`fn main() { let p = Myst { a: 1 }; println!("{}", p.a); }`);
  assert(
    !out.includes('S-20'),
    `未登记结构体名不应触发 S-20（运行期自然报错）：${out.slice(0, 200)}`,
  );
});
test('检查规则', 'P-3 投射目标未定义', () => {
  const out = checkSrc(`fn main() {}\nproject { Missing -> "x.py" : python }`);
  assert(out.includes('P-3'), `未定义投射应触发 P-3：${out.slice(0, 200)}`);
});
test('检查规则', 'P-4 未注册后端语言', () => {
  const out = checkSrc(
    `fn main() {}\nfn helper() -> i64 { 1 }\nproject { helper -> "x.cobol" : cobol }`,
  );
  assert(out.includes('P-4'), `cobol 应触发 P-4：${out.slice(0, 200)}`);
});
test('检查规则', 'P-4 静态资源只能投静态格式', () => {
  const out = checkSrc(`fn main() {}\nblock cfg { a: 1 }\nproject { cfg -> "x.py" : python }`);
  assert(out.includes('P-4'), `block→python 应触发 P-4：${out.slice(0, 200)}`);
});
test('检查规则', 'P-4 合法：26 种 contract 后端全接受', () => {
  const langs = [
    'java',
    'csharp',
    'kotlin',
    'swift',
    'ruby',
    'php',
    'lua',
    'perl',
    'bash',
    'powershell',
    'r',
    'julia',
    'scala',
    'elixir',
    'erlang',
    'haskell',
    'ocaml',
    'fsharp',
    'zig',
    'nim',
    'crystal',
    'dart',
    'groovy',
    'objectivec',
    'd',
    'vb',
  ];
  let src = 'fn main() {}\n';
  for (let i = 0; i < langs.length; i++) {
    src += `fn f${i}() -> i64 { ${i} }\nproject { f${i} -> "f${i}.${langs[i]}" : ${langs[i]} }\n`;
  }
  const out = checkSrc(src);
  assert(out.includes('0 error'), `26 语言应全部合法：${out.slice(0, 300)}`);
});
test('检查规则', 'N-1 native 未注册语言', () => {
  const out = checkSrc(`fn main() { let x: i64 = native cobol { 1 }; }`);
  assert(out.includes('N-1'), `native cobol 应触发 N-1：${out.slice(0, 200)}`);
});
test('检查规则', 'G-1 graph 缺 AgentLoop', () => {
  const out = checkSrc(`graph G { let x: i64 = 1; }\nfn main() {}`);
  assert(out.includes('G-1'), `无 loop graph 应触发 G-1：${out.slice(0, 200)}`);
});
// ---- v0.2.53 S-13 / G-8（hsl-fuzz 第二轮锁定） ----
test('检查规则', 'S-13 整型域：i8=300 越界报错（跨后端漂移）', () => {
  const out = checkSrc(`fn main() { let x: i8 = 300; println!("{}", x); }`);
  assert(out.includes('S-13'), `i8=300 应触发 S-13：${out.slice(0, 200)}`);
});
test('检查规则', 'S-13 整型域：u8=-1 负值报错', () => {
  const out = checkSrc(`fn main() { let x: u8 = -1; println!("{}", x); }`);
  assert(out.includes('S-13'), `u8=-1 应触发 S-13：${out.slice(0, 200)}`);
});
test('检查规则', 'S-13 整型域：const 形态同判', () => {
  const out = checkSrc(`const BAD: i16 = 65535;\nfn main() { println!("{}", BAD); }`);
  assert(out.includes('S-13'), `const i16=65535 应触发 S-13：${out.slice(0, 200)}`);
});
test('检查规则', 'S-13 整型域：边界值合法（-128/127/i64MAX/0xFF@u8）', () => {
  const out = checkSrc(
    `fn main() { let _a: i8 = -128; let _b: i8 = 127; let _c: i64 = 9223372036854775807; let _d: u8 = 255; let _e: u8 = 0xFF; let _f: u64 = 18446744073709551615; println!("ok"); }`,
  );
  assert(out.includes('0 error'), `边界值不应误报：${out.slice(0, 200)}`);
});
test('检查规则', 'S-13 整型域：无注解/非字面量不判（BigInt 任意精度既定设计）', () => {
  // v0.2.54：原样本 `big + 1`（i64::MAX+1）正是 S-15 的拦截目标（L-9 跨后端
  // 溢出漂移），已升级为专项用例；本用例保留原意图 —— 域内算术不触发 S-13。
  const out = checkSrc(
    `fn main() { let big: i64 = 9223372036854775807; let inner = big - 1; println!("{}", inner); }`,
  );
  assert(out.includes('0 error'), `非字面量运算不应触发 S-13：${out.slice(0, 200)}`);
});
test('检查规则', 'G-8 重复边：同 (from,to,guard) 二次声明报错', () => {
  const out = checkSrc(
    `enum Ev { Tick }\ngraph G { node a: i64 = 1; node b: i64 = 2; edge a -> b on Ev::Tick; edge a -> b on Ev::Tick; loop { break; } }`,
  );
  assert(out.includes('G-8'), `重复边应触发 G-8：${out.slice(0, 250)}`);
});
test('检查规则', 'G-8 合法：同向不同守卫（Vigil 惯用法）不误报', () => {
  const out = checkSrc(
    `enum Ev { Tick, Tock }\ngraph G { node a: i64 = 1; node b: i64 = 2; edge a -> b on Ev::Tick; edge a -> b on Ev::Tock; loop { break; } }`,
  );
  assert(out.includes('0 error'), `同向多守卫不应误报：${out.slice(0, 250)}`);
});
// ---- v0.2.53 S-14（hsl-fuzz 第三轮锁定：L-8 三后端真机对拍） ----
test('检查规则', 'S-14 二元类型：纯字面量 str*int 报错', () => {
  const out = checkSrc(`fn main() { let x = "abc" * 3; println!("{}", x); }`);
  assert(out.includes('S-14'), `str*int 应触发 S-14：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：变量中转 str*int 报错（v2 作用域追踪）', () => {
  const out = checkSrc(`fn main() { let s = "abc"; let x = s * 3; println!("{}", x); }`);
  assert(out.includes('S-14'), `变量中转应触发 S-14：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：bool+int 报错', () => {
  const out = checkSrc(`fn main() { let x = true + 1; println!("{}", x); }`);
  assert(out.includes('S-14'), `bool+int 应触发 S-14：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：跨类比较 str>int 报错', () => {
  const out = checkSrc(`fn main() { if "abc" > 1 { println!("gt"); } }`);
  assert(out.includes('S-14'), `跨类比较应触发 S-14：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：合法运算族零误报（数值/str+str/同型比较/bool 逻辑）', () => {
  const out = checkSrc(
    `fn main() { let _a = 1 + 2; let _b = 1.5 * 2.5; let _c = "ab" + "cd"; let _d = 3 > 2; let _e = "x" == "y"; let _f = true && _d; let h = 10 / 2; println!("{}", h); }`,
  );
  assert(out.includes('0 error'), `合法运算不应误报：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：动态值（调用/方法链/重赋值变量）保守放行', () => {
  const out = checkSrc(
    `fn main() { let n = 3; let s = "abc"; let x = n + 1; let y = s.len(); println!("{} {}", x, y); }`,
  );
  assert(out.includes('0 error'), `动态值不应误报：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 二元类型：int+float 混算报错（S1 零隐式转换下沉）', () => {
  const out = checkSrc(`fn main() { let x = 1 + 0.5; println!("{}", x); }`);
  assert(out.includes('S-14'), `int+float 混算应触发 S-14：${out.slice(0, 200)}`);
});

// ---- v0.2.54 S-15 / S-16 / S-14 v3 / L-10 / L-11（hsl-fuzz 第四轮锁定） ----
test('检查规则', 'S-15 注解域算术溢出：i64::MAX + 1 报错（四运行时漂移实录）', () => {
  const out = checkSrc(
    `fn main() { let a: i64 = 9223372036854775807; let b = a + 1; println!("{}", b); }`,
  );
  assert(out.includes('S-15'), `i64::MAX+1 应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 注解域算术溢出：u8 250 + 250 报错', () => {
  const out = checkSrc(`fn main() { let a: u8 = 250; let b = a + a; println!("{}", b); }`);
  assert(out.includes('S-15'), `u8 250+250 应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 let 注解折叠：250 + 250 对 u8 报错', () => {
  const out = checkSrc(`fn main() { let b: u8 = 250 + 250; println!("{}", b); }`);
  assert(out.includes('S-15'), `注解折叠应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 静态可证除零：5 / 0 报错', () => {
  const out = checkSrc(`fn main() { let y = 5 / 0; println!("{}", y); }`);
  assert(out.includes('S-15'), `静态除零应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 赋值域越界：let mut u8 = 0; x = 300 报错', () => {
  const out = checkSrc(`fn main() { let mut x: u8 = 0; x = 300; println!("{}", x); }`);
  assert(out.includes('S-15'), `赋值域越界应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 复合赋值域溢出：a: u8 = 250; a += 10 报错', () => {
  const out = checkSrc(`fn main() { let mut a: u8 = 250; a += 10; println!("{}", a); }`);
  assert(out.includes('S-15'), `复合赋值溢出应触发 S-15：${out.slice(0, 200)}`);
});
test('检查规则', 'S-14 v3 重赋值中转：let mut x = 3; x = "abc"; x * 2 报错', () => {
  const out = checkSrc(`fn main() { let mut x = 3; x = "abc"; let y = x * 2; println!("{}", y); }`);
  assert(out.includes('S-14'), `重赋值中转应触发 S-14：${out.slice(0, 200)}`);
});
test('检查规则', 'S-13 后缀字面量域：300u8 报错', () => {
  const out = checkSrc(`fn main() { let y = 300u8; println!("{}", y); }`);
  assert(out.includes('S-13'), `后缀域越界应触发 S-13：${out.slice(0, 200)}`);
});
test('检查规则', 'S-16 i128 静态容量：超容量字面量报错（L-10 归零实录）', () => {
  const out = checkSrc(
    `fn main() { let y = 170141183460469231731687303715884105728; println!("{}", y); }`,
  );
  assert(out.includes('S-16'), `超容量字面量应触发 S-16：${out.slice(0, 200)}`);
});
test('检查规则', 'S-15 合法族零误报：域内算术/合法后缀/域内赋值', () => {
  const out = checkSrc(
    `fn main() { let a: i64 = 9223372036854775807; let b = a - 1; let c: u8 = 250; let d = c + 5; let e = 10 / 2; let mut f: u8 = 200; f += 50; let g = 250u8; println!("{} {} {} {} {} {} {}", b, d, e, f, g, a, c); }`,
  );
  assert(out.includes('0 error'), `合法族不应误报：${out.slice(0, 250)}`);
});

// ---------------------------------------------------------------------------
// 3. 38 后端 emit + sync 闭环
// ---------------------------------------------------------------------------
test('emit', 'backends-demo 全 38 后端 emit（语法全过）', () => {
  const out = path.join(TMP, 'backends');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应全部通过：\n${r.stdout.slice(-1500)}`);
  const manifest = JSON.parse(fs.readFileSync(path.join(out, 'manifest.json'), 'utf-8')) as {
    files: { path: string; lang: string }[];
  };
  const langs = new Set(manifest.files.map((f) => f.lang));
  assert(langs.size >= 32, `应覆盖 ≥32 编程语言，实际 ${langs.size}`);
  const staticLangs = new Set(
    manifest.files
      .filter((f) => ['yaml', 'markdown', 'json', 'toml', 'ini', 'xml'].includes(f.lang))
      .map((f) => f.lang),
  );
  assertEq(staticLangs.size, 6, '应覆盖 6 静态格式');
  assert(
    !r.stdout.includes('语法✗'),
    `存在语法失败：\n${r.stdout
      .split('\n')
      .filter((l) => l.includes('语法✗'))
      .join('\n')}`,
  );
  for (const f of [
    'gen/python/describe.py',
    'gen/rust/describe.rs',
    'gen/haskell/Agent.hs',
    'gen/erlang/agent.erl',
    'config/agent.yml',
    'docs/AGENTS.md',
    'config/agent.xml',
  ]) {
    assert(fs.existsSync(path.join(out, f)), `缺文件 ${f}`);
  }
});

test('emit', '静态 json 真校验（非法红灯 / 合法绿灯）· v0.2.52', () => {
  const dir = path.join(TMP, 'staticjson');
  fs.mkdirSync(dir, { recursive: true });
  // 负例：YAML 风格内容投 .json —— v0.2.51 前无条件标 pass（tool=embedded）的盲区
  fs.writeFileSync(
    path.join(dir, 'bad.hsl'),
    `block cfg {
    this is: not json
}
project {
    cfg -> "config/bad.json" : json,
}
fn main() -> i64 { 0 }
`,
    'utf-8',
  );
  const bad = run(['emit', path.join(dir, 'bad.hsl'), '--out', path.join(dir, 'bad-out')]);
  assertEq(bad.code, 1, '非法 JSON 投射 emit 应 exit 1');
  assert(
    bad.stdout.includes('语法✗') && bad.stdout.includes('json.parse'),
    `应标注 json.parse 失败：${bad.stdout.slice(0, 300)}`,
  );
  const badManifest = JSON.parse(
    fs.readFileSync(path.join(dir, 'bad-out', 'manifest.json'), 'utf-8'),
  ) as { files: { lang: string; syntax_check: string; syntax_tool: string }[] };
  const bf = badManifest.files.find((f) => f.lang === 'json')!;
  assertEq(bf.syntax_check, 'fail', 'manifest 应记 fail');
  assertEq(bf.syntax_tool, 'json.parse', 'manifest 应记 tool=json.parse');
  // 正例：合法 JSON block（含 {{}} 插值）应绿灯且产物可真解析
  fs.writeFileSync(
    path.join(dir, 'good.hsl'),
    `const MAX_TURNS: i64 = 24;
block cfg {
    { "agent": { "max_turns": {{MAX_TURNS}} } }
}
project {
    cfg -> "config/agent.json" : json,
}
fn main() -> i64 { 0 }
`,
    'utf-8',
  );
  const good = run(['emit', path.join(dir, 'good.hsl'), '--out', path.join(dir, 'good-out')]);
  assertEq(good.code, 0, `合法 JSON emit 应 exit 0：${good.stdout.slice(-400)}`);
  const parsed = JSON.parse(
    fs.readFileSync(path.join(dir, 'good-out', 'config/agent.json'), 'utf-8'),
  ) as { agent: { max_turns: number } };
  assertEq(parsed.agent.max_turns, 24, '合法 JSON 应可解析且插值渲染正确');
});

test('emit', 'dsh emit（真实 harness 项目投射）', () => {
  const out = path.join(TMP, 'dsh');
  const r = run(['emit', 'examples/dsh/dsh.hsl', '--out', out]);
  assertEq(r.code, 0, `dsh emit 应通过：\n${r.stdout.slice(-500)}`);
  const mainPy = fs.readFileSync(path.join(out, 'src/dsh/main.py'), 'utf-8');
  assert(mainPy.includes('@dhv:source-map'), 'main.py 应含围栏');
  assert(mainPy.includes('dsh_plugins'), 'microkernel 脚手架应含插件注册表');
});

test('emit', 'scale=monolith 脚手架形态切换', () => {
  const out = path.join(TMP, 'mono');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out, '--scale', 'monolith']);
  assertEq(r.code, 0, 'monolith emit');
  const py = fs.readFileSync(path.join(out, 'gen/python/agent.py'), 'utf-8');
  assert(py.includes('demo_agent_run'), 'monolith 脚手架应含直调函数形态');
});

test('emit', '新方法映射活体翻译语义级验证（pop/sort/remove/repeat/expect/and_then）', () => {
  const dir = path.join(TMP, 'newmethods');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'gen.hsl'),
    `fn gen_vec_ops() -> i64 {
    let mut stack = vec![1, 2, 3];
    let top = stack.pop();
    stack.clear();
    let mut scores = vec![3, 1, 2];
    scores.sort();
    match top {
        Option::Some(v) => v + scores.len(),
        Option::None => 0,
    }
}
fn gen_map_ops() -> i64 {
    let mut counts: HashMap<String, i64> = HashMap::new();
    counts.insert(String::from("a"), 1);
    counts.insert(String::from("b"), 2);
    let removed = counts.remove(String::from("a"));
    match removed {
        Option::Some(v) => v + counts.len(),
        Option::None => 0,
    }
}
fn gen_option_ops() -> i64 {
    let must: i64 = Option::Some(42).expect(String::from("必须存在"));
    let fallback: i64 = Option::None.unwrap_or(-1);
    let maybe = Option::Some(5).and_then(|x| x * 2);
    match maybe {
        Option::Some(v) => must + fallback + v,
        Option::None => 0,
    }
}
fn main() {}
project {
    gen_vec_ops -> "gen_vec.py" : python,
    gen_map_ops -> "gen_map.py" : python,
    gen_option_ops -> "gen_option.py" : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'gen.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 语义级验证：执行生成的 python
  const pyCode = `
import sys
ns = {}
for mod in ['gen_vec', 'gen_map', 'gen_option']:
    src = open('${fwd(dir)}/' + mod + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['gen_vec_ops']() == 6, ns['gen_vec_ops']()
assert ns['gen_map_ops']() == 2, ns['gen_map_ops']()
assert ns['gen_option_ops']() == 51, ns['gen_option_ops']()
print('semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  try {
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('semantics-ok'), `语义验证输出异常：${stdout}`);
  } catch (e) {
    throw new Error(`生成代码语义验证失败：${(e as Error).message}`, { cause: e });
  }
});

test('emit', 'if-let 枚举变体模式活体翻译语义级验证（tuple/struct/Result）', () => {
  const dir = path.join(TMP, 'iflet');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'iflet.hsl'),
    `enum Color { Red(i32), Green(i32, i32), Named { tag: String, val: i32 } }
fn color_red(c: Color) -> i32 {
    if let Color::Red(r) = c { return r; }
    -1
}
fn color_green_sum(c: Color) -> i32 {
    if let Color::Green(a, b) = c { return a + b; }
    -1
}
fn color_named_val(c: Color) -> i32 {
    if let Color::Named { tag, val } = c { return val; }
    -1
}
fn ok_extract(r: Result<i32, String>) -> i32 {
    if let Result::Ok(v) = r { return v; }
    -1
}
fn err_extract(r: Result<i32, String>) -> i32 {
    if let Result::Err(_) = r { return 1; }
    0
}
fn main() {}
project {
    Color -> "color.py" : python,
    color_red -> "color_red.py" : python,
    color_green_sum -> "color_green_sum.py" : python,
    color_named_val -> "color_named_val.py" : python,
    ok_extract -> "ok_extract.py" : python,
    err_extract -> "err_extract.py" : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'iflet.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const pyCode = `
class Color: pass
class Red(Color):
    def __init__(self, f0): self.f0 = f0
class Green(Color):
    def __init__(self, f0, f1): self.f0 = f0; self.f1 = f1
class Named(Color):
    def __init__(self, tag, val): self.tag = tag; self.val = val
class Result: pass
class Ok(Result):
    def __init__(self, f0): self.f0 = f0
class Err(Result):
    def __init__(self, f0): self.f0 = f0

ns = {'Color': Color, 'Red': Red, 'Green': Green, 'Named': Named, 'Result': Result, 'Ok': Ok, 'Err': Err}
import os
for fn in ['color_red', 'color_green_sum', 'color_named_val', 'ok_extract', 'err_extract']:
    p = os.path.join('${fwd(dir)}', fn + '.py')
    src = open(p).read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)

assert ns['color_red'](Red(7)) == 7, ns['color_red'](Red(7))
assert ns['color_red'](Green(1, 2)) == -1
assert ns['color_green_sum'](Green(3, 4)) == 7
assert ns['color_named_val'](Named('x', 99)) == 99
assert ns['ok_extract'](Ok(42)) == 42
assert ns['ok_extract'](Err('e')) == -1
assert ns['err_extract'](Err('e')) == 1
assert ns['err_extract'](Ok(42)) == 0
print('iflet-semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  try {
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('iflet-semantics-ok'), `iflet 语义验证输出异常：${stdout}`);
  } catch (e) {
    throw new Error(`iflet 语义验证失败：${(e as Error).message}`, { cause: e });
  }
});

test('emit', 'while-let 副作用 scrutinee 语义级验证（每迭代只求值一次）', () => {
  const dir = path.join(TMP, 'whilelet');
  fs.mkdirSync(dir, { recursive: true });
  // 关键：next() 有副作用（自增计数器）；若每迭代求值两次，counter 会翻倍
  fs.writeFileSync(
    path.join(dir, 'wl.hsl'),
    `fn drain_via_counter() -> i32 {
    let mut total = 0;
    let mut cur = vec![1, 2, 3];
    while let Some(x) = cur.pop() {
        total = total + x;
    }
    total
}
fn main() {}
project {
    drain_via_counter -> "drain.py" : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'wl.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const drainPy = fs.readFileSync(path.join(dir, 'drain.py'), 'utf-8');
  // 活体翻译应成功（无 NotImplementedError）
  assert(!drainPy.includes('未翻译'), `drain 不应回退 contract：\n${drainPy}`);
  assert(drainPy.includes('while True'), `应合成 while True 形式：\n${drainPy}`);
  // 验证 scrutinee 被缓存在临时变量（_wl_N）中，避免重复求值
  assert(/_wl_\d+/.test(drainPy), `应 hoist 到 _wl_N 临时变量：\n${drainPy}`);

  const pyCode = `
ns = {}
src = open('${fwd(dir)}/drain.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['drain_via_counter']() == 6, ns['drain_via_counter']()
print('whilelet-semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  try {
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('whilelet-semantics-ok'), `whilelet 语义验证输出异常：${stdout}`);
  } catch (e) {
    throw new Error(`whilelet 语义验证失败：${(e as Error).message}`, { cause: e });
  }
});

test('emit', 'Some(x) / Ok(x) 单段简写归一化（与 Option::Some(x) / Result::Ok(x) 等价）', () => {
  const dir = path.join(TMP, 'shorthand');
  fs.mkdirSync(dir, { recursive: true });
  // 两版等价代码：一版用完整路径，一版用简写
  fs.writeFileSync(
    path.join(dir, 'long.hsl'),
    `fn drain_long() -> i32 {
    let mut total = 0;
    let mut cur = vec![1, 2, 3];
    while let Option::Some(x) = cur.pop() { total = total + x; }
    total
}
fn main() {}
project { drain_long -> "drain_long.py" : python }`,
  );
  fs.writeFileSync(
    path.join(dir, 'short.hsl'),
    `fn drain_short() -> i32 {
    let mut total = 0;
    let mut cur = vec![1, 2, 3];
    while let Some(x) = cur.pop() { total = total + x; }
    total
}
fn main() {}
project { drain_short -> "drain_short.py" : python }`,
  );
  const r1 = run(['emit', path.join(dir, 'long.hsl'), '--out', dir]);
  assertEq(r1.code, 0, `long emit 应通过：${r1.stdout}`);
  const r2 = run(['emit', path.join(dir, 'short.hsl'), '--out', dir]);
  assertEq(r2.code, 0, `short emit 应通过：${r2.stdout}`);
  const longPy = fs.readFileSync(path.join(dir, 'drain_long.py'), 'utf-8');
  const shortPy = fs.readFileSync(path.join(dir, 'drain_short.py'), 'utf-8');
  // 两版应都活体翻译（无 NotImplementedError）
  assert(!longPy.includes('未翻译'), `long 不应回退 contract`);
  assert(!shortPy.includes('未翻译'), `short 不应回退 contract`);
  // 执行两版 python 验证语义一致
  const pyVerify = `
ns = {}
for mod in ['drain_long', 'drain_short']:
    src = open('${fwd(dir)}/' + mod + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['drain_long']() == 6, ns['drain_long']()
assert ns['drain_short']() == 6, ns['drain_short']()
print('shorthand-semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  try {
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('shorthand-semantics-ok'), `shorthand 语义验证输出异常：${stdout}`);
  } catch (e) {
    throw new Error(`shorthand 语义验证失败：${(e as Error).message}`, { cause: e });
  }
});

test('emit', '解析器回归：块表达式后跟尾表达式不再被误解析为二元', () => {
  // 这是 v0.3 修复的 parser bug：while let { ... } -1 应为两条语句（while-let + 尾表达式），
  // 而非 binary(whilelet, '-', 1)。验证方法：尾表达式 -1 应作为函数返回值（return -1），
  // 而非被吞掉
  const dir = path.join(TMP, 'blocktail');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'bt.hsl'),
    `fn first_ok() -> i32 {
    while true {
        if true { return 42; }
        break;
    }
    -1
}
fn main() {}
project { first_ok -> "first_ok.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'bt.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'first_ok.py'), 'utf-8');
  // 应活体翻译
  assert(!py.includes('未翻译'), `不应回退 contract：\n${py}`);
  // 尾 -1 应作为 return 出现（即不被吞掉）
  assert(/return\s*\(?-1\)?/.test(py), `尾 -1 应翻译为 return -1：\n${py}`);
});

test('emit', 'if-let 函数尾值语义（分支产出 return）+ Vec::get 越界返回 None', () => {
  // v1.4.3：if-let 在尾位置现为值语义（对齐 match/if）；Vec::get 越界 → None（对齐 interp，闭合 #17）
  const dir = path.join(TMP, 'iflet-tail');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'it.hsl'),
    `fn pick(v: Vec<i64>) -> i64 {
    if let Option::Some(x) = v.get(0) { x + 100 } else { -1 }
}
fn main() {}
project { pick -> "pick.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'it.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'pick.py'), 'utf-8');
  assert(!py.includes('未翻译'), `不应回退 contract：\n${py}`);
  assert(py.includes('_dhv_get'), `Vec::get 应映射到 _dhv_get 助手（Option 语义）：\n${py}`);
  const pyVerify = `
ns = {}
src = open('${fwd(dir)}/pick.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['pick']([5, 6]) == 105, ns['pick']([5, 6])
assert ns['pick']([]) == -1, ns['pick']([])
print('iflet-tail-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('iflet-tail-ok'), `if-let 尾语义验证异常：${stdout}`);
});

test('emit', 'match 臂内嵌套 if 保留值语义（回归：静默丢失 return 的 bug）', () => {
  // v1.4.3 修复：blockIntoValue 曾把 asValue 块尾的 if/match 降级为语句 → g(1) 返回 None 而非 10
  const dir = path.join(TMP, 'nested-if');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'n.hsl'),
    `fn g(x: i64) -> i64 {
    match x {
        1 => { if x > 0 { 10 } else { 20 } }
        _ => 30,
    }
}
fn main() {}
project { g -> "g.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'n.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'g.py'), 'utf-8');
  assert(!py.includes('未翻译'), `不应回退 contract：\n${py}`);
  assert(/return\s*10/.test(py), `嵌套 if 分支应产出 return 10：\n${py}`);
  const pyVerify = `
ns = {}
src = open('${fwd(dir)}/g.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['g'](1) == 10, ns['g'](1)
assert ns['g'](2) == 30, ns['g'](2)
print('nested-if-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('nested-if-ok'), `嵌套 if 语义验证异常：${stdout}`);
});

test('emit', 'else if let / else if 链（elif 改写）', () => {
  const dir = path.join(TMP, 'elseif-let');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'e.hsl'),
    `fn h(a: Option<i64>, b: Option<i64>) -> String {
    if let Option::Some(x) = a { format!("first:{}", x) } else if let Option::Some(y) = b { format!("second:{}", y) } else { String::from("none") }
}
fn main() {}
project { h -> "h.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'e.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'h.py'), 'utf-8');
  assert(!py.includes('未翻译'), `不应回退 contract：\n${py}`);
  assert(py.includes('elif'), `else-if-let 链应改写为 elif：\n${py}`);
  const pyVerify = `
ns = {}
src = open('${fwd(dir)}/h.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['h'](7, None) == 'first:7', ns['h'](7, None)
assert ns['h'](None, 8) == 'second:8', ns['h'](None, 8)
assert ns['h'](None, None) == 'none', ns['h'](None, None)
print('elseif-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('elseif-ok'), `else-if-let 语义验证异常：${stdout}`);
});

test(
  'emit',
  '新方法映射语义级验证（clamp/floor/round/pow/fold/any/all/trim_start/char_at/or/get×2）',
  () => {
    const dir = path.join(TMP, 'methods-tour');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'm.hsl'),
      `fn num_tour(x: f64) -> i64 {
    let clamped = x.clamp(0.0, 10.0);
    let floored = clamped.floor() as i64;
    floored
}
fn agg_tour(v: Vec<i64>) -> i64 {
    let total = v.fold(0, |acc, n| acc + n);
    let doubled = v.map(|n| n * 2);
    total + doubled.sum() - v.len() as i64
}
fn pred_tour(v: Vec<i64>) -> bool {
    v.any(|n| n > 3) && v.all(|n| n >= 0)
}
fn str_tour(s: String) -> String {
    let padded = s.trim_start();
    let head = padded.char_at(0);
    format!("{}|{}", padded.to_uppercase(), head)
}
fn opt_tour(a: Option<i64>, b: Option<i64>) -> i64 {
    a.or(b).unwrap_or(-1)
}
fn get_tour(v: Vec<i64>, m: HashMap<String, i64>) -> i64 {
    let x = v.get(1).unwrap_or(0);
    let y = m.get("k").unwrap_or(7);
    x + y
}
fn main() {}
project {
    num_tour -> "num_tour.py" : python,
    agg_tour -> "agg_tour.py" : python,
    pred_tour -> "pred_tour.py" : python,
    str_tour -> "str_tour.py" : python,
    opt_tour -> "opt_tour.py" : python,
    get_tour -> "get_tour.py" : python,
}`,
    );
    const r = run(['emit', path.join(dir, 'm.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
    const pyVerify = `
ns = {}
for fn in ['num_tour', 'agg_tour', 'pred_tour', 'str_tour', 'opt_tour', 'get_tour']:
    src = open('${fwd(dir)}/' + fn + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['num_tour'](15.7) == 10, ns['num_tour'](15.7)
assert ns['num_tour'](-2.5) == 0, ns['num_tour'](-2.5)
assert ns['agg_tour']([1, 2, 3]) == 15, ns['agg_tour']([1, 2, 3])
assert ns['pred_tour']([1, 4]) == True, ns['pred_tour']([1, 4])
assert ns['pred_tour']([1, 2]) == False, ns['pred_tour']([1, 2])
assert ns['str_tour']('  hi') == 'HI|h', repr(ns['str_tour']('  hi'))
assert ns['opt_tour'](None, None) == -1, ns['opt_tour'](None, None)
assert ns['get_tour']([5, 6], {}) == 13, ns['get_tour']([5, 6], {})
assert ns['get_tour']([], {'k': 3}) == 3, ns['get_tour']([], {'k': 3})
print('methods-tour-ok')
`;
    fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('methods-tour-ok'), `新方法语义验证异常：${stdout}`);
  },
);

test('emit', 'Option::map 类型感知分发（与 Vec::map 同名不同义）', () => {
  const dir = path.join(TMP, 'opt-map');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'om.hsl'),
    `fn opt_map(o: Option<i64>) -> Option<i64> {
    o.map(|n| n * 10)
}
fn vec_map(v: Vec<i64>) -> Vec<i64> {
    v.map(|n| n + 1)
}
fn main() {}
project {
    opt_map -> "opt_map.py" : python,
    vec_map -> "vec_map.py" : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'om.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const pyVerify = `
ns = {}
for fn in ['opt_map', 'vec_map']:
    src = open('${fwd(dir)}/' + fn + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['opt_map'](5) == 50, ns['opt_map'](5)
assert ns['opt_map'](None) is None, ns['opt_map'](None)
assert ns['vec_map']([1, 2]) == [2, 3], ns['vec_map']([1, 2])
print('opt-map-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('opt-map-ok'), `Option::map 分发验证异常：${stdout}`);
});

// ---------------------------------------------------------------------------
// v0.2.72.1（H1 修复）：vec![expr; n] 重复形态 —— 此前五路径分歧
// （check 双过 / run 崩 <macro> 解析 / emit 崩 <macro-emit> / py 产物非法 [0;3]）
// ---------------------------------------------------------------------------
test('vec 重复形态', 'run: vec![0; 3] 得长度 3（此前 <macro> 解析崩）', () => {
  const f = path.join(TMP, 'vec-repeat-run.hsl');
  fs.writeFileSync(
    f,
    `export fn main() -> i32 {
    let v = vec![0; 3];
    println!("{}", v.len());
    0
}
`,
  );
  const r = run(['run', f, '--quiet']);
  assertEq(r.code, 0, `run 应通过（exit=${r.code}）：${r.stderr || r.stdout}`);
  assert(r.stdout.includes('3'), `应打印长度 3：${r.stdout}`);
});

test('vec 重复形态', 'run: 表达式元素 + 变量次数（vec![3 + 4; n]）', () => {
  const f = path.join(TMP, 'vec-repeat-expr.hsl');
  fs.writeFileSync(
    f,
    `export fn main() -> i32 {
    let n = 2;
    let v = vec![3 + 4; n];
    println!("{} {}", v.len(), v.get(0).unwrap());
    0
}
`,
  );
  const r = run(['run', f, '--quiet']);
  assertEq(r.code, 0, `run 应通过（exit=${r.code}）：${r.stderr || r.stdout}`);
  assert(r.stdout.includes('2 7'), `应打印「2 7」：${r.stdout}`);
});

test('vec 重复形态', 'emit: python [x] * n 真实执行 + rust vec![x; n]（多后端语法面）', () => {
  const dir = path.join(TMP, 'vec-repeat-emit');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vr.hsl'),
    `export fn main() -> i32 {
    let v = vec![0; 3];
    println!("{}", v.len());
    0
}
project {
    main -> "m.py" : python,
    main -> "m.rs" : rust,
    main -> "m.ts" : typescript,
    main -> "m.go" : go,
    main -> "m.cpp" : cpp,
}
`,
  );
  const r = run(['emit', path.join(dir, 'vr.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  assert(!r.stdout.includes('语法✗'), `不应有语法失败：\n${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'm.py'), 'utf-8');
  assert(py.includes('[0] * (3)'), `python 产物应为 [0] * (3)`);
  const rs = fs.readFileSync(path.join(dir, 'm.rs'), 'utf-8');
  assert(rs.includes('vec![0; 3]'), `rust 产物应为 vec![0; 3]`);
  const pyOut = execFileSync(pyExe(), [path.join(dir, 'm.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(pyOut.includes('3'), `python 产物执行应打印 3：${pyOut}`);
});

// ---------------------------------------------------------------------------
// v0.2.72.3（H5 / B-41）：char::is_ascii_* 谓词族补齐 —— 此前
// `s.chars().filter(|c| c.is_ascii_digit())` check 静默过、run 崩
// 「String 没有方法 "is_ascii_digit"」（闭包参数无注解 → S-19 保守放行；
// 且 CHAR_METHODS 无此族）。修复 = interp +11 谓词、emit 五后端映射
// （py 组合式 / ts-js 正则 / rust 原生 / go-cpp 助手），语义与 rust
// char::is_ascii_* 精确对齐（仅 ASCII 域判真，非 ASCII 一律 false）。
// ---------------------------------------------------------------------------
test('v0.2.72.3 H5', 'run: B-41 原病灶 —— chars().filter(|c| c.is_ascii_digit()) 此前崩', () => {
  const f = path.join(TMP, 'ascii-filter.hsl');
  fs.writeFileSync(
    f,
    `export fn main() -> i32 {
    let s: String = String::from("a1b2-c3");
    let d = s.chars().filter(|c| c.is_ascii_digit()).collect();
    println!("{}", d.len());
    0
}
`,
  );
  const r = run(['run', f, '--quiet']);
  assertEq(
    r.code,
    0,
    `run 应通过（此前「String 没有方法 is_ascii_digit」崩）：${r.stderr || r.stdout}`,
  );
  assert(r.stdout.includes('3'), `"a1b2-c3" 应滤出 3 个数字：${r.stdout}`);
});

test('v0.2.72.3 H5', 'run: 谓词族语义（digit/hex/ws/punct/control/非 ASCII 对拍）', () => {
  const f = path.join(TMP, 'ascii-preds.hsl');
  fs.writeFileSync(
    f,
    `export fn main() -> i32 {
    println!("{}", String::from("7").is_ascii_digit());
    println!("{}", String::from("a").is_ascii_digit());
    println!("{}", String::from("f").is_ascii_hexdigit());
    println!("{}", String::from("g").is_ascii_hexdigit());
    println!("{}", String::from(" ").is_ascii_whitespace());
    println!("{}", String::from("-").is_ascii_punctuation());
    println!("{}", String::from("\\n").is_ascii_control());
    println!("{}", String::from("\\u{e9}").is_ascii_alphabetic());
    println!("{}", String::from("\\u{e9}").is_ascii());
    0
}
`,
  );
  const r = run(['run', f, '--quiet']);
  assertEq(r.code, 0, `run 应通过：${r.stderr || r.stdout}`);
  const vals = r.stdout
    .trim()
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l === 'true' || l === 'false');
  assertEq(vals.length, 9, `应打印 9 个布尔：${r.stdout}`);
  assertEq(
    vals.join(' '),
    'true false true false true true true false false',
    `谓词族取值应精确对拍（含非 ASCII false）：${vals.join(' ')}`,
  );
});

test('v0.2.72.3 H5', 'check: 多字符字面量直呼 is_ascii_digit 仍拦（S-19 负例不缩水）', () => {
  const out = checkSrc(`fn main() -> i64 {
    let x = "ab".is_ascii_digit();
    println!("{}", x);
    0
}`);
  assert(
    out.includes('error[S-19]'),
    `多字符字面量应触发 S-19（char 面越界）：${out.slice(0, 300)}`,
  );
  const ok = checkSrc(`fn main() -> i64 {
    let a = "7".is_ascii_digit();
    println!("{}", a);
    0
}`);
  assert(ok.includes('0 error'), `单字符字面量直呼不应误报：${ok.slice(0, 300)}`);
});

test('v0.2.72.3 H5', 'emit: is_ascii_digit 五后端映射（py 产物真实执行对拍）', () => {
  const dir = path.join(TMP, 'ascii-emit');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'asc.hsl'),
    `export fn is_num_char(c: String) -> bool {
    c.is_ascii_digit()
}
project {
    is_num_char -> "n.py" : python,
    is_num_char -> "n.ts" : typescript,
    is_num_char -> "n.go" : go,
    is_num_char -> "n.cpp" : cpp,
    is_num_char -> "n.rs" : rust,
}
`,
  );
  const r = run(['emit', path.join(dir, 'asc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  assert(!r.stdout.includes('语法✗'), `不应有语法失败：\n${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'n.py'), 'utf-8');
  assert(
    py.includes('len(c) == 1 and c.isascii() and c.isdigit()'),
    `python 产物应为 ASCII 组合式：\n${py.slice(0, 800)}`,
  );
  const ts = fs.readFileSync(path.join(dir, 'n.ts'), 'utf-8');
  assert(ts.includes('/^[0-9]$/.test(c)'), `ts 产物应为锚定正则：\n${ts.slice(0, 600)}`);
  const rs = fs.readFileSync(path.join(dir, 'n.rs'), 'utf-8');
  assert(rs.includes('c.is_ascii_digit()'), `rust 产物应为原生方法：\n${rs.slice(0, 400)}`);
  const go = fs.readFileSync(path.join(dir, 'n.go'), 'utf-8');
  assert(
    go.includes('_dhvIsAsciiDigit(c)') && go.includes('func _dhvIsAsciiDigit(s string) bool'),
    `go 产物应含助手调用+定义：\n${go.slice(0, 400)}`,
  );
  const cpp = fs.readFileSync(path.join(dir, 'n.cpp'), 'utf-8');
  assert(
    cpp.includes('_dhvIsAsciiDigit(c)') && cpp.includes('inline bool _dhvIsAsciiDigit'),
    `cpp 产物应含助手调用+定义：\n${cpp.slice(0, 400)}`,
  );
  // python 产物真实执行对拍（interp 同源语义：'7' true / 'a' false / 'é' false）
  const drv = `import importlib.util\nspec = importlib.util.spec_from_file_location("n", ${JSON.stringify(fwd(path.join(dir, 'n.py')))})\nm = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(m)\nprint(m.is_num_char("7"), m.is_num_char("a"), m.is_num_char("é"))`;
  const pyOut = execFileSync(pyExe(), ['-c', drv], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(
    pyOut.trim() === 'True False False',
    `python 产物执行应为 True False False，实际 ${pyOut.trim()}`,
  );
});

test(
  'v0.2.72.3 H5',
  'cpp g++ 编译级：_dhvIsAsciiDigit/_dhvIsAsciiUpper 助手与 interp 语义对齐',
  () => {
    if (!needCpp23()) return; // 无 g++ / 不支持 C++23 跳过（非失败）
    const dir = path.join(TMP, 'ascii-cpp');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'a.hsl'),
      `export fn is_num_char(c: String) -> bool {
    c.is_ascii_digit()
}
export fn is_up_char(c: String) -> bool {
    c.is_ascii_uppercase()
}
project {
    is_num_char -> "n.cpp" : cpp,
    is_up_char -> "u.cpp" : cpp,
}
`,
    );
    const r = run(['emit', path.join(dir, 'a.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
    execFileSync(
      'g++',
      ['-std=c++23', '-c', path.join(dir, 'n.cpp'), '-o', path.join(dir, 'n.o')],
      { timeout: 60_000 },
    );
    execFileSync(
      'g++',
      ['-std=c++23', '-c', path.join(dir, 'u.cpp'), '-o', path.join(dir, 'u.o')],
      { timeout: 60_000 },
    );
    const main = `#include <cstdint>
#include <cstdio>
#include <string>
bool is_num_char(std::string c);
bool is_up_char(std::string c);
int main() {
    printf("%d %d %d %d %d\\n",
        is_num_char("7") ? 1 : 0, is_num_char("a") ? 1 : 0, is_num_char("\xC3\xA9") ? 1 : 0,
        is_up_char("A") ? 1 : 0, is_up_char("a") ? 1 : 0);
    return 0;
}
`;
    fs.writeFileSync(path.join(dir, 'main.cpp'), main);
    execFileSync(
      'g++',
      [
        '-std=c++23',
        path.join(dir, 'main.cpp'),
        path.join(dir, 'n.o'),
        path.join(dir, 'u.o'),
        '-o',
        path.join(dir, 'asc-test'),
      ],
      { timeout: 60_000 },
    );
    const stdout = execFileSync(path.join(dir, 'asc-test'), { encoding: 'utf-8', timeout: 30_000 });
    // interp 语义：7→1 a→0 é→0（非 ASCII false）· A→1 a→0
    assert(
      stdout.trim() === '1 0 0 1 0',
      `g++ 产物语义应与 interp 逐位对齐（1 0 0 1 0），实际 ${stdout.trim()}`,
    );
  },
);

test('emit', 'java/kotlin/swift contract 声明语法质量（class 包装 + 类型后置冒号）', () => {
  const dir = path.join(TMP, 'contract-qual');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'c.hsl'),
    `struct Task {
    id: i64,
    title: String,
    done: bool,
}
enum Status {
    Pending,
    Running { progress: f64 },
    Failed(String),
}
trait Runner {
    fn run(&self, t: &Task) -> Result<Status, String>;
}
fn describe(t: &Task) -> String { t.title.clone() }
fn main() {}
project {
    describe -> "Cq.java" : java,
    describe -> "cq.kt" : kotlin,
    describe -> "Cq.swift" : swift,
    Task -> "Cq.java" : java,
    Status -> "Cq.java" : java,
    Runner -> "Cq.java" : java,
}`,
  );
  const r = run(['emit', path.join(dir, 'c.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // Java：类型顶层合法（record/sealed/interface）；顶层函数非法 → 宿主 class Dhv<Stem>
  // （Task 20 重构：旧版全项嵌进 public class 有两个非法点 —— public 类名不匹配文件名 +
  // 同模块多文件 wrapper 重名；新版类型顶层 → 同包裸名互见，跨文件引用无需限定）
  const java = fs.readFileSync(path.join(dir, 'Cq.java'), 'utf-8');
  assert(/^record Task\(/m.test(java), `Java struct 应为顶层 record：\n${java}`);
  assert(/^sealed interface Status/m.test(java), `Java enum 应为顶层 sealed interface：\n${java}`);
  assert(/^interface Runner/m.test(java), `Java trait 应为顶层 interface：\n${java}`);
  assert(/^class DhvCq \{/m.test(java), `Java fn 应有宿主 class DhvCq：\n${java}`);
  assert(!/^public class/m.test(java), `Java 不应有 public class（文件名不匹配即非法）：\n${java}`);
  assert(/static String describe\(Task t\)/.test(java), `Java fn 应为 static 成员方法：\n${java}`);
  // 跨文件引用裸名可见性：签名中 Task 未限定（同包顶层 record）
  assert(/describe\(Task t\)/.test(java), `签名引用 Task 应为裸名（顶层同包互见）：\n${java}`);
  // Kotlin：类型后置冒号 fun describe(t: Task): String
  const kt = fs.readFileSync(path.join(dir, 'cq.kt'), 'utf-8');
  assert(/fun describe\(t: Task\): String/.test(kt), `Kotlin 签名应为类型后置：\n${kt}`);
  // Swift：类型后置冒号 func describe(t: Task) -> String
  const swift = fs.readFileSync(path.join(dir, 'Cq.swift'), 'utf-8');
  assert(/func describe\(t: Task\) -> String/.test(swift), `Swift 签名应为类型后置：\n${swift}`);
});

test('emit', 'TypeScript get 类型感知（Vec 下标 / Map.get 均带 ?? null）', () => {
  const dir = path.join(TMP, 'ts-get');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 't.hsl'),
    `fn probe(v: Vec<i64>, m: HashMap<String, i64>) -> i64 {
    let a = v.get(0).unwrap_or(-1);
    let b = m.get("x").unwrap_or(-2);
    a + b
}
fn main() {}
project { probe -> "probe.ts" : typescript }`,
  );
  const r = run(['emit', path.join(dir, 't.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const ts = fs.readFileSync(path.join(dir, 'probe.ts'), 'utf-8');
  assert(!ts.includes('未翻译'), `不应回退 contract：\n${ts}`);
  assert(/v\[0\] \?\? null/.test(ts), `Vec::get 应为下标 + ?? null（Option 语义）：\n${ts}`);
  assert(/m\.get\("x"\) \?\? null/.test(ts), `HashMap::get 应为 Map.get + ?? null：\n${ts}`);
});

// ---------------------------------------------------------------------------
// v1.4.4 扩面：新方法映射 / 元组下标 / 跨文件类型依赖 / cpp 编译级验证
// ---------------------------------------------------------------------------
function hasTool(tool: string): boolean {
  try {
    execFileSync('which', [tool], { encoding: 'utf-8', timeout: 5_000 });
    return true;
  } catch {
    return false;
  }
}

/** g++ 是否支持 -std=c++23（生成物用 C++17 CTAD + C++20/23 特性；老编译器如实跳过而非失败） */
let cpp23Cache: boolean | undefined;
function hasCpp23(): boolean {
  if (cpp23Cache !== undefined) return cpp23Cache;
  const probe = fs.mkdtempSync(path.join(os.tmpdir(), 'hsl-cxx-'));
  const src = path.join(probe, 'p.cpp');
  fs.writeFileSync(
    src,
    '#include <variant>\nint main(){return std::holds_alternative<int>(std::variant<int,int>(1))?0:1;}\n',
  );
  try {
    execFileSync('g++', ['-std=c++23', '-c', src, '-o', path.join(probe, 'p.o')], {
      timeout: 30_000,
      stdio: 'pipe',
    });
    cpp23Cache = true;
  } catch {
    cpp23Cache = false;
  } finally {
    rmrf(probe);
  }
  return cpp23Cache;
}

/**
 * cpp 真编译用例的前置：g++ 在场且支持 -std=c++23。缺席时打印跳过原因再返回 false ——
 * 跳过必须可见（此前 23 处 `if (!hasTool('g++') || !hasCpp23()) return;` 静默吞掉）。
 */
function needCpp23(): boolean {
  if (!hasTool('g++')) {
    console.log('        ⊘ 跳过：PATH 上没有 g++（本用例要真编译 cpp 生成物）');
    return false;
  }
  if (!hasCpp23()) {
    console.log('        ⊘ 跳过：g++ 不支持 -std=c++23（生成物用 C++20/23 特性）');
    return false;
  }
  return true;
}

/** v1.4.10：go 工具链探测（PATH 或 ~/opt/go1.27 用户级安装）——真机编译级验证 */
function goBin(): string | null {
  for (const c of ['go', path.join(os.homedir(), 'opt/go1.27/bin/go')]) {
    try {
      execFileSync(c, ['version'], { encoding: 'utf-8', timeout: 5_000 });
      return c;
    } catch {
      /* next */
    }
  }
  return null;
}

/** v1.4.10：rustc/cargo 探测（PATH 或 ~/.cargo/bin） */
function rustcBin(): string | null {
  for (const c of ['rustc', path.join(os.homedir(), '.cargo/bin/rustc')]) {
    try {
      execFileSync(c, ['--version'], { encoding: 'utf-8', timeout: 5_000 });
      return c;
    } catch {
      /* next */
    }
  }
  return null;
}

test(
  'emit',
  'v1.4.4 新方法映射语义级验证（strip/find/position/enumerate/cloned/Vec insert/remove/Map remove Option）',
  () => {
    const dir = path.join(TMP, 'v144-methods');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'v.hsl'),
      `fn strip_tour(s: String) -> String {
    let a = s.strip_prefix("ab").unwrap_or("NONE");
    let b = s.strip_suffix("yz").unwrap_or("NONE");
    format!("{}|{}", a, b)
}
fn find_tour(s: String) -> i64 {
    s.find("ll").unwrap_or(-1)
}
fn pos_tour(v: Vec<i64>) -> i64 {
    v.position(|n| n > 3).unwrap_or(-1)
}
fn enum_tour(v: Vec<String>) -> String {
    let pairs = v.enumerate();
    let first = pairs[0];
    format!("{}:{}", first.0, first.1)
}
fn vec_ins_rem() -> i64 {
    let mut v: Vec<i64> = vec![1, 2, 5];
    v.insert(2, 3);
    let removed = v.remove(0);
    v[0] + removed
}
fn map_remove_opt(m: HashMap<String, i64>) -> i64 {
    let a = m.remove("a").unwrap_or(-1);
    let b = m.remove("zz").unwrap_or(-2);
    a + b
}
fn cloned_tour(o: Option<i64>) -> i64 {
    o.cloned().unwrap_or(-9)
}
fn main() {}
project {
    strip_tour -> "strip_tour.py" : python,
    find_tour -> "find_tour.py" : python,
    pos_tour -> "pos_tour.py" : python,
    enum_tour -> "enum_tour.py" : python,
    vec_ins_rem -> "vec_ins_rem.py" : python,
    map_remove_opt -> "map_remove_opt.py" : python,
    cloned_tour -> "cloned_tour.py" : python,
}`,
    );
    const r = run(['emit', path.join(dir, 'v.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
    const pyVerify = `
ns = {}
for fn in ['strip_tour', 'find_tour', 'pos_tour', 'enum_tour', 'vec_ins_rem', 'map_remove_opt', 'cloned_tour']:
    src = open('${fwd(dir)}/' + fn + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['strip_tour']('abcdef') == 'cdef|NONE', repr(ns['strip_tour']('abcdef'))
assert ns['strip_tour']('abyz') == 'yz|ab', repr(ns['strip_tour']('abyz'))
assert ns['strip_tour']('xy') == 'NONE|NONE', repr(ns['strip_tour']('xy'))
assert ns['find_tour']('hello') == 2, ns['find_tour']('hello')
assert ns['find_tour']('helo') == -1, ns['find_tour']('helo')
assert ns['pos_tour']([1, 4, 2]) == 1, ns['pos_tour']([1, 4, 2])
assert ns['pos_tour']([1, 2]) == -1, ns['pos_tour']([1, 2])
assert ns['enum_tour'](['x', 'y']) == '0:x', repr(ns['enum_tour'](['x', 'y']))
assert ns['vec_ins_rem']() == 3, ns['vec_ins_rem']()
assert ns['map_remove_opt']({'a': 5}) == 3, ns['map_remove_opt']({'a': 5})
assert ns['map_remove_opt']({}) == -3, ns['map_remove_opt']({})
assert ns['cloned_tour'](None) == -9, ns['cloned_tour'](None)
assert ns['cloned_tour'](None) == -9
print('v144-methods-ok')
`;
    fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
    const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('v144-methods-ok'), `v1.4.4 方法语义验证异常：${stdout}`);
  },
);

test('emit', '元组下标访问生成端修复（t.0 → py/ts 下标 t[0]；rust 原生 t.0）', () => {
  const dir = path.join(TMP, 'tuple-idx');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'tu.hsl'),
    `fn tup() -> i64 {
    let t = (10, 20);
    let a = t.0;
    let b = t.1;
    a * 10 + b
}
fn main() {}
project {
    tup -> "tup.py" : python,
    tup -> "tup.ts" : typescript,
    tup -> "tup.rs" : rust,
}`,
  );
  const r = run(['emit', path.join(dir, 'tu.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'tup.py'), 'utf-8');
  const ts = fs.readFileSync(path.join(dir, 'tup.ts'), 'utf-8');
  const rs = fs.readFileSync(path.join(dir, 'tup.rs'), 'utf-8');
  assert(/t\[0\]/.test(py) && /t\[1\]/.test(py), `python 元组访问应为下标：\n${py}`);
  assert(py.includes('t = (10, 20)'), `python 元组字面量：\n${py}`);
  assert(/t\[0\]/.test(ts), `ts 元组访问应为下标：\n${ts}`);
  assert(/t\.0/.test(rs), `rust 应保持原生 t.0：\n${rs}`);
  // 语义级：python exec
  const pyVerify = `
ns = {}
src = open('${fwd(dir)}/tup.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['tup']() == 120, ns['tup']()
print('tuple-idx-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('tuple-idx-ok'), `元组语义验证异常：${stdout}`);
});

test('emit', 'manifest 诚实边界：full/logic 文件的 contract_fallbacks 逐块记录', () => {
  const dir = path.join(TMP, 'cbf');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'cbf.hsl'),
    `fn pure(x: i64) -> i64 { x * 2 }
fn with_native() -> i64 {
    let v: i64 = native typescript {
        return 6 * 7;
    };
    v
}
fn main() {}
project {
    pure       -> "pure.py"  : python,
    with_native -> "nat.py"  : python,
    with_native -> "nat.rs"  : rust,
}`,
  );
  const r = run(['emit', path.join(dir, 'cbf.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'manifest.json'), 'utf-8')) as {
    files: { path: string; tier: string; contract_fallbacks?: string[] }[];
  };
  const byPath = new Map(manifest.files.map((f) => [f.path, f]));
  const pure = byPath.get('pure.py')!;
  const natPy = byPath.get('nat.py')!;
  const natRs = byPath.get('nat.rs')!;
  // 活体文件：无 contract_fallbacks 字段
  assert(
    pure.tier === 'full' && !pure.contract_fallbacks,
    `pure.py 应为 full 且无回退：${JSON.stringify(pure)}`,
  );
  // full 语言中回退的块被逐名记录（tier 仍是语言能力级）
  assert(
    natPy.tier === 'full' && natPy.contract_fallbacks?.includes('with_native'),
    `nat.py 应记录 contract_fallbacks=["with_native"]：${JSON.stringify(natPy)}`,
  );
  // logic 语言同样记录
  assert(
    natRs.tier === 'logic' && natRs.contract_fallbacks?.includes('with_native'),
    `nat.rs 应记录 contract_fallbacks=["with_native"]：${JSON.stringify(natRs)}`,
  );
  // 清单行也带回退标记（人类可读）
  assert(r.stdout.includes('with_native 回退 contract'), `emit 列表应显示回退标记：\n${r.stdout}`);
});

test('emit', '跨文件类型依赖接线（py from-import / ts import / rs use / cpp 内联）', () => {
  const out = path.join(TMP, 'xfile');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应零警告通过：\n${r.stdout}`);
  assert(
    !r.stdout.includes('⚠'),
    `不应有依赖告警：\n${r.stdout
      .split('\n')
      .filter((l) => l.includes('⚠'))
      .join('\n')}`,
  );
  const py = fs.readFileSync(path.join(out, 'gen/python/summarize.py'), 'utf-8');
  assert(
    py.includes('from toolresult import ToolResult'),
    `python 应有 from-import：\n${py.slice(0, 900)}`,
  );
  const ts = fs.readFileSync(path.join(out, 'gen/typescript/summarize.ts'), 'utf-8');
  assert(
    ts.includes("import { ToolResult } from './toolresult';"),
    `ts 应有相对 import：\n${ts.slice(0, 900)}`,
  );
  const rs = fs.readFileSync(path.join(out, 'gen/rust/summarize.rs'), 'utf-8');
  assert(rs.includes('use crate::'), `rust 应有 use crate:: 约定：\n${rs.slice(0, 600)}`);
  const cpp = fs.readFileSync(path.join(out, 'gen/cpp/summarize.cpp'), 'utf-8');
  assert(
    cpp.includes('struct ToolResult') && cpp.includes('跨文件类型依赖'),
    `cpp 应内联 ToolResult 声明：\n${cpp.slice(0, 1400)}`,
  );
  const dcpp = fs.readFileSync(path.join(out, 'gen/cpp/describe.cpp'), 'utf-8');
  assert(
    dcpp.includes('using Action = std::variant'),
    `cpp describe 应内联未投射的 Action：\n${dcpp.slice(0, 1400)}`,
  );
});

test('emit', 'X-1 警告回归（引用未投射类型 → 退出码 1 + 诚实告警）', () => {
  const dir = path.join(TMP, 'x1-warn');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'x.hsl'),
    `enum Color { Red }
fn paint(c: Color) -> String {
    match c {
        Color::Red => String::from("r"),
    }
}
fn main() {}
project { paint -> "paint.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'x.hsl'), '--out', dir]);
  assertEq(r.code, 1, `X-1 警告应致退出码 1（exit=${r.code}）`);
  assert(r.stdout.includes('X-1'), `应含 X-1 告警：${r.stdout.slice(-400)}`);
  assert(r.stdout.includes('Color'), `告警应指名类型：${r.stdout.slice(-400)}`);
});

test('emit', 'cpp g++ 编译级验证（backends-demo 全 6 文件 + 链接语义对齐解释器）', () => {
  if (!needCpp23()) return; // 无 g++ / 不支持 C++23 跳过（非失败）
  const out = path.join(TMP, 'cpp-compile');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cppFiles = fs.readdirSync(path.join(out, 'gen/cpp')).filter((f) => f.endsWith('.cpp'));
  assert(cppFiles.length >= 6, `应有 ≥6 个 cpp 文件，实际 ${cppFiles.length}`);
  const objs: string[] = [];
  for (const f of cppFiles) {
    const obj = path.join(out, f.replace(/\.cpp$/, '.o'));
    execFileSync('g++', ['-std=c++23', '-c', path.join(out, 'gen/cpp', f), '-o', obj], {
      timeout: 60_000,
    });
    objs.push(obj);
  }
  // 链接语义级：与解释器输出逐字对齐
  const mainCpp = `#include <string>
#include <vector>
#include <unordered_map>
#include <variant>
#include <cstdio>
#include "gen/cpp/describe.cpp"
#include "gen/cpp/clamp.cpp"
#include "gen/cpp/summarize.cpp"
int main() {
    std::string s1 = describe_action(Stop{});
    std::unordered_map<std::string, std::string> args;
    args["a"] = "1"; args["b"] = "2";
    std::string s2 = describe_action(CallTool{std::string("grep"), args});
    int64_t c = clamp_turns(99, 1, 24);
    std::vector<ToolResult> rs;
    rs.push_back(ToolResult{std::string("bash"), std::string("ok"), true});
    rs.push_back(ToolResult{std::string("grep"), std::string("miss"), false});
    std::string s3 = summarize(rs);
    printf("%s|%s|%lld|%s\\n", s1.c_str(), s2.c_str(), (long long)c, s3.c_str());
    return 0;
}
`;
  fs.writeFileSync(path.join(out, 'main_check.cpp'), mainCpp);
  execFileSync(
    'g++',
    ['-std=c++23', path.join(out, 'main_check.cpp'), '-o', path.join(out, 'main_check')],
    { timeout: 120_000 },
  );
  const stdout = execFileSync(path.join(out, 'main_check'), { encoding: 'utf-8', timeout: 30_000 });
  assertEq(
    stdout.trim(),
    'stop|call grep with 2 args|24|1 / 2 工具调用成功',
    `cpp 生成代码语义应与解释器一致：${stdout}`,
  );
});

test('emit', 'cpp g++ 编译级验证（pattern-tour：内联 Shape + 4 文件全编译）', () => {
  if (!needCpp23()) return; // 无 g++ / 不支持 C++23 跳过（非失败）
  const out = path.join(TMP, 'pt-cpp');
  const r = run(['emit', 'dhv-ts/examples/pattern-tour.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cppDir = path.join(out, 'gen/cpp');
  const cppFiles = fs.readdirSync(cppDir).filter((f) => f.endsWith('.cpp'));
  assert(cppFiles.length >= 4, `应有 ≥4 个 cpp 文件，实际 ${cppFiles.length}`);
  for (const f of cppFiles) {
    execFileSync(
      'g++',
      ['-std=c++23', '-c', path.join(cppDir, f), '-o', path.join(out, f.replace(/\.cpp$/, '.o'))],
      { timeout: 60_000 },
    );
  }
  // describe.cpp 应含内联的 Shape variant 结构（跨文件类型依赖机制）
  const dcpp = fs.readFileSync(path.join(cppDir, 'describe.cpp'), 'utf-8');
  assert(
    dcpp.includes('using Shape = std::variant'),
    `describe.cpp 应内联 Shape：\n${dcpp.slice(0, 1200)}`,
  );
});

// ---------------------------------------------------------------------------
// Task 20 新增：cpp/go if-let/while-let 活体翻译 + Some/None 构造 + M3 静态化 + Java 重构
// ---------------------------------------------------------------------------

test('emit', 'cpp Some/None 构造 + if-let Option（g++ 编译级 + 链接运行语义）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-some');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'sc.hsl'),
    `fn make(v: i64) -> Option<i64> {
    if v > 0 {
        Some(v * 2)
    } else {
        None
    }
}
fn use_opt(v: Option<i64>) -> i64 {
    if let Some(x) = v {
        x + 1
    } else {
        -1
    }
}
fn main() {}
project {
    make    -> "m.cpp"  : cpp,
    use_opt -> "uo.cpp" : cpp,
}`,
  );
  const r = run(['emit', path.join(dir, 'sc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const m = fs.readFileSync(path.join(dir, 'm.cpp'), 'utf-8');
  const uo = fs.readFileSync(path.join(dir, 'uo.cpp'), 'utf-8');
  // 结构断言：Some → _dhvSome 模板助手（含 include guard）；None → std::nullopt；
  // if-let Some → has_value() + *deref（非非法的 `!= null`）
  assert(m.includes('_dhvSome((v * 2))'), `Some 构造应为 _dhvSome 助手：\n${m}`);
  assert(m.includes('std::nullopt'), `None 应为 std::nullopt：\n${m}`);
  assert(
    m.includes('#ifndef DHV_SOME_HELPER'),
    `cpp 头应有 _dhvSome include guard（单 TU 拼接安全）：\n${m}`,
  );
  assert(uo.includes('.has_value()'), `if-let Some 应为 has_value() 条件：\n${uo}`);
  assert(uo.includes('auto x = *'), `Some 绑定应为解引用：\n${uo}`);
  assert(!uo.includes('!= null'), `cpp 不应出现 null（非法 C++）：\n${uo}`);
  // 编译 + 链接 + 运行语义验证
  execFileSync('g++', ['-std=c++23', '-c', path.join(dir, 'm.cpp'), '-o', path.join(dir, 'm.o')], {
    timeout: 60_000,
  });
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'uo.cpp'), '-o', path.join(dir, 'uo.o')],
    { timeout: 60_000 },
  );
  const main = `#include <cstdint>
#include <cstdio>
#include <optional>
template <typename T> std::optional<T> _dhvSome(const T& v) { return std::optional<T>(v); }
std::optional<int64_t> make(int64_t v);
int64_t use_opt(std::optional<int64_t> v);
int main() {
    auto a = make(5); auto b = make(-3);
    printf("%d %d %ld %ld\\n", a.has_value() ? 1 : 0, b.has_value() ? 1 : 0,
        (long)(a.has_value() ? *a : -999), (long)use_opt(_dhvSome(42)));
    printf("%ld\\n", (long)use_opt(std::nullopt));
    return 0;
}
`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'm.o'),
      path.join(dir, 'uo.o'),
      '-o',
      path.join(dir, 'sc-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'sc-test'), { encoding: 'utf-8', timeout: 30_000 });
  assert(
    stdout.includes('1 0 10 43'),
    `make/use_opt 语义应与解释器对齐（Some(10)/None/43）：${stdout}`,
  );
  assert(stdout.trim().endsWith('-1'), `use_opt(None) 应为 -1：${stdout}`);
});

test('emit', 'cpp/go if-let 变体链 + while-let 变量循环（pattern-tour 巡览 + 结构断言）', () => {
  const out = path.join(TMP, 'pt-ilwl');
  const r = run(['emit', 'dhv-ts/examples/pattern-tour.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // cpp：describe/classify 为活体（holds_alternative + get + 无绑定变体跳过 _v）
  const dcpp = fs.readFileSync(path.join(out, 'gen/cpp/describe.cpp'), 'utf-8');
  assert(
    dcpp.includes('std::holds_alternative<Circle>'),
    `cpp if-let 变体应为 holds_alternative：\n${dcpp}`,
  );
  assert(dcpp.includes('auto& _v = std::get<Circle>'), `cpp 变体解包应为 std::get：\n${dcpp}`);
  // pattern-tour 的 describe 是顺序 if-let + 早 return 风格（非 else 链）——三个变体各一段
  assert(
    (dcpp.match(/if \(std::holds_alternative</g) ?? []).length >= 3,
    `三个变体应各有一条 holds_alternative 判断：\n${dcpp}`,
  );
  const ccpp = fs.readFileSync(path.join(out, 'gen/cpp/classify.cpp'), 'utf-8');
  assert(!ccpp.includes('未翻译'), `classify.cpp 应为活体：\n${ccpp}`);
  // go：classify 类型断言 init-statement + 大写字段 + 无绑定 blank 标识符
  const cgo = fs.readFileSync(path.join(out, 'gen/go/classify.go'), 'utf-8');
  assert(
    /if _ifv_\d+, _ok_\d+ := s\.\(Point\); _ok_\d+ \{/.test(cgo),
    `go if-let 变体应为类型断言 init-statement：\n${cgo}`,
  );
  assert(cgo.includes('.X'), `go struct 变体字段应大写（F0/X/Y）：\n${cgo}`);
  assert(
    /if _, _ok_\d+ := s\.\(Unit\); _ok_\d+ \{/.test(cgo),
    `go 无绑定变体应用 blank 标识符（防 unused）：\n${cgo}`,
  );
  // go/cpp while-let：count_down 循环内求值 + break + None 赋值
  const wgo = fs.readFileSync(path.join(out, 'gen/go/count_down.go'), 'utf-8');
  assert(wgo.includes('for {'), `go while-let 应为 for {}：\n${wgo}`);
  assert(wgo.includes('break'), `go while-let 应含 break：\n${wgo}`);
  assert(
    wgo.includes('cur = nil') || wgo.includes('fuel = nil'),
    `go None 赋值应为 nil（非非法 None）：\n${wgo}`,
  );
  assert(wgo.includes('_dhvSome('), `go Some 构造应为 _dhvSome 泛型助手：\n${wgo}`);
  // v1.4.10：go 同 package 多文件顶级助手去重 —— 定义仅在首个 go 文件，调用点在各文件
  const goFiles = fs.readdirSync(path.join(out, 'gen/go')).filter((f) => f.endsWith('.go'));
  const goAll = goFiles
    .map((f) => fs.readFileSync(path.join(out, 'gen/go', f), 'utf-8'))
    .join('\n');
  assert(
    goAll.includes('func _dhvSome[T any]'),
    `go package 应定义 _dhvSome（首文件）：\n${goFiles}`,
  );
  assert(
    goAll.match(/func _dhvSome\[T any\]/g)!.length === 1,
    `go 助手应去重（同 package 单次定义）：\n${goFiles}`,
  );
  const wcpp = fs.readFileSync(path.join(out, 'gen/cpp/count_down.cpp'), 'utf-8');
  assert(wcpp.includes('while (true)'), `cpp while-let 应为 while (true)：\n${wcpp}`);
  assert(wcpp.includes('std::nullopt'), `cpp None 赋值应为 std::nullopt：\n${wcpp}`);
  // python exec：count_down 生成代码语义级（4+3+2+1=10）
  const py = fs.readFileSync(path.join(out, 'gen/python/count_down.py'), 'utf-8');
  assert(!py.includes('未翻译'), `count_down.py 应为活体：\n${py}`);
  const runner = `import sys; sys.path.insert(0, ${JSON.stringify(path.join(out, 'gen/python'))})
from count_down import count_down
assert count_down(4) == 10, count_down(4)
assert count_down(None) == 0, count_down(None)
print('py-countdown-ok')
`;
  fs.writeFileSync(path.join(out, 'verify.py'), runner);
  const stdout = execFileSync(pyExe(), [path.join(out, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('py-countdown-ok'), `python count_down 语义验证异常：${stdout}`);
});

test('emit', 'cpp Option match has_value（修复 v != null 非法代码）+ g++ 编译', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-optmatch');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'om.hsl'),
    `fn opt_test(v: Option<i64>) -> i64 {
    match v {
        Option::Some(x) => x * 2,
        Option::None => -1,
    }
}
fn main() {}
project { opt_test -> "om.cpp" : cpp }`,
  );
  const r = run(['emit', path.join(dir, 'om.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'om.cpp'), 'utf-8');
  assert(cpp.includes('.has_value()'), `Option::Some 条件应为 has_value()：\n${cpp}`);
  assert(!cpp.includes('!= null'), `cpp 不应出现非法 null：\n${cpp}`);
  assert(!cpp.includes('const x'), `cpp 绑定应为 auto（非非法 const 无类型）：\n${cpp}`);
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'om.cpp'), '-o', path.join(dir, 'om.o')],
    { timeout: 60_000 },
  );
});

test('emit', 'cpp String::to_string 字符串接收者（std::string 而非 std::to_string）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-tostr');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'ts.hsl'),
    `fn label(s: String) -> String {
    s.to_string()
}
fn main() {}
project { label -> "lb.cpp" : cpp }`,
  );
  const r = run(['emit', path.join(dir, 'ts.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'lb.cpp'), 'utf-8');
  assert(cpp.includes('std::string(s)'), `字符串接收者 to_string 应为 std::string(recv)：\n${cpp}`);
  assert(!cpp.includes('std::to_string(s)'), `std::to_string("x") 对字符串是非法 C++：\n${cpp}`);
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'lb.cpp'), '-o', path.join(dir, 'lb.o')],
    { timeout: 60_000 },
  );
});

test('emit', 'go 变体模式大写字段（修复 f0 大小写错位——decls 大写 vs binds 小写）', () => {
  const out = path.join(TMP, 'pt-gofix');
  const r = run(['emit', 'dhv-ts/examples/pattern-tour.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // describe.go 含 tuple 变体（Circle(f64)→F0/Rect(f64,f64)→F0+F1）与 struct 变体（Point→X/Y）
  const dgo = fs.readFileSync(path.join(out, 'gen/go/describe.go'), 'utf-8');
  // go 变体结构体字段是大写（decls capitalize）——绑定不应再引用小写 f0（大小写错位 = 编译失败）
  assert(/_ifv_\d+\.F0/.test(dgo), `go tuple 变体字段绑定应为大写 F0：\n${dgo}`);
  assert(!/\.f[01]\b/.test(dgo), `go 不应引用小写 f0/f1（字段不存在）：\n${dgo}`);
  const cgo2 = fs.readFileSync(path.join(out, 'gen/go/classify.go'), 'utf-8');
  assert(/_ifv_\d+\.X/.test(cgo2), `go struct 变体字段应大写 X：\n${cgo2}`);
});

test('emit', 'Java 顶层类型 + Dhv<Stem> 宿主（backends-demo 结构合法化）', () => {
  const out = path.join(TMP, 'bd-java');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const tr = fs.readFileSync(path.join(out, 'gen/java/ToolResult.java'), 'utf-8');
  const sm = fs.readFileSync(path.join(out, 'gen/java/Summarize.java'), 'utf-8');
  const act = fs.readFileSync(path.join(out, 'gen/java/Action.java'), 'utf-8');
  // 类型顶层声明（record/sealed interface 不再嵌进 class）
  assert(/^record ToolResult\(/m.test(tr), `record 应顶层声明：\n${tr}`);
  assert(/^sealed interface Action permits/m.test(act), `sealed interface 应顶层：\n${act}`);
  // 无 public class（public 类名必须匹配文件名 —— 旧版非法）；宿主类 Dhv<Stem> 每文件唯一
  assert(!/^public class/m.test(sm), `不应有 public class（文件名不匹配即非法）：\n${sm}`);
  assert(/^class DhvSummarize \{/m.test(sm), `宿主类应为 DhvSummarize：\n${sm}`);
  // 跨文件引用裸名（顶层同包互见，无需 Model.ToolResult 限定）
  assert(sm.includes('List<ToolResult>'), `跨文件类型引用应为裸名：\n${sm}`);
  const hosts = [sm, fs.readFileSync(path.join(out, 'gen/java/Describe.java'), 'utf-8')];
  const hostNames = hosts.map((h) => h.match(/^class (\w+) \{/m)?.[1] ?? '');
  assert(
    new Set(hostNames).size === hostNames.length,
    `同模块多文件宿主类名必须唯一：${hostNames.join(', ')}`,
  );
  // 零 X 告警（全部被引用类型已投射）
  const manifest = JSON.parse(fs.readFileSync(path.join(out, 'manifest.json'), 'utf-8'));
  assert((manifest.warnings ?? []).length === 0, `应零告警：${JSON.stringify(manifest.warnings)}`);
});

test('回归', 'M3 静态检查：import 未 export 名 → check 报错（不再等到 run/emit）', () => {
  const dir = path.join(TMP, 'm3-static');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'a.hsl'),
    `struct Internal { x: i64 }
export struct Good { y: i64 }
`,
  );
  fs.writeFileSync(
    path.join(dir, 'b.hsl'),
    `import { Good } from "./a.hsl";
fn use_g(g: Good) -> i64 { g.y }
fn main() -> i64 { use_g(Good { y: 1 }) }
`,
  );
  const ok = run(['check', path.join(dir, 'b.hsl')]);
  assertEq(ok.code, 0, `已 export 的 import 应通过：${ok.stdout}`);
  fs.writeFileSync(
    path.join(dir, 'b.hsl'),
    `import { Good, Internal } from "./a.hsl";
fn use_g(g: Good) -> i64 { g.y }
fn main() -> i64 { 0 }
`,
  );
  const bad = run(['check', path.join(dir, 'b.hsl')]);
  assertEq(bad.code, 1, `未 export 的 import 应报错（exit=1）：${bad.stdout}`);
  assert(bad.stdout.includes('[M3]'), `应报 error[M3]：${bad.stdout}`);
  assert(bad.stdout.includes('Internal'), `M3 应点名 Internal：${bad.stdout}`);
});

test('回归', 'nova emit 回归（跨模块 import 全解析 + 零 X 告警）', () => {
  // Task 20 实录：nova 曾因 8 个定义缺 export 导致 run/emit 双失败（check 却全绿）——
  // 本用例防止回归。
  // v0.2.73：trait impl 随结构体并入产物后，其签名引用的类型（LLM 契约层、工具错误类型）
  // 必须同语言且同目录投射 —— project 块补全后 12 → 19 个文件（否则 X-1 / X-2 告警）。
  const out = path.join(TMP, 'nova-emit');
  const r = run(['emit', 'examples/nova/nova.hsl', '--out', out]);
  assertEq(r.code, 0, `nova emit 应通过（缺 export 回归）：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('19 个文件'), `nova 应投射 19 个文件：${r.stdout}`);
  assert(!r.stdout.includes('语法✗'), `不应有语法失败：${r.stdout}`);
  assert(
    r.stdout.includes('个通过语法校验') && r.stdout.includes('未校验'),
    `校验分级应如实汇总（含 embedded 未校验）：${r.stdout}`,
  );
  const manifest = JSON.parse(fs.readFileSync(path.join(out, 'manifest.json'), 'utf-8'));
  assert(
    (manifest.warnings ?? []).length === 0,
    `应零 X 告警：${JSON.stringify(manifest.warnings)}`,
  );
});

test('emit', 'TypeScript Map::remove Option 语义（_dhvRemove 助手 + bun exec 实测）', () => {
  const dir = path.join(TMP, 'ts-remove');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'tr.hsl'),
    `fn mr(m: HashMap<String, i64>) -> i64 {
    let a = m.remove("a").unwrap_or(-1);
    let b = m.remove("zz").unwrap_or(-2);
    a + b
}
fn main() {}
project { mr -> "mr.ts" : typescript }`,
  );
  const r = run(['emit', path.join(dir, 'tr.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const ts = fs.readFileSync(path.join(dir, 'mr.ts'), 'utf-8');
  assert(ts.includes('_dhvRemove('), `Map::remove 应使用 _dhvRemove 助手（Option 语义）：\n${ts}`);
  assert(ts.includes('function _dhvRemove'), `prelude 应定义 _dhvRemove：\n${ts}`);
  // bun exec 语义级验证
  const runner = `import { mr } from './mr.ts';
const m = new Map<string, number>([['a', 5]]);
if (mr(m) !== 3) { console.error('FAIL a=5: ' + mr(m)); process.exit(1); }
if (mr(new Map<string, number>()) !== -3) { console.error('FAIL empty'); process.exit(1); }
console.log('ts-remove-ok');
`;
  fs.writeFileSync(path.join(dir, 'runner.ts'), runner);
  const stdout = execFileSync('bun', [path.join(dir, 'runner.ts')], {
    encoding: 'utf-8',
    timeout: 30_000,
    cwd: dir,
  });
  assert(stdout.includes('ts-remove-ok'), `ts remove 语义验证异常：${stdout}`);
});

test('emit', '副作用接收者单次求值（m.remove(k).unwrap_or(d) 不双重求值）', () => {
  const dir = path.join(TMP, 'single-eval');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'se.hsl'),
    `fn drain_map(m: HashMap<String, i64>) -> i64 {
    let a = m.remove("a").unwrap_or(-1);
    let b = m.remove("a").unwrap_or(-2);
    a + b
}
fn drain_vec(v: Vec<i64>) -> i64 {
    let x = v.pop().unwrap_or(-5);
    let y = v.pop().unwrap_or(-6);
    x * 10 + y
}
fn main() {}
project {
    drain_map -> "drain_map.py" : python,
    drain_vec -> "drain_vec.py" : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'se.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 语义级：remove/pop 副作用必须只发生一次 —— 第二次 remove 同键应得 None → 兜底值
  const pyVerify = `
ns = {}
for fn in ['drain_map', 'drain_vec']:
    src = open('${fwd(dir)}/' + fn + '.py').read()
    lines = src.splitlines()
    fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
    exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
# 第一次 remove('a')=5，第二次 remove('a') 应 None → -2（若双重求值：5 + 5 = 10 或 TypeError）
assert ns['drain_map']({'a': 5}) == 3, ns['drain_map']({'a': 5})
# pop 两次（弹出尾部）：[7, 8] → x=8, y=7 → 8*10+7 = 87
assert ns['drain_vec']([7, 8]) == 87, ns['drain_vec']([7, 8])
# pop 空表两次 → -5*10 + -6 = -56
assert ns['drain_vec']([]) == -56, ns['drain_vec']([])
print('single-eval-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('single-eval-ok'), `副作用单次求值验证异常：${stdout}`);
});

test('回归', 'dhv Rust 源码与 BNF v1.4.x 一致性守护（宏尾 ! + S-6 通配 + 块表达式规则）', () => {
  // dhv 以源码形态交付（无本地 Rust 工具链），源码级断言防回退
  const pest = fs.readFileSync(path.join(ROOT, 'dhv/src/hsl.pest'), 'utf-8');
  assert(
    /macro_rules_definition\s*=\s*\{[^}]*"macro_rules"\s*~\s*"!"\s*~\s*identifier\s*~\s*"!"\?/.test(
      pest,
    ),
    'hsl.pest 宏定义应接受可选尾 !（BNF v1.4.2 容错）',
  );
  // v1.4.5：expression_with_block 此前被 expression 引用但从未定义 —— pest_derive 编译失败。
  // 现已定义：块表达式块尾自终止（块表达式不作二元 LHS，与 dhv-ts v1.4.2 #4 守卫同源）
  assert(
    /^expression_with_block\s*=\s*\{\s*block_primary\s*~\s*postfix_op\*/m.test(pest),
    'hsl.pest 应定义 expression_with_block（块表达式 + 后缀链；此前缺失致 pest_derive 编译失败）',
  );
  assert(
    /^block_primary\s*=\s*\{/m.test(pest) &&
      pest.includes('| for_expression') &&
      pest.includes('| match_expression'),
    'hsl.pest block_primary 应覆盖全部含块表达式（if/iflet/match/loop/while/whilelet/for/block/async/native）',
  );
  const tc = fs.readFileSync(path.join(ROOT, 'dhv/src/typecheck.rs'), 'utf-8');
  assert(
    tc.includes('!in_loop && wildcard_span.is_some()'),
    'typecheck.rs 应实现 AgentLoop 外 _ 通配 = 穷尽覆盖（BNF v1.4.1 S-6 修正）',
  );
  const langs = fs.readFileSync(path.join(ROOT, 'dhv/src/langs.rs'), 'utf-8');
  assert(langs.includes('38') || langs.match(/LangSpec\s*\{/g) !== null, 'langs.rs 注册表应存在');
  // v1.4.5：parser.rs 与新 Pair 树结构的契约（block_primary + postfix_op*，同 postfix_expression 处理）
  const parser = fs.readFileSync(path.join(ROOT, 'dhv/src/parser.rs'), 'utf-8');
  assert(
    /Rule::expression_with_block => \{[\s\S]*?apply_postfix/.test(parser),
    'parser.rs 应按 postfix 链处理 expression_with_block（块表达式 + 后缀）',
  );
});

test('解析', 'macro_rules! 定义名带尾 !（Rust 习惯迁移容错）+ 双形态展开', () => {
  const dir = path.join(TMP, 'macro-bang');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'mc.hsl'),
    `macro_rules! shout {
    ($msg:expr) => { println!("{}!!", $msg) }
}
macro_rules! whisper! {
    ($msg:expr) => { println!("{}...", $msg) }
}
fn main() {
    shout!("hello");
    whisper!("bye");
}`,
  );
  const r = run(['run', path.join(dir, 'mc.hsl'), '--quiet']);
  assertEq(r.code, 0, `带尾 ! 的宏定义应可运行：\n${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('hello!!'), `shout! 应展开（stdout=${r.stdout}）`);
  assert(r.stdout.includes('bye...'), `whisper!（尾 ! 定义）应展开（stdout=${r.stdout}）`);
});

// ---------------------------------------------------------------------------
// Task 21 新增：cpp/go Vec::pop/first/last/clone 活体映射 + matchDispatch 副作用 hoist
// ---------------------------------------------------------------------------

test('emit', 'cpp Vec::pop 活体映射（g++ 编译+链接+运行 drain=15）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-pop');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pop.hsl'),
    `fn drain(v: Vec<i32>) -> i32 {
    let mut total = 0;
    let mut cur = v;
    while let Some(x) = cur.pop() {
        total = total + x;
    }
    total
}
fn main() {}
project { drain -> "drain.cpp" : cpp }`,
  );
  const r = run(['emit', path.join(dir, 'pop.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'drain.cpp'), 'utf-8');
  assert(
    cpp.includes('_dhvPop('),
    `cpp 应使用 _dhvPop 助手（Vec::pop → std::optional<T>）：\n${cpp}`,
  );
  assert(
    cpp.includes('template <typename T> std::optional<T> _dhvPop'),
    `prelude 应定义 _dhvPop 模板助手：\n${cpp}`,
  );
  assert(cpp.includes('#ifndef DHV_POP_HELPER'), `应带 include guard 防 ODR 冲突：\n${cpp}`);
  assert(cpp.includes('while (true)'), `cpp while-let 应为 while(true) + break：\n${cpp}`);
  assert(cpp.includes('.has_value()'), `cpp Option cond 应为 has_value()：\n${cpp}`);
  assert(cpp.includes('*_wl_'), `cpp Some 绑定应解引用临时 _wl_N：\n${cpp}`);
  assert(!cpp.includes('未翻译'), `drain.cpp 应为活体（非 contract 回退）：\n${cpp}`);
  // 编译 + 链接 + 运行
  const main = `#include <cstdint>
#include <vector>
#include <iostream>
#include <format>
int32_t drain(std::vector<int32_t> v);
int main() {
    std::cout << std::format("{}\\n", drain({1,2,3,4,5}));
    std::cout << std::format("{}\\n", drain({}));
    std::cout << std::format("{}\\n", drain({7}));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'drain.cpp'),
      '-o',
      path.join(dir, 'pop-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'pop-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(lines[0], '15', `drain(1..5)=15（1+2+3+4+5）：${stdout}`);
  assertEq(lines[1], '0', `drain(empty)=0：${stdout}`);
  assertEq(lines[2], '7', `drain(7)=7：${stdout}`);
});

test('emit', 'cpp/go Vec::first/last/clone 活体映射（结构 + g++ 编译级）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-flc');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'flc.hsl'),
    `fn first_or(v: Vec<i32>, d: i32) -> i32 {
    match v.first() {
        Option::Some(x) => x,
        Option::None => d,
    }
}
fn last_or(v: Vec<i32>, d: i32) -> i32 {
    match v.last() {
        Option::Some(x) => x,
        Option::None => d,
    }
}
fn cloned_first(v: Vec<i32>) -> i32 {
    let c = v.clone();
    match c.first() {
        Option::Some(x) => x,
        Option::None => -1,
    }
}
fn main() {}
project {
    first_or     -> "first_or.cpp"     : cpp,
    last_or      -> "last_or.cpp"      : cpp,
    cloned_first -> "cloned_first.cpp" : cpp,
    first_or     -> "first_or.go"      : go,
    last_or      -> "last_or.go"       : go,
}`,
  );
  const r = run(['emit', path.join(dir, 'flc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // cpp first_or：_dhvFirst 助手 + match 内 _m_N hoist（单次求值）
  const foc = fs.readFileSync(path.join(dir, 'first_or.cpp'), 'utf-8');
  assert(foc.includes('_dhvFirst('), `first() 应映射 _dhvFirst 助手：\n${foc}`);
  assert(
    foc.includes('template <typename T> std::optional<T> _dhvFirst'),
    `prelude 应定义 _dhvFirst：\n${foc}`,
  );
  assert(
    /auto _m_\d+ = _dhvFirst\(v\);/.test(foc),
    `match v.first() 应 hoist 到 _m_N（单次求值）：\n${foc}`,
  );
  assert(
    !foc.match(/_dhvFirst\(v\)[\s\S]*_dhvFirst\(v\)/),
    `不应多次调用 _dhvFirst（双重求值）：\n${foc}`,
  );
  // cpp last_or：_dhvLast 助手
  const loc = fs.readFileSync(path.join(dir, 'last_or.cpp'), 'utf-8');
  assert(loc.includes('_dhvLast('), `last() 应映射 _dhvLast 助手：\n${loc}`);
  assert(
    loc.includes('template <typename T> std::optional<T> _dhvLast'),
    `prelude 应定义 _dhvLast：\n${loc}`,
  );
  // cpp cloned_first：clone 为值语义拷贝（cpp 拷贝构造）
  const cfc = fs.readFileSync(path.join(dir, 'cloned_first.cpp'), 'utf-8');
  assert(
    /let c = v;|auto c = v;/.test(cfc),
    `cpp clone 应为值拷贝（std::vector 拷贝构造）：\n${cfc}`,
  );
  // g++ 编译全部 3 个 cpp 文件
  for (const f of ['first_or.cpp', 'last_or.cpp', 'cloned_first.cpp']) {
    execFileSync(
      'g++',
      ['-std=c++23', '-c', path.join(dir, f), '-o', path.join(dir, f.replace(/\.cpp$/, '.o'))],
      { timeout: 60_000 },
    );
  }
  // 链接 first_or + 运行
  const main = `#include <cstdint>
#include <vector>
#include <iostream>
#include <format>
int32_t first_or(std::vector<int32_t> v, int32_t d);
int main() {
    std::vector<int32_t> v{10, 20, 30};
    std::vector<int32_t> e{};
    std::cout << std::format("{} {} {} {}\\n", first_or(v, -1), first_or(e, 99), first_or({42}, -1), first_or({5, 6}, -1));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'first_or.o'),
      '-o',
      path.join(dir, 'flc-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'flc-test'), { encoding: 'utf-8', timeout: 30_000 });
  assertEq(stdout.trim(), '10 99 42 5', `first_or 语义应与 interp 对齐：${stdout}`);
  // go 结构断言：_dhvFirst/_dhvLast 泛型助手 + 调用 & 取址
  const fgo = fs.readFileSync(path.join(dir, 'first_or.go'), 'utf-8');
  assert(fgo.includes('func _dhvFirst[T any]'), `go prelude 应定义 _dhvFirst 泛型助手：\n${fgo}`);
  assert(fgo.includes('func _dhvLast[T any]'), `go prelude 应定义 _dhvLast 泛型助手：\n${fgo}`);
  assert(
    fgo.includes('_dhvFirst(&v)'),
    `go first() 调用应为 _dhvFirst(&v)（指针传递副作用通道）：\n${fgo}`,
  );
  assert(fgo.includes('!= nil'), `go Option cond 应为 != nil：\n${fgo}`);
  assert(!fgo.includes('未翻译'), `first_or.go 应为活体：\n${fgo}`);
});

test('emit', 'matchDispatch 副作用 scrutinee hoist（match v.pop() 单次求值）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'match-hoist');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pm.hsl'),
    `fn pop_sum(mut v: Vec<i32>) -> i32 {
    match v.pop() {
        Option::Some(x) => x + pop_sum(v),
        Option::None => 0,
    }
}
fn main() {}
project { pop_sum -> "pop_sum.cpp" : cpp, pop_sum -> "pop_sum.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'pm.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 结构断言：cpp 应 hoist pop 到 _m_N（避免多次 pop 副作用）
  const cpp = fs.readFileSync(path.join(dir, 'pop_sum.cpp'), 'utf-8');
  assert(/auto _m_\d+ = _dhvPop\(v\);/.test(cpp), `cpp match v.pop() 应 hoist 到 _m_N：\n${cpp}`);
  assert(
    !cpp.match(/_dhvPop\(v\)[\s\S]+_dhvPop\(v\)/),
    `不应多次调用 _dhvPop（破坏 pop 副作用语义）：\n${cpp}`,
  );
  // python：同样 hoist
  const py = fs.readFileSync(path.join(dir, 'pop_sum.py'), 'utf-8');
  assert(/_m_\d+ = _dhv_pop\(v\)/.test(py), `python match v.pop() 应 hoist：\n${py}`);
  // 计算函数体（跳过 prelude def）中的 _dhv_pop(v) 调用次数 —— 应恰好 1 次（hoist 处）
  const pyBody = py.replace(/^def _dhv_pop\(v\):[\s\S]*?^ {4}return.*$/m, '');
  const pyPopCalls = (pyBody.match(/_dhv_pop\(v\)/g) ?? []).length;
  assertEq(
    pyPopCalls,
    1,
    `python 函数体应只有 1 个 _dhv_pop(v) 调用（hoist），实际 ${pyPopCalls}：\n${pyBody}`,
  );
  // 编译 + 链接 + 运行语义级
  const main = `#include <cstdint>
#include <vector>
#include <iostream>
#include <format>
int32_t pop_sum(std::vector<int32_t> v);
int main() {
    std::cout << std::format("{}\\n", pop_sum({10, 20, 30, 40}));
    std::cout << std::format("{}\\n", pop_sum({}));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'pop_sum.cpp'),
      '-o',
      path.join(dir, 'pm-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'pm-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(lines[0], '100', `pop_sum(10..40)=100（10+20+30+40，递归 + 副作用 pop）：${stdout}`);
  assertEq(lines[1], '0', `pop_sum(empty)=0：${stdout}`);
  // python exec 语义级
  const pyVerify = `import sys; sys.path.insert(0, ${JSON.stringify(dir)})
from pop_sum import pop_sum
assert pop_sum([10, 20, 30, 40]) == 100, pop_sum([10, 20, 30, 40])
assert pop_sum([]) == 0, pop_sum([])
print('py-popsum-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyVerify);
  const pyOut = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(pyOut.includes('py-popsum-ok'), `python pop_sum 语义验证异常：${pyOut}`);
});

test('emit', 'cpp/go Vec::pop 单次求值 + 副作用对接收者可见（pop + peek 模式）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'pop-side');
  fs.mkdirSync(dir, { recursive: true });
  // 测试 v.pop().unwrap_or(d) 链式：pop 副作用对接收者 v 可见
  fs.writeFileSync(
    path.join(dir, 'ps.hsl'),
    `fn drain_and_peek(mut v: Vec<i32>) -> i32 {
    let popped = v.pop().unwrap_or(-1);
    let after = v.len();
    popped * 100 + (after as i32)
}
fn main() {}
project { drain_and_peek -> "dp.cpp" : cpp, drain_and_peek -> "dp.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'ps.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 结构断言：pop 副作用对接收者 v 可见 —— cpp 应传递引用（_dhvPop(v) 内部 pop_back 修改 v）
  const cpp = fs.readFileSync(path.join(dir, 'dp.cpp'), 'utf-8');
  assert(cpp.includes('_dhvPop(v)'), `cpp pop 应通过引用传递（_dhvPop 修改 v）：\n${cpp}`);
  // 编译 + 链接 + 运行
  const main = `#include <cstdint>
#include <vector>
#include <iostream>
#include <format>
int32_t drain_and_peek(std::vector<int32_t> v);
int main() {
    std::cout << std::format("{}\\n", drain_and_peek({1, 2, 3}));
    std::cout << std::format("{}\\n", drain_and_peek({}));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'dp.cpp'),
      '-o',
      path.join(dir, 'ps-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'ps-test'), { encoding: 'utf-8', timeout: 30_000 });
  // [1,2,3]: pop→3, v.len()=2 → 3*100+2 = 302
  // []: pop→None→-1, v.len()=0 → -1*100+0 = -100
  const lines = stdout.trim().split('\n');
  assertEq(lines[0], '302', `[1,2,3] popped=3 len=2 → 302：${stdout}`);
  assertEq(lines[1], '-100', `[] popped=-1 len=0 → -100：${stdout}`);
});

test('回归', 'validate balanceCheck 不再把 go/cpp 的 (*ptr) 解引用误判为注释', () => {
  // Task 21 修复：balanceCheck 之前对 (*v) 等解引用表达式误报 "(* ... *) 注释未闭合"（仅 ocaml/fsharp 方言应识别）
  const dir = path.join(TMP, 'val-fix');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pf.hsl'),
    `fn peek(ptr_v: Option<i32>) -> i32 {
    match ptr_v {
        Option::Some(x) => x,
        Option::None => -1,
    }
}
fn main() {}
project { peek -> "peek.go" : go, peek -> "peek.cpp" : cpp }`,
  );
  const r = run(['emit', path.join(dir, 'pf.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const go = fs.readFileSync(path.join(dir, 'peek.go'), 'utf-8');
  // go prelude 中 _dhvPop 内含 (*v)[n] —— balanceCheck 不应误判
  // （即使我们没在 peek 中用 pop，prelude 仍包含 _dhvPop 泛型助手）
  assert(go.includes('(*v)'), `go prelude 应含 (*v) 解引用：\n${go}`);
  // 验证 balanceCheck 直接对 (*v) 不报错
  const result = balanceCheck('func f(v *[]int) *int { return &(*v)[0] }', 'go');
  assert(result.ok === true, `balanceCheck 不应误报 go 的 (*v) 解引用：${result.detail ?? 'ok'}`);
  const cppResult = balanceCheck('int f(std::vector<int>& v) { return (*v)[0]; }', 'cpp');
  assert(
    cppResult.ok === true,
    `balanceCheck 不应误报 cpp 的 (*v) 解引用：${cppResult.detail ?? 'ok'}`,
  );
  // ocaml/fsharp 仍应识别 (* *) 块注释
  const ocamlResult = balanceCheck('let x = (* this is a comment *) 42', 'ocaml');
  assert(ocamlResult.ok === true, `ocaml 应识别 (* *) 块注释：${ocamlResult.detail ?? 'ok'}`);
  const unclosedOcaml = balanceCheck('let x = (* unclosed', 'ocaml');
  assert(unclosedOcaml.ok === false, `ocaml 未闭合 (* 应报错：${unclosedOcaml.detail}`);
});

test('emit', 'C# 宿主类合法化（fn/const 入 internal static class Dhv<Stem>）', () => {
  const dir = path.join(TMP, 'csharp-wrap');
  fs.mkdirSync(dir, { recursive: true });
  // C# 顶层函数/常量非法 —— 必须包装进 class（与 Java 同构）
  fs.writeFileSync(
    path.join(dir, 'cs.hsl'),
    `struct Point { x: i64, y: i64 }
enum Shape { Circle(f64), Unit }
trait Area { fn area(self) -> f64; }
const MAX: i64 = 100;
fn clamp(v: i64, lo: i64, hi: i64) -> i64 {
    if v < lo { lo } else if v > hi { hi } else { v }
}
fn main() {}
project {
    Point  -> "Point.cs"  : csharp,
    Shape  -> "Shape.cs"  : csharp,
    Area   -> "Area.cs"   : csharp,
    MAX    -> "Max.cs"    : csharp,
    clamp  -> "Clamp.cs"  : csharp,
}`,
  );
  const r = run(['emit', path.join(dir, 'cs.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 类型项（Point/Shape/Area）顶层声明（C# internal record/abstract record/interface 顶层合法）
  const pt = fs.readFileSync(path.join(dir, 'Point.cs'), 'utf-8');
  assert(
    /internal record Point\(/.test(pt),
    `Point 应为顶层 internal record（非嵌进 class）：\n${pt}`,
  );
  assert(
    !/\bpublic class\b/.test(pt),
    `Point.cs 不应有 public class（C# public 类名必须匹配文件名）：\n${pt}`,
  );
  const sp = fs.readFileSync(path.join(dir, 'Shape.cs'), 'utf-8');
  assert(
    /internal abstract record Shape/.test(sp),
    `Shape 应为顶层 internal abstract record：\n${sp}`,
  );
  // fn/const 包装进 internal static class Dhv<Stem>
  const cl = fs.readFileSync(path.join(dir, 'Clamp.cs'), 'utf-8');
  assert(
    /internal static class DhvClamp \{/.test(cl),
    `fn clamp 应包装进 internal static class DhvClamp（C# 顶层函数非法）：\n${cl}`,
  );
  assert(
    /public static long Clamp\(/.test(cl),
    `clamp fn 签名应为 public static long Clamp(...)：\n${cl}`,
  );
  assert(
    cl.includes('throw new NotImplementedException'),
    `应含 NotImplementedException 未实现标记：\n${cl}`,
  );
  const mx = fs.readFileSync(path.join(dir, 'Max.cs'), 'utf-8');
  assert(
    /internal static class DhvMax \{/.test(mx),
    `const MAX 应包装进 internal static class DhvMax：\n${mx}`,
  );
  assert(/internal const long MAX = 100;/.test(mx), `const MAX 签名应正确：\n${mx}`);
  // 同模块多文件宿主类名唯一（防重名冲突）
  const hosts = [cl, mx];
  const hostNames = hosts.map((h) => h.match(/internal static class (\w+) \{/)?.[1] ?? '');
  assert(
    new Set(hostNames).size === hostNames.length,
    `同模块多文件宿主类名必须唯一：${hostNames.join(', ')}`,
  );
});

test('emit', 'Kotlin/Swift contract 结构断言（backends-demo 全 5 文件）', () => {
  // 无 kotlin/swift 编译器，仅结构断言（sealed class / enum case 形态）
  const out = path.join(TMP, 'bd-kt-sw');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // Kotlin：sealed class + data class + object 子变体
  const act = fs.readFileSync(path.join(out, 'gen/kotlin/Action.kt'), 'utf-8');
  assert(/^sealed class Action \{/m.test(act), `Action 应为 sealed class：\n${act}`);
  assert(
    /data class CallTool\(val name: String, val args: Map<String, String>\) : Action\(\)/.test(act),
    `CallTool 应为 data class : Action()：\n${act}`,
  );
  assert(/object Stop : Action\(\)/.test(act), `Stop 无字段应为 object : Action()：\n${act}`);
  // Kotlin fn：top-level 合法（无需 wrapper）；函数名 camelCase（Kotlin 官方规范 / ktlint function-naming）
  const cl = fs.readFileSync(path.join(out, 'gen/kotlin/clamp.kt'), 'utf-8');
  assert(
    /^fun clampTurns\(turns: Long, lo: Long, hi: Long\): Long \{/m.test(cl),
    `clampTurns 应为 top-level fun（camelCase，Kotlin 文件级函数合法）：\n${cl}`,
  );
  assert(cl.includes('TODO("'), `clampTurns 应含 TODO 未实现标记：\n${cl}`);
  // Swift：enum + case + 命名参数
  const asw = fs.readFileSync(path.join(out, 'gen/swift/Action.swift'), 'utf-8');
  assert(/^enum Action \{/m.test(asw), `Action 应为 enum：\n${asw}`);
  assert(
    /case CallTool\(name: String, args: \[String: String\]\)/.test(asw),
    `CallTool case 应带命名参数：\n${asw}`,
  );
  assert(/^ {4}case Stop$/m.test(asw), `Stop 无字段应为 case Stop：\n${asw}`);
  // Swift fn：top-level 合法
  const csw = fs.readFileSync(path.join(out, 'gen/swift/clamp.swift'), 'utf-8');
  assert(
    /^func clamp_turns\(turns: Int64, lo: Int64, hi: Int64\) -> Int64 \{/m.test(csw),
    `clamp_turns 应为 top-level func：\n${csw}`,
  );
  assert(csw.includes('fatalError('), `应含 fatalError 未实现标记：\n${csw}`);
});

test('emit', '宏 token 树嵌套 delim 类型收集（vec![Tool {...}, ...] 跨文件接线）', () => {
  // Task 21 验证 collectTypeRefs 嵌套 delim 边界：vec![A {...}, B {...}] 中嵌套的 struct 字面量
  // 的类型名（A/B）应被收集并跨文件接线（python from / cpp 内联）
  const dir = path.join(TMP, 'macro-nest');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'mn.hsl'),
    `struct Tool { name: String }
struct Action { tool: String }

fn build_one() -> Tool {
    let xs = vec![Tool { name: "a" }, Tool { name: "b" }];
    xs.pop().unwrap_or(Tool { name: "default" })
}

fn build_act() -> Action {
    let xs = vec![Action { tool: "x" }, Action { tool: "y" }];
    xs.pop().unwrap_or(Action { tool: "default" })
}

fn main() {}
project {
    build_one -> "gen/python/build_one.py" : python,
    build_act -> "gen/python/build_act.py" : python,
    Tool     -> "gen/python/tool.py"       : python,
    Action   -> "gen/python/action.py"     : python,
}`,
  );
  const r = run(['emit', path.join(dir, 'mn.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 零 X-1 告警：vec![...] 嵌套 struct 字面量中的 Tool/Action 应被收集 + 接线
  const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'manifest.json'), 'utf-8'));
  assertEq(
    (manifest.warnings ?? []).length,
    0,
    `应零 X 告警（嵌套 delim 类型收集应工作）：${JSON.stringify(manifest.warnings)}`,
  );
  // python：build_one.py 应 from tool import Tool（vec![Tool {...}] 引用 Tool）
  const bo = fs.readFileSync(path.join(dir, 'gen/python/build_one.py'), 'utf-8');
  assert(
    bo.includes('from tool import Tool'),
    `build_one.py 应 from-import Tool（vec![Tool {...}] 嵌套 delim 收集）：\n${bo}`,
  );
  // build_act.py 应 from action import Action（不同类型不同接线）
  const ba = fs.readFileSync(path.join(dir, 'gen/python/build_act.py'), 'utf-8');
  assert(ba.includes('from action import Action'), `build_act.py 应 from-import Action：\n${ba}`);
  assert(!ba.includes('from tool import Tool'), `build_act.py 不应 import Tool（未引用）：\n${ba}`);
});

// ---------------------------------------------------------------------------
// Task 22 新增：String::contains 类型感知修复 + Vec::insert/remove + HashMap 全表面 +
//               Vec::get/HashMap::get Option 语义（cpp/go）+ let 块初始化 + String 方法族 cpp
// ---------------------------------------------------------------------------

test('emit', 'String::contains 类型感知分发（修复 cpp/go 编译错误代码）+ g++ 编译', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'str-contains');
  fs.mkdirSync(dir, { recursive: true });
  // 🔴 v1.4.7 修复实录：此前 cpp 生成 std::find(s.begin(), s.end(), "x")
  // （char 与 const char* 比较 = g++ 编译错误）、go 生成 slices.Contains(s, "x")
  // （string 非切片 = 编译错误）—— 均通过启发式平衡校验但真机编译必炸
  fs.writeFileSync(
    path.join(dir, 'sc.hsl'),
    `fn has_x(s: String) -> bool {
    s.contains("x")
}
fn vec_has(v: Vec<i32>, x: i32) -> bool {
    v.contains(x)
}
fn main() {}
project { has_x -> "hx.cpp" : cpp, has_x -> "hx.go" : go, vec_has -> "vh.cpp" : cpp }`,
  );
  const r = run(['emit', path.join(dir, 'sc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'hx.cpp'), 'utf-8');
  assert(
    cpp.includes('s.find("x") != std::string::npos'),
    `String::contains 应为 find != npos（子串语义）：\n${cpp}`,
  );
  assert(
    !cpp.includes('std::find(s.begin()'),
    `不应再生成 Vec 式 std::find（char 与 const char* 比较是编译错误）：\n${cpp}`,
  );
  const go = fs.readFileSync(path.join(dir, 'hx.go'), 'utf-8');
  assert(
    go.includes('strings.Contains(s, "x")'),
    `go String::contains 应为 strings.Contains：\n${go}`,
  );
  assert(
    !go.includes('slices.Contains(s,'),
    `go 不应再生成 slices.Contains（string 非切片是编译错误）：\n${go}`,
  );
  // Vec::contains 保持 Vec 式（std::find 迭代器）—— 类型感知分流不破坏既有 Vec 路径
  const vc = fs.readFileSync(path.join(dir, 'vh.cpp'), 'utf-8');
  assert(
    vc.includes('std::find(v.begin(), v.end(), x)'),
    `Vec::contains 应保持 std::find 迭代器式：\n${vc}`,
  );
  // g++ 编译 + 链接 + 运行语义验证
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'hx.cpp'), '-o', path.join(dir, 'hx.o')],
    { timeout: 60_000 },
  );
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'vh.cpp'), '-o', path.join(dir, 'vh.o')],
    { timeout: 60_000 },
  );
  const main = `#include <cstdint>
#include <vector>
#include <iostream>
#include <format>
bool has_x(std::string s);
bool vec_has(std::vector<int32_t> v, int32_t x);
int main() {
    std::cout << std::format("{} {} {} {}\\n", has_x("oxo") ? 1 : 0, has_x("ab") ? 1 : 0,
        vec_has({1, 2, 3}, 2) ? 1 : 0, vec_has({1, 2, 3}, 9) ? 1 : 0);
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'hx.o'),
      path.join(dir, 'vh.o'),
      '-o',
      path.join(dir, 'sc-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'sc-test'), { encoding: 'utf-8', timeout: 30_000 });
  assertEq(stdout.trim(), '1 0 1 0', `contains 语义应与 interp 对齐：${stdout}`);
});

test('emit', 'cpp Vec::insert/Vec::remove + HashMap 全表面（g++ 编译+链接+运行语义级）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'vecmap-cpp');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vm.hsl'),
    `fn insert_and_remove(mut v: Vec<i32>) -> i32 {
    v.insert(1, 99);
    let removed = v.remove(0);
    removed
}
fn map_ops(mut m: HashMap<String, i32>) -> i32 {
    m.insert("a", 1);
    m.insert("b", 2);
    let has_a = m.contains_key("a");
    let nk = m.keys().len();
    let nv = m.values().len();
    let got = m.get("a").unwrap_or(-1);
    let old = m.remove("b").unwrap_or(-5);
    let base = if has_a { 100 } else { 0 };
    base + nk + nv + got + old
}
fn main() {}
project {
    insert_and_remove -> "ir.cpp" : cpp,
    map_ops           -> "mo.cpp" : cpp,
}`,
  );
  const r = run(['emit', path.join(dir, 'vm.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 结构断言：Vec::insert/remove 走助手（返回元素非 iterator）
  const ir = fs.readFileSync(path.join(dir, 'ir.cpp'), 'utf-8');
  assert(ir.includes('_dhvInsert(v, 1, 99)'), `Vec::insert 应为 _dhvInsert 助手：\n${ir}`);
  assert(ir.includes('_dhvRemoveAt(v, 0)'), `Vec::remove 应为 _dhvRemoveAt 助手：\n${ir}`);
  assert(
    ir.includes('template <typename T> void _dhvInsert'),
    `prelude 应定义 _dhvInsert：\n${ir}`,
  );
  assert(
    ir.includes('template <typename T> T _dhvRemoveAt'),
    `prelude 应定义 _dhvRemoveAt：\n${ir}`,
  );
  // 结构断言：HashMap 全表面（insert/contains_key/keys/values/get/remove）
  const mo = fs.readFileSync(path.join(dir, 'mo.cpp'), 'utf-8');
  assert(mo.includes('m["a"] = 1;'), `HashMap::insert 应为 m[k] = v：\n${mo}`);
  assert(mo.includes('m.find("a") != m.end()'), `contains_key 应为 find != end：\n${mo}`);
  assert(mo.includes('_dhvKeys(m)'), `keys 应为 _dhvKeys 助手：\n${mo}`);
  assert(mo.includes('_dhvValues(m)'), `values 应为 _dhvValues 助手：\n${mo}`);
  assert(mo.includes('_dhvMapGet(m, "a")'), `get 应为 _dhvMapGet（Option 语义）：\n${mo}`);
  assert(mo.includes('_dhvMapRemove(m, "b")'), `remove 应为 _dhvMapRemove（Option 语义）：\n${mo}`);
  assert(!mo.includes('未翻译'), `map_ops 应为活体：\n${mo}`);
  // g++ 编译 + 链接 + 运行（与 interp 实测对齐：ir=10 / mo=107）
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'ir.cpp'), '-o', path.join(dir, 'ir.o')],
    { timeout: 60_000 },
  );
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'mo.cpp'), '-o', path.join(dir, 'mo.o')],
    { timeout: 60_000 },
  );
  const main = `#include <cstdint>
#include <string>
#include <vector>
#include <unordered_map>
#include <iostream>
#include <format>
int32_t insert_and_remove(std::vector<int32_t> v);
int32_t map_ops(std::unordered_map<std::string, int32_t> m);
int main() {
    std::cout << std::format("{}\\n", insert_and_remove({10, 20, 30}));
    std::unordered_map<std::string, int32_t> m;
    std::cout << std::format("{}\\n", map_ops(m));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'ir.o'),
      path.join(dir, 'mo.o'),
      '-o',
      path.join(dir, 'vm-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'vm-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  // [10,20,30]: insert(1,99) → [10,99,20,30]; remove(0) → 10
  assertEq(lines[0], '10', `insert_and_remove([10,20,30])=10：${stdout}`);
  // map: 100(has) + 2(keys) + 2(values) + 1(get a) + 2(remove b) = 107
  assertEq(lines[1], '107', `map_ops=107：${stdout}`);
});

test('emit', 'cpp/go Vec::get / HashMap::get Option 语义（越界/缺键 → 默认值）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'get-opt');
  fs.mkdirSync(dir, { recursive: true });
  // v1.4.7：关闭 v1.4.3 遗留的「下标近似」—— get 走类型感知 Option 助手
  fs.writeFileSync(
    path.join(dir, 'go.hsl'),
    `fn vec_get(v: Vec<i32>, i: i32) -> i32 {
    v.get(i).unwrap_or(-1)
}
fn map_get(m: HashMap<String, i32>, k: String) -> i32 {
    m.get(k).unwrap_or(-7)
}
fn main() {}
project {
    vec_get -> "vg.cpp" : cpp,
    map_get -> "mg.cpp" : cpp,
    vec_get -> "vg.go"  : go,
    map_get -> "mg.go"  : go,
}`,
  );
  const r = run(['emit', path.join(dir, 'go.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const vg = fs.readFileSync(path.join(dir, 'vg.cpp'), 'utf-8');
  assert(
    vg.includes('_dhvVecGet(v, i)'),
    `Vec::get 应为 _dhvVecGet（Option 助手，非下标近似）：\n${vg}`,
  );
  // 函数体（跳过 prelude 助手定义）不应有裸下标 get —— 助手内部的 v[i] 是合法的带边界检查访问
  const vgBody = vg.split('int32_t vec_get')[1] ?? '';
  assert(!vgBody.includes('v[i]'), `函数体不应有裸下标近似（越界 UB 语义漂移）：\n${vgBody}`);
  const mg = fs.readFileSync(path.join(dir, 'mg.cpp'), 'utf-8');
  assert(mg.includes('_dhvMapGet(m, k)'), `HashMap::get 应为 _dhvMapGet：\n${mg}`);
  // go 结构断言
  const vgg = fs.readFileSync(path.join(dir, 'vg.go'), 'utf-8');
  assert(vgg.includes('_dhvVecGet(v, i)'), `go Vec::get 应为 _dhvVecGet：\n${vgg}`);
  assert(vgg.includes('func _dhvVecGet[T any]'), `go prelude 应定义 _dhvVecGet：\n${vgg}`);
  const mgg = fs.readFileSync(path.join(dir, 'mg.go'), 'utf-8');
  assert(mgg.includes('_dhvMapGet(m, k)'), `go HashMap::get 应为 _dhvMapGet：\n${mgg}`);
  // g++ 编译 + 链接 + 运行：OOB/缺键 → 默认值（与 interp 对齐）
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'vg.cpp'), '-o', path.join(dir, 'vg.o')],
    { timeout: 60_000 },
  );
  execFileSync(
    'g++',
    ['-std=c++23', '-c', path.join(dir, 'mg.cpp'), '-o', path.join(dir, 'mg.o')],
    { timeout: 60_000 },
  );
  const main = `#include <cstdint>
#include <string>
#include <vector>
#include <unordered_map>
#include <iostream>
#include <format>
int32_t vec_get(std::vector<int32_t> v, int32_t i);
int32_t map_get(std::unordered_map<std::string, int32_t> m, std::string k);
int main() {
    std::vector<int32_t> v{5, 6, 7};
    std::unordered_map<std::string, int32_t> m{{"a", 1}};
    std::cout << std::format("{} {} {} {} {}\\n",
        vec_get(v, 1), vec_get(v, 9), vec_get(v, -1), map_get(m, "a"), map_get(m, "zz"));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'vg.o'),
      path.join(dir, 'mg.o'),
      '-o',
      path.join(dir, 'go-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'go-test'), { encoding: 'utf-8', timeout: 30_000 });
  assertEq(
    stdout.trim(),
    '6 -1 -1 1 -7',
    `get Option 语义应与 interp 对齐（OOB/缺键 → 默认值）：${stdout}`,
  );
});

test('emit', 'let 块初始化（let x = if/match/if-let）—— 声明 + 分支尾赋值模式', () => {
  const dir = path.join(TMP, 'let-block');
  fs.mkdirSync(dir, { recursive: true });
  // 🔴 v1.4.7 修复：此前全部 7 语言回退 contract（expr() 遇块直接 throw；interp 却支持）
  fs.writeFileSync(
    path.join(dir, 'lb.hsl'),
    `fn pick(b: bool) -> i32 {
    let base = if b { 100 } else { 0 };
    base
}
fn score(b: bool) -> i32 {
    let s = match b { true => 10, false => 20 };
    s
}
fn opt_val(o: Option<i32>) -> i32 {
    let v = if let Some(x) = o { x } else { -1 };
    v
}
fn main() {}
project {
    pick    -> "pick.py"    : python,
    pick    -> "pick.rs"    : rust,
    pick    -> "pick.ts"    : typescript,
    score   -> "score.py"   : python,
    score   -> "score.cpp"  : cpp,
    opt_val -> "ov.py"      : python,
    opt_val -> "ov.cpp"     : cpp,
}`,
  );
  const r = run(['emit', path.join(dir, 'lb.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 全部活体（此前回退 contract）
  for (const f of ['pick.py', 'pick.rs', 'pick.ts', 'score.py', 'score.cpp', 'ov.py', 'ov.cpp']) {
    const src = fs.readFileSync(path.join(dir, f), 'utf-8');
    assert(!src.includes('未翻译'), `${f} 应为活体（let 块初始化）：\n${src}`);
    assert(src.includes('(live)'), `${f} 应带 (live) 标记：\n${src}`);
  }
  // python：分支内赋值（免声明）
  const py = fs.readFileSync(path.join(dir, 'pick.py'), 'utf-8');
  assert(/if b:\n\s+base = 100\n\s+else:\n\s+base = 0/.test(py), `python 应分支内赋值：\n${py}`);
  // rust：let 延迟初始化 + 分支赋值
  const rs = fs.readFileSync(path.join(dir, 'pick.rs'), 'utf-8');
  assert(/let base;/.test(rs), `rust 应延迟初始化声明 let base;：\n${rs}`);
  assert(/base = 100;/.test(rs), `rust 分支尾应赋值：\n${rs}`);
  // cpp：无注解时按分支值推导 int64_t 声明
  const cpp = fs.readFileSync(path.join(dir, 'score.cpp'), 'utf-8');
  assert(/int64_t s;/.test(cpp), `cpp 无注解 let 块初始化应推导 int64_t s;：\n${cpp}`);
  // python 语义级验证（pick/score/opt_val 与 interp 对齐）
  const runner = `import sys; sys.path.insert(0, ${JSON.stringify(dir)})
from pick import pick
from score import score
from ov import opt_val
assert pick(True) == 100 and pick(False) == 0, (pick(True), pick(False))
assert score(True) == 10 and score(False) == 20, (score(True), score(False))
assert opt_val(42) == 42 and opt_val(None) == -1, (opt_val(42), opt_val(None))
print('py-letblock-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), runner);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('py-letblock-ok'), `python let 块初始化语义验证异常：${stdout}`);
});

test(
  'emit',
  'cpp String 方法族（trim/lower/upper/starts/ends/replace/split/splitWS/lines/repeat/char_count/join）',
  () => {
    if (!needCpp23()) return;
    const dir = path.join(TMP, 'str-cpp');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'sm.hsl'),
      `fn str_ops(s: String) -> String {
    let t = s.trim();
    let l = t.to_lowercase();
    let r = l.replace("world", "hsl");
    r
}
fn str_checks(s: String) -> i32 {
    let a = if s.starts_with("he") { 1 } else { 0 };
    let b = if s.ends_with("ld") { 1 } else { 0 };
    let c = if s.contains("o w") { 1 } else { 0 };
    a + b + c
}
fn str_split(s: String) -> i32 {
    let parts = s.split(",");
    parts.len()
}
fn str_ws(s: String) -> i32 {
    let words = s.split_whitespace();
    words.len()
}
fn str_count(s: String) -> i32 {
    let n = s.char_count();
    let doubled = s.repeat(2);
    let dlen = doubled.char_count();
    n + dlen
}
fn str_lines(s: String) -> i32 {
    let ls = s.lines();
    ls.len()
}
fn str_join(v: Vec<String>) -> String {
    v.join("-")
}
fn main() {}
project {
    str_ops    -> "so.cpp"  : cpp,
    str_checks -> "sc.cpp"  : cpp,
    str_split  -> "ss.cpp"  : cpp,
    str_ws     -> "sw.cpp"  : cpp,
    str_count  -> "sct.cpp" : cpp,
    str_lines  -> "sl.cpp"  : cpp,
    str_join   -> "sj.cpp"  : cpp,
}`,
    );
    const r = run(['emit', path.join(dir, 'sm.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
    // 结构断言：助手映射（C++ 标准库无这些便捷函数）
    const so = fs.readFileSync(path.join(dir, 'so.cpp'), 'utf-8');
    assert(so.includes('_dhvTrim(s)'), `trim 应为 _dhvTrim 助手：\n${so}`);
    assert(so.includes('_dhvToLower('), `to_lowercase 应为 _dhvToLower：\n${so}`);
    assert(
      so.includes('_dhvReplaceAll('),
      `replace 应为 _dhvReplaceAll（std::string::replace 是下标式）：\n${so}`,
    );
    const sc = fs.readFileSync(path.join(dir, 'sc.cpp'), 'utf-8');
    assert(sc.includes('s.starts_with("he")'), `starts_with 应为 C++20 starts_with：\n${sc}`);
    assert(sc.includes('s.ends_with("ld")'), `ends_with 应为 C++20 ends_with：\n${sc}`);
    const ss = fs.readFileSync(path.join(dir, 'ss.cpp'), 'utf-8');
    assert(ss.includes('_dhvSplit(s, ",")'), `split 应为 _dhvSplit 助手：\n${ss}`);
    const sw = fs.readFileSync(path.join(dir, 'sw.cpp'), 'utf-8');
    assert(sw.includes('_dhvSplitWS(s)'), `split_whitespace 应为 _dhvSplitWS：\n${sw}`);
    const sct = fs.readFileSync(path.join(dir, 'sct.cpp'), 'utf-8');
    assert(
      sct.includes('_dhvCharCount(s)'),
      `char_count 应为 _dhvCharCount（UTF-8 码点计数）：\n${sct}`,
    );
    assert(sct.includes('_dhvRepeat(s, 2)'), `repeat 应为 _dhvRepeat：\n${sct}`);
    const sl = fs.readFileSync(path.join(dir, 'sl.cpp'), 'utf-8');
    assert(
      sl.includes('_dhvSplit(s, "\\n")'),
      `lines 应为 _dhvSplit(s, "\\n")（py 语义对齐）：\n${sl}`,
    );
    const sj = fs.readFileSync(path.join(dir, 'sj.cpp'), 'utf-8');
    assert(
      sj.includes('_dhvJoin(v, "-")'),
      `join 应为 _dhvJoin（if constexpr string/数值分发）：\n${sj}`,
    );
    // g++ 编译全部 + 链接运行语义（与 interp 实测逐字对齐）
    const objs: string[] = [];
    for (const f of ['so', 'sc', 'ss', 'sw', 'sct', 'sl', 'sj']) {
      const o = path.join(dir, `${f}.o`);
      execFileSync('g++', ['-std=c++23', '-c', path.join(dir, `${f}.cpp`), '-o', o], {
        timeout: 60_000,
      });
      objs.push(o);
    }
    const main = `#include <cstdint>
#include <string>
#include <vector>
#include <iostream>
#include <format>
std::string str_ops(std::string s);
int32_t str_checks(std::string s);
int32_t str_split(std::string s);
int32_t str_ws(std::string s);
int32_t str_count(std::string s);
int32_t str_lines(std::string s);
std::string str_join(std::vector<std::string> v);
int main() {
    std::cout << std::format("{}|{}|{}|{}|{}|{}|{}\\n",
        str_ops("  Hello world  "), str_checks("hello world"), str_split("a,b,c"),
        str_ws("  alpha beta  gamma "), str_count("abc"), str_lines("x\\ny\\n"), str_join({"a", "b", "c"}));
    return 0;
}`;
    fs.writeFileSync(path.join(dir, 'main.cpp'), main);
    execFileSync(
      'g++',
      ['-std=c++23', path.join(dir, 'main.cpp'), ...objs, '-o', path.join(dir, 'sm-test')],
      { timeout: 120_000 },
    );
    const stdout = execFileSync(path.join(dir, 'sm-test'), { encoding: 'utf-8', timeout: 30_000 });
    assertEq(
      stdout.trim(),
      'hello hsl|3|3|3|9|3|a-b-c',
      `String 方法族语义应与 interp 逐字对齐：${stdout}`,
    );
  },
);

test('emit', 'go HashMap 助手族结构断言（keys/values/get/remove + Vec insert/remove/get）', () => {
  const dir = path.join(TMP, 'go-helpers');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'gh.hsl'),
    `fn map_ops(mut m: HashMap<String, i64>) -> i64 {
    m.insert("a", 1);
    let nk = m.keys().len();
    let nv = m.values().len();
    let got = m.get("a").unwrap_or(-1);
    let old = m.remove("a").unwrap_or(-5);
    nk + nv + got + old
}
fn vec_ops(mut v: Vec<i64>) -> i64 {
    v.insert(0, 9);
    let r = v.remove(0);
    let g = v.get(0).unwrap_or(-1);
    r + g
}
fn main() {}
project {
    map_ops -> "mo.go" : go,
    vec_ops -> "vo.go" : go,
}`,
  );
  const r = run(['emit', path.join(dir, 'gh.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const mo = fs.readFileSync(path.join(dir, 'mo.go'), 'utf-8');
  assert(!mo.includes('未翻译'), `map_ops.go 应为活体：\n${mo}`);
  // go 助手族结构断言（泛型 + 指针 Option 表示）—— v1.4.10：同 package 多文件助手去重，
  // mo.go 为首个 go 文件（含全部助手定义）；vo.go 仅含 import + 调用点
  assert(
    mo.includes('func _dhvKeys[K comparable, V any]'),
    `prelude 应定义 _dhvKeys 泛型助手：\n${mo}`,
  );
  assert(mo.includes('func _dhvValues[K comparable, V any]'), `prelude 应定义 _dhvValues：\n${mo}`);
  assert(mo.includes('func _dhvMapGet[K comparable, V any]'), `prelude 应定义 _dhvMapGet：\n${mo}`);
  assert(
    mo.includes('func _dhvMapRemove[K comparable, V any]'),
    `prelude 应定义 _dhvMapRemove：\n${mo}`,
  );
  assert(mo.includes('func _dhvInsert[T any]'), `prelude 应定义 _dhvInsert：\n${mo}`);
  assert(mo.includes('func _dhvRemoveAt[T any]'), `prelude 应定义 _dhvRemoveAt：\n${mo}`);
  assert(mo.includes('func _dhvVecGet[T any]'), `prelude 应定义 _dhvVecGet：\n${mo}`);
  assert(mo.includes('_dhvKeys(m)'), `keys 应调用 _dhvKeys：\n${mo}`);
  assert(
    mo.includes('_dhvMapRemove(m, "a")'),
    `remove 应调用 _dhvMapRemove（*V 与 Option 指针一致，可链式 unwrap_or）：\n${mo}`,
  );
  // 🔴 v1.4.7 修复断言：旧版匿名函数返回 any —— 链式 .unwrap_or(d) 解引用 any 是编译错误
  assert(!mo.includes('func() any'), `不应再使用匿名函数 any 表示（链式解引用编译错误）：\n${mo}`);
  const vo = fs.readFileSync(path.join(dir, 'vo.go'), 'utf-8');
  assert(vo.includes('_dhvInsert(&v, 0, 9)'), `go Vec::insert 应为 _dhvInsert(&v, ...)：\n${vo}`);
  assert(vo.includes('_dhvRemoveAt(&v, 0)'), `go Vec::remove 应为 _dhvRemoveAt(&v, ...)：\n${vo}`);
  assert(vo.includes('_dhvVecGet(v, 0)'), `go Vec::get 应为 _dhvVecGet：\n${vo}`);
  // v1.4.10：非首文件不再重复声明助手（import 按需裁剪后仅含实际引用的包）
  assert(
    !vo.includes('func _dhvInsert[T any]'),
    `非首 go 文件不应重复声明助手（同 package 去重）：\n${vo}`,
  );
  // v1.4.10 新增：真机 go build 编译级验证（工具链可用时）
  const GO = goBin();
  if (GO) {
    const bdir = path.join(dir, 'gobuild');
    fs.mkdirSync(bdir, { recursive: true });
    fs.copyFileSync(path.join(dir, 'mo.go'), path.join(bdir, 'mo.go'));
    fs.copyFileSync(path.join(dir, 'vo.go'), path.join(bdir, 'vo.go'));
    execFileSync(GO, ['mod', 'init', 'gh'], { cwd: bdir, timeout: 30_000, stdio: 'pipe' });
    execFileSync(GO, ['build', './...'], { cwd: bdir, timeout: 120_000, stdio: 'pipe' });
  }
});

// ===========================================================================
// v1.4.8 新增测试（88→96）：Option 链式家族 + cpp/go Vec sort/clear/extend/append + 闭包翻译 + 数组字面量修复
// ===========================================================================

test('emit', 'cpp Option::map/and_then 链式家族（g++ 编译+运行语义级）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-optchain');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'opt.hsl'),
    `fn opt_map(x: i64) -> i64 {
    let a: Option<i64> = Option::Some(x);
    let b = a.map(|v| v * 2);
    let r = b.unwrap_or(0);
    r
}
fn opt_and_then(x: i64) -> i64 {
    let a: Option<i64> = Option::Some(x);
    let b = a.and_then(|v| Option::Some(v + 1));
    b.unwrap_or(0)
}
fn opt_chain_none() -> i64 {
    let a: Option<i64> = Option::None;
    let b = a.map(|v| v * 2);
    b.unwrap_or(-1)
}
fn main() {}
project {
    opt_map -> "opt_map.cpp" : cpp,
    opt_and_then -> "opt_and_then.cpp" : cpp,
    opt_chain_none -> "opt_chain_none.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'opt.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  for (const fn of ['opt_map', 'opt_and_then', 'opt_chain_none']) {
    const cpp = fs.readFileSync(path.join(dir, fn + '.cpp'), 'utf-8');
    assert(!cpp.includes('未翻译'), `${fn}.cpp 应为活体（非 contract 回退）：\n${cpp}`);
    assert(
      cpp.includes('#ifndef DHV_OPT_HELPER'),
      `prelude 应定义 DHV_OPT_HELPER include guard：\n${cpp}`,
    );
    assert(
      cpp.includes('template <typename T, typename F>'),
      `prelude 应含 _dhvOptMap 模板助手：\n${cpp}`,
    );
  }
  // 结构断言：map → _dhvOptMap；and_then → _dhvOptAndThen；闭包 → [&] (auto _x) { return ...; }
  const om = fs.readFileSync(path.join(dir, 'opt_map.cpp'), 'utf-8');
  assert(om.includes('_dhvOptMap(a,'), `Option::map 应映射 _dhvOptMap：\n${om}`);
  assert(
    /_dhvOptMap\(a,\s*\[&\]\s*\(auto\s+\w+\)\s*\{\s*return/.test(om),
    `闭包应翻译为 cpp lambda [&] (auto x) { return ...; }：\n${om}`,
  );
  const oan = fs.readFileSync(path.join(dir, 'opt_and_then.cpp'), 'utf-8');
  assert(
    oan.includes('_dhvOptAndThen(a,'),
    `Option::and_then 应映射 _dhvOptAndThen（recv=a）：\n${oan}`,
  );
  assert(
    oan.includes('auto _dhvSome(') || oan.includes('_dhvSome(('),
    `and_then 闭包内 Option::Some 应映射 _dhvSome：\n${oan}`,
  );
  const on = fs.readFileSync(path.join(dir, 'opt_chain_none.cpp'), 'utf-8');
  assert(on.includes('_dhvOptMap(a,'), `None.map() 也应映射 _dhvOptMap：\n${on}`);
  assert(on.includes('.value_or('), `unwrap_or 应映射 value_or：\n${on}`);
  // 编译 + 链接 + 运行（语义对齐 interp）
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int64_t opt_map(int64_t x);
int64_t opt_and_then(int64_t x);
int64_t opt_chain_none();
int main() {
    std::cout << std::format("{}\\n", opt_map(5));
    std::cout << std::format("{}\\n", opt_and_then(7));
    std::cout << std::format("{}\\n", opt_chain_none());
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'opt_map.cpp'),
      path.join(dir, 'opt_and_then.cpp'),
      path.join(dir, 'opt_chain_none.cpp'),
      '-o',
      path.join(dir, 'opt-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'opt-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(lines[0], '10', `opt_map(5)=5*2=10：${stdout}`);
  assertEq(lines[1], '8', `opt_and_then(7)=7+1=8：${stdout}`);
  assertEq(lines[2], '-1', `opt_chain_none(None).map().unwrap_or(-1)=-1：${stdout}`);
});

test('emit', 'cpp Option::or/unwrap_or_else/expect（g++ 编译+运行语义级）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-optmisc');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'opt.hsl'),
    `fn opt_or_some() -> i64 {
    let a: Option<i64> = Option::Some(42);
    let b: Option<i64> = Option::None;
    let c = a.or(b);
    c.expect(String::from("必须存在"))
}
fn opt_or_none() -> i64 {
    let a: Option<i64> = Option::None;
    let b: Option<i64> = Option::Some(99);
    let c = a.or(b);
    c.unwrap_or(0)
}
fn opt_unwrap_or_else() -> i64 {
    let a: Option<i64> = Option::None;
    a.unwrap_or_else(|| 7)
}
fn main() {}
project {
    opt_or_some -> "or_some.cpp" : cpp,
    opt_or_none -> "or_none.cpp" : cpp,
    opt_unwrap_or_else -> "uoe.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'opt.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  for (const f of ['or_some', 'or_none', 'uoe']) {
    const cpp = fs.readFileSync(path.join(dir, f + '.cpp'), 'utf-8');
    assert(!cpp.includes('未翻译'), `${f}.cpp 应为活体：\n${cpp}`);
  }
  const os = fs.readFileSync(path.join(dir, 'or_some.cpp'), 'utf-8');
  assert(os.includes('_dhvOptOr('), `Option::or 应映射 _dhvOptOr：\n${os}`);
  assert(os.includes('_dhvOptExpect('), `Option::expect 应映射 _dhvOptExpect：\n${os}`);
  const on = fs.readFileSync(path.join(dir, 'or_none.cpp'), 'utf-8');
  assert(on.includes('_dhvOptOr('), `Option::or 应映射 _dhvOptOr：\n${on}`);
  assert(on.includes('.value_or('), `unwrap_or 应映射 value_or：\n${on}`);
  const uoe = fs.readFileSync(path.join(dir, 'uoe.cpp'), 'utf-8');
  assert(
    uoe.includes('_dhvOptUnwrapOrElse('),
    `unwrap_or_else 应映射 _dhvOptUnwrapOrElse：\n${uoe}`,
  );
  assert(
    /_dhvOptUnwrapOrElse\(a,\s*\[&\]\s*\(\)\s*\{\s*return\s+7;\s*\}\)/.test(uoe),
    `零参 lambda 应翻译为 [&] () { return 7; }：\n${uoe}`,
  );
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int64_t opt_or_some();
int64_t opt_or_none();
int64_t opt_unwrap_or_else();
int main() {
    std::cout << std::format("{}\\n", opt_or_some());
    std::cout << std::format("{}\\n", opt_or_none());
    std::cout << std::format("{}\\n", opt_unwrap_or_else());
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'or_some.cpp'),
      path.join(dir, 'or_none.cpp'),
      path.join(dir, 'uoe.cpp'),
      '-o',
      path.join(dir, 'opt-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'opt-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(lines[0], '42', `opt_or_some: Some(42).or(None).expect = 42：${stdout}`);
  assertEq(lines[1], '99', `opt_or_none: None.or(Some(99)).unwrap_or(0) = 99：${stdout}`);
  assertEq(lines[2], '7', `opt_unwrap_or_else: None.unwrap_or_else(|| 7) = 7：${stdout}`);
});

test('emit', 'go Option::or/expect 助手族结构断言（非闭包方法）', () => {
  const dir = path.join(TMP, 'go-opt');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'opt.hsl'),
    `fn opt_or_go(x: i64) -> i64 {
    let a: Option<i64> = Option::Some(x);
    let b: Option<i64> = Option::None;
    let c = a.or(b);
    c.expect(String::from("must exist"))
}
fn main() {}
project { opt_or_go -> "or.go" : go }`,
  );
  const r = run(['emit', path.join(dir, 'opt.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const go = fs.readFileSync(path.join(dir, 'or.go'), 'utf-8');
  assert(!go.includes('未翻译'), `or.go 应为活体：\n${go}`);
  assert(go.includes('func _dhvOptOr[T any]'), `prelude 应定义 _dhvOptOr 泛型助手：\n${go}`);
  assert(
    go.includes('func _dhvOptExpect[T any]'),
    `prelude 应定义 _dhvOptExpect 泛型助手：\n${go}`,
  );
  assert(go.includes('_dhvOptOr('), `Option::or 应调用 _dhvOptOr：\n${go}`);
  assert(go.includes('_dhvOptExpect('), `Option::expect 应调用 _dhvOptExpect：\n${go}`);
  // 🔴 闭包方法不应映射 go（HSL 闭包无类型注解，go func literal 需显式类型）
  assert(
    !go.includes('map(') || go.includes('_dhvOptMap(') === false,
    `go 不应误映射 Option::map/and_then/unwrap_or_else（缺类型推导）：\n${go}`,
  );
});

test('emit', 'cpp Vec::sort/is_sorted/clear/extend/append（g++ 编译+运行语义级）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-vecsort');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vec.hsl'),
    `fn sort_check(v: Vec<i32>) -> i32 {
    let mut w = v;
    w.sort();
    let sorted_ok = w.is_sorted();
    let first = w.get(0).unwrap_or(-1);
    let last = w.get(w.len() - 1).unwrap_or(-1);
    if sorted_ok { first * 100 + last } else { -999 }
}
fn extend_append_clear() -> i32 {
    let mut a = vec![1, 2];
    let b = vec![3, 4];
    a.extend(b);
    a.append(vec![5]);
    let total = a.len();
    total
}
fn clear_zero(v: Vec<i32>) -> i32 {
    let mut w = v;
    w.clear();
    w.len()
}
fn main() {}
project {
    sort_check -> "sort.cpp" : cpp,
    extend_append_clear -> "ext.cpp" : cpp,
    clear_zero -> "clr.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'vec.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const sc = fs.readFileSync(path.join(dir, 'sort.cpp'), 'utf-8');
  assert(sc.includes('std::sort(w.begin(), w.end())'), `cpp sort 应映射 std::sort：\n${sc}`);
  assert(
    sc.includes('std::is_sorted(w.begin(), w.end())'),
    `cpp is_sorted 应映射 std::is_sorted：\n${sc}`,
  );
  assert(sc.includes('_dhvVecGet(w,'), `cpp get 应映射 _dhvVecGet（v1.4.7 Option 语义）：\n${sc}`);
  const ex = fs.readFileSync(path.join(dir, 'ext.cpp'), 'utf-8');
  assert(
    ex.includes('_dhvExtend(a, b)'),
    `cpp extend 应映射 _dhvExtend 助手（recv=a，arg=b）：\n${ex}`,
  );
  assert(
    ex.includes('_dhvExtend(a, std::vector{5})'),
    `cpp append（接收 iterable）应映射 _dhvExtend（与 extend 同语义）：\n${ex}`,
  );
  assert(
    ex.includes('template <typename T> void _dhvExtend'),
    `prelude 应定义 _dhvExtend 模板助手（const ref 绑定临时防 length_error）：\n${ex}`,
  );
  assert(
    ex.includes('std::vector{1, 2}'),
    `vec! 宏应映射 std::vector{...}（v1.4.8 CTAD 修复）：\n${ex}`,
  );
  // 🔴 v1.4.8 修复断言：vec![1, 2] 旧版生成 [1, 2] 是 lambda 捕获语法（编译必炸）
  assert(!ex.match(/=\s*\[\d/), `不应再生成 [N, M] 数组字面量（lambda 捕获语法非法）：\n${ex}`);
  const cl = fs.readFileSync(path.join(dir, 'clr.cpp'), 'utf-8');
  assert(cl.includes('w.clear()'), `cpp clear 应映射 std::vector::clear：\n${cl}`);
  // 编译 + 链接 + 运行
  const main = `#include <cstdint>
#include <iostream>
#include <format>
#include <vector>
int32_t sort_check(std::vector<int32_t> v);
int32_t extend_append_clear();
int32_t clear_zero(std::vector<int32_t> v);
int main() {
    std::cout << std::format("{}\\n", sort_check({3,1,2,5,4}));
    std::cout << std::format("{}\\n", extend_append_clear());
    std::cout << std::format("{}\\n", clear_zero({1,2,3}));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'sort.cpp'),
      path.join(dir, 'ext.cpp'),
      path.join(dir, 'clr.cpp'),
      '-o',
      path.join(dir, 'vec-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'vec-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(
    lines[0],
    '105',
    `sort_check({3,1,2,5,4}) → sorted {1,2,3,4,5} → first=1*100+last=5=105：${stdout}`,
  );
  assertEq(lines[1], '5', `extend_append_clear: [1,2]+[3,4]+5 = 5 元素：${stdout}`);
  assertEq(lines[2], '0', `clear_zero: clear 后 len=0：${stdout}`);
});

test('emit', 'go Vec::sort/is_sorted/clear/extend/append 结构断言', () => {
  const dir = path.join(TMP, 'go-vecsort');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vec.hsl'),
    `fn sort_check(mut v: Vec<i32>) -> i32 {
    v.sort();
    let sorted_ok = v.is_sorted();
    if sorted_ok { 1 } else { 0 }
}
fn extend_append(mut v: Vec<i32>) -> i32 {
    let b = vec![7, 8];
    v.extend(b);
    v.append(vec![9]);
    v.len()
}
fn clear_v(mut v: Vec<i32>) -> i32 {
    v.clear();
    v.len()
}
fn main() {}
project {
    sort_check -> "sort.go" : go,
    extend_append -> "ext.go" : go,
    clear_v -> "clr.go" : go
}`,
  );
  const r = run(['emit', path.join(dir, 'vec.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const sg = fs.readFileSync(path.join(dir, 'sort.go'), 'utf-8');
  assert(sg.includes('slices.Sort(v)'), `go sort 应映射 slices.Sort：\n${sg}`);
  assert(sg.includes('slices.IsSorted(v)'), `go is_sorted 应映射 slices.IsSorted：\n${sg}`);
  const eg = fs.readFileSync(path.join(dir, 'ext.go'), 'utf-8');
  assert(eg.includes('v = append(v, (b)...)'), `go extend 应映射 append + ...：\n${eg}`);
  assert(
    eg.includes('v = append(v, ([]any{9})...)'),
    `go append（接收 iterable）应映射 append + ...（与 extend 同语义）：\n${eg}`,
  );
  const cg = fs.readFileSync(path.join(dir, 'clr.go'), 'utf-8');
  assert(cg.includes('v = nil'), `go clear 应映射 v = nil：\n${cg}`);
});

test('emit', 'cpp vec! 宏字面量修复（CTAD std::vector{...}）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-veclit');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'lit.hsl'),
    `fn sum_three() -> i32 {
    let v = vec![10, 20, 30];
    let a = v.first().unwrap_or(0);
    let b = v.last().unwrap_or(0);
    let c = v.get(1).unwrap_or(0);
    a + b + c
}
fn first_of_three() -> i32 {
    let v = vec![7, 8, 9];
    v.first().unwrap_or(-1)
}
fn main() {}
project {
    sum_three -> "sum.cpp" : cpp,
    first_of_three -> "first.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'lit.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const sc = fs.readFileSync(path.join(dir, 'sum.cpp'), 'utf-8');
  // 🔴 修复断言：v1.4.8 前 vec![10, 20, 30] 生成 [10, 20, 30] 是 lambda 捕获（非法）
  assert(sc.includes('std::vector{10, 20, 30}'), `vec! 宏应映射 std::vector{...}（CTAD）：\n${sc}`);
  assert(
    !sc.match(/=\s*\[\d+\s*,/),
    `不应再生成 [N, M, ...] 数组字面量（lambda 捕获非法）：\n${sc}`,
  );
  const fc = fs.readFileSync(path.join(dir, 'first.cpp'), 'utf-8');
  assert(fc.includes('std::vector{7, 8, 9}'), `vec! 宏应映射 std::vector{...}：\n${fc}`);
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int32_t sum_three();
int32_t first_of_three();
int main() {
    std::cout << std::format("{}\\n", sum_three());
    std::cout << std::format("{}\\n", first_of_three());
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'sum.cpp'),
      path.join(dir, 'first.cpp'),
      '-o',
      path.join(dir, 'lit-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'lit-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  // sum_three: first=10 + last=30 + get(1)=20 = 60
  assertEq(lines[0], '60', `sum_three: first=10+get(1)=20+last=30=60：${stdout}`);
  assertEq(lines[1], '7', `first_of_three: 7：${stdout}`);
});

test('emit', 'cpp Option::or 链 + unwrap_or 兜底（g++ 编译+运行）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-orchain');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'chain.hsl'),
    `fn three_opt(x: i64) -> i64 {
    let a: Option<i64> = Option::Some(x);
    let b: Option<i64> = Option::None;
    let c: Option<i64> = Option::Some(99);
    let r = a.or(b).or(c);
    r.unwrap_or(-1)
}
fn none_chain() -> i64 {
    let a: Option<i64> = Option::None;
    let b: Option<i64> = Option::None;
    let c: Option<i64> = Option::None;
    let r = a.or(b).or(c);
    r.unwrap_or(-7)
}
fn main() {}
project {
    three_opt -> "three.cpp" : cpp,
    none_chain -> "none.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'chain.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const tc = fs.readFileSync(path.join(dir, 'three.cpp'), 'utf-8');
  // 🔴 v1.4.7 matchDispatch hoist + v1.4.8 链式 or 助手：链式调用 .or().or().unwrap_or() 应无副作用双重求值问题
  // a.or(b).or(c).unwrap_or(-1) 应翻译为 _dhvOptOr(_dhvOptOr(a, b), c).value_or(-1)
  assert(tc.includes('_dhvOptOr('), `Option::or 应映射 _dhvOptOr：\n${tc}`);
  assert(tc.includes('.value_or('), `unwrap_or 应映射 value_or：\n${tc}`);
  // 编译 + 运行
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int64_t three_opt(int64_t x);
int64_t none_chain();
int main() {
    std::cout << std::format("{}\\n", three_opt(42));
    std::cout << std::format("{}\\n", none_chain());
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'three.cpp'),
      path.join(dir, 'none.cpp'),
      '-o',
      path.join(dir, 'chain-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'chain-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  assertEq(
    lines[0],
    '42',
    `three_opt(42): Some(42).or(None).or(Some(99)).unwrap_or(-1) = 42：${stdout}`,
  );
  assertEq(lines[1], '-7', `none_chain: None.or(None).or(None).unwrap_or(-7) = -7：${stdout}`);
});

test('emit', 'cpp 全活体回归（Option 链 + Vec 方法族 综合场景，g++ 编译+运行）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'cpp-combo');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'combo.hsl'),
    `fn process(mut v: Vec<i32>) -> i32 {
    v.sort();
    let sorted = v.is_sorted();
    if !sorted { return -1; }
    let first = v.first().unwrap_or(-1);
    let last = v.last().unwrap_or(-1);
    let mapped = Option::Some(first).map(|x| x * 10);
    let next = mapped.and_then(|x| Option::Some(x + last));
    next.unwrap_or(0)
}
fn build_pipeline() -> i32 {
    let mut v = vec![5, 3, 8, 1];
    v.extend(vec![9, 2]);
    v.sort();
    let n = v.len();
    if v.is_sorted() { n } else { -1 }
}
fn main() {}
project {
    process -> "proc.cpp" : cpp,
    build_pipeline -> "pipe.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'combo.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  for (const f of ['proc', 'pipe']) {
    const cpp = fs.readFileSync(path.join(dir, f + '.cpp'), 'utf-8');
    assert(!cpp.includes('未翻译'), `${f}.cpp 应为活体：\n${cpp}`);
  }
  const pc = fs.readFileSync(path.join(dir, 'proc.cpp'), 'utf-8');
  assert(
    pc.includes('std::sort') && pc.includes('std::is_sorted'),
    `process 应同时映射 sort + is_sorted：\n${pc}`,
  );
  assert(pc.includes('_dhvFirst(') && pc.includes('_dhvLast('), `first/last 应映射助手：\n${pc}`);
  assert(
    pc.includes('_dhvOptMap(') && pc.includes('_dhvOptAndThen('),
    `Option 链 map+and_then 应同时出现：\n${pc}`,
  );
  const pp = fs.readFileSync(path.join(dir, 'pipe.cpp'), 'utf-8');
  assert(pp.includes('std::vector{5, 3, 8, 1}'), `vec! 宏 CTAD：\n${pp}`);
  assert(pp.includes('_dhvExtend(v,'), `extend 应映射 _dhvExtend 助手：\n${pp}`);
  assert(pp.includes('std::sort'), `sort 应映射 std::sort：\n${pp}`);
  // 编译 + 运行
  const main = `#include <cstdint>
#include <iostream>
#include <format>
#include <vector>
int32_t process(std::vector<int32_t> v);
int32_t build_pipeline();
int main() {
    std::cout << std::format("{}\\n", process({3, 1, 2}));
    std::cout << std::format("{}\\n", build_pipeline());
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'proc.cpp'),
      path.join(dir, 'pipe.cpp'),
      '-o',
      path.join(dir, 'combo-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'combo-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  // process({3,1,2}) -> sort to {1,2,3} -> first=1, last=3 -> Some(1).map(x*10)=10 -> and_then(x+3)=13 -> unwrap_or(0)=13
  assertEq(lines[0], '13', `process({3,1,2}): sorted→first=1*10=10+last=3=13：${stdout}`);
  // build_pipeline: vec![5,3,8,1] + extend [9,2] = [5,3,8,1,9,2] -> sort -> [1,2,3,5,8,9] -> is_sorted=true -> len=6
  assertEq(lines[1], '6', `build_pipeline: 6 元素：${stdout}`);
});

test('sync', '双向工程闭环：改镜像 → 回写 → 重 emit 更新', () => {
  const src = path.join(TMP, 'sync-src');
  fs.mkdirSync(src, { recursive: true });
  fs.copyFileSync(path.join(ROOT, 'examples/backends-demo/model.hsl'), path.join(src, 'model.hsl'));
  const agentSrc = fs.readFileSync(path.join(ROOT, 'examples/backends-demo/agent.hsl'), 'utf-8');
  fs.writeFileSync(
    path.join(src, 'agent.hsl'),
    agentSrc.replace(/"..\/model.hsl"/g, '"./model.hsl"'),
    'utf-8',
  );
  const out = path.join(TMP, 'sync-out');
  let r = run(['emit', path.join(src, 'agent.hsl'), '--out', out]);
  assertEq(r.code, 0, '初始 emit');
  const pyPath = path.join(out, 'gen/python/describe.py');
  let py = fs.readFileSync(pyPath, 'utf-8');
  py = py.replace('format!("respond: {}", text)', 'format!("respond [synced]: {}", text)');
  fs.writeFileSync(pyPath, py, 'utf-8');
  r = run(['sync', pyPath, '--root', src]);
  assertEq(r.code, 0, `sync 应成功：${r.stdout}`);
  assert(r.stdout.includes('回写：1 处'), `应回写 1 处：${r.stdout}`);
  const hsl = fs.readFileSync(path.join(src, 'model.hsl'), 'utf-8');
  assert(hsl.includes('respond [synced]'), 'HSL 源应包含回写内容');
  r = run(['emit', path.join(src, 'agent.hsl'), '--out', out]);
  assertEq(r.code, 0, '回写后 re-emit');
  py = fs.readFileSync(pyPath, 'utf-8');
  assert(py.includes('respond [synced]'), '活体翻译应反映回写内容');
});

// ---------------------------------------------------------------------------
// 4. 模糊测试（词法/语法器不崩：干净报错即可）
// ---------------------------------------------------------------------------
function mustFailCleanly(src: string, label: string, mustFail = true): void {
  let threw = false;
  try {
    parseFileSource(src, '<fuzz>');
  } catch (e) {
    threw = true;
    const msg = (e as Error).message;
    assert(typeof msg === 'string' && msg.length > 0, `${label}: 报错信息为空`);
  }
  // v0.2.73 测试质量：`mustFailCleanly` 此前在「解析器静默接受」时无声通过 ——
  // 病态输入（未闭合字符串/块、BOM、空文件）必须真的失败，否则用例绿得没有意义。
  // 随机 token 汤可能整体合法，传 mustFail=false 只要求「不崩溃、报错可读」。
  if (mustFail) assert(threw, `${label}: 应报错但解析器静默接受了该输入`);
}

test('模糊', '随机 token 汤 ×200（不崩溃）', () => {
  const tokens = [
    'fn',
    'let',
    'mut',
    'match',
    'if',
    'struct',
    'enum',
    '{',
    '}',
    '(',
    ')',
    '::',
    '->',
    '=>',
    '&&',
    '||',
    '?',
    'graph',
    'loop',
    'edge',
    'node',
    'native',
    'project',
    'scale',
    '=',
    '==',
    '1',
    '"str"',
    'ident',
    'r"raw"',
    '#[cap]',
    ';',
    ',',
    '.',
    '&',
    '|',
    '!',
    '_',
    '0x1F',
    "'c'",
    'Vec',
    'Result',
    '<',
    '>',
    '+',
    '*',
  ];
  let seed = 12345;
  const rnd = (): number => {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    return seed / 0x7fffffff;
  };
  for (let i = 0; i < 200; i++) {
    const n = 1 + Math.floor(rnd() * 40);
    const parts: string[] = [];
    for (let j = 0; j < n; j++) parts.push(tokens[Math.floor(rnd() * tokens.length)]!);
    mustFailCleanly(parts.join(' '), `soup#${i}`, false);
  }
});

test('模糊', '病态输入：未闭合字符串/注释/块', () => {
  mustFailCleanly('fn main() { let s = "unterminated', 'unterminated-str');
  mustFailCleanly('fn main() { /* comment ', 'unterminated-block-comment');
  mustFailCleanly('fn main() { {{{{ ', 'unclosed-braces');
  mustFailCleanly('graph G { loop { ', 'unclosed-graph');
  mustFailCleanly('fn main() { let x = native python { import os', 'unclosed-native');
});

test('模糊', 'Unicode：CJK/emoji/全角/RTL 标识符不崩溃', () => {
  // 下面两条都是**合法**源码（CJK / RTL 标识符由 §1.3 的 non_ascii 规则允许），
  // 断言面是「不崩溃」；此前 mustFailCleanly 不校验是否真的失败，属于伪绿。
  parseFileSource('fn main() { println!("你好世界 🌍 ｈｅｌｌｏ"); }', '<u>');
  mustFailCleanly('fn main() { let 变量名 = 1; }', 'cjk-ident', false);
  mustFailCleanly('fn ‮main() {}', 'rtl-override', false);
});

test('模糊', 'BOM / CRLF / 空文件 / 纯注释不崩溃', () => {
  mustFailCleanly('\ufefffn main() {}', 'bom', false);
  parseFileSource('fn main() {\r\n    println!("crlf");\r\n}\r\n', '<crlf>');
  mustFailCleanly('', 'empty', false);
  parseFileSource('// 只有注释', '<c>');
});

test('模糊', '深嵌套 500 层（合法输入，不栈溢出）', () => {
  const deep = `fn main() { ${'('.repeat(500)} 1 ${')'.repeat(500)} }`;
  mustFailCleanly(deep, 'deep-parens', false);
  const deepBlock = `fn main() { ${'{'.repeat(400)} ${'}'.repeat(400)} }`;
  mustFailCleanly(deepBlock, 'deep-blocks', false);
});

test('模糊', '巨大字面量 / 长标识符不崩溃', () => {
  // 语法层合法（域检查是 check 期 S-16，不属于解析器职责），断言面是不崩溃。
  mustFailCleanly(`fn main() { let x = ${'9'.repeat(5000)}; }`, 'huge-int-lit', false);
  mustFailCleanly(`fn main() { let ${'a'.repeat(10000)} = 1; }`, 'long-ident', false);
  parseFileSource(
    'fn main() { let x = 123456789012345678901234567890; println!("{}", x); }',
    '<bigint>',
  );
});

// ---------------------------------------------------------------------------
// 5. CLI 边界
// ---------------------------------------------------------------------------
test('CLI', '未知参数 → 报错退出', () => {
  const r = run(['check', 'dhv-ts/examples/smoke.hsl', '--no-such-flag']);
  assert(r.code !== 0, '未知参数应非零退出');
  assert(r.stderr.includes('未知参数') || r.stderr.includes('error'), `应有报错：${r.stderr}`);
});

test('CLI', '入口文件不存在 → 干净报错', () => {
  const r = run(['check', '/tmp/definitely-not-exist.hsl']);
  assert(r.code !== 0, '应非零退出');
  assert(
    r.stderr.includes('不存在') || r.stdout.includes('不存在') || r.stderr.includes('error'),
    `应有报错：${r.stderr}`,
  );
});

test('CLI', 'check 缺参数 → usage + 退出码 2', () => {
  const r = run(['check']);
  assertEq(r.code, 2, '应退出码 2');
  assert(r.stdout.includes('用法'), '应有 usage');
});

test('CLI', '循环 import a→b→a（按引用补全，不挂起）', () => {
  const dir = path.join(TMP, 'cycle');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'a.hsl'),
    'export fn fa() -> i64 { 1 }\nimport { fb } from "./b.hsl";\nfn main() { println!("{}", fa() + fb()); }',
  );
  fs.writeFileSync(
    path.join(dir, 'b.hsl'),
    'export fn fb() -> i64 { 2 }\nimport { fa } from "./a.hsl";\nfn use_fa() -> i64 { fa() }',
  );
  const r = run(['run', path.join(dir, 'a.hsl'), '--quiet']);
  assertEq(r.code, 0, `循环 import 应可运行：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('3'), `fa()+fb()=3：${r.stdout}`);
});

test('CLI', 'import 不存在路径 → L-0 报错', () => {
  const dir = path.join(TMP, 'missing-import');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'a.hsl'), 'import { x } from "./nope.hsl";\nfn main() {}');
  const r = run(['check', path.join(dir, 'a.hsl')]);
  assert(r.code !== 0, '应失败');
  assert(
    r.stdout.includes('L-0') || r.stderr.includes('L-0') || r.stderr.includes('不存在'),
    `应有 L-0：${r.stdout}${r.stderr}`,
  );
});

test('CLI', 'run 入口无 fn main → R-1 报错', () => {
  const dir = path.join(TMP, 'nomain');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'a.hsl'), 'fn helper() -> i64 { 1 }');
  const r = run(['run', path.join(dir, 'a.hsl')]);
  assert(r.code !== 0, '应失败');
  assert(r.stdout.includes('main') || r.stderr.includes('main'), '应提到 main 约定');
});

test('CLI', 'targets 命令输出 38 后端', () => {
  const r = run(['targets']);
  assertEq(r.code, 0, 'targets 应成功');
  for (const lang of [
    'python',
    'typescript',
    'rust',
    'go',
    'cpp',
    'java',
    'haskell',
    'erlang',
    'zig',
    'vb',
    'yaml',
    'xml',
  ]) {
    assert(r.stdout.includes(lang), `targets 应含 ${lang}`);
  }
  assert(r.stdout.includes('32 编程语言') && r.stdout.includes('6 静态格式'), '应有总数说明');
});

// ---------------------------------------------------------------------------
// 5.5 v0.2.53 回归：import 别名（L-1）
// ---------------------------------------------------------------------------
// 实录：`import { Triage as TV } from ...` 后——
//   构造 `TV::Variant { .. }` 报「无法解析的结构体字面量」（evalStructExpr 按
//   原名查 this.enums）；match `TV::Variant { .. }` 却因 `enums.has(a)` 守卫
//   跳过而宽松通过 —— 构造位与模式位解析不对称。
// 修复：link 期把别名注册进全局类型注册表（enum + struct），模式位族名经
//   注册表解析（别名条目映射回原名 item）。
test('回归-L1', 'import 别名：枚举构造 + match 模式 + 结构体构造三通道一致', () => {
  const dir = path.join(TMP, 'alias-l1');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vocab.hsl'),
    `export enum Shape { Circle { radius: i64 }, Square { side: i64 } }
export struct Box { label: String }
`,
  );
  fs.writeFileSync(
    path.join(dir, 'main.hsl'),
    `import { Shape as S, Box as B } from "./vocab.hsl";

fn describe(s: S) -> String {
    match s {
        S::Circle { radius } => format!("circle r={}", radius),
        S::Square { side } => format!("square s={}", side),
    }
}

export fn main() -> i64 {
    let c = S::Circle { radius: 3 };
    let q = S::Square { side: 4 };
    let b = B { label: String::from("ok") };
    println!("{}", describe(c));
    println!("{}", describe(q));
    println!("{}", b.label);
    0
}
`,
  );
  const r = run(['run', path.join(dir, 'main.hsl'), '--quiet']);
  assertEq(r.code, 0, `别名构造应通过（exit=${r.code}）：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('circle r=3'), `别名 match 应命中：${r.stdout}`);
  assert(r.stdout.includes('square s=4'), `别名 match 第二分支：${r.stdout}`);
  assert(r.stdout.includes('ok'), `结构体别名构造应通过：${r.stdout}`);
});

test('回归-L1', 'import 别名：族名校验仍然严格（别名不产生类型混淆）', () => {
  const dir = path.join(TMP, 'alias-l1-strict');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'vocab.hsl'),
    `export enum Shape { Dot, Circle { radius: i64 } }
export enum Color { Dot }
`,
  );
  fs.writeFileSync(
    path.join(dir, 'main.hsl'),
    `import { Shape as S, Color as C } from "./vocab.hsl";

export fn main() -> i64 {
    let d = S::Dot;
    // 错族：Shape 值 vs Color 别名模式（两族同名单元变体 Dot）
    // 修复前：族检查对未注册首段静默跳过 → 变体名撞车误匹配；
    // 修复后：族名经注册表解析 → 不匹配，落到正确分支
    match d {
        C::Dot => { println!("WRONG-FAMILY-MATCHED"); },
        S::Dot => { println!("right-family"); },
        S::Circle { radius: _ } => { println!("never"); },
    }
    0
}
`,
  );
  const r = run(['run', path.join(dir, 'main.hsl'), '--quiet']);
  assertEq(r.code, 0, `运行应通过（exit=${r.code}）：${r.stdout}${r.stderr}`);
  assert(
    r.stdout.includes('right-family') && !r.stdout.includes('WRONG-FAMILY'),
    `族名校验应严格：${r.stdout}`,
  );
});

// ---------------------------------------------------------------------------
// 6. 压力测试
// ---------------------------------------------------------------------------
let stressCounter = 0;
function writeTmp(src: string): string {
  const p = path.join(TMP, `stress-${stressCounter++}.hsl`);
  fs.writeFileSync(p, src, 'utf-8');
  return p;
}

test('压力', '万级 Vec 操作（map/filter/sum 链）', () => {
  const r = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let mut v: Vec<i64> = vec![];
    let mut i: i64 = 0;
    while i < 10000 {
        v.push(i);
        i = i + 1;
    }
    let evens = v.filter(|x| x % 2 == 0);
    let doubled = evens.map(|x| x * 2);
    println!("count={} sum={}", doubled.len(), doubled.sum());
    0
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, '万级 Vec 应可运行');
  assert(r.stdout.includes('count=5000 sum=49990000'), `结果错误：${r.stdout}`);
});

test('压力', '深递归 5000 层 → 干净错误（不崩溃进程）', () => {
  const r = run([
    'run',
    writeTmp(
      `fn rec(n: i64) -> i64 { if n == 0 { 0 } else { rec(n - 1) } }\nfn main() -> i64 { println!("{}", rec(5000)); 0 }`,
    ),
    '--quiet',
  ]);
  assert(
    r.code === 0 || r.stderr.includes('运行期错误') || r.stdout.includes('运行期错误'),
    `应干净处理：exit=${r.code} ${r.stderr.slice(0, 200)}`,
  );
});

test('压力', '长字符串拼接 10k 次', () => {
  const r = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let mut s = String::from("");
    let mut i: i64 = 0;
    while i < 10000 {
        s.push_str("ab");
        i = i + 1;
    }
    println!("len={}", s.len());
    0
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, '长字符串应可运行');
  assert(r.stdout.includes('len=20000'), `长度错误：${r.stdout}`);
});

test('压力', '大 JSON 解析（std/json 本地解析器 2000 元素）', () => {
  const items: string[] = [];
  for (let i = 0; i < 2000; i++) items.push(`{"id":${i},"name":"item${i}","ok":${i % 2 === 0}}`);
  const json = `[${items.join(',')}]`;
  const p = writeTmp(`import { parse } from "std/json";\nfn main() -> i64 {
    let r = parse(String::from(${JSON.stringify(json)}));
    match r {
        Result::Ok(v) => { println!("ok"); },
        Result::Err(e) => { println!("err {}", e); },
    }
    0
}`);
  const r = run(['run', p, '--quiet']);
  assertEq(r.code, 0, '大 JSON 应可解析');
  assert(r.stdout.includes('ok'), `应解析成功：${r.stdout}`);
});

// ---------------------------------------------------------------------------
// v1.4.9 新增：parse::<T> / Option::filter / sort_by / 裸 None 链 / char 谓词
// ---------------------------------------------------------------------------

test('emit', 'String::parse::<T> turbofish 全语言活体（此前全部回退 contract）', () => {
  const dir = path.join(TMP, 'parse-all');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pp.hsl'),
    `fn parse_probe() -> i64 {
    let a = "42".parse::<i64>().unwrap_or(0);
    let b = "3.5".parse::<f64>().unwrap_or(0.0);
    let c = "xyz".parse::<i64>().is_err();
    let e = "-5".parse::<u32>().is_err();
    a
}
fn main() {}
project {
    parse_probe -> "pp.py" : python,
    parse_probe -> "pp.ts" : typescript,
    parse_probe -> "pp.rs" : rust,
    parse_probe -> "pp.go" : go,
    parse_probe -> "pp.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'pp.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'pp.py'), 'utf-8');
  assert(!py.includes('未翻译'), `python 应活体翻译 parse：\n${py}`);
  assert(py.includes("_dhv_parse_int('42', 'i64')"), `py int parse 应带类型实参：\n${py}`);
  assert(py.includes("_dhv_parse_float('3.5')"), `py float parse 应映射助手：\n${py}`);
  assert(
    py.includes("('xyz') is None") || py.includes('is None'),
    `py is_err 应为 None 检查：\n${py}`,
  );
  const ts = fs.readFileSync(path.join(dir, 'pp.ts'), 'utf-8');
  assert(!ts.includes('未翻译'), `ts 应活体翻译 parse：\n${ts}`);
  assert(
    ts.includes("_dhvParseInt(s, 'i64')") ||
      ts.includes('_dhvParseInt("42", \'i64\')') ||
      ts.includes("_dhvParseInt('42', 'i64')"),
    `ts int parse 应映射助手：\n${ts}`,
  );
  const rs = fs.readFileSync(path.join(dir, 'pp.rs'), 'utf-8');
  assert(rs.includes('"42".parse::<i64>()'), `rust 应原生 turbofish 直投：\n${rs}`);
  assert(rs.includes('.is_err()'), `rust is_err 原生：\n${rs}`);
  const go = fs.readFileSync(path.join(dir, 'pp.go'), 'utf-8');
  assert(!go.includes('未翻译'), `go 应活体翻译 parse：\n${go}`);
  assert(go.includes('_dhvParseInt("42", false)'), `go int parse 应映射助手：\n${go}`);
  assert(go.includes('_dhvParseInt("-5", true)'), `go u 型 parse 应传 unsigned=true：\n${go}`);
  assert(go.includes('_dhvParseFloat("3.5")'), `go float parse 应映射助手：\n${go}`);
  const cpp = fs.readFileSync(path.join(dir, 'pp.cpp'), 'utf-8');
  assert(!cpp.includes('未翻译'), `cpp 应活体翻译 parse：\n${cpp}`);
  assert(cpp.includes('_dhvParse<int64_t>("42")'), `cpp int parse 应模板实参：\n${cpp}`);
  assert(
    cpp.includes('_dhvParse<uint32_t>("-5")'),
    `cpp u 型 parse 应 unsigned 模板实参：\n${cpp}`,
  );
  assert(cpp.includes('_dhvParse<double>("3.5")'), `cpp float parse 应模板实参：\n${cpp}`);
  assert(
    cpp.includes('template <typename T>') && cpp.includes('std::optional<T> _dhvParse'),
    `cpp prelude 应定义 _dhvParse 模板助手：\n${cpp}`,
  );
});

test('emit', 'cpp String::parse g++ 编译+运行语义级（与 interp 逐字对齐）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'parse-cpp');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pp.hsl'),
    `fn parse_sem() -> i64 {
    let a = "42".parse::<i64>().unwrap_or(0);
    let b = "3.5".parse::<f64>().unwrap_or(0.0);
    let c = "xyz".parse::<i64>().is_err();
    let d = "  ".parse::<f64>().is_err();
    let e = "-5".parse::<u32>().is_err();
    let f = "42".parse::<i64>().is_ok();
    let g = "  99  ".parse::<i64>().unwrap_or(-1);
    let mut total = a + g;
    if c { total = total + 10; }
    if d { total = total + 100; }
    if e { total = total + 1000; }
    if f { total = total + 10000; }
    total
}
fn main() {}
project {
    parse_sem -> "pp.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'pp.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int64_t parse_sem();
int main() { std::cout << std::format("{}\\n", parse_sem()); return 0; }`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'pp.cpp'),
      '-o',
      path.join(dir, 'pp-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'pp-test'), { encoding: 'utf-8', timeout: 30_000 });
  // interp 实测：a=42 g=99 c=+10 d=+100（空串修复后 Err）e=+1000 f=+10000 → 11251
  assertEq(
    stdout.trim(),
    '11251',
    `parse 语义应与 interp 对齐（42+99+10+100+1000+10000）：${stdout}`,
  );
});

test('emit', 'python String::parse 语义级执行（python3 exec）', () => {
  const dir = path.join(TMP, 'parse-py');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'pp.hsl'),
    `fn parse_sem() -> i64 {
    let a = "42".parse::<i64>().unwrap_or(0);
    let c = "xyz".parse::<i64>().is_err();
    let e = "-5".parse::<u32>().is_err();
    let g = "  99  ".parse::<i64>().unwrap_or(-1);
    let h = "1_0".parse::<i64>().is_err();
    let mut total = a + g;
    if c { total = total + 10; }
    if e { total = total + 1000; }
    if h { total = total + 100000; }
    total
}
fn main() {}
project {
    parse_sem -> "pp.py" : python
}`,
  );
  const r = run(['emit', path.join(dir, 'pp.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const pyCode = `
ns = {}
exec(open('${path.join(dir, 'pp.py').replace(/\\/g, '/')}').read(), ns)
assert ns['parse_sem']() == 101151, ns['parse_sem']()
print('parse-py-semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('parse-py-semantics-ok'), `py parse 语义验证异常：${stdout}`);
});

test('回归', 'interp parse 空串语义修复（"".parse::<f64>() → Err）', () => {
  const r = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let bad = "  ".parse::<f64>().is_err();
    let ok = "3.5".parse::<f64>().is_ok();
    let int_bad = "".parse::<i64>().is_err();
    let mut total = 0;
    if bad { total = total + 1; }
    if ok { total = total + 10; }
    if int_bad { total = total + 100; }
    println!("{}", total);
    0
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, `run 应通过：${r.stderr}`);
  // 空白串 float parse → Err（v1.4.9 修复：此前 JS Number("") === 0 隐患 → Ok(0)）
  assert(r.stdout.includes('111'), `空串 parse 应统一 Err（1+10+100=111）：${r.stdout}`);
});

test('emit', 'Option::filter interp + python exec + cpp 结构（v1.4.9 新增 builtin）', () => {
  const dir = path.join(TMP, 'optfilter');
  fs.mkdirSync(dir, { recursive: true });
  // interp 语义先行
  const ri = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let g = Option::Some(5).filter(|x| x > 3).unwrap_or(-1);
    let h = Option::Some(2).filter(|x| x > 3).unwrap_or(-1);
    let i = Option::None.filter(|x| x > 3).unwrap_or(-1);
    println!("{}", g + h + i);
    0
}`),
    '--quiet',
  ]);
  assertEq(ri.code, 0, `interp 应支持 Option::filter：${ri.stderr}`);
  assert(ri.stdout.includes('3'), `interp filter 语义（5-1-1=3）：${ri.stdout}`);
  // 投射
  fs.writeFileSync(
    path.join(dir, 'of.hsl'),
    `fn opt_filter_sem() -> i64 {
    let g = Option::Some(5).filter(|x| x > 3).unwrap_or(-1);
    let h = Option::Some(2).filter(|x| x > 3).unwrap_or(-1);
    let i = Option::None.filter(|x| x > 3).unwrap_or(-2);
    g + h + i
}
fn main() {}
project {
    opt_filter_sem -> "of.py" : python,
    opt_filter_sem -> "of.cpp" : cpp,
    opt_filter_sem -> "of.rs" : rust
}`,
  );
  const r = run(['emit', path.join(dir, 'of.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'of.py'), 'utf-8');
  assert(!py.includes('未翻译'), `py 应活体翻译 filter：\n${py}`);
  assert(py.includes('_dhv_filter('), `py filter 应映射 _dhv_filter 助手：\n${py}`);
  const pyCode = `
ns = {}
exec(open('${path.join(dir, 'of.py').replace(/\\/g, '/')}').read(), ns)
assert ns['opt_filter_sem']() == 2, ns['opt_filter_sem']()
print('filter-py-semantics-ok')
`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  const stdout = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(stdout.includes('filter-py-semantics-ok'), `py filter 语义验证异常（5-1-2=2）：${stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'of.cpp'), 'utf-8');
  assert(!cpp.includes('未翻译'), `cpp 应活体翻译 filter：\n${cpp}`);
  assert(
    cpp.includes('_dhvOptFilter(_dhvSome(5),'),
    `cpp filter 应映射 _dhvOptFilter 助手：\n${cpp}`,
  );
  assert(
    cpp.includes('template <typename T, typename F>') &&
      cpp.includes('std::optional<T> _dhvOptFilter'),
    `cpp prelude 应定义 _dhvOptFilter：\n${cpp}`,
  );
  const rs = fs.readFileSync(path.join(dir, 'of.rs'), 'utf-8');
  assert(rs.includes('.filter(|x| (x > 3))'), `rust 应原生 filter 直投：\n${rs}`);
});

test('emit', 'cpp 裸 Option::None 链式修复（g++ 编译+运行 113 + 回归断言）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'none-chain');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'nc.hsl'),
    `fn none_chain() -> i64 {
    let a = Option::None.map(|x| x).unwrap_or(-1);
    let b = Option::None.filter(|x| x > 3).unwrap_or(-2);
    let c = Option::None.or(Option::Some(99)).unwrap_or(-3);
    let d = Option::None.is_none();
    let f = Option::None.unwrap_or(7);
    let mut total = a + b + c + f;
    if d { total = total + 10; }
    total
}
fn main() {}
project {
    none_chain -> "nc.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'nc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'nc.cpp'), 'utf-8');
  assert(!cpp.includes('未翻译'), `cpp 应活体翻译裸 None 链：\n${cpp}`);
  // 🔴 v1.4.9 修复断言：此前生成 _dhvOptMap(std::nullopt, f)（模板推导失败）/ std::nullopt.value_or(0) 编译必炸
  assert(
    !cpp.includes('_dhvOptMap(std::nullopt'),
    `不应再对 nullopt_t 调用模板助手（推导失败）：\n${cpp}`,
  );
  assert(
    !/std::nullopt\s*\.\s*value_or/.test(cpp),
    `不应再生成 nullopt.value_or（nullopt_t 无成员）：\n${cpp}`,
  );
  assert(cpp.includes('_dhvNone.map('), `None.map 应映射 _dhvNone 包装器：\n${cpp}`);
  assert(cpp.includes('_dhvNone.filter('), `None.filter 应映射 _dhvNone 包装器：\n${cpp}`);
  assert(cpp.includes('struct _dhvNoneT'), `prelude 应定义 _dhvNoneT 链式包装器：\n${cpp}`);
  assert(cpp.includes('auto d = true;'), `None.is_none() 应常量折叠 true：\n${cpp}`);
  const main = `#include <cstdint>
#include <iostream>
#include <format>
int64_t none_chain();
int main() { std::cout << std::format("{}\\n", none_chain()); return 0; }`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'nc.cpp'),
      '-o',
      path.join(dir, 'nc-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'nc-test'), { encoding: 'utf-8', timeout: 30_000 });
  // interp 实测：-1-2+99+7+10(true) = 113
  assertEq(stdout.trim(), '113', `None 链语义应与 interp 对齐：${stdout}`);
});

test('emit', 'cpp Vec::sort_by 稳定排序（g++ 编译+运行 + std::stable_sort 断言）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'sortby-cpp');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'sb.hsl'),
    `struct Item {
    name: String,
    score: i32,
}
fn sort_by_struct(mut v: Vec<Item>) -> i32 {
    v.sort_by(|it| it.score);
    v[0].score * 100 + v[1].score
}
fn sort_by_stable(mut v: Vec<i32>) -> i32 {
    v.sort_by(|x| x % 10);
    v[0] * 100 + v[1]
}
fn main() {}
project {
    sort_by_struct -> "sbs.cpp" : cpp,
    sort_by_stable -> "sbt.cpp" : cpp
}`,
  );
  const r = run(['emit', path.join(dir, 'sb.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const sbs = fs.readFileSync(path.join(dir, 'sbs.cpp'), 'utf-8');
  assert(!sbs.includes('未翻译'), `cpp 应活体翻译 sort_by：\n${sbs}`);
  assert(
    sbs.includes('std::stable_sort(v.begin(), v.end()'),
    `cpp sort_by 应映射 std::stable_sort：\n${sbs}`,
  );
  assert(
    !/std::sort\(v\.begin/.test(sbs),
    `不应使用非稳定 std::sort（稳定序与 interp/rust 对齐）：\n${sbs}`,
  );
  const sbt = fs.readFileSync(path.join(dir, 'sbt.cpp'), 'utf-8');
  assert(sbt.includes('std::stable_sort'), `字面量 key 也应 stable_sort：\n${sbt}`);
  const main = `#include <cstdint>
#include <iostream>
#include <format>
#include <string>
#include <vector>
struct Item { std::string name; int32_t score; };
int32_t sort_by_struct(std::vector<Item> v);
int32_t sort_by_stable(std::vector<int32_t> v);
int main() {
    std::cout << std::format("{}\\n", sort_by_struct({{"a", 30}, {"b", 10}, {"c", 20}}));
    std::cout << std::format("{}\\n", sort_by_stable({13, 21, 12, 31}));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'sbs.cpp'),
      path.join(dir, 'sbt.cpp'),
      '-o',
      path.join(dir, 'sb-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'sb-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  // interp 实测：按 score 排序 {10,20,30} → 10*100+20 = 1020
  assertEq(lines[0], '1020', `sort_by 结构体 key 应与 interp 对齐：${stdout}`);
  // 稳定排序：key(13)=3, key(21)=1, key(12)=2, key(31)=1 → 稳定保序 [21,31,12,13] → 21*100+31 = 2131
  assertEq(lines[1], '2131', `sort_by 稳定序（21 在 31 前）应与 interp 对齐：${stdout}`);
});

test('emit', 'go Vec::sort_by 闭包内联替换结构断言（sort.SliceStable + v[i] 替换）', () => {
  const dir = path.join(TMP, 'sortby-go');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'sb.hsl'),
    `struct Item {
    name: String,
    score: i32,
}
fn sort_by_struct(mut v: Vec<Item>) -> i32 {
    v.sort_by(|it| it.score);
    v[0].score * 100 + v[1].score
}
fn main() {}
project {
    sort_by_struct -> "sbs.go" : go,
    Item -> "item.go" : go
}`,
  );
  const r = run(['emit', path.join(dir, 'sb.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const sg = fs.readFileSync(path.join(dir, 'sbs.go'), 'utf-8');
  assert(!sg.includes('未翻译'), `go 应活体翻译 sort_by（闭包内联替换）：\n${sg}`);
  assert(sg.includes('sort.SliceStable(v,'), `go sort_by 应映射 sort.SliceStable：\n${sg}`);
  assert(!/sort\.Slice\(/.test(sg), `不应使用非稳定 sort.Slice：\n${sg}`);
  // 闭包体内联替换：|it| it.score → v[i].score < v[j].score（无 go 闭包值直投）
  assert(
    sg.includes('func(i, j int) bool { return v[i].score < v[j].score }'),
    `go comparator 应内联替换闭包体：\n${sg}`,
  );
  assert(sg.includes('"sort"'), `go prelude 应导入 sort 包：\n${sg}`);
});

test('emit', 'char 谓词 is_alphabetic/is_numeric（cpp g++ 编译+运行 + ts 正则断言）', () => {
  if (!needCpp23()) return;
  const dir = path.join(TMP, 'charpred');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'cp.hsl'),
    `fn char_pred(c: String, d: String, e: String, z: String) -> i32 {
    let a = c.is_alphabetic();
    let b = d.is_numeric();
    let g = e.is_alphabetic();
    let h = z.is_numeric();
    let mut total = 0;
    if a { total = total + 1; }
    if b { total = total + 10; }
    if g { total = total + 100; }
    if h { total = total + 1000; }
    total
}
fn main() {}
project {
    char_pred -> "cp.cpp" : cpp,
    char_pred -> "cp.go" : go,
    char_pred -> "cp.ts" : typescript
}`,
  );
  const r = run(['emit', path.join(dir, 'cp.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const cpp = fs.readFileSync(path.join(dir, 'cp.cpp'), 'utf-8');
  assert(!cpp.includes('未翻译'), `cpp 应活体翻译 char 谓词：\n${cpp}`);
  assert(cpp.includes('_dhvIsAlpha(c)'), `cpp is_alphabetic 应映射 _dhvIsAlpha：\n${cpp}`);
  assert(cpp.includes('_dhvIsDigit(d)'), `cpp is_numeric 应映射 _dhvIsDigit：\n${cpp}`);
  assert(cpp.includes('inline bool _dhvIsAlpha'), `cpp prelude 应定义 _dhvIsAlpha：\n${cpp}`);
  const ts = fs.readFileSync(path.join(dir, 'cp.ts'), 'utf-8');
  assert(
    ts.includes('/[A-Za-z\\u0080-\\uFFFF]/.test(c)'),
    `ts is_alphabetic 应映射 interp 同源正则：\n${ts}`,
  );
  assert(ts.includes('/[0-9]/.test(d)'), `ts is_numeric 应映射正则：\n${ts}`);
  const go = fs.readFileSync(path.join(dir, 'cp.go'), 'utf-8');
  assert(go.includes('_dhvIsAlpha(c)'), `go is_alphabetic 应映射 _dhvIsAlpha：\n${go}`);
  assert(go.includes('_dhvIsDigit(d)'), `go is_numeric 应映射 _dhvIsDigit：\n${go}`);
  const main = `#include <cstdint>
#include <iostream>
#include <format>
#include <string>
int32_t char_pred(std::string c, std::string d, std::string e, std::string z);
int main() {
    std::cout << std::format("{}\\n", char_pred("A", "5", "!", "z"));
    std::cout << std::format("{}\\n", char_pred("\\u00e9", "5", "A", "z"));
    return 0;
}`;
  fs.writeFileSync(path.join(dir, 'main.cpp'), main);
  execFileSync(
    'g++',
    [
      '-std=c++23',
      path.join(dir, 'main.cpp'),
      path.join(dir, 'cp.cpp'),
      '-o',
      path.join(dir, 'cp-test'),
    ],
    { timeout: 60_000 },
  );
  const stdout = execFileSync(path.join(dir, 'cp-test'), { encoding: 'utf-8', timeout: 30_000 });
  const lines = stdout.trim().split('\n');
  // interp 实测：'A'alpha=1 + '5'num=10 + '!'非alpha=0 + 'z'非num=0 → 11
  assertEq(lines[0], '11', `char 谓词应与 interp 对齐：${stdout}`);
  // 'é'(U+00E9 ≥ U+0080) alpha=1 + '5'num=10 + 'A'alpha=100 + 'z'非num=0 → 111（UTF-8 首字节 ≥ 0x80 精确对齐 interp 正则）
  assertEq(lines[1], '111', `非 ASCII 字符谓词应与 interp 对齐：${stdout}`);
});

// ===========================================================================
// v1.4.10 新增（105→109）：真机工具链编译级验证
// go 同 package 助手去重 + import 按需裁剪 / rust format 内联捕获修复 + HashMap 导入 /
// rustc+cargo 真机编译 / go vet / javac / kotlinc 探测式编译
// ===========================================================================

test('emit', 'rust format! 内联捕获修复（标识符内联 + 表达式位置参数，真机 rustc 编译）', () => {
  const RS = rustcBin();
  if (!RS) {
    console.log('        ⊘ 跳过：PATH 与 ~/.cargo/bin 都没有 rustc（本用例要真机编译）');
    return;
  }
  const dir = path.join(TMP, 'rs-fmt');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'fm.hsl'),
    `fn describe(name: String, count: i64) -> String {
    format!("tool {} with {} args", name, count)
}
fn vec_desc(v: Vec<i64>) -> String {
    format!("n={}", v.len())
}
fn main() {}
project { describe -> "fm.rs" : rust, vec_desc -> "vd.rs" : rust }`,
  );
  const r = run(['emit', path.join(dir, 'fm.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const rs = fs.readFileSync(path.join(dir, 'fm.rs'), 'utf-8');
  assert(!rs.includes('未翻译'), `describe 应为活体：\n${rs}`);
  // v1.4.10 修复断言：纯标识符实参 → 内联捕获（合法且惯用），且不重复传参
  //（v1.4.10 前的双重形态：{name} 内联捕获 + 参数列表同时传 name = rustc invalid format string）
  assert(
    rs.includes('format!("tool {name} with {count} args")'),
    `纯标识符应为内联捕获形态：\n${rs}`,
  );
  // 仅检查非注释代码行（hsl-mirror 镜像含原始 HSL 源码，允许含位置参数形态文本）
  const codeLines = rs
    .split('\n')
    .filter((l) => !l.trim().startsWith('//'))
    .join('\n');
  assert(!codeLines.includes('args", name, count'), `内联捕获不应重复传参：\n${codeLines}`);
  // 表达式实参（v.len()）→ 位置参数形态（内联捕获不支持方法调用）
  const vd = fs.readFileSync(path.join(dir, 'vd.rs'), 'utf-8');
  assert(vd.includes('format!("n={}", v.len())'), `表达式实参应为位置参数形态：\n${vd}`);
  assert(!vd.includes('{v.len()}'), `不应生成非法内联捕获 {v.len()}：\n${vd}`);
  // 真机编译级：单文件 lib crate
  execFileSync(
    RS,
    [
      '--edition',
      '2021',
      '--crate-type',
      'lib',
      path.join(dir, 'fm.rs'),
      '-o',
      path.join(dir, 'fm.rlib'),
    ],
    { timeout: 120_000 },
  );
  execFileSync(
    RS,
    [
      '--edition',
      '2021',
      '--crate-type',
      'lib',
      path.join(dir, 'vd.rs'),
      '-o',
      path.join(dir, 'vd.rlib'),
    ],
    { timeout: 120_000 },
  );
});

test('emit', 'rust HashMap 头部导入（真机 rustc 编译——此前 HashMap 未导入必炸）', () => {
  const RS = rustcBin();
  if (!RS) {
    console.log('        ⊘ 跳过：PATH 与 ~/.cargo/bin 都没有 rustc（本用例要真机编译）');
    return;
  }
  const dir = path.join(TMP, 'rs-map');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'mp.hsl'),
    `fn make() -> HashMap<String, i64> {
    let mut m: HashMap<String, i64> = HashMap::new();
    m.insert(String::from("a"), 1);
    m
}
fn main() {}
project { make -> "mp.rs" : rust }`,
  );
  const r = run(['emit', path.join(dir, 'mp.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const rs = fs.readFileSync(path.join(dir, 'mp.rs'), 'utf-8');
  assert(!rs.includes('未翻译'), `make 应为活体：\n${rs}`);
  // v1.4.10 修复断言：HashMap 非 prelude，头部必须 use（此前 rustc E0425 cannot find type HashMap）
  assert(rs.includes('use std::collections::HashMap;'), `rust 头部应导入 HashMap：\n${rs}`);
  execFileSync(
    RS,
    [
      '--edition',
      '2021',
      '--crate-type',
      'lib',
      path.join(dir, 'mp.rs'),
      '-o',
      path.join(dir, 'mp.rlib'),
    ],
    { timeout: 120_000 },
  );
});

test('emit', 'go 多文件助手去重 + import 按需裁剪（真机 go build + go vet）', () => {
  const GO = goBin();
  if (!GO) {
    console.log(
      '        ⊘ 跳过：PATH 与 ~/opt/go1.27/bin 都没有 go（本用例要真机 go build + vet）',
    );
    return;
  }
  const dir = path.join(TMP, 'go-dedup');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'dd.hsl'),
    `fn first_of(v: Vec<i64>) -> i64 {
    v.first().unwrap_or(-1)
}
fn last_of(v: Vec<i64>) -> i64 {
    v.last().unwrap_or(-9)
}
fn main() {}
project {
    first_of -> "fo.go" : go,
    last_of -> "lo.go" : go,
}`,
  );
  const r = run(['emit', path.join(dir, 'dd.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const f1 = fs.readFileSync(path.join(dir, 'fo.go'), 'utf-8');
  const f2 = fs.readFileSync(path.join(dir, 'lo.go'), 'utf-8');
  // v1.4.10 修复断言：同 package 助手单次声明 + 非首文件 import 按需（此前重复声明 + unused import 编译错误）
  const defs = [f1, f2].filter((t) => t.includes('func _dhvFirst[')).length;
  assertEq(
    defs,
    1,
    `助手应只在一个文件声明（同 package 去重）：fo=${f1.includes('func _dhvFirst[')} lo=${f2.includes('func _dhvFirst[')}`,
  );
  assert(
    f1.includes('func _dhvFirst[') || f2.includes('func _dhvFirst['),
    `首文件应声明 _dhvFirst 助手`,
  );
  // 真机编译级 + vet
  const bdir = path.join(dir, 'gobuild');
  fs.mkdirSync(bdir, { recursive: true });
  for (const f of ['fo.go', 'lo.go']) fs.copyFileSync(path.join(dir, f), path.join(bdir, f));
  execFileSync(GO, ['mod', 'init', 'dd'], { cwd: bdir, timeout: 30_000, stdio: 'pipe' });
  execFileSync(GO, ['build', './...'], { cwd: bdir, timeout: 120_000, stdio: 'pipe' });
  execFileSync(GO, ['vet', './...'], { cwd: bdir, timeout: 120_000, stdio: 'pipe' });
});

test('emit', 'javac 编译级验证（java 后端真机编译——此前仅结构断言）', () => {
  let JAVAC: string | null = null;
  for (const c of ['javac', path.join(os.homedir(), 'opt/jdk-21.0.12.1+1/bin/javac')]) {
    try {
      execFileSync(c, ['--version'], { encoding: 'utf-8', timeout: 5_000 });
      JAVAC = c;
      break;
    } catch {
      /* next */
    }
  }
  if (!JAVAC) {
    console.log(
      '        ⊘ 跳过：PATH 与 ~/opt/jdk-21 都没有 javac（本用例要真机编译 java 生成物）',
    );
    return;
  }
  const dir = path.join(TMP, 'java-compile');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'jc.hsl'),
    `struct Point { x: i64, y: i64 }
fn clamp(v: i64, lo: i64, hi: i64) -> i64 {
    if v < lo { lo } else if v > hi { hi } else { v }
}
fn main() {}
project {
    Point -> "Point.java" : java,
    clamp -> "Clamp.java" : java,
}`,
  );
  const r = run(['emit', path.join(dir, 'jc.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // 真机编译级：javac 全部生成 .java（此前 java 后端从未真机编译过）
  // -encoding UTF-8：Windows javac 默认 cp1252，生成物头部中文注释会 unmappable
  const javaFiles = fs
    .readdirSync(dir)
    .filter((f) => f.endsWith('.java'))
    .map((f) => f);
  assert(javaFiles.length > 0, `应生成 .java 文件：${fs.readdirSync(dir).join(', ')}`);
  execFileSync(JAVAC, ['-encoding', 'UTF-8', '-d', dir, ...javaFiles], {
    cwd: dir,
    timeout: 120_000,
    stdio: 'pipe',
  });
});

// ---- v0.2.55 第七轮锁定（L-15 / L-17 / L-18 / L-20）----
test('emit', 'L-15 入口守卫：python/js 投射 fn main 可执行且行为与 interp 全等', () => {
  const dir = path.join(TMP, 'entry-guard');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'eg.hsl'),
    `export fn main() -> i64 {
    println!("emit::a={}", 1 + 1);
    println!("emit::b={}", 2.0 * 1.5);
    0
}
project { main -> "gen/python/main.py" : python, main -> "gen/javascript/main.js" : javascript }`,
  );
  const r = run(['emit', path.join(dir, 'eg.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const py = fs.readFileSync(path.join(dir, 'gen/python/main.py'), 'utf-8');
  const js = fs.readFileSync(path.join(dir, 'gen/javascript/main.js'), 'utf-8');
  // 守卫存在性（python __main__ 惯例 / js import.meta 入口判别）
  assert(
    py.includes("globals().get('__name__') == '__main__'"),
    `python 入口守卫缺失：\n${py.slice(-300)}`,
  );
  assert(js.includes('_dhv_is_entry'), `js 入口守卫缺失：\n${js.slice(-300)}`);
  // 行为级：真机运行生成物，输出与 interp 全等（L-15 前生成物零输出零副作用 exit 0）
  // Windows：python print 输出 \r\n —— 统一剥离 \r 再比对
  const interp = run(['run', path.join(dir, 'eg.hsl')]);
  const interpLines = interp.stdout
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  const pyOut = execFileSync(pyExe(), [path.join(dir, 'gen/python/main.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  const jsOut = execFileSync('bun', [path.join(dir, 'gen/javascript/main.js')], {
    encoding: 'utf-8',
    timeout: 30_000,
  });
  const pyLines = pyOut
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  const jsLines = jsOut
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  assert(
    pyLines.join('|') === interpLines.join('|'),
    `python 输出漂移：${pyLines.join('|')} vs ${interpLines.join('|')}`,
  );
  assert(
    jsLines.join('|') === interpLines.join('|'),
    `js 输出漂移：${jsLines.join('|')} vs ${interpLines.join('|')}`,
  );
});

test('emit', 'L-15 入口守卫惰性：exec/import 消费形态不触发（退出码语义对齐）', () => {
  const dir = path.join(TMP, 'entry-inert');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'inert.hsl'),
    `export fn main() -> i64 { 0 }
project { main -> "gen/python/main.py" : python }`,
  );
  const r = run(['emit', path.join(dir, 'inert.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  // exec 裸函数体消费形态（语义级测试既有口径）：从首个 def 切片 exec，
  // 守卫用 globals().get('__name__') —— exec 命名空间无该键不炸、不触发
  const pyCode = `src = open('${fwd(dir)}/gen/python/main.py').read()
lines = src.splitlines()
fn_start = next(i for i, l in enumerate(lines) if l.startswith('def '))
ns = {}
exec(compile(chr(10).join(lines[fn_start:]), '<gen>', 'exec', flags=${PY_ANNOTATIONS_FLAG}), ns)
assert ns['main']() == 0
print('inert-ok')`;
  fs.writeFileSync(path.join(dir, 'verify.py'), pyCode);
  const out = execFileSync(pyExe(), [path.join(dir, 'verify.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  assert(out.includes('inert-ok'), `exec 消费形态应惰性：${out}`);
});

test('emit', 'L-17/L-18 截断除法与取模：负操作数三端语义全等（python/js vs interp）', () => {
  const dir = path.join(TMP, 'trunc-div');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'td.hsl'),
    `export fn q(a: i64, b: i64) -> i64 { a / b }
export fn m(a: i64, b: i64) -> i64 { a % b }
export fn main() -> i64 {
    println!("emit::d1={}", q(-7, 2));
    println!("emit::d2={}", q(7, -2));
    println!("emit::d3={}", q(16, 5));
    println!("emit::m1={}", m(-7, 2));
    println!("emit::m2={}", m(7, -2));
    0
}
project { q -> "gen/python/q.py" : python, q -> "gen/javascript/q.js" : javascript, m -> "gen/python/m.py" : python, m -> "gen/javascript/m.js" : javascript, main -> "gen/python/main.py" : python, main -> "gen/javascript/main.js" : javascript }`,
  );
  const r = run(['emit', path.join(dir, 'td.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const interp = run(['run', path.join(dir, 'td.hsl')]);
  // Windows：python print 输出 \r\n（文本模式换行翻译）—— 统一剥离 \r 再比对
  const want = interp.stdout
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  assertEq(want[0], 'emit::d1=-3', `interp 截断除语义锚点：${want[0]}`);
  const pyOut = execFileSync(pyExe(), [path.join(dir, 'gen/python/main.py')], {
    encoding: 'utf-8',
    timeout: 30_000,
    env: { ...process.env, PYTHONUTF8: '1' },
  });
  const jsOut = execFileSync('bun', [path.join(dir, 'gen/javascript/main.js')], {
    encoding: 'utf-8',
    timeout: 30_000,
  });
  const pyLines = pyOut
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  const jsLines = jsOut
    .replace(/\r/g, '')
    .split('\n')
    .filter((l) => l.startsWith('emit::'));
  // 历史缺陷锚点：python // floor（d1=-4）、js 浮点除（d3=3.2）、python floor 模（m1=1）
  assertEq(pyLines.join('|'), want.join('|'), `python 除模漂移：${pyLines.join('|')}`);
  assertEq(jsLines.join('|'), want.join('|'), `js 除模漂移：${jsLines.join('|')}`);
});

test('emit', 'L-20 js 枚举变体接线与 structLit camel 镜像（真机 bun 运行）', () => {
  const dir = path.join(TMP, 'js-enum-wire');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'je.hsl'),
    `enum Level { Low, High(i64) }
struct agent_config { n: i64 }
export fn main() -> i64 {
    let l = Level::High(7);
    let c = agent_config { n: 6 };
    let mut ok: i64 = 0;
    match l { Level::Low => ok = 1, Level::High(v) => ok = v }
    println!("emit::v={}", ok + c.n);
    0
}
project { Level -> "gen/javascript/level.js" : javascript, agent_config -> "gen/javascript/agent_config.js" : javascript, main -> "gen/javascript/main.js" : javascript }`,
  );
  const r = run(['emit', path.join(dir, 'je.hsl'), '--out', dir]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const main = fs.readFileSync(path.join(dir, 'gen/javascript/main.js'), 'utf-8');
  // 历史缺陷锚点：① import 原名 Low（js 只有 LOW 导出）② import agent_config（值导出是 camel agentConfig）
  assert(
    !/\bimport \{[^}]*\bLow\b[^}]*\}/.test(main),
    `js 不应 import 单元变体原名 Low（只有 LOW）：\n${main
      .split('\n')
      .filter((l) => l.startsWith('import'))
      .join('\n')}`,
  );
  assert(main.includes('agentConfig'), `snake struct 应镜像 camel：\n${main}`);
  // 真机运行（L-20 前模块加载即 SyntaxError）
  const jsOut = execFileSync('bun', [path.join(dir, 'gen/javascript/main.js')], {
    encoding: 'utf-8',
    timeout: 30_000,
  });
  assert(jsOut.includes('emit::v=13'), `js 枚举/struct 行为漂移：${jsOut}`);
});

// ---- v0.2.56 L-12 / L-13 / L-14 / S-17（hsl-fuzz 第六轮锁定） ----
test('检查规则', 'L-12 unicode 转义码点越域：\\u{110000} 报错（pest 域收紧镜像）', () => {
  const out = checkSrc(`fn main() { let s = "\\u{110000}"; println!("{}", s); }`);
  assert(out.includes('error'), `\`\\u{110000}\` 应被拒绝（0x10FFFF 上限）：${out.slice(0, 200)}`);
});
test('检查规则', 'L-12 unicode 转义下划线：\\u{_4_1_} 报错（双端口径统一为严格式）', () => {
  const out = checkSrc(`fn main() { let s = "\\u{_4_1_}"; println!("{}", s); }`);
  assert(out.includes('error'), `\`\\u{_4_1_}\` 应被拒绝（不含下划线）：${out.slice(0, 200)}`);
});
test('检查规则', 'L-12 unicode 合法边界：\\u{41}bc / \\u{10FFFF} / \\u{0} 零误报', () => {
  const out = checkSrc(`fn main() { let s = "\\u{41}bc\\u{10FFFF}\\u{0}"; println!("{}", s); }`);
  assert(out.includes('0 error'), `合法 unicode 族不应报错：${out.slice(0, 200)}`);
});
test(
  '检查规则',
  'L-13 float 后缀字面量：1f32 值 = 1.0（此前 dhv 静默归 0 —— 值级对拍实锤）',
  () => {
    const out = checkSrc(
      `fn main() { let a: f32 = 1f32; let b = 2.5f64; println!("{} {}", a, b); }`,
    );
    assert(out.includes('0 error'), `1f32/2.5f64 合法族不应报错：${out.slice(0, 200)}`);
  },
);
test('检查规则', 'L-14 1f32 kind = float（此前 ts 端 int token + f32 后缀漂移）', () => {
  // 词法层直测：kind 修正后 1f32 的 litTypeOf 应为 float（赋 f64 注解不触发 S1）
  const out = checkSrc(`fn main() { let x: f64 = 1f32; println!("{}", x); }`);
  assert(
    out.includes('0 error'),
    `1f32 应为 float kind（int 与 f64 混算会触发 S1）：${out.slice(0, 200)}`,
  );
});
test('检查规则', 'S-17 cast 域折叠漏报：300 as u8 + 300 报错（折叠后 344 越域）', () => {
  const out = checkSrc(`fn main() { let a: u8 = 300 as u8 + 300; println!("{}", a); }`);
  assert(out.includes('S-15'), `cast 折叠后越域应触发 S-15（S-17 补漏）：${out.slice(0, 200)}`);
});
test('检查规则', 'S-17 cast 域折叠零误报：300 as u8 + 200 通过（折叠后 244 域内）', () => {
  const out = checkSrc(`fn main() { let a: u8 = 300 as u8 + 200; println!("{}", a); }`);
  assert(out.includes('0 error'), `折叠后域内不应报错（误报门槛）：${out.slice(0, 200)}`);
});
test('检查规则', 'S-17 有符号 cast 环绕：200 as i8 - 300 报错（-356 越 i8 域）', () => {
  const out = checkSrc(`fn main() { let b: i8 = 200 as i8 - 300; println!("{}", b); }`);
  assert(out.includes('S-15'), `有符号 cast 环绕折叠后越域应触发 S-15：${out.slice(0, 200)}`);
});

// ---- v0.2.56 第九轮锁定（#L-22 $host.make 构造通道 + S-18 值模型断层预警）----
function l22Src(body: string): string {
  return `struct Entity {
    kind: String,
    value: String,
    confidence: f64,
}
enum Status {
    Ok,
    Warn { code: u32 },
    Pair { a: i64, b: i64 },
    Boxed(i64, i64),
}
${body}`;
}
test('运行期', '#L-22 $host.make 结构体：clone/字段读取/长度（此前 foreign panic）', () => {
  const src = l22Src(`fn main() -> i64 {
    let es: Vec<Entity> = native typescript {
        const raw = $host.json.parse("{\\"entities\\":[{\\"kind\\":\\"PER\\",\\"value\\":\\"Ada\\",\\"confidence\\":0.9},{\\"kind\\":\\"ORG\\",\\"value\\":\\"Acme\\",\\"confidence\\":0.75}]}");
        return raw.entities.map((e) => $host.make("Entity", { kind: e.kind, value: e.value, confidence: e.confidence }));
    };
    let e0 = es[0].clone();
    println!("make::len={} kind={} conf={}", es.len(), e0.kind, e0.confidence);
    return 0;
}`);
  fs.writeFileSync(path.join(TMP, 'l22a.hsl'), src);
  const r = run(['run', path.join(TMP, 'l22a.hsl'), '--quiet']);
  assertEq(r.code, 0, `运行应成功：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('make::len=2'), `Vec 长度：${r.stdout}`);
  assert(r.stdout.includes('kind=PER'), `字段读取：${r.stdout}`);
  assert(r.stdout.includes('conf=0.9'), `f64 字段：${r.stdout}`);
});
test('运行期', '#L-22 $host.make 命名字段变体：match 派发 + 字段解构', () => {
  const src = l22Src(`fn main() -> i64 {
    let s: Status = native typescript {
        return $host.make("Status::Pair", { a: 10, b: 32 });
    };
    match s {
        Status::Pair { a, b } => { println!("make::pair={}+{}", a, b); return a + b; },
        Status::Warn { code } => { return code as i64; },
        Status::Ok => { return 0; },
        Status::Boxed(x, y) => { return x * 10 + y; },
    }
}`);
  fs.writeFileSync(path.join(TMP, 'l22b.hsl'), src);
  const r = run(['run', path.join(TMP, 'l22b.hsl'), '--quiet']);
  assertEq(r.code, 0, `运行应成功：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('make::pair=10+32'), `match 派发与字段解构：${r.stdout}`);
});
test('运行期', '#L-22 $host.make 元组变体：数组 payload 按位（Boxed(8,9) → 89）', () => {
  const src = l22Src(`fn main() -> i64 {
    let c: Status = native typescript {
        return $host.make("Status::Boxed", [8, 9]);
    };
    match c {
        Status::Boxed(a, b) => { println!("make::boxed={}{}", a, b); return a * 10 + b; },
        Status::Pair { a, b } => { return a + b; },
        Status::Warn { code } => { return code as i64; },
        Status::Ok => { return 0; },
    }
}`);
  fs.writeFileSync(path.join(TMP, 'l22c.hsl'), src);
  const r = run(['run', path.join(TMP, 'l22c.hsl'), '--quiet']);
  assertEq(r.code, 0, `运行应成功：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('make::boxed=89'), `元组 payload 按位绑定：${r.stdout}`);
});
test('运行期', '#L-22 $host.make 单元变体：无 payload（Status::Ok）', () => {
  const src = l22Src(`fn main() -> i64 {
    let s: Status = native typescript {
        return $host.make("Status::Ok");
    };
    match s {
        Status::Ok => { println!("make::unit"); return 1; },
        Status::Warn { code } => { return code as i64; },
        Status::Pair { a, b } => { return a + b; },
        Status::Boxed(x, y) => { return x * 10 + y; },
    }
}`);
  fs.writeFileSync(path.join(TMP, 'l22d.hsl'), src);
  const r = run(['run', path.join(TMP, 'l22d.hsl'), '--quiet']);
  assertEq(r.code, 0, `运行应成功：${r.stdout}${r.stderr}`);
  assert(r.stdout.includes('make::unit'), `单元变体构造：${r.stdout}`);
});
test('运行期', '#L-22 $host.make 错误路径：缺字段/未知类型（可观测不静默）', () => {
  const bad1 = l22Src(`fn main() -> i64 {
    let v: Status = native typescript { return $host.make("Status::Pair", { a: 1 }); };
    return 0;
}`);
  fs.writeFileSync(path.join(TMP, 'l22e1.hsl'), bad1);
  const r1 = run(['run', path.join(TMP, 'l22e1.hsl'), '--quiet']);
  assert(
    r1.code !== 0 && (r1.stdout + r1.stderr).includes('缺少字段'),
    `缺字段应可观测报错：${(r1.stdout + r1.stderr).slice(0, 200)}`,
  );
  const bad2 = `fn main() -> i64 {
    let v = native typescript { return $host.make("Nope", {}); };
    return 0;
}`;
  fs.writeFileSync(path.join(TMP, 'l22e2.hsl'), bad2);
  const r2 = run(['run', path.join(TMP, 'l22e2.hsl'), '--quiet']);
  assert(
    r2.code !== 0 && (r2.stdout + r2.stderr).includes('未知结构体'),
    `未知类型应可观测报错：${(r2.stdout + r2.stderr).slice(0, 200)}`,
  );
});
test('检查规则', 'S-18 native 值模型断层：let 注解提及 struct + 无 $host.make → 警告', () => {
  const out = checkSrc(
    l22Src(`fn probe() -> i64 {
    let bad: Vec<Entity> = native typescript { return [{ kind: "PER", value: "x", confidence: 1.0 }]; };
    return bad.len();
}
fn main() -> i64 { return 0; }`),
  );
  assert(out.includes('S-18'), `foreign 值模型断层应触发 S-18：${out.slice(0, 300)}`);
});
test('检查规则', 'S-18 枚举族注解同样预警（ExtractEvent 通道）', () => {
  const out = checkSrc(
    l22Src(`enum ExtractEvent { Entities { entities: Vec<Entity> }, Malformed { note: String } }
fn probe() -> i64 {
    let ev: ExtractEvent = native typescript { return { }; };
    return 0;
}
fn main() -> i64 { return 0; }`),
  );
  assert(out.includes('S-18'), `枚举族注解应触发 S-18：${out.slice(0, 300)}`);
});
test('检查规则', 'S-18 零误报：$host.make 在体 → 静默', () => {
  const out = checkSrc(
    l22Src(`fn probe() -> i64 {
    let good: Vec<Entity> = native typescript { return [].map((e) => $host.make("Entity", e)); };
    return good.len();
}
fn main() -> i64 { return 0; }`),
  );
  assert(!out.includes('S-18'), `$host.make 通道使用时不应告警：${out.slice(0, 300)}`);
});
test('检查规则', 'S-18 零误报：String/数值注解不触发（Curator 拍平协议合法）', () => {
  const out = checkSrc(`fn probe() -> i64 {
    let parts: Vec<String> = native typescript { return ["flat", "protocol"]; };
    return parts.len();
}
fn main() -> i64 { return 0; }`);
  assert(!out.includes('S-18'), `拍平协议（Vec<String>）不应告警：${out.slice(0, 300)}`);
});

// ---------------------------------------------------------------------------
// v0.2.58 回归：位运算 BigInt 语义 + find 码点索引 + B-6 方法面上游化
// ---------------------------------------------------------------------------
test('运行期', '位运算 BigInt 语义（v0.2.58：1i64<<40 此前静默得 256）', () => {
  const r = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let a = 1i64 << 40;
    let ann: i64 = 7;
    let b = ann << 33;
    let c = 5i32 << 3;
    let d = 1099511627776i64 & 255i64;
    let e = 0i64 | 1099511627776i64;
    let f = 1099511627776i64 >> 20;
    let mut total = 0;
    if a == 1099511627776 { total = total + 1; }
    if b == 60129542144 { total = total + 10; }
    if c == 40 { total = total + 100; }
    if d == 0 { total = total + 1000; }
    if e == 1099511627776 { total = total + 10000; }
    if f == 1048576 { total = total + 100000; }
    println!("{}", total);
    0
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, `run 应通过：${r.stderr}`);
  // JS 32 位掩码语义下 a=256 / b=6 / d=255 / e=255 / f=0 —— 全部错位；
  // BigInt 语义后 1+10+100+1000+10000+100000 = 111111
  assert(r.stdout.includes('111111'), `宽整型位运算应为 BigInt 语义（111111）：${r.stdout}`);
});

test('运行期', '位运算移位量越界可观测（不再静默掩码，v0.2.58）', () => {
  fs.writeFileSync(
    path.join(TMP, 'shiftov1.hsl'),
    `fn main() -> i64 {
    let a = 1i32 << 40;
    0
}`,
  );
  const r1 = run(['run', path.join(TMP, 'shiftov1.hsl'), '--quiet']);
  assert(
    r1.code !== 0 && (r1.stdout + r1.stderr).includes('移位量越界'),
    `32 位类型移位 ≥32 应报错：${(r1.stdout + r1.stderr).slice(0, 200)}`,
  );
  fs.writeFileSync(
    path.join(TMP, 'shiftov2.hsl'),
    `fn main() -> i64 {
    let a = 1i64 << 200;
    0
}`,
  );
  const r2 = run(['run', path.join(TMP, 'shiftov2.hsl'), '--quiet']);
  assert(
    r2.code !== 0 && (r2.stdout + r2.stderr).includes('移位量越界'),
    `宽整型移位 ≥128 应报错：${(r2.stdout + r2.stderr).slice(0, 200)}`,
  );
});

test('回归', 'String::find 码点索引统一（v0.2.58：与 len/char_at/take 同口径）', () => {
  const r = run([
    'run',
    writeTmp(`fn main() -> i64 {
    let s = "é😊x";
    let mut total = 0;
    let i = s.find("x").unwrap_or(-1);
    if i == 2 { total = total + 1; }
    if s.char_at(i) == "x" { total = total + 10; }
    if s.len() == 3 { total = total + 100; }
    let z = s.find("z").unwrap_or(-1);
    if z == -1 { total = total + 1000; }
    let multi = s.find("😊").unwrap_or(-1);
    if multi == 1 { total = total + 10000; }
    println!("{}", total);
    0
}`),
    '--quiet',
  ]);
  assertEq(r.code, 0, `run 应通过：${r.stderr}`);
  // 此前 find 返回 UTF-16 码元索引（x 在 3、😊 在 1）—— char_at(3) 越界得 ""
  // 1+10+100+1000+10000 = 11111（码点空间：x@2、z 不存在、😊@1）
  assert(r.stdout.includes('11111'), `find 应为码点索引（11111）：${r.stdout}`);
});

test(
  '回归',
  'B-6 方法面上游化：split_once / rsplit_once / truncate（自 ORG vendored 0.2.58）',
  () => {
    const r = run([
      'run',
      writeTmp(`fn main() -> i64 {
    let mut total = 0;
    match "k: v".split_once(":") {
        Option::Some(kv) => { if kv[0] == "k" { total = total + 1; } },
        Option::None => {},
    }
    match "a=b=c".rsplit_once("=") {
        Option::Some(kv) => { if kv[0] == "a=b" { total = total + 10; } },
        Option::None => {},
    }
    let mut s = "hello".to_string();
    s.truncate(3);
    if s == "hel" { total = total + 100; }
    println!("{}", total);
    0
}`),
      '--quiet',
    ]);
    assertEq(r.code, 0, `run 应通过：${r.stderr}`);
    assert(r.stdout.includes('111'), `B-6 方法面（split_once/rsplit_once/truncate）：${r.stdout}`);
  },
);

// ---------------------------------------------------------------------------
// v0.2.62 实测驱动修复批次（每修一 bug 锁一用例）
//   R1: G-8 expr 守卫结构指纹（span 对象索引 bug → 不同守卫被误杀 / 复制粘贴漏检）
//   R2: 下标切片语法 v[i..j]（值语境 range 吸收 → slice 分支死代码 + NaN 越界绕过）
//   R3: 复合赋值除零 / bigint 分支（x %= 0 静默 NaN、x *= 大整数误报类型）
//   R4: fn/graph body 内 block 资源块（ITEM_KWS 缺 'block'，atIdent 死代码）
//   R5: \x 转义十六进制校验（parseInt NaN → NUL 字符静默入值）
// ---------------------------------------------------------------------------
test('v0.2.62 回归', 'G-8：同端点两条不同 expr 守卫 = 合法并行边（不误报）', () => {
  const src = path.join(TMP, 'g8-multi-guard.hsl');
  fs.writeFileSync(
    src,
    [
      // v0.2.63：参数改 `mut x` —— body 内 `x = x - 1` 需要可变绑定（S-4 修复后
      // 非 mut 参数赋值会正确报错；此 fixture 此前依赖参数恒可变的漏报才通过，
      // dhv(Rust) 端同源码本就报 S-S4）。
      'graph G(mut x: i32) -> i32 {',
      '    node a: i32 = 0;',
      '    node b: i32 = 1;',
      '    edge a -> b on x > 1;',
      '    edge a -> b on x < 0;',
      '    loop { match x { 0 => break, _ => { x = x - 1; } } }',
      // v0.2.73：尾表达式改 `0` —— graph 声明 `-> i32`，尾写 `Ok(0)` 是注解与值形不符
      // （S-21 静态闸门此前不存在；rustc 后端编译期本就拒绝）。
      '    0',
      '}',
      'fn main() -> i32 { 0 }',
      '',
    ].join('\n'),
  );
  const r = run(['check', src]);
  assertEq(
    r.code,
    0,
    `两条不同 expr 守卫应通过（修复前 span 指纹恒 undefined → G-8 误杀）:\n${r.stdout}`,
  );
});

test('v0.2.62 回归', 'G-8：同端点同结构 expr 守卫复制粘贴 = 重复声明（仍拦截）', () => {
  const src = path.join(TMP, 'g8-dup-guard.hsl');
  fs.writeFileSync(
    src,
    [
      // v0.2.63：同上，`mut x`（S-4 修复后非 mut 参数赋值正确报错）
      'graph G(mut x: i32) -> i32 {',
      '    node a: i32 = 0;',
      '    node b: i32 = 1;',
      '    edge a -> b on x > 1;',
      '    edge a -> b on x > 1;',
      '    loop { match x { 0 => break, _ => { x = x - 1; } } }',
      '    0', // v0.2.73：声明 `-> i32`，尾不再写 `Ok(0)`（否则额外触发 S-21，污染本用例的 G-8 断言面）
      '}',
      'fn main() -> i32 { 0 }',
      '',
    ].join('\n'),
  );
  const r = run(['check', src]);
  assert(r.code !== 0, '复制粘贴同一条 expr 守卫应报 G-8（结构指纹相同）');
  assert(r.stdout.includes('G-8'), `应报 G-8：${r.stdout}`);
});

test('v0.2.62 回归', '切片语法四形态（v[i..j] / v[i..] / v[..j] / v[i..=j]）', () => {
  const src = path.join(TMP, 'slice-forms.hsl');
  fs.writeFileSync(
    src,
    [
      'fn main() -> Result<(), String> {',
      '    let v: Vec<i32> = vec![1, 2, 3, 4, 5];',
      '    let a = v[1..3];',
      '    let b = v[2..];',
      '    let c = v[..2];',
      '    let d = v[1..=3];',
      '    if a.len() != 2 { return Err(String::from("a.len")); }',
      '    if a[0] != 2 { return Err(String::from("a[0]")); }',
      '    if b.len() != 3 || b[2] != 5 { return Err(String::from("b")); }',
      '    if c.len() != 2 || c[1] != 2 { return Err(String::from("c")); }',
      '    if d.len() != 3 || d[2] != 4 { return Err(String::from("d")); }',
      '    Ok(())',
      '}',
      '',
    ].join('\n'),
  );
  const cr = run(['check', src]);
  assertEq(cr.code, 0, `check 应通过：${cr.stdout}`);
  const r = run(['run', src, '--quiet']);
  assertEq(
    r.code,
    0,
    `run 应通过（修复前 v[1..3] 解析成 v[range] → NaN 绕过越界检查 → undefined）:\n${r.stdout}\n${r.stderr}`,
  );
});

test('v0.2.62 回归', 'x %= 0 抛干净错误（不再静默 NaN）+ bigint 复合赋值', () => {
  const bad = path.join(TMP, 'rem-zero.hsl');
  fs.writeFileSync(
    bad,
    [
      'fn main() -> Result<(), String> {',
      '    let mut x: i32 = 5;',
      '    x %= 0;',
      '    println!("{}", x);',
      '    Ok(())',
      '}',
      '',
    ].join('\n'),
  );
  const r = run(['run', bad, '--quiet']);
  assert(r.code !== 0, 'x %= 0 应运行期报错（修复前 number 路径静默 NaN）');
  assert(
    (r.stdout + r.stderr).includes('除以零'),
    `错误应可诊断（除以零（模运算））:${r.stdout}${r.stderr}`,
  );
  const big = path.join(TMP, 'mul-big.hsl');
  fs.writeFileSync(
    big,
    [
      'fn main() -> Result<(), String> {',
      '    let mut b: i64 = 2;',
      '    b *= 1000000000000;',
      '    if b != 2000000000000 { return Err(String::from("mul")); }',
      '    Ok(())',
      '}',
      '',
    ].join('\n'),
  );
  const r2 = run(['run', big, '--quiet']);
  assertEq(r2.code, 0, `x *= 大整数应走 bigint 分支（修复前误报「int 与 float」）：${r2.stderr}`);
});

test('v0.2.62 回归', 'fn body 内 block 资源块（ITEM_KWS 补 block）', () => {
  const src = path.join(TMP, 'block-in-body.hsl');
  fs.writeFileSync(
    src,
    [
      'fn main() -> Result<(), String> {',
      '    block banner { title: String = String::from("hi"); }',
      '    println!("ok");',
      '    Ok(())',
      '}',
      '',
    ].join('\n'),
  );
  const r = run(['check', src]);
  assertEq(
    r.code,
    0,
    `fn body 内 block 应与 static 同权（修复前报「无法解析的表达式起点 "block" (kw)」）：${r.stdout}`,
  );
});

test('v0.2.62 回归', 'x 转义非十六进制 = lex 错误（不再 NUL 静默入值）', () => {
  const src = path.join(TMP, 'hex-escape.hsl');
  fs.writeFileSync(
    src,
    [
      'fn main() -> Result<(), String> {',
      '    let s = "\\xZi";',
      '    println!("{}", s.len());',
      '    Ok(())',
      '}',
      '',
    ].join('\n'),
  );
  const r = run(['run', src, '--quiet']);
  assert(r.code !== 0, '\\xZi 应报错（修复前 parseInt NaN → NUL 字符静默入值 len=1）');
  assert((r.stdout + r.stderr).includes('十六进制'), `错误应可诊断：${r.stdout}${r.stderr}`);
});

// ---------------------------------------------------------------------------
// v0.2.63 回归 —— S-4 参数可变性双端一致（dhv-ts 漏报 → 对齐 dhv(Rust)）
// ---------------------------------------------------------------------------
// 根因：declareParam 恒 mut:true，无视声明处 mut —— 非 mut 参数被赋值时
// dhv-ts 放行（exit 0）、dhv(Rust) 报 S-S4（exit 1），双端分歧；conformance
// 语料无此维度用例，故一直未暴露。修复后：参数默认不可变，显式 `mut` 才可变。

test('v0.2.63 回归', 'S-4：graph 非 mut 参数被赋值 = 报错（对齐 dhv Rust）', () => {
  const src = path.join(TMP, 's4-graph-imm-param.hsl');
  fs.writeFileSync(
    src,
    [
      'graph G(x: i32) -> i32 {',
      '    x = 5;',
      '    loop { match x { 0 => break, _ => {} } }',
      '    0', // v0.2.73：同上，尾不再写 `Ok(0)`（本用例只断言 S-4）
      '}',
      'fn main() -> i32 { 0 }',
      '',
    ].join('\n'),
  );
  const r = run(['check', src]);
  assert(r.code !== 0, 'graph 非 mut 参数被赋值应报错（修复前 dhv-ts 放行，dhv(Rust) 拦截）');
  assert(r.stdout.includes('S-4'), `应报 S-4：${r.stdout}`);
});

test('v0.2.63 回归', 'S-4：graph mut 参数被赋值 = 合法（显式 mut 才可变）', () => {
  const src = path.join(TMP, 's4-graph-mut-param.hsl');
  fs.writeFileSync(
    src,
    [
      'graph G(mut x: i32) -> i32 {',
      '    x = 5;',
      '    loop { match x { 0 => break, _ => {} } }',
      // v0.2.73：尾表达式改 `0`（声明 `-> i32`，尾写 `Ok(0)` 触 S-21）。
      '    0',
      '}',
      'fn main() -> i32 { 0 }',
      '',
    ].join('\n'),
  );
  const r = run(['check', src]);
  assertEq(r.code, 0, `graph mut 参数赋值应通过：${r.stdout}`);
});

test('v0.2.63 回归', 'S-4：fn 非 mut 参数被赋值 = 报错', () => {
  const src = path.join(TMP, 's4-fn-imm-param.hsl');
  fs.writeFileSync(
    src,
    ['fn f(x: i32) -> i32 { x = 3; x }', 'fn main() -> i32 { 0 }', ''].join('\n'),
  );
  const r = run(['check', src]);
  assert(r.code !== 0, 'fn 非 mut 参数被赋值应报错（修复前 dhv-ts 恒视为可变）');
  assert(r.stdout.includes('S-4'), `应报 S-4：${r.stdout}`);
});

test('v0.2.63 回归', 'S-4：fn mut 参数被赋值 = 合法', () => {
  const src = path.join(TMP, 's4-fn-mut-param.hsl');
  fs.writeFileSync(
    src,
    ['fn f(mut x: i32) -> i32 { x = 3; x }', 'fn main() -> i32 { 0 }', ''].join('\n'),
  );
  const r = run(['check', src]);
  assertEq(r.code, 0, `fn mut 参数赋值应通过：${r.stdout}`);
});

// ---------------------------------------------------------------------------
// v0.2.64 回归 —— python 产物 ruff 门禁（生成器卫生锁定）
// ---------------------------------------------------------------------------
// ruff 缺席时跳过 ruff 断言（本地裸跑不炸），CI 的 ruff-gate job 已装
// ruff 0.16 —— 结构性断言（+== 回归 / 按需导入 / 桩类 / ENOENT）无条件跑。
/** 定位 ruff：PATH > ~/.local/bin；缺席返回 null（跳过而非假红）。 */
function findRuff(): string | null {
  // win32 上可执行文件是 ruff.exe（uv tool install ruff 的落点）—— 只查不带扩展名的
  // ruff 在 Windows 上永远落空，带 ruff 的机器也被当成缺席。
  const names = process.platform === 'win32' ? ['ruff.exe', 'ruff'] : ['ruff'];
  for (const c of process.env.PATH?.split(path.delimiter) ?? []) {
    for (const name of names) {
      const p = path.join(c, name);
      if (fs.existsSync(p)) return p;
    }
  }
  for (const name of names) {
    const fallback = path.join(os.homedir(), '.local', 'bin', name);
    if (fs.existsSync(fallback)) return fallback;
  }
  return null;
}
function runRuffOn(dir: string): { ok: boolean; skipped: boolean; out: string } {
  const ruff = findRuff();
  if (!ruff) {
    // 用例标题写着「ruff 全绿」—— ruff 缺席时必须如实说明该断言未执行
    console.log(
      '  ⊘ 跳过：ruff 未安装，本用例的 ruff 断言未执行（结构性断言照常；CI 的 ruff-gate job 带 ruff 跑）',
    );
    return { ok: true, skipped: true, out: '(ruff 未安装 —— 跳过，CI 侧已装)' };
  }
  // 显式规则集（ruff 各版本默认集不同：0.17 起默认扩张到 FURB/BLE/RUF/TRY —— 钉住才可复现）
  const r = Bun.spawnSync(
    [ruff, 'check', '--select', 'E4,E7,E9,F,I001,PLR0124', '--output-format', 'concise', dir],
    { stdout: 'pipe', stderr: 'pipe' },
  );
  return {
    ok: r.exitCode === 0,
    skipped: false,
    out: (r.stdout.toString() + r.stderr.toString()).trim(),
  };
}
/** emit 一个语料到临时目录（返回目录；失败抛错）。 */
function emitCorpus(hsl: string, tag: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `hsl-ruff-${tag}-`));
  const r = run(['emit', hsl, '--out', dir]);
  if (r.code !== 0) throw new Error(`emit 失败：${hsl}\n${r.stdout.slice(0, 300)}`);
  return dir;
}
function collectPy(dir: string): string[] {
  const out: string[] = [];
  const walk = (d: string): void => {
    for (const e of fs.readdirSync(d, { withFileTypes: true })) {
      const p = path.join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith('.py')) out.push(p);
    }
  };
  walk(dir);
  return out;
}

test('v0.2.64 回归', 'kernel-tour emit（13 个 .py）+ ruff 全绿 —— 全特性语料', () => {
  const dir = emitCorpus('dhv-ts/examples/kernel-tour.hsl', 'kern');
  const pyFiles = collectPy(dir);
  assert(pyFiles.length >= 11, `kernel-tour 应产出 ≥11 个 .py（实际 ${pyFiles.length}）`);
  const r = runRuffOn(dir);
  assert(r.ok, `kernel-tour ruff 失败：\n${r.out}`);
});

test('v0.2.64 回归', '复合赋值算符不翻倍（+== 回归锁定）', () => {
  const dir = emitCorpus('dhv-ts/examples/kernel-tour.hsl', 'compound');
  const text = collectPy(dir)
    .map((f) => fs.readFileSync(f, 'utf-8'))
    .join('');
  assert(!text.includes('+=='), '生成文本出现 +==（复合赋值算符翻倍回归）');
  assert(text.includes('+= 1'), '应有合法的复合赋值形态（+= 1）');
});

test(
  'v0.2.64 回归',
  '按需导入：无 dataclass 的文件头部不出现 dataclasses 导入（F401 清零）',
  () => {
    const dir = emitCorpus('dhv-ts/examples/kernel-tour.hsl', 'imports');
    const verdict = fs.readFileSync(path.join(dir, 'verdict_note.py'), 'utf-8');
    const importLines = verdict
      .split('\n')
      .filter((l) => l.startsWith('from ') || l.startsWith('import '));
    assert(
      !importLines.some((l) => l.includes('dataclasses')),
      'verdict_note 不该导入 dataclasses（按需导入回归）',
    );
    assert(
      !importLines.some((l) => l.startsWith('import math')),
      'verdict_note 不该导入 math（按需导入回归）',
    );
  },
);

test('v0.2.64 回归', '镜像注释不构成用量（F401 误判回归锁定）', () => {
  const dir = emitCorpus('dhv-ts/examples/kernel-tour.hsl', 'mirror');
  // @dhv:hsl-mirror 注释行里的名字不参与用量判定 —— 产物中导入的名字
  // 必须在代码行（非注释）出现，否则 finalizePython 应已将其剔除
  for (const f of collectPy(dir)) {
    const src = fs.readFileSync(f, 'utf-8');
    const imports = src.split('\n').filter((l) => l.startsWith('from ') || l.startsWith('import '));
    for (const line of imports) {
      const m = line.match(/^from\s+\S+\s+import\s+(.+)$/);
      if (!m) continue;
      for (const name of m[1]!
        .split(',')
        .map((s) =>
          s
            .trim()
            .split(/\s+as\s+/)[0]!
            .trim(),
        )
        .filter(Boolean)) {
        const codeNoComments = src
          .split('\n')
          .filter((l) => !l.trimStart().startsWith('#'))
          .join('\n');
        // 排除 __future__ 与本行自身
        if (line.includes('__future__')) continue;
        assert(
          new RegExp(`\\b${name.replace(/\$/g, '\\$')}\\b`).test(codeNoComments.replace(line, '')),
          `${path.basename(f)} 导入 ${name} 但代码行未用（注释剥离回归）`,
        );
      }
    }
  }
});

test('v0.2.64 回归', 'Result 模式桩类：first_ok 引用 Ok → 纯 class 桩注入（F821 清零）', () => {
  const dir = emitCorpus('dhv-ts/examples/kernel-tour.hsl', 'stubs');
  const text = fs.readFileSync(path.join(dir, 'first_ok.py'), 'utf-8');
  assert(text.includes('class Ok:'), 'first_ok 应注入 Ok 桩类');
  assert(text.includes('isinstance(r, Ok)'), 'first_ok 应用 isinstance(r, Ok)');
});

test('v0.2.64 回归', 'emit 零投射文件到不存在目录：manifest 兜底（ENOENT 回归）', () => {
  const target = path.join(TMP, 'fresh-sub', 'out');
  const r = run(['emit', 'dhv-ts/examples/smoke.hsl', '--out', target]);
  assertEq(r.code, 0, `零投射 emit 应成功（exit=${r.code}）\n${r.stdout.slice(0, 200)}`);
  assert(fs.existsSync(path.join(target, 'manifest.json')), 'manifest.json 兜底落盘缺失');
});

test('v0.2.64 回归', '真实 harness 语料（backends-demo/agent + dsh）ruff 全绿', () => {
  const a = emitCorpus('examples/backends-demo/agent.hsl', 'agent');
  const pyA = collectPy(a);
  assert(pyA.length >= 9, `agent 应产出 ≥9 个 .py（实际 ${pyA.length}）`);
  const ra = runRuffOn(a);
  assert(ra.ok, `agent ruff 失败：\n${ra.out}`);
  const d = emitCorpus('examples/dsh/dsh.hsl', 'dsh');
  const rd = runRuffOn(d);
  assert(rd.ok, `dsh ruff 失败：\n${rd.out}`);
});

test('v0.2.64 回归', 'DHV_LLM_DISABLE_SDK=1 零外联开关（LLM 车道可机械断言）', () => {
  const src = path.join(TMP, 'zero-outbound.hsl');
  fs.writeFileSync(src, ['fn main() -> i32 { 0 }', ''].join('\n'));
  // 开关本身不改 check 语义 —— 只验证环境变量被消费的导出路径存在
  const r = run(['check', src]);
  assertEq(r.code, 0, 'check 不受开关影响');
  // host.ts 源内含开关逻辑（结构断言；行为级由 ORG E2E 侧覆盖）
  const hostSrc = fs.readFileSync(path.join(ROOT, 'dhv-ts/src/host.ts'), 'utf-8');
  assert(hostSrc.includes('DHV_LLM_DISABLE_SDK'), 'host.ts 应消费 DHV_LLM_DISABLE_SDK');
});

// ---------------------------------------------------------------------------
// v0.2.67 回归（issue #13）：S-19 由 warning 升级为 error + 接收者类型可知面
// 扩到注解/字面量/构造器/链式返回类型 —— check/run 方法面对齐「check 过 = run 不炸」。
// 双端（dhv Rust / dhv-ts）行为由 conformance 的 S19_* fixtures 对拍锁定。
// ---------------------------------------------------------------------------
test('v0.2.67 回归', 'S-19 升级为 error：注解 String 调 as_bytes/substring（#13 原始复现）', () => {
  const out = checkSrc(`fn main() -> i64 {
    let s: String = "hello world";
    let b = s.as_bytes();
    let sub = s.substring(0, 5);
    println!("{} {}", b.len(), sub);
    0
}`);
  assert(out.includes('error[S-19]'), `应触发 error 级 S-19（原为 warning）：${out.slice(0, 200)}`);
  assert(
    out.includes('as_bytes') && out.includes('substring'),
    `应点名两个未知方法：${out.slice(0, 300)}`,
  );
  assert(
    out.includes('String 没有方法'),
    `错误信息应与运行期同源（run 报「String 没有方法」）：${out.slice(0, 300)}`,
  );
});

test('v0.2.67 回归', 'S-19 无注解推断：let s = "hello" + 字面量接收者 + 多字符 char 方法', () => {
  const out = checkSrc(`fn main() -> i64 {
    let s = "hello world";
    let sub = s.substring(0, 5);
    let b = "abc".as_bytes();
    let alpha = "abc".is_alphabetic();
    println!("{} {} {}", sub, b, alpha);
    0
}`);
  const hits = out.split('error[S-19]').length - 1;
  assert(
    hits === 3,
    `应触发 3 处 S-19（推断/字面量/char 越面），实际 ${hits}：${out.slice(0, 300)}`,
  );
  // 单字符字面量的 char 方法合法（运行期 char 回退面按 UTF-16 长度 ≤1 判定）
  const ok = checkSrc(`fn main() -> i64 { let a = "a".is_alphabetic(); println!("{}", a); 0 }`);
  assert(ok.includes('0 error'), `单字符 char 方法不应误报：${ok.slice(0, 200)}`);
});

test(
  'v0.2.67 回归',
  'S-19 链式追踪：cs.iter().take(n).cloned() 的 Vec 接收者（#13 附带发现）',
  () => {
    const out = checkSrc(`fn main() -> i64 {
    let out = "hello".chars().take(2).cloned().collect::<Vec<String>>();
    out.len()
}`);
    assert(
      out.includes('error[S-19]') && out.includes('cloned'),
      `链式 cloned 应触发 S-19：${out.slice(0, 300)}`,
    );
    // 正牌链（无 cloned）零误报 + collect turbofish 归一
    const ok = checkSrc(`fn main() -> i64 {
    let a = "hello".chars().take(2).collect::<String>();
    let b = "a,b".split(",").join("-");
    let c = "3".parse::<i64>().is_ok();
    println!("{} {} {}", a.len(), b, c);
    0
}`);
    assert(ok.includes('0 error'), `正牌链式族不应误报：${ok.slice(0, 300)}`);
  },
);

test('v0.2.67 回归', 'S-19 fn/闭包参数注解：fn f(s: String) { s.as_bytes() }', () => {
  const out = checkSrc(`fn probe(s: String) -> i64 { s.as_bytes().len() }
fn main() -> i64 { probe(String::from("x")) }`);
  assert(out.includes('error[S-19]'), `fn 参数注解接收者应触发 S-19：${out.slice(0, 200)}`);
  const out2 = checkSrc(`fn main() -> i64 {
    let f = |s: String| s.as_bytes().len();
    f(String::from("x"))
}`);
  assert(out2.includes('error[S-19]'), `闭包参数注解接收者应触发 S-19：${out2.slice(0, 200)}`);
});

test('v0.2.67 回归', 'S-19 impl 豁免（Option/Result 用户 impl 运行期真实可用）+ run 全通', () => {
  // 运行期 interp 按 __enum 标记经 impls 注册表派发 —— 实测 run 输出 42；
  // check 的豁免面必须与之同源（String/Vec/HashMap 是原始值，impl 永不派发）。
  const src = `impl Option {
    fn doubled(&self) -> i64 {
        match self { Some(x) => x * 2, None => 0 }
    }
}
fn main() -> i64 {
    let v: Option<i64> = Some(21);
    let d = v.doubled();
    println!("{}", d);
    0
}`;
  const p = path.join(TMP, 's19-impl-exempt.hsl');
  fs.writeFileSync(p, src);
  const c = run(['check', p]);
  assertEq(c.code, 0, `impl Option 方法应豁免 S-19：${c.stdout.slice(0, 300)}`);
  const r = run(['run', p, '--quiet']);
  assertEq(r.code, 0, `impl Option 方法运行期应真实可用：${(r.stdout + r.stderr).slice(0, 300)}`);
  assert(r.stdout.includes('42'), `run 应输出 42：${r.stdout.slice(0, 120)}`);
  // 对照组：impl String 的方法运行期永不派发（实测 run 崩）→ check 不豁免
  const bad = `impl String {
    fn shout(&self) -> i64 { 42 }
}
fn main() -> i64 {
    let s: String = "hi";
    println!("{}", s.shout());
    0
}`;
  const p2 = path.join(TMP, 's19-impl-string.hsl');
  fs.writeFileSync(p2, bad);
  const c2 = run(['check', p2]);
  assert(
    c2.code !== 0 && c2.stdout.includes('S-19'),
    `impl String 方法不应豁免（运行期必炸）：${c2.stdout.slice(0, 300)}`,
  );
});

test('v0.2.67 回归', 'S-19 重赋值更新推断事实（先 Vec 后 String 不误报）', () => {
  const out = checkSrc(`fn main() -> i64 {
    let mut parts = "a,b".split(",");
    parts = "c";
    let n = parts.len();
    println!("{}", n);
    0
}`);
  assert(
    out.includes('0 error'),
    `重赋值后推断事实应更新为 String（len 合法）：${out.slice(0, 200)}`,
  );
});

test('v0.2.67 回归', 'S-19 RET/方法面自洽：STD_METHOD_RET 每项都在运行期方法面内', () => {
  // 防 checker 的返回类型表与 builtins.ts 运行期表脱钩（表间漂移守卫）：
  // RET 表里登记的 (方法, 接收者类型) 必须真的存在于对应运行期方法面；
  // String 面含 char 回退（单字符接收者）—— CHAR_METHODS 一并校验。
  const tables: Record<string, Record<string, unknown>> = {
    String: { ...STRING_METHODS, ...CHAR_METHODS },
    Vec: VEC_METHODS as unknown as Record<string, unknown>,
    HashMap: MAP_METHODS as unknown as Record<string, unknown>,
    Option: OPTION_METHODS as unknown as Record<string, unknown>,
    Result: RESULT_METHODS as unknown as Record<string, unknown>,
  };
  let checked = 0;
  for (const [method, perTy] of Object.entries(STD_METHOD_RET)) {
    for (const [ty, ret] of Object.entries(perTy)) {
      if (ret === undefined) continue;
      const table = tables[ty]!;
      assert(
        method in table,
        `STD_METHOD_RET 登记 ${ty}.${method} 但运行期 ${ty} 方法面没有它（表间漂移）`,
      );
      checked++;
    }
  }
  assert(checked >= 40, `RET 表应覆盖 ≥40 个登记项（实际 ${checked}）—— 覆盖面缩水即回归`);
});

// ---------------------------------------------------------------------------
// v0.2.71 回归 —— issue #23：native typescript 空分组 "()"（check 期 N-6 拦截
// + new Function 构造移入 try + Ok/Err/Some/None 垫片注入）
// ---------------------------------------------------------------------------
test('v0.2.71 回归', '#23 N-6：IIFE `(() => {...})()` 不误报（org 语料实测教训）', () => {
  // org 仓 hsl/pool/tools.hsl 大量使用 IIFE 定式 `const root = (() => { ... })();`
  // —— 三段模式（开-开-闭）会误伤 IIFE 开头 `(()`；四段（开-开-闭-闭）只匹配
  // 真空分组。此用例锁定该边界（v0.2.71.1 修复：org check 闸门曾全红）。
  const out = checkSrc(`export fn main() -> String {
    native typescript {
        const root = (() => { const d = String(1 + 2); return "r" + d; })();
        const zero = (() => "z")();
        return root + zero;
    }
}`);
  assert(out.includes('0 error'), `IIFE 定式不应误报 N-6：${out.slice(0, 300)}`);
});
test('v0.2.71 回归', '#23 N-6：native typescript 体内 Ok(()) 空分组 check 期即拦', () => {
  const out = checkSrc(`export fn main() -> Result<(), String> {
    native typescript {
        return Ok(());
    }
    Ok(())
}`);
  assert(out.includes('N-6'), `Ok(()) 空分组应触发 N-6：${out.slice(0, 300)}`);
});
test('v0.2.71 回归', '#23 N-6：f(x, ()) 逗号后空分组拦截（箭头函数白名单放行）', () => {
  const bad = checkSrc(`export fn main() -> String {
    native typescript {
        const g = (x) => x + 1; // 箭头函数合法
        return g(());
    }
}`);
  assert(bad.includes('N-6'), `g(()) 应触发 N-6：${bad.slice(0, 300)}`);
  const ok = checkSrc(`export fn main() -> String {
    native typescript {
        const g = () => "arrow ok"; // () => 是箭头函数，白名单
        return g();
    }
}`);
  assert(ok.includes('0 error'), `箭头函数 () => 不应误报 N-6：${ok.slice(0, 300)}`);
});
test('v0.2.71 回归', '#23 N-6：字符串/注释内的 Ok(()) 不误报', () => {
  const out = checkSrc(`export fn main() -> String {
    native typescript {
        // return Ok(()) 注释里的写法不拦
        const s = "literal Ok(()) stays fine";
        return s;
    }
}`);
  assert(out.includes('0 error'), `字符串/注释内的 Ok(()) 不应误报：${out.slice(0, 300)}`);
});
test('v0.2.71 回归', '#23 N-6：python 体内 Ok(()) 合法（空元组）不拦截', () => {
  const out = checkSrc(`export fn main() -> i64 {
    native python {
        __hsl_result__ = len((Ok(()), 1)) - 1
    }
}`);
  assert(!out.includes('N-6'), `python 空元组不应触发 N-6：${out.slice(0, 300)}`);
});
test(
  'v0.2.71 回归',
  '#23 垫片：native typescript 内 Ok/Err/Some/None 直接可用并正确 Marshal',
  () => {
    const src = `export fn probe() -> Result<String, String> {
    native typescript {
        return Err("native-side failure injected");
    }
}
export fn main() -> Result<(), String> {
    let r = probe();
    match r {
        Ok(v) => { println!("got ok: {}", v); }
        Err(e) => { println!("got err: {}", e); }
    }
    Ok(())
}`;
    const p = path.join(TMP, 'i23-shim-err.hsl');
    fs.writeFileSync(p, src);
    const r = run(['run', p, '--quiet']);
    assertEq(r.code, 0, `垫片 Err 应正确 Marshal：${(r.stdout + r.stderr).slice(0, 300)}`);
    assert(
      r.stdout.includes('got err: native-side failure injected'),
      `Err 载荷应透传：${r.stdout.slice(0, 200)}`,
    );
  },
);
test('v0.2.71 回归', '#23 原始复现：双参数 native 函数 check/run 全通（垫片 + 修后写法）', () => {
  const src = `export fn dual_probe(a: String, b: String) -> String {
    native typescript {
        return "A=" + String(a) + " B=" + String(b);
    }
}
export fn main() -> Result<(), String> {
    let out = dual_probe(String::from("hello"), String::from("world"));
    native typescript {
        if (out !== "A=hello B=world") { return Err("dual probe mismatch: " + out); }
        return Ok(null);
    }
    Ok(())
}`;
  const p = path.join(TMP, 'i23-dual-probe.hsl');
  fs.writeFileSync(p, src);
  const c = run(['check', p]);
  assertEq(c.code, 0, `修正版复现应 check 全过：${(c.stdout + c.stderr).slice(0, 300)}`);
  const r = run(['run', p, '--quiet']);
  assertEq(r.code, 0, `修正版复现应 run 全通：${(r.stdout + r.stderr).slice(0, 300)}`);
});
test('v0.2.71 回归', '#23 运行期兜底：非法 JS 语法包成 HRuntimeError（含源码摘录提示）', () => {
  // check 关（--no-check 之类不存在，直接 run）→ run 期 new Function 构造
  // SyntaxError 应包成带「native typescript 块语法非法」前缀的 HRuntimeError，
  // 不再裸穿透 Unexpected token ')'。构造一个 check 拦不到但 run 会炸的体：
  // 字符串里放非法写法 check 不拦，但运行期 eval 合法（返回字符串）→ 用
  // 真正 run 期才炸的括号错位（check 的三类位置模式不覆盖的形态）。
  const src = `export fn main() -> String {
    native typescript {
        return (1 + ;
    }
}`;
  const p = path.join(TMP, 'i23-runtime-wrap.hsl');
  fs.writeFileSync(p, src);
  const r = run(['run', p, '--quiet']);
  assert(r.code !== 0, `非法 JS 应失败退出`);
  const out = r.stdout + r.stderr;
  assert(
    out.includes('native typescript 块语法非法') || out.includes('块执行失败'),
    `构造期语法错误应包 HRuntimeError 前缀（可诊断性），实际：${out.slice(0, 300)}`,
  );
});

// ---------------------------------------------------------------------------
// 8. 修复批次回归（shell 守卫 / 绑定标志按初始值推断 / 常量接线 / impl 投射）
// ---------------------------------------------------------------------------
test('修复批次', 'shell 守卫：控制符拒绝、fd 复制与引号内字面量放行', () => {
  // 白名单只放行「一条命令」：此前只看首词，`<允许词> a; <任意命令>` 照常执行
  for (const c of [
    'echo a; echo b',
    'echo a && echo b',
    'echo a | cat',
    'echo $(whoami)',
    'echo a\necho b',
    'echo a & echo b',
    'echo `id`',
  ]) {
    assert(findShellControlOperator(c) !== null, `应拒绝：${JSON.stringify(c)}`);
  }
  for (const c of [
    'echo a 2>&1',
    'echo "a;b"',
    "echo 'a;b'",
    'ls -la',
    'cat sub/a.txt',
    "grep 'x|y' f.txt",
    'echo a > out.txt',
  ]) {
    assertEq(findShellControlOperator(c), null, `应放行：${JSON.stringify(c)}`);
  }
});

test('修复批次', '无注解绑定的浮点/宽整型标志按初始值推断（解释器与产物一致）', () => {
  const p = path.join(TMP, 'bind-flags.hsl');
  fs.writeFileSync(
    p,
    `export fn main() -> i64 {
    let a = 7.0;
    let b = 2.0;
    let n = -7.0;
    let mut acc = 9.0;
    acc /= b;
    println!("vv={}", a / b);
    println!("un={}", n / b);
    println!("cmp={}", acc);
    println!("lit={}", 7 / 2);
    let i = 7;
    let j = 2;
    println!("iv={}", i / j);
    let w = 1i64;
    println!("wide={}", w << 40);
    0
}`,
    'utf-8',
  );
  const r = run(['run', p, '--quiet']);
  assertEq(r.code, 0, `应可运行：${(r.stdout + r.stderr).slice(0, 400)}`);
  // 仅「双整数值浮点变量相除」会踩到：此前 flag 只看类型注解 → vv=3；宽整型 → 移位越界
  for (const want of ['vv=3.5', 'un=-3.5', 'cmp=4.5', 'lit=3', 'iv=3', 'wide=1099511627776']) {
    assert(r.stdout.includes(want), `缺少 ${want}（实际：${r.stdout.slice(0, 400)}）`);
  }
});

test('修复批次', '跨文件常量引用（宏参数内裸名）接线 import', () => {
  const dir = path.join(TMP, 'const-wire');
  fs.mkdirSync(dir, { recursive: true });
  const src = path.join(dir, 'c.hsl');
  fs.writeFileSync(
    src,
    `const RATIO: i64 = 3;

export fn main() -> i64 {
    println!("ratio={}", RATIO * 2);
    0
}

project {
    RATIO -> "gen/python/ratio.py" : python,
    main  -> "gen/python/main.py"  : python,
}`,
    'utf-8',
  );
  const out = path.join(dir, 'out');
  const r = run(['emit', src, '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  const mainPy = fs.readFileSync(path.join(out, 'gen/python/main.py'), 'utf-8');
  // 此前宏参数内只认 `ident(` 调用形态，裸常量名漏收 → 生成物运行期 NameError
  assert(
    /^from ratio import RATIO$/m.test(mainPy),
    `main.py 应接线 RATIO 的 import：\n${mainPy.slice(0, 500)}`,
  );
});

test(
  '修复批次',
  'impl 方法随 struct 投射（python 并入类体 + 调用点直通；未投射后端如实提示）',
  () => {
    const dir = path.join(TMP, 'impl-proj');
    fs.mkdirSync(dir, { recursive: true });
    const src = path.join(dir, 'i.hsl');
    fs.writeFileSync(
      src,
      `struct Counter {
    n: i64,
}

impl Counter {
    fn new(start: i64) -> Counter {
        Counter { n: start }
    }

    fn get(self) -> i64 {
        self.n
    }
}

fn twice(c: Counter) -> i64 {
    c.get() * 2
}

export fn main() -> i64 {
    let c = Counter::new(5);
    println!("get={} twice={}", c.get(), twice(c.clone()));
    0
}

project {
    Counter -> "gen/python/counter.py" : python,
    Counter -> "gen/go/counter.go"     : go,
    twice   -> "gen/python/twice.py"   : python,
    main    -> "gen/python/main.py"    : python,
}`,
      'utf-8',
    );
    const out = path.join(dir, 'out');
    const r = run(['emit', src, '--out', out]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
    const cls = fs.readFileSync(path.join(out, 'gen/python/counter.py'), 'utf-8');
    assert(
      cls.includes('@staticmethod') && cls.includes('def new(start: int)'),
      `关联函数应并入类体为 staticmethod：\n${cls.slice(0, 700)}`,
    );
    assert(cls.includes('def get(self) -> int:'), `实例方法应并入类体：\n${cls.slice(0, 700)}`);
    const mainPy = fs.readFileSync(path.join(out, 'gen/python/main.py'), 'utf-8');
    assert(
      mainPy.includes('Counter.new(5)'),
      `T::new 应译为 T.new（不走位置构造）：\n${mainPy.slice(0, 600)}`,
    );
    assert(
      mainPy.includes('c.get()'),
      `用户方法调用应直通（不被内建 get 截胡成 _dhv_get）：\n${mainPy.slice(0, 600)}`,
    );
    const twicePy = fs.readFileSync(path.join(out, 'gen/python/twice.py'), 'utf-8');
    assert(twicePy.includes('c.get() * 2'), `跨函数调用也应直通：\n${twicePy.slice(0, 500)}`);
    assert(
      r.stdout.includes('impl Counter') && r.stdout.includes('未投射到 go'),
      `go 车道应如实提示未投射的 impl：${r.stdout}`,
    );
  },
);

test('修复批次', 'emit 校验标签如实分级（括号平衡 / 未校验 不冒充语法✓）', () => {
  const out = path.join(TMP, 'labels');
  const r = run(['emit', 'examples/backends-demo/agent.hsl', '--out', out]);
  assertEq(r.code, 0, `emit 应通过：${r.stdout}`);
  assert(r.stdout.includes('括号平衡✓（未做语法校验）'), '启发式校验应如实标注');
  assert(!r.stdout.includes('语法✓ heuristic'), '不应把内部工具名当语法结论展示');
});

// ---------------------------------------------------------------------------
// 9. 类型闸门回归（v0.2.73：S-21 注解符合性 / S-20 移植 / E-1 / E-3 / E-4 / E-5）
//    背景：38 个「明显写错」的探针里 36 个此前双端 check 静默放行（`let n: i64 = "text"`、
//    `Color::Purple`、`add(1)`、循环外 break、S-20 在 dhv(Rust) 整个缺失…）。
//    E-4 首次全仓扫描即在 nova 的 describe() 抓到 6 处 `format(...)` 误调用同名
//    2 参辅助函数的真 bug（多出实参被静默丢弃、rhs 拿到整数后运行期崩溃）。
// ---------------------------------------------------------------------------
test('类型闸门', 'S-21 注解与初始化器不符：str→i64 / int→f64 / 标量→容器', () => {
  const out = checkSrc(`fn main() -> Result<(), String> {
    let n: i64 = "text";
    let f: f64 = 5;
    let v: Vec<i64> = 3;
    println!("{} {} {}", n, f, v.len());
    Ok(())
}`);
  assert((out.match(/error\[S-21\]/g) ?? []).length === 3, `应报 3 条 S-21：${out.slice(0, 400)}`);
  assert(
    out.includes('绑定 "n"的类型注解为 i64') &&
      out.includes('"f"的类型注解为 f64') &&
      out.includes('"v"的类型注解为 Vec<i64>'),
    `诊断应点名绑定与注解：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'S-21 绑定中转与常量注解（let s = "abc"; let n: i64 = s）', () => {
  const out = checkSrc(
    `const LIMIT: i64 = "unlimited";\nfn main() -> Result<(), String> {\n    let s = "abc";\n    let n: i64 = s;\n    println!("{} {}", n, LIMIT);\n    Ok(())\n}`,
  );
  assert(
    (out.match(/error\[S-21\]/g) ?? []).length === 2,
    `中转与常量各报 1 条：${out.slice(0, 400)}`,
  );
});
test('类型闸门', 'S-21 函数返回值：return 语句与尾表达式两处', () => {
  const out = checkSrc(
    `fn count() -> i64 { return "many"; }\nfn label() -> String { 42 }\nfn main() -> Result<(), String> { println!("{} {}", count(), label()); Ok(()) }`,
  );
  assert(
    (out.match(/error\[S-21\]/g) ?? []).length === 2 &&
      out.includes('返回值的类型注解为 i64') &&
      out.includes('返回值的类型注解为 String'),
    `return 与尾表达式应各报 1 条：${out.slice(0, 400)}`,
  );
});
test('类型闸门', 'S-21 实参 / 结构体字段 / Ok·Err·Some 载荷', () => {
  const out =
    checkSrc(`struct Config { name: String, retries: i64 }\nfn greet(name: String) -> String { name }\nfn main() -> Result<(), String> {
    let c = Config { name: 7, retries: "many" };
    let r: Result<i64, String> = Ok("oops");
    let e: Result<i64, String> = Err(5);
    let o: Option<String> = Some(5);
    println!("{} {:?} {:?} {:?}", greet(42), r.is_ok(), e.is_err(), o.is_some());
    let _ = c.name;
    Ok(())
}`);
  assert(
    (out.match(/error\[S-21\]/g) ?? []).length === 6,
    `字段×2 + 实参×1 + 载荷×3 = 6 条：${out.slice(0, 600)}`,
  );
  assert(
    out.includes('"greet" 的实参 1（形参 "name"）') &&
      out.includes('的 Ok 载荷') &&
      out.includes('的 Err 载荷') &&
      out.includes('的 Some 载荷'),
    `诊断应标明位置种类：${out.slice(0, 900)}`,
  );
});
test('类型闸门', 'S-21 注解绑定重赋值违约报错；无注解绑定换类型不报', () => {
  const out = checkSrc(`fn main() -> Result<(), String> {
    let mut n: i64 = 1;
    n = "text";
    let mut free = 1;
    free = "any";
    println!("{} {}", n, free);
    Ok(())
}`);
  assert(
    (out.match(/error\[S-21\]/g) ?? []).length === 1 && out.includes('绑定 "n"'),
    `只有注解绑定的违约重赋值报：${out.slice(0, 400)}`,
  );
});
test('类型闸门', 'S-21 零误报：相容的常见形态全放行', () => {
  const out = checkSrc(`struct Point { x: i64, y: i64 }
enum Color { Red, Green, Blue }
const MAX: i64 = 5;
fn count(items: Vec<i64>) -> i64 { items.len() }
fn pick(c: Color) -> i64 { match c { Color::Red => 1, Color::Green => 2, Color::Blue => 3 } }
graph G(mut fuel: i64) -> Result<i64, String> {
    node budget: i64 = fuel;
    node out: i64 = budget;
    edge budget -> out;
    loop { match fuel { 0 => break, _ => fuel -= 1 } }
    Ok(fuel)
}
fn main() -> Result<(), String> {
    let n: i64 = 42;
    let neg: i64 = -n;
    let ratio: f64 = 3.14;
    let casted: f64 = n as f64 / 2.0;
    let flag: bool = n > 0;
    let text: String = String::from("hello");
    let ch: char = 'H';
    let one: char = "x";
    let v: Vec<i64> = vec![1, 2, 3];
    let names: Vec<String> = text.split(',').map(|s| s.to_string()).collect();
    let mut m: HashMap<String, i64> = HashMap::new();
    let some: Option<i64> = Some(n);
    let none: Option<i64> = None;
    let unit: Result<(), String> = Ok(());
    let pair: (i64, String) = (n, text.clone());
    let arr: [i64; 3] = [1, 2, 3];
    let pt: Point = Point { x: 1, y: 2 };
    let color: Color = Color::Green;
    let mut total: i64 = count(v.clone());
    total = total + neg;
    let closure = |a: i64| -> i64 { a * 2 };
    let doubled: i64 = closure(3);
    let budget: i64 = if flag { 10 } else { 20 };
    let rank: i64 = match color { Color::Red => 1, Color::Green => 2, Color::Blue => 3 };
    m.insert(String::from("k"), 1);
    let outcome = G::run(3)?;
    println!("{} {} {} {} {} {} {} {} {}", n, neg, ratio, casted, flag, text, ch, one);
    println!("{} {} {} {} {} {} {} {}", names.len(), m.len(), some.is_some(), none.is_none(), unit.is_ok(), pair.0, arr[0]);
    println!("{} {} {} {} {} {} {} {} {}", pt.x, color as i64, total, doubled, budget, rank, pick(Color::Blue), outcome);
    println!("{}", MAX);
    Ok(())
}`);
  assert(out.includes('0 error'), `相容形态不应报任何 error：${out.slice(0, 700)}`);
});
test('类型闸门', 'S-21 不可判值不判（无返回注解的调用 / collect / native / 泛型参数）', () => {
  const out =
    checkSrc(`fn dynamic() { 1 }\nfn generic<T>(v: T) -> T { v }\nfn main() -> Result<(), String> {
    let a: i64 = dynamic();
    let b: Vec<String> = "x".split(',').map(|s| s.to_string()).collect();
    let c: i64 = native typescript { return 1 + 1; };
    let d = generic(5);
    println!("{} {} {} {}", a, b.len(), c, d);
    Ok(())
}`);
  assert(!out.includes('S-21'), `静态不可判的值应保守放行：${out.slice(0, 500)}`);
});
test(
  '类型闸门',
  'S-21 零误报：用户类型上与 std 同名的方法（get / len / parse / first / next）不被内建表误判',
  () => {
    // v0.2.73 回归锁定：内建方法返回形表曾只按方法名判定 —— `P::new(5).get()`（用户
    // `fn get(self) -> i64`）被当成 `Vec::get` 报「值是 Option」。内建表只对接收者形可判
    // 且属于 std 族的调用生效（接收者不可判 / 用户 struct·enum → 不判）。
    const out = checkSrc(`struct P { x: i64 }
impl P {
    fn new(x: i64) -> Self { Self { x } }
    fn get(self) -> i64 { self.x }
    fn len(self) -> String { String::from("n") }
    fn parse(self) -> i64 { self.x + 1 }
}
enum E { A, B }
impl E {
    fn first(self) -> i64 { 1 }
    fn next(self) -> i64 { 2 }
}
fn make() -> P { P { x: 9 } }
fn main() -> Result<(), String> {
    let a: i64 = P::new(5).get();
    let s: String = P::new(1).len();
    let b: i64 = P::new(2).parse();
    let c: i64 = E::A.first();
    let d: i64 = E::B.next();
    let o = native typescript { return { len: 3 }; };
    let e: i64 = o.len();
    let f: i64 = make().get();
    println!("{} {} {} {} {} {} {}", a, s, b, c, d, e, f);
    Ok(())
}`);
    assert(
      out.includes('0 error'),
      `用户方法 / 不可判接收者不应套内建方法表：${out.slice(0, 700)}`,
    );
  },
);
test('类型闸门', 'node 入检查：注解与 init 不符报 S-21；非 mut 节点被赋值报 S-4', () => {
  const out = checkSrc(
    `graph G { node x: i64 = "s"; node y: i64 = 0; edge x -> y; loop { y = 1; match y { 0 => break, _ => break } } }\nfn main() {}`,
  );
  assert(
    out.includes('S-21') && out.includes('节点 "x"'),
    `node init 应参与 S-21：${out.slice(0, 400)}`,
  );
  assert(
    out.includes('S-4'),
    `非 mut 节点被赋值应报 S-4（与 dhv(Rust) 一致）：${out.slice(0, 400)}`,
  );
});
test('类型闸门', 'E-3 未知枚举变体（表达式位 + 模式位）', () => {
  const out = checkSrc(`enum Color { Red, Green }\nfn main() -> Result<(), String> {
    let c = Color::Purple;
    match c { Color::Red => println!("r"), Color::Green => println!("g"), Color::Blue => println!("b") }
    println!("{}", c as i64);
    Ok(())
}`);
  assert(
    (out.match(/error\[E-3\]/g) ?? []).length === 2 && out.includes('已有变体：Red、Green'),
    `表达式位与模式位各报 1 条 E-3：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'E-3 未知字段访问 + 枚举类型名作值', () => {
  const out =
    checkSrc(`struct Point { x: i64, y: i64 }\nenum Color { Red }\nfn main() -> Result<(), String> {
    let p = Point { x: 1, y: 2 };
    let q: Point = p.clone();
    let c = Color;
    let _ = c;
    println!("{} {}", p.z, q.w);
    Ok(())
}`);
  assert(
    (out.match(/error\[E-3\]/g) ?? []).length === 3,
    `p.z / q.w / 裸 Color 共 3 条：${out.slice(0, 500)}`,
  );
  assert(
    out.includes('结构体 Point 没有字段 "z"') && out.includes('是枚举类型名'),
    `诊断文案：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'E-3 合法引用不误报（impl 关联函数 / or 模式 / 变体路径）', () => {
  const out =
    checkSrc(`enum Color { Red, Green, Blue }\nimpl Color { fn is_warm(self) -> bool { match self { Color::Red => true, _ => false } } }\nfn main() -> Result<(), String> {
    let c = Color::Green;
    match c { Color::Red => println!("r"), Color::Green | Color::Blue => println!("cool") }
    println!("{} {}", c as i64, c.is_warm());
    Ok(())
}`);
  assert(!out.includes('E-3'), `合法枚举引用不应报 E-3：${out.slice(0, 400)}`);
});
test('类型闸门', 'E-4 函数实参个数（缺 / 多）', () => {
  const out = checkSrc(
    `fn add(a: i64, b: i64) -> i64 { a + b }\nfn main() -> Result<(), String> { let x = add(1); let y = add(1, 2, 3); println!("{} {}", x, y); Ok(()) }`,
  );
  assert(
    (out.match(/error\[E-4\]/g) ?? []).length === 2,
    `缺参与多参各报 1 条：${out.slice(0, 400)}`,
  );
  assert(
    out.includes('函数 "add" 需要 2 个实参，这里给了 1') && out.includes('这里给了 3'),
    `诊断文案：${out.slice(0, 400)}`,
  );
});
test('类型闸门', 'E-4 元组变体构造 / 模式元数与元组模式元数（.. 豁免）', () => {
  const out =
    checkSrc(`enum Shape { Rect(f64, f64), Unit }\nfn triple() -> (i64, i64, i64) { (1, 2, 3) }\nfn main() -> Result<(), String> {
    let s = Shape::Rect(1.0, 2.0, 3.0);
    let u = Shape::Unit(4.0);
    match s { Shape::Rect(a, b, c) => println!("{} {} {}", a, b, c), Shape::Unit => println!("unit") }
    let (d, e) = triple();
    let (f, ..) = triple();
    let _ = u;
    println!("{} {} {}", d, e, f);
    Ok(())
}`);
  assert(
    (out.match(/error\[E-4\]/g) ?? []).length === 4,
    `构造多参 / 单元变体给参 / 模式多元素 / 元组模式少元素 = 4 条（带 .. 的豁免）：${out.slice(0, 600)}`,
  );
  assert(
    out.includes('是 2 元元组变体，这里给了 3 个实参') &&
      out.includes('模式有 3 个元素') &&
      out.includes('元组模式有 2 个元素，但右侧是 3 元元组'),
    `诊断文案：${out.slice(0, 700)}`,
  );
});
test('类型闸门', 'E-4 / E-2 合法调用不误报（元组结构体构造 / 同名局部闭包 / 导入函数）', () => {
  const dir = path.join(TMP, 'arity-legal');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'lib.hsl'),
    `export struct Pair(i64, i64);\nexport fn add(a: i64, b: i64) -> i64 { a + b }\n`,
    'utf-8',
  );
  const p = path.join(dir, 'root.hsl');
  fs.writeFileSync(
    p,
    `import { Pair, add } from "./lib.hsl";\nfn main() -> Result<(), String> {\n    let pr = Pair(1, 2);\n    let sum = add(1, 2);\n    let add = |v: i64| v + 100;\n    println!("{} {} {}", pr.0 + pr.1, sum, add(4));\n    Ok(())\n}\n`,
    'utf-8',
  );
  const r = run(['check', p]);
  const out = r.stdout + r.stderr;
  assert(
    !out.includes('E-4') && !out.includes('E-2'),
    `合法调用不应报 E-4/E-2（Pair(1, 2) 曾被 E-2 误报）：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'E-1 定义内重名：结构体字段 / 枚举变体', () => {
  const out = checkSrc(
    `struct Point { x: i64, x: i64 }\nenum Color { Red, Green, Red }\nfn main() -> Result<(), String> { let p = Point { x: 1 }; let c = Color::Green; println!("{} {}", p.x, c as i64); Ok(()) }`,
  );
  assert(
    (out.match(/error\[E-1\]/g) ?? []).length === 2 &&
      out.includes('结构体 Point 的字段 "x" 重复') &&
      out.includes('枚举 Color 的变体 "Red" 重复'),
    `字段与变体重名各报 1 条：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'E-5 循环外 break / continue、闭包内 break、未知标签', () => {
  const out =
    checkSrc(`fn a() -> Result<(), String> { break; continue; Ok(()) }\nfn b() -> Result<(), String> {
    let mut hits = 0;
    loop {
        let probe = |n: i64| { if n > 3 { break; } n };
        hits = probe(5);
        break;
    }
    println!("{}", hits);
    Ok(())
}\nfn c() -> Result<(), String> { loop { break 'missing; } Ok(()) }`);
  assert(
    (out.match(/error\[E-5\]/g) ?? []).length === 4,
    `循环外×2 + 闭包内×1 + 未知标签×1 = 4 条：${out.slice(0, 600)}`,
  );
});
test('类型闸门', 'E-5 零误报：三种循环 / 嵌套 / match 臂 / 标签跳转', () => {
  const out = checkSrc(`fn main() -> Result<(), String> {
    let mut total = 0;
    'outer: loop {
        let mut k = 0;
        while k < 5 {
            k += 1;
            if k == 2 { continue; }
            if k == 4 { break 'outer; }
            for i in 0..k { total += i; if i == 3 { break; } }
        }
        break;
    }
    loop { match total { 0 => break, _ => { total -= 1; continue } } }
    println!("{}", total);
    Ok(())
}`);
  assert(
    !out.includes('E-5') && out.includes('0 error'),
    `合法 break/continue 不应报：${out.slice(0, 500)}`,
  );
});
test('类型闸门', 'S-20 结构体模式的未知字段（模式位；省略字段仍合法）', () => {
  const out = checkSrc(`struct Point { x: i64, y: i64 }\nfn main() -> Result<(), String> {
    let p = Point { x: 1, y: 2 };
    match p { Point { x, z } => println!("{}", x) }
    let Point { x: a, .. } = p;
    println!("{}", a);
    Ok(())
}`);
  assert(
    (out.match(/error\[S-20\]/g) ?? []).length === 1 && out.includes('结构体 Point 没有字段 "z"'),
    `只有未知字段报 1 条（部分匹配合法）：${out.slice(0, 400)}`,
  );
});
// 转义与借用：format! 模板 / 普通字面量落盘前必须按目标语言转义（解码后的值直接拼进
// 双引号会得到跨行字面量或非法转义序列）；借用标记在值语义语言里必须丢掉（python 的
// `a + (&name)` 是 SyntaxError）。两处都是「矩阵语法校验绿灯但语义/语法错」的缺口。
test('转义与借用', 'format! / 字面量转义（双引擎）+ 借用标记（ts 车道）—— 生成物可运行', () => {
  const src = path.join(TMP, 'escape-probe.hsl');
  fs.writeFileSync(
    src,
    `fn probe(name: String) -> String {
    let a = String::from("C:\\\\tmp \\"q\\" \\n 's'");
    let b = format!("path C:\\\\tmp {} 100% {{ok}} \\"q\\" \\n 's'", name);
    let c = format!("\\n== header ==\\n");
    let d = format!(r"C:\\raw\\path {}", name);
    let f = a + &name;
    a + &b + &c + &d + &f
}

export fn main() {
    println!("{}", probe(String::from("x")));
}

project {
    probe -> "gen/python/probe.py" : python,
    probe -> "gen/java/Probe.java" : java,
    probe -> "gen/csharp/Probe.cs" : csharp,
    probe -> "gen/typescript/probe.ts" : typescript,
}
`,
    'utf-8',
  );
  const NL = '\n';
  const head = 'C:\\tmp "q" ' + NL + " 's'";
  const templ = 'path C:\\tmp x 100% {ok} "q" ' + NL + " 's'";
  const expect = head + templ + NL + '== header ==' + NL + 'C:\\raw\\path x' + head + 'x';
  /** 跑生成的 python 的 probe('x')，返回其原样输出（Windows 的 stdout 会把 \n 翻成 \r\n，归一） */
  const runPy = (dir: string): string => {
    const py = collectPy(dir)[0];
    assert(py, `emit 未产出 .py：${dir}`);
    const out = execFileSync(
      pyExe(),
      [
        '-c',
        `import sys; sys.path.insert(0, r'${fwd(path.dirname(py!))}'); import probe; print(probe.probe('x'), end='')`,
      ],
      { encoding: 'utf-8', timeout: 60_000, env: { ...process.env, PYTHONUTF8: '1' } },
    ) as string;
    return out.replace(/\r\n/g, '\n');
  };
  // ts 车道
  const tsDir = path.join(TMP, 'escape-ts');
  fs.mkdirSync(tsDir, { recursive: true });
  const tsEmit = run(['emit', src, '--out', tsDir, '--no-validate']);
  assertEq(tsEmit.code, 0, `ts 车道 emit 失败：${tsEmit.stdout.slice(0, 300)}`);
  assertEq(runPy(tsDir), expect, 'ts 车道生成的 python 输出与 interp 语义不一致');
  const tsPy = fs.readFileSync(collectPy(tsDir)[0]!, 'utf-8');
  assert(!tsPy.includes('(&'), 'ts 车道把借用标记落进了 python（`(&name)` 是语法错）');
  // Rust 车道（二进制存在时）
  if (!fs.existsSync(DHV_RUST)) {
    console.log('        ⊘ 跳过 dhv(Rust) 车道：二进制不存在（先 cargo build --release）');
    return;
  }
  const rsDir = path.join(TMP, 'escape-rs');
  fs.mkdirSync(rsDir, { recursive: true });
  execFileSync(DHV_RUST, ['emit', src, '--out', rsDir, '--format', 'off'], {
    encoding: 'utf-8',
    timeout: 120_000,
  });
  assertEq(runPy(rsDir), expect, 'Rust 车道生成的 python 输出与 interp 语义不一致');
  const rsJava = fs.readFileSync(path.join(rsDir, 'gen/java/Probe.java'), 'utf-8');
  const rsCs = fs.readFileSync(path.join(rsDir, 'gen/csharp/Probe.cs'), 'utf-8');
  for (const [lang, text] of [
    ['java', rsJava],
    ['csharp', rsCs],
  ] as const) {
    assert(
      text.includes('C:\\\\tmp \\"q\\" \\n'),
      `${lang} 字符串字面量未转义反斜杠 / 引号 / 换行：${text.slice(0, 400)}`,
    );
  }
  const rsTs = fs.readFileSync(path.join(rsDir, 'gen/typescript/probe.ts'), 'utf-8');
  assert(rsTs.includes('C:\\\\tmp'), `typescript 模板字面量未转义反斜杠：${rsTs.slice(0, 400)}`);
});

// 双端码集合对拍（dhv(Rust) 二进制存在时在环；缺席则跳过 —— conformance §7 是权威）
const DHV_RUST = path.join(
  ROOT,
  'dhv/target/release',
  process.platform === 'win32' ? 'dhv.exe' : 'dhv',
);
function diagCodes(out: string): string[] {
  return [
    ...new Set(
      [...out.matchAll(/(?:ERROR|WARNING|error|warning)\[([A-Z0-9-]+)\]/g)].map((m) =>
        m[1]!.replace(/^([A-Z])-\1(?=[0-9])/, '$1-'),
      ),
    ),
  ].sort();
}
test('类型闸门', '双端码集合一致：新规则的错误样本在 dhv(Rust) 与 dhv-ts 上出同一组码', () => {
  if (!fs.existsSync(DHV_RUST)) {
    console.log(
      '        ⊘ 跳过：dhv(Rust) 二进制不存在（先 cargo build --release）；结论级对拍见 tests/run_conformance.sh',
    );
    return;
  }
  const samples: [string, string][] = [
    ['s21', `fn main() -> Result<(), String> { let n: i64 = "text"; println!("{}", n); Ok(()) }`],
    [
      'ret',
      `fn count() -> i64 { return "many"; }\nfn main() -> Result<(), String> { println!("{}", count()); Ok(()) }`,
    ],
    [
      'payload',
      `fn main() -> Result<(), String> { let r: Result<i64, String> = Ok("x"); println!("{:?}", r.is_ok()); Ok(()) }`,
    ],
    [
      'e3',
      `enum Color { Red }\nfn main() -> Result<(), String> { let c = Color::Blue; println!("{}", c as i64); Ok(()) }`,
    ],
    [
      'e4',
      `fn add(a: i64, b: i64) -> i64 { a + b }\nfn main() -> Result<(), String> { println!("{}", add(1)); Ok(()) }`,
    ],
    ['e5', `fn main() -> Result<(), String> { break; Ok(()) }`],
    [
      's20',
      `struct Point { x: i64 }\nfn main() -> Result<(), String> { let p = Point { x: 1, z: 2 }; println!("{}", p.x); Ok(()) }`,
    ],
    [
      'macro',
      `fn add(a: i64, b: i64) -> i64 { a + b }\nfn main() -> Result<(), String> { println!("{}", add(1, 2, 3)); Ok(()) }`,
    ],
    ['s1', `fn main() -> i64 { if 1 { 0 } else { 1 } }`],
    ['s5', `fn main() -> i64 {\n    let x = 42?;\n    x\n}`],
  ];
  const dir = path.join(TMP, 'parity');
  fs.mkdirSync(dir, { recursive: true });
  for (const [name, src] of samples) {
    const p = path.join(dir, `${name}.hsl`);
    fs.writeFileSync(p, src, 'utf-8');
    const ts = diagCodes(checkSrc(src));
    const r = Bun.spawnSync([DHV_RUST, 'check', p], { cwd: ROOT, stdout: 'pipe', stderr: 'pipe' });
    const rust = diagCodes(r.stdout.toString() + r.stderr.toString());
    assert(ts.length > 0, `[${name}] dhv-ts 应报错（对拍前提）`);
    assertEq(rust.join(' '), ts.join(' '), `[${name}] 双端码集合`);
  }
});

// ---------------------------------------------------------------------------
// 解析与运行期修复（v0.2.73 第二批）—— 语言习惯写法的可解析性 + 静默垃圾转可观测
// ---------------------------------------------------------------------------
// 根因：S 系列检查到位后，剩下的痛点集中在「Rust 习惯写法写不出来 / 写出来静默出错」：
//   · Rust 生态最常见的 `&'static str` 返回类型、`cfg.scale` 字段读取（关键字）、
//     `(if c {1} else {2}) + 3`（括号分组的块表达式）三个解析缺口；
//   · 宏重复展开（`$($x),*`）、方括号 matcher、项位宏调用分号、转写器里的
//     `#[derive]` / `impl { fn .. }`；
//   · HashSet::contains（运行期方法面缺失）、impl 内 `Self`、trait 声明被静态调用
//     静默返回 ()。
test('解析与运行期', "Rust 习惯写法：&'static str / 关键字字段名 / 括号分组块表达式", () => {
  const out = checkSrc(`struct Cfg { scale: String, graph: String, on: bool }
fn label() -> &'static str { "ready" }
fn main() -> Result<(), String> {
    let c = Cfg { scale: String::from("micro"), graph: String::from("Loop"), on: true };
    let t = (if c.on { 1 } else { 2 }) + 3;
    println!("{} {} {} {}", c.scale, c.graph, c.on, label());
    println!("{}", t);
    Ok(())
}`);
  assert(out.includes('0 error'), `Rust 习惯写法应双端可解析：${out.slice(0, 600)}`);
  if (!fs.existsSync(DHV_RUST))
    console.log('        ⊘ 跳过 dhv(Rust) 车道：二进制不存在（先 cargo build --release）');
  if (fs.existsSync(DHV_RUST)) {
    const p = path.join(TMP, 'rust-habits.hsl');
    fs.writeFileSync(
      p,
      `struct Cfg { scale: String, graph: String, on: bool }
fn label() -> &'static str { "ready" }
fn main() -> Result<(), String> {
    let c = Cfg { scale: String::from("micro"), graph: String::from("Loop"), on: true };
    let t = (if c.on { 1 } else { 2 }) + 3;
    println!("{} {} {} {}", c.scale, c.graph, c.on, label());
    println!("{}", t);
    Ok(())
}
`,
      'utf-8',
    );
    const r = Bun.spawnSync([DHV_RUST, 'check', p], { cwd: ROOT, stdout: 'pipe', stderr: 'pipe' });
    const ro = r.stdout.toString() + r.stderr.toString();
    assert(!ro.includes('E0001'), `dhv(Rust) 不应报语法错误：${ro.slice(0, 600)}`);
  }
});
test('解析与运行期', '宏重复展开：$($x),* 匹配与转录、零次重复、方括号 matcher', () => {
  const out = runSrc(`macro_rules! sums { [$($x:literal),*] => { 0 $(+ $x)* } }
fn main() -> Result<(), String> {
    println!("{} {}", sums!(1, 2, 3), sums!());
    Ok(())
}`);
  assert(/^6 0$/m.test(out), `重复宏应展开为 1+2+3 与空和（首行 "6 0"）：${out.slice(0, 400)}`);
});
test('解析与运行期', '项位宏调用：生成的 impl/fn 可用，尾部 ; 不孤立', () => {
  const out = runSrc(`macro_rules! make_guard {
    ($name:ident) => {
        #[derive(Debug, Clone)]
        struct $name { hits: i64 }
        impl $name {
            fn new() -> $name { $name { hits: 0 } }
            fn bump(self) -> i64 { self.hits + 1 }
        }
    };
}
make_guard!(Counter);
fn main() -> Result<(), String> {
    let c = Counter::new();
    println!("{}", c.bump());
    Ok(())
}`);
  assert(/^1$/m.test(out), `宏生成的 impl 应可调用（bump 输出 1）：${out.slice(0, 500)}`);
});
test('解析与运行期', 'impl 内 Self：构造与静态调用都指向 impl 类型', () => {
  const out = runSrc(`struct P { x: i64 }
impl P {
    fn new(x: i64) -> Self { Self { x } }
    fn get(self) -> i64 { self.x }
}
fn main() -> Result<(), String> {
    println!("{}", P::new(5).get());
    Ok(())
}`);
  assert(/^5$/m.test(out), `Self 应解析到 P（get 输出 5）：${out.slice(0, 400)}`);
});
test(
  '解析与运行期',
  'HashSet：insert 单实参 + contains 可用（此前 HashMap 没有方法 contains）',
  () => {
    const out = runSrc(`fn main() -> Result<(), String> {
    let s = HashSet::new();
    s.insert("a");
    println!("{} {}", s.contains("a"), s.contains("b"));
    Ok(())
}`);
    assert(/^true false$/m.test(out), `HashSet 语义应可用（"true false"）：${out.slice(0, 400)}`);
  },
);
test('解析与运行期', 'trait 声明被静态调用：报可诊断错误（此前静默返回 () 垃圾值）', () => {
  const out = runSrc(`trait G { fn get(self) -> i64; }
struct Q {}
impl G for Q { fn get(self) -> i64 { 7 } }
fn main() -> Result<(), String> {
    println!("{}", G::get(Q {}));
    Ok(())
}`);
  assert(out.includes('trait 声明'), `静态调用 trait 声明应报错：${out.slice(0, 500)}`);
});
test('解析与运行期', 'S-1 / S-5 字面量形态进 check（双端同码）', () => {
  const s1 = checkSrc(`fn main() -> i64 { if 1 { 0 } else { 1 } }`);
  assert(s1.includes('S-1'), `if 1 应在 check 期报 S-1：${s1.slice(0, 300)}`);
  const s5 = checkSrc(`fn main() -> i64 {\n    let x = 42?;\n    x\n}`);
  assert(s5.includes('S-5'), `42? 应在 check 期报 S-5：${s5.slice(0, 300)}`);
});

// ---------------------------------------------------------------------------
// 严格检查批次（v0.2.73 第三批）—— tsc --noEmit 与值级对拍补全后暴露的静默缺陷
// ---------------------------------------------------------------------------
// 根因与来源：
//   · G-8 守卫指纹：守卫表达式里出现 match / `..base` 时对 undefined 取指纹，
//     检查器 TypeError 被包装成 `error[E-0]`（严格类型检查 tsc --noEmit 发现）；
//   · dhv async 块体被整体静默丢弃（parser 漏跳 async_kw 层，body 恒为空；值级
//     对拍新语料 values/control_flow.hsl 首次纳入 async 块即失配）；
//   · dhv-ts 把 `async || { .. }`（BNF §2.11.5 的 async 闭包）误当 async 块解析，
//     单侧拒收（纯解析对拍探针发现）；`async move ||` 习惯序双端补齐。
test('严格检查批次', 'G-8 守卫指纹：守卫内 match / `..base` / 带载荷模式不再崩检查器', () => {
  const matchGuard = checkSrc(`struct P { x: i64 }
graph G {
    node a: i64 = 1;
    node b: i64 = 2;
    edge a -> b on match 1 { 1 => true, _ => false };
    loop { break; }
}
fn main() {}`);
  assert(
    matchGuard.includes('0 error'),
    `守卫内 match 应正常检查（此前 error[E-0]: undefined is not an object）：${matchGuard.slice(0, 500)}`,
  );
  const baseGuard = checkSrc(`struct P { x: i64 }
graph G {
    node a: i64 = 1;
    node b: i64 = 2;
    edge a -> b on (P { x: 1, ..P { x: 0 } }).x > 0;
    loop { break; }
}
fn main() {}`);
  assert(
    baseGuard.includes('0 error'),
    `守卫内 ..base 应正常检查（此前 error[E-0]: undefined is not an object）：${baseGuard.slice(0, 500)}`,
  );
  const subpatGuard = checkSrc(`graph G {
    node a: i64 = 1;
    node b: i64 = 2;
    edge a -> b on if let Some((x, y)) = Some((1, 2)) { x < y } else { false };
    loop { break; }
}
fn main() {}`);
  assert(
    subpatGuard.includes('0 error'),
    `守卫内带载荷模式应正常检查：${subpatGuard.slice(0, 500)}`,
  );
});
test('严格检查批次', 'async 块体保留 + `async ||` / `async move ||` 闭包双端可解析', () => {
  const src = `async fn work() -> i64 {
    let a = async { 11; 12 };
    let f = async move |x: i64| -> i64 { x + 13 };
    let g = async || { 14 };
    let h = move || 15;
    a.await + f(1).await + g().await + h()
}
fn main() {}`;
  const out = checkSrc(src);
  assert(out.includes('0 error'), `async 块 / async 闭包应可解析并通过检查：${out.slice(0, 600)}`);
  if (!fs.existsSync(DHV_RUST))
    console.log('        ⊘ 跳过 dhv(Rust) 车道：二进制不存在（先 cargo build --release）');
  if (fs.existsSync(DHV_RUST)) {
    const p = path.join(TMP, 'async-blocks.hsl');
    fs.writeFileSync(p, src, 'utf-8');
    const r = Bun.spawnSync([DHV_RUST, 'check', p], { cwd: ROOT, stdout: 'pipe', stderr: 'pipe' });
    const rc = r.stdout.toString() + r.stderr.toString();
    assert(
      !rc.includes('E0001') && rc.includes('校验通过'),
      `dhv(Rust) 应同样通过（async 闭包习惯序）：${rc.slice(0, 600)}`,
    );
    // 块体 / 闭包体里的字面量必须进值级 dump —— 此前 dhv 的 async 块体被整体丢弃，
    // 11 / 12 一个都不出现而全程无诊断
    const d = Bun.spawnSync([DHV_RUST, 'parse', p, '--dump-values'], {
      cwd: ROOT,
      stdout: 'pipe',
      stderr: 'pipe',
    });
    const dump = d.stdout.toString() + d.stderr.toString();
    for (const n of [11, 12, 13, 14, 15]) {
      assert(
        new RegExp(`^int\\t${n}\\t${n}$`, 'm').test(dump),
        `dhv 应 dump async 块/闭包体内的字面量 ${n}：${dump.slice(0, 400)}`,
      );
    }
  }
});

// ---------------------------------------------------------------------------
// v0.2.73 —— trait 投射对齐 interp 语义（nova 语料实测暴露）
//   此前：trait 默认方法体一律降成 `...` 桩（调用返回 None）；trait 方法签名一律补 self；
//   `T::m()` 静态调用译成裸自由函数（NameError）；实现类上没有未覆盖的 trait 默认方法
//   （AttributeError）。
// ---------------------------------------------------------------------------
test(
  'trait 投射',
  'v0.2.73 trait 默认实现：python Protocol 活体默认体 + 实现类委托（真机 import 语义验证）',
  () => {
    const dir = path.join(TMP, 'trait-default');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'td.hsl'),
      `trait Greeter {
    fn prefix() -> String { String::from("hi ") }
    fn name(self) -> String;
    fn greet(self) -> String { Greeter::prefix() + self.name() }
}
struct A { n: String }
impl Greeter for A {
    fn name(self) -> String { self.n.clone() }
}
fn main() {}
project {
    Greeter -> "greeter.py" : python,
    A -> "a.py" : python,
}`,
    );
    const r = run(['emit', path.join(dir, 'td.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}${r.stderr}`);
    const greeter = fs.readFileSync(path.join(dir, 'greeter.py'), 'utf-8');
    const a = fs.readFileSync(path.join(dir, 'a.py'), 'utf-8');
    const code = (s: string): string =>
      s
        .split('\n')
        .filter((l) => !l.trimStart().startsWith('#'))
        .join('\n');
    // Protocol：默认体活体翻译（不是 `...` 桩）；无 self 的关联函数 → @staticmethod（此前一律补 self）
    assert(
      /@staticmethod\s+def prefix\(\) -> str:/.test(greeter),
      `prefix 应为 @staticmethod 且无 self：\n${greeter}`,
    );
    assert(code(greeter).includes("return 'hi '"), `默认体 prefix 应活体翻译：\n${greeter}`);
    assert(
      /def greet\(self\) -> str:/.test(greeter) &&
        code(greeter).includes('return Greeter.prefix() + self.name()'),
      `默认体 greet 应活体翻译（trait 默认方法的静态调用 → Protocol 类方法）：\n${greeter}`,
    );
    assert(
      /def name\(self\) -> str:[^\n]*\n\s*\.\.\./.test(greeter),
      `仅声明的 name 应是两行桩：\n${greeter}`,
    );
    // 实现类：未覆盖的默认方法 greet 委托到 Protocol；已覆盖的 name 用实现类自己的
    assert(
      /def greet\(self\) -> str:[^\n]*\n\s*return Greeter\.greet\(self\)/.test(a),
      `A 应有 greet 委托：\n${a}`,
    );
    assert(
      code(a).includes('return _dhv_clone(self.n)') && !code(a).includes('Greeter.name('),
      `A.name 应是自己的实现：\n${a}`,
    );
    // 语义验证：生成物按真实模块 import（不切片）
    const runner = `import sys
sys.path.insert(0, '${fwd(dir)}')
import a
x = a.A(n='bob')
assert x.greet() == 'hi bob', x.greet()
assert x.name() == 'bob', x.name()
print('trait-default-ok')
`;
    fs.writeFileSync(path.join(dir, 'runner.py'), runner);
    const stdout = execFileSync(pyExe(), [path.join(dir, 'runner.py')], {
      encoding: 'utf-8',
      timeout: 30_000,
      env: { ...process.env, PYTHONUTF8: '1' },
    });
    assert(stdout.includes('trait-default-ok'), `语义验证输出异常：${stdout}`);
  },
);

test(
  'trait 投射',
  'v0.2.73 trait 声明静态调用：与 interp 同语义如实回退（不再译成裸调用 / AttributeError）',
  () => {
    const src = `trait G {
    fn make() -> String;
    fn name(self) -> String;
    fn make_name(self) -> String { G::make() + self.name() }
}
struct A { n: String }
impl G for A {
    fn make() -> String { String::from("A-") }
    fn name(self) -> String { self.n.clone() }
}
fn main() -> Result<(), String> {
    let a = A { n: String::from("x") };
    println!("{}", a.make_name());
    Ok(())
}`;
    // interp：无默认实现的 trait 声明不能静态调用 —— 运行期报错（生成物必须同样如实，不能静默出垃圾值）
    const out = runSrc(src);
    assert(
      out.includes('是 trait 声明') && out.includes('G::make'),
      `interp 应报 trait 声明静态调用错误：${out.slice(0, 400)}`,
    );
    const dir = path.join(TMP, 'trait-static');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, 'ts.hsl'),
      src.replace(/fn main\(\) -> Result<\(\), String> \{[\s\S]*$/, 'fn main() {}') +
        `
project {
    G -> "g.py" : python,
    A -> "a2.py" : python,
}`,
    );
    const r = run(['emit', path.join(dir, 'ts.hsl'), '--out', dir]);
    assertEq(r.code, 0, `emit 应通过：${r.stdout}${r.stderr}`);
    const code = (f: string): string =>
      fs
        .readFileSync(path.join(dir, f), 'utf-8')
        .split('\n')
        .filter((l) => !l.trimStart().startsWith('#'))
        .join('\n');
    const g = code('g.py');
    const a = code('a2.py');
    // 默认体 make_name 里 G::make() 译不出 → Protocol 上如实抛 NotImplementedError；不是裸调用 make(...)
    assert(g.includes('raise NotImplementedError('), `Protocol 默认体应如实回退：\n${g}`);
    assert(
      !/(^|[^\w.])make\(/.test(g.replace(/def make\(/g, 'def ')),
      `不应出现裸调用 make(...)：\n${g}`,
    );
    // 实现类：make_name 未覆盖 → 类体上必须有（不是 AttributeError）；默认体译不出 → 自己如实抛，
    // 不委托调用 Protocol 上的抽象成员（pyright reportAbstractUsage）
    assert(/def make_name\(self\) -> str:/.test(a), `A 应有 make_name：\n${a}`);
    assert(
      a.includes('raise NotImplementedError(') && !a.includes('G.make_name('),
      `A.make_name 应如实抛而非委托：\n${a}`,
    );
    // 实现类自己的关联函数：make → @staticmethod（trait impl 无 self 的方法）
    assert(/@staticmethod\s+def make\(\) -> str:/.test(a), `A.make 应为 @staticmethod：\n${a}`);
  },
);

// ---------------------------------------------------------------------------
// v0.2.73 —— 生成物官方格式化（formatters.tsv：双引擎共用一张表）
// ---------------------------------------------------------------------------
test('生成物格式化', 'formatters.tsv：38 行全覆盖 + 占位符合法 + python 收尾步', () => {
  const table = loadFormatterTable();
  assertEq(table.size, 38, `格式化器表应覆盖 38 个后端：实际 ${table.size}`);
  const ids = new Set<string>();
  for (const spec of table.values()) {
    ids.add(spec.lang);
    assert(['inplace', 'stdin', 'none'].includes(spec.mode), `${spec.lang} mode 非法`);
    if (spec.mode === 'none') continue;
    // inplace 必须把文件交给工具；stdin 模式经标准输入（表里允许不带 {file}）
    assert(
      spec.mode !== 'inplace' || spec.argv.includes('{file}'),
      `${spec.lang} inplace 格式化缺少 {file}`,
    );
    for (const cell of [...spec.argv, ...spec.post]) {
      for (const m of cell.matchAll(/\{([a-z_]+)\}/g)) {
        assert(['file', 'tools', 'repo'].includes(m[1]!), `${spec.lang} 占位符非法：${cell}`);
      }
    }
  }
  for (const lang of [
    'python',
    'typescript',
    'javascript',
    'rust',
    'go',
    'cpp',
    'java',
    'csharp',
    'kotlin',
    'ruby',
    'php',
    'lua',
    'bash',
    'yaml',
    'markdown',
    'json',
    'toml',
    'xml',
  ]) {
    assert(ids.has(lang), `格式化器表缺少 ${lang}`);
  }
  // python：收尾步只评估 E501 豁免（D / ANN 声明为外部代码，逐行 noqa 不被 RUF100 清掉）
  const post = table.get('python')!.post.join(' ');
  assert(
    post.includes('--select E501,RUF100') &&
      post.includes("--config lint.external=['D','ANN']") &&
      post.includes('--fix') &&
      post.includes('{file}'),
    `python 收尾步口径不对：${post}`,
  );
  assertEq(table.get('vb')!.mode, 'none', 'VB 无单文件官方格式化器');
  assertEq(table.get('ini')!.mode, 'none', 'ini 无单文件官方格式化器');
});

test(
  '生成物格式化',
  'emit --format auto（python）：ruff format + RUF100 收尾（未使用的 E501 豁免回收、逐行 noqa 保留、围栏不变）',
  () => {
    const ruff = findRuff();
    if (!ruff) {
      console.log('        ⊘ 跳过：ruff 未安装，本用例的格式化断言未执行（CI / uv 环境已装）');
      return;
    }
    const dir = path.join(TMP, 'fmt-auto');
    fs.mkdirSync(dir, { recursive: true });
    // 源码行都 < 140 列，但生成的一行 > 140 列：方法名长 + 未翻译回退的 raise 行（缩进 8，消息里
    // 的中文按双宽计）。格式化之前生成器据此加 E501 文件级豁免；ruff format 把它折成 3 行后
    // 字符串行 135 列（≤ 140），豁免不再需要。（镜像围栏是逐行保留的 HSL 源码 —— 源码行本身
    // 超宽时豁免必须保留，那是另一回事。）
    // 方法体里放一个不在活体子集里的 native 块：v0.2.73 起 `Ok(1)` 会被活体翻译（此前整函数
    // 回退 contract 才顺带产出那条长 raise 行），必须真的回退才有长行可测。
    fs.writeFileSync(
      path.join(dir, 'f.hsl'),
      `struct Doc {
    title: String,
}
impl Doc {
    fn a_long_method_name_for_the_untranslated_raise(self) -> Result<i64, String> {
        let _x = native cobol { 1 };
        Ok(1)
    }
}
fn main() {}
project { Doc -> "gen/python/doc.py" : python }`,
    );
    const entry = path.join(dir, 'f.hsl');
    const off = run(['emit', entry, '--out', path.join(dir, 'off')]);
    assertEq(off.code, 0, `emit --format off 应通过：${off.stdout}`);
    const auto = run(['emit', entry, '--out', path.join(dir, 'auto'), '--format', 'auto']);
    assertEq(auto.code, 0, `emit --format auto 应通过：${auto.stdout}${auto.stderr}`);
    const offText = fs.readFileSync(path.join(dir, 'off', 'gen/python/doc.py'), 'utf-8');
    const autoText = fs.readFileSync(path.join(dir, 'auto', 'gen/python/doc.py'), 'utf-8');
    const fences = (s: string): number[] =>
      ['@dhv:generated', '@dhv:source-map:', '@dhv:hsl-mirror', '@dhv:end-source-map'].map(
        (m) => s.split('\n').filter((l) => l.includes(m)).length,
      );
    assert(
      offText.includes('# ruff: noqa: E501'),
      `格式化前 > 140 列应有 E501 文件级豁免：\n${offText}`,
    );
    assert(
      !autoText.includes('# ruff: noqa: E501'),
      `折行后豁免应被 RUF100 收尾步回收：\n${autoText.slice(0, 600)}`,
    );
    assert(
      autoText.includes('# noqa: D102'),
      `逐行 noqa（D 系列）必须保留：\n${autoText.slice(0, 600)}`,
    );
    assert(
      fences(offText).join(',') === fences(autoText).join(','),
      '格式化不得改变 @dhv: 围栏标记行数',
    );
    assert(autoText !== offText, 'ruff format 应改写了排版');
    const manifest = JSON.parse(
      fs.readFileSync(path.join(dir, 'auto', 'manifest.json'), 'utf-8'),
    ) as { files: { lang: string; format_status: string; format_tool: string }[] };
    const py = manifest.files.find((f) => f.lang === 'python')!;
    assertEq(py.format_tool, 'ruff format', 'manifest 应记录格式化器');
    assert(
      py.format_status === 'formatted' || py.format_status === 'unchanged',
      `format_status 应为 formatted/unchanged：${py.format_status}`,
    );
    // 收尾后的产物：隔离口径下 E501 / RUF100 双清
    const chk = Bun.spawnSync(
      [
        ruff,
        'check',
        '--isolated',
        '--select',
        'E501,RUF100',
        '--config',
        "lint.external=['D','ANN']",
        '--config',
        'lint.pycodestyle.max-line-length=140',
        '--output-format',
        'concise',
        path.join(dir, 'auto', 'gen/python/wide.py'),
      ],
      { stdout: 'pipe', stderr: 'pipe' },
    );
    const chkOut = chk.stdout.toString() + chk.stderr.toString();
    assertEq(chk.exitCode, 0, `格式化 + 收尾后的产物应 E501/RUF100 双清：${chkOut}`);
  },
);

test('emit', 'Crystal / Julia 契约桩以 end 收尾（花括号函数体不是合法语法）', () => {
  // 回归锁定：此前 crystal / julia 与 swift / groovy 共用 `{ … }` 分支，
  // 生成 `def f(x) : Int64 {`（Crystal）/ `function f(x)::Int64 {`（Julia）——
  // 两种语言都没有花括号函数体，container 矩阵的 crystal build / julia parse 必红。
  const dir = path.join(TMP, 'block-langs');
  fs.mkdirSync(dir, { recursive: true });
  const hsl = path.join(dir, 'blk.hsl');
  fs.writeFileSync(
    hsl,
    [
      // 两个独立函数 + 同一个 project 块（多个 project 块是「后一个覆盖前一个」语义）
      'fn clamp_c(x: i64) -> i64 { x }',
      'fn clamp_j(x: i64) -> i64 { x }',
      'fn main() {}',
      'project {',
      '    clamp_c -> "clamp.cr" : crystal,',
      '    clamp_j -> "clamp.jl" : julia,',
      '}',
      '',
    ].join('\n'),
    'utf-8',
  );
  const r = run(['emit', hsl, '--out', dir]);
  assertEq(r.code, 0, `emit 应成功：${r.stdout}`);
  const cr = fs.readFileSync(path.join(dir, 'clamp.cr'), 'utf-8');
  const jl = fs.readFileSync(path.join(dir, 'clamp.jl'), 'utf-8');
  assert(
    /(^|\n)def clamp_c\([^\n]*\)\s*:\s*\w+\n/.test(cr),
    `crystal 函数头不应带花括号：${cr.slice(0, 240)}`,
  );
  assert(/(^|\n)end(\n|$)/.test(cr), `crystal 桩应以 end 收尾：${cr.slice(-160)}`);
  assert(
    /(^|\n)function clamp_j\([^\n]*\)::\w+\n/.test(jl),
    `julia 函数头不应带花括号：${jl.slice(0, 240)}`,
  );
  assert(/(^|\n)end(\n|$)/.test(jl), `julia 桩应以 end 收尾：${jl.slice(-160)}`);
});

// ---------------------------------------------------------------------------
// 批次 3 · Result 与入口：Ok / Err / `?` 的活体翻译（此前任何带 Result 构造或 `?` 的函数
// 整体回退 contract 桩），外加「真编译真运行」才暴露的入口缺陷 —— python 入口守卫排在被调
// 函数定义之前（NameError）、cpp 无前置声明且 main 不返回 int、go 的 Result 签名被剥掉括号、
// rust 的 parse 错误类型不是 String、保留字表不全（HSL 函数名 `double` 投 cpp 撞关键字）。
// 六个活体后端逐个真编译真运行，口径对齐 dhv-ts run：Ok → 退出码 0；Err → stderr 带载荷 +
// 退出码 1。编译器缺席的后端如实打印跳过（结构断言不依赖编译器，始终生效）。
// ---------------------------------------------------------------------------
type SpawnOut = { code: number; stdout: string; stderr: string };
function spawnOut(
  cmd: string,
  args: string[],
  opts: { cwd?: string; env?: NodeJS.ProcessEnv } = {},
): SpawnOut {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd,
    env: opts.env ?? process.env,
    encoding: 'utf-8',
    timeout: 180_000,
  });
  return {
    code: r.status ?? -1,
    stdout: (r.stdout ?? '').replace(/\r\n/g, '\n'),
    stderr: (r.stderr ?? '').replace(/\r\n/g, '\n'),
  };
}
/** 六个活体后端各一个文件：fns 里每个函数都投到该语言的同一文件（少投一个就是 X-5 告警） */
const RESULT_PROJECT = (stem: string, fns: string[] = ['main']): string => {
  const line = (name: string, lane: string, ext: string): string =>
    `    ${name} -> "gen/${lane}/${stem}${ext}" : ${lane},`;
  return `\nproject {\n${['python', 'typescript', 'javascript', 'rust', 'go', 'cpp']
    .flatMap((lane) =>
      fns.map((f) =>
        line(
          f,
          lane,
          `.${{ python: 'py', typescript: 'ts', javascript: 'js', rust: 'rs', go: 'go', cpp: 'cpp' }[lane]}`,
        ),
      ),
    )
    .join('\n')}\n}`;
};
test(
  'Result 与入口',
  'Ok / Err / ? 活体翻译：六个活体后端真编译真运行（Ok → 退出码 0；Err → stderr + 退出码 1）',
  () => {
    const OK_SRC = `fn parse_positive(s: String) -> Result<i64, String> {
    let v = s.parse::<i64>()?;
    if v <= 0 {
        return Err(String::from("not positive"));
    }
    Ok(v * 2)
}

// 函数名 double 是 cpp 关键字：定义 / 前置声明 / 调用点必须同调避让
fn double(s: String) -> Result<i64, String> {
    let v = parse_positive(s)?;
    Ok(v + 1)
}

fn main() -> Result<(), String> {
    let a = double(String::from("21"))?;
    println!("{}", a);
    let b = parse_positive(String::from("5"))?;
    println!("{}", b);
    if a > 100 {
        return Err(String::from("too big"));
    }
    Ok(())
}
${RESULT_PROJECT('result', ['main', 'parse_positive', 'double'])}`;
    const ERR_SRC = `fn main() -> Result<(), String> {
    println!("before");
    Err(String::from("boom"))
}
${RESULT_PROJECT('result_err')}`;
    const PY = pyExe();
    const RUSTC = rustcBin();
    const GO = goBin();
    // C++ 编译器：g++ 或 clang++，以「能否编过 <format>（C++20/23）」为准 —— 本机 PATH 上的
    // g++ 8.1 不认 -std=c++23，但 clang++ 在场时 cpp 车道照样真跑
    let GPP: string | null = null;
    for (const c of ['g++', 'clang++']) {
      if (!hasTool(c)) continue;
      const probe = path.join(TMP, `cxx-probe.cpp`);
      fs.writeFileSync(
        probe,
        '#include <format>\n#include <string>\nint main(){return std::format("{}", 1) == std::string("1") ? 0 : 1;}\n',
      );
      if (
        spawnOut(c, ['-std=c++23', '-c', probe, '-o', path.join(TMP, 'cxx-probe.o')]).code === 0
      ) {
        GPP = c;
        break;
      }
    }
    const EXE = process.platform === 'win32' ? '.exe' : '';
    /** go 的构建缓存落进临时目录（不写用户主目录 / 系统盘） */
    const goEnv = (work: string): NodeJS.ProcessEnv => ({
      ...process.env,
      GOCACHE: path.join(work, 'gocache'),
      GOPATH: path.join(work, 'gopath'),
      GOMODCACHE: path.join(work, 'gopath', 'pkg', 'mod'),
      GOTOOLCHAIN: 'local',
    });
    interface Lane {
      name: string;
      missing: string | null;
      run: (dir: string, stem: string, work: string) => SpawnOut;
    }
    const lanes: Lane[] = [
      {
        name: 'python',
        missing: null,
        run: (dir, stem) =>
          spawnOut(PY, [path.join(dir, 'gen/python', `${stem}.py`)], {
            env: { ...process.env, PYTHONUTF8: '1' },
          }),
      },
      {
        name: 'typescript',
        missing: null,
        run: (dir, stem) => spawnOut('bun', [path.join(dir, 'gen/typescript', `${stem}.ts`)]),
      },
      {
        name: 'javascript',
        missing: null,
        run: (dir, stem) => spawnOut('bun', [path.join(dir, 'gen/javascript', `${stem}.js`)]),
      },
      {
        name: 'rust',
        missing: RUSTC ? null : 'PATH 与 ~/.cargo/bin 都没有 rustc',
        run: (dir, stem, work) => {
          const exe = path.join(work, `${stem}.rs${EXE}`);
          const b = spawnOut(RUSTC!, [
            '--edition',
            '2021',
            '-O',
            '-o',
            exe,
            path.join(dir, 'gen/rust', `${stem}.rs`),
          ]);
          return b.code === 0 ? spawnOut(exe, []) : b;
        },
      },
      {
        name: 'go',
        missing: GO ? null : 'PATH 与 ~/opt/go1.27/bin 都没有 go',
        run: (dir, stem, work) => {
          // 生成物是 package hsl（库包）：运行需要 package main —— 首行改掉后落独立模块
          const pkg = path.join(work, `gorun-${stem}`);
          fs.mkdirSync(pkg, { recursive: true });
          const text = fs
            .readFileSync(path.join(dir, 'gen/go', `${stem}.go`), 'utf-8')
            .replace(/^package hsl$/m, 'package main');
          fs.writeFileSync(path.join(pkg, 'main.go'), text);
          let b = spawnOut(GO!, ['mod', 'init', stem], { cwd: pkg, env: goEnv(work) });
          if (b.code !== 0) return b;
          b = spawnOut(GO!, ['vet', './...'], { cwd: pkg, env: goEnv(work) });
          if (b.code !== 0) return b;
          const exe = path.join(work, `${stem}.go${EXE}`);
          b = spawnOut(GO!, ['build', '-o', exe, '.'], { cwd: pkg, env: goEnv(work) });
          return b.code === 0 ? spawnOut(exe, []) : b;
        },
      },
      {
        name: 'cpp',
        missing: GPP ? null : 'PATH 上没有支持 -std=c++23 与 <format> 的 g++ / clang++',
        run: (dir, stem, work) => {
          const exe = path.join(work, `${stem}.cpp${EXE}`);
          const b = spawnOut(GPP!, [
            '-std=c++23',
            '-O1',
            '-o',
            exe,
            path.join(dir, 'gen/cpp', `${stem}.cpp`),
          ]);
          return b.code === 0 ? spawnOut(exe, []) : b;
        },
      },
    ];
    const work = path.join(TMP, 'result-lanes');
    fs.mkdirSync(work, { recursive: true });
    const casesResult: {
      stem: string;
      src: string;
      stdout: string;
      code: number;
      stderr: string;
    }[] = [
      { stem: 'result', src: OK_SRC, stdout: '43\n10\n', code: 0, stderr: '' },
      { stem: 'result_err', src: ERR_SRC, stdout: 'before\n', code: 1, stderr: 'boom' },
    ];
    for (const c of casesResult) {
      const dir = path.join(TMP, `emit-${c.stem}`);
      const hsl = path.join(dir, `${c.stem}.hsl`);
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(hsl, c.src, 'utf-8');
      const r = run(['emit', hsl, '--out', dir]);
      assertEq(r.code, 0, `${c.stem} emit 应通过：${r.stdout.slice(0, 300)}`);
      assert(!r.stdout.includes('回退 contract'), `${c.stem} 不应有函数回退 contract：${r.stdout}`);
      // 与解释器同口径：Err → 退出码 1 + 载荷
      const interp = run(['run', hsl, '--task', 't', '--quiet', '--out', path.join(dir, 'runs')]);
      assertEq(interp.code, c.code, `${c.stem} dhv-ts run 退出码应为 ${c.code}：${interp.stdout}`);
      assert(
        (interp.stdout + interp.stderr).includes(c.stderr === '' ? '返回 Ok' : c.stderr),
        `${c.stem} dhv-ts run 输出应含 ${c.stderr === '' ? '返回 Ok' : c.stderr}：${interp.stdout.slice(-300)}`,
      );
      const EXT: Record<string, string> = {
        python: '.py',
        typescript: '.ts',
        javascript: '.js',
        rust: '.rs',
        go: '.go',
        cpp: '.cpp',
      };
      const gen = (lane: string): string =>
        fs.readFileSync(path.join(dir, 'gen', lane, `${c.stem}${EXT[lane]}`), 'utf-8');
      for (const lane of lanes) {
        const text = gen(lane.name);
        assert(!text.includes('未翻译'), `${c.stem} ${lane.name} 不应有未翻译桩：\n${text}`);
      }
      // 结构断言（不依赖编译器）：本批修掉的每一处都要在生成物里看得见
      const py = gen('python');
      assert(
        py.lastIndexOf('\ndef ') < py.indexOf("if globals().get('__name__') == '__main__':"),
        `${c.stem} python 入口守卫必须在全部 def 之后（否则 main 调源序在后的函数 NameError）`,
      );
      const go = gen('go');
      if (c.stem === 'result') {
        assert(
          py.includes("v = _dhv_expect(_dhv_parse_int(s, 'i64'), 'parse')"),
          `${c.stem} python parse()?`,
        );
        assert(py.includes("return _dhv_err('not positive')"), `${c.stem} python Err 构造`);
        const ts = gen('typescript');
        assert(ts.includes("_dhvExpect(_dhvParseInt(s, 'i64'), 'parse')"), `${c.stem} ts parse()?`);
        const rs = gen('rust');
        assert(rs.includes('return Ok(());'), `${c.stem} rust Ok(()) 必须带单元实参：\n${rs}`);
        assert(
          rs.includes('s.parse::<i64>().map_err(|_e| _e.to_string())?'),
          `${c.stem} rust parse 的 Err 必须是 String`,
        );
        assert(
          go.includes('func double(s string) (int64, error) {') &&
            go.includes('a, _dhvErr_0 := double("21")') &&
            go.includes('return _dhvZero[struct{}](), nil'),
          `${c.stem} go 的 Result 签名必须保留括号 + ? 的双接收形态`,
        );
        const cpp = gen('cpp');
        assert(
          cpp.includes('int64_t double_(const std::string& s);') &&
            cpp.includes('int64_t double_(const std::string& s) {') &&
            cpp.includes('auto a = double_(std::string("21"));'),
          `${c.stem} cpp 的保留字函数名 double 必须在定义 / 前置声明 / 调用点同调避让`,
        );
        assert(cpp.includes('_dhvParse<int64_t>(s).value()'), `${c.stem} cpp parse()?`);
      }
      assert(
        go.includes('func hsl_main() (struct{}, error) {') && go.includes('func main() {'),
        `${c.stem} go 入口包装缺失`,
      );
      assert(
        go.includes('fmt.Fprintln(os.Stderr, _dhv_err)') && go.includes('os.Exit(1)'),
        `${c.stem} go 入口包装应把 Err 落 stderr + 退出码 1`,
      );
      const rs2 = gen('rust');
      assert(
        rs2.includes('fn hsl_main() -> Result<(), String> {') &&
          rs2.includes('if let Err(e) = hsl_main() {') &&
          rs2.includes('eprintln!("dhv: Err({e})");'),
        `${c.stem} rust 入口包装缺失`,
      );
      const cpp2 = gen('cpp');
      assert(
        cpp2.indexOf('void hsl_main();') < cpp2.indexOf('void hsl_main() {') &&
          cpp2.includes('int main() {') &&
          cpp2.includes('std::cerr << e.what() << std::endl;'),
        `${c.stem} cpp 入口包装 / 前置声明缺失`,
      );
      // 真编译真运行
      for (const lane of lanes) {
        if (lane.missing) {
          console.log(`        ⊘ 跳过 ${lane.name} 车道 —— ${lane.missing}`);
          continue;
        }
        const o = lane.run(dir, c.stem, work);
        assertEq(
          o.code,
          c.code,
          `${c.stem} ${lane.name} 退出码（want ${c.code}）：${(o.stdout + o.stderr).slice(-600)}`,
        );
        assertEq(o.stdout.trimEnd(), c.stdout.trimEnd(), `${c.stem} ${lane.name} stdout`);
        assert(
          o.stderr.includes(c.stderr),
          `${c.stem} ${lane.name} stderr 应含 "${c.stderr}"：${o.stderr.slice(-300)}`,
        );
      }
    }
    rmrf(work);
  },
);

// CLI 如实性：dhv watch 此前是只打印两行就返回成功的空壳（「P6 骨架」）。现在是 std 轮询
// 监听：.hsl 变化 → check；带 project{} 的入口文件重新 emit（产物落 ./generated）；check
// 失败则如实报告且不 emit。
test(
  'CLI 如实性',
  'dhv watch：真监听（.hsl 变化 → check → 入口重新 emit；语法错误不 emit）',
  async () => {
    if (!fs.existsSync(DHV_RUST)) {
      console.log('        ⊘ 跳过：dhv(Rust) 二进制不存在（先 cargo build --release）');
      return;
    }
    const root = path.join(TMP, 'dhv-watch');
    fs.mkdirSync(root, { recursive: true });
    const src = path.join(root, 'app.hsl');
    fs.writeFileSync(
      src,
      'fn add(a: i64, b: i64) -> i64 {\n    a + b\n}\n\nproject {\n    add -> "gen/add.py" : python,\n}\n',
      'utf-8',
    );
    const child = spawn(DHV_RUST, ['watch', root], { cwd: root });
    let out = '';
    child.stdout.on('data', (d: Buffer) => (out += d.toString()));
    child.stderr.on('data', (d: Buffer) => (out += d.toString()));
    const waitFor = async (needle: string, ms: number): Promise<boolean> => {
      const t0 = Date.now();
      while (Date.now() - t0 < ms) {
        if (out.includes(needle)) return true;
        await new Promise((r) => setTimeout(r, 100));
      }
      return false;
    };
    try {
      assert(await waitFor('发现 1 个 .hsl 文件', 15_000), `watch 应发现文件：${out}`);
      fs.appendFileSync(src, '\n// tick 1\n');
      assert(await waitFor('校验通过', 15_000), `修改后应重新 check：${out}`);
      assert(await waitFor('python ->', 30_000), `带 project{} 的入口应重新 emit：${out}`);
      assert(
        fs.existsSync(path.join(root, 'generated', 'gen', 'add.py')),
        '产物应落在 ./generated',
      );
      const before = fs.statSync(path.join(root, 'generated', 'gen', 'add.py')).mtimeMs;
      // 语法错误：check 失败要如实报告，且不 emit
      const marker = out.length;
      fs.appendFileSync(src, '\nfn broken( {\n');
      assert(await waitFor('check：', 15_000), `语法错误应报告 check 失败：${out}`);
      const tailOut = out.slice(marker);
      assert(tailOut.includes('E0001'), `应带诊断码：${tailOut}`);
      assert(!tailOut.includes('python ->'), `check 失败不应 emit：${tailOut}`);
      assertEq(
        fs.statSync(path.join(root, 'generated', 'gen', 'add.py')).mtimeMs,
        before,
        'check 失败时产物不应被改写',
      );
    } finally {
      child.kill();
    }
  },
);

async function main(): Promise<number> {
  console.log(`\n╔══════════════════════════════════════════════════════════════╗`);
  console.log(`║  HSL / DHV 严格测试套件 · ${cases.length} 个用例                       ║`);
  console.log(`╚══════════════════════════════════════════════════════════════╝\n`);
  // HSL_TEST_GROUP=<组名子串>：只跑匹配的组（本地迭代用；CI 不设 = 全量）
  const want = process.env.HSL_TEST_GROUP;
  const groups = [...new Set(cases.map((c) => c.group))].filter((g) => !want || g.includes(want));
  const t0 = Date.now();
  for (const group of groups) {
    console.log(`── ${group} ${'─'.repeat(Math.max(1, 58 - group.length))}`);
    for (const c of cases.filter((x) => x.group === group)) {
      const t1 = Date.now();
      try {
        await c.fn();
        passed++;
        console.log(`  ✓ ${c.name} (${Date.now() - t1}ms)`);
      } catch (err) {
        failed++;
        const msg = (err as Error).message.split('\n').slice(0, 6).join('\n        ');
        failures.push({ group, name: c.name, err: msg });
        console.log(`  ✗ ${c.name}`);
        console.log(`        ${msg}`);
      }
    }
  }
  console.log(`\n${'═'.repeat(64)}`);
  console.log(`  ${passed} 通过 · ${failed} 失败 · 共 ${cases.length} 用例 · ${Date.now() - t0}ms`);
  if (failed > 0) {
    console.log(`\n  失败清单：`);
    for (const f of failures) console.log(`    [${f.group}] ${f.name}`);
  }
  console.log('');
  rmrf(TMP);
  return failed > 0 ? 1 : 0;
}

void main().then((code) => process.exit(code));
