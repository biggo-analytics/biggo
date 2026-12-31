//! Hash join. The right input is held in memory, where the rows of a key are found at once. The
//! batches of the left input look up their partners there, several batches at a time. Where only
//! the nearest of the right rows with a key is wanted, they are held in order, to search in.

use std::hash::BuildHasher;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, RecordBatch, UInt32Array, new_null_array,
};
use arrow::buffer::{NullBuffer, ScalarBuffer};
use arrow::compute::{cast, filter_record_batch, take};
use arrow::datatypes::{DataType as ArrowType, Decimal128Type, Float64Type, Int64Type};
use biggo_plan::{BinaryOp, Expr, Join, JoinColumn, JoinKind, Plan};
use hashbrown::{DefaultHashBuilder, HashTable};
use rayon::prelude::*;

use crate::convert::{arrow_type, batch as make_batch};
use crate::expr::{eval_array, shown_row};
use crate::held::{Held, Places};
use crate::keys::{Format, Groups, Keys, NONE};
use crate::ops::{Stream, par_map, parallel, ranges, slices};
use crate::scan::BATCH_ROWS;
use crate::{BatchIter, Error, Result, in_order, stop};

/// A left input with no more rows than this is read before the right one. Of the right rows,
/// only those that have a partner are held then, which can be few of many.
const SMALL: usize = 4 * BATCH_ROWS;

/// The keys that the left rows, or the right ones, have in the columns of `join`.
fn keys_of(format: &Format, join: &Join, left: bool, batch: &RecordBatch) -> Result<Keys> {
    let on = join.on.iter();
    let exprs = on.map(|(of_left, of_right)| if left { of_left } else { of_right });
    let columns = exprs.map(|expr: &Expr| eval_array(expr, batch));
    format.keys(&columns.collect::<Result<Vec<_>>>()?)
}

/// The keys in each of `batches`, those of several at a time.
fn keys_of_each(
    batches: Vec<RecordBatch>,
    format: &Arc<Format>,
    join: &Arc<Join>,
    left: bool,
) -> Stream<Keys> {
    let (format, join) = (format.clone(), join.clone());
    let batches = Box::new(batches.into_iter().map(Ok));
    parallel(batches, move |batch| keys_of(&format, &join, left, &batch))
}

/// One table for small inputs, or one per hash partition for a large numeric join.
enum Index {
    Single(Groups),
    Partitioned(Words),
}

impl Index {
    fn find(&self, keys: &Keys) -> Vec<u32> {
        match self {
            Self::Single(groups) => groups.find(keys),
            Self::Partitioned(index) => {
                let (words, valid) = keys.words();
                (0..words.len())
                    .map(|row| {
                        if valid.is_some_and(|valid| valid.is_null(row)) {
                            NONE
                        } else {
                            index.find(words[row])
                        }
                    })
                    .collect()
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Single(groups) => groups.is_empty(),
            Self::Partitioned(index) => index.parts.iter().all(HashTable::is_empty),
        }
    }
}

/// The number of a key is the first right row with that key. Each partition can find
/// those numbers on its own, without locking or renumbering after the build.
struct Words {
    words: ScalarBuffer<u64>,
    hasher: DefaultHashBuilder,
    parts: Vec<HashTable<u32>>,
}

impl Words {
    fn build(keys: &Keys) -> Result<(Self, Option<ByKey>)> {
        let (words, valid) = keys.words();
        let hasher = DefaultHashBuilder::default();
        let partitions = rayon::current_num_threads().next_power_of_two().min(64);
        // Leave the low bits for the buckets within a partition.
        let split = |(chunk, values): (usize, &[u64])| {
            stop::check()?;
            let mut parts = vec![Vec::new(); partitions];
            for (i, &word) in values.iter().enumerate() {
                let row = chunk * BATCH_ROWS + i;
                if valid.is_none_or(|valid| valid.is_valid(row)) {
                    let part = partition(hasher.hash_one(word), partitions);
                    parts[part].push(row as u32);
                }
            }
            Ok(parts)
        };
        let chunks = in_order(
            words
                .par_chunks(BATCH_ROWS)
                .enumerate()
                .map(split)
                .collect(),
        )?;
        let hash = |row: &u32| hasher.hash_one(words[*row as usize]);
        let build = |part: usize| {
            let count: usize = chunks.iter().map(|chunk| chunk[part].len()).sum();
            let mut table = HashTable::new();
            for (i, chunk) in chunks.iter().enumerate() {
                stop::check()?;
                for &row in &chunk[part] {
                    let same = |other: &u32| words[*other as usize] == words[row as usize];
                    if table.find(hash(&row), same).is_none() {
                        table.insert_unique(hash(&row), row, hash);
                    }
                }
                // Avoid reserving one entry per row when a few keys occur very often.
                if i == 0 && table.len() > chunk[part].len() / 2 {
                    table.reserve(count - table.len(), hash);
                }
            }
            Ok(table)
        };
        let parts = in_order((0..partitions).into_par_iter().map(build).collect())?;
        drop(chunks);
        let distinct: usize = parts.iter().map(HashTable::len).sum();
        let index = Self {
            words: words.clone(),
            hasher,
            parts,
        };
        let non_null = words.len() - valid.map_or(0, NullBuffer::null_count);
        let by_key = if distinct == non_null {
            None
        } else {
            // Revisit rows in input order to preserve the order of equal partners. Only
            // first row numbers are used, so the other slots in `starts` stay empty.
            let mut numbers = vec![NONE; words.len()];
            let fill = |(chunk, numbers): (usize, &mut [u32])| {
                stop::check()?;
                for (i, number) in numbers.iter_mut().enumerate() {
                    let row = chunk * BATCH_ROWS + i;
                    if valid.is_none_or(|valid| valid.is_valid(row)) {
                        *number = index.find(words[row]);
                    }
                }
                Ok(())
            };
            in_order(
                numbers
                    .par_chunks_mut(BATCH_ROWS)
                    .enumerate()
                    .map(fill)
                    .collect(),
            )?;
            Some(ByKey::new(&numbers, words.len()))
        };
        Ok((index, by_key))
    }

