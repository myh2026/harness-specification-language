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

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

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
    let mut table = FormatTable::new();
    for (idx, raw) in TABLE.split('\n').enumerate() {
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

/// 诊断摘要（完整输出进不了 manifest，只留可定位的前几行）
fn excerpt(text: &str) -> String {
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

/// 带超时的子进程等待；stdout / stderr 由并行线程持续排空（避免管道写满互锁）
fn wait_with_timeout(mut child: Child, timeout: Duration) -> std::io::Result<Output> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let t_out = std::thread::spawn(move || read_all(stdout));
    let t_err = std::thread::spawn(move || read_all(stderr));
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "格式化器超时",
                ));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    Ok(Output {
        status,
        stdout: t_out.join().unwrap_or_default(),
        stderr: t_err.join().unwrap_or_default(),
    })
}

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
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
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

    // 依次尝试备选程序：首个能启动的执行；全部 NotFound = Ok(None)
    let spawn_first =
        |programs: &[&str], argv: &[String], piped_stdin: bool| -> std::io::Result<Option<Child>> {
            for prog in programs {
                let stdin = if piped_stdin {
                    Stdio::piped()
                } else {
                    Stdio::null()
                };
                let mut cmd = Command::new(prog);
                cmd.args(argv)
                    .current_dir(&cwd)
                    .stdin(stdin)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                match cmd.spawn() {
                    Ok(child) => return Ok(Some(child)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(None)
        };
    let mut child = match spawn_first(&programs, &argv, spec.mode == Mode::Stdin) {
        Ok(Some(child)) => child,
        Ok(None) => {
            return fail(
                FormatStatus::Missing,
                format!("PATH 上未找到 {}", programs.join(" / ")),
            )
        }
        Err(e) => return fail(FormatStatus::Error, e.to_string()),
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
        return fail(FormatStatus::Error, excerpt(&stderr));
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
            Err(e) => {
                restore();
                return fail(FormatStatus::Error, e.to_string());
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
                format!("收尾步失败：{}", excerpt(&post_err)),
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
