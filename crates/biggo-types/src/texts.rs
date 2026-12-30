//! Strings with values in them: `f"{n} of {total}"`.

use std::sync::Arc;

use biggo_plan::{Name, ScalarFn};
use biggo_syntax::Span;
use biggo_syntax::ast::{self, ExprId};

use crate::check::Cx;
use crate::hir::{Expr, ExprKind};
use crate::ty::Type;

impl Cx<'_> {
    /// Checks a string with `values` in it, and `texts` before, between and after them. It
    /// becomes a call of `concat`, which works on columns too. A value that can be null is a
    /// mistake: a text with a hole in it, or none at all, is seldom what was meant.
    pub(crate) fn interpolated(
        &mut self,
        span: Span,
        texts: &[Arc<str>],
        values: &[ExprId],
    ) -> Expr {
        let mut parts = Vec::with_capacity(texts.len() + values.len());
        let push = |parts: &mut Vec<Expr>, text: &Arc<str>| {
            if !text.is_empty() {
                parts.push(Expr::new(ExprKind::Str(text.clone()), Type::Str, span));
            }
        };
        let mut failed = false;
        for (before, value) in texts.iter().zip(values) {
            push(&mut parts, before);
            let part = self.expr(*value);
            if part.ty.is_error() {
                failed = true;
            } else if let Some(message) = self.not_written(*value, &part.ty) {
                self.error(part.span, message);
                failed = true;
            }
            parts.push(part);
        }
        push(
            &mut parts,
            texts.last().expect("a text after the last value"),
        );
        match failed {
            true => Expr::error(span),
            false => {
                let kind = ExprKind::Scalar(ScalarFn::Concat, parts);
                Expr::new(kind, Type::Str, span)
            }
        }
    }

    /// Why a value of type `ty` cannot stand in a string, if it cannot. `value` is where it is
    /// written.
    fn not_written(&self, value: ExprId, ty: &Type) -> Option<String> {
        let name = self.short_path(value).unwrap_or("x".into());
        Some(match ty {
            Type::Null => "this is null, which cannot stand in a string".to_string(),
            Type::Nullable(inner) if inner.to_col().is_some() => {
                let text = match **inner {
                    Type::Str => name,
                    _ => format!("to_string({name})"),
                };
                format!(
                    "this value can be null; say what stands in the string then, as in \
                     `{{{text} ?? \"-\"}}`"
                )
            }
            Type::List(item) if **item == Type::Str => format!(
                "a list cannot stand in a string; its items are put together as in \
                 `{{join({name}, \", \")}}`"
            ),
            Type::Unit => "this has no value that could stand in the string".to_string(),
            Type::Table(_) => format!(
                "a table cannot stand in a string; `to_markdown({name})` gives it as a text"
            ),
            ty if ty.to_col().is_some() => return None,
            ty => format!("a value of type {ty} cannot stand in a string"),
        })
    }

    /// An expression as it is written, if it is a name or the field of one.
    fn short_path(&self, id: ExprId) -> Option<String> {
        match self.ast.expr(id) {
            ast::Expr::Name(name) => Some(Name(&self.text(*name)).to_string()),
            ast::Expr::Field { base, name } => {
                let base = self.short_path(*base)?;
                Some(format!("{base}.{}", Name(&self.text(name.name))))
            }
            _ => None,
        }
    }
}
