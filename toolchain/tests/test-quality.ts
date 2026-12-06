#!/usr/bin/env bun
// ============================================================================
// tests/test-quality.ts —— 测试代码质量门禁（v0.2.73）
// ============================================================================
// 目的：套件规模到 249 用例后，最危险的不是「有测试」，而是「测试看起来绿、
// 实际什么都没断言」。本门禁把「测试的测试」机械化：
//
//   R1 禁止 `.only`（本地调试残留会把其余用例静默屏蔽）
//   R2 禁止 `test.skip` / `it.skip` 等无理由跳过
//   R3 禁止空串包含断言 `includes('')` / `toContain('')`（恒真）
//   R4 禁止恒真断言 `assert(true)` / `assertEq(1, 1)`
//   R5 每个 test 体至少有一次断言或套件内断言助手调用
//   R6 环境性跳过必须打印「跳过」原因（静默 `return;` 视为伪绿）
//   R7 测试体内空 catch（`catch {}` / `catch (e) {}` 不处理）会吞掉失败
//   R8 同一 (组, 名) 不得重复（重名用例在报告里无法区分）
//
// 用法：bun tests/test-quality.ts [--strict]
//   默认：R1–R4、R7、R8 为 error；R5、R6 为 warning。
//   --strict：warning 也失败（CI 用 --strict，本地可先看 warning）。
// 退出码：0 通过 / 1 有违规。
// ============================================================================

import * as fs from 'node:fs';
import * as path from 'node:path';

const HERE = import.meta.dir;
const TOOLCHAIN = path.dirname(HERE);
const STRICT = process.argv.includes('--strict');

interface Finding {
  rule: string;
  level: 'error' | 'warning';
  file: string;
  line: number;
  message: string;
}

const findings: Finding[] = [];
const add = (
  rule: string,
  level: 'error' | 'warning',
  file: string,
  line: number,
  message: string,
): void => {
  findings.push({ rule, level, file, line, message });
};

function rel(p: string): string {
  return path.relative(TOOLCHAIN, p).split(path.sep).join('/');
}

function walk(dir: string): string[] {
  const out: string[] = [];
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    if (ent.name === 'node_modules' || ent.name.startsWith('.')) continue;
    const p = path.join(dir, ent.name);
    if (ent.isDirectory()) out.push(...walk(p));
    else if (/\.(ts|mts)$/.test(ent.name)) out.push(p);
  }
  return out;
}

