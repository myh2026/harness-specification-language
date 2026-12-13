// ============================================================================
// dhv-ts/src/host.ts — 宿主 API（native 块的 $host 注入面）
// ----------------------------------------------------------------------------
// 运行时 ABI（BNF v1.3 附录 B）：
//   $host.config    运行配置（CLI 参数 + 默认值）
//   $host.llm       大模型网关（z-ai-web-dev-sdk；仅在解释器后端进程内使用）
//   $host.fs        工作区文件系统（路径监狱：所有操作限制在 workspace 内）
//   $host.shell     命令执行（首词白名单 + 单命令守卫 + 超时 + 输出上限）
//   $host.json      JSON 桥（parse/stringify/fields —— fields 把顶层字段字符串化，
//                   以 HashMap<String,String> 形态进入 HSL，保持 BNF 类型纪律）
//   $host.artifacts 运行产物写出（不受工作区监狱限制，写入 --out 目录）
//   $host.events    事件总线（G6：microkernel 观测等价物）
//   $host.fixture   确定性模型剧本（ScriptedModel 的驱动装置）
//   $host.make      结构体/枚举变体构造通道（#L-22 修复 v0.2.56：
//                   native 返回的 plain object 是 foreign 值 —— 字段直通
//                   可用，clone/方法/模式派发全失效；$host.make("Entity",
//                   {...}) 产出带 __struct/__enum 运行时标记的合法值。
//                   实现位于 interp.linkProgram（需结构体注册表），此处
//                   仅登记 ABI 面）
//   $host.log       轨迹日志（stderr）
// ============================================================================

import * as fs from 'node:fs';
import * as path from 'node:path';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

const execFileP = promisify(execFile);

/**
 * 单命令守卫：白名单放行的是「一条命令」，命令串里不得再引入第二条命令或命令替换。
 * 扫描引号外的控制符：; | & 换行 ` $( <( >( —— `echo a; cmd`、`a && b`、`a | b`、
 * `$(...)` 均命中。例外：fd 复制重定向 `2>&1`（数字>&数字）不引入新命令。
 * 此前只看首词，`echo a; <任意命令>` 整条交给 bash -c，第二条命令照常执行。
 * 注意这仍是护栏而非安全边界：白名单内程序自身的任意代码能力（node -e 等）、
 * 文件重定向、cwd 选项都不在本守卫范围内。
 */
export function findShellControlOperator(cmd: string): string | null {
  let quote: string | null = null;
  for (let i = 0; i < cmd.length; i++) {
    const c = cmd[i]!;
    if (quote) {
      // 单引号内反斜杠是字面量；只有双引号内才构成转义
      if (c === '\\' && quote === '"') {
        i++;
        continue;
      }
      if (c === quote) quote = null;
      continue;
    }
    if (c === "'" || c === '"') {
      quote = c;
      continue;
    }
    if (c === '\\') {
      i++;
      continue;
    }
    if (c === '\n') return '\\n';
    if (c === '\r') return '\\r';
    if (c === ';' || c === '|' || c === '`') return c;
    if (c === '&') {
      const next = cmd[i + 1] ?? '';
      // fd 复制重定向 `<fd>>&<fd|->`（2>&1 / 1>&2 / 2>&-）：不引入新命令，放行。
      // 判定看 `&` 前一位的 `>`、再前一位的数字。
      const fdDup =
        cmd[i - 1] === '>' && /\d/.test(cmd[i - 2] ?? '') && (/\d/.test(next) || next === '-');
      if (fdDup) continue;
      return next === '&' ? '&&' : '&';
    }
    if (c === '$' && cmd[i + 1] === '(') return '$(';
    if ((c === '<' || c === '>') && cmd[i + 1] === '(') return `${c}(`;
  }
  return null;
}

export interface HostOptions {
  workspace: string;
  task: string;
  model: string; // deepseek | scripted
  fixturePath?: string;
  temperature: number;
  maxTurns: number;
  maxBashCalls: number;
  maxOutputChars: number;
  allow: string[];
  scale: string;
  outdir: string;
  quiet: boolean;
}

export interface HarnessEvent {
  seq: number;
  ts: string;
  name: string;
  data: unknown;
}

// ----------------------------------------------------------------------------
// Fixture v2（Gauntlet 扩展）：多轨道剧本 + 故障注入计划
// ----------------------------------------------------------------------------
// 兼容 dsh 时代的 { acts, reviews }；新增：
//   tracks: { <name>: string[] }   —— 任意命名轨道（$host.fixture.next("<name>")）
//   faults: FaultSpec[]            —— 在宿主 API 边界注入的确定性故障
// ----------------------------------------------------------------------------
export interface FaultSpec {
  /** 宿主 API 目标：fs.read / fs.write / fs.edit / fs.list / shell.run /
   *  json.parse / json.fields / llm.complete / fixture.next:<track> */
  target: string;
  /** 1 起算的第 N 次调用（默认 1） */
  nth?: number;
  /** error（抛错）/ deny（权限拒绝+事件）/ empty（空返回）/ corrupt（返回值截断）/ slow（延迟） */
  kind: 'error' | 'deny' | 'empty' | 'corrupt' | 'slow';
  message?: string;
  /** slow 延迟毫秒（仅异步目标可用） */
  delayMs?: number;
}

interface FixtureState {
  acts: string[];
  reviews: string[];
  tracks: Map<string, string[]>;
  faults: FaultSpec[];
  actIdx: number;
  reviewIdx: number;
  trackIdx: Map<string, number>;
}

export class Host {
  events: HarnessEvent[] = [];
  private seq = 0;
  private zai: unknown = null;
  private fixture: FixtureState | null = null;
  private faultCounts = new Map<string, number>();
  // 推理型模型预算记忆（v0.2.69，B-24）：本 run 观测到的 reasoning 需求峰值
  // （tokens 估计）。推理型模型（deepseek-flash / DeepSeek-R 系）reasoning 计入
  // max_tokens 预算 —— 首次请求预算不足时 content 空、reasoning 吃满；记忆
  // 峰值后，后续请求 maxTokens 下限自动抬升（观测到的峰值×2 + 4096，cap
  // 32768），同一 run 不再重复踩坑。零外联/SDK/scripted 车道零影响。
  private llmReasoningFloor = 0;
  public api: Record<string, unknown>;