    fn find(&self, word: u64) -> u32 {
        let hash = self.hasher.hash_one(word);
        let part = &self.parts[partition(hash, self.parts.len())];
        let same = |row: &u32| self.words[*row as usize] == word;
        part.find(hash, same).copied().unwrap_or(NONE)
    }
}

fn partition(hash: u64, count: usize) -> usize {
    (hash >> 32) as usize & (count - 1)
}

/// The right side of a join, by key.
struct Table {
    held: Held,
    keys: Index,
    /// Not there when every row has a key of its own, whose number is then that of the row.
    by_key: Option<ByKey>,
    /// For a join with the nearest row, in place of `by_key`.
    nearest: Option<Nearest>,
    /// Which right rows have found a partner; a full join reports the rest at the end.
    matched: Vec<AtomicBool>,
}

/// The rows of each key, in the order in which they stand in the input: those of the key with
/// the number `n` are `rows[starts[n]..starts[n + 1]]`.
struct ByKey {
    rows: Vec<u32>,
    starts: Vec<u32>,
}

impl ByKey {
    /// `numbers` has the number of the key of each row, out of `keys` different ones.
    fn new(numbers: &[u32], keys: usize) -> Self {
        let mut starts = vec![0u32; keys + 1];
        let with_key = || numbers.iter().filter(|number| **number != NONE);
        for &number in with_key() {
            starts[number as usize + 1] += 1;
        }
        for number in 0..keys {
            starts[number + 1] += starts[number];
        }
        let mut next = starts.clone();
        let mut rows = vec![0; starts[keys] as usize];
        for (row, &number) in numbers.iter().enumerate() {
            if number != NONE {
                let place = &mut next[number as usize];
                rows[*place as usize] = row as u32;
                *place += 1;
            }
        }
        ByKey { rows, starts }
    }

    fn places(&self, key: u32) -> Range<usize> {
        let key = key as usize;
        self.starts[key] as usize..self.starts[key + 1] as usize
    }

    /// Puts the rows of each key in the order of `values`, which has a value for each row, and
    /// gives the values in that order. Rows with the same value stay as they are.
    fn sort_by<T: Ord + Copy + Send + Sync>(&mut self, values: &[T]) -> Vec<T> {
        let mut rest = &mut self.rows[..];
        let mut of_keys = Vec::new();
        for places in self.starts.windows(2) {
            let (of_key, others) = rest.split_at_mut((places[1] - places[0]) as usize);
            rest = others;
            // As a rule the rows are in order already.
            if !of_key.is_sorted_by_key(|row| values[*row as usize]) {
                of_keys.push(of_key);
            }
        }
        let in_order = |row: &u32| (values[*row as usize], *row);
        of_keys
            .into_par_iter()
            .for_each(|rows| rows.par_sort_unstable_by_key(in_order));
        self.rows.iter().map(|row| values[*row as usize]).collect()
    }
}

/// The values of a column, as numbers that have the same order.
enum Ordered {
    Short(ScalarBuffer<i64>),
    /// Those of decimals.
    Long(ScalarBuffer<i128>),
}

impl Ordered {
    /// The values, and which rows have one. One that is not a number is before and after
    /// nothing, and counts as none.
    fn new(values: &ArrayRef) -> Result<(Ordered, Option<NullBuffer>)> {
        let nulls = values.nulls().cloned();
        Ok(match values.data_type() {
            ArrowType::Decimal128(..) => {
                let values = values.as_primitive::<Decimal128Type>();
                (Ordered::Long(values.values().clone()), nulls)
            }
            ArrowType::Float64 => {
                let floats = values.as_primitive::<Float64Type>().values();
                let numbers = NullBuffer::from_iter(floats.iter().map(|value| !value.is_nan()));
                // The bits of a float are in the order of the floats, but for those of the
                // negative ones, which are the other way round.
                let ordered = floats.iter().map(|value| {
                    let bits = value.to_bits().cast_signed();
                    if bits < 0 { bits ^ i64::MAX } else { bits }
                });
                (
                    Ordered::Short(ordered.collect()),
                    NullBuffer::union(nulls.as_ref(), Some(&numbers)),
                )
            }
            _ => {
                let values = cast(values, &ArrowType::Int64)?;
                let values = values.as_primitive::<Int64Type>();
                (Ordered::Short(values.values().clone()), nulls)
            }
        })
    }
}

/// The right rows of each key in the order of the values that they are compared by, and of
/// those with the same value in the order in which they stand in the input.
struct Nearest {
    op: BinaryOp,
    by_key: ByKey,
    /// The values, in the order of `by_key.rows`.
    values: Ordered,
}

impl Nearest {
    /// `numbers` has the number of the key of each row, out of `keys` different ones, and
    /// `values` what the rows are compared by.
    fn new(op: BinaryOp, values: &ArrayRef, mut numbers: Vec<u32>, keys: usize) -> Result<Nearest> {
        let (values, valid) = Ordered::new(values)?;
        if let Some(valid) = valid {
            for (number, valid) in numbers.iter_mut().zip(&valid) {
                if !valid {
                    *number = NONE;
                }
            }
        }
        let mut by_key = ByKey::new(&numbers, keys);
        let values = match values {
            Ordered::Short(values) => Ordered::Short(by_key.sort_by(&values).into()),
            Ordered::Long(values) => Ordered::Long(by_key.sort_by(&values).into()),
        };
        Ok(Nearest { op, by_key, values })
    }

    /// The nearest right row for each left row, or `NONE`. `keys` has the numbers of the keys
    /// of the left rows, and `values` what they are compared by.
    fn partners(&self, keys: &[u32], values: &ArrayRef) -> Result<Vec<u32>> {
        let (values, valid) = Ordered::new(values)?;
        match (&self.values, &values) {
            (Ordered::Short(sorted), Ordered::Short(values)) => {
                Ok(self.search(sorted, keys, values, valid.as_ref()))
            }
            (Ordered::Long(sorted), Ordered::Long(values)) => {
                Ok(self.search(sorted, keys, values, valid.as_ref()))
            }
            _ => Err(Error::new(
                "internal error: a join compares values of two types",
            )),
        }
    }

