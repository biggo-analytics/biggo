//! What a query needs of the values that the program computes before it runs.
//!
//! In `since == "" or day >= to_date(since)` both the test of `since` and the date read no
//! column, so the program computes them once, before the query. But the test is there because
//! `to_date("")` stops the program. So a value is computed only where the parts of the
//! expression before it ask for it, as far as those read no column either.

use biggo_plan::{BinaryOp, ScalarFn};

use crate::check::Cx;
use crate::hir::{Builtin, Callee, Expr, ExprKind, Stmt};
use crate::ty::Type;

/// How many conditions at most guard one value. Each value repeats its own, so the many
/// branches of a long `match` would take space with the square of their number.
const MOST: usize = 100;

/// How deep the calls of functions in a condition may go.
const DEPTH: usize = 8;

/// For which values of the first operand an operator needs another one.
#[derive(Clone, Copy)]
pub(crate) enum When {
    True,
    NotTrue,
    NotFalse,
    Null,
}

impl When {
    /// For each operand of `kind` after the first, when it is needed.
    pub(crate) fn of(kind: &ExprKind) -> &'static [When] {
        match kind {
            ExprKind::Binary(BinaryOp::And, ..) => &[When::NotFalse],
            ExprKind::Binary(BinaryOp::Or, ..) => &[When::NotTrue],
            ExprKind::Binary(BinaryOp::Coalesce, ..) => &[When::Null],
            ExprKind::If(..) => &[When::True, When::NotTrue],
            _ => &[],
        }
    }

    /// The condition that `first` has such a value, which is never null itself.
    pub(crate) fn condition(self, first: &Expr) -> Expr {
        let span = first.span;
        let make = |kind| Expr::new(kind, Type::Bool, span);
        let or = |fallback: bool| {
            if first.ty == Type::Bool {
                return first.clone();
            }
            let fallback = Box::new(make(ExprKind::Bool(fallback)));
            let kind = ExprKind::Binary(BinaryOp::Coalesce, Box::new(first.clone()), fallback);
            make(kind)
        };
        match self {
            When::True => or(false),
            When::NotTrue => make(ExprKind::Not(Box::new(or(false)))),
            When::NotFalse => or(true),
            When::Null => make(ExprKind::Scalar(ScalarFn::IsNull, vec![first.clone()])),
        }
    }
}

/// Whether computing an expression is more than reading a value that is there: it can stop
/// the program, or do something.
fn computes(expr: &Expr) -> bool {
    use ExprKind::*;
    let own = match &expr.kind {
        Null | Bool(_) | Int(_) | Float(_) | Str(_) | Date(_) | DateTime(_) | Decimal(_)
        | Local(_) | Capture(_) | Global(..) | List(_) | Not(_) | ToFloat(_) | Field(..) => false,
        Binary(op, ..) => {
            !op.is_comparison() && !matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce)
        }
        _ => true,
    };
    let mut any = own;
    expr.for_each_child(&mut |child| any = any || computes(child));
    any
}

impl Cx<'_> {
    /// Whether an expression may be computed once more: it does nothing but give a value,
    /// always the same one, and does not run a query for it.
    pub(crate) fn repeatable(&self, expr: &Expr) -> bool {
        self.repeatable_in(expr, 0)
    }

    fn repeatable_in(&self, expr: &Expr, depth: usize) -> bool {
        use ExprKind::*;
        let own = match &expr.kind {
            Unit | SelfFn | Function(_) | Column(_) | Agg(..) | Window(..) | Closure(..)
            | Table(_) | Error => false,
            Block(stmts, value) => {
                value.is_some() && stmts.iter().all(|stmt| matches!(stmt, Stmt::Let(..)))
            }
            Call(Callee::Function(id), _) if depth < DEPTH => {
                let (_, body) = self.function_signature(*id);
                body.is_some_and(|body| self.repeatable_in(&body, depth + 1))
            }
            Call(..) => false,
            Builtin(function, _) => matches!(
                function,
                self::Builtin::Len
                    | self::Builtin::HasKey
                    | self::Builtin::Args
                    | self::Builtin::Env
                    | self::Builtin::Today
                    | self::Builtin::Now
            ),
            _ => true,
        };
        let mut all = own;
        expr.for_each_child(&mut |child| all = all && self.repeatable_in(child, depth));
        all
    }

    /// `value`, which the program computes for a query, as it is computed: only if every
    /// condition before it asks for it, and otherwise `unused`, which nothing reads.
    pub(crate) fn guarded(&self, value: Expr, unused: ExprKind) -> Expr {
        if self.guards.is_empty() || self.guards.len() > MOST || !computes(&value) {
            return value;
        }
        let (ty, span) = (value.ty.clone(), value.span);
        let mut result = value;
        for guard in self.guards.iter().rev() {
            let nothing = Expr::new(unused.clone(), ty.clone(), span);
            let kind = ExprKind::If(
                Box::new(guard.clone()),
                Box::new(result),
                Some(Box::new(nothing)),
            );
            result = Expr::new(kind, ty.clone(), span);
        }
        result
    }
}
