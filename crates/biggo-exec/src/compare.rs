//! Where two tables differ, for the tests of a program.

use std::sync::Arc;

use arrow::array::RecordBatch;
use arrow::compute::kernels::cmp::distinct;
use biggo_plan::{Plan, Scalar};

use crate::{BatchIter, Result, convert, execute, optimize};

/// The first difference between two tables.
#[derive(Debug, PartialEq)]
pub enum Difference {
    /// Which row it is, counted from zero, and its values in the one table and in the other.
    Row(usize, Vec<Scalar>, Vec<Scalar>),
    /// How many rows each has, where the one begins with all the rows of the other.
    Length(usize, usize),
}

/// The rows of a table from some row on.
struct Rows {
    batches: BatchIter,
    /// Those that have been computed already.
    ready: Option<RecordBatch>,
}

impl Rows {
    fn of(plan: &Arc<Plan>) -> Result<Rows> {
        let batches = execute(&optimize(plan))?;
        Ok(Rows {
            batches,
            ready: None,
        })
    }

    /// Some rows, unless there are none left.
    fn next(&mut self) -> Result<Option<RecordBatch>> {
        let ready = self.ready.take().map(Ok);
        let mut batches = ready.into_iter().chain(&mut self.batches);
        batches
            .find(|batch| batch.as_ref().map_or(true, |batch| batch.num_rows() > 0))
            .transpose()
    }

    /// How many rows are left.
    fn count(mut self) -> Result<usize> {
        let mut rows = 0;
        while let Some(batch) = self.next()? {
            rows += batch.num_rows();
        }
        Ok(rows)
    }
}

/// Compares two tables of one type, a batch at a time, up to the first row that differs.
pub fn difference(left: &Arc<Plan>, right: &Arc<Plan>) -> Result<Option<Difference>> {
    let (mut left, mut right) = (Rows::of(left)?, Rows::of(right)?);
    let mut same = 0;
    loop {
        let (one, other) = match (left.next()?, right.next()?) {
            (Some(one), Some(other)) => (one, other),
            (None, None) => return Ok(None),
            (one, other) => {
                left.ready = one;
                right.ready = other;
                let (one, other) = (same + left.count()?, same + right.count()?);
                return Ok(Some(Difference::Length(one, other)));
            }
        };
        let rows = one.num_rows().min(other.num_rows());
        if let Some(row) = first(&one.slice(0, rows), &other.slice(0, rows))? {
            let values = |batch: &RecordBatch| -> Result<Vec<Scalar>> {
                let columns = batch.columns().iter();
                columns
                    .map(|column| convert::scalar_at(column, row))
                    .collect()
            };
            let found = Difference::Row(same + row, values(&one)?, values(&other)?);
            return Ok(Some(found));
        }
        same += rows;
        left.ready = Some(one.slice(rows, one.num_rows() - rows));
        right.ready = Some(other.slice(rows, other.num_rows() - rows));
    }
}

/// The first row in which two batches of one length differ. A null is the same as a null.
fn first(one: &RecordBatch, other: &RecordBatch) -> Result<Option<usize>> {
    let mut first = None;
    for (one, other) in one.columns().iter().zip(other.columns()) {
        let differs = distinct(one, other)?;
        let row = differs.values().set_indices().next();
        first = first.into_iter().chain(row).min();
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    use arrow::array::{ArrayRef, Float64Array, Int64Array, StringArray};
    use biggo_plan::{ColType, DataType, Field, Schema};

    /// A table whose rows are cut into batches of the given sizes.
    fn table(rows: &[(Option<i64>, f64, &str)], sizes: &[usize]) -> Arc<Plan> {
        let schema = Arc::new(Schema::new(vec![
            Field::new("n", ColType::nullable(DataType::Int)),
            Field::new("x", ColType::required(DataType::Float)),
            Field::new("s", ColType::required(DataType::Str)),
        ]));
        let mut rows = rows.iter();
        let batches = sizes.iter().map(|&size| {
            let rows: Vec<_> = rows.by_ref().take(size).collect();
            assert_eq!(rows.len(), size);
            let columns: Vec<ArrayRef> = vec![
                Arc::new(rows.iter().map(|row| row.0).collect::<Int64Array>()),
                Arc::new(rows.iter().map(|row| Some(row.1)).collect::<Float64Array>()),
                Arc::new(rows.iter().map(|row| Some(row.2)).collect::<StringArray>()),
            ];
            convert::batch(&schema, columns, size).unwrap()
        });
        let batches = batches.collect();
        Arc::new(crate::memory(schema, batches))
    }

    #[test]
    fn tables_are_compared_however_they_are_cut() {
        let rows = [
            (Some(1), 0.5, "a"),
            (None, f64::NAN, "b"),
            (Some(3), 1.5, ""),
            (Some(4), 2.5, "d"),
            (Some(5), 3.5, "e"),
        ];
        let find = |other: &[(Option<i64>, f64, &str)], sizes: &[usize]| {
            let one = table(&rows, &[2, 3]);
            let found = difference(&one, &table(other, sizes)).unwrap();
            let turned = difference(&table(other, sizes), &one).unwrap();
            let turned = turned.map(|found| match found {
                Difference::Row(row, one, other) => Difference::Row(row, other, one),
                Difference::Length(one, other) => Difference::Length(other, one),
            });
            // A NaN is not equal to itself, which `assert_eq!` goes by.
            assert_eq!(format!("{found:?}"), format!("{turned:?}"));
            found
        };
        for sizes in [&[5][..], &[1, 0, 1, 2, 1], &[4, 1], &[0, 2, 3]] {
            assert_eq!(find(&rows, sizes), None);
            let mut other = rows;
            other[3].2 = "x";
            other[4].0 = None;
            let row = |text: &str| {
                let text = Scalar::Str(text.into());
                vec![Scalar::Int(4), Scalar::Float(2.5), text]
            };
            let expected = Difference::Row(3, row("d"), row("x"));
            assert_eq!(find(&other, sizes), Some(expected));
        }
        assert_eq!(find(&rows[..3], &[1, 2]), Some(Difference::Length(5, 3)));
        assert_eq!(find(&[], &[]), Some(Difference::Length(5, 0)));
        let mut other = rows;
        other[1].0 = Some(0);
        let found = find(&other[..2], &[2]);
        assert!(matches!(found, Some(Difference::Row(1, ..))), "{found:?}");
    }
}