    fn search<T: Ord>(
        &self,
        sorted: &[T],
        keys: &[u32],
        values: &[T],
        valid: Option<&NullBuffer>,
    ) -> Vec<u32> {
        let nearest = |(row, (&key, value)): (usize, (&u32, &T))| {
            if key == NONE || valid.is_some_and(|valid| valid.is_null(row)) {
                return NONE;
            }
            let places = self.by_key.places(key);
            let sorted = &sorted[places.clone()];
            // Those before `up_to` are smaller, and with `equal` as small as the value.
            let up_to = |equal: bool| {
                sorted.partition_point(|other| other < value || (equal && other == value))
            };
            let place = match self.op {
                BinaryOp::Ge => up_to(true).checked_sub(1),
                BinaryOp::Gt => up_to(false).checked_sub(1),
                BinaryOp::Le => Some(up_to(false)).filter(|place| *place < sorted.len()),
                _ => Some(up_to(true)).filter(|place| *place < sorted.len()),
            };
            place.map_or(NONE, |place| self.by_key.rows[places.start + place])
        };
        keys.iter().zip(values).enumerate().map(nearest).collect()
    }
}

impl Table {
    fn build(mut held: Held, format: &Arc<Format>, join: &Arc<Join>) -> Result<Table> {
        let rows = held.rows();
        let flags = if join.kind == JoinKind::Full { rows } else { 0 };
        let matched = || (0..flags).map(|_| AtomicBool::new(false)).collect();
        if rows > SMALL
            && rayon::current_num_threads() > 1
            && matches!(**format, Format::Word(_))
            && join.asof.is_none()
        {
            stop::check()?;
            let keys = format.keys(&[held.eval(&join.on[0].1)?])?;
            let (index, by_key) = Words::build(&keys)?;
            return Ok(Table {
                held,
                keys: Index::Partitioned(index),
                by_key,
                nearest: None,
                matched: matched(),
            });
        }
        let mut keys = Groups::new(format);
        let mut numbers = Vec::with_capacity(rows);
        for of_batch in keys_of_each(held.batches().to_vec(), format, join, false) {
            let of_batch = of_batch?;
            let first = numbers.is_empty();
            numbers.extend(keys.number_whole(&of_batch));
            // Whether most keys differ shows in the first of them. If so, there is room for all
            // from here on: to make more later is to put every key into its place again.
            if first && keys.len() > numbers.len() / 2 {
                keys.reserve(rows - numbers.len());
            }
        }
        let (mut by_key, mut nearest) = (None, None);
        if let Some(asof) = &join.asof {
            let values = held.eval(&asof.right)?;
            nearest = Some(Nearest::new(asof.op, &values, numbers, keys.len())?);
        } else if keys.len() < rows {
            by_key = Some(ByKey::new(&numbers, keys.len()));
        }
        Ok(Table {
            held,
            keys: Index::Single(keys),
            by_key,
            nearest,
            matched: matched(),
        })
    }

    /// The values that a column of the right rows has in some of them.
    fn column(&self, name: &str, rows: &Places) -> Result<ArrayRef> {
        let schema = self.held.batches()[0].schema();
        self.held.column(schema.index_of(name)?, rows)
    }

    /// How many rows have the key with the number `key`.
    fn partners(&self, key: u32) -> usize {
        self.by_key
            .as_ref()
            .map_or(1, |rows| rows.places(key).len())
    }
}

/// A batch of the left input whose keys have been looked up.
struct Found {
    batch: RecordBatch,
    /// The number of the key of each row in the table, or `NONE`. In a join with the nearest
    /// row it is the number of that row.
    keys: Vec<u32>,
    /// How many rows of the result the rows of the batch give.
    rows: usize,
    /// How many those up to each row give, in case they are too many for one batch.
    up_to: Vec<usize>,
}

impl Found {
    fn new(table: &Table, format: &Format, join: &Join, batch: RecordBatch) -> Result<Found> {
        let mut keys = table.keys.find(&keys_of(format, join, true, &batch)?);
        if let (Some(nearest), Some(asof)) = (&table.nearest, &join.asof) {
            keys = nearest.partners(&keys, &eval_array(&asof.left, &batch)?)?;
        }
        let alone = usize::from(keeps_unmatched(join));
        let count = |key: &u32| match *key {
            NONE => alone,
            key => table.partners(key),
        };
        if join.once.is_some()
            && let Some(row) = keys.iter().position(|key| count(key) != 1)
        {
            return Err(not_once(join, &batch, row, count(&keys[row])));
        }
        let rows = keys.iter().map(count).sum();
        let up_to = match rows > BATCH_ROWS {
            false => Vec::new(),
            true => {
                let running = keys.iter().scan(0, |rows, key| {
                    *rows += count(key);
                    Some(*rows)
                });
                running.collect()
            }
        };
        Ok(Found {
            batch,
            keys,
            rows,
            up_to,
        })
    }

