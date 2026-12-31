//! What the names in a call stand for that has a mistake, for an editor to show. The check of
//! such a call ends at the mistake, so its other arguments are looked at here.

use std::sync::Arc;

use biggo_plan::{AggFn, ScalarFn, Schema, WindowFn};
use biggo_syntax::ast::{self, BinaryOp, ExprId, Ident};

use crate::check::{ArgSrc, Call, Cx};
use crate::lists;
use crate::ty::Type;
use crate::uses::Meaning;
use crate::verbs::{ColumnScope, Mode};

/// What the names in an argument of a built-in function can stand for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reads {
    /// What they do around the call.
    Around,
    /// What is in reach there, but no column.
    Values,
    /// Columns of the table that the call works on, and nothing else.
    Columns,
    /// Those columns, and what is in reach.
    Rows,
}

/// What the names in the argument at `place` of a call of `function` can stand for, where `name`
/// is what the call gives it to. `None` if there is no such function.
fn reads(function: &str, place: usize, name: Option<&str>) -> Option<Reads> {
    use Reads::*;
    let named = name.is_some();
    let reads = match function {
        "where" | "derive" | "agg" | "window" | "linreg" => Rows,
        "sort" if !named => Rows,
        "select" | "group" if named => Rows,
        "select" | "group" | "drop" | "rename" | "distinct" => Columns,
        "count_by" | "drop_nulls" | "assert_unique" | "assert_no_nulls" => Columns,
        "unpivot" | "complete" if !named => Columns,
        "histogram" | "explode" if place == 1 => Columns,
        "pivot" => match place {
            1 => Columns,
            2 => Values,
            _ => Rows,
        },
        "join" => match name {
            Some("on" | "left_on" | "right_on" | "asof") => Columns,
            _ => Values,
        },
        "sort" | "unpivot" | "complete" | "histogram" | "explode" => Values,
        "take" | "skip" | "tail" | "sample" | "union" | "intersect" | "except" => Values,
        "fill_nulls" | "columns" | "scalar" | "date_range" => Values,
        "print" | "collect" | "explain" | "describe" | "to_markdown" | "to_html" => Values,
        "read_csv" | "read_parquet" | "read_json" | "read_sql" | "read_excel" => Values,
        "write_csv" | "write_parquet" | "write_json" | "write_sql" | "write_excel" => Values,
        "write_markdown" | "write_html" | "write_text" | "read_text" => Values,
        "exists" | "list_files" | "args" | "env" => Values,
        "len" | "range" | "map" | "filter" | "fold" | "each" | "keys" | "values" => Values,
        "put" | "has_key" | "to_rows" | "from_rows" => Values,
        "assert" | "assert_eq" | "fail" => Values,
        "split" if place > 0 => Values,
        "split" | "between" | "clamp" | "pi" | "today" | "now" | "desc" | "asc" => Around,
        "count_if" | "any" | "all" | "count_null" | "weighted_mean" => Around,
        name if lists::OWN.contains(&name) => Values,
        name if ScalarFn::from_name(name).is_some() => Around,
        name if WindowFn::from_name(name).is_some() || AggFn::from_name(name).is_some() => Around,
        _ => return None,
    };
    Some(match reads {
        // The table itself.
        Columns | Rows if place == 0 && !named => Values,
        reads => reads,
    })
}

