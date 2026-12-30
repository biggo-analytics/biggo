//! Which row groups of a Parquet file can have rows that a query asks for. A file notes the
//! least and the greatest value that each column has in each of its row groups. Where rows are
//! stored in the order of a time or a key, a condition on that column leaves few to be read.

use std::collections::HashMap;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, TimestampMicrosecondArray};
use arrow::compute::nullif;
use arrow::datatypes::{DataType as ArrowType, Date32Type, Float64Type, TimestampMicrosecondType};
use biggo_plan::dates;
use biggo_plan::{BinaryOp, ColType, DataType, Expr, ExprKind, Field, Scalar, Schema};
use parquet::arrow::arrow_reader::ArrowReaderMetadata;
use parquet::arrow::arrow_reader::statistics::StatisticsConverter;
use parquet::basic::ColumnOrder;

use crate::convert::batch;
use crate::expr::eval_array;
use crate::scan::{Shape, declared};

/// The least and the greatest value of a column in each row group, as the column holds them
/// once it is read: no value lies outside of the two. Null stands for one that is not known.
type Bounds = (ArrayRef, ArrayRef);

/// Of a list with more items than this, none is looked for.
const MOST_ITEMS: usize = 100;

struct Statistics<'a> {
    metadata: &'a ArrowReaderMetadata,
    shape: &'a Shape,
    /// The bounds of the columns that have been asked for.
    known: HashMap<Arc<str>, Option<Bounds>>,
}

/// For each row group of a file, whether any of its rows can pass the conditions of a scan.
pub(crate) fn wanted(metadata: &ArrowReaderMetadata, shape: &Shape) -> Vec<bool> {
    let mut statistics = Statistics {
        metadata,
        shape,
        known: HashMap::new(),
    };
    let mut wanted = vec![true; metadata.metadata().num_row_groups()];
    for condition in &shape.filters {
        let passes = statistics.may_pass(condition);
        wanted = both(wanted, passes, |a, b| a && b);
    }
    wanted
}

fn both(left: Vec<bool>, right: Vec<bool>, join: impl Fn(bool, bool) -> bool) -> Vec<bool> {
    left.into_iter()
        .zip(right)
        .map(|(a, b)| join(a, b))
        .collect()
}

