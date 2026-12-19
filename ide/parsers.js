// ============================================================================
// ide/parsers.js — HSL IDE 纯解析层（v0.2.0）
// ----------------------------------------------------------------------------
// 从 extension.js 抽出的无依赖纯函数（不 require vscode —— 便于
// ide/tests/validate.js 直接单测）。四条通道：
//   1. parseCheckErrors：dhv-ts check 输出的诊断（一行 / 两行两种形态，错误与警告）
//   2. parseTargets：dhv-ts targets 输出的 38 后端注册表（含 Tier 分组）
//   3. parseRunArtifacts：run 产物 run.json + report.md → 摘要（verdict 等）
//   4. toolchainCandidates：dhv-ts 工具链的五级候选路径
// CommonJS（VS Code 扩展加载面）。
// ============================================================================

'use strict';

// ---- 1. check 诊断行 → 诊断对象 ----
// dhv-ts check 的一条诊断是一行或两行（checker.ts formatDiags）：
//   error[S-6]: match 不穷尽：Color 缺少变体 Green
//     --> src/agent.hsl:7:10                         ← 语义诊断：位置在下一行
//   error[E-0]: 无法解析的表达式起点 ";" (punct) (bad.hsl:2:14)   ← 语法诊断：位置在行尾
// 此前只认「行尾 (file:line:col)」一种形态：语义诊断全部掉进无位置分支（问题面板里
// 堆在第 0 行第 0 列），warning[...] 行被整行忽略 —— 而 v0.2.0 的单测样本是照想象
// 手写的单行形态，所以一直是绿的。validate.js 现在用真实 CLI 的输出回放。
const HEAD_LINE = /^(error|warning)\[([^\]]+)\]:\s?(.*)$/;
const CARET_LINE = /^\s*-->\s*(.+?):(\d+):(\d+)\s*$/; // 懒惰到最后一组 :行:列（Windows 盘符冒号不冲突）
const TAIL_POS = /\s*\(([^()]*?):(\d+):(\d+)\)\s*$/;

/**
 * 解析 check 输出 → 诊断数组（错误与警告都返回，按 severity 区分）。
 * @param {string} stdout dhv-ts check 的完整输出
 * @returns {Array<{severity: 'error'|'warning', code: string, message: string, file: string, line: number, col: number, raw: string}>}
 *   无位置的行 → { file: '', line: 0, col: 0 }（调用方决定挂靠目标）
 */
function parseCheckErrors(stdout) {
  const out = [];
  const lines = String(stdout || '').split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].trimEnd();
    const head = line.match(HEAD_LINE);
    if (!head) continue;
    let message = head[3];
    let file = '';
    let pos = null;
    const tail = message.match(TAIL_POS);
    if (tail) {
      pos = tail;
      message = message.slice(0, tail.index);
    } else if (i + 1 < lines.length) {
      pos = lines[i + 1].match(CARET_LINE);
      if (pos) i++; // 位置行已消费
    }
    if (pos) file = pos[1];
    out.push({
      severity: head[1],
      code: head[2],
      message: message.replace(/\s+$/, ''),
      file,
      line: pos ? Math.max(1, Number(pos[2]) || 1) : 0,
      col: pos ? Math.max(1, Number(pos[3]) || 1) : 0,
      raw: line,
    });
  }
  return out;
}

/** check 总结行（“dhv-ts check: 0 error(s), 0 warning(s)”）→ {errors, warnings}。 */
function parseCheckSummary(stdout) {
  const m = /dhv-ts check:\s*(\d+)\s*error\(s\),\s*(\d+)\s*warning\(s\)/.exec(String(stdout || ''));
  if (!m) return null;
  return { errors: Number(m[1]), warnings: Number(m[2]) };
}

// ---- 2. targets 注册表 → 分组目标列表 ----
// 形态（实测）：
//   Tier 1 · Harness 核心（活体/语句子集翻译优先）
//     python        Python        .py   full 活体翻译       native 可执行 · 语法校验:python3
const TIER_LINE = /^\s{2}Tier\s(\d+)\s*·\s*(.+?)\s*$/;
const TARGET_LINE = /^\s{4}(\S+)\s{2,}(\S.*?)\s{2,}\.(\w+)\s+(.+?)\s*$/;

