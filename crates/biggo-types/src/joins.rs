//! `join`: which rows of two tables belong together, and what the columns of a pair are.

use std::sync::Arc;

use biggo_plan::{
    self as plan, AsOf, ColType, DataType, Field, JoinColumn, JoinKind, Origin, Scalar, Schema,
    TableOp,
};
use biggo_syntax::ast::{self, BinaryOp, ExprId};
use biggo_syntax::{Name, Span};

use crate::check::{Call, Cx};
use crate::hir::Expr;
use crate::names;

/// The kinds of join, as `how` names them.
const KINDS: [&str; 7] = ["inner", "left", "right", "full", "semi", "anti", "cross"];

/// A column of the left table and the column of the right one that it is compared with.
struct Pair {
    left: Field,
    right: Field,
}

impl Pair {
    /// Whether both go by one name, so that the result has one column for the two.
    fn is_shared(&self) -> bool {
        self.left.name == self.right.name
    }
}

/// What a call of `join` takes by name.
struct Given {
    on: Option<ExprId>,
    left_on: Option<ExprId>,
    right_on: Option<ExprId>,
    asof: Option<ExprId>,
    how: (&'static str, Span),
    /// The place of `expect = "one"`, if the call has it.
    expect: Option<Span>,
}

fn column(field: &Field) -> plan::Expr {
    plan::Expr::column(field.name.clone(), field.ty)
}

/// A key that is the same in every row.
fn any_row() -> (plan::Expr, plan::Expr) {
    let one = || plan::Expr::literal(Scalar::Int(1), ColType::required(DataType::Int));
    (one(), one())
}

impl Cx<'_> {
    fn join_args(&mut self, call: &Call) -> Option<Given> {
        let mut given = Given {
            on: None,
            left_on: None,
            right_on: None,
            asof: None,
            how: ("inner", call.span),
            expect: None,
        };
        for arg in &call.args[2..] {
            let span = self.ast.span(arg.value);
            let Some(name) = arg.name else {
                let message = "after its two tables, `join` takes `on`, `how`, `expect` and `asof` \
                               by name, as in `join(a, b, on = key)`";
                self.error(span, message);
                return None;
            };
            match &*self.text(name.name) {
                "on" => given.on = Some(arg.value),
                "left_on" => given.left_on = Some(arg.value),
                "right_on" => given.right_on = Some(arg.value),
                "asof" => given.asof = Some(arg.value),
                "how" => {
                    let kind = match self.ast.expr(arg.value) {
                        ast::Expr::Str(how) => KINDS.into_iter().find(|kind| *kind == &**how),
                        _ => None,
                    };
                    let Some(kind) = kind else {
                        let message = "`how` must be one of \"inner\", \"left\", \"right\", \
                                       \"full\", \"semi\", \"anti\", or \"cross\"";
                        self.error(span, message);
                        return None;
                    };
                    given.how = (kind, span);
                }
                "expect" => {
                    if !matches!(self.ast.expr(arg.value), ast::Expr::Str(what) if &**what == "one")
                    {
                        let message = "`expect` must be \"one\": the program then stops unless \
                                       each row of the left table gives one row of the result";
                        self.error(span, message);
                        return None;
                    }
                    given.expect = Some(span);
                }
                other => {
                    let message = format!("`join` has no argument `{other}`");
                    self.error(name.span, message);
                    return None;
                }
            }
        }
        Some(given)
    }

    /// The column of the left table, or of the right one, that a comparison names.
    fn compared_column(&mut self, value: ExprId, schema: &Schema, side: &str) -> Option<Field> {
        let span = self.ast.span(value);
        let ast = self.ast;
        let message = match ast.expr(value) {
            ast::Expr::Name(name) => {
                self.offer_columns(value, schema);
                let name = self.text(*name);
                if let Some(field) = schema.field(&name) {
                    return Some(field.clone());
                }
                let columns = schema.names().map(|name| &**name).collect::<Vec<_>>();
                let instead = names::instead(&name, "its columns are", columns.into_iter());
                format!("the {side} table of the join has no column `{name}`{instead}")
            }
            ast::Expr::Str(text) if schema.field(text).is_some() => names::in_quotes(text),
            _ => "`join` compares columns here; compute the column with `derive` first".into(),
        };
        self.error(span, message);
        None
    }

