//! # SourceMap — 双向工程的基石
//!
//! 生成的每个物理文件注入围栏标记，标明 HSL 源码映射位置（BNF §2 双向工程机制）：
//!
//! ```text
//! # @dhv:source-map: main.hsl:15, block: graph_MyAgent
//! <可自由修改的逻辑层代码 —— 实时反编译回写 HSL>
//! # @dhv:end-source-map
//! ```
//!
//! 不可手改的内核/骨架代码用 `@dhv:generated` 标记。
//! 回写校验：回写后立即重新编译 + Lint，违反严格规则的修改被拒绝。

/// 围栏起止标记（注释形式按目标语言适配）
pub const FENCE_BEGIN: &str = "@dhv:source-map:";
pub const FENCE_END: &str = "@dhv:end-source-map";
pub const GENERATED_MARK: &str = "@dhv:generated";

/// HSL 源位置（文件 + 行号 + 逻辑块 id）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRef {
    pub file: String,
    pub line: usize,
    pub block: String,
}

impl SourceRef {
    pub fn new(file: impl Into<String>, line: usize, block: impl Into<String>) -> Self {
        SourceRef {
            file: file.into(),
            line,
            block: block.into(),
        }
    }
    pub fn encode(&self) -> String {
        format!(
            "{}{}:{}, block: {}",
            FENCE_BEGIN, self.file, self.line, self.block
        )
    }
}

/// 目标语言的注释定界符
#[derive(Debug, Clone, Copy)]
pub struct CommentStyle {
    pub line: &'static str,
    /// 块注释（可选，如 rust/md 的 <!-- -->）
    pub block: Option<(&'static str, &'static str)>,
}

/// 目标语言的注释定界符。行注释取 langs.rs 的 38 语言注册表；带闭合尾缀的方言
/// （markdown / xml 的 `<!-- -->`、ocaml 的 `(* *)`）走块形态。
///
/// 此前这里是只有 3 个有效分支的残缺表、兜底 `#` —— Java / Go / Haskell / C++ / C# /
/// Kotlin / Swift / TypeScript 等 `#` 非注释的语言，围栏首行即语法错误（javac 实测
/// `非法字符: '#'`；208 个产物中 110 个受影响）。
pub fn comment_style(lang: &str) -> CommentStyle {
    match crate::langs::resolve(lang) {
        Some(spec) => CommentStyle {
            line: spec.line_comment,
            block: spec.comment_close.map(|close| (spec.line_comment, close)),
        },
        // 未注册后端：P-4 已在投射前拦截，正常不可达；保守回退
        None => CommentStyle {
            line: "#",
            block: None,
        },
    }
}

/// 用围栏包裹可编辑区（逻辑层代码）
pub fn wrap_editable(ref_: &SourceRef, body: &str, lang: &str) -> String {
    wrap_with_mirror(ref_, body, lang, None)
}

/// 用围栏包裹可编辑区，并在围栏内附上 HSL 源镜像（三标记协议：
/// source-map / hsl-mirror / end-source-map）。镜像按目标语言注释前缀逐行注释。
pub fn wrap_with_mirror(ref_: &SourceRef, body: &str, lang: &str, mirror: Option<&str>) -> String {
    let style = comment_style(lang);
    let open = |text: &str| match style.block {
        Some((o, c)) => format!("{o} {text} {c}"),
        // 行注释语言的空行不能再补空格：`# ` 带尾随空格，ruff W291 / 各语言的
        // trailing-whitespace 检查都会报（镜像围栏里本来就常有无内容的空源行）
        None if text.is_empty() => style.line.to_string(),
        None => format!("{} {text}", style.line),
    };
    let mut out = String::new();
    out.push_str(&open(&ref_.encode()));
    out.push('\n');
    out.push_str(body);
    if !body.ends_with('\n') {
        out.push('\n');
    }
    if let Some(m) = mirror.filter(|m| !m.trim().is_empty()) {
        out.push_str(&open(
            "@dhv:hsl-mirror — HSL 源镜像（编辑此区后 dhv sync 回写源码）",
        ));
        out.push('\n');
        for line in m.lines() {
            out.push_str(&open(line));
            out.push('\n');
        }
    }
    out.push_str(&open(FENCE_END));
    // 文件末尾补换行：此前以 `…@dhv:end-source-map` 结尾（无 \n），
    // 每个产物都触发「No newline at end of file」（ruff W292 等）
    out.push('\n');
    out
}

/// 生成不可手改标记的文本（不含注释前缀）。
///
/// 各后端的 emit_item 自己加本语言的注释前缀（`"// {}"` / `"-- {}"` / `"# {}"`）。
/// 此前这里也带前缀，于是产出行成了 `// # @dhv:generated` / `// // @dhv:generated` 的双重前缀。
pub fn generated_header(_lang: &str) -> String {
    format!("{GENERATED_MARK} — 不可手改，改了被下次编译覆盖")
}

