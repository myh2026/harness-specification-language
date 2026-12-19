//! DHV CLI — HSL 编译器命令行入口
//!
//! ```text
//! dhv parse <file.hsl>          解析并 dump AST 摘要
//! dhv check <file.hsl>          解析 + 类型/拓扑/投射校验
//! dhv emit <file.hsl> -o out/   生成工程仓库（Physical Writer）+ 官方格式化（--format）
//! dhv watch <dir>               监视目录树：.hsl 变化 → check + emit（产物落 ./generated）
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Parser as ClapParser, Subcommand};

#[derive(ClapParser)]
#[command(
    name = "dhv",
    version,
    about = "DHV — HSL (Harness Specification Language) 编译器"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 解析 .hsl 文件并输出 AST 摘要（--dump-values 值级对拍模式）
    Parse {
        file: PathBuf,
        /// v0.2.54 值级对拍：dump 全部整数字面量（raw/值/后缀）—— 供双编译器逐值比对
        #[arg(long)]
        dump_values: bool,
    },
    /// 解析 + 严格性/拓扑/投射校验
    Check { file: PathBuf },
    /// 生成工程仓库（按 project {} 投射写物理文件）
    Emit {
        file: PathBuf,
        /// 输出目录（默认 ./generated）
        #[arg(short, long, default_value = "generated")]
        out: PathBuf,
        /// v0.2.73 生成后调用各语言的官方格式化器（表见 dhv-ts/src/backends/formatters.tsv）
        /// auto = PATH 上有则格式化、缺席如实记 missing；required = 缺席即失败；off = 关闭
        #[arg(long, value_parser = ["auto", "off", "required"], default_value = "auto")]
        format: String,
    },
    /// 监视目录树里的 .hsl：变化 → check，带 project {} 的入口文件重新 emit（产物落 ./generated）
    Watch { dir: PathBuf },
}

fn main() {
    let cli = Cli::parse();
    // pest 递归下降在 debug 构建下栈帧较大，深嵌套表达式会溢出默认主线程栈；
    // 在大栈工作线程中执行（release 同样受益于更深的程序）
    let worker = std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(move || match &cli.command {
            Commands::Parse { file, dump_values } => cmd_parse(file, *dump_values),
            Commands::Check { file } => cmd_check(file),
            Commands::Emit { file, out, format } => cmd_emit(file, out, format),
            Commands::Watch { dir } => cmd_watch(dir),
        });
    let result = match worker {
        Ok(handle) => handle.join().unwrap_or_else(|p| {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "未知 panic".into());
            Err(format!("内部错误：{msg}"))
        }),
        Err(e) => Err(format!("无法启动工作线程：{e}")),
    };
    if let Err(e) = result {
        eprintln!("dhv: {e}");
        std::process::exit(1);
    }
}

fn read_source(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("无法读取 {}: {e}", path.display()))
}

fn cmd_parse(path: &Path, dump_values: bool) -> Result<(), String> {
    let src = read_source(path)?;
    let name = path.display().to_string();
    match dhv::parser::parse(0, &src) {
        Ok(ast) => {
            println!("✓ 解析成功: {name}");
            println!("{}", summarize(&ast));
            // v0.2.54 值级对拍（L-11 教训）：按文件内出现顺序 dump 所有整数字面量
            // —— 双编译器逐字面量比对值与域，parse 层静默损坏（归零/舍入）
            // 无处遁形。格式：`int\t<raw>\t<value>[u 后缀]`
            //
            // v0.2.56 三族扩展（L-12/L-14 教训：值损坏不只在整数）：
            // - float：IEEE754 位模式（{:016x}，双端 16 hex），NaN payload / 符号位全保真
            // - string：统一转义 repr（长度 + 可见化），unescape 层吞字/错值无处遁形
            if dump_values {
                for v in collect_literals(&ast) {
                    match v {
                        LitDump::Int { raw, value, suffix } => {
                            println!("int\t{}\t{}{}", escape_for_dump(&raw), value, suffix)
                        }
                        LitDump::Float { raw, bits, suffix } => {
                            println!("float\t{}\t{}\t{}", escape_for_dump(&raw), bits, suffix)
                        }
                        LitDump::Str { raw, value } => {
                            println!("string\t{}\t{}", escape_for_dump(&raw), value)
                        }
                    }
                }
            }
            Ok(())
        }
        Err(diags) => {
            eprint!("{}", diags.render_all(&src, &name));
            Err("解析失败".into())
        }
    }
}

