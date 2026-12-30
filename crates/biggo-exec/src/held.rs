//! Rows that an operation has to hold before it can go on, as a sort does. They stay in the
//! batches in which they came. So there is no second copy of them, and a column can have more
//! text than fits in one array.

use std::cell::OnceCell;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, RecordBatch, RecordBatchOptions, UInt32Array,
    new_null_array,
};
use arrow::compute::{concat, concat_batches, interleave, take};
use arrow::datatypes::DataType as ArrowType;
use arrow::error::ArrowError;
use biggo_plan::{Expr, Schema};
use rayon::prelude::*;

use crate::convert::arrow_schema;
use crate::expr::eval_array;
use crate::ops::parallel;
use crate::scan::BATCH_ROWS;
use crate::{BatchIter, Error, Result, in_order};

/// Batches with fewer rows than this are put together, as what a filter leaves of a table may
/// be a few rows in each of many.
const FEW: usize = BATCH_ROWS / 4;

/// Rows held in memory. Each has a number, from 0 on in the order in which they came.
pub struct Held {
    /// One at least, which says what the columns are when there are no rows.
    batches: Vec<RecordBatch>,
    /// The number of the first row of each batch, and at the end the number of rows.
    starts: Vec<usize>,
    /// The columns that were wanted in one piece. The batches have slices of them.
    whole: Vec<Option<ArrayRef>>,
}

/// Rows of a table that is held, to look up the values of its columns in.
pub struct Places {
    /// Their numbers, and null where no row is wanted.
    rows: UInt32Array,
    /// The batch that each is in and its place there, once a column needs it. Where no row is
    /// wanted, that is a batch after the last one.
    found: OnceCell<Vec<(usize, usize)>>,
}

impl Held {
    /// Holds all of `input`, whose columns are those of `schema`.
    pub fn new(input: BatchIter, schema: &Schema) -> Result<Self> {
        let mut batches = Vec::new();
        let (mut small, mut rows) = (Vec::new(), 0);
        for batch in input {
            let batch = batch?;
            let few = batch.num_rows() < FEW;
            if !few || rows + batch.num_rows() > BATCH_ROWS {
                put_together(&mut small, &mut batches);
                rows = 0;
            }
            match few {
                true => {
                    rows += batch.num_rows();
                    small.push(batch);
                }
                false => batches.push(batch),
            }
        }
        put_together(&mut small, &mut batches);
        if batches.is_empty() {
            batches.push(RecordBatch::new_empty(arrow_schema(schema)));
        }
        Self::of(batches)
    }

    /// Holds the rows of `batches`, of which there is one at least.
    pub fn of(batches: Vec<RecordBatch>) -> Result<Self> {
        let mut starts = Vec::with_capacity(batches.len() + 1);
        let mut rows = 0;
        starts.push(rows);
        for batch in &batches {
            rows += batch.num_rows();
            starts.push(rows);
        }
        // The highest number is left for a row that is not there.
        if rows >= u32::MAX as usize {
            return Err(Error::new(format!(
                "{rows} rows are too many for a sort, a `window` or the right table of a `join`, \
                 which can hold about 4.29 billion"
            )));
        }
        let columns = batches[0].num_columns();
        Ok(Held {
            batches,
            starts,
            whole: vec![None; columns],
        })
    }

    pub fn rows(&self) -> usize {
        self.starts[self.batches.len()]
    }

    pub fn batches(&self) -> &[RecordBatch] {
        &self.batches
    }

    /// What `expr` gives for each row, in one column.
    pub fn eval(&mut self, expr: &Expr) -> Result<ArrayRef> {
        let column = match expr.as_column() {
            Some(name) => Some(self.batches[0].schema_ref().index_of(name)?),
            None => None,
        };
        if let Some(whole) = column.and_then(|index| self.whole[index].as_ref()) {
            return Ok(whole.clone());
        }
        let parts = self.batches.par_iter().map(|batch| eval_array(expr, batch));
        let parts = in_order(parts.collect())?;
        if let [part] = &parts[..] {
            return Ok(part.clone());
        }
        let parts: Vec<&dyn Array> = parts.iter().map(|part| &**part).collect();
        let whole = concat(&parts).map_err(|err| match err {
            ArrowError::OffsetOverflowError(_) => Error::new(
                "the texts of a column take more than 2 GB together, which is too much to sort \
                 by them or to use them in a `window`",
            ),
            err => err.into(),
        })?;
        if let Some(index) = column {
            self.share(index, &whole)?;
        }
        Ok(whole)
    }

