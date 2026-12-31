//! Evaluates column expressions on a batch, a whole column at a time.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, Datum, Decimal128Array, DurationMicrosecondArray,
    Float64Array, Int64Array, RecordBatch, StringArray, UInt32Array, new_empty_array,
};
use arrow::buffer::BooleanBuffer;
use arrow::compute::kernels::concat_elements::concat_elements_utf8;
use arrow::compute::kernels::{boolean, cmp, comparison, numeric, temporal, zip};
use arrow::compute::{CastOptions, cast_with_options, filter_record_batch, take};
use arrow::datatypes::{
    DataType as ArrowType, Decimal128Type, DurationMicrosecondType, Field as ArrowField,
    Float64Type, Int64Type, Schema as ArrowSchema, TimestampMicrosecondType,
};
use arrow::error::ArrowError;
use biggo_plan::read::Unread;
use biggo_plan::{
    BinaryOp, DataType, Expr, ExprKind, Name, Quoted, Scalar, ScalarFn, Zone, scalar, text,
    variable_name,
};

use crate::convert::{arrow_type, decimals, scalar_array, scalar_at};
use crate::{Error, Result, fields, json_get, lookups};

/// The value of an expression for a batch: one value per row, or a single value that holds
/// for every row.
#[derive(Clone)]
pub enum Col {
    Array(ArrayRef),
    /// An array of length one.
    Scalar(ArrayRef),
}

impl Datum for Col {
    fn get(&self) -> (&dyn Array, bool) {
        match self {
            Col::Array(array) => (array.as_ref(), false),
            Col::Scalar(array) => (array.as_ref(), true),
        }
    }
}

impl Col {
    pub(crate) fn values(&self) -> &ArrayRef {
        match self {
            Col::Array(array) | Col::Scalar(array) => array,
        }
    }

    pub(crate) fn is_scalar(&self) -> bool {
        matches!(self, Col::Scalar(_))
    }

    /// One value per row, repeating a single value `rows` times.
    pub fn into_array(self, rows: usize) -> Result<ArrayRef> {
        match self {
            Col::Array(array) => Ok(array),
            Col::Scalar(array) => {
                let indices = UInt32Array::from(vec![0u32; rows]);
                Ok(take(&array, &indices, None)?)
            }
        }
    }

    /// Applies an array kernel, keeping a single value single.
    pub(crate) fn map(self, f: impl FnOnce(&ArrayRef) -> Result<ArrayRef>) -> Result<Col> {
        Ok(match &self {
            Col::Array(array) => Col::Array(f(array)?),
            Col::Scalar(array) => Col::Scalar(f(array)?),
        })
    }
}

/// Evaluates `expr` for the rows of `batch`.
pub fn eval(expr: &Expr, batch: &RecordBatch) -> Result<Col> {
    evaluate(expr, batch).map_err(|err| traced(err, expr, batch))
}

/// Adds to an error of `expr` where the program asks for it, the first row that it fails for,
/// and what could be written instead.
#[cold]
fn traced(err: Error, expr: &Expr, batch: &RecordBatch) -> Error {
    // An operand has the more exact place.
    if err.origin.span.is_some() || expr.origin.span.is_none() {
        return err;
    }
    let mut err = err.at(expr.origin);
    let names = shown_columns(expr);
    if names.is_empty() || err.of_many {
        return err;
    }
    // Between `fine` rows, for which it has a value, and `failing` rows, for which it has not.
    let (mut fine, mut failing) = (0, batch.num_rows());
    while failing > fine + 1 {
        let middle = (fine + failing) / 2;
        match evaluate(expr, &batch.slice(0, middle)) {
            Ok(_) => fine = middle,
            Err(_) => failing = middle,
        }
    }
    let row = batch.slice(fine, 1);
    err.notes.extend(shown_row(&names, &row));
    if let ExprKind::Call(func, args) = &expr.kind
        && let Some(Ok(argument)) = args.first().map(|arg| eval_array(arg, &row))
        && let Ok(argument) = scalar_at(&argument, 0)
    {
        err.notes.extend(func.alternative(&argument));
    }
    err
}

/// The columns whose values explain an error of `expr`, in the order in which it reads them.
fn shown_columns(expr: &Expr) -> Vec<Arc<str>> {
    const MOST: usize = 4;
    fn read_by(expr: &Expr) -> Vec<Arc<str>> {
        let mut names: Vec<Arc<str>> = Vec::new();
        expr.for_each_column(&mut |name| {
            // One that holds the aggregate of a larger expression has no name in the program,
            // nor have some variables.
            let number = name.strip_prefix('_');
            let own = number.is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit()))
                || variable_name(name) == Some("");
            if !own && !names.contains(name) {
                names.push(name.clone());
            }
        });
        names
    }
    let mut names = read_by(expr);
    if names.len() > MOST {
        // Those of the second operand come first: it is what a division by zero is about.
        let second = match &expr.kind {
            ExprKind::Binary(_, _, second) => read_by(second),
            ExprKind::Call(_, args) => args.get(1).map(read_by).unwrap_or_default(),
            _ => Vec::new(),
        };
        let rest = names.iter().filter(|name| !second.contains(name));
        let shown: Vec<_> = second.iter().chain(rest).take(MOST).cloned().collect();
        names.retain(|name| shown.contains(name));
    }
    names
}