/// 从物理文件中提取一个围栏区间的原文（实时反编译流程的第 2 步）
pub fn extract_fence(content: &str) -> Option<(SourceRef, String)> {
    let begin_idx = content.find(FENCE_BEGIN)?;
    let line_start = content[..begin_idx].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = content[begin_idx..]
        .find('\n')
        .map(|i| begin_idx + i)
        .unwrap_or(content.len());
    let header = &content[line_start..line_end];
    // 解析 "…@dhv:source-map: main.hsl:15, block: graph_MyAgent…"
    let rest = header.split(FENCE_BEGIN).nth(1)?.trim();
    let rest = rest.trim_end_matches(['-', '>', ' ']).trim();
    // 块注释方言的行尾闭合：`*)`（ocaml；`-->` 已被上面的 trim 吃掉）
    let rest = rest.strip_suffix("*)").map(str::trim_end).unwrap_or(rest);
    // main.hsl:15, block: graph_MyAgent
    let (file_line, block_part) = rest.split_once(", block:")?;
    let block = block_part.trim().trim_end().to_string();
    let (file, line) = file_line.trim().rsplit_once(':')?;
    let source_ref = SourceRef {
        file: file.trim().to_string(),
        line: line.trim().parse().ok()?,
        block,
    };
    // 围栏体：begin 行结束到 FENCE_END 行开始
    let body_start = line_end + 1;
    let end_marker = content[body_start..].find(FENCE_END)?;
    let mut body_end = body_start + end_marker;
    // 回退到 FENCE_END 所在行的行首
    if let Some(nl) = content[..body_end].rfind('\n') {
        body_end = nl;
    }
    let body = content[body_start..body_end]
        .trim_end_matches('\n')
        .to_string();
    Some((source_ref, body))
}

/// 回写：替换 HSL 源码中对应位置（实时反编译流程的第 3-4 步）
/// v0.1 骨架：按 block id 定位（完整版按精确行列定位 + 增量替换）
pub fn write_back(hsl_source: &str, ref_: &SourceRef, _new_body: &str) -> Result<String, String> {
    // P6 实现：File Watcher → 逆向解析器 → AST 节点替换。
    // 骨架阶段：验证 block 存在性并返回原源码（回写闭环在 P6 落地）。
    if !hsl_source.contains(&ref_.block) {
        return Err(format!(
            "回写目标 block `{}` 在 {} 中不存在",
            ref_.block, ref_.file
        ));
    }
    Ok(hsl_source.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_roundtrip() {
        let r = SourceRef::new("main.hsl", 15, "graph_MyAgent");
        let wrapped = wrap_editable(&r, "def main():\n    pass", "python");
        assert!(wrapped.contains(FENCE_BEGIN));
        let (parsed, body) = extract_fence(&wrapped).expect("fence extracted");
        assert_eq!(parsed.file, "main.hsl");
        assert_eq!(parsed.line, 15);
        assert_eq!(parsed.block, "graph_MyAgent");
        assert_eq!(body, "def main():\n    pass");
    }

    #[test]
    fn comment_style_follows_registry() {
        // 回归锁定：此前兜底 `#` —— 这些语言里 `#` 不是注释，围栏首行即语法错误
        // （javac「非法字符 '#'」）
        for lang in [
            "java",
            "go",
            "haskell",
            "cpp",
            "csharp",
            "kotlin",
            "swift",
            "typescript",
            "lua",
            "erlang",
            "vb",
        ] {
            assert_ne!(comment_style(lang).line, "#", "{lang} 不应以 # 作行注释");
        }
        assert_eq!(comment_style("java").line, "//");
        // elixir / ruby / crystal 等本就是 `#`：注册表为准
        assert_eq!(comment_style("elixir").line, "#");
        assert_eq!(comment_style("haskell").line, "--");
        assert_eq!(comment_style("lua").line, "--");
        assert_eq!(comment_style("ocaml").block, Some(("(*", "*)")));
        assert_eq!(comment_style("markdown").block, Some(("<!--", "-->")));
        assert_eq!(comment_style("xml").block, Some(("<!--", "-->")));
        assert_eq!(comment_style("python").line, "#");
        assert_eq!(comment_style("ts").line, "//", "别名应归一");
    }

    #[test]
    fn fence_roundtrip_block_comment_dialects() {
        let r = SourceRef::new("main.hsl", 15, "graph_MyAgent");
        for lang in ["markdown", "xml", "ocaml"] {
            let wrapped = wrap_editable(&r, "BODY", lang);
            let (parsed, body) =
                extract_fence(&wrapped).unwrap_or_else(|| panic!("{lang} 围栏应可解析"));
            assert_eq!(
                (parsed.file.as_str(), parsed.line, parsed.block.as_str()),
                ("main.hsl", 15, "graph_MyAgent"),
                "{lang}"
            );
            assert_eq!(body, "BODY", "{lang}");
        }
    }

    #[test]
    fn generated_header_has_no_comment_prefix() {
        // 回归锁定：各后端自己加注释前缀，这里若再带一层就是 `// # @dhv:generated`
        let h = generated_header("java");
        assert!(h.starts_with(GENERATED_MARK), "{h}");
    }
}