fn cmd_check(path: &Path) -> Result<(), String> {
    let src = read_source(path)?;
    let name = path.display().to_string();
    let result = dhv::compile_check(&name, &src);
    if result.diags.has_errors() {
        // 构建文件名→源码映射（含依赖模块），用于多文件诊断渲染
        let mut sources: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
        sources.insert(name.clone(), src.as_str());
        for (mpath, msrc) in &result.module_sources {
            sources.insert(mpath.clone(), msrc.as_str());
        }
        let mut out = String::new();
        for d in &result.diags.items {
            let hint = if d.file_hint.is_empty() {
                &name
            } else {
                &d.file_hint
            };
            let render_src = sources.get(hint).copied().unwrap_or("");
            out.push_str(&dhv::diagnostics::render(d, render_src, hint));
        }
        out.push_str(&format!(
            "error: aborting due to {} previous error(s)\n",
            result.diags.error_count()
        ));
        eprint!("{out}");
        Err("校验失败".into())
    } else {
        println!("✓ 校验通过: {name}");
        for d in &result.diags.items {
            println!("{}", dhv::diagnostics::render(d, &src, &name));
        }
        Ok(())
    }
}

/// v0.2.73 单文件的官方格式化结果 + 格式化后的落盘字节数（manifest 的 bytes 取最终内容）
struct Emitted {
    bytes: u64,
    outcome: dhv::codegen::format::FormatOutcome,
}

/// 格式化结果标签（与 dhv-ts 的 formatLabel 同文案：工具真跑过 / 如实标注，不冒充）
fn format_label(o: &dhv::codegen::format::FormatOutcome) -> String {
    use dhv::codegen::format::FormatStatus as S;
    match o.status {
        S::Formatted => format!(" · 格式✓ {}（已改写）", o.tool),
        S::Unchanged => format!(" · 格式✓ {}", o.tool),
        S::Missing => format!(" · 未格式化（缺 {}）", o.tool),
        S::Error => format!(
            " · 格式✗ {}{}",
            o.tool,
            o.detail
                .as_deref()
                .map(|d| format!("：{}", d.chars().take(100).collect::<String>()))
                .unwrap_or_default()
        ),
        S::None => String::new(),
    }
}