/// The values that the only row of `row` has in the columns `names`.
pub(crate) fn shown_row(names: &[Arc<str>], row: &RecordBatch) -> Option<String> {
    const LETTERS: usize = 60;
    let mut values = Vec::new();
    for name in names {
        let value = match scalar_at(row.column_by_name(name)?, 0).ok()? {
            Scalar::Str(text) if text.chars().count() > LETTERS => {
                let start: String = text.chars().take(LETTERS).collect();
                Quoted(&format!("{start}...")).to_string()
            }
            value => value.to_string(),
        };
        let name = variable_name(name).unwrap_or(name);
        values.push(format!("{} = {value}", Name(name)));
    }
    Some(format!("in the row with {}", values.join(", ")))
}

fn evaluate(expr: &Expr, batch: &RecordBatch) -> Result<Col> {
    if let Some(flags) = crate::gpu::evaluate(expr, batch) {
        return Ok(Col::Array(Arc::new(flags)));
    }
    match &expr.kind {
        ExprKind::Column(name) => match batch.column_by_name(name) {
            Some(column) => Ok(Col::Array(column.clone())),
            None => Err(Error::new(format!(
                "internal error: no column `{name}` in the batch"
            ))),
        },
        ExprKind::Literal(value) => Ok(Col::Scalar(scalar_array(value, expr.ty.dtype)?)),
        ExprKind::Param(index) => Err(Error::new(format!(
            "internal error: unbound parameter {index}"
        ))),
        ExprKind::Neg(operand) => eval(operand, batch)?.map(|array| Ok(numeric::neg(array)?)),
        ExprKind::Not(operand) => {
            eval(operand, batch)?.map(|array| Ok(Arc::new(boolean::not(array.as_boolean())?)))
        }
        ExprKind::Cast(operand) => {
            let to = arrow_type(expr.ty.dtype);
            eval(operand, batch)?.map(|array| cast(array, &to))
        }
        ExprKind::Binary(BinaryOp::And, left, right) => logical(batch, left, right, false),
        ExprKind::Binary(BinaryOp::Or, left, right) => logical(batch, left, right, true),
        ExprKind::Binary(BinaryOp::Coalesce, left, right) => coalesce(batch, left, right),
        ExprKind::Binary(BinaryOp::In, value, list) => match &list.kind {
            ExprKind::Literal(biggo_plan::Scalar::List(items)) => {
                membership(comparable(value, batch)?, items, list.ty.dtype)
            }
            _ => Err(Error::new("internal error: `in` without its list")),
        },
        ExprKind::Binary(op, left, right) if op.is_comparison() => {
            let left = comparable(left, batch)?;
            let right = comparable(right, batch)?;
            binary(*op, left, right, batch.num_rows())
        }
        ExprKind::Binary(op, left, right) => {
            let left = eval(left, batch)?;
            let right = eval(right, batch)?;
            binary(*op, left, right, batch.num_rows())
        }
        ExprKind::If(cond, then, otherwise) => conditional(batch, cond, then, otherwise),
        // A map or a list among the arguments has no array.
        ExprKind::Call(ScalarFn::Recode, args) => lookups::recode(args, expr.ty.dtype, batch),
        ExprKind::Call(ScalarFn::Cut, args) => lookups::cut(args, batch),
        ExprKind::Call(func, args) => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(eval(arg, batch)?);
            }
            call(*func, values, expr.ty.dtype, batch.num_rows())
        }
        ExprKind::Let(name, value, body) => {
            let value = eval(value, batch)?.into_array(batch.num_rows())?;
            eval(body, &with_variable(batch, name, value)?)
        }
    }
}

/// The rows of `batch` with a column more, which holds the values of a variable.
fn with_variable(batch: &RecordBatch, name: &str, values: ArrayRef) -> Result<RecordBatch> {
    let schema = batch.schema();
    let mut fields = schema.fields().to_vec();
    let mut columns = batch.columns().to_vec();
    let field = Arc::new(ArrowField::new(name, values.data_type().clone(), true));
    // Within the value of a variable that has the same name, the inner one counts.
    match schema.index_of(name) {
        Ok(index) => {
            fields[index] = field;
            columns[index] = values;
        }
        Err(_) => {
            fields.push(field);
            columns.push(values);
        }
    }
    Ok(RecordBatch::try_new(
        Arc::new(ArrowSchema::new(fields)),
        columns,
    )?)
}

