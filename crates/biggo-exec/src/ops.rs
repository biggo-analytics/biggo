//! The operators that work a batch at a time: filter, project, limit, and sort.

use std::collections::VecDeque;
use std::sync::Arc;

use arrow::array::{ArrayRef, AsArray, RecordBatch, UInt32Array};
use arrow::compute::{
    SortColumn, SortOptions, concat_batches, filter_record_batch, lexsort_to_indices,
    take_record_batch,
};
use arrow::row::{RowConverter, SortField};
use biggo_plan::{BinaryOp, Expr, ExprKind, Schema, SortKey};
use rayon::prelude::*;

use crate::convert::{arrow_schema, batch as make_batch};
use crate::expr::eval_array;
use crate::scan::BATCH_ROWS;
use crate::{BatchIter, Error, Result, in_order, stop};

/// What an operator hands on, one thing at a time.
pub type Stream<T> = Box<dyn Iterator<Item = Result<T>> + Send>;

/// Applies `f` to every batch of `input`, several batches at a time on different cores, and
/// yields the results in input order, without those that have no rows.
pub fn par_map(
    input: BatchIter,
    f: impl Fn(RecordBatch) -> Result<RecordBatch> + Send + Sync + 'static,
) -> BatchIter {
    let mapped = parallel(input, f);
    Box::new(mapped.filter(|batch| batch.as_ref().map_or(true, |batch| batch.num_rows() > 0)))
}

/// Applies `f` to everything in `input`, as many things at a time as there are cores, and yields
/// the results in input order.
pub fn parallel<I: Send + 'static, O: Send + 'static>(
    input: Stream<I>,
    f: impl Fn(I) -> Result<O> + Send + Sync + 'static,
) -> Stream<O> {
    Box::new(ParMap {
        input,
        f,
        ready: VecDeque::new(),
        error: None,
        done: false,
    })
}

struct ParMap<I, O, F> {
    input: Stream<I>,
    f: F,
    ready: VecDeque<O>,
    /// An error to report once the results before it have been yielded.
    error: Option<Error>,
    done: bool,
}

impl<I, O, F> Iterator for ParMap<I, O, F>
where
    I: Send,
    O: Send,
    F: Fn(I) -> Result<O> + Send + Sync,
{
    type Item = Result<O>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(result) = self.ready.pop_front() {
                return Some(Ok(result));
            }
            if let Some(err) = self.error.take() {
                self.done = true;
                return Some(Err(err));
            }
            if self.done {
                return None;
            }
            if let Err(err) = stop::check() {
                self.done = true;
                return Some(Err(err));
            }
            let mut pending = Vec::new();
            for _ in 0..rayon::current_num_threads() {
                match self.input.next() {
                    Some(Ok(item)) => pending.push(item),
                    Some(Err(err)) => {
                        self.error = Some(err);
                        break;
                    }
                    None => {
                        self.done = true;
                        break;
                    }
                }
            }
            // The items are worked on at once but handed on in order, and so is an error: it
            // comes after the results before it, and before any error further on.
            let mapped: Vec<Result<O>> = pending.into_par_iter().map(&self.f).collect();
            for result in mapped {
                match result {
                    Ok(result) => self.ready.push_back(result),
                    Err(err) => {
                        self.error = Some(err);
                        break;
                    }
                }
            }
        }
    }
}

/// The rows of `batch` in batches of no more than `BATCH_ROWS`, which share its memory. An
/// operator that has to see all of its input gives its result in this form, so that those after
/// it can work on several cores.
pub(crate) fn slices(batch: RecordBatch) -> BatchIter {
    let rows = batch.num_rows();
    let starts = (0..rows).step_by(BATCH_ROWS);
    Box::new(starts.map(move |start| Ok(batch.slice(start, BATCH_ROWS.min(rows - start)))))
}

pub fn filter(input: BatchIter, predicate: Expr) -> BatchIter {
    let steps = steps(predicate);
    par_map(input, move |mut batch| {
        for step in &steps {
            let keep = eval_array(step, &batch)?;
            // Rows for which a condition is null are dropped, like those where it is false.
            batch = filter_record_batch(&batch, keep.as_boolean())?;
        }
        Ok(batch)
    })
}

/// Cuts `a and b` in two where `b` can stop the program. A row that `a` drops, also because it
/// is null there, must not reach `b`: the two may have been a `where` each. A scan applies its
/// conditions in the same way.
fn steps(predicate: Expr) -> Vec<Expr> {
    match predicate.kind {
        ExprKind::Binary(BinaryOp::And, left, right) if right.can_fail() => {
            let mut all = steps(*left);
            all.extend(steps(*right));
            all
        }
        _ => vec![predicate],
    }
}

