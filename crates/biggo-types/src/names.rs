//! What to say of a name that means nothing where it is written: the name that was probably
//! meant, the names that there are, and a column that is written in quotes.

use std::sync::Arc;

use biggo_plan::{Schema, nearest, scalar};
use biggo_syntax::ast::{BinaryOp, Date};
use biggo_syntax::{Name, Quoted, Span, Symbol, foreign};

use crate::check::{Cx, Top};
use crate::hir::{Expr, ExprKind};
use crate::ty::Type;
use crate::verbs::{builtin_names, is_builtin_name};

/// How many names a message lists at most.
const LISTED: usize = 12;

/// For how many errors of a program a similar name is looked for among those in reach. Each
/// search goes through all of them, and the errors after so many others are hardly read.
const SEARCHES: usize = 100;

/// Built-in functions that are called with nothing in the parentheses.
const BARE: [&str; 10] = [
    "count",
    "cum_count",
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "today",
    "now",
    "pi",
    "args",
];

/// The names, with commas between them. Of a long list, only the first ones.
pub(crate) fn listed<'n>(names: impl ExactSizeIterator<Item = &'n str>) -> String {
    let count = names.len();
    // Leaving out one or two saves nothing.
    let shown = if count > LISTED + 2 { LISTED } else { count };
    let mut list = names.take(shown).collect::<Vec<_>>().join(", ");
    if shown < count {
        list.push_str(&format!(" and {} more", count - shown));
    }
    list
}

/// What to add to a message about a name that is not among `known`, which `are` introduces:
/// the one that was probably meant, or all of them.
pub(crate) fn instead<'n>(
    name: &str,
    are: &str,
    known: impl ExactSizeIterator<Item = &'n str> + Clone,
) -> String {
    match nearest(name, known.clone()) {
        Some(near) => format!("; did you mean `{near}`?"),
        None if known.len() == 0 => String::new(),
        None => format!("; {are} {}", listed(known)),
    }
}

/// What to say of a column that the table does not have.
pub(crate) fn no_column(name: &str, schema: &Schema) -> String {
    let columns = schema.names().map(|name| &**name).collect::<Vec<_>>();
    let instead = instead(name, "its columns are", columns.into_iter());
    format!("the table has no column `{name}`{instead}")
}

/// What to say of the string that is the name of a column.
pub(crate) fn in_quotes(name: &str) -> String {
    let column = Name(name).to_string();
    let column = match column.starts_with('`') {
        true => format!("{column}, in backticks instead of quotes"),
        false => format!("`{column}`, without quotes"),
    };
    let text = Quoted(name);
    format!("{text} is a string, the same for every row; for the column write {column}")
}

/// The name of a column of `schema` that is written as a string in `expr`, and its place.
pub(crate) fn find_in_quotes(expr: &Expr, schema: &Schema) -> Option<(Arc<str>, Span)> {
    if let ExprKind::Str(text) = &expr.kind {
        let named = schema.field(text).is_some();
        return named.then(|| (text.clone(), expr.span));
    }
    let mut found = None;
    expr.for_each_child(&mut |child| {
        if found.is_none() {
            found = find_in_quotes(child, schema);
        }
    });
    found
}