  constructor(public opts: HostOptions) {
    if (opts.fixturePath && fs.existsSync(opts.fixturePath)) {
      const raw = JSON.parse(fs.readFileSync(opts.fixturePath, 'utf-8')) as {
        acts?: string[];
        reviews?: string[];
        tracks?: Record<string, string[]>;
        faults?: FaultSpec[];
      };
      this.fixture = {
        acts: raw.acts ?? [],
        reviews: raw.reviews ?? [],
        tracks: new Map(Object.entries(raw.tracks ?? {})),
        faults: raw.faults ?? [],
        actIdx: 0,
        reviewIdx: 0,
        trackIdx: new Map(),
      };
      this.validateFaults();
    }
    this.api = {
      config: {
        model: opts.model,
        workspace: opts.workspace,
        task: opts.task,
        temperature: opts.temperature,
        maxTurns: opts.maxTurns,
        maxBashCalls: opts.maxBashCalls,
        maxOutputChars: opts.maxOutputChars,
        allow: opts.allow,
        scale: opts.scale,
        outdir: opts.outdir,
      },
      llm: {
        complete: async (req: {
          messages: { role: string; content: string }[];
          temperature?: number;
          maxTokens?: number;
          /** v0.2.59：逐调用思考量覆盖（"off"/"disabled"/"low"/"medium"/"high"）——
           * 缺省回落 DHV_LLM_THINKING 环境变量，再缺省不发送（服务商默认）。
           * 调用侧退避升级用（如 ORG model.hsl 在 finish_reason=length 空返回
           * 后关思考重试），非工具链层隐式重试。 */
          thinking?: string;
          /** v0.2.61：流式输出（仅网关车道）—— SSE 分块增量落盘
           * <outdir>/llm-stream.jsonl（reasoning/content 双通道），返回值
           * 仍为完整正文（HSL 语义不变）；观测面（CLI/TUI/Web/chat）尾随
           * 该文件即可逐 token 渲染。track 仅用于事件归因。 */
          stream?: boolean;
          track?: string;
        }): Promise<string> => this.withFaultsAsync('llm.complete', () => this.llmComplete(req)),
      },
      fs: {
        read: (p: string): string => this.withFaultsSync('fs.read', () => this.fsRead(p)),
        write: (p: string, content: string): number =>
          this.withFaultsSync('fs.write', () => this.fsWrite(p, content)),
        edit: (p: string, oldText: string, newText: string): { ok: boolean; error?: string } =>
          this.withFaultsSync('fs.edit', () => this.fsEdit(p, oldText, newText)),
        // v0.2.60：depth 可选（默认 8，上限 32）—— 此前两层硬编码，深层文件
        // 对 harness 静默不可见且无法配置（静默截断陷阱）。
        list: (dir?: string, depth?: number): string =>
          this.withFaultsSync('fs.list', () => this.fsList(dir ?? '.', depth)),
      },
      shell: {
        run: async (cmd: string, o?: { cwd?: string; timeoutMs?: number }) =>
          this.withFaultsAsync('shell.run', () => this.shellRun(cmd, o)),
      },
      dhv: {
        // 嵌入执行面：无 bun 环境（如 ORG 单二进制）下嵌套 check / run 的进程内兜底。
        // 语义与子进程版一致（ fresh loadProgram → 状态隔离；输出合并为 ShellFlat 形态），
        // 差别仅在于不经过 bash —— 供 HSL 侧 shell_exec 的等价替代。
        check: async (file: string) => this.withFaultsAsync('dhv.check', () => this.dhvCheck(file)),
        run: async (args: string[]) =>
          this.withFaultsAsync('dhv.run', () => this.dhvRunInproc(args)),
      },
      json: {
        parse: (s: string): unknown => this.withFaultsSync('json.parse', () => JSON.parse(s)),
        stringify: (v: unknown): string => JSON.stringify(v, null, 2),
        fields: (s: string): Map<string, string> =>
          this.withFaultsSync('json.fields', () => this.jsonFields(s)),
      },
      artifacts: {
        write: (name: string, content: string): string => this.artifactWrite(name, content),
      },
      events: {
        emit: (name: string, data: unknown): void => this.emit(name, data),
      },
      fixture: {
        next: async (track: string): Promise<string> => this.fixtureNext(track),
        left: (track: string): number => this.fixtureLeft(track),
        nextAct: async (): Promise<string> => {
          if (!this.fixture) throw new Error('fixture 未配置（--fixture）');
          const i = this.fixture.actIdx++;
          if (i >= this.fixture.acts.length)
            throw new Error(`fixture acts 已耗尽（${this.fixture.acts.length} 条）`);
          return this.fixture.acts[i]!;
        },
        nextReview: async (): Promise<string> => {
          if (!this.fixture) throw new Error('fixture 未配置（--fixture）');
          const i = this.fixture.reviewIdx++;
          // v0.2.60：耗尽抛错（与 nextAct / fixture.next(track) 同口径）——
          // 此前静默返回 {"verdict":"accept"}：审查判定是验收闸门的证据源，
          // 缺省伪造 accept = 闸门静默失效（「可观测不静默」纪律，同
          // shift-overflow / 空 content 可诊断化一族）。需要恒 accept 的剧本
          // 请在 reviews 里显式写足条目。
          if (i >= this.fixture.reviews.length) {
            throw new Error(
              `fixture reviews 已耗尽（${this.fixture.reviews.length} 条）—— 审查判定不可静默伪造（accept 不是安全缺省；需要恒 accept 请显式写足剧本条目）`,
            );
          }
          return this.fixture.reviews[i]!;
        },
        actsLeft: (): number => (this.fixture ? this.fixture.acts.length - this.fixture.actIdx : 0),
      },
      log: (...args: unknown[]): void => {
        if (!this.opts.quiet) {
          process.stderr.write(
            args.map((a) => (typeof a === 'string' ? a : JSON.stringify(a))).join(' ') + '\n',
          );
        }
      },
      env: {
        get: (name: string): string | undefined => process.env[name],
      },
    };
  }