fn cmd_emit(path: &Path, out: &Path, format_mode: &str) -> Result<(), String> {
    use dhv::codegen::format::{self, FormatMode, FormatStatus};
    let mode = FormatMode::parse(format_mode)
        .ok_or_else(|| format!("--format 只接受 auto | off | required，收到 \"{format_mode}\""))?;
    let src = read_source(path)?;
    let name = path.display().to_string();
    let result = dhv::compile(&name, &src);
    if result.diags.has_errors() {
        eprint!("{}", result.diags.render_all(&src, &name));
        return Err("编译失败，未生成任何文件".into());
    }
    if result.files.is_empty() {
        println!("（无 project 投射声明，未生成文件）");
        return Ok(());
    }
    // 官方格式化（Lint 第 1 层）：产物全部落盘之后统一执行，manifest 记录的是最终落盘内容。
    // 先写盘再并发格式化 —— 每个文件只被自己的格式化器触碰，互不相干
    let table = if mode == FormatMode::Off {
        format::FormatTable::new()
    } else {
        format::load_table()?
    };
    fs::create_dir_all(out).map_err(|e| format!("创建输出目录失败: {e}"))?;
    let mut jobs: Vec<(std::path::PathBuf, String)> = Vec::with_capacity(result.files.len());
    for f in &result.files {
        let target = out.join(&f.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        fs::write(&target, &f.content)
            .map_err(|e| format!("写入 {} 失败: {e}", target.display()))?;
        jobs.push((target, f.lang.clone()));
    }
    let outcomes = format::format_all(&jobs, &table);
    let mut emitted: HashMap<&str, Emitted> = HashMap::new();
    let mut tally = [0usize; 4]; // 已格式化 / 缺席 / 出错 / 无单文件格式化器
    for ((f, (target, _)), outcome) in result.files.iter().zip(&jobs).zip(outcomes) {
        match outcome.status {
            FormatStatus::Formatted | FormatStatus::Unchanged => tally[0] += 1,
            FormatStatus::Missing => tally[1] += 1,
            FormatStatus::Error => tally[2] += 1,
            FormatStatus::None => tally[3] += 1,
        }
        println!(
            "✓ {} -> {}{}",
            f.lang,
            target.display(),
            format_label(&outcome)
        );
        let bytes = fs::metadata(target)
            .map(|m| m.len())
            .unwrap_or(f.content.len() as u64);
        emitted.insert(f.path.as_str(), Emitted { bytes, outcome });
    }
    println!(
        "\n完成: {} 个文件（已注入 @dhv:source-map 围栏，逻辑层可自由修改并实时回写）· 官方格式化（--format {}）：{} 个已格式化 · {} 个格式化器缺席 · {} 个出错 · {} 个无单文件格式化器",
        result.files.len(), format_mode, tally[0], tally[1], tally[2], tally[3]
    );
    write_manifest(out, &name, &result.files, &emitted)?;
    if mode == FormatMode::Required && tally[1] + tally[2] > 0 {
        return Err(format!(
            "--format required：{} 个文件未通过官方格式化（{} 个格式化器缺席 · {} 个出错）",
            tally[1] + tally[2],
            tally[1],
            tally[2]
        ));
    }
    Ok(())
}

/// JSON 字符串转义（项目零依赖：手写，覆盖控制字符与引号/反斜杠）
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 写 manifest.json：与 dhv-ts 的 emit 产物同形（path / lang / items + 围栏协议）。
/// Rust 版此前不产出 manifest —— CI 与下游脚本无法机读本工具链投射了什么。
fn write_manifest(
    out: &Path,
    entry: &str,
    files: &[dhv::codegen::GeneratedFile],
    emitted: &HashMap<&str, Emitted>,
) -> Result<(), String> {
    use dhv::codegen::format::FormatOutcome;
    let mut sorted: Vec<&dhv::codegen::GeneratedFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut rows = Vec::with_capacity(sorted.len());
    for f in &sorted {
        let items: Vec<String> = f.items.iter().map(|i| json_str(i)).collect();
        let (bytes, outcome) = match emitted.get(f.path.as_str()) {
            Some(e) => (e.bytes, &e.outcome),
            None => (
                f.content.len() as u64,
                &FormatOutcome {
                    status: dhv::codegen::format::FormatStatus::None,
                    tool: String::new(),
                    detail: None,
                },
            ),
        };
        let detail = outcome
            .detail
            .as_deref()
            .map(|d| format!(", \"format_detail\": {}", json_str(d)))
            .unwrap_or_default();
        rows.push(format!(
            "    {{ \"path\": {}, \"lang\": {}, \"bytes\": {}, \"items\": [{}], \"generated_kernel\": {}, \"format_status\": \"{}\", \"format_tool\": {}{} }}",
            json_str(&f.path),
            json_str(&f.lang),
            bytes,
            items.join(", "),
            f.is_generated_kernel,
            outcome.status.as_str(),
            json_str(&outcome.tool),
            detail
        ));
    }
    let generated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let manifest = format!(
        concat!(
            "{{\n",
            "  \"dhv\": {},\n",
            "  \"entry\": {},\n",
            "  \"generated_at_epoch\": {},\n",
            "  \"files\": [\n{}\n  ],\n",
            "  \"protocol\": {{\n",
            "    \"fence\": \"@dhv:source-map / @dhv:hsl-mirror / @dhv:end-source-map\",\n",
            "    \"sync\": \"编辑围栏内 HSL 镜像 → dhv 反编译回写 .hsl → dhv emit 重新生成\"\n",
            "  }}\n",
            "}}\n"
        ),
        json_str(concat!("dhv ", env!("CARGO_PKG_VERSION"))),
        json_str(entry),
        generated_at,
        rows.join(",\n")
    );
    let target = out.join("manifest.json");
    fs::write(&target, manifest).map_err(|e| format!("写入 {} 失败: {e}", target.display()))?;
    println!("✓ manifest -> {}", target.display());
    Ok(())
}

/// 目录树里不监听的子目录：版本控制 / 依赖 / 构建产物 / 本命令自己的产物
const WATCH_SKIP_DIRS: [&str; 6] = [
    ".git",
    "target",
    "node_modules",
    ".venv",
    ".hsl-gen",
    ".hsl-runs",
];

/// 目录树内全部 .hsl 文件的 `(mtime 纳秒, 字节数)` 快照 —— 轮询监听的比对基准。
/// 符号链接不跟随；读取失败的目录项跳过（监听循环不该因为一个临时文件退出来）。
fn watch_snapshot(dir: &Path, out: &mut Vec<(PathBuf, (u64, u64))>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ftype) = entry.file_type() else {
            continue;
        };
        let p = entry.path();
        if ftype.is_dir() {
            let name = entry.file_name();
            if WATCH_SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
                continue;
            }
            watch_snapshot(&p, out);
        } else if ftype.is_file() && p.extension().is_some_and(|e| e == "hsl") {
            let Ok(md) = fs::metadata(&p) else {
                continue;
            };
            let mtime_ns = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            out.push((p, (mtime_ns, md.len())));
        }
    }
}

