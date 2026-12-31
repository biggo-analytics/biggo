//! The operators that work a batch at a time: filter, project, limit, and sort.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{ArrayBuilder, ArrayRef, AsArray, RecordBatch, UInt32Array};
use arrow::compute::{
    SortColumn, SortOptions, concat_batches, filter_record_batch, lexsort_to_indices, take,
};
use arrow::datatypes::SchemaRef;
use arrow::row::{RowConverter, SortField};
use biggo_plan::{BinaryOp, Expr, ExprKind, Parts, Schema, SortKey};
use rayon::prelude::*;

use crate::convert::batch as make_batch;
use crate::expr::eval_array;
use crate::held::Held;
use crate::scan::BATCH_ROWS;
use crate::{BatchIter, Error, Result, in_order, json_get, stop};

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
    cut(batch, BATCH_ROWS)
}

/// The rows of `batch` in batches of no more than `most`, which share its memory.
fn cut(batch: RecordBatch, most: usize) -> BatchIter {
    let rows = batch.num_rows();
    let starts = (0..rows).step_by(most);
    Box::new(starts.map(move |start| Ok(batch.slice(start, most.min(rows - start)))))
}

/// For an operator that makes many rows of one: which rows of the result to make at a time.
/// `rows` says how many come of each thing in `input`.
pub fn ranges<T: Send + Sync + 'static>(
    input: Stream<T>,
    rows: impl Fn(&T) -> usize + Send + 'static,
) -> Stream<(Arc<T>, Range<usize>)> {
    Box::new(input.flat_map(move |thing| {
        let ranges: Stream<_> = match thing {
            Err(err) => Box::new(std::iter::once(Err(err))),
            Ok(thing) => {
                let (rows, thing) = (rows(&thing), Arc::new(thing));
                let starts = (0..rows).step_by(BATCH_ROWS);
                Box::new(starts.map(move |start| {
                    let end = rows.min(start + BATCH_ROWS);
                    Ok((thing.clone(), start..end))
                }))
            }
        };
        ranges
    }))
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

/// From this many rows on, a whole table is sorted on all cores.
const PARALLEL_SORT_ROWS: usize = 1 << 14;

/// The keys of this many rows are encoded at a time, each lot on a core of its own. It is a
/// power of two, so that finding the lot of a row is a shift.
const ENCODE_SHIFT: u32 = 16;

/// The permutation that sorts `rows` rows by `keys`, each with the direction it goes in and the
/// end its nulls go to. Rows that compare equal keep their order. With `fetch`, only that
/// many leading rows are returned.
pub fn sort_indices(
    rows: usize,
    keys: impl IntoIterator<Item = (ArrayRef, SortOptions)>,
    fetch: Option<usize>,
) -> Result<UInt32Array> {
    sort_indices_from(rows, keys, fetch, PARALLEL_SORT_ROWS)
}

/// `sort_indices`, sorting on all cores when there are at least `parallel_from` rows.
fn sort_indices_from(
    rows: usize,
    keys: impl IntoIterator<Item = (ArrayRef, SortOptions)>,
    fetch: Option<usize>,
    parallel_from: usize,
) -> Result<UInt32Array> {
    let keys: Vec<(ArrayRef, SortOptions)> = keys.into_iter().collect();
    // To sort everything, each row's keys are encoded as bytes that compare the way the keys
    // do. Comparing bytes is quick, and the row numbers can then be sorted on all cores.
    // Ties go by row number, which makes the order the same however the work was divided.
    if fetch.is_none() && rows >= parallel_from && !keys.is_empty() {
        let fields = keys.iter().map(|(values, options)| {
            SortField::new_with_options(values.data_type().clone(), *options)
        });
        let converter = RowConverter::new(fields.collect())?;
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
    columns.push(SortColumn {
        values: Arc::new(UInt32Array::from_iter_values(0..rows as u32)),
        options: None,
    });
    Ok(lexsort_to_indices(&columns, fetch)?)
}

/// The numbers of the rows that `held` has in the order of `keys`: of all, or of the first
/// `fetch`.
fn order_of(held: &mut Held, keys: &[SortKey], fetch: Option<usize>) -> Result<UInt32Array> {
    let mut columns = Vec::with_capacity(keys.len());
    for key in keys {
        let options = SortOptions {
            descending: key.descending,
            nulls_first: key.nulls_first,
        };
        columns.push((held.eval(&key.expr)?, options));
    }
    sort_indices(held.rows(), columns, fetch)
}

pub fn sort(
    input: BatchIter,
    keys: &[SortKey],
    fetch: Option<usize>,
    schema: &Schema,
) -> Result<BatchIter> {
    let budget = crate::spill::limit()?;
    if let Some(budget) = budget
        && !keys.is_empty()
        && fetch.is_none_or(|rows| rows > MOST_BEST)
    {
        return crate::spill::sort(input, keys, fetch, schema, budget);
    }
    sort_in_memory(input, keys, fetch, schema)
}

pub(crate) fn sort_in_memory(
    input: BatchIter,
    keys: &[SortKey],
    fetch: Option<usize>,
    schema: &Schema,
) -> Result<BatchIter> {
    let mut held = match fetch {
        Some(fetch) if fetch <= MOST_BEST => best(input, keys, fetch, schema)?,
        _ => Held::new(input, schema)?,
    };
    let order = order_of(&mut held, keys, fetch)?;
    Ok(held.in_order_of(order))
}

/// Of so many rows, or fewer, a batch gives only its own first ones to a sort that wants no
/// more. For more, most of a batch would be kept.
const MOST_BEST: usize = BATCH_ROWS / 8;

/// The rows of `input` that can be among the first `fetch` in the order of `keys`, and some
/// more, in the order in which they come. No more than a few batches of them are held.
fn best(input: BatchIter, keys: &[SortKey], fetch: usize, schema: &Schema) -> Result<Held> {
    /// The first `fetch` rows of a batch. That they keep their places among each other lets the
    /// sort that follows settle ties as it would among all rows.
    fn of_batch(batch: RecordBatch, keys: &[SortKey], fetch: usize) -> Result<RecordBatch> {
        let mut held = Held::of(vec![batch.clone()])?;
        let mut rows = order_of(&mut held, keys, Some(fetch))?.values().to_vec();
        if rows.len() == batch.num_rows() {
            return Ok(batch);
        }
        rows.sort_unstable();
        held.take(UInt32Array::from(rows))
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
    Held::new(Box::new(held.into_iter().map(Ok)), schema)
}

/// Turns `columns` into rows: every input row gives one row per column.
pub fn unpivot(input: BatchIter, columns: Vec<Arc<str>>, schema: Arc<Schema>) -> BatchIter {
    // So many rows at a time give no more than a batch of the usual size.
    let most = (BATCH_ROWS / columns.len().max(1)).max(1);
    let input: BatchIter = Box::new(input.flat_map(move |batch| match batch {
        Ok(batch) => cut(batch, most),
        Err(err) => Box::new(std::iter::once(Err(err))),
    }));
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
            let column = column_of(&batch, &field.name)?;
            arrays.push(take(&column, &repeated, None)?);
        }
        arrays.push(names);
        arrays.push(values);
        make_batch(&schema, arrays, rows * width)
    })
}

