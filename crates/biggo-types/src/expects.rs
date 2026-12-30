//! What a program asks of a table before it goes on: that it holds a single value, that no row
//! is there twice, that nothing is missing. The table is looked at as a whole, once, where the
//! call stands.

use std::sync::Arc;

use biggo_plan::{
    self as plan, AggCall, AggFn, ColType, DataType, Field, Origin, Scalar, ScalarFn, Schema,
    TableOp,
};
use biggo_syntax::Span;
use biggo_syntax::ast::BinaryOp;

use crate::check::{Call, Cx};
use crate::hir::{Builtin, Expr, ExprKind};
use crate::tables::{binary, call as function, column, is_null, truth};
use crate::ty::Type;
use crate::verbs::pass_through;

/// `count(column)`, or `count()`.
fn counted(field: Option<&Field>) -> AggCall {
    AggCall {
        func: AggFn::Count,
        arg: field.map(column),
        arg2: None,
        ty: ColType::required(DataType::Int),
        origin: Origin::default(),
    }
}

impl Cx<'_> {
    /// `scalar(t)`: the value of a table that has one row and one column.
    pub(crate) fn verb_scalar(&mut self, call: &Call) -> Expr {
        let Some((input, schema)) = self.table_arg(call, 0) else {
            return Expr::error(call.span);
        };
        if call.args.len() != 1 {
            return self.error(call.span, "`scalar` takes only a table");
        }
        let [field] = &schema.fields[..] else {
            let message =
                format!("`scalar` takes a table of one column, found {schema}; `select` picks one");
            return self.error(input.span, message);
        };
        let ty = Type::from_col(field.ty);
        let kind = ExprKind::Builtin(Builtin::Scalar, vec![input]);
        Expr::new(kind, ty, call.own)
    }

    /// Aggregates `input` by `keys`.
    fn counted_by(
        &mut self,
        span: Span,
        input: Expr,
        schema: &Arc<Schema>,
        keys: &[Field],
        aggs: Vec<(Arc<str>, AggCall)>,
    ) -> (Expr, Arc<Schema>) {
        let input = match keys.is_empty() {
            true => input,
            false => {
                let keys = keys.iter().map(pass_through).collect();
                let group = TableOp::Group { keys };
                self.table(span, group, vec![input], Vec::new(), schema.clone())
            }
        };
        let mut fields = keys.to_vec();
        let counts = aggs.iter();
        fields.extend(counts.map(|(name, call)| Field::new(name.clone(), call.ty)));
        let schema = Arc::new(Schema::new(fields));
        let op = TableOp::Aggregate {
            aggs,
            totals: false,
            schema: schema.clone(),
        };
        let table = self.table(span, op, vec![input], Vec::new(), schema.clone());
        (table, schema)
    }

    /// `assert_unique(t, a, b)`: the table as it is, unless two of its rows have the same values
    /// in the columns named, or in all if there are none.
    pub(crate) fn verb_assert_unique(&mut self, call: &Call) -> Expr {
        let Some((input, schema)) = self.table_arg(call, 0) else {
            return Expr::error(call.span);
        };
        let Some(mut keys) = self.named_or_all(call, &schema) else {
            return Expr::error(call.span);
        };
        let mut names = Vec::new();
        keys.retain(|key| {
            let new = !names.contains(&key.name);
            names.push(key.name.clone());
            new
        });
        // The values that several rows have, each with the number of its rows.
        let (held, input) = self.held(input);
        let mut rows = String::from("#rows");
        while schema.field(&rows).is_some() {
            rows.push('#');
        }
        let rows: Arc<str> = rows.into();
        let count = vec![(rows.clone(), counted(None))];
        let (groups, counted) = self.counted_by(call.span, input.clone(), &schema, &keys, count);
        let whole = ColType::required(DataType::Int);
        let predicate = binary(
            BinaryOp::Gt,
            plan::Expr::column(rows, whole),
            plan::Expr::literal(Scalar::Int(1), whole),
            truth(),
        );
        let filter = TableOp::Filter { predicate };
        let repeated = self.table(call.span, filter, vec![groups], Vec::new(), counted);
        let ty = input.ty.clone();
        let kind = ExprKind::Builtin(Builtin::AssertUnique, vec![input, repeated]);
        Expr::new(kind, ty, call.own).holding(held)
    }

    /// `assert_no_nulls(t, a, b)`: the table, unless one of the columns named, or of all if there
    /// are none, has a null. In the result these columns cannot have one.
    pub(crate) fn verb_assert_no_nulls(&mut self, call: &Call) -> Expr {
        let Some((input, schema)) = self.table_arg(call, 0) else {
            return Expr::error(call.span);
        };
        let Some(mut looked_at) = self.named_or_all(call, &schema) else {
            return Expr::error(call.span);
        };
        looked_at.retain(|field| field.ty.nullable);
        let (held, input) = self.held(input);

        // How many rows there are, and in how many of them each column has a value.
        let mut counts: Vec<(Arc<str>, AggCall)> = vec![("#rows".into(), counted(None))];
        for field in &looked_at {
            if !counts.iter().any(|(name, _)| *name == field.name) {
                counts.push((field.name.clone(), counted(Some(field))));
            }
        }
        let (counts, _) = self.counted_by(call.span, input.clone(), &schema, &[], counts);

        // The rows that lack a value, to show the first.
        let missing = looked_at.iter().map(is_null);
        let missing = missing.reduce(|any, one| binary(BinaryOp::Or, any, one, truth()));
        let predicate = missing.unwrap_or_else(|| {
            plan::Expr::literal(Scalar::Bool(false), ColType::required(DataType::Bool))
        });
        let filter = TableOp::Filter { predicate };
        let missing = self.table(
            call.span,
            filter,
            vec![input.clone()],
            Vec::new(),
            schema.clone(),
        );

        // The types say from here on that the columns have no nulls. That is still so when the
        // rows are read, or the program stops.
        let mut result = input;
        let present = looked_at.iter().map(|field| {
            let name = plan::Expr::literal(
                Scalar::Str(field.name.clone()),
                ColType::required(DataType::Str),
            );
            function(ScalarFn::Present, vec![is_null(field), name], truth())
        });
        if let Some(predicate) = present.reduce(|all, one| binary(BinaryOp::And, all, one, truth()))
        {
            let filter = TableOp::Filter { predicate };
            let checked = self.table(call.span, filter, vec![result], Vec::new(), schema.clone());
            let columns = schema.fields.iter().map(|field| {
                let looked = looked_at.iter().any(|looked| looked.name == field.name);
                let ty = ColType::new(field.ty.dtype, field.ty.nullable && !looked);
                let column = plan::Expr::column(field.name.clone(), ty);
                (field.name.clone(), column)
            });
            result = self.project(call.span, checked, columns.collect(), Vec::new());
        }
        let ty = result.ty.clone();
        let kind = ExprKind::Builtin(Builtin::AssertNoNulls, vec![result, counts, missing]);
        Expr::new(kind, ty, call.own).holding(held)
    }
}