  emit(name: string, data: unknown): void {
    this.events.push({ seq: this.seq++, ts: new Date().toISOString(), name, data });
  }

  // --------------------------------------------------------------------------
  // 故障注入（Gauntlet v2）：宿主 API 边界的确定性故障闸门。
  // 每个 (target, nth) 只触发一次；触发即发 fault_injected 事件（可观测）。
  // 同步 API 走 withFaultsSync（slow 不可用于同步目标——构造期校验剔除）。
  // --------------------------------------------------------------------------
  private faultPlan(): FaultSpec[] {
    return this.fixture?.faults ?? [];
  }

  /** 构造期校验：剔除不合法的故障规格（同步目标上的 slow / 未知 kind）。 */
  private validateFaults(): void {
    const SYNC_TARGETS = new Set([
      'fs.read',
      'fs.write',
      'fs.edit',
      'fs.list',
      'json.parse',
      'json.fields',
    ]);
    this.fixture!.faults = this.fixture!.faults.filter((f) => {
      if (f.kind === 'slow' && SYNC_TARGETS.has(f.target)) {
        this.emit('fault_rejected', {
          target: f.target,
          reason: 'slow 只适用于异步目标（shell.run / llm.complete / fixture.next）',
        });
        return false;
      }
      return true;
    });
  }

  private matchFault(target: string): FaultSpec | null {
    const n = (this.faultCounts.get(target) ?? 0) + 1;
    this.faultCounts.set(target, n);
    const spec = this.faultPlan().find((f) => f.target === target && (f.nth ?? 1) === n);
    return spec ?? null;
  }

  private withFaultsSync<T>(target: string, real: () => T): T {
    const spec = this.matchFault(target);
    if (!spec) return real();
    this.emit('fault_injected', {
      target,
      nth: spec.nth ?? 1,
      kind: spec.kind,
      message: spec.message ?? '',
    });
    if (spec.kind === 'error' || spec.kind === 'deny') {
      if (spec.kind === 'deny') {
        this.emit('capability_denied', {
          target,
          reason: spec.message ?? `fault(deny): ${target}`,
        });
      }
      throw new Error(spec.message ?? `fault(${spec.kind}): ${target}`);
    }
    const v = real();
    if (spec.kind === 'empty') {
      if (v instanceof Map) return new Map() as unknown as T;
      if (typeof v === 'string') return '' as unknown as T;
      if (typeof v === 'number') return 0 as unknown as T;
      return undefined as unknown as T;
    }
    if (spec.kind === 'corrupt') {
      if (typeof v === 'string') {
        const keep = Math.max(0, Math.floor(v.length / 2));
        return (v.slice(0, keep) + '\n[fault:corrupt]') as unknown as T;
      }
      if (v instanceof Map) {
        v.clear();
        return v;
      }
    }
    return v;
  }

  private async withFaultsAsync<T>(target: string, real: () => T | Promise<T>): Promise<T> {
    const spec = this.matchFault(target);
    if (!spec) return await real();
    this.emit('fault_injected', {
      target,
      nth: spec.nth ?? 1,
      kind: spec.kind,
      message: spec.message ?? '',
    });
    if (spec.kind === 'error' || spec.kind === 'deny') {
      if (spec.kind === 'deny') {
        this.emit('capability_denied', {
          target,
          reason: spec.message ?? `fault(deny): ${target}`,
        });
      }
      throw new Error(spec.message ?? `fault(${spec.kind}): ${target}`);
    }
    if (spec.kind === 'slow') {
      await new Promise((r) => setTimeout(r, spec.delayMs ?? 100));
      return await real();
    }
    const v = await real();
    if (spec.kind === 'empty') {
      if (typeof v === 'string') return '' as unknown as T;
      if (typeof v === 'object' && v !== null && 'ok' in (v as object)) {
        return {
          ok: false,
          code: 0,
          stdout: '',
          stderr: spec.message ?? '[fault:empty]',
        } as unknown as T;
      }
      return undefined as unknown as T;
    }
    if (spec.kind === 'corrupt') {
      if (typeof v === 'string') {
        const keep = Math.max(0, Math.floor(v.length / 2));
        return (v.slice(0, keep) + '\n[fault:corrupt]') as unknown as T;
      }
      if (typeof v === 'object' && v !== null && 'stdout' in (v as object)) {
        const r = v as unknown as { ok: boolean; code: number; stdout: string; stderr: string };
        return {
          ok: r.ok,
          code: r.code,
          stdout: r.stdout.slice(0, Math.floor(r.stdout.length / 2)) + '\n[fault:corrupt]',
          stderr: r.stderr,
        } as unknown as T;
      }
    }
    return v;
  }

  // ---- 多轨道剧本（Fixture v2） ----
  private async fixtureNext(track: string): Promise<string> {
    const target = `fixture.next:${track}`;
    const spec = this.matchFault(target);
    const consume = (): string => {
      if (!this.fixture) throw new Error('fixture 未配置（--fixture）');
      const list = this.fixture.tracks.get(track);
      if (!list)
        throw new Error(
          `fixture 轨道 "${track}" 不存在（可用：${[...this.fixture.tracks.keys()].join(', ') || '无'}）`,
        );
      const i = this.fixture.trackIdx.get(track) ?? 0;
      this.fixture.trackIdx.set(track, i + 1);
      if (i >= list.length) throw new Error(`fixture 轨道 "${track}" 已耗尽（${list.length} 条）`);
      return list[i]!;
    };
    if (!spec) return consume();
    this.emit('fault_injected', {
      target,
      nth: spec.nth ?? 1,
      kind: spec.kind,
      message: spec.message ?? '',
    });
    if (spec.kind === 'error' || spec.kind === 'deny') {
      if (spec.kind === 'deny') {
        this.emit('capability_denied', {
          target,
          reason: spec.message ?? `fault(deny): ${target}`,
        });
      }
      throw new Error(spec.message ?? `fixture 轨道 ${track} 故障：${spec.kind}`);
    }
    if (spec.kind === 'slow') {
      await new Promise((r) => setTimeout(r, spec.delayMs ?? 100));
      return consume();
    }
    const v = consume();
    if (spec.kind === 'empty') return '';
    if (spec.kind === 'corrupt') {
      const keep = Math.max(0, Math.floor(v.length / 2));
      return v.slice(0, keep) + '\n[fault:corrupt]';
    }
    return v;
  }