    /// The left row that gives the row `at` of the result, and which of its partners it is.
    fn row_at(&self, at: usize) -> (usize, usize) {
        let row = self.up_to.partition_point(|up_to| *up_to <= at);
        let before = if row == 0 { 0 } else { self.up_to[row - 1] };
        (row, at - before)
    }
}

/// The error of a row that gives `rows` rows of the result, where the program asks for one.
#[cold]
fn not_once(join: &Join, batch: &RecordBatch, row: usize, rows: usize) -> Error {
    let message = match rows {
        0 => "a row of the left table has no partner in the right one, and gives no row; \
              `how = \"left\"` keeps it, with nulls"
            .to_string(),
        rows => format!(
            "a row of the left table has {rows} partners in the right one, and gives as many rows; \
             `assert_unique` finds the keys that a table has more than once"
        ),
    };
    let mut err = Error::new(message).at(join.once.unwrap_or_default());
    let mut names: Vec<Arc<str>> = Vec::new();
    let compared = join.on.iter().map(|(left, _)| left);
    for expr in compared.chain(join.asof.as_ref().map(|asof| &asof.left)) {
        names.extend(expr.as_column().cloned());
    }
    if !names.is_empty() {
        err.notes.extend(shown_row(&names, &batch.slice(row, 1)));
    }
    err
}

/// Whether a left row without a partner is in the result, with nulls for the right columns.
fn keeps_unmatched(join: &Join) -> bool {
    matches!(join.kind, JoinKind::Left | JoinKind::Full)
}

/// The rows of the result in `wanted`, out of those that `found` gives.
fn pair(table: &Table, join: &Join, found: &Found, wanted: Range<usize>) -> Result<RecordBatch> {
    let count = wanted.len();
    let mut left_rows: Vec<u32> = Vec::with_capacity(count);
    let mut right_rows: Vec<u32> = Vec::with_capacity(count);
    let (mut row, mut first) = match wanted.start {
        0 => (0, 0),
        start => found.row_at(start),
    };
    while left_rows.len() < count {
        let left = row as u32;
        match (found.keys[row], &table.by_key) {
            (NONE, _) if keeps_unmatched(join) => {
                left_rows.push(left);
                right_rows.push(NONE);
            }
            (NONE, _) => {}
            (key, None) => {
                left_rows.push(left);
                right_rows.push(key);
            }
            (key, Some(by_key)) => {
                let partners = &by_key.rows[by_key.places(key)][first..];
                let partners = &partners[..partners.len().min(count - left_rows.len())];
                left_rows.extend(std::iter::repeat_n(left, partners.len()));
                right_rows.extend_from_slice(partners);
            }
        }
        (row, first) = (row + 1, 0);
    }
    if join.kind == JoinKind::Full {
        for &row in right_rows.iter().filter(|row| **row != NONE) {
            table.matched[row as usize].store(true, Ordering::Relaxed);
        }
    }
    // Often every left row has one partner, and the columns stay as they are.
    let batch = &found.batch;
    let once_each = count == batch.num_rows() && left_rows.iter().copied().eq(0..count as u32);
    let left_rows = UInt32Array::from(left_rows);
    let alone = right_rows.contains(&NONE).then(|| {
        let valid = right_rows.iter().map(|row| *row != NONE);
        NullBuffer::from(valid.collect::<Vec<_>>())
    });
    let right_rows = table.held.find(UInt32Array::new(right_rows.into(), alone));
    assemble(
        join,
        |name| match once_each {
            true => column(batch, name),
            false => Ok(take(&column(batch, name)?, &left_rows, None)?),
        },
        |name| table.column(name, &right_rows),
        false,
        count,
    )
}

/// Assembles output columns from left and right rows that are already lined up. A side that
/// has no row for a position holds nulls there.
fn assemble(
    join: &Join,
    left: impl Fn(&str) -> Result<ArrayRef>,
    right: impl Fn(&str) -> Result<ArrayRef>,
    key_from_right: bool,
    rows: usize,
) -> Result<RecordBatch> {
    let mut columns = Vec::with_capacity(join.columns.len());
    for (_, source) in &join.columns {
        columns.push(match source {
            JoinColumn::Left(name) => left(name)?,
            JoinColumn::Right(name) => right(name)?,
            JoinColumn::Key(left_name, right_name) => match key_from_right {
                false => left(left_name)?,
                true => right(right_name)?,
            },
        });
    }
    make_batch(&join.schema, columns, rows)
}

fn column(batch: &RecordBatch, name: &str) -> Result<ArrayRef> {
    let column = batch.column_by_name(name).cloned();
    column.ok_or_else(|| Error::new(format!("internal error: no column `{name}` to join")))
}

/// The right rows of a full join in `rows`, which matched no left row, with nulls for the left
/// columns.
fn unmatched(table: &Table, join: &Join, rows: Vec<u32>) -> Result<RecordBatch> {
    let count = rows.len();
    let rows = table.held.find(UInt32Array::from(rows));
    let left_schema = join.left.schema();
    let null_left = |name: &str| {
        let field = left_schema.field(name);
        let field =
            field.ok_or_else(|| Error::new(format!("internal error: no column `{name}`")))?;
        Ok(new_null_array(&arrow_type(field.ty.dtype), count))
    };
    assemble(
        join,
        null_left,
        |name| table.column(name, &rows),
        true,
        count,
    )
}

/// The rows of a left batch that a semi join or an anti join keeps, which `keep` says.
fn kept(join: &Join, batch: &RecordBatch, keep: Vec<bool>) -> Result<RecordBatch> {
    let kept = filter_record_batch(batch, &BooleanArray::from(keep))?;
    let no_right = |_: &str| {
        Err(Error::new(
            "internal error: a semi join has no right columns",
        ))
    };
    let rows = kept.num_rows();
    assemble(join, |name| column(&kept, name), no_right, false, rows)
}

/// The batches of an input that has no more than `most` rows, or all the input again. An error
/// counts as more: it comes when the rows before it have been used.
fn few(mut input: BatchIter, most: usize) -> std::result::Result<Vec<RecordBatch>, BatchIter> {
    let mut batches = Vec::new();
    let mut rows = 0;
    let more = loop {
        match input.next() {
            None => return Ok(batches),
            Some(Ok(batch)) if rows + batch.num_rows() <= most => {
                rows += batch.num_rows();
                batches.push(batch);
            }
            Some(more) => break more,
        }
    };
    let batches = batches.into_iter().map(Ok);
    Err(Box::new(batches.chain(std::iter::once(more)).chain(input)))
}

/// An upper bound from the plan alone. Do not open a source or evaluate a predicate to
/// choose a join strategy. The bound affects how much to buffer, never which rows match.
fn row_bound(plan: &Plan) -> Option<usize> {
    match plan {
        Plan::Memory(memory) => Some(memory.rows),
        Plan::Scan(scan) => scan.limit,
        Plan::Project { input, .. } | Plan::Filter { input, .. } | Plan::Window { input, .. } => {
            row_bound(input)
        }
        Plan::Sort { input, fetch, .. } => fetch.or_else(|| row_bound(input)),
        Plan::Limit { input, skip, fetch } => {
            fetch.or_else(|| row_bound(input).map(|rows| rows.saturating_sub(*skip)))
        }
        Plan::Aggregate { keys, .. } if keys.is_empty() => Some(1),
        _ => None,
    }
}

/// For a tiny build side it costs less to index it directly than to hold a sample of the
/// probe side and build a second table. A zero bound still lets an empty left input stop
/// before reading the right. Keep the usual evaluation order for fallible keys.
fn sample_size(join: &Join) -> usize {
    if join.asof.is_some() || join.on.iter().any(|(l, r)| l.can_fail() || r.can_fail()) {
        return SMALL;
    }
    if row_bound(&join.right).is_some_and(|rows| rows <= BATCH_ROWS) {
        return 0;
    }
    // Allow twice the usual prefilter if we know that the right side is at least eight
    // times as large even at the upper bound on the left.
    if let Plan::Memory(right) = &*join.right
        && right.rows >= 16 * SMALL
        && row_bound(&join.left).is_some_and(|rows| rows <= 2 * SMALL)
    {
        return 2 * SMALL;
    }
    if let Plan::Memory(left) = &*join.left
        && left.rows > SMALL
    {
        return 0;
    }
    SMALL
}

pub fn join(left: BatchIter, right: BatchIter, join: &Join) -> Result<BatchIter> {
    join_any(left, right, join, sample_size(join))
}

/// `join`, where `small` is the number of left rows that count as few.
fn join_any(left: BatchIter, right: BatchIter, join: &Join, small: usize) -> Result<BatchIter> {
    let format = Arc::new(Format::new(
        join.on.iter().map(|(_, right)| right.ty.dtype),
    )?);
    let join = Arc::new(join.clone());
    // A full join must retain every right row, even those with no partner.
    let left = if join.kind == JoinKind::Full {
        left
    } else {
        match few(left, small) {
            Ok(batches) => return join_few(batches, right, join, format),
            Err(input) => input,
        }
    };
    match join.kind {
        JoinKind::Semi | JoinKind::Anti => {
            let keys = {
                let (join, format) = (join.clone(), format.clone());
                parallel(right, move |batch| keys_of(&format, &join, false, &batch))
            };
            let mut known = Groups::new(&format);
            for keys in keys {
                known.number_whole(&keys?);
            }
            Ok(par_map(left, move |batch| {
                let found = known.find(&keys_of(&format, &join, true, &batch)?);
                let wanted = join.kind == JoinKind::Semi;
                let keep = found.iter().map(|key| (*key != NONE) == wanted);
                kept(&join, &batch, keep.collect())
            }))
        }
        _ => {
            let right = Held::new(right, &join.right.schema())?;
            join_table(left, right, join, format)
        }
    }
}

/// Joins the few rows of `left`. The right input is read once, and only what the result needs
/// of it is held: that some row has a key, or the rows that have a partner.
fn join_few(
    left: Vec<RecordBatch>,
    right: BatchIter,
    join: Arc<Join>,
    format: Arc<Format>,
) -> Result<BatchIter> {
    if left.iter().all(|batch| batch.num_rows() == 0) {
        return Ok(Box::new(std::iter::empty()));
    }
    let mut wanted = Groups::new(&format);
    let mut numbers = Vec::with_capacity(left.len());
    for keys in keys_of_each(left.clone(), &format, &join, true) {
        numbers.push(wanted.number_whole(&keys?));
    }
    if !matches!(join.kind, JoinKind::Semi | JoinKind::Anti) {
        let right = {
            let (join, format) = (join.clone(), format.clone());
            par_map(right, move |batch| {
                let found = wanted.find(&keys_of(&format, &join, false, &batch)?);
                let keep: Vec<bool> = found.iter().map(|key| *key != NONE).collect();
                Ok(filter_record_batch(&batch, &BooleanArray::from(keep))?)
            })
        };
        let right = Held::new(right, &join.right.schema())?;
        let left = Box::new(left.into_iter().map(Ok));
        return join_table(left, right, join, format);
    }
    let seen: Arc<Vec<AtomicBool>> =
        Arc::new((0..wanted.len()).map(|_| AtomicBool::new(false)).collect());
    let marked = {
        let (join, format, seen) = (join.clone(), format, seen.clone());
        parallel(right, move |batch| {
            let found = wanted.find(&keys_of(&format, &join, false, &batch)?);
            for key in found.into_iter().filter(|key| *key != NONE) {
                seen[key as usize].store(true, Ordering::Relaxed);
            }
            Ok(())
        })
    };
    for marked in marked {
        marked?;
    }
    let found = |key: u32| key != NONE && seen[key as usize].load(Ordering::Relaxed);
    let wanted = join.kind == JoinKind::Semi;
    let left = left.iter().zip(numbers).map(|(batch, numbers)| {
        let keep = numbers.into_iter().map(|key| found(key) == wanted);
        kept(&join, batch, keep.collect())
    });
    let left = left.collect::<Result<Vec<_>>>()?;
    Ok(Box::new(left.into_iter().flat_map(slices)))
}

/// Joins `left` with the rows of `right`, which may be many for one left row. What a left batch
/// gives is handed on in batches of the usual size, each made when it is asked for.
fn join_table(
    left: BatchIter,
    right: Held,
    join: Arc<Join>,
    format: Arc<Format>,
) -> Result<BatchIter> {
    let table = Arc::new(Table::build(right, &format, &join)?);
    if table.keys.is_empty() && join.kind == JoinKind::Inner && join.once.is_none() {
        return Ok(Box::new(std::iter::empty()));
    }
    let found = {
        let (table, join) = (table.clone(), join.clone());
        parallel(left, move |batch| Found::new(&table, &format, &join, batch))
    };
    let joined = {
        let (table, join) = (table.clone(), join.clone());
        parallel(ranges(found, |found| found.rows), move |(found, rows)| {
            pair(&table, &join, &found, rows)
        })
    };
    if join.kind != JoinKind::Full {
        return Ok(joined);
    }
    // The leftover right rows are only known once every left batch has been joined, which is
    // the case when the chained iterator gets to them.
    let rest = std::iter::once_with(move || {
        let rows = table.matched.iter().zip(0..);
        let rows = rows.filter(|(matched, _)| !matched.load(Ordering::Relaxed));
        let rows: Vec<u32> = rows.map(|(_, row)| row).collect();
        let few = rows.chunks(BATCH_ROWS).map(<[u32]>::to_vec);
        let few: Vec<Result<Vec<u32>>> = few.map(Ok).collect();
        parallel(Box::new(few.into_iter()), move |rows| {
            unmatched(&table, &join, rows)
        })
    });
    Ok(Box::new(joined.chain(rest.flatten())))
}

#[cfg(test)]
mod tests {
    use biggo_plan::{AsOf, ColType, DataType, Field, Origin, Scalar, Schema};