/// 文件是否带 `project {}` 投射声明（watch 的 emit 对象）—— 用解析器判定，不做文本匹配
fn file_has_project(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|src| dhv::parser::parse(0, &src).ok())
        .is_some_and(|ast| {
            ast.items
                .iter()
                .any(|it| matches!(it, dhv::ast::TopLevel::Project(_)))
        })
}

fn cmd_watch(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("dhv watch: {} 不是目录", dir.display()));
    }
    // std 轮询监听（不引第三方文件监听依赖）：每 300ms 比对目录树内 .hsl 的
    // (mtime, 字节数) 快照。此前是只打印两行就返回成功的空壳（「P6 骨架」）。
    // 变化的文件先 check；全部通过后，目录树里带 project{} 的入口文件逐个 emit
    // （被 import 的模块变了，入口的生成物也要跟着刷新）。产物落 ./generated —— 与
    // `dhv emit` 的默认值一致；监听循环里不做官方格式化（保持即时，需要时手动 `dhv emit`）。
    println!(
        "dhv watch: 监视 {}（*.hsl 变化 → check；带 project{{}} 的入口文件重新 emit → ./generated）",
        dir.display()
    );
    println!(
        "流程: 源文件变化 → check + emit → 生成物里的 @dhv:source-map 围栏随之刷新；Ctrl-C 退出"
    );
    let mut snap = Vec::new();
    watch_snapshot(dir, &mut snap);
    println!("发现 {} 个 .hsl 文件", snap.len());
    let out = PathBuf::from("generated");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut now = Vec::new();
        watch_snapshot(dir, &mut now);
        let changed: Vec<PathBuf> = now
            .iter()
            .filter(|(p, m)| !snap.iter().any(|(sp, sm)| sp == p && sm == m))
            .map(|(p, _)| p.clone())
            .collect();
        if !changed.is_empty() {
            let mut all_ok = true;
            for file in &changed {
                println!("\n── 变化 {}", file.display());
                if let Err(e) = cmd_check(file) {
                    eprintln!("  ✗ check：{e}（本次不 emit）");
                    all_ok = false;
                }
            }
            if all_ok {
                let entries: Vec<PathBuf> = now
                    .iter()
                    .map(|(p, _)| p)
                    .filter(|p| file_has_project(p))
                    .cloned()
                    .collect();
                for entry in &entries {
                    if let Err(e) = cmd_emit(entry, &out, "off") {
                        eprintln!("  ✗ emit {}：{e}", entry.display());
                    }
                }
                if entries.is_empty() {
                    println!("（目录树里没有带 project{{}} 的入口文件，未 emit）");
                }
            }
        }
        snap = now;
    }
}