  private fixtureLeft(track: string): number {
    if (!this.fixture) return 0;
    const list = this.fixture.tracks.get(track);
    if (!list) return 0;
    return list.length - (this.fixture.trackIdx.get(track) ?? 0);
  }

  // ---- 路径监狱 ----
  private jail(p: string): string {
    const resolved = path.resolve(this.opts.workspace, p);
    const ws = path.resolve(this.opts.workspace);
    if (resolved !== ws && !resolved.startsWith(ws + path.sep)) {
      throw new Error(`路径越界（capability 违规）：${p} 逃出工作区 ${ws}`);
    }
    // v0.2.60：symlink 实解析。path.resolve 只是词法归一 —— workspace 内一个
    // 指向外部的符号链即可把 read/write/edit/list 送到监狱外（实测穿越：
    // ws/etclink -> /etc 后 fs.read("etclink/hostname") 直达；write 同理可
    // 在监狱外落盘）。规则：已存在路径经 realpathSync 归一后必须仍在
    // （realpath 后的）工作区内；写入不存在的路径则解析最近存在祖先 ——
    // 父目录可能恰是指向外部的符号链，walk-up 到第一个存在节点再实解析。
    // tail 成分（不存在的新名字）不可能是符号链，落在已验证祖先内即安全。
    if (!fs.existsSync(ws)) return resolved; // ws 未建（首写 mkdir 场景）：无从穿越
    const realWs = fs.realpathSync(ws);
    let probe = resolved;
    while (!fs.existsSync(probe) && probe !== path.dirname(probe)) {
      probe = path.dirname(probe);
    }
    const realProbe = fs.realpathSync(probe); // probe 必存在（词法包含保证最坏停在 ws）
    if (realProbe !== realWs && !realProbe.startsWith(realWs + path.sep)) {
      throw new Error(
        `路径越界（capability 违规·symlink）：${p} 经符号链逃出工作区 ${ws}（实解析 ${realProbe}）`,
      );
    }
    return resolved;
  }

  private fsRead(p: string): string {
    const abs = this.jail(p);
    if (!fs.existsSync(abs)) throw new Error(`文件不存在：${p}`);
    const stat = fs.statSync(abs);
    if (stat.size > 2 * 1024 * 1024) throw new Error(`文件过大（${stat.size} 字节）：${p}`);
    return fs.readFileSync(abs, 'utf-8');
  }

  private fsWrite(p: string, content: string): number {
    const abs = this.jail(p);
    fs.mkdirSync(path.dirname(abs), { recursive: true });
    fs.writeFileSync(abs, content, 'utf-8');
    return content.length;
  }

  private fsEdit(p: string, oldText: string, newText: string): { ok: boolean; error?: string } {
    const abs = this.jail(p);
    if (!fs.existsSync(abs)) return { ok: false, error: `文件不存在：${p}` };
    const src = fs.readFileSync(abs, 'utf-8');
    const count = src.split(oldText).length - 1;
    if (count === 0) {
      // CRLF 容忍（Windows 宿主实测：git autocrlf 使工作区文件为 \r\n，而
      // 剧本/fixture 的 old_text 通常是 LF → 精确匹配静默失败）。归一化重试：
      // 按 LF 匹配替换，写回保持原文件主导行尾风格（CRLF 文件不被迫整体转 LF）。
      const crlf = (src.match(/\r\n/g) ?? []).length;
      const lf = (src.match(/(?<!\r)\n/g) ?? []).length;
      if (crlf > 0) {
        const norm = src.replace(/\r\n/g, '\n');
        const n = norm.split(oldText).length - 1;
        if (n === 1) {
          const patched = norm.replace(oldText, newText);
          fs.writeFileSync(abs, crlf >= lf ? patched.replace(/\n/g, '\r\n') : patched, 'utf-8');
          return { ok: true };
        }
        if (n > 1) return { ok: false, error: `old_text 非唯一（CRLF 归一化后 ${n} 处）` };
      }
      return { ok: false, error: `old_text 未找到（0 处）` };
    }
    if (count > 1) return { ok: false, error: `old_text 非唯一（${count} 处）` };
    fs.writeFileSync(abs, src.replace(oldText, newText), 'utf-8');
    return { ok: true };
  }

  private fsList(dir: string, depth?: number): string {
    const abs = this.jail(dir);
    // v0.2.60：深度默认 8（原硬编码 2：第 3 层起目录仅出条目不展开，深层
    // 文件静默不可见）；上限 32 防失控；非有限/越界值钳制并警告可观测。
    const FS_LIST_DEFAULT_DEPTH = 8;
    const FS_LIST_MAX_DEPTH = 32;
    const FS_LIST_MAX_ENTRIES = 20_000; // 超大树（如 node_modules）截断可观测
    let maxDepth = FS_LIST_DEFAULT_DEPTH;
    if (depth !== undefined) {
      if (!Number.isFinite(depth) || depth < 1 || depth > FS_LIST_MAX_DEPTH) {
        const clamped = Math.max(
          1,
          Math.min(FS_LIST_MAX_DEPTH, Math.trunc(Number(depth) || FS_LIST_DEFAULT_DEPTH)),
        );
        this.emit('fs_list_depth_clamped', { requested: depth, applied: clamped });
        maxDepth = clamped;
      } else {
        maxDepth = Math.trunc(depth);
      }
    }
    let truncated = false;
    const walk = (d: string, prefix: string, depthLeft: number): string[] => {
      const out: string[] = [];
      if (depthLeft <= 0) return out;
      for (const e of fs
        .readdirSync(d, { withFileTypes: true })
        .sort((a, b) => a.name.localeCompare(b.name))) {
        if (out.length + 1 > FS_LIST_MAX_ENTRIES) {
          truncated = true;
          return out;
        }
        const rel = prefix ? `${prefix}/${e.name}` : e.name;
        if (e.isDirectory()) {
          out.push(`${rel}/`);
          out.push(...walk(path.join(d, e.name), rel, depthLeft - 1));
          if (truncated) return out;
        } else {
          out.push(rel);
        }
      }
      return out;
    };
    if (!fs.existsSync(abs)) throw new Error(`目录不存在：${dir}`);
    const entries = walk(abs, '', maxDepth);
    if (truncated) entries.push(`... [fs.list 截断：超过 ${FS_LIST_MAX_ENTRIES} 条]`);
    return entries.join('\n');
  }