impl Statistics<'_> {
    /// For each row group, whether `condition` can be true for one of its rows. That it cannot
    /// is said only if it is sure.
    fn may_pass(&mut self, condition: &Expr) -> Vec<bool> {
        use BinaryOp::{And, Eq, Ge, Gt, In, Le, Lt, Or};
        let unknown = vec![true; self.metadata.metadata().num_row_groups()];
        let ExprKind::Binary(op, left, right) = &condition.kind else {
            return unknown;
        };
        // `5 < x` says the same as `x > 5`.
        let turned = match op {
            And => return both(self.may_pass(left), self.may_pass(right), |a, b| a && b),
            Or => return both(self.may_pass(left), self.may_pass(right), |a, b| a || b),
            Lt => Gt,
            Le => Ge,
            Gt => Lt,
            Ge => Le,
            Eq | In => *op,
            _ => return unknown,
        };
        let is_value = |expr: &Expr| matches!(expr.kind, ExprKind::Literal(_));
        let (column, op, value) = match (left.as_column(), right.as_column()) {
            (Some(column), None) if is_value(right) => (column, *op, right),
            (None, Some(column)) if is_value(left) && turned != In => (column, turned, left),
            _ => return unknown,
        };
        let Some((least, greatest)) = self.bounds(column) else {
            return unknown;
        };
        let holds = |bounds: &ArrayRef, op, value: &Expr| holds(bounds, column, op, value);
        let within = |value: &Expr| {
            let above = holds(&least, Le, value);
            both(above, holds(&greatest, Ge, value), |a, b| a && b)
        };
        match (op, &value.kind) {
            // A row passes `x < 5` only if the least of them does, and so on.
            (Lt | Le, _) => holds(&least, op, value),
            (Gt | Ge, _) => holds(&greatest, op, value),
            (Eq, _) => within(value),
            (_, ExprKind::Literal(Scalar::List(items))) if items.len() <= MOST_ITEMS => {
                let none = vec![false; unknown.len()];
                items.iter().fold(none, |found, item| {
                    let item = Expr::literal(item.clone(), value.ty);
                    both(found, within(&item), |a, b| a || b)
                })
            }
            _ => unknown,
        }
    }

    fn bounds(&mut self, column: &Arc<str>) -> Option<Bounds> {
        if !self.known.contains_key(column) {
            let field = self.shape.read.field(column);
            let bounds = field.and_then(|field| self.read(field));
            self.known.insert(column.clone(), bounds);
        }
        self.known[column].clone()
    }

    fn read(&self, field: &Field) -> Option<Bounds> {
        let (schema, file) = (self.metadata.schema(), self.metadata.metadata());
        let parquet = file.file_metadata().schema_descr();
        let converter = StatisticsConverter::try_new(&field.name, schema, parquet).ok()?;
        let place = converter.parquet_column_index()?;
        let from = converter.arrow_field().data_type();
        if !keeps_order(from, field.ty.dtype) {
            return None;
        }
        // Writers of old noted the least and the greatest in an order that not every type has.
        match file.file_metadata().column_order(place) {
            ColumnOrder::UNDEFINED | ColumnOrder::UNKNOWN => return None,
            _ => {}
        }
        let old = file.row_groups().iter().map(|group| {
            let noted = group.column(place).statistics();
            Some(noted.is_none_or(|noted| noted.is_min_max_deprecated()))
        });
        let old: BooleanArray = old.collect();
        let least = converter.row_group_mins(file.row_groups()).ok()?;
        let greatest = converter.row_group_maxes(file.row_groups()).ok()?;
        let read = |bounds: ArrayRef| -> Option<ArrayRef> {
            let bounds = nullif(&bounds, &old).ok()?;
            // A bound that cannot be read belongs to a row group that cannot be read, or it is
            // no value of it.
            declared(&bounds, field, self.shape.zone).ok()?
        };
        let (mut least, mut greatest) = (read(least)?, read(greatest)?);
        if let ArrowType::Timestamp(_, Some(_)) = from {
            // The clocks of a place are put back now and then, so that a later moment can have
            // an earlier time. They never go back by two days.
            least = moved(&least, -2)?;
            greatest = moved(&greatest, 2)?;
        }
        if field.ty.dtype == DataType::Float {
            // Nothing is noted of values that are "not a number", which come after all others.
            let nan: BooleanArray = least
                .as_primitive::<Float64Type>()
                .iter()
                .map(|value| Some(value.is_none_or(f64::is_nan)))
                .collect();
            least = nullif(&crate::expr::canonical(least), &nan).ok()?;
            greatest = arrow::array::new_null_array(greatest.data_type(), greatest.len());
        }
        Some((least, greatest))
    }
}

/// Whether of two values of the type `from` the greater one is not the smaller one after it is
/// read as `to`.
fn keeps_order(from: &ArrowType, to: DataType) -> bool {
    use ArrowType::*;
    match from {
        Dictionary(_, values) => keeps_order(values, to),
        Utf8 | LargeUtf8 | Utf8View => to == DataType::Str,
        Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 | Float32 | Float64
        | Decimal32(..) | Decimal64(..) | Decimal128(..) | Decimal256(..) => {
            matches!(to, DataType::Int | DataType::Float | DataType::Decimal)
        }
        Date32 | Date64 | Timestamp(..) => matches!(to, DataType::Date | DataType::DateTime),
        _ => false,
    }
}