    use super::*;
    use crate::{execute, from_rows, optimize};

    type Row = Vec<Scalar>;

    fn table(prefix: &str, key_types: &[DataType], rows: &[Row]) -> Arc<biggo_plan::Plan> {
        let nullable = |dtype| ColType {
            dtype,
            nullable: true,
        };
        let keys = key_types.iter().enumerate();
        let mut fields: Vec<Field> = keys
            .map(|(index, dtype)| Field::new(format!("{prefix}key{index}"), nullable(*dtype)))
            .collect();
        fields.push(Field::new(
            format!("{prefix}value"),
            nullable(DataType::Int),
        ));
        Arc::new(from_rows(&Arc::new(Schema::new(fields)), rows).unwrap())
    }

    fn rows_of(batches: BatchIter) -> Vec<Row> {
        let mut rows = Vec::new();
        for batch in batches {
            let batch = batch.unwrap();
            assert!((1..=BATCH_ROWS).contains(&batch.num_rows()));
            for row in 0..batch.num_rows() {
                let columns = batch.columns().iter();
                let values = columns.map(|column| crate::convert::scalar_at(column, row).unwrap());
                rows.push(values.collect());
            }
        }
        rows
    }

    /// The rows that a join of two lists of rows gives, found by comparing each with each.
    fn expected(left: &[Row], right: &[Row], keys: usize, kind: JoinKind) -> Vec<Row> {
        let equal = |a: &Row, b: &Row| {
            let mut pairs = a[..keys].iter().zip(&b[..keys]);
            pairs.all(|(a, b)| a == b && *a != Scalar::Null)
        };
        let nulls = |row: &[Row]| vec![Scalar::Null; row.first().map_or(keys + 1, Vec::len)];
        let mut result = Vec::new();
        for row in left {
            let partners: Vec<&Row> = right.iter().filter(|other| equal(row, other)).collect();
            match kind {
                JoinKind::Semi if partners.is_empty() => {}
                JoinKind::Anti if !partners.is_empty() => {}
                JoinKind::Semi | JoinKind::Anti => result.push(row.clone()),
                _ => {
                    let pair = |other: &[Scalar]| [row, other].concat();
                    result.extend(partners.iter().map(|other| pair(other)));
                    if partners.is_empty() && kind != JoinKind::Inner {
                        result.push(pair(&nulls(right)));
                    }
                }
            }
        }
        if kind == JoinKind::Full {
            let alone = right
                .iter()
                .filter(|row| !left.iter().any(|other| equal(other, row)));
            result.extend(alone.map(|row| [&nulls(left)[..], row].concat()));
        }
        result
    }