/**
 * 解析 targets 输出 → [{tier, tierName, id, name, ext, note}]。
 * 解析失败（输出形态变化）→ 空数组（调用方回退到原始 QuickPick）。
 */
function parseTargets(stdout) {
  const out = [];
  let tier = 0;
  let tierName = '';
  for (const raw of String(stdout || '').split('\n')) {
    const t = TIER_LINE.exec(raw);
    if (t) { tier = Number(t[1]); tierName = t[2]; continue; }
    const m = TARGET_LINE.exec(raw);
    if (m) out.push({ tier, tierName, id: m[1], name: m[2], ext: m[3], note: m[4] });
  }
  return out;
}

// ---- 3. run 产物 → 摘要 ----
/**
 * 从 run 输出目录的产物提取摘要（全部容错：缺文件 → null 字段）。
 * @param {{readFile: (p: string) => string}} io 文件读取注入（测试替身）
 */
function parseRunArtifacts(outDir, io) {
  const summary = { ok: null, elapsedMs: null, model: null, verdict: null, turns: null, reportPath: null, events: null };
  try {
    const runJson = JSON.parse(io.readFile(`${outDir}/run.json`));
    summary.ok = typeof runJson.ok === 'boolean' ? runJson.ok : null;
    summary.elapsedMs = typeof runJson.elapsed_ms === 'number' ? runJson.elapsed_ms : null;
    summary.model = runJson.model || null;
    summary.events = typeof runJson.events === 'number' ? runJson.events : null;
  } catch { /* run.json 缺失或坏 JSON */ }
  try {
    const report = io.readFile(`${outDir}/report.md`);
    summary.reportPath = `${outDir}/report.md`;
    const v = /-\s*verdict:\s*(\S+)/.exec(report);
    if (v) summary.verdict = v[1];
    const t = /-\s*turns:\s*(\d+)/.exec(report);
    if (t) summary.turns = Number(t[1]);
  } catch { /* report.md 缺失 */ }
  return summary;
}

// ---- 4. 工具链候选路径（纯函数；extension.js 逐个试存在性，取第一个存在的） ----
// 五级：hsl.dhvTs 配置 → DHV_TS 环境变量 → vsix 捆绑副本（扩展目录**里面**的 dhv-ts/）
// → 工作区 toolchain/dhv-ts → 兄弟仓库克隆。
// v0.2.0 的捆绑候选取了 path.dirname(__dirname)（扩展目录的上一级）—— 捆绑副本在扩展
// 目录里面，装成 vsix 后这一级永远不命中：没克隆仓库的用户一运行就是「找不到 dhv-ts
// 工具链」。这一段从 extension.js 抽出来，validate.js 才能直接断言捆绑路径。
function toolchainCandidates(extDir, wsRoot, explicit, env) {
  const path = require('node:path');
  const candidates = [];
  if (explicit && explicit !== 'auto') candidates.push({ main: explicit, source: '配置 hsl.dhvTs' });
  const fromEnv = env && env.DHV_TS;
  if (fromEnv) candidates.push({ main: fromEnv, source: '环境变量 DHV_TS' });
  candidates.push({ main: path.join(extDir, 'dhv-ts', 'src', 'main.ts'), source: 'vsix 捆绑工具链' });
  if (wsRoot) {
    const parent = path.dirname(wsRoot);
    candidates.push({ main: path.join(wsRoot, 'toolchain', 'dhv-ts', 'src', 'main.ts'), source: '工作区 toolchain/' });
    candidates.push({ main: path.join(parent, 'harness-specification-language', 'toolchain', 'dhv-ts', 'src', 'main.ts'), source: '兄弟仓库 harness-specification-language' });
    candidates.push({ main: path.join(parent, 'hsl', 'toolchain', 'dhv-ts', 'src', 'main.ts'), source: '兄弟仓库 hsl' });
  }
  return candidates;
}

/** k 缩写（8400 → 8.4k）—— 与 CLI 侧 fmt_k 同形。 */
function fmtK(n) {
  if (typeof n !== 'number' || !isFinite(n)) return String(n);
  if (Math.abs(n) >= 1000) return `${(n / 1000).toFixed(1)}k`;
  return String(n);
}

module.exports = {
  parseCheckErrors,
  parseCheckSummary,
  parseTargets,
  parseRunArtifacts,
  toolchainCandidates,
  fmtK,
  HEAD_LINE,
  CARET_LINE,
  TAIL_POS,
};