/** 逐行规则（全测试文件） */
function lintLines(file: string, src: string): void {
  const lines = src.split('\n');
  lines.forEach((line, i) => {
    const ln = i + 1;
    const t = line.trimStart();
    // 注释行不参与（门禁自身与新用例的说明文字会引用这些反模式）
    if (t.startsWith('//') || t.startsWith('*') || t.startsWith('/*')) return;
    if (/\.only\(/.test(line))
      add('R1', 'error', file, ln, '`.only(` 会把其余用例静默屏蔽，测试文件不得保留');
    if (/(?:test|it|describe)\.skip\(/.test(line))
      add('R2', 'error', file, ln, '`.skip(` 跳过用例；环境性跳过请显式打印原因并计数');
    if (/(?:includes|toContain|indexOf)\(\s*(['"`])\1\s*\)/.test(line))
      add('R3', 'error', file, ln, '空串包含断言恒真');
    if (/assert\(\s*(?:true|1)\s*[,)]|assertEq\(\s*1\s*,\s*1\s*[,)]/.test(line))
      add('R4', 'error', file, ln, '恒真断言不验证任何行为');
    if (/catch\s*(?:\([^)]*\))?\s*\{\s*\}/.test(line))
      add('R7', 'error', file, ln, '空 catch 会吞掉真实失败；至少断言错误信息或记一条诊断');
    if (/if\s*\(\s*!?fs\.existsSync\([^)]*\)\s*\)\s*return\s*;/.test(line)) {
      add(
        'R6',
        'warning',
        file,
        ln,
        '静默 return 的跳过：请先打印「跳过：<原因>」，否则报告里表现为通过',
      );
    }
  });
}

/** run-all.ts 的 test 块规则 */
function lintSuite(file: string, src: string): number {
  const lines = src.split('\n');
  const starts: number[] = [];
  lines.forEach((l, i) => {
    if (/^test\(/.test(l)) starts.push(i);
  });
  const seen = new Map<string, number>();
  for (let k = 0; k < starts.length; k++) {
    const start = starts[k]!;
    const end = k + 1 < starts.length ? starts[k + 1]! : lines.length;
    const head = lines.slice(start, Math.min(start + 4, end)).join('\n');
    // 标题可能被 prettier 折到下一行（printWidth 100）：跨最多 3 行取组/名，仍做机械校验。
    // 引号两种都收：标题含单引号时（如 &'static str）源码会用双引号
    const m = /^test\(\s*(?:'([^']*)'|"([^"]*)")\s*,\s*(?:'([^']*)'|"([^"]*)")/.exec(head);
    if (!m) {
      // 完全无法识别的 test( 形态：只提示，不当作 error
      add('R5', 'warning', file, start + 1, 'test 标题无法解析（组/名不在 test( 调用头部）');
      continue;
    }
    const group = m[1] ?? m[2]!;
    const name = m[3] ?? m[4]!;
    const key = `${group} :: ${name}`;
    if (seen.has(key)) {
      add('R8', 'error', file, start + 1, `重复用例「${key}」（首次在第 ${seen.get(key)} 行）`);
    } else {
      seen.set(key, start + 1);
    }
    const body = lines.slice(start, end).join('\n');
    // 断言或套件内断言助手（它们自身内含 assert）
    const hasAssertion =
      /\bassert(?:Eq)?\(|\bmustFailCleanly\(|\bparseFileSource\(|\bdiagCodes\(/.test(body);
    if (!hasAssertion) {
      add('R5', 'error', file, start + 1, `用例「${name}」没有任何断言 —— 绿得没有意义`);
    }
  }
  return starts.length;
}

// ---------------------------------------------------------------------------
// 扫描范围：toolchain/tests 下全部 TS（套件 + 辅助）；scripts 里的校验脚本
// 不属于测试代码，不在此门禁内。
// ---------------------------------------------------------------------------
const targets = walk(path.join(TOOLCHAIN, 'tests')).filter((f) => !/test-quality\.ts$/.test(f));
let errorCount = 0;
let warnCount = 0;
let suiteCases = 0;
for (const file of targets) {
  const src = fs.readFileSync(file, 'utf-8');
  const relPath = rel(file);
  lintLines(relPath, src);
  if (/run-all\.ts$/.test(file)) suiteCases = lintSuite(relPath, src);
}

// R9：用例数只增不减。删用例必须同步下调基线并在提交信息里说明原因 ——
// 防止「重构时顺手删掉碍事的用例」让套件规模悄悄缩水。
const MIN_SUITE_CASES = 251;
if (suiteCases > 0 && suiteCases < MIN_SUITE_CASES) {
  add(
    'R9',
    'error',
    'tests/hsl/run-all.ts',
    1,
    `用例数 ${suiteCases} < 基线 ${MIN_SUITE_CASES}：删用例需同步下调基线并说明原因`,
  );
}

for (const f of findings) {
  const tag = f.level === 'error' ? 'ERROR' : 'WARN ';
  console.log(`${tag} ${f.rule} ${f.file}:${f.line}  ${f.message}`);
  if (f.level === 'error') errorCount++;
  else warnCount++;
}

console.log(
  `\ntest-quality: ${targets.length} 个测试文件 · ${errorCount} error · ${warnCount} warning`,
);
if (errorCount > 0 || (STRICT && warnCount > 0)) {
  console.log(
    STRICT
      ? 'test-quality: 失败（--strict：warning 也阻断）'
      : 'test-quality: 失败（error 阻断；warning 见上，CI 以 --strict 运行）',
  );
  process.exit(1);
}
console.log('test-quality: 通过');
