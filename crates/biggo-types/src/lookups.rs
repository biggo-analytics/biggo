//! `recode` and `cut`, which look a value up in a map or in a list. Those are values of the
//! program, so that a query takes them whole, whereas the value looked up may be a column.

use biggo_plan::{self as plan, ColType, DataType, Ranges, Scalar, ScalarFn, scalar};
use biggo_syntax::Span;

use crate::check::{Call, Cx, coerce, unify};
use crate::hir::{Conversion, Expr, ExprKind};
use crate::names::in_quotes;
use crate::ty::Type;
use crate::verbs::Lowered;

/// The number or the string that an expression writes out.
fn constant(expr: &Expr) -> Option<Scalar> {
    Some(match &expr.kind {
        ExprKind::Int(value) => Scalar::Int(*value),
        ExprKind::Float(value) => Scalar::Float(*value),
        ExprKind::Decimal(value) => Scalar::Decimal(*value),
        ExprKind::Str(text) => Scalar::Str(text.clone()),
        ExprKind::Neg(inner) => match constant(inner)? {
            Scalar::Int(value) => Scalar::Int(value.checked_neg()?),
            Scalar::Float(value) => Scalar::Float(-value),
            Scalar::Decimal(value) => Scalar::Decimal(-value),
            _ => return None,
        },
        ExprKind::ToFloat(inner) | ExprKind::Convert(Conversion::DecimalToFloat, inner) => {
            match constant(inner)? {
                Scalar::Int(value) => Scalar::Float(value as f64),
                Scalar::Decimal(value) => Scalar::Float(scalar::decimal_to_float(value)),
                _ => return None,
            }
        }
        ExprKind::Convert(Conversion::IntToDecimal, inner) => match constant(inner)? {
            Scalar::Int(value) => Scalar::Decimal(scalar::decimal_from_int(value)),
            _ => return None,
        },
        _ => return None,
    })
}

/// The items of a list that is written out, if every one of them is.
fn constants(list: &Expr) -> Option<Vec<Scalar>> {
    match &list.kind {
        ExprKind::List(items) => items.iter().map(constant).collect(),
        _ => None,
    }
}

/// Whether a map that is written out has a value for both `true` and `false`.
fn has_both(mapping: &Expr) -> bool {
    match &mapping.kind {
        // No key is there twice.
        ExprKind::Map(entries) => {
            let written = |(key, _): &(Expr, Expr)| matches!(key.kind, ExprKind::Bool(_));
            entries.len() == 2 && entries.iter().all(written)
        }
        _ => false,
    }
}

/// The type of the values that a map or a list gives.
fn given(ty: &Type) -> Option<ColType> {
    match ty.split_null().0 {
        Type::Map(_, value) => value.to_col(),
        Type::List(item) => item.to_col(),
        _ => None,
    }
}