/// Evaluates `expr` to one value per row.
pub fn eval_array(expr: &Expr, batch: &RecordBatch) -> Result<ArrayRef> {
    // A part that reads no column, such as `12 % 0`, can fail even where there is no row that
    // needs its value.
    if batch.num_rows() == 0 {
        return Ok(new_empty_array(&arrow_type(expr.ty.dtype)));
    }
    let array = eval(expr, batch)?.into_array(batch.num_rows())?;
    Ok(match settled(expr) {
        true => array,
        false => canonical(array),
    })
}

/// Floats in the one form that stands for all that compare equal: see `scalar::float_key`.
/// Every float column is kept in this form, so that the kernels that compare, sort and hash
/// bit patterns order floats as the language says they order.
pub(crate) fn canonical(array: ArrayRef) -> ArrayRef {
    if array.data_type() != &ArrowType::Float64 {
        return array;
    }
    let floats = array.as_primitive::<Float64Type>();
    // Nearly always there is nothing to change, and looking is cheaper than copying.
    let settled = |value: &f64| value.to_bits() == scalar::float_key(*value).to_bits();
    if floats.values().iter().all(settled) {
        return array;
    }
    let keyed: Float64Array = floats.unary(scalar::float_key);
    Arc::new(keyed)
}

/// Whether the floats that `expr` gives are known to be in canonical form already: those of
/// a column are, and those of a constant.
fn settled(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Column(_) | ExprKind::Literal(_) | ExprKind::Param(_)
    )
}

/// The value of an operand that is about to be compared.
fn comparable(expr: &Expr, batch: &RecordBatch) -> Result<Col> {
    let value = eval(expr, batch)?;
    match settled(expr) {
        true => Ok(value),
        false => value.map(|array| Ok(canonical(array.clone()))),
    }
}

fn cast(array: &ArrayRef, to: &ArrowType) -> Result<ArrayRef> {
    let options = CastOptions {
        safe: false,
        ..CastOptions::default()
    };
    Ok(cast_with_options(array, to, &options)?)
}

/// Converts values as a program asks with `to_int` and its like. A value that does not
/// convert is an error, or null if the program asked for that. `zone` says by whose clocks
/// to read a text that has an offset from UTC.
pub(crate) fn convert(
    array: &ArrayRef,
    to: DataType,
    zone: Option<Zone>,
    or_null: bool,
) -> Result<ArrayRef> {
    if let Some(texts) = array.as_string_opt::<i32>() {
        return fields::convert(texts, to, zone, or_null);
    }
    let converted = arrow::compute::cast(array, &arrow_type(to))?;
    if !or_null && converted.null_count() > array.null_count() {
        let lost = |&row: &usize| array.is_valid(row) && converted.is_null(row);
        let row = (0..array.len()).find(lost).unwrap_or(0);
        let value = to_strings(&array.slice(row, 1))?;
        return Err(Error::new(format!(
            "cannot convert {} to {}{}",
            value.as_string::<i32>().value(0),
            to.with_article(),
            Unread::Range.advice(to)
        )));
    }
    Ok(converted)
}

/// The zone that an argument names, which is the same for every row.
pub(crate) fn zone(name: Option<&Col>) -> Result<Option<Zone>> {
    let Some(name) = name else {
        return Ok(None);
    };
    let names = name.values().as_string::<i32>();
    match names.is_empty() || names.is_null(0) {
        true => Ok(None),
        false => Zone::named(names.value(0)).map(Some).map_err(Error::new),
    }
}

/// Wraps the result of a kernel: single if both operands were.
fn result_of(left: &Col, right: &Col, array: ArrayRef) -> Col {
    if left.is_scalar() && right.is_scalar() {
        Col::Scalar(array)
    } else {
        Col::Array(array)
    }
}

fn binary(op: BinaryOp, left: Col, right: Col, rows: usize) -> Result<Col> {
    use BinaryOp::*;
    let strings = left.values().data_type() == &ArrowType::Utf8;
    let decimal = matches!(left.values().data_type(), ArrowType::Decimal128(..));
    if decimal && matches!(op, Mul | Div | Rem) {
        return decimal_binary(op, &left, &right, rows);
    }
    let array: ArrayRef = match op {
        Add if strings => {
            // The concatenation kernel needs two arrays of one length.
            let rows = if left.is_scalar() && right.is_scalar() {
                1
            } else {
                rows
            };
            let (l, r) = (
                left.clone().into_array(rows)?,
                right.clone().into_array(rows)?,
            );
            Arc::new(concat_elements_utf8(
                l.as_string::<i32>(),
                r.as_string::<i32>(),
            )?)
        }
        Add => numeric::add(&left, &right)?,
        Sub => numeric::sub(&left, &right)?,
        Mul => numeric::mul(&left, &right)?,
        Div => numeric::div(&left, &right)?,
        Rem => numeric::rem(&left, &right)?,
        Eq => Arc::new(cmp::eq(&left, &right)?),
        Ne => Arc::new(cmp::neq(&left, &right)?),
        Lt => Arc::new(cmp::lt(&left, &right)?),
        Le => Arc::new(cmp::lt_eq(&left, &right)?),
        Gt => Arc::new(cmp::gt(&left, &right)?),
        Ge => Arc::new(cmp::gt_eq(&left, &right)?),
        And | Or | Coalesce | In | NotIn => unreachable!("evaluated by the caller"),
    };
    // Arrow widens the type of a decimal sum; ours has one fixed type.
    let array = match decimal && matches!(op, Add | Sub) {
        true => cast(&array, &arrow_type(DataType::Decimal))?,
        false => array,
    };
    Ok(result_of(&left, &right, array))
}