  private async shellRun(
    cmd: string,
    o?: { cwd?: string; timeoutMs?: number },
  ): Promise<{ ok: boolean; code: number; stdout: string; stderr: string }> {
    const first = cmd.trim().split(/\s+/)[0] ?? '';
    if (!this.opts.allow.includes(first)) {
      this.emit('capability_denied', {
        command: cmd,
        reason: `首词 "${first}" 不在白名单 [${this.opts.allow.join(', ')}]`,
      });
      return {
        ok: false,
        code: 126,
        stdout: '',
        stderr: `命令被安全策略拒绝："${first}" 不在白名单`,
      };
    }
    const control = findShellControlOperator(cmd);
    if (control) {
      const reason = `命令含 shell 控制符 "${control}" —— 白名单只放行单条命令（; | & 换行 命令替换均拒绝）`;
      this.emit('capability_denied', { command: cmd, reason });
      return { ok: false, code: 126, stdout: '', stderr: `命令被安全策略拒绝：${reason}` };
    }
    const cwd = o?.cwd
      ? path.resolve(this.opts.workspace, o.cwd)
      : path.resolve(this.opts.workspace);
    try {
      const { stdout, stderr } = await execFileP('bash', ['-c', cmd], {
        cwd,
        timeout: o?.timeoutMs ?? 60_000,
        maxBuffer: 8 * 1024 * 1024,
      });
      return { ok: true, code: 0, stdout, stderr };
    } catch (err) {
      const e = err as { code?: number; stdout?: string; stderr?: string; killed?: boolean };
      return {
        ok: false,
        code: e.code ?? 1,
        stdout: e.stdout ?? '',
        stderr: (e.killed ? '进程超时被终止\n' : '') + (e.stderr ?? ''),
      };
    }
  }

  // ---- 嵌入执行面（$host.dhv.*）----
  // 无 bun 环境下嵌套 check / run 的进程内兜底：懒加载 main.ts 的 cliMain，
  // 临时接管 stdout/stderr 捕获输出，恢复后返回。fresh loadProgram 保证状态隔离。

  private async captureCli(
    args: string[],
  ): Promise<{ code: number; stdout: string; stderr: string }> {
    // 懒加载（函数体内 import，规避 main.ts ↔ host.ts 的静态循环）
    const mod = (await import('./main.ts')) as { cliMain: (argv: string[]) => Promise<number> };
    // 接管 / 恢复共用同一个槽位类型：保存的是绑定后的原方法（运行期签名带 Node 重载，
    // 与 `(c: unknown) => boolean` 槽位不兼容，经 unknown 落到槽位类型上恢复）
    type WriteSlot = { write: (c: unknown) => boolean };
    const savedOut = process.stdout.write.bind(process.stdout) as unknown as WriteSlot['write'];
    const savedErr = process.stderr.write.bind(process.stderr) as unknown as WriteSlot['write'];
    const savedLog = {
      log: console.log,
      error: console.error,
      warn: console.warn,
      info: console.info,
    };
    let stdout = '';
    let stderr = '';
    (process.stdout as unknown as WriteSlot).write = (c: unknown) => {
      stdout += typeof c === 'string' ? c : String(c);
      return true;
    };
    (process.stderr as unknown as WriteSlot).write = (c: unknown) => {
      stderr += typeof c === 'string' ? c : String(c);
      return true;
    };
    console.log = (...a: unknown[]) => {
      stdout += a.map(String).join(' ') + '\n';
    };
    console.error = (...a: unknown[]) => {
      stderr += a.map(String).join(' ') + '\n';
    };
    console.warn = console.error;
    console.info = console.log;
    try {
      const code = await mod.cliMain(args);
      return { code, stdout, stderr };
    } finally {
      (process.stdout as unknown as WriteSlot).write = savedOut;
      (process.stderr as unknown as WriteSlot).write = savedErr;
      console.log = savedLog.log;
      console.error = savedLog.error;
      console.warn = savedLog.warn;
      console.info = savedLog.info;
    }
  }

  private async dhvCheck(file: string): Promise<{ ok: boolean; output: string }> {
    const abs = path.isAbsolute(file) ? file : path.resolve(this.opts.workspace, file);
    const r = await this.captureCli(['check', abs]);
    return { ok: r.code === 0, output: (r.stdout + r.stderr).trim() };
  }

  private async dhvRunInproc(
    args: string[],
  ): Promise<{ ok: boolean; code: number; stdout: string; stderr: string }> {
    const r = await this.captureCli(args);
    return { ok: r.code === 0, code: r.code, stdout: r.stdout, stderr: r.stderr };
  }

  private jsonFields(s: string): Map<string, string> {
    // IO 卫生：剥离模型常见的 markdown 围栏（```json ... ```）
    let t = s.trim();
    if (t.startsWith('```')) {
      t = t
        .replace(/^```[a-zA-Z]*\s*/, '')
        .replace(/```\s*$/, '')
        .trim();
    }
    const m = new Map<string, string>();
    const parsed = JSON.parse(t) as Record<string, unknown>;
    for (const [k, v] of Object.entries(parsed)) {
      if (v === null || v === undefined) m.set(k, '');
      else if (typeof v === 'object') m.set(k, JSON.stringify(v));
      else m.set(k, String(v));
    }
    return m;
  }