    fn check(types: &[DataType], left: &[Row], right: &[Row]) {
        use JoinKind::{Anti, Full, Inner, Left, Semi};
        let (left_table, right_table) = (table("l", types, left), table("r", types, right));
        let (left_schema, right_schema) = (left_table.schema(), right_table.schema());
        let column = |schema: &Schema, index: usize| {
            let field = &schema.fields[index];
            Expr::column(field.name.clone(), field.ty)
        };
        for kind in [Inner, Left, Full, Semi, Anti] {
            let of_left = left_schema.fields.iter();
            let of_left = of_left.map(|field| (field, JoinColumn::Left(field.name.clone())));
            let of_right = right_schema.fields.iter();
            let of_right = of_right.map(|field| (field, JoinColumn::Right(field.name.clone())));
            let columns: Vec<_> = match kind {
                Semi | Anti => of_left.collect(),
                _ => of_left.chain(of_right).collect(),
            };
            let on =
                (0..types.len()).map(|key| (column(&left_schema, key), column(&right_schema, key)));
            let fields = columns.iter().map(|(field, _)| (*field).clone());
            let join = Join {
                left: left_table.clone(),
                right: right_table.clone(),
                kind,
                on: on.collect(),
                asof: None,
                once: None,
                schema: Arc::new(Schema::new(fields.collect())),
                columns: columns
                    .into_iter()
                    .map(|(field, from)| (field.name.clone(), from))
                    .collect(),
            };
            let expected = expected(left, right, types.len(), kind);
            // Few left rows and many are joined in ways that have to agree.
            for small in [0, SMALL] {
                let (left, right) = (execute(&join.left).unwrap(), execute(&join.right).unwrap());
                let joined = rows_of(join_any(left, right, &join, small).unwrap());
                assert_eq!(joined.len(), expected.len(), "{kind:?}, {small}");
                assert!(joined == expected, "{kind:?}, {small}");
            }
            let plan = Arc::new(biggo_plan::Plan::Join(join));
            let optimized = rows_of(execute(&optimize(&plan)).unwrap());
            assert!(optimized == expected, "{kind:?}, optimized");
        }
    }