impl Cx<'_> {
    /// Looks for an editor into the arguments of `call` that its check did not come to: a call
    /// with too few arguments is given up as a whole, and so is one of a list whose type is
    /// not known.
    pub(crate) fn look_into(&mut self, call: &Call, failed: bool) {
        for (place, arg) in call.args.iter().enumerate() {
            let asked = self.names.is_none() && self.asked_at(self.ast.span(arg.value));
            if asked || failed && self.left_out(arg.value) {
                self.look_at(call, place);
            }
        }
    }

    /// Whether the names in the expression `id` are wanted, and the check did not come to it.
    pub(crate) fn left_out(&self, id: ExprId) -> bool {
        self.uses.is_some() && self.types[id.index()].is_none()
    }

    /// Checks the expression `id` for the names in it. What is wrong there is not reported.
    pub(crate) fn names_in(&mut self, id: ExprId) {
        let errors = self.diags.len();
        self.expr(id);
        self.diags.truncate(errors);
    }

    /// Checks the argument of `call` at `place` for the names in it alone.
    fn look_at(&mut self, call: &Call, place: usize) {
        let ArgSrc { name, value } = call.args[place];
        let given_to = name.map(|name| self.text(name.name));
        let first = self.types[call.args[0].value.index()].as_ref();
        let grouped = matches!(first, Some(Type::Grouped(_)));
        let known = self.columns_of(call, 0);
        let reads = reads(call.name, place, given_to.as_deref()).or_else(|| {
            // A function that there is not works on columns if it is given a table.
            let table = known.is_some() || first.is_none_or(Type::is_error);
            let around = self.columns.is_empty() && (place == 0 || !table);
            around.then_some(Reads::Around)
        });
        match reads {
            Some(Reads::Around) => return self.names_in(value),
            Some(Reads::Values) => {
                let columns = std::mem::take(&mut self.columns);
                self.names_in(value);
                self.columns = columns;
                return;
            }
            Some(Reads::Columns) => {
                let whole = match (call.name, given_to.as_deref()) {
                    ("join", Some("left_on")) => self.columns_in(value, known.as_deref()),
                    ("join", side) => {
                        let right = self.columns_of(call, 1);
                        match side {
                            Some("right_on") => self.columns_in(value, right.as_deref()),
                            _ => self.keys_in(value, known.as_deref(), right.as_deref()),
                        }
                    }
                    _ => self.columns_in(value, known.as_deref()),
                };
                if whole {
                    return;
                }
            }
            Some(Reads::Rows) | None => {}
        }
        let mode = match (call.name, given_to.as_deref()) {
            ("window", Some("by" | "order")) => Mode::Row,
            ("window", _) => Mode::Window,
            (name, _) if reads.is_some() && !matches!(name, "agg" | "pivot") => Mode::Row,
            _ => Mode::Agg {
                grouped,
                totals: false,
            },
        };
        // The columns are those of the table, and nothing else can be meant by their names.
        let certain = reads.is_some()
            && known.is_some()
            && (!grouped || matches!(call.name, "agg" | "pivot"))
            && call.name != "join";
        let around = self.columns.last().filter(|_| reads.is_none());
        let around = around.map(|scope| scope.schema.clone());
        let schema = known.or(around).unwrap_or_default();
        self.columns.push(ColumnScope {
            guessed: (!certain).then(|| self.ast.span(value)),
            ..ColumnScope::new(&schema, mode)
        });
        self.names_in(value);
        self.columns.pop();
    }

    /// The columns of the table that is the argument of `call` at `place`, if they are known.
    fn columns_of(&self, call: &Call, place: usize) -> Option<Arc<Schema>> {
        let table = call.args.get(place).filter(|arg| arg.name.is_none())?;
        match self.types[table.value.index()].as_ref()? {
            Type::Table(schema) => Some(schema.clone()),
            Type::Grouped(grouped) => Some(Arc::new(grouped.columns())),
            _ => None,
        }
    }

    /// Notes a name, or each one of a list of names, as a column of `table`. Returns whether
    /// `value` is nothing else.
    fn columns_in(&mut self, value: ExprId, table: Option<&Schema>) -> bool {
        match self.ast.expr(value) {
            ast::Expr::Name(name) => {
                let known = table.is_some_and(|table| table.field(&self.text(*name)).is_some());
                if let Some(table) = table {
                    self.offer_columns(value, table);
                }
                if !known {
                    let span = self.ast.span(value);
                    let name = Ident { name: *name, span };
                    self.note(name, None, Meaning::Column(Type::Error));
                }
                // One who asks what can be written here has got no answer from an unknown table.
                table.is_some() || self.uses.is_some()
            }
            ast::Expr::List(items) => {
                let items = items.iter().map(|item| self.columns_in(*item, table));
                items.fold(true, |all, item| all & item)
            }
            _ => false,
        }
    }

    /// The same for the keys of a join, which can compare a column of the `left` table with one
    /// of the `right` one.
    fn keys_in(&mut self, value: ExprId, left: Option<&Schema>, right: Option<&Schema>) -> bool {
        use BinaryOp::{And, Eq, Ge, Gt, Le, Lt};
        match self.ast.expr(value) {
            ast::Expr::List(items) => {
                let items = items.iter().map(|item| self.keys_in(*item, left, right));
                items.fold(true, |all, item| all & item)
            }
            ast::Expr::Binary { op: And, lhs, rhs } => {
                self.keys_in(*lhs, left, right) & self.keys_in(*rhs, left, right)
            }
            ast::Expr::Binary {
                op: Eq | Lt | Le | Gt | Ge,
                lhs,
                rhs,
            } => self.columns_in(*lhs, left) & self.columns_in(*rhs, right),
            _ => self.columns_in(value, left),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reads;
    use crate::verbs::builtin_names;

    #[test]
    fn every_function_says_what_its_arguments_read() {
        let mut names = builtin_names();
        names.retain(|name| (0..4).any(|place| reads(name, place, None).is_none()));
        assert!(names.is_empty(), "add to `reads` in broken.rs: {names:?}");
    }
}