/// Whether each value equals one of `items`, which have the type `dtype`. A value that
/// equals none of them gives null if a null is among them, as a chain of `==` joined by
/// `or` would.
fn membership(value: Col, items: &[biggo_plan::Scalar], dtype: DataType) -> Result<Col> {
    use biggo_plan::Scalar;
    /// Up to this many items are compared one after the other, a column at a time.
    const COMPARED: usize = 8;
    let unknown = items.iter().any(|item| matches!(item, Scalar::Null));
    // What a value that equals no item gives.
    let missed = if unknown { None } else { Some(false) };
    value.map(|array| {
        let hashed = matches!(array.data_type(), ArrowType::Int64 | ArrowType::Utf8);
        if items.len() > COMPARED && hashed {
            let found: BooleanArray = match array.data_type() {
                ArrowType::Int64 => {
                    let wanted: hashbrown::HashSet<i64> = items
                        .iter()
                        .filter_map(|item| match item {
                            Scalar::Int(item) => Some(*item),
                            _ => None,
                        })
                        .collect();
                    let values = array.as_primitive::<Int64Type>().iter();
                    values
                        .map(|value| {
                            if wanted.contains(&value?) {
                                Some(true)
                            } else {
                                missed
                            }
                        })
                        .collect()
                }
                _ => {
                    let wanted: hashbrown::HashSet<&str> = items
                        .iter()
                        .filter_map(|item| match item {
                            Scalar::Str(item) => Some(&**item),
                            _ => None,
                        })
                        .collect();
                    let values = array.as_string::<i32>().iter();
                    values
                        .map(|value| {
                            if wanted.contains(value?) {
                                Some(true)
                            } else {
                                missed
                            }
                        })
                        .collect()
                }
            };
            return Ok(Arc::new(found) as ArrayRef);
        }
        // Null for a null value, and otherwise false until an item is found equal.
        let nothing = BooleanBuffer::new_unset(array.len());
        let mut found = BooleanArray::new(nothing, array.logical_nulls());
        for item in items {
            let item = Col::Scalar(scalar_array(item, dtype)?);
            let equal = cmp::eq(&Col::Array(array.clone()), &item)?;
            found = boolean::or_kleene(&found, &equal)?;
        }
        Ok(Arc::new(found) as ArrayRef)
    })
}

fn decimal_overflow() -> ArrowError {
    ArrowError::ComputeError("decimal overflow".into())
}

/// Multiplies or divides decimals, rounding the result to the digits a decimal holds.
fn decimal_binary(op: BinaryOp, left: &Col, right: &Col, rows: usize) -> Result<Col> {
    let compute = |a: i128, b: i128| match op {
        BinaryOp::Mul => scalar::decimal_mul(a, b).ok_or_else(decimal_overflow),
        _ if b == 0 => Err(ArrowError::DivideByZero),
        BinaryOp::Div => scalar::decimal_div(a, b).ok_or_else(decimal_overflow),
        _ => Ok(a % b),
    };
    let (l, r) = (
        left.values().as_primitive::<Decimal128Type>(),
        right.values().as_primitive::<Decimal128Type>(),
    );
    let single = |value: &Col, numbers: &Decimal128Array| {
        (value.is_scalar() && numbers.is_valid(0)).then(|| numbers.value(0))
    };
    let result: Decimal128Array = match (single(left, l), single(right, r)) {
        (_, Some(b)) => l.try_unary(|a| compute(a, b))?,
        (Some(a), _) => r.try_unary(|b| compute(a, b))?,
        _ => {
            let rows = if left.is_scalar() && right.is_scalar() {
                1
            } else {
                rows
            };
            let (l, r) = (
                left.clone().into_array(rows)?,
                right.clone().into_array(rows)?,
            );
            let (l, r) = (
                l.as_primitive::<Decimal128Type>(),
                r.as_primitive::<Decimal128Type>(),
            );
            arrow::compute::try_binary(l, r, compute)?
        }
    };
    Ok(result_of(left, right, decimals(result)?))
}