  private artifactWrite(name: string, content: string): string {
    const abs = path.resolve(this.opts.outdir, name);
    fs.mkdirSync(path.dirname(abs), { recursive: true });
    fs.writeFileSync(abs, content, 'utf-8');
    return abs;
  }

  private async llmComplete(req: {
    messages: { role: string; content: string }[];
    temperature?: number;
    maxTokens?: number;
    thinking?: string;
    stream?: boolean;
    track?: string;
  }): Promise<string> {
    // LLM 网关路由（v0.2.58，自 ORG vendored 副本上游化）：DHV_LLM_GATEWAY 指向
    // OpenAI 兼容端点（如 <base>/v1 形态）时走 HTTP —— 独立部署无需本机安装
    // z-ai-web-dev-sdk，多 Agent 共享同一底座/限流桶；缺省直连 z-ai-web-dev-sdk
    // （行为不变）。
    // v0.2.61：req.stream（仅网关车道）→ SSE 流式 —— 增量落盘 llm-stream.jsonl
    // 供观测面（CLI 引擎泵 / chat REPL / Web SSE / TUI）尾随渲染；返回值仍为
    // 完整正文，HSL 语义零变化（观测增强，非语义变更）。
    const gateway = (process.env.DHV_LLM_GATEWAY || '').replace(/\/+$/, '');
    if (gateway) {
      // 推理预算记忆（v0.2.69）：观测峰值抬升后续请求预算下限
      const boosted = this.reasoningBoosted(req);
      try {
        return await (req.stream
          ? this.llmViaGatewayStream(gateway, boosted)
          : this.llmViaGateway(gateway, boosted));
      } catch (e) {
        // 空补全升档重试（B-24）：推理耗尽型（finish_reason=length 或
        // reasoning_chars>0）→ 按观测需求升档重试一次；仍空或非预算型 → 原样抛
        const bumped = this.retryWithReasoningBudget(boosted, e);
        if (!bumped) throw e;
        return await (req.stream
          ? this.llmViaGatewayStream(gateway, bumped)
          : this.llmViaGateway(gateway, bumped));
      }
    }
    // 零外联开关（v0.4.17）：DHV_LLM_DISABLE_SDK=1 时禁用 SDK 直连车道，
    // 显式抛错 —— CI / 离线环境可机械保证「测试零外联」（org 的 scripted
    // 剧本哲学：确定性、可复现、不外联）；此前只能靠「环境恰好没装 SDK」
    // 这个偶然前提，装了 SDK 的机器上负例测试反而假阴（实测踩坑）。
    if ((process.env.DHV_LLM_DISABLE_SDK || '').trim() === '1') {
      throw new Error(
        'llm: SDK 车道已禁用（DHV_LLM_DISABLE_SDK=1，零外联模式）—— scripted 剧本车道或显式网关（DHV_LLM_GATEWAY）二选一',
      );
    }

    const mod: any = await import('z-ai-web-dev-sdk');
    const ZAICtor: { create: () => Promise<any> } = mod.default ?? mod;
    this.zai ??= await ZAICtor.create();
    const zai = this.zai as {
      chat: {
        completions: {
          create: (r: unknown) => Promise<{ choices?: { message?: { content?: string } }[] }>;
        };
      };
    };
    const completion = await zai.chat.completions.create({
      messages: req.messages,
      temperature: req.temperature ?? 0.2,
      max_tokens: req.maxTokens ?? 1024,
      thinking: { type: 'disabled' },
    });
    const content = completion.choices?.[0]?.message?.content ?? '';
    return content;
  }

  // ---- 推理型模型预算适配（v0.2.69，B-24） ---------------------------------
  // 背景（2026-09-19 deepseek-flash 真实车道实测）：工具环任务触发长思考，
  // completion_tokens=8191 全部是 reasoning_tokens，content 零字符 —— 流被
  // 长度截断，用户看到 empty completion 硬错误。修复哲学（多重优雅降级）：
  //   ① 观测：两网关车道把 reasoning 需求（成功与失败路径）回报给 Host；
  //   ② 记忆：llmReasoningFloor 抬升后续请求的 maxTokens 下限；
  //   ③ 重试：空补全且推理耗尽型 → 按观测需求升档重试一次（cap 32768）；
  //   ④ 诚实：升档后仍空（真不是预算问题）→ 原样抛可诊断错误。
  /** 观测回报：reasoning 需求峰值（tokens 口径）更新记忆。 */
  private noteReasoningFloor(tokens: number): void {
    if (Number.isFinite(tokens) && tokens > this.llmReasoningFloor)
      this.llmReasoningFloor = Math.ceil(tokens);
  }

  /** 预算抬升：记忆峰值 > 当前请求预算时抬到 min(峰值×2+4096, 32768)。 */
  private reasoningBoosted<T extends { maxTokens?: number }>(req: T): T {
    if (this.llmReasoningFloor <= 0) return req;
    const want = Math.min(this.llmReasoningFloor * 2 + 4096, 32768);
    if ((req.maxTokens ?? 1024) >= want) return req;
    return { ...req, maxTokens: want };
  }

  /** 空补全升档重试决策：推理耗尽型返回升档后的请求，否则 null（不重试）。 */
  private retryWithReasoningBudget<T extends { maxTokens?: number }>(req: T, e: unknown): T | null {
    const msg = String((e as { message?: unknown })?.message ?? e);
    const isLength = msg.includes('finish_reason=length');
    const reasoningChars = Number((msg.match(/reasoning_chars=(\d+)/) || [])[1] || 0);
    const reasoningTokens = Number((msg.match(/"reasoning_tokens":(\d+)/) || [])[1] || 0);
    const completionTokens = Number((msg.match(/"completion_tokens":(\d+)/) || [])[1] || 0);
    // 字符→token 粗估（中英混合 ~3 字符/token，启发式即可：这是下限抬升不是精确计费）
    const observed = Math.max(reasoningTokens, Math.ceil(reasoningChars / 3), 0);
    if (!isLength && observed <= 0) return null;
    const need = Math.max(observed, completionTokens);
    if (need <= 0) return null;
    this.noteReasoningFloor(need);
    const want = Math.min(need * 2 + 4096, 32768);
    if ((req.maxTokens ?? 1024) >= want) return null; // 预算已够还空 —— 不是预算问题，诚实抛
    return { ...req, maxTokens: want };
  }