impl Cx<'_> {
    /// What to say of `expr` if it is the name of a column of the table at hand, in quotes.
    pub(crate) fn quoted_column(&self, expr: &Expr) -> Option<String> {
        let ExprKind::Str(text) = &expr.kind else {
            return None;
        };
        let scope = self.columns.last()?;
        scope.schema.field(text).map(|_| in_quotes(text))
    }

    /// What to add to the message that `expr` has the wrong type.
    pub(crate) fn quoted_hint(&self, expr: &Expr) -> String {
        let said = self.quoted_column(expr);
        said.map_or(String::new(), |said| format!("; {said}"))
    }

    /// What to add to the message that an operator does not take these two types: how to
    /// write what a string stands for.
    pub(crate) fn literal_hint(&self, op: BinaryOp, left: &Expr, right: &Expr) -> String {
        for (text, other) in [(left, right), (right, left)] {
            if *text.ty.split_null().0 != Type::Str {
                continue;
            }
            if let Some(said) = self.quoted_column(text) {
                return format!("; {said}");
            }
            let written = match &text.kind {
                ExprKind::Str(text) => Some(text),
                _ => None,
            };
            // `"total: " + total`
            let added = op == BinaryOp::Add;
            const PUT: &str = "`f\"{a} {b}\"` puts values of any type into one string";
            let day = |text: &str| {
                let day = Date::parse(text).map(|date| format!("@{date}"));
                day.or_else(|| {
                    let moment = scalar::parse_datetime(text)?;
                    Some(format!("@{}", scalar::format_datetime(moment)))
                })
            };
            let hint = match (other.ty.split_null().0, written) {
                (Type::Date | Type::DateTime | Type::Duration, Some(text))
                    if day(text).is_some() =>
                {
                    let literal = day(text).unwrap_or_default();
                    format!("; a date is written without quotes, as in `{literal}`")
                }
                (Type::Date | Type::DateTime, Some(_)) if !added => {
                    "; a date is written without quotes, as in `@2026-01-31`".to_string()
                }
                (Type::Date | Type::DateTime | Type::Duration | Type::Bool, _) if added => {
                    format!("; {PUT}")
                }
                (Type::Date | Type::DateTime, None) => {
                    "; `to_date(s)` makes a date of a string".to_string()
                }
                (Type::Int | Type::Float | Type::Decimal, Some(text))
                    if text.trim().parse::<f64>().is_ok() =>
                {
                    format!("; a number is written without quotes: `{}`", text.trim())
                }
                (Type::Int | Type::Float | Type::Decimal, _) if added => {
                    format!("; {PUT}, and `to_int(s)` and `to_float(s)` make a number of a string")
                }
                (Type::Int | Type::Float | Type::Decimal, _) => {
                    "; `to_int(s)` and `to_float(s)` make a number of a string, and \
                     `to_string(x)` a string of a number"
                        .to_string()
                }
                _ => String::new(),
            };
            return hint;
        }
        String::new()
    }

    /// Checks that `key`, by which the rows of a table are sorted or split up, reads a column.
    /// One that does not is the same for every row, and does nothing.
    pub(crate) fn check_key(&mut self, key: &Expr, schema: &Schema) -> bool {
        if key.find_column_use().is_some() {
            return true;
        }
        let written = match key.kind {
            // In SQL a number stands for the column at that position.
            ExprKind::Int(place) => usize::try_from(place - 1).ok(),
            _ => Some(0),
        };
        let column = written.and_then(|place| schema.fields.get(place));
        let example = column.or(schema.fields.first()).map(|field| {
            let name = Name(&field.name).to_string();
            name.trim_matches('`').to_string()
        });
        let example = example.unwrap_or_default();
        let message = match (
            find_in_quotes(key, schema),
            &key.kind,
            key.ty.split_null().0,
        ) {
            (Some((name, _)), ..) => in_quotes(&name),
            (None, ExprKind::Int(place), _) => format!(
                "{place} is a number, the same for every row; a column is written by its name, \
                 as in `{example}`"
            ),
            (None, _, Type::Str) => format!(
                "this is a string, the same for every row; a column is written by its name, as \
                 in `{example}`, which cannot come from a variable"
            ),
            _ => format!(
                "this is the same for every row; what is wanted is a column, as in `{example}`"
            ),
        };
        self.error(key.span, message);
        false
    }

    /// Checks that `arg`, which the aggregate or window function `name` works on, is not a
    /// string that is the same for every row. A number may be: `sum(1)` counts rows.
    pub(crate) fn check_aggregated(&mut self, arg: &Expr, schema: &Schema, name: &str) -> bool {
        if arg.find_column_use().is_some() {
            return true;
        }
        let message = match find_in_quotes(arg, schema) {
            Some((name, _)) => in_quotes(&name),
            None if *arg.ty.split_null().0 == Type::Str => {
                format!("`{name}` works on a column, and this string is the same for every row")
            }
            None => return true,
        };
        self.error(arg.span, message);
        false
    }

    /// The variables and functions in reach, the nearest first, among which a similar name is
    /// looked for.
    fn in_reach(&self) -> Vec<Arc<str>> {
        let mut names = Vec::new();
        if self.error_count() >= SEARCHES {
            return names;
        }
        for frame in self.frames.iter().rev() {
            let locals = frame.scopes.iter().rev().flat_map(|scope| scope.iter());
            names.extend(locals.map(|local| self.text(local.name)));
            names.extend(frame.this.map(|(this, _)| self.text(this.name)));
        }
        let top = self.checker.scope.values.iter().rev();
        names.extend(top.map(|entry| self.text(entry.name)));
        names
    }

    /// The functions that can be called by name, those of the program, then the built-in ones,
    /// among which a similar name is looked for.
    fn callable(&self) -> Vec<Arc<str>> {
        let mut names = Vec::new();
        if self.error_count() >= SEARCHES {
            return names;
        }
        for frame in self.frames.iter().rev() {
            let locals = frame.scopes.iter().flatten();
            let functions = locals.filter(|local| matches!(local.ty, Type::Fn(_)));
            names.extend(functions.map(|local| self.text(local.name)));
            names.extend(frame.this.map(|(this, _)| self.text(this.name)));
        }
        let top = self.checker.scope.values.iter().rev();
        let functions = top.filter(|entry| match &entry.is {
            Top::Function(_) | Top::Generic(_) => true,
            Top::Global(_, ty) => matches!(ty, Type::Fn(_)),
            Top::Module(_) => false,
        });
        names.extend(functions.map(|entry| self.text(entry.name)));
        names.extend(builtin_names().into_iter().map(Arc::from));
        names
    }

    /// Reports a name that is not that of a column or a variable in reach.
    pub(crate) fn undefined_name(&mut self, span: Span, name: Symbol) -> Expr {
        let text = self.text(name);
        let schema = self.columns.last().map(|scope| scope.schema.clone());
        let reach = self.in_reach();
        let reach = reach.iter().map(|name| &**name);
        let mut message = match &schema {
            None => {
                if is_builtin_name(&text) {
                    let message = format!(
                        "`{text}` is a built-in function, which can only be called; \
                         to pass it along, wrap it in a function: `fn(x) {{ {text}(x) }}`"
                    );
                    return self.error(span, message);
                }
                let near = nearest(&text, reach);
                let near = near.map(|near| format!("; did you mean `{near}`?"));
                format!("undefined name `{text}`{}", near.unwrap_or_default())
            }
            Some(schema) => {
                let columns: Vec<&str> = schema.names().map(|name| &**name).collect();
                // A column that is close is meant more often than a variable.
                let near = nearest(&text, columns.iter().copied()).or(nearest(&text, reach));
                match near {
                    Some(near) => {
                        format!("there is no column or variable `{text}`; did you mean `{near}`?")
                    }
                    None => format!(
                        "there is no column or variable `{text}`; the table has {}",
                        listed(columns.into_iter())
                    ),
                }
            }
        };
        if let Some(member) = self.in_modules(name, false) {
            message = format!("undefined name `{text}`; did you mean `{member}`?");
        } else if let Some(advice) = foreign::name(&text) {
            message = format!("undefined name `{text}`; {advice}");
        } else if schema.is_some() && is_builtin_name(&text) {
            let inside = if BARE.contains(&&*text) { "" } else { "..." };
            message.push_str(&format!(
                "; the function of that name is called, as in `{text}({inside})`"
            ));
        }
        self.error(span, message)
    }

    /// What to say of a value of type `ty`, which has no fields, when `name` is asked of it.
    pub(crate) fn no_fields(&self, ty: &Type, name: &str) -> String {
        let of = match ty {
            // The columns of a table make a long type.
            Type::Table(schema) if schema.field(name).is_some() => {
                return format!(
                    "a table has no fields; a column is named inside an operation on the table, \
                     as in `table |> select({name})`"
                );
            }
            Type::Table(_) | Type::Grouped(_) => "a table".to_string(),
            _ => format!("a value of type {ty}"),
        };
        match is_builtin_name(name) {
            // `name.upper()`, as in a language with methods.
            true => format!(
                "{of} has no field `{name}`; a function is called as in `{name}(x)` or \
                 `x |> {name}()`"
            ),
            false => format!("{of} has no field `{name}`"),
        }
    }

    /// What to say of a function that there is not.
    pub(crate) fn undefined_function(&self, name: Symbol) -> String {
        let member = self.in_modules(name, true);
        let name = &*self.text(name);
        if let Some(member) = member {
            return format!("undefined function `{name}`; did you mean `{member}`?");
        }
        if let Some(advice) = foreign::function(name) {
            return format!("undefined function `{name}`; {advice}");
        }
        let callable = self.callable();
        match nearest(name, callable.iter().map(|name| &**name)) {
            Some(near) => format!("undefined function `{name}`; did you mean `{near}`?"),
            None => format!("undefined function `{name}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_names_functions_that_there_are() {
        for advice in foreign::all() {
            // The text between backticks is code.
            for code in advice.split('`').skip(1).step_by(2) {
                let calls = code.split('(');
                let words = calls.map(|before| {
                    let start = before.rfind(|c: char| !(c.is_alphanumeric() || c == '_'));
                    &before[start.map_or(0, |at| at + 1)..]
                });
                // What comes after the last parenthesis is not called.
                let called = code.matches('(').count();
                for word in words.take(called) {
                    let known = ["", "fn", "double", "f"].contains(&word) || is_builtin_name(word);
                    assert!(known, "`{word}` in {advice:?}");
                }
            }
        }
    }

    #[test]
    fn a_long_list_of_names_is_cut() {
        let names: Vec<String> = (1..=20).map(|n| format!("c{n}")).collect();
        let of = |count: usize| listed(names[..count].iter().map(String::as_str));
        assert_eq!(of(2), "c1, c2");
        assert!(of(14).ends_with("c13, c14"));
        assert!(of(15).ends_with("c12 and 3 more"));
        let columns = names[..3].iter().map(String::as_str);
        assert_eq!(instead("c", "it has", columns), "; it has c1, c2, c3");
        assert_eq!(instead("c", "it has", [].into_iter()), "");
        let columns = ["region", "units"].into_iter();
        assert_eq!(
            instead("regoin", "it has", columns),
            "; did you mean `region`?"
        );
    }
}