/// Evaluates `expr` only for the rows where `needed` is true; the other rows get null. This
/// is how an operand that can fail is kept away from rows that must not evaluate it.
fn eval_where(expr: &Expr, batch: &RecordBatch, needed: &BooleanArray) -> Result<ArrayRef> {
    // The columns that the expression does not read need not be filtered. One is left to tell
    // the number of rows.
    let mut read = Vec::new();
    expr.for_each_column(&mut |name| read.extend(batch.schema().index_of(name).ok()));
    read.sort_unstable();
    read.dedup();
    if read.is_empty() && batch.num_columns() > 0 {
        read.push(0);
    }
    let subset = filter_record_batch(&batch.project(&read)?, needed)?;
    let values = eval_array(expr, &subset)?;
    // Row i of the batch is row `position` of the subset if it is needed at all.
    let mut position = 0u32;
    let indices: UInt32Array = needed
        .iter()
        .map(|needed| {
            needed.unwrap_or(false).then(|| {
                position += 1;
                position - 1
            })
        })
        .collect();
    Ok(take(&values, &indices, None)?)
}

fn truth(scalar: &ArrayRef) -> Option<bool> {
    let scalar = scalar.as_boolean();
    scalar.is_valid(0).then(|| scalar.value(0))
}

/// Three-valued `and` (`decisive` false) or `or` (`decisive` true): an operand equal to
/// `decisive` settles the result whatever the other is, even null.
fn logical(batch: &RecordBatch, left: &Expr, right: &Expr, decisive: bool) -> Result<Col> {
    let rows = batch.num_rows();
    let left = eval(left, batch)?;
    if let Col::Scalar(value) = &left
        && truth(value) == Some(decisive)
    {
        return Ok(left);
    }
    let combine = |l: &BooleanArray, r: &BooleanArray| -> Result<ArrayRef> {
        Ok(Arc::new(match decisive {
            false => boolean::and_kleene(l, r)?,
            true => boolean::or_kleene(l, r)?,
        }))
    };
    // The program would not evaluate the right operand for rows the left one settles. That
    // matters only if evaluating it can fail.
    if right.can_fail() && !left.is_scalar() {
        let left = left.into_array(rows)?;
        let left = left.as_boolean();
        let needed: BooleanArray = left.iter().map(|l| Some(l != Some(decisive))).collect();
        let right = eval_where(right, batch, &needed)?;
        return Ok(Col::Array(combine(left, right.as_boolean())?));
    }
    let right = eval(right, batch)?;
    let rows = if left.is_scalar() && right.is_scalar() {
        1
    } else {
        rows
    };
    let (l, r) = (
        left.clone().into_array(rows)?,
        right.clone().into_array(rows)?,
    );
    Ok(result_of(
        &left,
        &right,
        combine(l.as_boolean(), r.as_boolean())?,
    ))
}

fn coalesce(batch: &RecordBatch, left: &Expr, right: &Expr) -> Result<Col> {
    let left = eval(left, batch)?;
    if let Col::Scalar(value) = &left {
        return if value.is_null(0) {
            eval(right, batch)
        } else {
            Ok(left)
        };
    }
    let values = left.values();
    if values.null_count() == 0 {
        return Ok(left);
    }
    let present = boolean::is_not_null(values)?;
    if right.can_fail() {
        let missing = boolean::is_null(values)?;
        let right = eval_where(right, batch, &missing)?;
        return Ok(Col::Array(zip::zip(&present, &left, &right)?));
    }
    let right = eval(right, batch)?;
    Ok(Col::Array(zip::zip(&present, &left, &right)?))
}

fn conditional(batch: &RecordBatch, cond: &Expr, then: &Expr, otherwise: &Expr) -> Result<Col> {
    let chosen = match eval(cond, batch)? {
        Col::Scalar(value) => {
            let branch = if truth(&value) == Some(true) {
                then
            } else {
                otherwise
            };
            return eval(branch, batch);
        }
        Col::Array(array) => array,
    };
    // A null condition takes the else branch, as a false one does.
    let chosen = chosen.as_boolean();
    let chosen = match chosen.null_count() {
        0 => chosen.clone(),
        _ => arrow::compute::prep_null_mask_filter(chosen),
    };
    if then.can_fail() || otherwise.can_fail() {
        let then = eval_where(then, batch, &chosen)?;
        let otherwise = eval_where(otherwise, batch, &boolean::not(&chosen)?)?;
        return Ok(Col::Array(zip::zip(&chosen, &then, &otherwise)?));
    }
    let then = eval(then, batch)?;
    let otherwise = eval(otherwise, batch)?;
    Ok(Col::Array(zip::zip(&chosen, &then, &otherwise)?))
}

fn floats(array: &ArrayRef, f: impl Fn(f64) -> f64) -> Result<ArrayRef> {
    let result: Float64Array = array.as_primitive::<Float64Type>().unary(f);
    Ok(Arc::new(result))
}