    /// Lets every batch have its part of `whole` as its column at `index`, so that the values
    /// are in memory once.
    fn share(&mut self, index: usize, whole: &ArrayRef) -> Result<()> {
        for (batch, start) in self.batches.iter_mut().zip(&self.starts) {
            let mut columns = batch.columns().to_vec();
            columns[index] = whole.slice(*start, batch.num_rows());
            *batch = RecordBatch::try_new(batch.schema(), columns)?;
        }
        self.whole[index] = Some(whole.clone());
        Ok(())
    }

    /// The batch that a row is in, and its place there.
    fn place(&self, row: usize) -> (usize, usize) {
        // Most batches are full, so that this is right as a rule.
        let guess = row / BATCH_ROWS;
        let batch = match self.starts.get(guess..guess + 2) {
            Some(&[start, end]) if start <= row && row < end => guess,
            _ => self.starts.partition_point(|start| *start <= row) - 1,
        };
        (batch, row - self.starts[batch])
    }

    /// The rows with the numbers `rows`, where null is no row.
    pub fn find(&self, rows: UInt32Array) -> Places {
        Places {
            rows,
            found: OnceCell::new(),
        }
    }

    /// The values that the column at `index` has in the rows at `places`, and null for no row.
    pub fn column(&self, index: usize, places: &Places) -> Result<ArrayRef> {
        let whole = match &self.batches[..] {
            [batch] => Some(batch.column(index)),
            _ => self.whole[index].as_ref(),
        };
        if let Some(whole) = whole {
            return Ok(take(whole, &places.rows, None)?);
        }
        let columns = self.batches.iter().map(|batch| batch.column(index));
        let mut columns: Vec<&dyn Array> = columns.map(|column| &**column).collect();
        let dtype = columns[0].data_type();
        let null = (places.rows.null_count() > 0).then(|| new_null_array(dtype, 1));
        columns.extend(null.as_deref());
        let places = places.found.get_or_init(|| {
            let nowhere = (self.batches.len(), 0);
            let rows = places.rows.iter();
            let rows = rows.map(|row| row.map_or(nowhere, |row| self.place(row as usize)));
            rows.collect()
        });
        // The library looks at truth values one by one in a slow way.
        if *dtype == ArrowType::Boolean {
            let columns: Vec<&BooleanArray> = columns.iter().map(|c| c.as_boolean()).collect();
            let values = places.iter().map(|&(batch, row)| {
                let column = columns[batch];
                column.is_valid(row).then(|| column.value(row))
            });
            return Ok(Arc::new(values.collect::<BooleanArray>()));
        }
        Ok(interleave(&columns, places)?)
    }

    /// The rows with the numbers `rows`, in that order.
    pub fn take(&self, rows: UInt32Array) -> Result<RecordBatch> {
        let count = rows.len();
        let places = self.find(rows);
        let schema = self.batches[0].schema();
        let columns = (0..schema.fields().len()).map(|index| self.column(index, &places));
        let columns = columns.collect::<Result<Vec<_>>>()?;
        let options = RecordBatchOptions::new().with_row_count(Some(count));
        Ok(RecordBatch::try_new_with_options(
            schema, columns, &options,
        )?)
    }

    /// The rows with the numbers in `order`, in that order. Each batch of them is made when it
    /// is asked for.
    pub fn in_order_of(self, order: UInt32Array) -> BatchIter {
        let starts = (0..order.len()).step_by(BATCH_ROWS);
        let rows = starts.map(move |start| {
            let count = BATCH_ROWS.min(order.len() - start);
            Ok(order.slice(start, count))
        });
        parallel(Box::new(rows), move |rows| self.take(rows))
    }
}

/// Moves the rows of `small` into `batches`, as one batch if they fit in one.
fn put_together(small: &mut Vec<RecordBatch>, batches: &mut Vec<RecordBatch>) {
    if small.len() > 1
        && let Ok(all) = concat_batches(&small[0].schema(), &*small)
    {
        small.clear();
        batches.push(all);
    }
    batches.append(small);
}

#[cfg(test)]
mod tests {
    use arrow::array::{Int64Array, StringArray};
    use arrow::datatypes::Int64Type;
    use biggo_plan::{ColType, DataType, Field};

    use super::*;

    /// Batches of so many rows each. Every seventh value of the columns after the first is null.
    fn batches(rows: &[usize]) -> Vec<RecordBatch> {
        let mut next = 0..;
        let batch = |&rows: &usize| {
            let numbers: Vec<i64> = next.by_ref().take(rows).collect();
            let some = |number: &i64| (number % 7 != 0).then_some(*number);
            let texts = numbers.iter().map(|n| some(n).map(|n| format!("text {n}")));
            let truths = numbers.iter().map(|n| some(n).map(|n| n % 2 == 0));
            let columns: Vec<(&str, ArrayRef)> = vec![
                ("n", Arc::new(Int64Array::from(numbers.clone()))),
                ("t", Arc::new(texts.collect::<StringArray>())),
                ("b", Arc::new(truths.collect::<BooleanArray>())),
            ];
            RecordBatch::try_from_iter_with_nullable(
                columns
                    .into_iter()
                    .map(|(name, column)| (name, column, true)),
            )
            .unwrap()
        };
        rows.iter().map(batch).collect()
    }

