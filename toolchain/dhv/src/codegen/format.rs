//! v0.2.73 生成物的官方格式化步骤（Lint 第 1 层）。
//!
//! 与 dhv-ts 的 `src/backends/format.ts` 同表同语义：表在
//! `dhv-ts/src/backends/formatters.tsv`，经 `include_str!` 读入 —— 双引擎单一事实源，
//! 这里不重写任何格式化器的行为。模式（`dhv emit --format`）：
//! - `auto`（默认）：PATH 上找得到官方格式化器就格式化，找不到如实记 `missing`；
//! - `required`：找不到 = 失败；
//! - `off`：不格式化。
//!
//! 围栏保护：格式化后 `@dhv:` 标记行数必须与格式化前一致，否则回滚并报错 ——
//! 镜像围栏（`@dhv:hsl-mirror … @dhv:end-source-map`）是 `dhv sync` 的回写依据。
//!
//! 子进程口径与 dhv-ts 的 `format.ts` 逐条对齐（双引擎对同一份产物必须给出同一结论）：
//! 有界并发、`.cmd/.bat` 垫片经 cmd.exe 转发、`DHV_FORMAT_TIMEOUT_MS` 超时、
//! 诊断摘要取 stderr 否则 stdout。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 批量格式化的并发数（与 dhv-ts `formatAll` 的默认值相同）
const CONCURRENCY: usize = 4;
/// 单个格式化器的默认超时（毫秒；与 dhv-ts `TIMEOUT_MS` 相同）
const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// 双引擎共用的格式化器表（改这张表 = 同时改两个引擎的 emit 行为）
const TABLE: &str = include_str!("../../../dhv-ts/src/backends/formatters.tsv");
/// 围栏标记：sync 协议依赖这些行逐行存在
const FENCE_MARKERS: [&str; 4] = [
    "@dhv:generated",
    "@dhv:source-map:",
    "@dhv:hsl-mirror",
    "@dhv:end-source-map",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatMode {
    Auto,
    Off,
    Required,
}

impl FormatMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            "required" => Some(Self::Required),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatStatus {
    Formatted,
    Unchanged,
    Missing,
    Error,
    None,
}

impl FormatStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Formatted => "formatted",
            Self::Unchanged => "unchanged",
            Self::Missing => "missing",
            Self::Error => "error",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Inplace,
    Stdin,
    None,
}