    #[test]
    fn a_tiny_build_side_does_not_buffer_the_probe_input() {
        let rows = [vec![Scalar::Int(1), Scalar::Int(2)]];
        let left = table("l", &[DataType::Int], &rows);
        let right = table("r", &[DataType::Int], &rows);
        let key = |plan: &Plan| {
            let schema = plan.schema();
            let field = &schema.fields[0];
            Expr::column(field.name.clone(), field.ty)
        };
        let mut plan = Join {
            on: vec![(key(&left), key(&right))],
            kind: JoinKind::Inner,
            schema: left.schema(),
            columns: left
                .schema()
                .fields
                .iter()
                .map(|f| (f.name.clone(), JoinColumn::Left(f.name.clone())))
                .collect(),
            left: left.clone(),
            right: right.clone(),
            asof: None,
            once: None,
        };
        let first = execute(&left).unwrap();
        let more = std::iter::once_with(|| panic!("the probe was read ahead"));
        let probe = Box::new(first.chain(more));
        let joined = join(probe, execute(&right).unwrap(), &plan).unwrap();
        drop(joined);
        // Plan statistics alone suffice to select the strategy, without allocating a
        // large table or opening a file.
        let Plan::Memory(memory) = &*right else {
            unreachable!()
        };
        let mut data = memory.clone();
        data.rows = 16 * SMALL;
        let big = Arc::new(Plan::Memory(data));
        plan.left = Arc::new(Plan::Limit {
            input: big.clone(),
            skip: 0,
            fetch: Some(2 * SMALL),
        });
        plan.right = big.clone();
        assert_eq!(sample_size(&plan), 2 * SMALL);
        plan.right = Arc::new(Plan::Limit {
            input: big.clone(),
            skip: 0,
            fetch: Some(10),
        });
        assert_eq!(sample_size(&plan), 0);
        plan.left = big.clone();
        plan.right = big;
        assert_eq!(sample_size(&plan), 0);
    }

    #[test]
    fn partitioned_keys_give_the_same_partners_in_right_row_order() {
        use arrow::array::Int64Array;
        let format = Format::new([DataType::Int]).unwrap();
        let rows = SMALL + 57;
        let probes: ArrayRef = Arc::new(Int64Array::from(vec![
            None,
            Some(0),
            Some(13),
            Some(7),
            Some(-1),
            Some(SMALL as i64),
        ]));
        let probes = format.keys(&[probes]).unwrap();
        // Unique, repeated across batches, heavily skewed and all-null keys.
        for period in [rows, BATCH_ROWS - 3, 7, 1, 0] {
            let values =
                (0..rows).map(|row| (period != 0 && row % 13 != 0).then(|| (row % period) as i64));
            let column: ArrayRef = Arc::new(Int64Array::from_iter(values));
            let keys = format.keys(&[column]).unwrap();
            let mut single = Groups::new(&format);
            let numbers = single.number_whole(&keys);
            let by_key = ByKey::new(&numbers, single.len());
            let partners = |ids: Vec<u32>, rows: Option<&ByKey>| -> Vec<Vec<u32>> {
                ids.into_iter()
                    .map(|id| match (id, rows) {
                        (NONE, _) => vec![],
                        (row, None) => vec![row],
                        (key, Some(rows)) => rows.rows[rows.places(key)].to_vec(),
                    })
                    .collect()
            };
            let expected = partners(single.find(&probes), Some(&by_key));
            for threads in [2, 5] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap();
                let (index, rows_by_key) = pool.install(|| Words::build(&keys)).unwrap();
                let index = Index::Partitioned(index);
                assert_eq!(index.is_empty(), period == 0);
                assert_eq!(rows_by_key.is_none(), period == rows || period == 0);
                assert_eq!(
                    partners(index.find(&probes), rows_by_key.as_ref()),
                    expected
                );
            }
        }
    }