    /// The columns of a comparison: one of the left table, and one of the right.
    fn compared(
        &mut self,
        (whole, op): (ExprId, BinaryOp),
        (one, other): (ExprId, ExprId),
        (left, right): (&Schema, &Schema),
    ) -> Option<Pair> {
        // What is on the left of the sign is of the left table. Taking the two the other way
        // round where only that fits would give the join another meaning the day that one of
        // the tables gets a column more.
        if let (ast::Expr::Name(one), ast::Expr::Name(other)) =
            (self.ast.expr(one), self.ast.expr(other))
        {
            let (one, other) = (self.text(*one), self.text(*other));
            let fits = |a: &str, b: &str| left.field(a).is_some() && right.field(b).is_some();
            if !fits(&one, &other) && fits(&other, &one) {
                let op = match op {
                    BinaryOp::Lt => BinaryOp::Gt,
                    BinaryOp::Le => BinaryOp::Ge,
                    BinaryOp::Gt => BinaryOp::Lt,
                    BinaryOp::Ge => BinaryOp::Le,
                    op => op,
                };
                let message = format!(
                    "the column of the left table comes first: write `{} {} {}`",
                    Name(&other),
                    op.symbol(),
                    Name(&one)
                );
                self.error(self.ast.span(whole), message);
                return None;
            }
        }
        let one = self.compared_column(one, left, "left");
        let other = self.compared_column(other, right, "right");
        Some(Pair {
            left: one?,
            right: other?,
        })
    }

    /// The column that both tables have under the name that is the whole of `value`. `like`
    /// shows how two names are compared there.
    fn shared_column(
        &mut self,
        value: ExprId,
        name: Arc<str>,
        (left, right): (&Schema, &Schema),
        like: &str,
    ) -> Option<Pair> {
        let span = self.ast.span(value);
        // A name of the left table alone may be the start of a comparison.
        let mut offered = left.fields.clone();
        offered.sort_by_key(|field| right.field(&field.name).is_none());
        self.offer_columns(value, &Schema::new(offered));

        let all = |schema: &Schema| schema.names().cloned().collect::<Vec<_>>();
        let (which, are, known) = match (left.field(&name), right.field(&name)) {
            (Some(left), Some(right)) => {
                return Some(Pair {
                    left: left.clone(),
                    right: right.clone(),
                });
            }
            (Some(_), None) => ("the right one has no", "its columns are", all(right)),
            (None, Some(_)) => ("the left one has no", "its columns are", all(left)),
            (None, None) => {
                let mut shared = all(left);
                shared.retain(|name| right.field(name).is_some());
                ("neither has a", "both have", shared)
            }
        };
        let known: Vec<&str> = known.iter().map(|name| &**name).collect();
        let instead = names::instead(&name, are, known.into_iter());
        let mut message = format!(
            "a name alone is a column of both tables, and {which} column `{name}`{instead}"
        );
        // Unless it is a slip in a name that both have.
        if !message.ends_with('?') {
            message.push_str(&format!("; two names are compared, as in `{like}`"));
        }
        self.error(span, message);
        None
    }