#[derive(Debug, Clone)]
pub struct FormatterSpec {
    pub mode: Mode,
    pub tool: String,
    pub argv: Vec<String>,
    /// 格式化之后的收尾步（可选；表里以 `post=` 开头的单元格，空白分词）。只做与排版口径
    /// 绑定的机械清理（python：ruff format 折行后不再需要的 E501 文件级豁免，由 ruff 的
    /// RUF100 修复回收）。与 dhv-ts 的 `format.ts` 同语义。
    pub post: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FormatOutcome {
    pub status: FormatStatus,
    pub tool: String,
    pub detail: Option<String>,
}

pub type FormatTable = HashMap<String, FormatterSpec>;

/// 解析 formatters.tsv（malformed 行直接报错：表是双引擎契约，不允许静默跳过）
pub fn load_table() -> Result<FormatTable, String> {
    load_table_text(TABLE)
}

fn load_table_text(text: &str) -> Result<FormatTable, String> {
    let mut table = FormatTable::new();
    for (idx, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || {
            // 按字符截断（&line[..80] 在多字节字符边界上会 panic）
            let head: String = line.chars().take(80).collect();
            format!("formatters.tsv 第 {} 行无法解析：{}", idx + 1, head)
        };
        let mut cells: Vec<&str> = line
            .split('\t')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        if cells.len() < 3 {
            return Err(bad());
        }
        let lang = cells.remove(0).to_string();
        let mode = match cells.remove(0) {
            "inplace" => Mode::Inplace,
            "stdin" => Mode::Stdin,
            "none" => Mode::None,
            _ => return Err(bad()),
        };
        let tool = cells.remove(0).to_string();
        // argv 与收尾步（post=…）同在一行：按单元格前缀分流
        let mut post: Vec<String> = Vec::new();
        let mut argv: Vec<String> = Vec::new();
        for cell in cells {
            if let Some(cmd) = cell.strip_prefix("post=") {
                post.extend(cmd.split_whitespace().map(str::to_string));
            } else {
                argv.push(cell.to_string());
            }
        }
        if mode != Mode::None && argv.is_empty() {
            return Err(bad());
        }
        if table
            .insert(
                lang,
                FormatterSpec {
                    mode,
                    tool,
                    argv,
                    post,
                },
            )
            .is_some()
        {
            return Err(format!("formatters.tsv 第 {} 行：语言重复出现", idx + 1));
        }
    }
    Ok(table)
}

fn fence_counts(text: &str) -> Vec<usize> {
    FENCE_MARKERS
        .iter()
        .map(|m| text.lines().filter(|l| l.contains(m)).count())
        .collect()
}

/// 诊断摘要（完整输出进不了 manifest，只留可定位的前几行）。
/// `fallback`：有的工具把失败原因只打到 stdout（npm-groovy-lint / zig fmt）—— stderr 为空时取它
fn excerpt(text: &str, fallback: &[u8]) -> String {
    if text.trim().is_empty() {
        return excerpt_lines(&String::from_utf8_lossy(fallback));
    }
    excerpt_lines(text)
}

fn excerpt_lines(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join(" | ")
        .chars()
        .take(400)
        .collect()
}

fn read_all(mut src: Option<impl Read>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(s) = src.as_mut() {
        let _ = s.read_to_end(&mut buf);
    }
    buf
}

/// 单个格式化器的超时（环境变量 `DHV_FORMAT_TIMEOUT_MS` 可调，与 dhv-ts 同名同义）
fn format_timeout() -> Duration {
    timeout_from_env(std::env::var("DHV_FORMAT_TIMEOUT_MS").ok().as_deref())
}

/// `DHV_FORMAT_TIMEOUT_MS` 的取值口径：正整数（毫秒）生效，缺省 / 非数字 / 非正数一律回落默认值
fn timeout_from_env(value: Option<&str>) -> Duration {
    value
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_millis(DEFAULT_TIMEOUT_MS))
}

/// 超时收尾：结束格式化器进程并回收，返回超时错误
fn kill_timed_out(child: &mut Child) -> std::io::Error {
    let _ = child.kill();
    let _ = child.wait();
    std::io::Error::new(std::io::ErrorKind::TimedOut, "格式化器超时")
}