pub fn project(input: BatchIter, columns: Vec<(Arc<str>, Expr)>, schema: Arc<Schema>) -> BatchIter {
    par_map(input, move |batch| {
        let mut arrays = Vec::with_capacity(columns.len());
        for (_, expr) in &columns {
            arrays.push(eval_array(expr, &batch)?);
        }
        make_batch(&schema, arrays, batch.num_rows())
    })
}

pub fn limit(input: BatchIter, skip: usize, fetch: Option<usize>) -> BatchIter {
    let mut skip = skip;
    let mut fetch = fetch;
    let mut input = input;
    Box::new(std::iter::from_fn(move || {
        loop {
            if fetch == Some(0) {
                return None;
            }
            let batch = match input.next()? {
                Ok(batch) => batch,
                Err(err) => return Some(Err(err)),
            };
            let rows = batch.num_rows();
            if skip >= rows {
                skip -= rows;
                continue;
            }
            let length = (rows - skip).min(fetch.unwrap_or(usize::MAX));
            let batch = batch.slice(skip, length);
            skip = 0;
            if let Some(fetch) = &mut fetch {
                *fetch -= length;
            }
            return Some(Ok(batch));
        }
    }))
}

/// Gathers all of `input` into one batch.
pub fn concat(input: BatchIter, schema: &Schema) -> Result<RecordBatch> {
    let batches: Vec<RecordBatch> = input.collect::<Result<_>>()?;
    match batches.first() {
        Some(first) => Ok(concat_batches(&first.schema(), &batches)?),
        None => Ok(RecordBatch::new_empty(arrow_schema(schema))),
    }
}

/// From this many rows on, a whole table is sorted on all cores.
const PARALLEL_SORT_ROWS: usize = 1 << 14;

/// The keys of this many rows are encoded at a time, each lot on a core of its own. It is a
/// power of two, so that finding the lot of a row is a shift.
const ENCODE_SHIFT: u32 = 16;

/// The permutation that sorts `batch` by `keys`, each with the direction it goes in and the
/// end its nulls go to. Rows that compare equal keep their order. With `fetch`, only that
/// many leading rows are returned.
pub fn sort_indices(
    batch: &RecordBatch,
    keys: impl IntoIterator<Item = (ArrayRef, SortOptions)>,
    fetch: Option<usize>,
) -> Result<UInt32Array> {
    sort_indices_from(batch, keys, fetch, PARALLEL_SORT_ROWS)
}

/// `sort_indices`, sorting on all cores when there are at least `parallel_from` rows.
fn sort_indices_from(
    batch: &RecordBatch,
    keys: impl IntoIterator<Item = (ArrayRef, SortOptions)>,
    fetch: Option<usize>,
    parallel_from: usize,
) -> Result<UInt32Array> {
    let keys: Vec<(ArrayRef, SortOptions)> = keys.into_iter().collect();
    // To sort everything, each row's keys are encoded as bytes that compare the way the keys
    // do. Comparing bytes is quick, and the row numbers can then be sorted on all cores.
    // Ties go by row number, which makes the order the same however the work was divided.
    if fetch.is_none() && batch.num_rows() >= parallel_from && !keys.is_empty() {
        let fields = keys.iter().map(|(values, options)| {
            SortField::new_with_options(values.data_type().clone(), *options)
        });
        let converter = RowConverter::new(fields.collect())?;
        let rows = batch.num_rows();
        let lot = 1usize << ENCODE_SHIFT;
        // The first bytes of each key travel with its row number, so that most comparisons
        // are settled without looking the keys up. A key shorter than that is padded with
        // zeros, which never puts it after a key it comes before. The keys of a lot are only
        // held if one of them is longer: no key is the start of another, so that those with
        // the same first bytes are either equal or both longer.
        const FIRST: usize = 16;
        let mut order = vec![(0u64, 0u64, 0u32); rows];
        let encoded = order
            .par_chunks_mut(lot)
            .enumerate()
            .map(|(index, order)| {
                let columns: Vec<ArrayRef> = keys
                    .iter()
                    .map(|(values, _)| values.slice(index * lot, order.len()))
                    .collect();
                let keys = converter.convert_columns(&columns)?;
                let mut longest = 0;
                for (at, (key, place)) in keys.iter().zip(order).enumerate() {
                    let bytes: &[u8] = key.as_ref();
                    let mut first = [0u8; FIRST];
                    let length = bytes.len().min(FIRST);
                    first[..length].copy_from_slice(&bytes[..length]);
                    let first = u128::from_be_bytes(first);
                    *place = (
                        (first >> 64) as u64,
                        first as u64,
                        (index * lot + at) as u32,
                    );
                    longest = longest.max(bytes.len());
                }
                Ok((longest > FIRST).then_some(keys))
            })
            .collect::<Vec<Result<Option<arrow::row::Rows>>>>();
        let encoded = in_order(encoded)?;
        let key = |row: u32| {
            let row = row as usize;
            let keys = encoded[row >> ENCODE_SHIFT].as_ref();
            keys.map(|keys| keys.row(row & (lot - 1)))
        };
        order.par_sort_unstable_by(|a, b| {
            let by_first = (a.0, a.1).cmp(&(b.0, b.1));
            by_first
                .then_with(|| key(a.2).cmp(&key(b.2)))
                .then(a.2.cmp(&b.2))
        });
        let order: Vec<u32> = order.into_iter().map(|(_, _, row)| row).collect();
        return Ok(UInt32Array::from(order));
    }
    let mut columns: Vec<SortColumn> = keys
        .into_iter()
        .map(|(values, options)| SortColumn {
            values,
            options: Some(options),
        })
        .collect();
    // The row number as the last key makes the order of ties definite.
    let rows = batch.num_rows() as u32;
    columns.push(SortColumn {
        values: Arc::new(UInt32Array::from_iter_values(0..rows)),
        options: None,
    });
    Ok(lexsort_to_indices(&columns, fetch)?)
}

