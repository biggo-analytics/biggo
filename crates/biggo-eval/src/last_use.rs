//! Finds where a function reads each of its variables for the last time, so that the value can be
//! moved out of the variable there instead of being copied. A map that nobody else can see can
//! then be changed in place: without this, a `fold` that puts one entry after another into a map
//! would copy the whole map for each.

use std::collections::HashSet;
use std::ptr;

use biggo_plan::Reach;
use biggo_types::Type;
use biggo_types::hir::{Callee, Expr, ExprKind, Stmt};

/// The expressions that read a variable for the last time, by their addresses.
#[derive(Default)]
pub struct LastUses(HashSet<*const Expr>);

impl LastUses {
    /// Those in the body of a function. The code of a body runs once per call: a loop is a call
    /// of another function for each item, which has copies of the variables that it captures.
    pub fn of(body: &Expr) -> Self {
        let mut found = Self::default();
        found.walk(body, &mut HashSet::new());
        found
    }

    pub fn contains(&self, expr: &Expr) -> bool {
        self.0.contains(&ptr::from_ref(expr))
    }

    /// Goes through `expr` against the order in which it is evaluated. `live` holds the
    /// variables that may still be read after the place it has come to.
    fn walk(&mut self, expr: &Expr, live: &mut HashSet<u32>) {
        match &expr.kind {
            ExprKind::Local(local) => {
                if live.insert(*local) && is_shared(&expr.ty) {
                    self.0.insert(ptr::from_ref(expr));
                }
            }
            ExprKind::List(items)
            | ExprKind::Record(_, items)
            | ExprKind::Closure(_, items)
            | ExprKind::Builtin(_, items)
            | ExprKind::Scalar(_, items) => self.walk_all(items, live),
            ExprKind::Neg(inner)
            | ExprKind::Not(inner)
            | ExprKind::ToFloat(inner)
            | ExprKind::Convert(_, inner)
            | ExprKind::Field(inner, _) => self.walk(inner, live),
            // The right operand of `and`, `or` and `??` may be passed over. What it reads then
            // stays in its variable, which does no harm.
            ExprKind::Binary(_, left, right) | ExprKind::Index(left, right) => {
                self.walk(right, live);
                self.walk(left, live);
            }
            ExprKind::If(cond, then, otherwise) => {
                let mut other = live.clone();
                self.walk(then, live);
                if let Some(otherwise) = otherwise {
                    self.walk(otherwise, &mut other);
                }
                live.extend(other);
                self.walk(cond, live);
            }
            ExprKind::Block(stmts, value) => {
                if let Some(value) = value {
                    self.walk(value, live);
                }
                for stmt in stmts.iter().rev() {
                    let (Stmt::Let(_, value) | Stmt::Global(_, value) | Stmt::Expr(value)) = stmt;
                    self.walk(value, live);
                }
            }
            ExprKind::Call(callee, args) => {
                for arg in args.iter().rev() {
                    self.walk(&arg.value, live);
                }
                if let Callee::Value(callee) = callee {
                    self.walk(callee, live);
                }
            }
            ExprKind::Map(entries) => {
                for (key, value) in entries.iter().rev() {
                    self.walk(value, live);
                    self.walk(key, live);
                }
            }
            ExprKind::Table(table) => {
                self.walk_all(&table.params, live);
                self.walk_all(&table.inputs, live);
            }
            ExprKind::Agg(_, args) => self.walk_all(args, live),
            ExprKind::Window(_, arg, reach) => {
                if let Reach::Time(time) = reach {
                    self.walk(time, live);
                }
                if let Some(arg) = arg {
                    self.walk(arg, live);
                }
            }
            ExprKind::Unit
            | ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Date(_)
            | ExprKind::DateTime(_)
            | ExprKind::Decimal(_)
            | ExprKind::Capture(_)
            | ExprKind::SelfFn
            | ExprKind::Global(..)
            | ExprKind::Function(_)
            | ExprKind::Column(_)
            | ExprKind::With(..)
            | ExprKind::Error => {}
        }
    }

    fn walk_all(&mut self, exprs: &[Expr], live: &mut HashSet<u32>) {
        for expr in exprs.iter().rev() {
            self.walk(expr, live);
        }
    }
}

/// Whether values of a type stand behind a pointer that counts who holds them. Others are as
/// quick to copy as to move.
fn is_shared(ty: &Type) -> bool {
    matches!(ty.split_null().0, Type::Map(..) | Type::List(_))
}