/// v0.2.54 值级对拍：按文件顺序收集所有字面量（含模式位/枚举判别式）。
/// source map 保序依赖 walk 顺序与 pest 解析顺序一致（语句序列）。
/// v0.2.56 三族扩展：int / float（IEEE754 位模式）/ string（统一转义 repr）。
enum LitDump {
    Int {
        raw: String,
        value: String,
        suffix: String,
    },
    Float {
        raw: String,
        bits: String,
        suffix: String,
    },
    Str {
        raw: String,
        value: String,
    },
}

fn collect_literals(file: &dhv::ast::SourceFile) -> Vec<LitDump> {
    use dhv::ast::*;
    let mut out = Vec::new();
    let push = |l: &Literal, out: &mut Vec<LitDump>| {
        match &l.kind {
            LiteralKind::Int {
                value,
                suffix,
                overflow,
            } => {
                let suffix_str = suffix
                    .map(|s| match s {
                        IntSuffix::I8 => "u i8",
                        IntSuffix::I16 => "u i16",
                        IntSuffix::I32 => "u i32",
                        IntSuffix::I64 => "u i64",
                        IntSuffix::I128 => "u i128",
                        IntSuffix::Isize => "u isize",
                        IntSuffix::U8 => "u u8",
                        IntSuffix::U16 => "u u16",
                        IntSuffix::U32 => "u u32",
                        IntSuffix::U64 => "u u64",
                        IntSuffix::U128 => "u u128",
                        IntSuffix::Usize => "u usize",
                    })
                    .unwrap_or("");
                let value_str = if *overflow {
                    format!("OVERFLOW({})", l.raw)
                } else {
                    value.to_string()
                };
                out.push(LitDump::Int {
                    raw: l.raw.clone(),
                    value: value_str,
                    suffix: suffix_str.to_string(),
                });
            }
            LiteralKind::Float { value, suffix } => {
                // IEEE754 位模式：双端唯一可靠的浮点值等价判据（字符串格式化
                // 双端有差异：Rust "inf" vs JS "Infinity"、大数指数形态不同）
                let bits = format!("{:016x}", value.to_bits());
                let suffix_str = match suffix {
                    Some(FloatSuffix::F32) => "f32",
                    Some(FloatSuffix::F64) => "f64",
                    None => "",
                };
                out.push(LitDump::Float {
                    raw: l.raw.clone(),
                    bits,
                    suffix: suffix_str.to_string(),
                });
            }
            LiteralKind::Str {
                value,
                raw_string: _,
            } => {
                out.push(LitDump::Str {
                    raw: l.raw.clone(),
                    value: escape_for_dump(value),
                });
            }
            _ => {}
        }
    };
    for top in &file.items {
        if let TopLevel::Item(item) = top {
            walk_item_lits(item, &push, &mut out);
        }
    }
    out
}

