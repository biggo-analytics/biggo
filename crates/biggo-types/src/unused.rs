//! Values that a program computes and nothing uses. A statement is there for what it does, so
//! one that only gives a value is a mistake: a line that was meant to go on from the line
//! above, a pipeline without `print`, a `==` where a `let` was meant.

use biggo_syntax::ast::{self, BinaryOp};
use biggo_syntax::{Span, TokenKind};

use crate::check::Cx;
use crate::hir::{Expr, ExprKind};
use crate::ty::Type;

/// A statement whose value is dropped: its place among the statements around it, and the part
/// of it that gives the value.
pub(crate) struct Unused {
    index: usize,
    span: Span,
    what: What,
}

enum What {
    Table,
    /// A function that is named and not called.
    Function,
    /// `x == 1`, which might have been meant to give `x` a value.
    Comparison,
    Value,
}

/// The part of an expression whose value is lost when that of the expression is. `None` if the
/// expression may be there for what it does: any call of a function of the program may.
pub(crate) fn lost(expr: &Expr) -> Option<&Expr> {
    match &expr.kind {
        _ if matches!(expr.ty, Type::Error) => None,
        ExprKind::Unit | ExprKind::Error | ExprKind::Call(..) => None,
        ExprKind::Builtin(builtin, _) if builtin.acts() => None,
        ExprKind::Block(_, value) => lost(value.as_deref()?),
        ExprKind::With(_, _, body) => lost(body),
        // The value of an `if` without `else` is always lost, which `if_expr` looks at.
        ExprKind::If(_, _, None) => None,
        ExprKind::If(_, then, Some(otherwise)) => lost(then).or_else(|| lost(otherwise)),
        // The right side may be there for what it does, as in `path ?? fail("no path")`.
        ExprKind::Binary(BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce, _, right)
        | ExprKind::ToFloat(right)
        | ExprKind::Convert(_, right) => lost(right).map(|_| expr),
        _ => Some(expr),
    }
}

impl Unused {
    /// The value that is lost when nothing uses that of `expr`, the statement at `index`.
    pub(crate) fn of(expr: &Expr, index: usize) -> Option<Unused> {
        let lost = lost(expr)?;
        let what = match (&lost.kind, &lost.ty) {
            (_, Type::Table(_) | Type::Grouped(_)) => What::Table,
            (_, Type::Fn(_)) => What::Function,
            (ExprKind::Binary(BinaryOp::Eq, left, _), _)
                if matches!(left.kind, ExprKind::Local(_) | ExprKind::Global(..)) =>
            {
                What::Comparison
            }
            _ => What::Value,
        };
        Some(Unused {
            index,
            span: lost.span,
            what,
        })
    }
}

/// How a token looks that begins a statement and could as well go on from the line above.
fn continues(first: TokenKind) -> Option<&'static str> {
    match first {
        TokenKind::Minus => Some("-"),
        TokenKind::LParen => Some("("),
        TokenKind::LBracket => Some("["),
        _ => None,
    }
}

impl Cx<'_> {
    /// Reports the values among those of `stmts` that nothing uses. `block` says whether the
    /// statements are those of a block, whose last statement gives its value.
    pub(crate) fn report_unused(&mut self, stmts: &[ast::Stmt], unused: Vec<Unused>, block: bool) {
        // Lines that were meant to be one expression get one message, at the first of them.
        let mut covered = None;
        for Unused { index, span, what } in unused {
            // What else is wrong with the statement matters more.
            let whole = stmts[index].span;
            if self.reported_in(whole) {
                continue;
            }
            let opens = |index: usize| continues(stmts.get(index)?.first);
            let after = opens(index + 1);
            if covered == Some(index) {
                covered = after.map(|_| index + 1);
                continue;
            }
            covered = after.map(|_| index + 1);
            let before = opens(index).filter(|_| index > 0);
            let message = match (before, after, what) {
                (Some(token), ..) => {
                    let or = match token {
                        "-" => "move the `-` to the end of the line above".to_string(),
                        _ => format!("write the `{token}` on the line above"),
                    };
                    format!(
                        "this value is not used, as a line that begins with `{token}` starts a \
                         new statement; to go on from the line above, put the whole expression \
                         in parentheses, or {or}"
                    )
                }
                (None, Some(token), _) => {
                    let or = match token {
                        "-" => "move the `-` to the end of this line".to_string(),
                        _ => format!("write the `{token}` on this line"),
                    };
                    format!(
                        "this value is not used, as the next line begins with `{token}`, which \
                         starts a new statement; put the whole expression in parentheses, or {or}"
                    )
                }
                (None, None, What::Table) => {
                    "this table is not used; to show it, add `|> print()`".to_string()
                }
                (None, None, What::Function) => {
                    "this function is not called; a call has parentheses, as in `f()`".to_string()
                }
                (None, None, What::Comparison) => {
                    "this comparison is not used; `==` compares, and `let name = value` gives a \
                     name a value"
                        .to_string()
                }
                (None, None, What::Value) if block => {
                    "this value is not used; the value of a block is that of its last statement"
                        .to_string()
                }
                (None, None, What::Value) => {
                    "this value is not used; to show it, give it to `print`".to_string()
                }
            };
            self.error(span, message);
        }
    }
}