/// The numbers of the rows of `batch` in the order of `keys`: of all, or of the first `fetch`.
fn order_of(batch: &RecordBatch, keys: &[SortKey], fetch: Option<usize>) -> Result<UInt32Array> {
    let mut columns = Vec::with_capacity(keys.len());
    for key in keys {
        let options = SortOptions {
            descending: key.descending,
            nulls_first: key.nulls_first,
        };
        columns.push((eval_array(&key.expr, batch)?, options));
    }
    sort_indices(batch, columns, fetch)
}

pub fn sort(
    input: BatchIter,
    keys: &[SortKey],
    fetch: Option<usize>,
    schema: &Schema,
) -> Result<BatchIter> {
    let batch = match fetch {
        Some(fetch) if fetch <= MOST_BEST => best(input, keys, fetch, schema)?,
        _ => concat(input, schema)?,
    };
    let order = order_of(&batch, keys, fetch)?;
    Ok(slices(take_record_batch(&batch, &order)?))
}

/// Of so many rows, or fewer, a batch gives only its own first ones to a sort that wants no
/// more. For more, most of a batch would be kept.
const MOST_BEST: usize = BATCH_ROWS / 8;

/// The rows of `input` that can be among the first `fetch` in the order of `keys`, and some
/// more, in the order in which they come. No more than a few batches of them are held.
fn best(input: BatchIter, keys: &[SortKey], fetch: usize, schema: &Schema) -> Result<RecordBatch> {
    /// The first `fetch` rows of a batch. That they keep their places among each other lets the
    /// sort that follows settle ties as it would among all rows.
    fn of_batch(batch: RecordBatch, keys: &[SortKey], fetch: usize) -> Result<RecordBatch> {
        let mut rows = order_of(&batch, keys, Some(fetch))?.values().to_vec();
        if rows.len() == batch.num_rows() {
            return Ok(batch);
        }
        rows.sort_unstable();
        Ok(take_record_batch(&batch, &UInt32Array::from(rows))?)
    }
    let of_each = {
        let keys = keys.to_vec();
        par_map(input, move |batch| of_batch(batch, &keys, fetch))
    };
    let (mut held, mut rows) = (Vec::new(), 0);
    for batch in of_each {
        let batch = batch?;
        rows += batch.num_rows();
        held.push(batch);
        if rows >= 2 * BATCH_ROWS {
            let all = concat_batches(&held[0].schema(), &held)?;
            let best = of_batch(all, keys, fetch)?;
            rows = best.num_rows();
            held = vec![best];
        }
    }
    concat(Box::new(held.into_iter().map(Ok)), schema)
}

/// Turns `columns` into rows: every input row gives one row per column.
pub fn unpivot(input: BatchIter, columns: Vec<Arc<str>>, schema: Arc<Schema>) -> BatchIter {
    par_map(input, move |batch| {
        let (rows, width) = (batch.num_rows(), columns.len());
        // Input row `r` becomes output rows `r * width` to `r * width + width - 1`.
        let repeated = UInt32Array::from_iter_values(
            (0..rows as u32).flat_map(|row| std::iter::repeat_n(row, width)),
        );
        let mut values = Vec::with_capacity(width);
        for column in &columns {
            values.push(column_of(&batch, column)?);
        }
        let values: Vec<&dyn arrow::array::Array> = values.iter().map(|v| v.as_ref()).collect();
        let cells: Vec<(usize, usize)> = (0..rows)
            .flat_map(|row| (0..width).map(move |column| (column, row)))
            .collect();
        let names = (0..rows).flat_map(|_| columns.iter().map(|name| Some(&**name)));
        let names: ArrayRef = Arc::new(names.collect::<arrow::array::StringArray>());
        let values = arrow::compute::interleave(&values, &cells)?;

        // The schema lists the columns that are kept, then the name and the value.
        let kept = schema.fields.len() - 2;
        let mut arrays = Vec::with_capacity(schema.fields.len());
        for field in &schema.fields[..kept] {
            arrays.push(arrow::compute::take(
                &column_of(&batch, &field.name)?,
                &repeated,
                None,
            )?);
        }
        arrays.push(names);
        arrays.push(values);
        make_batch(&schema, arrays, rows * width)
    })
}