    #[test]
    fn a_join_pairs_the_rows_with_equal_keys() {
        let mut state = 7u64;
        let mut below = |limit: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % limit
        };
        let int = |pick: u64| match pick {
            0 => Scalar::Null,
            pick => Scalar::Int(pick as i64),
        };
        let text = |pick: u64| match pick {
            0 => Scalar::Null,
            1 => Scalar::Str("".into()),
            pick => Scalar::Str(format!("text {pick}").into()),
        };
        for sizes in [
            (0, 0),
            (0, 5),
            (5, 0),
            (1, 1),
            (40, 60),
            (60, 40),
            (300, 20),
        ] {
            // Few different keys, so that many are equal, and many, so that few are.
            for keys in [2, 8, 200] {
                let mut rows = |count: usize, types: &[DataType]| -> Vec<Row> {
                    let row = |number: usize| {
                        let mut key = |dtype: &DataType| match dtype {
                            DataType::Int => int(below(keys)),
                            _ => text(below(keys)),
                        };
                        let mut row: Row = types.iter().map(&mut key).collect();
                        row.push(Scalar::Int(number as i64));
                        row
                    };
                    (0..count).map(row).collect()
                };
                let shapes: [&[DataType]; 3] = [
                    &[DataType::Int],
                    &[DataType::Str],
                    &[DataType::Str, DataType::Int],
                ];
                for types in shapes {
                    let (left, right) = (rows(sizes.0, types), rows(sizes.1, types));
                    check(types, &left, &right);
                }
            }
        }
    }

    /// Joins on all keys but the last, by which the nearest right row is taken.
    fn check_nearest(types: &[DataType], left: &[Row], right: &[Row]) {
        use BinaryOp::{Ge, Gt, Le, Lt};
        let (left_table, right_table) = (table("l", types, left), table("r", types, right));
        let (left_schema, right_schema) = (left_table.schema(), right_table.schema());
        let column = |schema: &Schema, index: usize| {
            let field = &schema.fields[index];
            Expr::column(field.name.clone(), field.ty)
        };
        let by = types.len() - 1;
        let one = Expr::literal(Scalar::Int(1), ColType::required(DataType::Int));
        let mut on: Vec<(Expr, Expr)> = (0..by)
            .map(|key| (column(&left_schema, key), column(&right_schema, key)))
            .collect();
        if on.is_empty() {
            on.push((one.clone(), one));
        }
        let of_left = left_schema.fields.iter();
        let of_left = of_left.map(|field| (field, JoinColumn::Left(field.name.clone())));
        let of_right = right_schema.fields.iter();
        let of_right = of_right.map(|field| (field, JoinColumn::Right(field.name.clone())));
        let columns: Vec<_> = of_left.chain(of_right).collect();
        let fields = columns.iter().map(|(field, _)| (*field).clone());
        let schema = Arc::new(Schema::new(fields.collect()));
        let columns: Vec<_> = columns
            .into_iter()
            .map(|(field, from)| (field.name.clone(), from))
            .collect();
        // Which rows were paired, by the numbers that stand in their last columns.
        let pairs = |rows: &[Row]| -> Vec<Row> {
            let numbers = |row: &Row| vec![row[by + 1].clone(), row[2 * by + 3].clone()];
            rows.iter().map(numbers).collect()
        };
        let number = |value: &Scalar| match value {
            Scalar::Int(value) => Some(*value as f64),
            Scalar::Float(value) if !value.is_nan() => Some(*value),
            _ => None,
        };
        for op in [Lt, Le, Gt, Ge] {
            // The first of the best rows for `<`, and the last for `>`.
            let nearest = |row: &Row| {
                let of_row = number(&row[by])?;
                let mut best: Option<(f64, &Row)> = None;
                for other in right {
                    let mut pairs = row[..by].iter().zip(&other[..by]);
                    let same = pairs.all(|(a, b)| a == b && *a != Scalar::Null);
                    let Some(value) = number(&other[by]).filter(|_| same) else {
                        continue;
                    };
                    let (fits, better) = match op {
                        Lt => (of_row < value, best.is_none_or(|(best, _)| value < best)),
                        Le => (of_row <= value, best.is_none_or(|(best, _)| value < best)),
                        Gt => (of_row > value, best.is_none_or(|(best, _)| value >= best)),
                        _ => (of_row >= value, best.is_none_or(|(best, _)| value >= best)),
                    };
                    if fits && better {
                        best = Some((value, other));
                    }
                }
                best.map(|(_, row)| row.clone())
            };
            for kind in [JoinKind::Inner, JoinKind::Left] {
                let none = vec![Scalar::Null; types.len() + 1];
                let mut expected = Vec::new();
                for row in left {
                    let partner = nearest(row);
                    if kind == JoinKind::Left || partner.is_some() {
                        let partner = partner.unwrap_or_else(|| none.clone());
                        expected.push([&row[..], &partner].concat());
                    }
                }
                let join = Join {
                    left: left_table.clone(),
                    right: right_table.clone(),
                    kind,
                    on: on.clone(),
                    asof: Some(AsOf {
                        left: column(&left_schema, by),
                        op,
                        right: column(&right_schema, by),
                    }),
                    once: None,
                    columns: columns.clone(),
                    schema: schema.clone(),
                };
                for small in [0, SMALL] {
                    let (left, right) =
                        (execute(&join.left).unwrap(), execute(&join.right).unwrap());
                    let joined = rows_of(join_any(left, right, &join, small).unwrap());
                    assert_eq!(
                        pairs(&joined),
                        pairs(&expected),
                        "{kind:?}, {op:?}, {small}"
                    );
                }
                // Each left row has one partner at most, so that a left join never complains
                // of a second, and an inner join does of a row that has none.
                let once = Arc::new(biggo_plan::Plan::Join(Join {
                    once: Some(Origin::default()),
                    ..join
                }));
                let joined = execute(&optimize(&once));
                let joined = joined.and_then(|joined| joined.collect::<Result<Vec<_>>>());
                let complete = kind == JoinKind::Left || expected.len() == left.len();
                assert_eq!(joined.is_ok(), complete, "{kind:?}, {op:?}");
            }
        }
    }

    #[test]
    fn the_nearest_right_row_is_found() {
        let mut state = 3u64;
        let mut below = |limit: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % limit
        };
        for sizes in [(0, 0), (0, 5), (5, 0), (1, 1), (60, 90), (300, 40)] {
            for values in [3, 40, 1000] {
                let mut rows = |count: usize, types: &[DataType]| -> Vec<Row> {
                    let row = |number: usize| {
                        let mut value = |dtype: &DataType| match (below(values), dtype) {
                            (0, _) => Scalar::Null,
                            (pick, DataType::Int) => Scalar::Int(pick as i64 - 20),
                            (pick, DataType::Str) => {
                                Scalar::Str(format!("text {}", pick % 4).into())
                            }
                            (1, _) => Scalar::Float(f64::NAN),
                            (2, _) => Scalar::Float(f64::NEG_INFINITY),
                            (pick, _) => Scalar::Float((pick as f64 - 20.0) / 4.0),
                        };
                        let mut row: Row = types.iter().map(&mut value).collect();
                        row.push(Scalar::Int(number as i64));
                        row
                    };
                    (0..count).map(row).collect()
                };
                let shapes: [&[DataType]; 4] = [
                    &[DataType::Int],
                    &[DataType::Float],
                    &[DataType::Str, DataType::Int],
                    &[DataType::Str, DataType::Int, DataType::Float],
                ];
                for types in shapes {
                    let (left, right) = (rows(sizes.0, types), rows(sizes.1, types));
                    check_nearest(types, &left, &right);
                }
            }
        }
    }

    /// A key with many rows on both sides gives more rows than a batch holds.
    #[test]
    fn many_partners_come_in_batches_of_the_usual_size() {
        let row = |key: i64, number: i64| vec![Scalar::Int(key), Scalar::Int(number)];
        let left: Vec<Row> = (0..200).map(|number| row(number % 3, number)).collect();
        let right: Vec<Row> = (0..1500).map(|number| row(number % 2, number)).collect();
        check(&[DataType::Int], &left, &right);
        // One left row whose partners are too many for one batch.
        let left = [row(1, 0), row(9, 1), row(1, 2)];
        let right: Vec<Row> = (0..BATCH_ROWS as i64 + 10)
            .map(|number| row(1, number))
            .collect();
        check(&[DataType::Int], &left, &right);
    }
}