  /**
   * OpenAI 兼容网关路径（DHV_LLM_GATEWAY 指向 <base>/v1 形态端点）。
   * v0.2.59：直连 OpenAI 兼容服务商（DeepSeek / OpenRouter / vLLM …）补齐
   * 鉴权与模型路由 —— DHV_LLM_API_KEY（Bearer 头）/ DHV_LLM_MODEL（请求体
   * model 字段）；自持鉴权的内网网关两者缺省时行为不变。429/瞬断退避仍由
   * 调用侧负责（ORG providers/model.hsl 有界重试）；此处只做平凡调用与
   * 错误传播，另加 DHV_LLM_TIMEOUT_MS 超时保护（默认 180s，显式 0 关闭）。
   * 推理型模型（deepseek-flash / R1 等）reasoning 计入 max_tokens 预算 ——
   * 吃满时 content 空、finish_reason=length；空 content 抛错带 finish_reason
   * 与 usage（可诊断），DHV_LLM_THINKING=off 可关思考（low/medium/high 调
   * reasoning_effort，实测 DeepSeek 两者均支持）。
   */
  private async llmViaGateway(
    gateway: string,
    req: {
      messages: { role: string; content: string }[];
      temperature?: number;
      maxTokens?: number;
      thinking?: string;
    },
  ): Promise<string> {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    const apiKey = process.env.DHV_LLM_API_KEY || '';
    if (apiKey) headers.Authorization = `Bearer ${apiKey}`;
    const body: Record<string, unknown> = {
      messages: req.messages,
      temperature: req.temperature ?? 0.2,
      max_tokens: req.maxTokens ?? 1024,
    };
    const model = process.env.DHV_LLM_MODEL || '';
    if (model) body.model = model;
    const thinking = (req.thinking ?? process.env.DHV_LLM_THINKING ?? '').trim().toLowerCase();
    if (thinking === 'off' || thinking === 'disabled') body.thinking = { type: 'disabled' };
    else if (thinking === 'low' || thinking === 'medium' || thinking === 'high')
      body.reasoning_effort = thinking;
    const envTimeout = (process.env.DHV_LLM_TIMEOUT_MS ?? '').trim();
    let timeoutMs = 180000;
    if (envTimeout !== '') {
      const n = Number(envTimeout);
      if (Number.isFinite(n) && n >= 0) timeoutMs = n;
    }
    // v0.2.59：AbortController + 手动清理（不用 AbortSignal.timeout）—— 实测
    // Bun 的 fetch 完成路径与 timeout 信号交互可丢延续（响应已达但 await 不
    // 恢复，进程 park 在 sigsuspend 空事件循环）；且每调用泄漏一个 180s
    // timer。显式 controller + finally 清理两头都干净。
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (timeoutMs > 0) timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const res = await fetch(`${gateway}/chat/completions`, {
        method: 'POST',
        headers,
        body: JSON.stringify(body),
        signal: controller.signal,
      });
      if (!res.ok) {
        const text = await res.text().catch(() => '');
        throw new Error(`LLM gateway ${res.status}: ${text.slice(0, 200)}`);
      }
      const data = (await res.json()) as {
        choices?: { finish_reason?: string; message?: { content?: string } }[];
        usage?: Record<string, unknown>;
      };
      const content = data.choices?.[0]?.message?.content ?? '';
      // 观测回报（v0.2.69）：成功路径的 reasoning 需求也计入记忆 —— 首次大
      // 预算成功的请求，使后续请求保持抬升后的下限（不至于每轮重踩）
      const usageReasoning = Number(
        (data.usage as { completion_tokens_details?: { reasoning_tokens?: number } } | undefined)
          ?.completion_tokens_details?.reasoning_tokens ?? 0,
      );
      if (usageReasoning > 0) this.noteReasoningFloor(usageReasoning);
      if (content === '') {
        // 空内容的可诊断化（v0.2.59）：推理型模型 reasoning 吃满 max_tokens 时
        // content 空、finish_reason=length —— 此前表现为无信息的 "empty
        // completion"。带上 finish_reason/usage 抛出，调用侧重试/换参有据可依。
        const finish = data.choices?.[0]?.finish_reason ?? 'unknown';
        const usage = data.usage ? JSON.stringify(data.usage) : 'n/a';
        throw new Error(`empty completion (finish_reason=${finish}, usage=${usage})`);
      }
      return content;
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  // ---- 运行收尾：写事件流 ----
  flushArtifacts(): void {
    const abs = path.resolve(this.opts.outdir, 'events.jsonl');
    fs.mkdirSync(path.dirname(abs), { recursive: true });
    fs.writeFileSync(abs, this.events.map((e) => JSON.stringify(e)).join('\n') + '\n', 'utf-8');
  }

  /**
   * 流式增量落盘（v0.2.61）：append-only llm-stream.jsonl —— 每行一个增量
   * {ts, track, kind: "reasoning"|"content", delta}。观测面（ORG 引擎泵 /
   * chat REPL / Web SSE / TUI）以行级尾随即可逐 token 渲染；fs.appendFileSync
   * 行级原子，崩溃时已落盘增量不丢。落盘失败静默降级（观测面退回无流式，
   * 主路径完整返回不受影响）。
   */
  private llmStreamAppend(
    track: string,
    kind: 'reasoning' | 'content' | 'reset',
    delta: string,
  ): void {
    if (delta.length === 0 && kind !== 'reset') return; // reset 标记允许空 delta
    try {
      const abs = path.resolve(this.opts.outdir, 'llm-stream.jsonl');
      fs.mkdirSync(path.dirname(abs), { recursive: true });
      fs.appendFileSync(
        abs,
        JSON.stringify({ ts: new Date().toISOString(), track, kind, delta }) + '\n',
        'utf-8',
      );
    } catch {
      // 观测面降级，不炸调用
    }
  }

  /**
   * OpenAI 兼容网关 · 流式车道（v0.2.61）：POST stream:true → SSE 逐块解析。
   * reasoning_content 与 content 双通道分别归因（推理型模型思考/正文分离，
   * DeepSeek 实测）；每块立即 llmStreamAppend（行级原子，观测面自会节流
   * 渲染）。返回完整正文；尾包带 usage 时发 llm_stream_done 事件（chars /
   * reasoning_chars / elapsed_ms 可观测）。鉴权/模型路由/超时/thinking 参数
   * 与非流式车道同构（请求体组装逻辑共享同一份）。空正文抛错带诊断面
   * （finish_reason=stream + reasoning_chars —— 推理吃满预算场景可归因）。
   */
  private async llmViaGatewayStream(
    gateway: string,
    req: {
      messages: { role: string; content: string }[];
      temperature?: number;
      maxTokens?: number;
      thinking?: string;
      track?: string;
    },
  ): Promise<string> {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    const apiKey = process.env.DHV_LLM_API_KEY || '';
    if (apiKey) headers.Authorization = `Bearer ${apiKey}`;
    const body: Record<string, unknown> = {
      messages: req.messages,
      temperature: req.temperature ?? 0.2,
      max_tokens: req.maxTokens ?? 1024,
      stream: true,
    };
    const model = process.env.DHV_LLM_MODEL || '';
    if (model) body.model = model;
    const thinking = (req.thinking ?? process.env.DHV_LLM_THINKING ?? '').trim().toLowerCase();
    if (thinking === 'off' || thinking === 'disabled') body.thinking = { type: 'disabled' };
    else if (thinking === 'low' || thinking === 'medium' || thinking === 'high')
      body.reasoning_effort = thinking;
    const track = req.track || 'llm';
    // 流开始标记（观测面重绘用）：同一 ask 的有界重试会再次进入本车道，
    // 观测面（chat/Web/TUI）收 reset 即清已渲染正文重新开始 —— 与完整重发
    // 的真实语义一致（上一次的部分流被丢弃）
    this.llmStreamAppend(track, 'reset', '');
    const envTimeout = (process.env.DHV_LLM_TIMEOUT_MS ?? '').trim();
    let timeoutMs = 180000;
    if (envTimeout !== '') {
      const n = Number(envTimeout);
      if (Number.isFinite(n) && n >= 0) timeoutMs = n;
    }
    // 超时保护与非流式车道同构：AbortController + finally 清理（v0.2.59 实测
    // Bun AbortSignal.timeout 与 fetch 完成路径丢延续，不用）
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    if (timeoutMs > 0) timer = setTimeout(() => controller.abort(), timeoutMs);
    const t0 = Date.now();
    let contentChars = 0;
    let reasoningChars = 0;
    let usage: Record<string, unknown> | undefined;
    try {
      const res = await fetch(`${gateway}/chat/completions`, {
        method: 'POST',
        headers,
        body: JSON.stringify(body),
        signal: controller.signal,
      });
      if (!res.ok) {
        const text = await res.text().catch(() => '');
        throw new Error(`LLM gateway ${res.status}: ${text.slice(0, 200)}`);
      }
      if (!res.body) throw new Error('LLM gateway 流式响应无 body');
      let content = '';
      let buf = '';
      const reader = (
        res.body as unknown as {
          getReader: () => { read: () => Promise<{ done: boolean; value?: Uint8Array }> };
        }
      ).getReader();
      const decoder = new TextDecoder();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        buf += decoder.decode(value, { stream: true });
        // SSE 帧解析：data: 行负载为 JSON 增量；[DONE] 哨兵；冒号开头为
        // 注释/心跳行（跳过）；单块解析失败跳过不炸整条流
        let nl: number;
        while ((nl = buf.indexOf('\n')) >= 0) {
          const line = buf.slice(0, nl).replace(/\r$/, '');
          buf = buf.slice(nl + 1);
          if (line.length === 0 || line.startsWith(':')) continue;
          if (!line.startsWith('data:')) continue;
          const payload = line.slice(5).trim();
          if (payload === '[DONE]') continue;
          try {
            const chunk = JSON.parse(payload) as {
              choices?: {
                delta?: { content?: string | null; reasoning_content?: string | null };
                finish_reason?: string | null;
              }[];
              usage?: Record<string, unknown>;
            };
            if (chunk.usage) usage = chunk.usage;
            const d = chunk.choices?.[0]?.delta;
            if (d?.reasoning_content) {
              reasoningChars += d.reasoning_content.length;
              this.llmStreamAppend(track, 'reasoning', d.reasoning_content);
            }
            if (d?.content) {
              content += d.content;
              contentChars += d.content.length;
              this.llmStreamAppend(track, 'content', d.content);
            }
          } catch {
            // 单块解析失败跳过（SSE 中途注释/心跳行）
          }
        }
      }
      if (content === '') {
        // 观测回报（v0.2.69）：流式车道的 reasoning 需求（字符→token 粗估）
        if (reasoningChars > 0) this.noteReasoningFloor(Math.ceil(reasoningChars / 3));
        throw new Error(
          `empty completion (finish_reason=stream, usage=${usage ? JSON.stringify(usage) : 'n/a'}, reasoning_chars=${reasoningChars})`,
        );
      }
      this.emit('llm_stream_done', {
        track,
        chars: contentChars,
        reasoning_chars: reasoningChars,
        elapsed_ms: Date.now() - t0,
        usage: usage ?? null,
      });
      return content;
    } finally {
      if (timer !== undefined) clearTimeout(timer);
    }
  }
}