/// Dates or moments some days later.
fn moved(times: &ArrayRef, days: i32) -> Option<ArrayRef> {
    Some(match times.data_type() {
        ArrowType::Date32 => {
            let dates = times.as_primitive::<Date32Type>();
            Arc::new(dates.unary::<_, Date32Type>(|date| date.saturating_add(days)))
        }
        ArrowType::Timestamp(..) => {
            let moments = times.as_primitive::<TimestampMicrosecondType>();
            let moved = moments.unary(|moment| moment.saturating_add(i64::from(days) * dates::DAY));
            let moved: TimestampMicrosecondArray = moved;
            Arc::new(moved)
        }
        _ => return None,
    })
}

/// For each of the values, whether it stands to `value` as `op` says, or is not known.
fn holds(values: &ArrayRef, column: &Arc<str>, op: BinaryOp, value: &Expr) -> Vec<bool> {
    let ty = ColType::nullable(value.ty.dtype);
    let schema = Schema::new(vec![Field::new(column.clone(), ty)]);
    let left = Expr::column(column.clone(), ty);
    let kind = ExprKind::Binary(op, Box::new(left), Box::new(value.clone()));
    let test = Expr::new(kind, ColType::nullable(DataType::Bool));
    let rows = values.len();
    let tested =
        batch(&schema, vec![values.clone()], rows).and_then(|batch| eval_array(&test, &batch));
    match tested {
        Ok(tested) => tested
            .as_boolean()
            .iter()
            .map(|holds| holds.unwrap_or(true))
            .collect(),
        Err(_) => vec![true; rows],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use arrow::array::{
        Decimal128Array, Float64Array, Int64Array, RecordBatch, StringArray, UInt64Array,
    };
    use parquet::arrow::ArrowWriter;
    use parquet::arrow::arrow_reader::ArrowReaderOptions;
    use parquet::file::properties::WriterProperties;

    /// Whether each row group of a file with the one column `x`, of which each row group has
    /// two values, can have a row that passes `x op value`.
    fn groups(
        x: ArrayRef,
        dtype: DataType,
        tests: &[(BinaryOp, Scalar)],
        zone: Option<&str>,
    ) -> Vec<Vec<bool>> {
        let file = RecordBatch::try_from_iter([("x", x)]).unwrap();
        let mut bytes = Vec::new();
        let two = WriterProperties::builder().set_max_row_group_row_count(Some(2));
        let mut writer =
            ArrowWriter::try_new(&mut bytes, file.schema(), Some(two.build())).unwrap();
        writer.write(&file).unwrap();
        let footer = Arc::new(writer.close().unwrap());
        let metadata = ArrowReaderMetadata::try_new(footer, ArrowReaderOptions::new()).unwrap();
        let ty = ColType::nullable(dtype);
        let found = tests.iter().map(|(op, value)| {
            let (x, value) = (Expr::column("x", ty), Expr::literal(value.clone(), ty));
            let kind = ExprKind::Binary(*op, Box::new(x), Box::new(value));
            let test = Expr::new(kind, ColType::nullable(DataType::Bool));
            let mut shape = Shape::plain("x.parquet", vec![Field::new("x", ty)]);
            shape.filters = vec![test];
            shape.zone = zone.map(|name| biggo_plan::Zone::named(name).unwrap());
            wanted(&metadata, &shape)
        });
        found.collect()
    }

    #[test]
    fn row_groups_without_a_wanted_value_are_left_out() {
        use BinaryOp::{Eq, Ge, Gt, In, Le, Lt, Ne};
        let ints = || Arc::new(Int64Array::from(vec![1, 3, 5, 7, 9, 9])) as ArrayRef;
        let int = Scalar::Int;
        let tests = [
            (Lt, int(5)),
            (Le, int(5)),
            (Gt, int(3)),
            (Ge, int(3)),
            (Eq, int(4)),
            (Eq, int(5)),
            (Ne, int(9)),
            (In, Scalar::List([int(2), int(9)].into())),
            (Eq, Scalar::Null),
        ];
        let expected = [
            [true, false, false],
            [true, true, false],
            [false, true, true],
            [true, true, true],
            [false, false, false],
            [false, true, false],
            [true, true, true],
            [true, false, true],
            [true, true, true],
        ];
        assert_eq!(groups(ints(), DataType::Int, &tests, None), expected);

        // A number that is read as another type keeps its place among the others.
        let large = UInt64Array::from(vec![0, 1, 1 << 62, (1 << 62) + 1]);
        let tests = [(Gt, int(1)), (Lt, int(1 << 62))];
        let expected = [[false, true], [true, false]];
        assert_eq!(
            groups(Arc::new(large), DataType::Int, &tests, None),
            expected
        );
        let cents = Decimal128Array::from(vec![199, 250, -300, 100]);
        let cents = Arc::new(cents.with_precision_and_scale(10, 2).unwrap());
        let tests = [(Ge, Scalar::Decimal(2_500_000)), (Lt, Scalar::Decimal(0))];
        let expected = [[true, false], [false, true]];
        assert_eq!(groups(cents, DataType::Decimal, &tests, None), expected);
        // The text of a number does not.
        let expected = [[true, true, true]];
        let tests = [(Lt, Scalar::Str("1".into()))];
        assert_eq!(groups(ints(), DataType::Str, &tests, None), expected);
    }

    #[test]
    fn what_a_file_does_not_note_is_not_taken_for_known() {
        use BinaryOp::{Eq, Gt, Le, Lt};
        // A file does not say that a column has a "not a number", which is above all numbers.
        let floats = Float64Array::from(vec![1.0, f64::NAN, -0.0, 2.0, f64::NAN, f64::NAN]);
        let float = Scalar::Float;
        let tests = [
            (Gt, float(5.0)),
            (Lt, float(0.5)),
            (Le, float(0.0)),
            (Eq, float(9.0)),
        ];
        let expected = [
            [true, true, true],
            [false, true, true],
            [false, true, true],
            [true, true, true],
        ];
        assert_eq!(
            groups(Arc::new(floats), DataType::Float, &tests, None),
            expected
        );
        // Nor can it note a value where there is none.
        let missing = Int64Array::from(vec![None, None, Some(1), None]);
        let tests = [(Gt, Scalar::Int(5))];
        let expected = [[true, false]];
        assert_eq!(
            groups(Arc::new(missing), DataType::Int, &tests, None),
            expected
        );
        // Of a long text it notes the beginning.
        let long = |end: &str| "ก".repeat(100) + end;
        let texts = StringArray::from(vec![long("a"), long("c"), "a".into(), "b".into()]);
        let text = |text: String| Scalar::Str(text.into());
        let tests = [
            (Eq, text(long("b"))),
            (Gt, text(long("c"))),
            (Lt, text("a".into())),
        ];
        let expected = [[true, false], [true, false], [false, false]];
        assert_eq!(
            groups(Arc::new(texts), DataType::Str, &tests, None),
            expected
        );
    }

    #[test]
    fn clocks_that_are_put_back_hide_no_row() {
        use BinaryOp::{Ge, Lt};
        let at = |text: &str| biggo_plan::scalar::parse_datetime(text).unwrap();
        // In Berlin these are 02:59:59 in summer time and 02:00:00 in winter time.
        let moments = [
            "2026-10-25T00:59:59",
            "2026-10-25T01:00:00",
            "2026-11-01T00:00:00",
        ];
        let moments = moments.iter().map(|text| at(text));
        let moments = TimestampMicrosecondArray::from_iter_values(moments).with_timezone("UTC");
        let time = |text: &str| Scalar::DateTime(at(text));
        let tests = [
            (Ge, time("2026-10-25T02:59:00")),
            (Lt, time("2026-10-25T02:30:00")),
            (Ge, time("2026-11-04T00:00:00")),
            (Lt, time("2026-10-01T00:00:00")),
        ];
        let expected = [[true, true], [true, false], [false, false], [false, false]];
        let found = groups(
            Arc::new(moments),
            DataType::DateTime,
            &tests,
            Some("Europe/Berlin"),
        );
        assert_eq!(found, expected);
    }
}