/// Takes the strings of `column` apart and gives one row per part. The spaces around a part are
/// removed, unless it is the item of a JSON list. A null stays a single row, and so does a list
/// with nothing in it.
pub fn explode(input: BatchIter, column: Arc<str>, parts: Parts) -> BatchIter {
    /// A batch, and the parts of its strings.
    struct Split {
        batch: RecordBatch,
        /// The row that each part is of.
        rows: UInt32Array,
        parts: ArrayRef,
        /// The column that they stand in for.
        position: usize,
        /// Of the batches that are made.
        schema: SchemaRef,
    }
    let split = parallel(input, move |batch: RecordBatch| {
        let position = batch.schema().index_of(&column)?;
        let strings = batch.column(position).as_string::<i32>();
        let mut rows = Vec::new();
        let mut found = arrow::array::StringBuilder::new();
        for (row, string) in strings.iter().enumerate() {
            let before = found.len();
            match (string, &parts) {
                (None, _) => {}
                (Some(string), Parts::Between(separator)) => {
                    for part in string.split(&**separator) {
                        found.append_value(part.trim());
                    }
                }
                (Some(string), Parts::Json) => {
                    let items = json_get::items(string);
                    let items = items.map_err(|what| {
                        Error::new(format!("`explode` of `{column}` as JSON: {what}"))
                    })?;
                    items.into_iter().for_each(|item| found.append_option(item));
                }
            }
            if found.len() == before {
                found.append_null();
            }
            rows.extend(std::iter::repeat_n(row as u32, found.len() - before));
        }
        let mut schema = batch.schema();
        if parts == Parts::Json {
            let mut fields = schema.fields().to_vec();
            fields[position] = Arc::new(schema.field(position).clone().with_nullable(true));
            schema = Arc::new(arrow::datatypes::Schema::new(fields));
        }
        Ok(Split {
            batch,
            rows: UInt32Array::from(rows),
            parts: Arc::new(found.finish()),
            position,
            schema,
        })
    });
    let ranges = ranges(split, |split| split.rows.len());
    parallel(ranges, |(split, range)| {
        let rows = split.rows.slice(range.start, range.len());
        let columns = split.batch.columns().iter().enumerate();
        let columns = columns.map(|(index, column)| match index == split.position {
            true => Ok(split.parts.slice(range.start, range.len())),
            false => Ok(take(column, &rows, None)?),
        });
        let columns = columns.collect::<Result<Vec<_>>>()?;
        Ok(RecordBatch::try_new(split.schema.clone(), columns)?)
    })
}

