// ============================================================================
// dhv/src/codegen/contract_tier/typed.rs — 契约层 · 类型化系统语言组
// ----------------------------------------------------------------------------
// Zig / Nim / Crystal / D / VB / Objective-C。
// 每个语言的声明形态与 dhv-ts decls.ts 的同名 case 逐条对齐（structDecl / enumDecl /
// traitDecl / fnDecl / constDecl / typealiasDecl / graphDecl + emitFile 的文件级前导
// 与收尾）。移植一个语言 = 把它加进 LANGS 并实现对应分支；未进 LANGS 的语言回落到
// 旧 contract.rs 模板。
// ============================================================================

use super::{Cx, Emitted};
use crate::ast::Item;

/// 本组已移植的语言（空 = 全部回落旧模板）
pub(super) const LANGS: &[&str] = &[];

/// 投射一个逻辑项：围栏外的文件级前导 / 收尾 + 围栏内的声明正文
pub(super) fn emit_item(_cx: &Cx, _item: &Item) -> Result<Emitted, String> {
    Err("typed 组契约打印器尚未移植任何语言".into())
}