    fn schema() -> Schema {
        let field = |name: &str, dtype| {
            let nullable = true;
            Field::new(name, ColType { dtype, nullable })
        };
        Schema::new(vec![
            field("n", DataType::Int),
            field("t", DataType::Str),
            field("b", DataType::Bool),
        ])
    }

    fn held(rows: &[usize]) -> Held {
        let batches = batches(rows).into_iter().map(Ok);
        Held::new(Box::new(batches), &schema()).unwrap()
    }

    #[test]
    fn small_batches_are_put_together_and_large_ones_stay_as_they_are() {
        let sizes = |rows: &[usize]| {
            let held = held(rows);
            let sizes: Vec<usize> = held.batches().iter().map(RecordBatch::num_rows).collect();
            assert_eq!(held.rows(), rows.iter().sum::<usize>());
            sizes
        };
        assert_eq!(sizes(&[]), [0]);
        assert_eq!(sizes(&[0, 0]), [0]);
        assert_eq!(sizes(&[3]), [3]);
        assert_eq!(sizes(&[3, 4, 5, FEW, 6, 7]), [12, FEW, 13]);
        assert_eq!(
            sizes(&[BATCH_ROWS, BATCH_ROWS, 1]),
            [BATCH_ROWS, BATCH_ROWS, 1]
        );
        let most = FEW - 1;
        assert_eq!(sizes(&[most; 6]), [4 * most, 2 * most]);
    }

    /// Whatever batches the rows are in, the same ones are found.
    #[test]
    fn rows_are_found_in_every_batch() {
        let total = 3 * BATCH_ROWS + 500;
        let layouts: [&[usize]; 4] = [
            &[total],
            &[BATCH_ROWS, BATCH_ROWS, BATCH_ROWS, 500],
            &[
                FEW,
                FEW + 1,
                0,
                BATCH_ROWS,
                total - 2 * FEW - 1 - BATCH_ROWS,
            ],
            &[10_000, 20_000, 30_000, total - 60_000],
        ];
        // Every row at the edge of a batch in one of them, others all over, and no row.
        let edges = [
            0,
            FEW,
            10_000,
            30_000,
            60_000,
            BATCH_ROWS,
            3 * BATCH_ROWS,
            total,
        ];
        let near = edges
            .iter()
            .flat_map(|edge| [edge.saturating_sub(1), *edge]);
        let wanted: Vec<Option<u32>> = near
            .chain((0..total).step_by(97).map(|n| n * 31 % total))
            .filter(|row| *row < total)
            .map(|row| Some(row as u32))
            .chain([None, Some(5), None])
            .collect();
        let whole = &batches(&[total])[0];
        let rows = UInt32Array::from(wanted.clone());
        let some: UInt32Array = wanted.iter().flatten().copied().collect();
        // The columns that were wanted whole are looked up in another way.
        for (layout, whole_ones) in layouts.into_iter().flat_map(|l| [(l, 0), (l, 2)]) {
            let mut held = held(layout);
            for field in &schema().fields[..whole_ones] {
                held.eval(&Expr::column(field.name.clone(), field.ty))
                    .unwrap();
            }
            let places = held.find(rows.clone());
            for index in 0..3 {
                let expected = take(whole.column(index), &rows, None).unwrap();
                let found = held.column(index, &places).unwrap();
                assert_eq!(&expected, &found, "column {index} of {layout:?}");
            }
            let batches: Vec<RecordBatch> =
                held.in_order_of(some.clone()).map(Result::unwrap).collect();
            let found = concat_batches(&whole.schema(), &batches).unwrap();
            let numbers = found.column(0).as_primitive::<Int64Type>().values();
            assert!(
                numbers
                    .iter()
                    .map(|n| *n as u32)
                    .eq(some.values().iter().copied())
            );
        }
    }

    #[test]
    fn a_column_in_one_piece_is_in_memory_once() {
        let mut held = held(&[FEW, 2 * FEW, 3]);
        let column = ColType {
            dtype: DataType::Int,
            nullable: true,
        };
        let column = Expr::column("n", column);
        for _ in 0..2 {
            let numbers = held.eval(&column).unwrap();
            let numbers = numbers.as_primitive::<Int64Type>().values();
            assert!(numbers.iter().copied().eq(0..held.rows() as i64));
            for (batch, start) in held.batches.iter().zip(&held.starts) {
                let part = batch.column(0).as_primitive::<Int64Type>().values();
                assert_eq!(part.as_ptr(), numbers[*start..].as_ptr());
            }
        }
    }
}