fn column_of(batch: &RecordBatch, name: &str) -> Result<ArrayRef> {
    let column = batch.column_by_name(name).cloned();
    column.ok_or_else(|| Error::new(format!("internal error: no column `{name}` in the batch")))
}

#[cfg(test)]
mod tests {
    use arrow::array::{Date32Array, Float64Array, Int64Array, StringArray};
    use biggo_plan::{ColType, DataType, Field};

    use super::*;

    /// A table of made-up values with many ties, nulls, and the awkward floats.
    fn sample(rows: usize) -> Vec<ArrayRef> {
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
        vec![
            Arc::new(Int64Array::from(ints)),
            Arc::new(Float64Array::from(reals)),
            Arc::new(StringArray::from(texts)),
            Arc::new(Date32Array::from(days)),
        ]
    }

    /// Sorting on all cores gives exactly the order of the plain sort, for every choice of
    /// keys and directions: the order must not depend on how a table is sorted.
    #[test]
    fn the_parallel_sort_agrees_with_the_plain_one() {
        let columns = sample(40_000);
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
            let rows = columns[0].len();
            let plain = sort_indices_from(rows, keys(), None, usize::MAX).unwrap();
            let parallel = sort_indices_from(rows, keys(), None, 0).unwrap();
            assert_eq!(plain, parallel, "keys {choice:?}");
        }
    }

    /// Few rows can make many: they come in batches of the usual size all the same.
    #[test]
    fn unpivot_and_explode_give_batches_of_the_usual_size() {
        let int = ColType::required(DataType::Int);
        let text = ColType::required(DataType::Str);
        let sizes = |batches: BatchIter| -> Vec<usize> {
            let rows = batches.map(|batch| batch.unwrap().num_rows());
            rows.collect()
        };

        let names: Vec<Arc<str>> = (0..100).map(|n| format!("c{n}").into()).collect();
        let columns = names.iter().zip(0..);
        let columns = columns.map(|(name, n)| {
            let values: ArrayRef = Arc::new(Int64Array::from(vec![n; BATCH_ROWS]));
            (&**name, values)
        });
        let wide = RecordBatch::try_from_iter(columns).unwrap();
        let schema = Schema::new(vec![Field::new("name", text), Field::new("value", int)]);
        let long = unpivot(Box::new(std::iter::once(Ok(wide))), names, Arc::new(schema));
        let long: Vec<RecordBatch> = long.map(Result::unwrap).collect();
        assert_eq!(
            long.iter().map(RecordBatch::num_rows).sum::<usize>(),
            100 * BATCH_ROWS
        );
        assert!(long.iter().all(|batch| batch.num_rows() <= BATCH_ROWS));
        let last = long.last().unwrap();
        let values = last.column(1).as_primitive::<arrow::datatypes::Int64Type>();
        assert_eq!(values.value(last.num_rows() - 1), 99);

        let numbers = Int64Array::from(vec![1, 2, 3]);
        let many = "x,".repeat(BATCH_ROWS) + "end";
        let texts = StringArray::from(vec![Some("a, b"), None, Some(many.as_str())]);
        let columns: Vec<(&str, ArrayRef)> = vec![("n", Arc::new(numbers)), ("t", Arc::new(texts))];
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let exploded = || {
            let input: BatchIter = Box::new(std::iter::once(Ok(batch.clone())));
            explode(input, "t".into(), Parts::Between(",".into()))
        };
        assert_eq!(sizes(exploded()), [BATCH_ROWS, 4]);
        let last = exploded().last().unwrap().unwrap();
        assert_eq!(last.column(1).as_string::<i32>().value(3), "end");
        assert_eq!(
            last.column(0)
                .as_primitive::<arrow::datatypes::Int64Type>()
                .value(3),
            3
        );
    }
}