/// v0.2.56：字符串值级 dump 的统一转义 repr（双端同规则）。
/// \\ \" \n \r \t \0 控制字符 \xNN（两位小写 hex）；其余字符原样（含 unicode）。
fn escape_for_dump(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn walk_item_lits(
    item: &dhv::ast::Item,
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    use dhv::ast::*;
    match item {
        Item::Fn(f) => {
            walk_params_lits(&f.params, push, out);
            if let Some(body) = &f.body {
                walk_block_lits(body, push, out);
            }
        }
        // v0.2.73：impl / trait 方法体此前落在 `_ => {}` —— `impl` 块、trait 默认方法里的
        // 字面量从不进 --dump-values（dhv-ts 侧同样漏走，两侧「一致地看不见」）
        Item::Impl(im) => {
            for it in &im.items {
                match it {
                    ImplItem::Fn(f) => {
                        walk_params_lits(&f.params, push, out);
                        if let Some(body) = &f.body {
                            walk_block_lits(body, push, out);
                        }
                    }
                    ImplItem::Const(c) => walk_expr_lits(&c.value, push, out),
                    ImplItem::TypeAlias(_) => {}
                }
            }
        }
        Item::Trait(t) => {
            for it in &t.items {
                match it {
                    TraitItem::Fn(f) => {
                        walk_params_lits(&f.params, push, out);
                        if let Some(body) = &f.body {
                            walk_block_lits(body, push, out);
                        }
                    }
                    TraitItem::Const(c) => walk_expr_lits(&c.value, push, out),
                    TraitItem::FnSig(_) | TraitItem::TypeAlias(_) => {}
                }
            }
        }
        Item::Const(c) => walk_expr_lits(&c.value, push, out),
        Item::Enum(e) => {
            for v in &e.variants {
                if let Some(d) = &v.discriminant {
                    push(d, out);
                }
            }
        }
        Item::Graph(g) => {
            walk_params_lits(&g.params, push, out);
            for gs in &g.body {
                match gs {
                    GraphStmt::Node(n) => {
                        if let Some(init) = &n.init {
                            walk_expr_lits(init, push, out);
                        }
                    }
                    GraphStmt::Edge(e) => {
                        if let Some(guard) = &e.on {
                            match guard {
                                EdgeGuard::Pattern(p) => walk_pattern_lits(p, push, out),
                                EdgeGuard::Expr(ex) => walk_expr_lits(ex, push, out),
                            }
                        }
                        for attr in &e.attrs {
                            if let Some(v) = &attr.value {
                                push(v, out);
                            }
                        }
                    }
                    GraphStmt::Let(l) => walk_stmt_lits(&dhv::ast::Stmt::Let(l.clone()), push, out),
                    GraphStmt::Stmt(st) => walk_stmt_lits(st, push, out),
                    GraphStmt::Item(i) => walk_item_lits(i, push, out),
                }
            }
        }
        Item::Export(inner) => walk_item_lits(&inner.item, push, out),
        _ => {}
    }
}

/// 函数 / graph 形参位模式里的字面量（`fn f((a, 1): ..)`、闭包 `|3|` 等）。
fn walk_params_lits(
    params: &[dhv::ast::Param],
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    for p in params {
        if let dhv::ast::ParamKind::Pattern(pt) = &p.kind {
            walk_pattern_lits(pt, push, out);
        }
    }
}

fn walk_block_lits(
    b: &dhv::ast::BlockExpr,
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    for s in &b.stmts {
        walk_stmt_lits(s, push, out);
    }
    if let Some(t) = &b.tail {
        walk_expr_lits(t, push, out);
    }
}

fn walk_stmt_lits(
    s: &dhv::ast::Stmt,
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    match s {
        dhv::ast::Stmt::Let(l) => {
            walk_pattern_lits(&l.pattern, push, out);
            if let Some(init) = &l.init {
                walk_expr_lits(init, push, out);
            }
            if let Some(els) = &l.else_block {
                walk_block_lits(els, push, out);
            }
        }
        dhv::ast::Stmt::Item(i) => walk_item_lits(i, push, out),
        dhv::ast::Stmt::Expr { expr, .. } => walk_expr_lits(expr, push, out),
        dhv::ast::Stmt::Empty(_) => {}
    }
}

fn walk_pattern_lits(
    p: &dhv::ast::Pattern,
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    use dhv::ast::PatternKind::*;
    match &p.kind {
        Literal(l) => push(l, out),
        Tuple { elems, .. } | TupleStruct { elems, .. } => {
            for ip in elems {
                walk_pattern_lits(ip, push, out);
            }
        }
        Struct { fields, .. } => {
            for fp in fields {
                if let Some(pat) = &fp.pattern {
                    walk_pattern_lits(pat, push, out);
                }
            }
        }
        Or(alts) => {
            for ap in alts {
                walk_pattern_lits(ap, push, out);
            }
        }
        Range { lo, hi, .. } => {
            walk_pattern_lits(lo, push, out);
            walk_pattern_lits(hi, push, out);
        }
        Ident { sub: Some(sub), .. } => walk_pattern_lits(sub, push, out),
        _ => {}
    }
}

fn walk_expr_lits(
    e: &dhv::ast::Expr,
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    use dhv::ast::ExprKind::*;
    match &e.kind {
        Literal(l) => push(l, out),
        Binary { lhs, rhs, .. } => {
            walk_expr_lits(lhs, push, out);
            walk_expr_lits(rhs, push, out);
        }
        Unary { operand, .. } | Try(operand) | Await(operand) => walk_expr_lits(operand, push, out),
        Call { callee, args } => {
            walk_expr_lits(callee, push, out);
            for a in args {
                walk_expr_lits(a, push, out);
            }
        }
        MethodCall { receiver, args, .. } => {
            walk_expr_lits(receiver, push, out);
            for a in args {
                walk_expr_lits(a, push, out);
            }
        }
        Field { base, .. } => walk_expr_lits(base, push, out),
        Index { base, index, .. } => {
            walk_expr_lits(base, push, out);
            walk_expr_lits(index, push, out);
        }
        Slice { base, range, .. } => {
            walk_expr_lits(base, push, out);
            if let Some(lo) = &range.lo {
                walk_expr_lits(lo, push, out);
            }
            if let Some(hi) = &range.hi {
                walk_expr_lits(hi, push, out);
            }
        }
        Range(r) => {
            if let Some(lo) = &r.lo {
                walk_expr_lits(lo, push, out);
            }
            if let Some(hi) = &r.hi {
                walk_expr_lits(hi, push, out);
            }
        }
        Cast { expr, .. } => walk_expr_lits(expr, push, out),
        Assign { lhs, rhs } | CompoundAssign { lhs, rhs, .. } => {
            walk_expr_lits(lhs, push, out);
            walk_expr_lits(rhs, push, out);
        }
        // v0.2.73：闭包形参模式进入 dump（此前只走 body；dhv-ts 侧一直在收集，`|x| 1`
        // 之外带字面量模式的闭包会让两侧序列错位）
        Closure { params, body, .. } => {
            walk_params_lits(params, push, out);
            walk_expr_lits(body, push, out);
        }
        If {
            cond, then, else_, ..
        } => {
            walk_expr_lits(cond, push, out);
            walk_block_lits(then, push, out);
            if let Some(el) = else_ {
                walk_expr_lits(el, push, out);
            }
        }
        IfLet {
            pattern,
            expr,
            then,
            else_,
            ..
        } => {
            walk_pattern_lits(pattern, push, out);
            walk_expr_lits(expr, push, out);
            walk_block_lits(then, push, out);
            if let Some(el) = else_ {
                walk_expr_lits(el, push, out);
            }
        }
        Match {
            scrutinee, arms, ..
        } => {
            walk_expr_lits(scrutinee, push, out);
            for arm in arms {
                walk_pattern_lits(&arm.pattern, push, out);
                if let Some(g) = &arm.guard {
                    walk_expr_lits(g, push, out);
                }
                walk_expr_lits(&arm.body, push, out);
            }
        }
        Block(b) | AsyncBlock { body: b, .. } => walk_block_lits(b, push, out),
        // v0.2.73：`For` 从本臂移出 —— 此前这里已匹配 `For { body, .. }`，下方带
        // pattern/iter 的 For 臂永不可达：for 循环 iter / 模式里的字面量从不进
        // --dump-values（dhv-ts run_value_conformance.ts 的 'for' 分支一直在走）
        // v0.2.73：`Loop { body, .. } | While { body, .. }` 曾把 while 的条件一并丢弃
        // （`while i < 3` 的 3 不进 dump）；dhv-ts 侧一直在收集 cond
        Loop { body, .. } => {
            walk_block_lits(body, push, out);
        }
        While { cond, body, .. } => {
            walk_expr_lits(cond, push, out);
            walk_block_lits(body, push, out);
        }
        WhileLet {
            pattern,
            expr,
            body,
            ..
        } => {
            walk_pattern_lits(pattern, push, out);
            walk_expr_lits(expr, push, out);
            walk_block_lits(body, push, out);
        }
        For {
            pattern,
            iter,
            body,
            ..
        } => {
            walk_pattern_lits(pattern, push, out);
            walk_expr_lits(iter, push, out);
            walk_block_lits(body, push, out);
        }
        Break { value: Some(v), .. } | Return(Some(v)) => walk_expr_lits(v, push, out),
        Array(items) | Tuple(items) => {
            for i in items {
                walk_expr_lits(i, push, out);
            }
        }
        // v0.2.73：`[0; 256]` 重复数组的两操作数此前落在 `_ => {}`
        ArrayRepeat { elem, count } => {
            walk_expr_lits(elem, push, out);
            walk_expr_lits(count, push, out);
        }
        // v0.2.73：`..base` 功能更新基表达式进入 dump（此前只走具名field 的值）
        Struct { fields, spread, .. } => {
            for f in fields {
                if let Some(v) = &f.value {
                    walk_expr_lits(v, push, out);
                }
            }
            if let Some(base) = spread {
                walk_expr_lits(base, push, out);
            }
        }
        Macro { args, .. } => {
            walk_token_tree(&args.tokens, push, out);
        }
        _ => {}
    }
}

fn walk_token_tree(
    tts: &[dhv::ast::TokenTree],
    push: &dyn Fn(&dhv::ast::Literal, &mut Vec<LitDump>),
    out: &mut Vec<LitDump>,
) {
    for tt in tts {
        match tt {
            dhv::ast::TokenTree::Delimited { tokens, .. } => walk_token_tree(tokens, push, out),
            // Token 枚举里的 Literal 变体直接收集
            dhv::ast::TokenTree::Token(tok, _) => {
                if let dhv::ast::Token::Literal(l) = tok {
                    push(l, out);
                }
            }
        }
    }
}

fn summarize(file: &dhv::ast::SourceFile) -> String {
    use dhv::ast::*;
    let mut items = 0;
    let mut graphs = 0;
    let mut blocks = 0;
    let mut projections = 0;
    let mut scale = String::from("(默认 monolith)");
    for top in &file.items {
        match top {
            TopLevel::Item(Item::Graph(_)) => graphs += 1,
            TopLevel::Item(Item::StaticResource(_)) => blocks += 1,
            TopLevel::Item(_) => items += 1,
            TopLevel::Project(p) => projections += p.projections.len(),
            TopLevel::Scale(s) => scale = s.mode.to_string(),
        }
    }
    format!(
        "AST 摘要: {items} 项, {graphs} graph, {blocks} 静态资源, {projections} 投射, scale = {scale}"
    )
}