fn strings(array: &ArrayRef, f: impl Fn(&str) -> String) -> Result<ArrayRef> {
    let result: StringArray = array.as_string::<i32>().iter().map(|s| s.map(&f)).collect();
    Ok(Arc::new(result))
}

/// A duration of `count` units, each `unit` microseconds long.
fn durations(array: &ArrayRef, unit: i64) -> Result<ArrayRef> {
    let overflow = || ArrowError::ComputeError("duration overflow".into());
    let micros: DurationMicrosecondArray = match array.data_type() {
        ArrowType::Int64 => array
            .as_primitive::<Int64Type>()
            .try_unary(|count| count.checked_mul(unit).ok_or_else(overflow))?,
        _ => array.as_primitive::<Float64Type>().try_unary(|count| {
            let micros = (count * unit as f64).round();
            match micros.is_finite() && micros.abs() < 9.2e18 {
                true => Ok(micros as i64),
                false => Err(overflow()),
            }
        })?,
    };
    Ok(Arc::new(micros))
}

/// The text of each value for people to read. Numbers with a fraction have as many `decimals`
/// as are asked for.
pub(crate) fn shown(array: &ArrayRef, decimals: Option<i64>) -> Result<ArrayRef> {
    let Some(decimals) = decimals else {
        return to_strings(array);
    };
    let strings: StringArray = match array.data_type() {
        ArrowType::Float64 => {
            let values = array.as_primitive::<Float64Type>().iter();
            let shown = |value| text::format_float(value, decimals, "");
            values.map(|value| value.map(shown)).collect()
        }
        ArrowType::Decimal128(..) => {
            let values = array.as_primitive::<Decimal128Type>().iter();
            let shown = |value| text::format_exact(value, scalar::DECIMAL_SCALE, decimals, "");
            values.map(|value| value.map(shown)).collect()
        }
        _ => return to_strings(array),
    };
    Ok(Arc::new(strings))
}

/// The text of each value, as `print` shows it.
pub fn to_strings(array: &ArrayRef) -> Result<ArrayRef> {
    let strings: StringArray = match array.data_type() {
        ArrowType::Decimal128(..) => {
            let values = array.as_primitive::<Decimal128Type>().iter();
            values.map(|v| v.map(scalar::format_decimal)).collect()
        }
        ArrowType::Timestamp(..) => {
            let values = array.as_primitive::<TimestampMicrosecondType>().iter();
            values.map(|v| v.map(scalar::format_datetime)).collect()
        }
        ArrowType::Duration(_) => {
            let values = array.as_primitive::<DurationMicrosecondType>().iter();
            values.map(|v| v.map(scalar::format_duration)).collect()
        }
        _ => return cast(array, &ArrowType::Utf8),
    };
    Ok(Arc::new(strings))
}

/// Stops the program if `pivot` has no column for some of the `values` of `column`, and names
/// the first few of them.
fn check_listed(listed: &BooleanArray, values: &ArrayRef, column: &str) -> Result<()> {
    /// How many values the message names at most.
    const NAMED: usize = 5;
    if listed.true_count() == listed.len() {
        return Ok(());
    }
    let texts = to_strings(values)?;
    let texts = texts.as_string::<i32>();
    let mut missing: Vec<String> = Vec::new();
    for row in (0..listed.len()).filter(|&row| !listed.value(row)) {
        let text = match (texts.is_valid(row), values.data_type()) {
            (false, _) => "null".to_string(),
            (true, ArrowType::Utf8) => Quoted(texts.value(row)).to_string(),
            (true, _) => texts.value(row).to_string(),
        };
        if missing.contains(&text) {
            continue;
        }
        if missing.len() == NAMED {
            missing.push("others".into());
            break;
        }
        missing.push(text);
    }
    let last = missing.pop().unwrap_or_default();
    let found = match missing.is_empty() {
        true => format!("no column for the value {last}"),
        false => format!(
            "no columns for the values {} and {last}",
            missing.join(", ")
        ),
    };
    Err(Error::new(format!(
        "`pivot` has {found} of `{column}`; add to its list what is missing, or give all other \
         rows one column with `others = \"other\"`, or leave them out with `others = null`"
    )))
}