/// 带超时的子进程等待；stdout / stderr 由并行线程持续排空（避免管道写满互锁）。
/// 超时口径覆盖「进程退出 + 两路管道关闭」两件事：只盯进程退出时，继承了管道写端的
/// 后代进程会让收尾的 join 永远等不到 EOF。
fn wait_with_timeout(mut child: Child, timeout: Duration) -> std::io::Result<Output> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx_out.send(read_all(stdout));
    });
    std::thread::spawn(move || {
        let _ = tx_err.send(read_all(stderr));
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() > deadline => return Err(kill_timed_out(&mut child)),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    // 进程已退出：给还在路上的管道尾部一个短暂的收尾窗口，窗口过后不再等待
    let grace = Duration::from_secs(5);
    let stdout = rx_out.recv_timeout(grace).unwrap_or_default();
    let stderr = rx_err.recv_timeout(grace).unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// `{repo}` = 仓库根（formatters.tsv 里需要仓库内资源时用，如 scalafmt 的配置、prettier 的
/// XML 插件）。优先按可执行文件所在位置向上找：cargo-dist 的产物与 target/release 下的构建
/// 产物都落在仓库目录结构里，而编译期烤进去的路径只在那次构建的机器上成立。
fn repo_root() -> String {
    let is_repo = |dir: &Path| {
        dir.join("toolchain")
            .join("dhv-ts")
            .join("src")
            .join("backends")
            .join("formatters.tsv")
            .is_file()
    };
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        while let Some(d) = dir {
            if is_repo(d) {
                return d.to_string_lossy().into_owned();
            }
            dir = d.parent();
        }
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 在 PATH 上定位可执行文件，其次仓库自带的 `toolchain/node_modules/.bin`（与 dhv-ts 的
/// `findProgram` 同口径）。Windows 上 npm / gem / Mix 安装的是 `.cmd` / `.bat` 垫片 ——
/// 只认 `.exe` 会把它们误判成「缺席」。`None` = 未安装。
fn find_program(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    const EXTS: [&str; 4] = ["exe", "cmd", "bat", "com"];
    #[cfg(not(windows))]
    const EXTS: [&str; 0] = [];
    if name.contains('/') || name.contains('\\') {
        let bare = Path::new(name);
        if bare.is_file() {
            return Some(bare.to_path_buf());
        }
        return EXTS
            .iter()
            .map(|ext| PathBuf::from(format!("{name}.{ext}")))
            .find(|p| p.is_file());
    }
    let hit = |dir: &Path| -> Option<PathBuf> {
        EXTS.iter()
            .map(|ext| dir.join(format!("{name}.{ext}")))
            .find(|p| p.is_file())
            .or_else(|| dir.join(name).is_file().then(|| dir.join(name)))
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if let Some(p) = hit(&dir) {
                return Some(p);
            }
        }
    }
    let mut roots: Vec<PathBuf> = std::env::var_os("HSL_NODE_BIN")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    roots.push(
        Path::new(&repo_root())
            .join("toolchain")
            .join("node_modules")
            .join(".bin"),
    );
    roots.into_iter().find_map(|root| hit(&root))
}

/// 校验一条待执行的格式化器命令（信任边界：命令来自仓库内的 formatters.tsv，
/// 程序名经 find_program 在 PATH 上解析成已存在的文件；这里是最后一道拒绝）。
///
/// 拒绝的内容：
/// - 程序路径不是已存在的文件（防把裸字串当命令交给系统去搜索）
/// - 参数含 NUL / CR / LF（会截断或伪造命令行）
///
/// 返回 `Err(原因)` 时调用方如实记 `error`，不执行任何进程。
fn validate_formatter_invocation(program: &Path, argv: &[String]) -> Result<(), String> {
    if !program.is_file() {
        return Err(format!("格式化器不是已存在的文件：{}", program.display()));
    }
    for arg in argv {
        if arg.contains(['\0', '\n', '\r']) {
            return Err(format!(
                "格式化器参数含控制字符（拒绝执行）：{}",
                arg.escape_debug()
            ));
        }
    }
    Ok(())
}

/// 组装格式化器进程（已通过 [`validate_formatter_invocation`] 的命令）。
/// `.cmd` / `.bat` 垫片由 std 原生处理（2024 年 BatBadBut 修复之后的 std：自动经
/// `cmd.exe /e:ON /v:OFF /d /c` 转发并转义 `%` / `!` / 引号），这里不自己拼命令行
fn formatter_process(program: &Path, argv: &[String], cwd: &Path, piped_stdin: bool) -> Command {
    let stdin = if piped_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut cmd = Command::new(program);
    cmd.args(argv)
        .current_dir(cwd)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Windows 上子进程默认继承本进程的**全部**可继承句柄（std 的 `Command` 走
/// `bInheritHandles=TRUE`，不带句柄白名单）。dhv 自己的 stdout / stderr 是调用方
/// （CI、矩阵脚本）在等 EOF 的管道 —— 格式化器再拉起的常驻守护进程（npm-groovy-lint 的
/// CodeNarcServer）一旦继承到它，调用方就永远等不到 EOF：emit 早已结束，脚本却挂到被杀
/// （harness 实测 600 s 超时后仍卡在 communicate）。
/// 批量格式化期间把三个标准句柄改成不可继承，结束时恢复原状。
#[cfg(windows)]
#[derive(Default)]
struct StdHandleSeal {
    /// 原先可继承、需要在结束时恢复的句柄
    restore: Vec<std::os::windows::io::RawHandle>,
}

#[cfg(windows)]
mod win32 {
    use std::os::windows::io::RawHandle;

    extern "system" {
        fn GetHandleInformation(handle: RawHandle, flags: *mut u32) -> i32;
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }

    const HANDLE_FLAG_INHERIT: u32 = 0x1;

    pub fn is_inheritable(handle: RawHandle) -> bool {
        let mut flags = 0u32;
        // SAFETY: handle 是本进程的有效标准句柄；flags 指向可写的本地变量
        unsafe { GetHandleInformation(handle, &mut flags) != 0 && flags & HANDLE_FLAG_INHERIT != 0 }
    }

    pub fn set_inheritable(handle: RawHandle, on: bool) -> bool {
        // SAFETY: 同上；只改 HANDLE_FLAG_INHERIT 这一位
        unsafe {
            SetHandleInformation(
                handle,
                HANDLE_FLAG_INHERIT,
                if on { HANDLE_FLAG_INHERIT } else { 0 },
            ) != 0
        }
    }
}

#[cfg(windows)]
impl StdHandleSeal {
    fn seal() -> Self {
        use std::os::windows::io::AsRawHandle;
        let mut seal = StdHandleSeal::default();
        for handle in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            if win32::is_inheritable(handle) && win32::set_inheritable(handle, false) {
                seal.restore.push(handle);
            }
        }
        seal
    }
}

#[cfg(windows)]
impl Drop for StdHandleSeal {
    fn drop(&mut self) {
        for handle in &self.restore {
            win32::set_inheritable(*handle, true);
        }
    }
}

#[cfg(windows)]
fn seal_std_handles() -> StdHandleSeal {
    StdHandleSeal::seal()
}

/// POSIX 上 std 的 `Command` 把其余描述符一律 close-on-exec，子进程只拿到显式接入的三路
/// 管道，dhv 自己的标准句柄不会这样泄漏 —— 无需封印
#[cfg(not(windows))]
fn seal_std_handles() {}

/// 用目标语言的官方格式化器格式化 `abs`（原地改写或 stdin → stdout 回写）
pub fn format_file(spec: &FormatterSpec, abs: &Path, timeout: Duration) -> FormatOutcome {
    let plain = |status, detail: Option<String>| FormatOutcome {
        status,
        tool: spec.tool.clone(),
        detail,
    };
    if spec.mode == Mode::None {
        return plain(FormatStatus::None, None);
    }
    let fail = |status: FormatStatus, detail: String| plain(status, Some(detail));
    let tools = std::env::var("HSL_HQ_TOOLS").ok();
    // {repo} = 仓库根（formatters.tsv 里需要仓库内资源时用，如 prettier 的 XML 插件）
    let repo = repo_root();
    let file_arg = abs.to_string_lossy().into_owned();
    // 占位符展开：返回（程序名单元格，参数表）；None = 命令引用 {tools} 但未设置 HSL_HQ_TOOLS
    let expand = |tmpl: &[String]| -> Option<(String, Vec<String>)> {
        let mut cells: Vec<String> = tmpl
            .iter()
            .map(|a| {
                let with_tools = match &tools {
                    Some(root) => a.replace("{tools}", root),
                    None => a.clone(),
                };
                with_tools.replace("{repo}", &repo)
            })
            .collect();
        if cells.iter().any(|a| a.contains("{tools}")) {
            return None;
        }
        let program_cell = cells.remove(0);
        for a in &mut cells {
            *a = a.replace("{file}", &file_arg);
        }
        Some((program_cell, cells))
    };
    let Some((program_cell, argv)) = expand(&spec.argv) else {
        return fail(
            FormatStatus::Missing,
            "未设置环境变量 HSL_HQ_TOOLS（jar / phar 所在根目录）".into(),
        );
    };
    let programs: Vec<&str> = program_cell.split('|').collect();
    let cwd: PathBuf = abs.parent().map(Path::to_path_buf).unwrap_or_default();
    let before = match std::fs::read(abs) {
        Ok(b) => b,
        Err(e) => return fail(FormatStatus::Error, e.to_string()),
    };
    let before_text = String::from_utf8_lossy(&before).into_owned();
    let restore = || {
        let _ = std::fs::write(abs, &before);
    };

    // 依次取备选程序里 PATH 上的第一个；都不在 = None（如实记 missing）。
    // 信任边界：程序与参数来自仓库内的 formatters.tsv（include_str!），解析结果必须先过
    // validate_formatter_invocation 才允许执行 —— 不可信输入（控制字符 / 非文件路径）一律拒绝。
    let spawn_first = |programs: &[&str],
                       argv: &[String],
                       piped_stdin: bool|
     -> Result<Option<Child>, (bool, String)> {
        let Some(program) = programs.iter().find_map(|p| find_program(p)) else {
            return Ok(None);
        };
        if let Err(reason) = validate_formatter_invocation(&program, argv) {
            return Err((false, reason));
        }
        formatter_process(&program, argv, &cwd, piped_stdin)
            .spawn()
            .map(Some)
            .map_err(|e| (true, e.to_string()))
    };
    let mut child = match spawn_first(&programs, &argv, spec.mode == Mode::Stdin) {
        Ok(Some(child)) => child,
        Ok(None) => {
            return fail(
                FormatStatus::Missing,
                format!("PATH 上未找到 {}", programs.join(" / ")),
            )
        }
        // (是否启动失败, 原因)：启动失败记 Error，校验拒绝同样记 Error
        Err((_, reason)) => return fail(FormatStatus::Error, reason),
    };
    // stdin 模式：独立线程喂入（子进程不读 stdin 时也不会卡住写端）
    if spec.mode == Mode::Stdin {
        if let Some(mut si) = child.stdin.take() {
            let input = before.clone();
            std::thread::spawn(move || {
                let _ = si.write_all(&input);
            });
        }
    }
    let out = match wait_with_timeout(child, timeout) {
        Ok(out) => out,
        Err(e) => {
            restore();
            return fail(FormatStatus::Error, e.to_string());
        }
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        if spec.mode == Mode::Inplace {
            restore();
        }
        return fail(FormatStatus::Error, excerpt(&stderr, &out.stdout));
    }
    let after_text = if spec.mode == Mode::Inplace {
        match std::fs::read_to_string(abs) {
            Ok(t) => t,
            Err(e) => {
                restore();
                return fail(FormatStatus::Error, e.to_string());
            }
        }
    } else {
        let mut text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        if text.trim().is_empty() {
            return fail(FormatStatus::Error, "格式化器无输出".into());
        }
        // BOM 保留：stdin 模式的格式化器输出不带 BOM，而 PowerShell 5.1 靠 BOM 判定 UTF-8
        if before_text.starts_with('\u{feff}') && !text.starts_with('\u{feff}') {
            text.insert(0, '\u{feff}');
        }
        if text != before_text {
            if let Err(e) = std::fs::write(abs, &text) {
                return fail(FormatStatus::Error, e.to_string());
            }
        }
        text
    };
    // 收尾步（与格式化器同源的工具链）：缺席同样如实记 missing；任何失败都回滚原文件
    let mut after_text = after_text;
    if !spec.post.is_empty() {
        let Some((post_cell, post_argv)) = expand(&spec.post) else {
            restore();
            return fail(
                FormatStatus::Missing,
                "未设置环境变量 HSL_HQ_TOOLS（jar / phar 所在根目录）".into(),
            );
        };
        let post_programs: Vec<&str> = post_cell.split('|').collect();
        let post_child = match spawn_first(&post_programs, &post_argv, false) {
            Ok(Some(child)) => child,
            Ok(None) => {
                restore();
                return fail(
                    FormatStatus::Missing,
                    format!("PATH 上未找到 {}（收尾步）", post_programs.join(" / ")),
                );
            }
            Err((_, reason)) => {
                restore();
                return fail(FormatStatus::Error, reason);
            }
        };
        let post_out = match wait_with_timeout(post_child, timeout) {
            Ok(out) => out,
            Err(e) => {
                restore();
                return fail(FormatStatus::Error, e.to_string());
            }
        };
        if !post_out.status.success() {
            restore();
            let post_err = String::from_utf8_lossy(&post_out.stderr).into_owned();
            return fail(
                FormatStatus::Error,
                format!("收尾步失败：{}", excerpt(&post_err, &post_out.stdout)),
            );
        }
        after_text = match std::fs::read_to_string(abs) {
            Ok(t) => t,
            Err(e) => {
                restore();
                return fail(FormatStatus::Error, e.to_string());
            }
        };
    }
    if fence_counts(&before_text) != fence_counts(&after_text) {
        restore();
        return fail(
            FormatStatus::Error,
            "格式化器破坏了 @dhv: 围栏标记（已回滚原文件）".into(),
        );
    }
    plain(
        if after_text == before_text {
            FormatStatus::Unchanged
        } else {
            FormatStatus::Formatted
        },
        None,
    )
}

/// 并发度（`DHV_FORMAT_JOBS` 可覆盖；缺省 4）。串行 = 1：调用方在受限环境里
/// （如 Windows 管道下）发现并发拉起多个 JVM / 守护进程会连带终止调用进程时用。
fn format_jobs() -> usize {
    std::env::var("DHV_FORMAT_JOBS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(CONCURRENCY)
}

/// 批量格式化（有界并发：各语言的格式化器互不相干，JVM / node 类工具冷启动慢，串行会让
/// 一次几百个产物的 emit 多花几分钟）。结果与 `files` 同下标 —— 输出顺序不随完成先后变。
/// 表里没有该语言、或模式为 none 的，如实记 `None`。
pub fn format_all(files: &[(PathBuf, String)], table: &FormatTable) -> Vec<FormatOutcome> {
    let none = |lang: &str| FormatOutcome {
        status: FormatStatus::None,
        tool: table
            .get(lang)
            .map(|s| s.tool.clone())
            .unwrap_or_else(|| "—".into()),
        detail: None,
    };
    let mut outcomes: Vec<Option<FormatOutcome>> = Vec::new();
    outcomes.resize_with(files.len(), || None);
    let timeout = format_timeout();
    let next = AtomicUsize::new(0);
    // 格式化器及其守护进程不得继承 dhv 自己的标准句柄（见 StdHandleSeal）。
    // Windows 上必须把守卫绑到作用域末尾（Drop 时还原句柄）；POSIX 上该函数无返回值
    #[cfg(windows)]
    let _seal = seal_std_handles();
    #[cfg(not(windows))]
    seal_std_handles();
    let jobs = format_jobs().min(files.len()).max(1);
    let slots = std::sync::Mutex::new(&mut outcomes);
    std::thread::scope(|scope| {
        // 各 worker 只持有共享引用：游标原子自增，结果按下标写入各自的槽位
        let (next, slots, none) = (&next, &slots, &none);
        for _ in 0..jobs {
            scope.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((abs, lang)) = files.get(i) else {
                    return;
                };
                let outcome = match table.get(lang) {
                    Some(spec) => format_file(spec, abs, timeout),
                    None => none(lang),
                };
                slots.lock().expect("格式化结果锁中毒")[i] = Some(outcome);
            });
        }
    });
    outcomes.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_covers_every_language_with_valid_specs() {
        let table = load_table().expect("formatters.tsv 必须可解析");
        assert!(
            table.len() >= 38,
            "每个后端语言恰一行，实际 {}",
            table.len()
        );
        for (lang, spec) in &table {
            assert!(
                spec.mode == Mode::None || !spec.argv.is_empty(),
                "{lang}: 非 none 模式必须有命令行"
            );
            for cell in spec.argv.iter().chain(&spec.post) {
                assert!(!cell.contains('\t'), "{lang}: 单元格内不应残留制表符");
            }
        }
    }

    #[test]
    fn malformed_table_is_an_error() {
        assert!(load_table_text("# 只有注释\n\n").unwrap().is_empty());
        assert!(load_table_text("python\tinplace\truff format\n").is_err());
        assert!(load_table_text("rust\tinplace\trusfmt\trustfmt\nrust\tnone\t—\n").is_err());
        assert!(load_table_text("rust\tbogus\t—\tx\n").is_err());
    }

    #[test]
    fn post_steps_are_split_from_argv() {
        let table = load_table_text(
            "python\tinplace\truff format\truff\tformat\t{file}\tpost=ruff check --fix {file}\n",
        )
        .unwrap();
        let spec = &table["python"];
        assert_eq!(spec.argv, ["ruff", "format", "{file}"]);
        assert_eq!(spec.post, ["ruff", "check", "--fix", "{file}"]);
    }

    #[test]
    fn timeout_env_accepts_positive_milliseconds_only() {
        assert_eq!(timeout_from_env(None), Duration::from_millis(120_000));
        assert_eq!(timeout_from_env(Some("0")), Duration::from_millis(120_000));
        assert_eq!(timeout_from_env(Some("-5")), Duration::from_millis(120_000));
        assert_eq!(
            timeout_from_env(Some("soon")),
            Duration::from_millis(120_000)
        );
        assert_eq!(timeout_from_env(Some("1500")), Duration::from_millis(1500));
    }

    #[test]
    fn excerpt_prefers_stderr_and_falls_back_to_stdout() {
        assert_eq!(excerpt("a\n\nb\nc\nd\ne\nf\n", b"ignored"), "a | b | c | d");
        assert_eq!(
            excerpt("   \n", b"x Styling failed\nline 2"),
            "x Styling failed | line 2"
        );
        let long = "x".repeat(500);
        assert_eq!(excerpt(&long, b"").chars().count(), 400);
    }

    #[test]
    fn fence_counts_track_each_marker() {
        let text =
            "// @dhv:generated\n// @dhv:hsl-mirror\n// @dhv:hsl-mirror\n// @dhv:end-source-map\n";
        assert_eq!(fence_counts(text), [1, 0, 2, 1]);
        assert_eq!(fence_counts("no markers"), [0, 0, 0, 0]);
    }

    #[test]
    fn find_program_resolves_absolute_paths_and_reports_missing() {
        let exe = std::env::current_exe().expect("测试二进制路径");
        assert_eq!(find_program(&exe.to_string_lossy()), Some(exe));
        assert!(find_program("dhv-no-such-formatter-zq").is_none());
        assert!(find_program("Z:/no/such/dir/dhv-no-such-formatter-zq").is_none());
    }

    #[test]
    fn plain_commands_keep_program_args_and_cwd() {
        let cmd = formatter_process(
            Path::new("gofmt"),
            &["-w".to_string(), "a b.go".to_string()],
            Path::new("out/dir"),
            false,
        );
        assert_eq!(cmd.get_program().to_string_lossy(), "gofmt");
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-w", "a b.go"]);
        assert_eq!(cmd.get_current_dir(), Some(Path::new("out/dir")));
    }

    #[test]
    fn trust_boundary_rejects_non_files_and_control_characters() {
        // 程序必须是已存在的文件：裸字串（交给系统去 PATH 搜索）一律拒绝
        let exe = std::env::current_exe().expect("测试二进制路径");
        assert!(validate_formatter_invocation(&exe, &["--version".to_string()]).is_ok());
        assert!(validate_formatter_invocation(Path::new("gofmt"), &[]).is_err());
        // 参数不得含 NUL / CR / LF（可截断或伪造命令行）
        for bad in ["a\0b", "a\nb", "a\rb"] {
            let err = validate_formatter_invocation(&exe, &[bad.to_string()])
                .expect_err("控制字符必须被拒绝");
            assert!(err.contains("控制字符"), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn std_handles_stop_being_inheritable_while_formatters_run() {
        use std::os::windows::io::AsRawHandle;
        let stdout = std::io::stdout().as_raw_handle();
        let stderr = std::io::stderr().as_raw_handle();
        let before = (win32::is_inheritable(stdout), win32::is_inheritable(stderr));
        let seal = StdHandleSeal::seal();
        assert!(!win32::is_inheritable(stdout));
        assert!(!win32::is_inheritable(stderr));
        // 只有原本可继承的才进恢复名单（原本不可继承的不被改）
        assert_eq!(seal.restore.contains(&stdout), before.0);
        assert_eq!(seal.restore.contains(&stderr), before.1);
        drop(seal);
        // 结束后恢复原状：原本可继承的仍可继承，原本不可继承的不被改
        assert_eq!(
            (win32::is_inheritable(stdout), win32::is_inheritable(stderr)),
            before
        );
    }
}
