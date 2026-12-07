// ============================================================================
// dhv/src/codegen/contract_tier/script.rs — 契约层 · 脚本 / 动态语言组
// ----------------------------------------------------------------------------
// JavaScript / PHP / Lua / Perl / Bash / PowerShell / R / Groovy。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的文件级前导
// 与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言回落到
// 旧 contract.rs 模板。
// ============================================================================

use super::Cx;
use crate::ast::Item;

/// 本组已移植的语言（空 = 全部回落旧模板）
pub(super) const LANGS: &[&str] = &[];

/// 文件级前导：围栏之前必须最先出现的内容（php 的 `<?php`、bash 的 shebang …）
pub(super) fn file_preamble(_cx: &Cx) -> String {
    String::new()
}

/// 单个逻辑项的声明（围栏内的正文）
pub(super) fn emit_item(_cx: &Cx, _item: &Item) -> Result<String, String> {
    Err("script 组契约打印器尚未移植任何语言".into())
}

/// 文件级收尾：围栏之后的内容（perl 的 `1;` …）
pub(super) fn file_postscript(_cx: &Cx) -> String {
    String::new()
}