    /// Adds the keys that `value`, or a part of it, names.
    fn add_keys(
        &mut self,
        value: ExprId,
        tables: (&Schema, &Schema),
        keys: &mut Vec<Pair>,
    ) -> Option<()> {
        let ast = self.ast;
        let message = match ast.expr(value) {
            ast::Expr::Name(name) => {
                let name = self.text(*name);
                keys.push(self.shared_column(value, name, tables, "customer_id == id")?);
                return Some(());
            }
            ast::Expr::Binary { op, lhs, rhs } => match op {
                BinaryOp::Eq => {
                    keys.push(self.compared((value, *op), (*lhs, *rhs), tables)?);
                    return Some(());
                }
                BinaryOp::And => {
                    // Each side is looked at, so that the first call reports both.
                    let one = self.add_keys(*lhs, tables, keys);
                    let other = self.add_keys(*rhs, tables, keys);
                    return one.and(other);
                }
                BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                    "`join` pairs the rows whose keys are equal, and `on` names the keys; \
                     `asof = a >= b` picks the nearest row, and any other condition goes into a \
                     `where` after it"
                        .to_string()
                }
                _ => "`join` pairs the rows whose keys are equal, and `on` names the keys; any \
                      other condition goes into a `where` after it"
                    .to_string(),
            },
            ast::Expr::Str(text) if tables.0.field(text).and(tables.1.field(text)).is_some() => {
                names::in_quotes(text)
            }
            ast::Expr::Str(_) => "`join` takes column names without quotes".to_string(),
            _ => "`join` takes column names here; compute the column with `derive` first".into(),
        };
        self.error(self.ast.span(value), message);
        None
    }

    /// The keys of a join: what `on` names, or `left_on` and `right_on`.
    fn join_keys(
        &mut self,
        call: &Call,
        given: &Given,
        tables: (&Schema, &Schema),
    ) -> Option<Vec<Pair>> {
        let mut keys = Vec::new();
        match (given.on, given.left_on, given.right_on) {
            (Some(on), None, None) => {
                for value in self.one_or_many(on) {
                    self.add_keys(value, tables, &mut keys)?;
                }
            }
            (None, Some(left_on), Some(right_on)) => {
                let left = self.key_columns(call, tables.0, left_on);
                let right = self.key_columns(call, tables.1, right_on);
                let (left, right) = (left?, right?);
                if left.len() != right.len() || left.is_empty() {
                    let message = "`left_on` and `right_on` must name the same number of columns";
                    self.error(call.span, message);
                    return None;
                }
                let pairs = left.into_iter().zip(right);
                keys.extend(pairs.map(|(left, right)| Pair { left, right }));
            }
            // The nearest of all rows.
            (None, None, None) if given.asof.is_some() => {}
            (Some(on), ..) => {
                let message = "`on` names all keys of a join, those with two names as in \
                               `on = customer_id == id`; it does not go with `left_on` or \
                               `right_on`";
                self.error(self.ast.span(on), message);
                return None;
            }
            _ => {
                let message = "`join` needs the keys that the rows are paired by: `on = key`, or \
                               `on = customer_id == id` where the key has two names";
                self.error(call.span, message);
                return None;
            }
        }
        for Pair { left, right } in &keys {
            if left.ty.dtype != right.ty.dtype {
                let message = format!(
                    "key `{}` is {} on the left but `{}` is {} on the right; convert one first",
                    left.name,
                    left.ty.dtype.name(),
                    right.name,
                    right.ty.dtype.name()
                );
                self.error(call.span, message);
                return None;
            }
        }
        Some(keys)
    }

    /// What `asof` says: how a left row and the nearest right row compare.
    fn nearest_by(
        &mut self,
        value: ExprId,
        tables: (&Schema, &Schema),
    ) -> Option<(Pair, BinaryOp)> {
        use BinaryOp::{Ge, Gt, Le, Lt};
        let (span, ast) = (self.ast.span(value), self.ast);
        let (pair, op) = match ast.expr(value) {
            // The last row up to the same moment.
            ast::Expr::Name(name) => {
                let name = self.text(*name);
                (
                    self.shared_column(value, name, tables, "sold_at >= valid_from")?,
                    Ge,
                )
            }
            ast::Expr::Binary {
                op: op @ (Lt | Le | Gt | Ge),
                lhs,
                rhs,
            } => (self.compared((value, *op), (*lhs, *rhs), tables)?, *op),
            _ => {
                let message = "`asof` says which right row is the nearest to a left row: \
                               `asof = sold_at >= valid_from` takes the last one that is not \
                               later, and `<=` the first that is not earlier";
                self.error(span, message);
                return None;
            }
        };
        let (left, right) = (&pair.left, &pair.right);
        if left.ty.dtype != right.ty.dtype {
            let message = format!(
                "`{}` is {} on the left but `{}` is {} on the right; convert one first",
                left.name,
                left.ty.dtype.name(),
                right.name,
                right.ty.dtype.name()
            );
            self.error(span, message);
            return None;
        }
        if matches!(left.ty.dtype, DataType::Str | DataType::Bool) {
            let message = format!(
                "`asof` goes by dates, times or numbers, found {}",
                left.ty.dtype.name()
            );
            self.error(span, message);
            return None;
        }
        Some((pair, op))
    }

    /// Whether `how` goes with the other arguments.
    fn join_kind_fits(&mut self, given: &Given) -> bool {
        let (how, span) = given.how;
        let message = match how {
            _ if given.asof.is_some() && !matches!(how, "inner" | "left") => {
                "`asof` finds a row for each row of the left table, and goes with `how = \"inner\"` \
                 or `how = \"left\"`"
            }
            "right" if given.expect.is_some() => {
                "`expect` is about the rows of the left table, and a right join keeps those of the \
                 right one; write the tables the other way round, with `how = \"left\"`"
            }
            "semi" | "anti" | "cross" if given.expect.is_some() => {
                "`expect` has nothing to look at here: a semi or an anti join never gives a row \
                 twice, and a cross join gives every pair"
            }
            _ => return true,
        };
        self.error(span, message);
        false
    }

    /// `join(a, b, on = key)`, where `on = x == y` is a key that has two names. `how` says what
    /// becomes of rows without a partner, `expect` that each left row has to give one row, and
    /// `asof` picks the nearest of the right rows.
    pub(crate) fn verb_join(&mut self, call: &Call) -> Expr {
        let Some((left, left_schema)) = self.table_arg(call, 0) else {
            return Expr::error(call.span);
        };
        let Some((right, right_schema)) = self.table_arg(call, 1) else {
            return Expr::error(call.span);
        };
        let Some(given) = self.join_args(call) else {
            return Expr::error(call.span);
        };
        if !self.join_kind_fits(&given) {
            return Expr::error(call.span);
        }
        let how = given.how.0;
        // A cross join pairs every row with every row: it has no keys to go by.
        if how == "cross" {
            if given.on.or(given.left_on).or(given.right_on).is_some() {
                let message = "a cross join takes no keys: every row is paired with every row";
                return self.error(call.span, message);
            }
            return self.cross_join(call.span, (left, &left_schema), (right, &right_schema));
        }
        let tables = (&*left_schema, &*right_schema);
        let Some(keys) = self.join_keys(call, &given, tables) else {
            return Expr::error(call.span);
        };
        let nearest = match given.asof {
            Some(value) => match self.nearest_by(value, tables) {
                Some(nearest) => Some(nearest),
                None => return Expr::error(call.span),
            },
            None => None,
        };

        // A right join runs as a left join with its inputs exchanged.
        let swap = how == "right";
        let kind = match how {
            "inner" => JoinKind::Inner,
            "left" | "right" => JoinKind::Left,
            "full" => JoinKind::Full,
            "semi" => JoinKind::Semi,
            _ => JoinKind::Anti,
        };
        let keeps_right = !matches!(kind, JoinKind::Semi | JoinKind::Anti);
        let from_left = |name: &Arc<str>| match swap {
            false => JoinColumn::Left(name.clone()),
            true => JoinColumn::Right(name.clone()),
        };
        let from_right = |name: &Arc<str>| match swap {
            false => JoinColumn::Right(name.clone()),
            true => JoinColumn::Left(name.clone()),
        };
        let mut columns = Vec::new();
        let mut fields = Vec::new();
        for field in &left_schema.fields {
            let shared = |pair: &&Pair| pair.is_shared() && pair.left.name == field.name;
            let (column, nullable) = match keys.iter().find(shared).filter(|_| keeps_right) {
                // A shared key is one column: it holds whichever side has the row.
                Some(Pair { left, right }) => {
                    let nullable = match how {
                        "right" => right.ty.nullable,
                        "full" => left.ty.nullable || right.ty.nullable,
                        _ => left.ty.nullable,
                    };
                    let column = match swap {
                        false => JoinColumn::Key(left.name.clone(), right.name.clone()),
                        true => JoinColumn::Key(right.name.clone(), left.name.clone()),
                    };
                    (column, nullable)
                }
                None => (
                    from_left(&field.name),
                    field.ty.nullable || matches!(how, "right" | "full"),
                ),
            };
            columns.push((field.name.clone(), column));
            let ty = ColType::new(field.ty.dtype, nullable);
            fields.push(Field::new(field.name.clone(), ty));
        }
        if keeps_right {
            for field in &right_schema.fields {
                let of_right = |pair: &Pair| pair.is_shared() && pair.right.name == field.name;
                if keys.iter().any(of_right) || nearest.iter().any(|(pair, _)| of_right(pair)) {
                    continue;
                }
                if left_schema.field(&field.name).is_some() {
                    let message = format!(
                        "both tables have a column `{}`; rename or drop one before the join",
                        field.name
                    );
                    return self.error(call.span, message);
                }
                let nullable = field.ty.nullable || matches!(how, "left" | "full");
                columns.push((field.name.clone(), from_right(&field.name)));
                fields.push(Field::new(
                    field.name.clone(),
                    ColType::new(field.ty.dtype, nullable),
                ));
            }
        }
        let on = keys.iter().map(|pair| match swap {
            false => (column(&pair.left), column(&pair.right)),
            true => (column(&pair.right), column(&pair.left)),
        });
        let mut on: Vec<_> = on.collect();
        if on.is_empty() {
            on.push(any_row());
        }
        let schema = Arc::new(Schema::new(fields));
        let op = TableOp::Join {
            kind,
            on,
            asof: nearest.map(|(pair, op)| AsOf {
                left: column(&pair.left),
                op,
                right: column(&pair.right),
            }),
            once: given.expect.map(Origin::at),
            columns,
            schema: schema.clone(),
        };
        let inputs = match swap {
            true => vec![right, left],
            false => vec![left, right],
        };
        self.table(call.span, op, inputs, Vec::new(), schema)
    }

    /// Every row of one table with every row of the other. It runs as a join on a key that
    /// is the same in every row.
    pub(crate) fn cross_join(
        &mut self,
        span: Span,
        (left, left_schema): (Expr, &Schema),
        (right, right_schema): (Expr, &Schema),
    ) -> Expr {
        let mut columns = Vec::new();
        let mut fields = left_schema.fields.clone();
        for field in &left_schema.fields {
            columns.push((field.name.clone(), JoinColumn::Left(field.name.clone())));
        }
        for field in &right_schema.fields {
            if left_schema.field(&field.name).is_some() {
                let message = format!(
                    "both tables have a column `{}`; rename or drop one before the join",
                    field.name
                );
                return self.error(span, message);
            }
            columns.push((field.name.clone(), JoinColumn::Right(field.name.clone())));
            fields.push(field.clone());
        }
        let schema = Arc::new(Schema::new(fields));
        let op = TableOp::Join {
            kind: JoinKind::Inner,
            on: vec![any_row()],
            asof: None,
            once: None,
            columns,
            schema: schema.clone(),
        };
        self.table(span, op, vec![left, right], Vec::new(), schema)
    }
}