impl Cx<'_> {
    /// Checks `recode(x, mapping)` and `recode(x, mapping, default)`.
    pub(crate) fn recode(&mut self, call: &Call, args: Vec<Expr>) -> Expr {
        let mut args = args.into_iter();
        let (Some(value), Some(mapping), default, None) =
            (args.next(), args.next(), args.next(), args.next())
        else {
            let message = "`recode` takes a value and a map, as in \
                           `recode(code, { \"M\": \"male\" })`, and can take a value for all that \
                           the map does not have";
            return self.error(call.span, message);
        };
        let (key, item) = match &mapping.ty {
            Type::Map(key, item) => ((**key).clone(), (**item).clone()),
            other => {
                let message = match other {
                    Type::Record(_) => "`recode` takes a map, whose keys stand in quotes, as in \
                                        `{ \"M\": \"male\" }`; this is a record"
                        .to_string(),
                    _ => format!(
                        "`recode` takes a map after the value, as in `{{ \"M\": \"male\" }}`, \
                         found {other}"
                    ),
                };
                return self.error(mapping.span, message);
            }
        };
        if let Some(message) = self.names_a_column(&value) {
            return self.error(value.span, message);
        }
        let nullable = value.ty.split_null().1;
        let value = match coerce(value, &key.clone().with_null(nullable)) {
            Ok(value) => value,
            Err(value) => {
                let message = format!("the keys of this map are {key}, found {}", value.ty);
                return self.error(value.span, message);
            }
        };
        if item.to_col().is_none() {
            let message = match item {
                Type::Null => "cannot tell which type the values of this map have".to_string(),
                _ => format!("`recode` gives values that a column can hold, not {item}"),
            };
            return self.error(mapping.span, message);
        }
        let complete = default.is_some() || (key == Type::Bool && has_both(&mapping));
        let mut ty = item.clone();
        let mut args = vec![value, mapping];
        if let Some(default) = default {
            let differ = |other: &Type| {
                format!(
                    "the values of this map are {item}, and what stands for all others is {other}"
                )
            };
            let Some(both) = unify(&item, &default.ty) else {
                return self.error(default.span, differ(&default.ty));
            };
            // Only a map that is written out can change the type of what it holds.
            let wanted = Type::Map(Box::new(key), Box::new(both.clone()));
            let mapping = args.pop().expect("it was just put there");
            match coerce(mapping, &wanted) {
                Ok(mapping) => args.push(mapping),
                Err(_) => return self.error(default.span, differ(&default.ty)),
            }
            args.push(self.converted(default, &both));
            ty = both;
        }
        let ty = ty.with_null(nullable || !complete);
        Expr::new(ExprKind::Scalar(ScalarFn::Recode, args), ty, call.span)
    }

    /// Checks `cut(x, edges)` and `cut(x, edges, labels)`.
    pub(crate) fn cut(&mut self, call: &Call, args: Vec<Expr>) -> Expr {
        let mut args = args.into_iter();
        let (Some(value), Some(edges), labels, None) =
            (args.next(), args.next(), args.next(), args.next())
        else {
            let message = "`cut` takes a number and the edges of the ranges, as in \
                           `cut(age, [0, 18, 65])`, and can take a list with a label for each range";
            return self.error(call.span, message);
        };
        let number = |ty: &Type| matches!(ty, Type::Int | Type::Float | Type::Decimal);
        let (from, nullable) = value.ty.split_null();
        if !number(from) {
            let hint = self.quoted_hint(&value);
            let message = format!("`cut` expects a number, found {}{hint}", value.ty);
            return self.error(value.span, message);
        }
        let Some(edge) = self.numbers_of(&edges) else {
            return Expr::error(call.span);
        };
        // Numbers of two types are compared as they are elsewhere: an int and a decimal as
        // decimals, and with a float among them as floats.
        let common = unify(from, &edge).expect("any two types of numbers have a common one");
        let value = match coerce(value, &common.with_null(nullable)) {
            Ok(value) | Err(value) => value,
        };
        let of = value.ty.to_col().map_or(DataType::Float, |ty| ty.dtype);
        if let Some(edges_written) = constants(&edges)
            && let Err(message) = Ranges::new(&edges_written, None, of)
        {
            return self.error(edges.span, message);
        }
        if let Some(labels) = &labels {
            if labels.ty != Type::List(Box::new(Type::Str)) {
                let message = format!(
                    "the labels of `cut` are a list of strings, one for each range, found {}",
                    labels.ty
                );
                return self.error(labels.span, message);
            }
            // How many there are can be known even where not all are written out.
            if let (Some(edges), ExprKind::List(items)) = (constants(&edges), &labels.kind) {
                let some = vec![Scalar::Str("".into()); items.len()];
                if let Err(message) = Ranges::new(&edges, Some(&some), of) {
                    return self.error(labels.span, message);
                }
            }
        }
        let args = [value, edges].into_iter().chain(labels).collect();
        let ty = Type::Str.or_null();
        Expr::new(ExprKind::Scalar(ScalarFn::Cut, args), ty, call.span)
    }

    /// The type of the numbers that are the edges of `cut`. Says what is wrong otherwise.
    fn numbers_of(&mut self, edges: &Expr) -> Option<Type> {
        let message = match &edges.ty {
            Type::List(item) => match &**item {
                Type::Int | Type::Float | Type::Decimal => return Some((**item).clone()),
                Type::Null if matches!(&edges.kind, ExprKind::List(items) if items.is_empty()) => {
                    "`cut` needs at least one edge, as in `[0, 18, 65]`".to_string()
                }
                other => format!(
                    "the edges of `cut` are numbers that are never null, as in `[0, 18, 65]`, \
                     found {other}"
                ),
            },
            other => format!(
                "the edges of `cut` are a list of numbers, as in `[0, 18, 65]`, found {other}"
            ),
        };
        self.error(edges.span, message);
        None
    }

    /// What is wrong with a string that has the name of a column, where a column makes sense.
    fn names_a_column(&self, value: &Expr) -> Option<String> {
        let scope = self.columns.last()?;
        match &value.kind {
            ExprKind::Str(text) if scope.schema.field(text).is_some() => Some(in_quotes(text)),
            _ => None,
        }
    }

    /// Lowers a call of `func`, one of the functions above. What follows the value, but for the
    /// default of `recode`, is computed once, before the query runs.
    pub(crate) fn lower_lookup(
        &mut self,
        func: ScalarFn,
        args: Vec<Expr>,
        ty: Type,
        span: Span,
        params: &mut Vec<Expr>,
    ) -> Option<Lowered> {
        if args.iter().all(|arg| arg.find_column_use().is_none()) {
            let kind = ExprKind::Scalar(func, args);
            return Some(Lowered::Free(Expr::new(kind, ty, span)));
        }
        let mut lowered = Vec::with_capacity(args.len());
        for (index, arg) in args.into_iter().enumerate() {
            let (what, unused) = match (func, index) {
                (ScalarFn::Recode, 1) => ("the map", ExprKind::Map(Vec::new())),
                (ScalarFn::Cut, 1) => ("the edges of `cut`", ExprKind::List(Vec::new())),
                (ScalarFn::Cut, 2) => ("the labels of `cut`", ExprKind::List(Vec::new())),
                _ => {
                    lowered.push(self.plan_expr(arg, params)?);
                    continue;
                }
            };
            if let Some(column) = arg.find_column_use() {
                let message = format!("{what} cannot depend on a column");
                self.error(column.span, message);
                return None;
            }
            let given = given(&arg.ty).expect("the checker has looked at its type");
            params.push(self.guarded(arg, unused));
            let param = plan::ExprKind::Param(params.len() - 1);
            lowered.push(plan::Expr::new(param, given));
        }
        let ty = ty
            .to_col()
            .expect("these functions give what a column can hold");
        let kind = plan::ExprKind::Call(func, lowered);
        Some(Lowered::Col(plan::Expr::new(kind, ty)))
    }
}
