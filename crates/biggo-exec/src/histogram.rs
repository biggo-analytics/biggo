//! How the values of a column are spread.

use std::sync::Arc;

use arrow::array::AsArray;
use arrow::datatypes::Float64Type;
use biggo_plan::{Expr, Field, Name, Plan, Scalar, Schema, histogram_schema};

use crate::{Error, Result, execute, float_of, from_rows, optimize};

/// How many values `histogram` holds on to between looking for the smallest and the largest
/// and counting. If there are more, the query runs a second time.
const HELD_VALUES: usize = 16 << 20;

/// Counts the values of a numeric column in `bins` ranges of equal width between its
/// smallest and largest value. Nulls are left out.
pub fn histogram(plan: &Arc<Plan>, column: &str, bins: usize) -> Result<Plan> {
    histogram_holding(plan, column, bins, HELD_VALUES)
}

fn histogram_holding(plan: &Arc<Plan>, column: &str, bins: usize, most: usize) -> Result<Plan> {
    let schema = plan.schema();
    let field = schema.field(column);
    let field = field.ok_or_else(|| Error::new(format!("internal error: no column `{column}`")))?;
    let value = float_of(Expr::column(field.name.clone(), field.ty));
    let query = Arc::new(Plan::Project {
        input: plan.clone(),
        columns: vec![("value".into(), value.clone())],
        schema: Arc::new(Schema::new(vec![Field::new("value", value.ty)])),
    });
    // The values that are not null, some at a time.
    let values = || -> Result<Box<dyn Iterator<Item = Result<Vec<f64>>>>> {
        let batches = execute(&optimize(&query))?;
        Ok(Box::new(batches.map(|batch| {
            let batch = batch?;
            let floats = batch.column(0).as_primitive::<Float64Type>();
            Ok(floats.iter().flatten().collect())
        })))
    };

    let mut range: Option<(f64, f64)> = None;
    let (mut held, mut some_held) = (Vec::new(), 0);
    for values in values()? {
        let values = values?;
        if let Some(value) = values.iter().find(|value| !value.is_finite()) {
            let value = Scalar::Float(*value);
            return Err(Error::new(format!(
                "`histogram` cannot count {value}, which column `{column}` holds; \
                 `where(is_finite({}))` leaves such rows out",
                Name(column)
            )));
        }
        for &value in &values {
            let (min, max) = range.get_or_insert((value, value));
            (*min, *max) = (min.min(value), max.max(value));
        }
        some_held += values.len();
        match some_held <= most {
            true => held.push(values),
            false => held.clear(),
        }
    }
    let output = Arc::new(histogram_schema());
    let Some((min, max)) = range else {
        return from_rows(&output, &[]);
    };
    // When every value is the same there is nothing to divide: one bin holds them all.
    let bins = if min == max { 1 } else { bins.max(1) };
    let width = match (max - min) / bins as f64 {
        // The two are so far apart that no float can say how far.
        width if width.is_infinite() => max / bins as f64 - min / bins as f64,
        width => width,
    };
    let mut counts = vec![0i64; bins];
    let mut count = |values: &[f64]| {
        for value in values {
            // The largest value belongs to the last bin, not to one past it.
            let bin = match width > 0.0 {
                true => ((value - min) / width) as usize,
                false => 0,
            };
            counts[bin.min(bins - 1)] += 1;
        }
    };
    if some_held <= most {
        held.iter().for_each(|values| count(values));
    } else {
        for values in values()? {
            count(&values?);
        }
    }
    let rows = counts.into_iter().enumerate().map(|(bin, count)| {
        let start = min + width * bin as f64;
        let end = match bin + 1 == bins {
            true => max,
            false => min + width * (bin + 1) as f64,
        };
        vec![Scalar::Float(start), Scalar::Float(end), Scalar::Int(count)]
    });
    from_rows(&output, &rows.collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::to_rows;
    use biggo_plan::{ColType, DataType};

    fn column(values: &[Option<f64>]) -> Arc<Plan> {
        let ty = ColType::nullable(DataType::Float);
        let schema = Arc::new(Schema::new(vec![Field::new("x", ty)]));
        let row = |value: &Option<f64>| vec![value.map_or(Scalar::Null, Scalar::Float)];
        Arc::new(from_rows(&schema, &values.iter().map(row).collect::<Vec<_>>()).unwrap())
    }

    #[test]
    fn a_long_column_is_counted_like_a_short_one() {
        let values: Vec<Option<f64>> = (0..200_000)
            .map(|n| (n % 7 != 0).then_some(f64::from(n % 1000)))
            .collect();
        let table = column(&values);
        let counted =
            |most| to_rows(&Arc::new(histogram_holding(&table, "x", 3, most).unwrap())).unwrap();
        let counts = counted(HELD_VALUES);
        assert_eq!(counts, counted(0));
        assert_eq!(counts, counted(100_000));
        let mut expected = [0, 0, 0];
        for value in values.iter().flatten() {
            expected[(*value / 333.0).min(2.0) as usize] += 1;
        }
        assert_eq!(
            counts.iter().map(|row| row[2].clone()).collect::<Vec<_>>(),
            expected.map(Scalar::Int)
        );
    }

    #[test]
    fn only_finite_values_have_a_bin() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let table = column(&[Some(1.0), Some(value), None]);
            let error = histogram(&table, "x", 3).map(|_| ()).unwrap_err();
            assert!(error.message.contains("`where(is_finite(x))`"), "{error:?}");
        }
        let far = column(&[Some(-1.7e308), Some(1.7e308), Some(1.0)]);
        let rows = to_rows(&Arc::new(histogram(&far, "x", 2).unwrap())).unwrap();
        assert_eq!(
            [&rows[0][2], &rows[1][2]],
            [&Scalar::Int(1), &Scalar::Int(2)]
        );
    }
}
