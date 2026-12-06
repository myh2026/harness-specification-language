//! v0.2.73 回归：async 块与 async 闭包的解析完整性。
//!
//! 背景：`async { 11; 12 }` 的块体曾被 dhv 整体静默丢弃 —— parser 没有跳过
//! `async_kw` 包裹层，把关键字 token 当成了块体（`AsyncBlock.body` 恒为
//! `stmts: [] / tail: None`，`async move` 的 is_move 恒为 false）。类型检查与
//! 后端看到的是一个空块，且全程无任何诊断。值级对拍语料（values/control_flow.hsl）
//! 首次把 async 块纳入对拍面即失配。

use dhv::ast::{BlockExpr, Expr, ExprKind, Item, Stmt, TopLevel};
use dhv::parser::parse;

/// 取 `fn main() { let a = <init>; }` 的 init 表达式
fn let_init(src: &str) -> Expr {
    let ast = parse(0, src).expect("input must parse");
    let [TopLevel::Item(Item::Fn(f))] = ast.items.as_slice() else {
        panic!("expected a single fn item");
    };
    let body: &BlockExpr = f.body.as_ref().expect("fn body");
    let [Stmt::Let(l)] = body.stmts.as_slice() else {
        panic!("expected a single let statement");
    };
    l.init.clone().expect("let init")
}

/// 整数字面量表达式的值（非字面量返回 None）
fn int_of(e: &Expr) -> Option<i128> {
    match &e.kind {
        ExprKind::Literal(dhv::ast::Literal {
            kind: dhv::ast::LiteralKind::Int { value, .. },
            ..
        }) => Some(*value),
        _ => None,
    }
}

#[test]
fn async_block_body_is_kept() {
    let e = let_init("fn main() { let a = async { 11; 12 }; }");
    let ExprKind::AsyncBlock { is_move, body } = e.kind else {
        panic!("expected AsyncBlock, got {:?}", e.kind);
    };
    assert!(!is_move, "plain async block must not be move");
    // 语句 `11;` 与尾表达式 `12` 都必须在 —— 此前 body 恒为空
    assert_eq!(
        body.stmts.len(),
        1,
        "async block statement was dropped: {body:?}"
    );
    match &body.stmts[0] {
        Stmt::Expr { expr, .. } => assert_eq!(int_of(expr), Some(11)),
        other => panic!("expected expression statement, got {other:?}"),
    }
    let tail = body
        .tail
        .as_ref()
        .expect("async block tail expression was dropped");
    assert_eq!(int_of(tail), Some(12));
}

#[test]
fn async_move_block_sets_move() {
    let e = let_init("fn main() { let a = async move { 13; 14 }; }");
    let ExprKind::AsyncBlock { is_move, body } = e.kind else {
        panic!("expected AsyncBlock");
    };
    assert!(is_move, "`async move` must set is_move");
    assert_eq!(body.stmts.len(), 1);
    assert!(body.tail.is_some());
}

#[test]
fn async_closures_parse_with_both_prefix_orders() {
    for src in [
        "fn main() { let f = async || { 13 }; }",
        "fn main() { let f = async move || { 13 }; }",
        "fn main() { let f = move async || { 13 }; }",
        "fn main() { let f = move || { 13 }; }",
        "fn main() { let f = || { 13 }; }",
    ] {
        let e = let_init(src);
        let ExprKind::Closure {
            is_move, is_async, ..
        } = e.kind
        else {
            panic!("{src}: expected Closure");
        };
        let expect_async = src.contains("async");
        let expect_move = src.contains("move");
        assert_eq!(is_async, expect_async, "{src}: is_async");
        assert_eq!(is_move, expect_move, "{src}: is_move");
    }
}

#[test]
fn async_move_typed_closure_body_is_kept() {
    let ast = parse(
        0,
        "fn main() { let f = async move |x: i64| -> i64 { x + 13 }; }",
    )
    .expect("must parse");
    let [TopLevel::Item(Item::Fn(f))] = ast.items.as_slice() else {
        panic!("fn item")
    };
    let body = f.body.as_ref().expect("body");
    let [Stmt::Let(l)] = body.stmts.as_slice() else {
        panic!("let")
    };
    let ExprKind::Closure {
        params,
        ret,
        body,
        is_move,
        is_async,
    } = l.init.as_ref().expect("init").kind.clone()
    else {
        panic!("closure");
    };
    assert!(is_move && is_async);
    assert_eq!(params.len(), 1);
    assert!(ret.is_some());
    // 闭包体是块，块内有尾表达式 `x + 13`
    let ExprKind::Block(b) = body.kind else {
        panic!("closure body must be a block")
    };
    assert!(b.tail.is_some(), "closure body tail dropped");
}
