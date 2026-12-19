// ============================================================================
// ide/tests/validate.js — HSL IDE 扩展发布级校验
// ----------------------------------------------------------------------------
// 运行：bun ide/tests/validate.js（或 node ide/tests/validate.js）
// 覆盖：
//   1. 扩展清单与全部 JSON 资源合法性（package / language-config / tmLanguage
//      / snippets / theme）
//   2. tmLanguage 全部 regex 可编译（Oniguruma 简单子集以 JS RegExp 验证）
//   3. 38 后端投射语言高亮覆盖（rules 展开后的 id + 别名全量）
//   4. native 块语言 = 32 编程语言（静态格式后端必须不匹配）
//   5. 字符 'H' 与标签 'outer 冲突回归（v0.1.1 修复项）
//   6. 数字形态矩阵：无后缀浮点 / 指数 / 后缀浮点 / 整数 / hex
//   7. 原始字符串零井号形态 r"..."
//   8. 扩展入口 extension.js 语法检查（node --check 同义）
//   9. package.json 命令完整性（全链路：check/run/emit/compile/targets）
//  10. parsers.js 诊断行解析（单行 / 两行两种形态、错误与警告、括号消息、Windows 盘符）
//  11. parsers.js targets 注册表解析（Tier 分组 + 38 条）
//  12. parsers.js run 产物摘要（run.json + report.md 双通道容错）
//  13. 真实 CLI 回放：拿 dhv-ts check 的真实输出喂解析层，断言落点
//      （v0.2.0 的样本是照想象手写的单行形态 —— 测试全绿而问题面板里错误全在第 0 行）
//  14. 工具链候选路径：vsix 捆绑副本在扩展目录里面（v0.2.0 算到了上一级）
//  15. 版本一致：ide/package.json == toolchain/dhv-ts/package.json（vsix 捆绑的就是它）
//  16. 关键字漂移守卫：词法器的每个保留字都必须有高亮规则
// 退出码：0 = 全部通过；1 = 任一失败（CI 门禁）。
// ============================================================================
import { readFileSync, mkdtempSync, writeFileSync, rmSync, existsSync } from 'node:fs';
import * as path from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { execFileSync, spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';

// fileURLToPath：URL.pathname 在 Windows 上是 "/D:/…"（盘符前多一个斜杠），
// v0.2.0 直接取 pathname，原生 Windows 上一律 ENOENT
const ROOT = path.dirname(fileURLToPath(import.meta.url)).replace(/[\\/]tests$/, '');
const REPO = path.dirname(ROOT);
let failed = 0;
let skipped = 0;
const ok = (name) => console.log(`  ✓ ${name}`);
const bad = (name, detail) => { failed++; console.log(`  ✗ ${name}${detail ? ' — ' + detail : ''}`); };
const skip = (name, reason) => { skipped++; console.log(`  ⊘ 跳过：${name} —— ${reason}`); };

// ---- 1. JSON 资源合法性 ----
const jsonFiles = [
  'package.json', 'language-configuration.json', 'syntaxes/hsl.tmLanguage.json',
  'snippets/hsl.json', 'themes/hsl-dark-color-theme.json',
];
const jsons = {};
for (const f of jsonFiles) {
  try { jsons[f] = JSON.parse(readFileSync(path.join(ROOT, f), 'utf-8')); ok(`${f} JSON 合法`); }
  catch (e) { bad(`${f} JSON 合法`, e.message); }
}

// ---- 2. tmLanguage regex 全量可编译 ----
{
  const g = jsons['syntaxes/hsl.tmLanguage.json'];
  let regexErr = null;
  const walk = (node) => {
    if (node && typeof node === 'object') {
      for (const [k, v] of Object.entries(node)) {
        if (k === 'match' || k === 'begin' || k === 'end') {
          try { new RegExp(v); } catch (e) { regexErr ??= `${v} → ${e.message}`; }
        }
        walk(v);
      }
    } else if (Array.isArray(node)) node.forEach(walk);
  };
  walk(g);
  regexErr ? bad('tmLanguage regex 编译', regexErr) : ok('tmLanguage 全 regex 可编译');
}

const G = jsons['syntaxes/hsl.tmLanguage.json'].repository;
const srcOf = (pat) => new RegExp(pat);

// ---- 3. 38 后端投射语言高亮覆盖 ----
{
  const proj = srcOf(G['hsl-projection'].patterns[0].match);
  const ids = ['python','typescript','javascript','rust','go','cpp','java','csharp','kotlin','swift',
    'ruby','php','lua','perl','bash','powershell','r','julia','scala','elixir','erlang','haskell',
    'ocaml','fsharp','zig','nim','crystal','dart','groovy','objectivec','d','vb',
    'yaml','markdown','json','toml','ini','xml'];
  const aliases = ['ts','js','py','md','yml','c++','sh','bash','objective-c'];
  const missing = ids.filter((id) => !proj.test(`X -> "s" : ${id},`));
  const missingAlias = aliases.filter((a) => !proj.test(`X -> "s" : ${a},`));
  (missing.length + missingAlias.length) === 0
    ? ok(`投射语言高亮 38 后端 + 别名全覆盖`)
    : bad('投射语言高亮', `漏 ${[...missing, ...missingAlias].join(',')}`);
}

// ---- 4. native 块语言集合 ----
{
  const nat = srcOf(G['native-block'].patterns[0].match);
  const code = ['go','cpp','java','bash','kotlin','zig','vb','objectivec'];
  const statics = ['yaml','markdown','json','toml','ini','xml'];
  const badCode = code.filter((l) => !nat.test(`native ${l} {`));
  const badStatic = statics.filter((l) => nat.test(`native ${l} {`));
  badCode.length === 0 && badStatic.length === 0
    ? ok('native 语言 = 32 编程语言（静态格式正确排除）')
    : bad('native 语言集合', `缺 ${badCode} / 误含 ${badStatic}`);
}

// ---- 5. char / label 冲突回归 ----
{
  const charP = srcOf(G.char.match);
  const labelP = srcOf(G.labels.match);
  const order = jsons['syntaxes/hsl.tmLanguage.json'].patterns.map((p) => p.include);
  const cond = charP.test("'H'") && !labelP.test("'H'") && labelP.test("'outer:") && order.indexOf('#char') < order.indexOf('#labels');
  cond ? ok(`字符 'H' 不被标签规则吞；'outer: 识别为标签；char 规则先于 labels`) : bad('char/label 冲突回归');
}

// ---- 6. 数字形态矩阵 ----
{
  const [dot, exp, suf, , , , int] = G.numbers.patterns.map((p) => srcOf(p.match));
  const conds = [
    ['3.14 是 float', dot.test('3.14')],
    ['1e-9 是 float', exp.test('1e-9')],
    ['5f64 是 float', suf.test('5f64')],
    ['42 是 integer', int.test('42')],
    ['0xFF 是 hex', G.numbers.patterns[3] ? srcOf(G.numbers.patterns[3].match).test('0xFF') : true],
    ['42 不被 float 抢占', !dot.test('42') && !exp.test('42')],
  ];
  const bads = conds.filter(([, v]) => !v).map(([n]) => n);
  bads.length === 0 ? ok('数字形态矩阵（float 无后缀/指数/后缀、integer、hex）') : bad('数字形态矩阵', bads.join('、'));
}

// ---- 7. 原始字符串零井号 ----
{
  const raw = srcOf(G.strings.patterns[0].match);
  raw.test('r"C:\\path"') && raw.test('r#"a"#')
    ? ok(`原始字符串 r"..." / r#"..."# 双形态`) : bad('原始字符串零井号形态');
}

// ---- 8. 扩展入口语法（node --check 同义）----
{
  try { execFileSync(process.execPath.replace(/(bun|node)$/, 'node'), ['--check', path.join(ROOT, 'extension.js')], { stdio: 'pipe' }); ok('extension.js 语法合法'); }
  catch (e) {
    try { execFileSync('node', ['--check', path.join(ROOT, 'extension.js')], { stdio: 'pipe' }); ok('extension.js 语法合法'); }
    catch (e2) { bad('extension.js 语法', e2.message); }
  }
}

// ---- 9. package.json 命令完整性 ----
{
  const pkg = jsons['package.json'];
  const cmds = pkg.contributes.commands.map((c) => c.command);
  const props = pkg.contributes.configuration?.properties ?? {};
  const need = ['hsl.check', 'hsl.run', 'hsl.emit', 'hsl.compile', 'hsl.targets'];
  const needCfg = ['hsl.dhvTs', 'hsl.bunPath', 'hsl.checkOnSave', 'hsl.outDir', 'hsl.runOutDir', 'hsl.model', 'hsl.maxTurns'];
  const missCmd = need.filter((c) => !cmds.includes(c));
  const missCfg = needCfg.filter((c) => !(c in props));
  missCmd.length === 0 && missCfg.length === 0
    ? ok('全链路命令 check/run/emit/compile/targets + 7 项配置（工具链/运行时/保存检查/产物目录）')
    : bad('package.json 命令/配置', `缺命令 ${missCmd} · 缺配置 ${missCfg}`);
}

const P = createRequire(import.meta.url)('../parsers.js');

// ---- 10. parsers.js 诊断行解析 ----
{
  const sample = [
    'warning[P-6]: scale 声明应出现在含 graph 的入口文件',
    '  --> D:\\ws\\nova\\main.hsl:3:1',
    'error[S-6]: match 不穷尽：Color 缺少变体 Green',
    '  --> /ws/src/agent.hsl:7:10',
    'error[E-0]: 无法解析的模式 "{" (punct) (/tmp/bad.hsl:1:13)',
    'error[S-6]: 旧行尾形态 (C:\\ws\\a.hsl:42:5)',
    'error[E-1]: 某个无位置错误',
    '',
    'dhv-ts check: 4 error(s), 1 warning(s)',
  ].join('\n');
  const diags = P.parseCheckErrors(sample);
  const at = (code, file) => diags.find((e) => e.code === code && e.file === file);
  const w = at('P-6', 'D:\\ws\\nova\\main.hsl');
  const e1 = at('S-6', '/ws/src/agent.hsl');
  const e2 = at('E-0', '/tmp/bad.hsl');
  const e3 = at('S-6', 'C:\\ws\\a.hsl');
  const e4 = diags.find((e) => e.line === 0);
  const conds = [
    ['5 条诊断全部解析（总结行不计）', diags.length === 5],
    ['两行形态：warning 取下一行的位置', w && w.severity === 'warning' && w.line === 3 && w.col === 1],
    ['两行形态：error 取下一行的位置（相对路径原样保留）', e1 && e1.severity === 'error' && e1.line === 7 && e1.col === 10],
    ['单行形态：消息内括号不被截断', e2 && e2.message === '无法解析的模式 "{" (punct)' && e2.line === 1 && e2.col === 13],
    ['单行形态：Windows 盘符路径', e3 && e3.line === 42 && e3.col === 5],
    ['无位置诊断 file="" line=0', e4 && e4.file === '' && e4.code === 'E-1'],
    ['总结行', P.parseCheckSummary(sample)?.errors === 4 && P.parseCheckSummary(sample)?.warnings === 1],
  ];
  const bads = conds.filter(([, v]) => !v).map(([n]) => n);
  bads.length === 0 ? ok('诊断行解析（两行 / 单行 / 警告 / 括号消息 / Windows 盘符 / 无位置 / 总结行）') : bad('诊断行解析', bads.join('、'));
}

// ---- 11. parsers.js targets 注册表 ----
{
  const sample = [
    '后端语言注册表（BNF v1.4 §5.2）—— 32 编程语言 + 6 静态格式',
    '',
    '  Tier 1 · Harness 核心（活体/语句子集翻译优先）',
    '    python        Python        .py   full 活体翻译       native 可执行 · 语法校验:python3',
    '    typescript    TypeScript    .ts   full 活体翻译       native 可执行 · 语法校验:bun-ts',
    '',
    '  Tier 2 · 脚本与动态',
    '    ruby          Ruby          .rb   contract 类型契约   — Struct + case/in 模式匹配（Ruby 2.7+）',
  ].join('\n');
  const targets = P.parseTargets(sample);
  const py = targets.find((t) => t.id === 'python');
  const rb = targets.find((t) => t.id === 'ruby');
  const conds = [
    ['3 个目标', targets.length === 3],
    ['Tier 1 归组', py && py.tier === 1 && py.tierName === 'Harness 核心（活体/语句子集翻译优先）'],
    ['扩展名与能力', py && py.ext === 'py' && py.name === 'Python' && py.note.includes('活体翻译')],
    ['Tier 2 归组', rb && rb.tier === 2],
  ];
  const bads = conds.filter(([, v]) => !v).map(([n]) => n);
  bads.length === 0 ? ok('targets 注册表解析（Tier 分组 · 后端字段）') : bad('targets 解析', bads.join('、'));
}

// ---- 12. parsers.js run 产物摘要（注入式 io 替身） ----
{
  const io = {
    readFile: (p) => {
      if (p.endsWith('run.json')) return JSON.stringify({ ok: true, elapsed_ms: 45, model: 'scripted', events: 16 });
      if (p.endsWith('report.md')) return '# Report\n- verdict: accepted\n- turns: 5';
      throw new Error('ENOENT');
    },
  };
  const s = P.parseRunArtifacts('/tmp/out', io);
  const conds = [
    ['run.json 通道', s.ok === true && s.elapsedMs === 45 && s.model === 'scripted' && s.events === 16],
    ['report 通道', s.verdict === 'accepted' && s.turns === 5 && s.reportPath === '/tmp/out/report.md'],
  ];
  const ioEmpty = { readFile: () => { throw new Error('ENOENT'); } };
  const s2 = P.parseRunArtifacts('/tmp/out', ioEmpty);
  conds.push(['产物缺失全容错（null 字段不抛）', s2.ok === null && s2.verdict === null]);
  const bads = conds.filter(([, v]) => !v).map(([n]) => n);
  bads.length === 0 ? ok('run 产物摘要（双通道 + 容错）') : bad('run 产物摘要', bads.join('、'));
}

// ---- 13. 真实 CLI 回放 ----
// 样例程序与期望落点（行 / 列均 1 基）。改了 checker 的位置口径时这里会先红。
{
  const name = '真实 CLI 回放';
  const mainTs = path.join(REPO, 'toolchain', 'dhv-ts', 'src', 'main.ts');
  // 用 bun 跑：本进程就是 bun 时直接用 process.execPath，否则找 PATH 上的 bun
  const bun = /bun/i.test(path.basename(process.execPath)) ? process.execPath : 'bun';
  if (!existsSync(mainTs)) {
    skip(name, `找不到工具链源 ${path.relative(REPO, mainTs)}（打包后的 vsix 不含测试）`);
  } else {
    const tmp = mkdtempSync(path.join(tmpdir(), 'hsl-ide-validate-'));
    const fixtures = [
      {
        file: 'semantic.hsl',
        src: [
          'enum Color {',
          '    Red,',
          '    Green,',
          '}',
          '',
          'scale = microkernel;',
          '',
          'fn describe(c: Color) -> String {',
          '    match c {',
          '        Color::Red => String::from("red"),',
          '    }',
          '}',
          '',
          'fn main() -> Result<(), String> {',
          '    let unused_binding: i64 = 1;',
          '    println!("{}", describe(Color::Green));',
          '    Ok(())',
          '}',
          '',
        ].join('\n'),
        expect: [
          ['warning', 'P-6', 6, 6],
          ['error', 'S-6', 9, 10],
          ['error', 'S-7', 15, 8],
        ],
        summary: { errors: 2, warnings: 1 },
      },
      {
        file: 'syntax.hsl',
        src: ['fn main() -> Result<(), String> {', '    let x = ;', '    Ok(())', '}', ''].join('\n'),
        expect: [['error', 'E-0', 2, 14]],
        summary: null,
      },
    ];
    let verdict = null; // null = 全部符合；字符串 = 第一处不符的说明
    let outcome = 'done'; // done | skipped
    try {
      for (const fx of fixtures) {
        const abs = path.join(tmp, fx.file);
        writeFileSync(abs, fx.src, 'utf-8');
        // 诊断可能走 stdout（语义诊断）也可能走 stderr（语法诊断）：与 extension.js
        // 一致，两路合并后再解析
        const r = spawnSync(bun, [mainTs, 'check', abs], { encoding: 'utf-8', timeout: 120_000 });
        if (r.error) throw r.error;
        const stdout = String(r.stdout ?? '') + String(r.stderr ?? '');
        const got = P.parseCheckErrors(stdout).map((d) => [d.severity, d.code, d.line, d.col]);
        const want = fx.expect;
        if (JSON.stringify(got) !== JSON.stringify(want)) {
          verdict = `${fx.file}: 期望 ${JSON.stringify(want)}，实得 ${JSON.stringify(got)}\n      CLI 输出：${JSON.stringify(stdout.slice(0, 300))}`;
          break;
        }
        const summary = P.parseCheckSummary(stdout);
        if (JSON.stringify(summary) !== JSON.stringify(fx.summary)) {
          verdict = `${fx.file}: 总结行期望 ${JSON.stringify(fx.summary)}，实得 ${JSON.stringify(summary)}`;
          break;
        }
      }
    } catch (e) {
      outcome = 'error';
      if (e?.code === 'ENOENT') {
        outcome = 'skipped';
        skip(name, `bun 不可用（${e.code}）`);
      } else {
        bad(name, `运行 dhv-ts check 失败：${e?.message ?? e}`);
      }
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
    if (outcome === 'done') verdict === null ? ok(name) : bad(name, verdict);
  }
}

// ---- 14. 工具链候选路径 ----
{
  const tmp = mkdtempSync(path.join(tmpdir(), 'hsl-ide-ext-'));
  try {
    const bundledMain = path.join(tmp, 'dhv-ts', 'src', 'main.ts');
    const flat = P.toolchainCandidates(tmp, undefined, 'auto', {});
    const explicit = P.toolchainCandidates(tmp, '/ws/proj', '/opt/dhv/src/main.ts', { DHV_TS: '/env/main.ts' });
    const bundled = flat.find((c) => c.source === 'vsix 捆绑工具链');
    const conds = [
      ['捆绑副本在扩展目录里面', bundled && bundled.main === bundledMain],
      ['auto + 无环境变量：捆绑副本排第一', flat[0]?.source === 'vsix 捆绑工具链'],
      ['显式配置 > 环境变量 > 捆绑', explicit[0]?.main === '/opt/dhv/src/main.ts' && explicit[1]?.main === '/env/main.ts' && explicit[2]?.source === 'vsix 捆绑工具链'],
      ['工作区候选只在给了工作区根时出现', flat.every((c) => !c.source.startsWith('工作区')) && explicit.some((c) => c.source === '工作区 toolchain/')],
    ];
    const bads = conds.filter(([, v]) => !v).map(([n]) => n);
    bads.length === 0 ? ok('工具链候选路径（捆绑副本位置 / 优先级顺序）') : bad('工具链候选路径', bads.join('、'));
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

// ---- 15. 版本一致 ----
{
  const readVersion = (rel) => JSON.parse(readFileSync(path.join(REPO, rel), 'utf-8')).version;
  const ide = readVersion('ide/package.json');
  const ts = readVersion('toolchain/dhv-ts/package.json');
  ide === ts
    ? ok(`版本一致：ide ${ide} == dhv-ts ${ts}`)
    : bad('版本一致', `ide/package.json=${ide} != toolchain/dhv-ts/package.json=${ts}（vsix 捆绑的就是后者；版本相同 VS Code 不会升级已安装的扩展）`);
}

// ---- 16. 关键字漂移守卫 ----
{
  const name = '关键字漂移守卫';
  const lexerPath = path.join(REPO, 'toolchain', 'dhv-ts', 'src', 'lexer.ts');
  if (!existsSync(lexerPath)) {
    skip(name, '找不到词法器源（打包后的 vsix 不含测试）');
  } else {
    const block = /export const KEYWORDS = new Set\(\[([\s\S]*?)\]\);/.exec(readFileSync(lexerPath, 'utf-8'));
    const keywords = block ? [...block[1].matchAll(/'([a-z_]+)'/g)].map((m) => m[1]) : [];
    const alts = new Set();
    const walk = (node) => {
      if (node && typeof node === 'object') {
        for (const [k, v] of Object.entries(node)) {
          if (typeof v === 'string' && (k === 'match' || k === 'begin' || k === 'end')) {
            for (const grp of v.matchAll(/\(([a-zA-Z_|]+)\)/g)) {
              for (const a of grp[1].split('|')) if (/^[a-z_]+$/.test(a)) alts.add(a);
            }
          }
          walk(v);
        }
      } else if (Array.isArray(node)) node.forEach(walk);
    };
    walk(jsons['syntaxes/hsl.tmLanguage.json']);
    const missing = keywords.filter((k) => !alts.has(k));
    keywords.length > 0 && missing.length === 0
      ? ok(`${name}：词法器 ${keywords.length} 个保留字全部有高亮规则`)
      : bad(name, `没有高亮规则的保留字：${missing.join(', ') || '(词法器关键字表未取到)'}`);
  }
}

console.log(failed === 0
  ? `\nIDE 校验：全部通过${skipped > 0 ? `（${skipped} 项跳过）` : ''}`
  : `\nIDE 校验：${failed} 项失败${skipped > 0 ? `（${skipped} 项跳过）` : ''}`);
process.exit(failed === 0 ? 0 : 1);