fn call(func: ScalarFn, mut args: Vec<Col>, dtype: DataType, rows: usize) -> Result<Col> {
    let first = args.remove(0);
    let part = |part| {
        first
            .clone()
            .map(|array| cast(&temporal::date_part(array, part)?, &ArrowType::Int64))
    };
    match func {
        ScalarFn::Listed => {
            let listed = first.into_array(rows)?;
            let values = args.remove(0).into_array(rows)?;
            let column = match args.first() {
                Some(Col::Scalar(name)) => name.as_string::<i32>().value(0),
                _ => "",
            };
            check_listed(listed.as_boolean(), &values, column)?;
            Ok(Col::Array(listed))
        }
        ScalarFn::Present => {
            let missing = first.into_array(rows)?;
            if missing.as_boolean().true_count() > 0 {
                let column = match args.first() {
                    Some(Col::Scalar(name)) => name.as_string::<i32>().value(0),
                    _ => "",
                };
                return Err(Error::new(format!(
                    "`{column}` is null in a row that has come since `assert_no_nulls` looked at \
                     the table"
                )));
            }
            Ok(Col::Array(Arc::new(boolean::not(missing.as_boolean())?)))
        }
        ScalarFn::IsNull => first.map(|array| Ok(Arc::new(boolean::is_null(array)?))),
        ScalarFn::Abs => first.map(|array| match array.data_type() {
            ArrowType::Int64 => {
                let ints = array.as_primitive::<Int64Type>();
                let overflow = || ArrowError::ArithmeticOverflow(String::new());
                let result: Int64Array =
                    ints.try_unary(|v| v.checked_abs().ok_or_else(overflow))?;
                Ok(Arc::new(result) as ArrayRef)
            }
            ArrowType::Decimal128(..) => {
                let values = array.as_primitive::<Decimal128Type>();
                let result: Decimal128Array =
                    values.try_unary(|v| v.checked_abs().ok_or_else(decimal_overflow))?;
                decimals(result)
            }
            _ => floats(array, f64::abs),
        }),
        ScalarFn::Round => {
            let digits = match args.first() {
                Some(Col::Scalar(digits)) if digits.is_valid(0) => {
                    digits.as_primitive::<Int64Type>().value(0)
                }
                _ => 0,
            };
            first.map(|array| match array.data_type() {
                ArrowType::Decimal128(..) => {
                    let values = array.as_primitive::<Decimal128Type>();
                    let rounded: Decimal128Array = values.try_unary(|v| {
                        scalar::decimal_round(v, digits).ok_or_else(decimal_overflow)
                    })?;
                    decimals(rounded)
                }
                _ => {
                    let scale = 10f64.powi(digits.clamp(-300, 300) as i32);
                    floats(array, |v| (v * scale).round() / scale)
                }
            })
        }
        ScalarFn::Floor => first.map(|array| floats(array, f64::floor)),
        ScalarFn::Ceil => first.map(|array| floats(array, f64::ceil)),
        ScalarFn::Sqrt => first.map(|array| floats(array, f64::sqrt)),
        ScalarFn::Lower => first.map(|array| strings(array, str::to_lowercase)),
        ScalarFn::Upper => first.map(|array| strings(array, str::to_uppercase)),
        ScalarFn::Trim if args.is_empty() => {
            first.map(|array| strings(array, |s| s.trim().to_string()))
        }
        ScalarFn::Length => first.map(|array| {
            let lengths = array.as_string::<i32>().iter();
            let lengths: Int64Array = lengths
                .map(|s| s.map(|s| s.chars().count() as i64))
                .collect();
            Ok(Arc::new(lengths) as ArrayRef)
        }),
        ScalarFn::Contains | ScalarFn::StartsWith | ScalarFn::EndsWith => {
            let pattern = args.remove(0);
            let found = match func {
                ScalarFn::Contains => comparison::contains(&first, &pattern)?,
                ScalarFn::StartsWith => comparison::starts_with(&first, &pattern)?,
                _ => comparison::ends_with(&first, &pattern)?,
            };
            Ok(result_of(&first, &pattern, Arc::new(found)))
        }
        ScalarFn::Year => part(temporal::DatePart::Year),
        ScalarFn::Month => part(temporal::DatePart::Month),
        ScalarFn::Day => part(temporal::DatePart::Day),
        ScalarFn::Hour => part(temporal::DatePart::Hour),
        ScalarFn::Minute => part(temporal::DatePart::Minute),
        ScalarFn::Second => part(temporal::DatePart::Second),
        ScalarFn::Days => first.map(|array| durations(array, 86_400_000_000)),
        ScalarFn::Hours => first.map(|array| durations(array, 3_600_000_000)),
        ScalarFn::Minutes => first.map(|array| durations(array, 60_000_000)),
        ScalarFn::Seconds => first.map(|array| durations(array, 1_000_000)),
        ScalarFn::TotalSeconds => first.map(|array| {
            let micros = array.as_primitive::<DurationMicrosecondType>();
            let seconds: Float64Array = micros.unary(|micros| micros as f64 / 1e6);
            Ok(Arc::new(seconds) as ArrayRef)
        }),
        ScalarFn::ToString => first.map(to_strings),
        ScalarFn::ToInt => first.map(|array| match array.data_type() {
            // Converting to an int drops the fraction; Arrow would round instead.
            ArrowType::Float64 => {
                let floats = array.as_primitive::<Float64Type>();
                let result: Int64Array = floats.try_unary(|v| {
                    let whole = v.trunc();
                    if (-9.223372036854776e18..9.223372036854776e18).contains(&whole) {
                        Ok(whole as i64)
                    } else {
                        Err(ArrowError::ComputeError(format!(
                            "{v} does not fit in an int"
                        )))
                    }
                })?;
                Ok(Arc::new(result) as ArrayRef)
            }
            ArrowType::Decimal128(..) => {
                let values = array.as_primitive::<Decimal128Type>();
                let one = 10i128.pow(scalar::DECIMAL_SCALE);
                let result: Int64Array = values.try_unary(|v| {
                    i64::try_from(v / one).map_err(|_| {
                        let text = scalar::format_decimal(v);
                        ArrowError::ComputeError(format!("{text} does not fit in an int"))
                    })
                })?;
                Ok(Arc::new(result) as ArrayRef)
            }
            _ => convert(array, dtype, None, false),
        }),
        ScalarFn::ToFloat | ScalarFn::ToDecimal | ScalarFn::ToDate | ScalarFn::ToDateTime => {
            let zone = zone(args.first())?;
            first.map(|array| convert(array, dtype, zone, false))
        }
        ScalarFn::JsonGet | ScalarFn::TryJsonGet => {
            args.insert(0, first);
            json_get::call(&args, func == ScalarFn::TryJsonGet)
        }
        ScalarFn::Substring
        | ScalarFn::Replace
        | ScalarFn::SplitPart
        | ScalarFn::PadLeft
        | ScalarFn::PadRight
        | ScalarFn::IndexOf
        | ScalarFn::RegexMatch
        | ScalarFn::RegexExtract
        | ScalarFn::RegexReplace
        | ScalarFn::Trim
        | ScalarFn::TrimLeft
        | ScalarFn::TrimRight
        | ScalarFn::Left
        | ScalarFn::Right
        | ScalarFn::Repeat
        | ScalarFn::Reverse
        | ScalarFn::Title
        | ScalarFn::Concat
        | ScalarFn::Like
        | ScalarFn::RegexCount
        | ScalarFn::FormatNumber
        | ScalarFn::FormatPercent
        | ScalarFn::Sha256
        | ScalarFn::Md5 => {
            args.insert(0, first);
            crate::text::call(func, &args, dtype, rows)
        }
        ScalarFn::Weekday
        | ScalarFn::Week
        | ScalarFn::Quarter
        | ScalarFn::DayOfYear
        | ScalarFn::ToZone
        | ScalarFn::ToUtc
        | ScalarFn::StartOfWeek
        | ScalarFn::StartOfMonth
        | ScalarFn::StartOfQuarter
        | ScalarFn::StartOfYear
        | ScalarFn::EndOfMonth
        | ScalarFn::AddDays
        | ScalarFn::AddMonths
        | ScalarFn::AddYears
        | ScalarFn::DaysBetween
        | ScalarFn::MonthsBetween
        | ScalarFn::YearsBetween
        | ScalarFn::TotalDays
        | ScalarFn::TotalHours
        | ScalarFn::TotalMinutes
        | ScalarFn::MakeDate
        | ScalarFn::MakeDateTime
        | ScalarFn::FormatDate
        | ScalarFn::ParseDate
        | ScalarFn::ParseDateTime
        | ScalarFn::TryParseDate
        | ScalarFn::TryParseDateTime
        | ScalarFn::TimeBucket
        | ScalarFn::MonthName
        | ScalarFn::DayName
        | ScalarFn::IsWeekend
        | ScalarFn::ToUnix
        | ScalarFn::FromUnix
        | ScalarFn::FiscalYear
        | ScalarFn::BuddhistYear => {
            args.insert(0, first);
            crate::dates::call(func, &args, dtype, rows)
        }
        _ => {
            args.insert(0, first);
            crate::math::call(func, &args, dtype, rows)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A single value is written by `scalar::format_float` and a column by Arrow, and a text
    /// must not show which of them it was.
    #[test]
    fn a_float_of_a_column_is_written_like_a_single_one() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut floats = vec![0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX];
        for power in -320..309 {
            let ten: f64 = format!("1e{power}").parse().unwrap();
            floats.extend([ten, ten.next_down(), ten.next_up(), -ten, ten * 1.25]);
        }
        for _ in 0..20_000 {
            floats.push(f64::from_bits(next()));
            // Just between two numbers with one digit less.
            floats.push(1e15 + (next() % 1_000_000_000) as f64 + 0.25);
            floats.push((next() % 2_000_000) as f64 / 1e9);
            floats.push((next() % 1_000_000_000) as f64 / 100.0);
        }
        let column: ArrayRef = Arc::new(Float64Array::from(floats.clone()));
        let written = to_strings(&column).unwrap();
        for (value, written) in floats.iter().zip(written.as_string::<i32>()) {
            assert_eq!(written, Some(&*scalar::format_float(*value)));
        }
    }
}