/// Splits the strings of `column` at `separator` and gives one row per piece, with the
/// spaces around a piece removed. A null stays a single row.
pub fn explode(input: BatchIter, column: Arc<str>, separator: Arc<str>) -> BatchIter {
    par_map(input, move |batch| {
        let position = batch.schema().index_of(&column)?;
        let strings = batch.column(position).as_string::<i32>();
        let mut rows = Vec::new();
        let mut pieces = arrow::array::StringBuilder::new();
        for (row, string) in strings.iter().enumerate() {
            match string {
                Some(string) => {
                    for piece in string.split(&*separator) {
                        rows.push(row as u32);
                        pieces.append_value(piece.trim());
                    }
                }
                None => {
                    rows.push(row as u32);
                    pieces.append_null();
                }
            }
        }
        let rows = UInt32Array::from(rows);
        let mut columns = take_record_batch(&batch, &rows)?.columns().to_vec();
        columns[position] = Arc::new(pieces.finish());
        Ok(RecordBatch::try_new(batch.schema(), columns)?)
    })
}

fn column_of(batch: &RecordBatch, name: &str) -> Result<ArrayRef> {
    let column = batch.column_by_name(name).cloned();
    column.ok_or_else(|| Error::new(format!("internal error: no column `{name}` in the batch")))
}

#[cfg(test)]
mod tests {
    use arrow::array::{Date32Array, Float64Array, Int64Array, StringArray};

    use super::*;

    /// A table of made-up values with many ties, nulls, and the awkward floats.
    fn sample(rows: usize) -> (RecordBatch, Vec<ArrayRef>) {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let floats = [
            0.0,
            -0.0,
            1.5,
            -2.25,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        let words = [
            "",
            "a",
            "ab",
            "b",
            "ก",
            "ข้าว",
            "a longer string than sixteen bytes",
        ];
        let mut ints = Vec::with_capacity(rows);
        let mut reals = Vec::with_capacity(rows);
        let mut texts = Vec::with_capacity(rows);
        let mut days = Vec::with_capacity(rows);
        for _ in 0..rows {
            let pick = next();
            ints.push((pick % 11 != 0).then_some((pick % 7) as i64 - 3));
            reals.push((pick % 13 != 0).then_some(floats[(pick >> 8) as usize % floats.len()]));
            texts.push((pick % 17 != 0).then_some(words[(pick >> 16) as usize % words.len()]));
            days.push((pick % 19 != 0).then_some((pick >> 24) as i32 % 5));
        }
        let columns: Vec<ArrayRef> = vec![
            Arc::new(Int64Array::from(ints)),
            Arc::new(Float64Array::from(reals)),
            Arc::new(StringArray::from(texts)),
            Arc::new(Date32Array::from(days)),
        ];
        let named = ["i", "f", "s", "d"]
            .into_iter()
            .zip(columns.iter().cloned());
        let batch = RecordBatch::try_from_iter(named).unwrap();
        (batch, columns)
    }

    /// Sorting on all cores gives exactly the order of the plain sort, for every choice of
    /// keys and directions: the order must not depend on how a table is sorted.
    #[test]
    fn the_parallel_sort_agrees_with_the_plain_one() {
        let (batch, columns) = sample(40_000);
        let choices: [&[(usize, bool)]; 7] = [
            &[(0, false)],
            &[(1, true)],
            &[(2, false)],
            &[(3, true), (0, false)],
            &[(2, true), (1, false), (0, true)],
            &[(0, false), (3, false), (2, false), (1, false)],
            &[(1, false), (2, true)],
        ];
        for choice in choices {
            let keys = || {
                choice.iter().map(|&(column, descending)| {
                    // Nulls go first under every other choice of keys.
                    let options = SortOptions {
                        descending,
                        nulls_first: choice.len() % 2 == 0,
                    };
                    (columns[column].clone(), options)
                })
            };
            let plain = sort_indices_from(&batch, keys(), None, usize::MAX).unwrap();
            let parallel = sort_indices_from(&batch, keys(), None, 0).unwrap();
            assert_eq!(plain, parallel, "keys {choice:?}");
        }
    }
}
