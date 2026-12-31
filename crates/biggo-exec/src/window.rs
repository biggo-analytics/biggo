//! Window functions. The input is sorted by partition and order, each function is computed
//! along that order, and the results are put back in the input's row order.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, Decimal128Array, Float64Array, Int64Array, RecordBatch,
    UInt32Array,
};
use arrow::compute::kernels::cmp::distinct;
use arrow::compute::{SortOptions, cast, concat, filter_record_batch, take};
use arrow::datatypes::{DataType as ArrowType, Decimal128Type, Float64Type, Int64Type};
use arrow::row::{RowConverter, Rows, SortField};
use biggo_plan::dates::DAY;
use biggo_plan::{
    AggCall, BinaryOp, DataType, Expr, ExprKind, Reach, Scalar, Schema, SortKey, WindowCall,
    WindowFn, scalar,
};
use rayon::prelude::*;

use crate::aggregate::aggregate_groups;
use crate::convert::{DECIMAL_PRECISION, arrow_type, batch as make_batch, decimals};
use crate::expr::canonical;
use crate::held::Held;
use crate::ops::{par_map, slices, sort_indices};
use crate::{BatchIter, Error, Result, in_order};

/// For each position in sorted order, whether its row differs from the previous row in the
/// given columns. Position 0 always counts as different.
fn changes(columns: &[ArrayRef], sorted: &UInt32Array) -> Result<Vec<bool>> {
    let rows = sorted.len();
    let mut changed: Vec<bool> = (0..rows).map(|position| position == 0).collect();
    if rows < 2 {
        return Ok(changed);
    }
    // Each column is put in sorted order and compared with itself one row along; two nulls
    // count as the same value. The columns are independent, so each has a core to itself.
    let differs = |column: &ArrayRef| -> Result<arrow::array::BooleanArray> {
        let ordered = take(column, sorted, None)?;
        let (after, before) = (ordered.slice(1, rows - 1), ordered.slice(0, rows - 1));
        Ok(distinct(&after, &before)?)
    };
    for column in in_order(columns.par_iter().map(differs).collect())? {
        for (position, differs) in column.values().iter().enumerate() {
            changed[position + 1] |= differs;
        }
    }
    Ok(changed)
}

/// Everything the functions need to know about the sorted input.
struct Layout {
    /// The partition of each position, numbered from 0.
    partition: Vec<u32>,
    /// Where each partition starts, and at the end the number of positions.
    bounds: Vec<u32>,
    /// Whether each position differs from the one before it in the order columns, or starts
    /// a partition.
    new_peer: Vec<bool>,
    /// The time of each position in the first of the order columns, in microseconds, if a
    /// function goes by it. Where the latest come first it is negative, so that within a
    /// partition it never goes down.
    times: Vec<i64>,
}

impl Layout {
    fn rows(&self) -> usize {
        self.partition.len()
    }

    fn partitions(&self) -> usize {
        self.bounds.len() - 1
    }

    /// Where the partition of a position starts.
    fn start(&self, position: usize) -> usize {
        self.bounds[self.partition[position] as usize] as usize
    }

    /// Where the partition of a position ends.
    fn end(&self, position: usize) -> usize {
        self.bounds[self.partition[position] as usize + 1] as usize
    }
}

fn layout(new_partition: &[bool], order_changes: &[bool], times: Vec<i64>) -> Layout {
    let rows = new_partition.len();
    let mut partition = Vec::with_capacity(rows);
    let mut bounds = Vec::new();
    for (position, starts) in new_partition.iter().enumerate() {
        if *starts {
            bounds.push(position as u32);
        }
        partition.push(bounds.len() as u32 - 1);
    }
    bounds.push(rows as u32);
    let new_peer = new_partition.iter().zip(order_changes);
    Layout {
        partition,
        bounds,
        new_peer: new_peer
            .map(|(partition, order)| *partition || *order)
            .collect(),
        times,
    }
}

/// The times that a column of dates or datetimes holds, in microseconds. Of the latest first
/// they are negative.
fn times_of(column: &ArrayRef, descending: bool) -> Result<Vec<i64>> {
    let numbers = cast(column, &ArrowType::Int64)?;
    let unit = match column.data_type() {
        ArrowType::Date32 => DAY,
        _ => 1,
    };
    let sign = if descending { -unit } else { unit };
    let numbers = numbers.as_primitive::<Int64Type>().values();
    Ok(numbers.iter().map(|n| n.saturating_mul(sign)).collect())
}

/// The positions that the functions of a moving window see from each position. They are in its
/// partition, and neither end ever goes back within one.
enum Frames {
    /// The position itself and those before it, as many as this in all.
    Rows(usize),
    /// Those from a time on up to that of the position itself, and all that share it: where
    /// they start, and where they end.
    Time(Vec<(u32, u32)>),
}

impl Frames {
    fn new(reach: &Reach<Expr>, layout: &Layout) -> Result<Frames> {
        let over = match reach {
            Reach::Rows(rows) => return Ok(Frames::Rows((*rows).max(1))),
            Reach::Time(over) => match &over.kind {
                ExprKind::Literal(Scalar::Duration(over)) => *over,
                _ => return Err(Error::new("internal error: `over` without its value")),
            },
        };
        if over <= 0 {
            return Err(Error::new(format!(
                "`over` is a length of time above zero, not {}",
                scalar::format_duration(over)
            )));
        }
        let times = &layout.times;
        let (mut first, mut end) = (0, 0);
        let frames = (0..layout.rows()).map(|position| {
            if layout.start(position) == position {
                (first, end) = (position, position);
            }
            // Times that are far apart have a difference that no int of this size holds.
            let after = i128::from(times[position]) - i128::from(over);
            while i128::from(times[first]) <= after {
                first += 1;
            }
            while end < layout.end(position) && times[end] <= times[position] {
                end += 1;
            }
            (first as u32, end as u32)
        });
        Ok(Frames::Time(frames.collect()))
    }

    fn at(&self, position: usize, layout: &Layout) -> Range<usize> {
        match self {
            Frames::Rows(size) => {
                let first = (position + 1).saturating_sub(*size);
                first.max(layout.start(position))..position + 1
            }
            Frames::Time(frames) => {
                let (first, end) = frames[position];
                first as usize..end as usize
            }
        }
    }
}

/// Where the best value is among those that each position sees. `order` compares the values at
/// two positions, and `largest` says which end is the best. Nulls are passed over, and a window
/// with nothing else has no best.
fn moving_extreme(
    values: &ArrayRef,
    layout: &Layout,
    frames: &Frames,
    order: impl Fn(usize, usize) -> Ordering,
    largest: bool,
) -> UInt32Array {
    // The positions that can still be the best of a window to come, best first: a value
    // outlasts every earlier one that does not beat it.
    let mut candidates: VecDeque<usize> = VecDeque::new();
    let beats = |a: usize, b: usize| match largest {
        true => order(a, b).is_gt(),
        false => order(a, b).is_lt(),
    };
    // The first position that has not been looked at.
    let mut next = 0;
    let best = (0..values.len()).map(|position| {
        if layout.start(position) == position {
            candidates.clear();
            next = position;
        }
        let frame = frames.at(position, layout);
        while candidates.front().is_some_and(|&front| front < frame.start) {
            candidates.pop_front();
        }
        for position in next..frame.end {
            if values.is_null(position) {
                continue;
            }
            while candidates
                .back()
                .is_some_and(|&back| !beats(back, position))
            {
                candidates.pop_back();
            }
            candidates.push_back(position);
        }
        next = next.max(frame.end);
        candidates.front().map(|&front| front as u32)
    });
    best.collect()
}

/// Values that can be added up over a window: exactly, or as floats.
trait Total: Copy {
    const ZERO: Self;
    fn plus(self, other: Self) -> Self;
}

impl Total for i128 {
    const ZERO: i128 = 0;
    fn plus(self, other: i128) -> i128 {
        // A sum that ends at the limit is refused as an overflow in the end.
        self.saturating_add(other)
    }
}

impl Total for f64 {
    const ZERO: f64 = 0.0;
    fn plus(self, other: f64) -> f64 {
        self + other
    }
}

/// What the standard deviation of some values follows from: how many they are, their mean, and
/// the sum of the squares of their distances from it.
#[derive(Clone, Copy)]
struct Moments {
    count: f64,
    mean: f64,
    squares: f64,
}

impl Moments {
    fn of(value: f64) -> Moments {
        Moments {
            count: 1.0,
            mean: value,
            squares: 0.0,
        }
    }

    /// The standard deviation of a sample. One value alone has none.
    fn deviation(self) -> Option<f64> {
        (self.count > 1.0).then(|| (self.squares / (self.count - 1.0)).sqrt())
    }
}

impl Total for Moments {
    const ZERO: Moments = Moments {
        count: 0.0,
        mean: 0.0,
        squares: 0.0,
    };
    fn plus(self, other: Moments) -> Moments {
        if self.count == 0.0 || other.count == 0.0 {
            return if self.count == 0.0 { other } else { self };
        }
        let count = self.count + other.count;
        let apart = other.mean - self.mean;
        Moments {
            count,
            mean: self.mean + apart * other.count / count,
            squares: self.squares
                + other.squares
                + apart * apart * self.count * other.count / count,
        }
    }
}

/// The sum and the number of the values at each position and the `size - 1` positions before
/// it in its partition, nulls left out.
///
/// Every partition is cut into blocks of `size` positions, so that a window is the end of one
/// block and the start of the next. With the sums from each position to the end of its block,
/// and from the start of its block to each position, a window takes one addition. A value that
/// is outside a window takes no part in its sum, however large it is: with running totals and
/// a subtraction, one very large value would wipe out the digits of all that come after it.
fn moving_totals<T: Total>(
    value: impl Fn(usize) -> Option<T>,
    layout: &Layout,
    size: usize,
) -> Vec<(T, u64)> {
    let rows = layout.rows();
    // The place of a position in its block.
    let place = |position: usize| (position - layout.start(position)) % size;
    let mut to_end = vec![(T::ZERO, 0u64); rows];
    let mut after = (T::ZERO, 0);
    for position in (0..rows).rev() {
        if place(position) == size - 1 || position + 1 == layout.end(position) {
            after = (T::ZERO, 0);
        }
        if let Some(value) = value(position) {
            after = (value.plus(after.0), after.1 + 1);
        }
        to_end[position] = after;
    }
    let mut before = (T::ZERO, 0);
    let window = |position: usize| {
        if place(position) == 0 {
            before = (T::ZERO, 0);
        }
        if let Some(value) = value(position) {
            before = (before.0.plus(value), before.1 + 1);
        }
        let start = layout.start(position);
        let first = (position + 1).saturating_sub(size).max(start);
        // The window is within one block at the start of a partition and at the end of a
        // block, and `before` has all of it.
        match (position - start) / size == (first - start) / size {
            true => before,
            false => {
                let (sum, count) = to_end[first];
                (sum.plus(before.0), count + before.1)
            }
        }
    };
    (0..rows).map(window).collect()
}

/// The same where the windows are not of one size. A window is the end of the positions before
/// `middle` and all from there on that it has: as above, every sum is of values in the window.
fn framed_totals<T: Total>(
    value: impl Fn(usize) -> Option<T>,
    layout: &Layout,
    frames: &Frames,
) -> Vec<(T, u64)> {
    const NOTHING: u64 = 0;
    let mut to_middle = vec![(T::ZERO, NOTHING); layout.rows()];
    let (mut middle, mut next) = (0, 0);
    let mut after = (T::ZERO, NOTHING);
    let window = |position: usize| {
        if layout.start(position) == position {
            (middle, next) = (position, position);
            after = (T::ZERO, NOTHING);
        }
        let frame = frames.at(position, layout);
        for position in next..frame.end {
            if let Some(value) = value(position) {
                after = (after.0.plus(value), after.1 + 1);
            }
        }
        next = next.max(frame.end);
        if frame.start > middle {
            // What was before `middle` is out of the window. Each position comes to stand
            // before it only once, so this takes no longer than to go through them all.
            let mut sum = (T::ZERO, NOTHING);
            for position in frame.clone().rev() {
                if let Some(value) = value(position) {
                    sum = (value.plus(sum.0), sum.1 + 1);
                }
                to_middle[position] = sum;
            }
            middle = frame.end;
            after = (T::ZERO, NOTHING);
        }
        match frame.start < middle {
            true => {
                let (sum, count) = to_middle[frame.start];
                (sum.plus(after.0), count + after.1)
            }
            false => after,
        }
    };
    (0..layout.rows()).map(window).collect()
}

/// The sum and the number of the values from the start of the partition to each position.
fn running<T: Total>(
    layout: &Layout,
    value: impl Fn(usize) -> Option<T>,
) -> impl Iterator<Item = (T, u64)> {
    let mut total = (T::ZERO, 0);
    (0..layout.rows()).map(move |position| {
        if position == layout.start(position) {
            total = (T::ZERO, 0);
        }
        if let Some(value) = value(position) {
            total = (total.0.plus(value), total.1 + 1);
        }
        total
    })
}

/// A column read as whole numbers, whose sums are exact: ints as they are, decimals as units
/// of their last place, and dates and times as microseconds.
enum Whole {
    Small { numbers: Int64Array, unit: i64 },
    Large(Decimal128Array),
}

impl Whole {
    /// `None` for floats.
    fn of(values: &ArrayRef) -> Result<Option<Whole>> {
        let unit = match values.data_type() {
            ArrowType::Decimal128(..) => {
                let numbers = values.as_primitive::<Decimal128Type>().clone();
                return Ok(Some(Whole::Large(numbers)));
            }
            ArrowType::Date32 => DAY,
            ArrowType::Int64 | ArrowType::Timestamp(..) | ArrowType::Duration(_) => 1,
            _ => return Ok(None),
        };
        let numbers = cast(values, &ArrowType::Int64)?;
        let numbers = numbers.as_primitive::<Int64Type>().clone();
        Ok(Some(Whole::Small { numbers, unit }))
    }

    /// The number at a position, unless it is null.
    fn at(&self, position: usize) -> Option<i128> {
        match self {
            Whole::Small { numbers, unit } => numbers
                .is_valid(position)
                .then(|| i128::from(numbers.value(position)) * i128::from(*unit)),
            Whole::Large(numbers) => numbers.is_valid(position).then(|| numbers.value(position)),
        }
    }
}

/// Whole numbers as a column of the type `dtype`: the way back from `Whole`.
fn whole_column(
    numbers: impl Iterator<Item = Option<i128>>,
    dtype: &ArrowType,
) -> Result<ArrayRef> {
    let mut overflowed = false;
    if matches!(dtype, ArrowType::Decimal128(..)) {
        let limit = 10u128.pow(DECIMAL_PRECISION.into());
        let numbers: Decimal128Array = numbers
            .inspect(|number| overflowed |= number.is_some_and(|n| n.unsigned_abs() >= limit))
            .collect();
        return match overflowed {
            true => Err(Error::new("decimal overflow")),
            false => decimals(numbers),
        };
    }
    let numbers: Int64Array = numbers
        .map(|number| {
            let number = i64::try_from(number?).ok();
            overflowed |= number.is_none();
            number
        })
        .collect();
    match overflowed {
        true => Err(Error::new("integer overflow")),
        false => Ok(cast(&numbers, dtype)?),
    }
}

/// The means that go with the sums and the numbers of values.
fn means<T>(totals: impl Iterator<Item = (T, u64)>, mean: impl Fn(T, u64) -> f64) -> Float64Array {
    totals
        .map(|(sum, count)| (count > 0).then(|| mean(sum, count)))
        .collect()
}

/// The sums and the numbers of the values that each position sees: those of a moving window,
/// or all from the start of the partition.
fn totals<'a, T: Total + 'a>(
    call: &WindowCall,
    layout: &'a Layout,
    value: impl Fn(usize) -> Option<T> + 'a,
) -> Result<Box<dyn Iterator<Item = (T, u64)> + 'a>> {
    if !call.func.moves() {
        return Ok(Box::new(running(layout, value)));
    }
    let totals = match Frames::new(&call.reach, layout)? {
        Frames::Rows(size) => moving_totals(value, layout, size),
        frames => framed_totals(value, layout, &frames),
    };
    Ok(Box::new(totals.into_iter()))
}

/// Keys that compare as the values of a column do.
fn sort_keys(values: &ArrayRef) -> Result<Rows> {
    let field = SortField::new(values.data_type().clone());
    Ok(RowConverter::new(vec![field])?.convert_columns(std::slice::from_ref(values))?)
}

/// Computes one window function of `argument`, which has a value for each input row. `sorted`
/// maps positions to input rows; the result has one value per position.
fn compute(
    call: &WindowCall,
    argument: Option<&ArrayRef>,
    sorted: &UInt32Array,
    layout: &Layout,
) -> Result<ArrayRef> {
    let rows = sorted.len();
    let values = match argument {
        Some(argument) => Some(take(argument, sorted, None)?),
        None => None,
    };
    let argument = || {
        let missing = || {
            Error::new(format!(
                "internal error: `{}` without a column",
                call.func.name()
            ))
        };
        values.clone().ok_or_else(missing)
    };
    // How many rows away the function looks, or for `ntile` the number of groups.
    let distance = match call.reach {
        Reach::Rows(rows) => rows,
        Reach::Time(_) => 1,
    };
    Ok(match call.func {
        WindowFn::RowNumber => {
            let numbers = (0..rows).map(|position| (position - layout.start(position) + 1) as i64);
            Arc::new(Int64Array::from_iter_values(numbers))
        }
        WindowFn::Rank => {
            // Rows that are equal in the order columns share the number of their first row.
            let mut rank = 0;
            let ranks = (0..rows).map(|position| {
                if layout.new_peer[position] {
                    rank = (position - layout.start(position) + 1) as i64;
                }
                rank
            });
            Arc::new(Int64Array::from_iter_values(ranks))
        }
        WindowFn::Lag | WindowFn::Lead => {
            let source: UInt32Array = (0..rows)
                .map(|position| {
                    let source = match call.func {
                        WindowFn::Lag => position.checked_sub(distance),
                        _ => position.checked_add(distance),
                    };
                    let inside = |source: &usize| {
                        *source >= layout.start(position) && *source < layout.end(position)
                    };
                    source.filter(inside).map(|source| source as u32)
                })
                .collect();
            take(&argument()?, &source, None)?
        }
        WindowFn::CumSum | WindowFn::MovingSum => {
            let values = argument()?;
            match Whole::of(&values)? {
                Some(numbers) => {
                    // Only the sum of a window itself can overflow.
                    let sums = totals(call, layout, |at| numbers.at(at))?;
                    let sums = sums.map(|(sum, count)| (count > 0).then_some(sum));
                    whole_column(sums, values.data_type())?
                }
                None => {
                    let floats = values.as_primitive::<Float64Type>();
                    let sums = totals(call, layout, |at| {
                        floats.is_valid(at).then(|| floats.value(at))
                    })?;
                    let sums = sums.map(|(sum, count)| (count > 0).then_some(sum));
                    Arc::new(sums.collect::<Float64Array>())
                }
            }
        }
        WindowFn::CumMean | WindowFn::MovingAvg => {
            let values = argument()?;
            let decimal = matches!(values.data_type(), ArrowType::Decimal128(..));
            Arc::new(match Whole::of(&values)? {
                Some(numbers) => means(totals(call, layout, |at| numbers.at(at))?, |sum, count| {
                    scalar::exact_mean(sum, count, decimal)
                }),
                None => {
                    let floats = values.as_primitive::<Float64Type>();
                    let value = |at| floats.is_valid(at).then(|| floats.value(at));
                    means(totals(call, layout, value)?, |sum, count| {
                        sum / count as f64
                    })
                }
            })
        }
        WindowFn::MovingStddev => {
            let floats = cast(&argument()?, &ArrowType::Float64)?;
            let floats = floats.as_primitive::<Float64Type>();
            let value = |at| floats.is_valid(at).then(|| Moments::of(floats.value(at)));
            let spreads = totals(call, layout, value)?;
            let spreads = spreads.map(|(moments, _)| moments.deviation());
            Arc::new(spreads.collect::<Float64Array>())
        }
        WindowFn::MovingCount => {
            let frames = Frames::new(&call.reach, layout)?;
            // How many rows are counted before each position, and at the end how many in all.
            let mut before = Vec::with_capacity(rows + 1);
            let mut count = 0;
            for position in 0..rows {
                before.push(count);
                let counted = values
                    .as_ref()
                    .is_none_or(|values| values.is_valid(position));
                count += i64::from(counted);
            }
            before.push(count);
            let counts = (0..rows).map(|position| {
                let frame = frames.at(position, layout);
                before[frame.end] - before[frame.start]
            });
            Arc::new(Int64Array::from_iter_values(counts))
        }
        WindowFn::DenseRank => {
            let mut rank = 0;
            let ranks = (0..rows).map(|position| {
                if layout.start(position) == position {
                    rank = 0;
                }
                rank += i64::from(layout.new_peer[position]);
                rank
            });
            Arc::new(Int64Array::from_iter_values(ranks))
        }
        WindowFn::PercentRank => {
            // The rows that come before the row's peers, as a share of the other rows.
            let mut before = 0;
            let shares = (0..rows).map(|position| {
                if layout.new_peer[position] {
                    before = position - layout.start(position);
                }
                match layout.end(position) - layout.start(position) - 1 {
                    0 => 0.0,
                    others => before as f64 / others as f64,
                }
            });
            Arc::new(Float64Array::from_iter_values(shares))
        }
        WindowFn::Ntile => {
            let groups = distance.max(1);
            let tiles = (0..rows).map(|position| {
                let size = layout.end(position) - layout.start(position);
                let index = position - layout.start(position);
                // The groups differ in size by at most one row, and the larger come first.
                let (small, larger) = (size / groups, size % groups);
                let tile = match index < larger * (small + 1) {
                    true => index / (small + 1),
                    false => larger + (index - larger * (small + 1)) / small.max(1),
                };
                (tile + 1) as i64
            });
            Arc::new(Int64Array::from_iter_values(tiles))
        }
        WindowFn::CumCount => {
            let mut count = 0;
            let counts = (0..rows).map(|position| {
                if layout.start(position) == position {
                    count = 0;
                }
                let counted = values
                    .as_ref()
                    .is_none_or(|values| values.is_valid(position));
                count += i64::from(counted);
                count
            });
            Arc::new(Int64Array::from_iter_values(counts))
        }
        WindowFn::CumMin | WindowFn::CumMax => {
            // Values of any type compare as their sort keys do; the result is the value at
            // the best position so far.
            let values = argument()?;
            let keys = sort_keys(&values)?;
            let largest = call.func == WindowFn::CumMax;
            let mut best: Option<usize> = None;
            let chosen: UInt32Array = (0..rows)
                .map(|position| {
                    if layout.start(position) == position {
                        best = None;
                    }
                    if values.is_valid(position) {
                        let better = best.is_none_or(|best| match largest {
                            true => keys.row(position) > keys.row(best),
                            false => keys.row(position) < keys.row(best),
                        });
                        if better {
                            best = Some(position);
                        }
                    }
                    best.map(|best| best as u32)
                })
                .collect();
            take(&values, &chosen, None)?
        }
        WindowFn::MovingMin | WindowFn::MovingMax => {
            let values = argument()?;
            let frames = &Frames::new(&call.reach, layout)?;
            let largest = call.func == WindowFn::MovingMax;
            let chosen = match values.data_type() {
                ArrowType::Int64 => {
                    let ints = values.as_primitive::<Int64Type>().values();
                    let order = |a: usize, b: usize| ints[a].cmp(&ints[b]);
                    moving_extreme(&values, layout, frames, order, largest)
                }
                // "Not a number" sorts above every number, as it does in `sort`.
                ArrowType::Float64 => {
                    let floats = values.as_primitive::<Float64Type>().values();
                    let order = |a: usize, b: usize| floats[a].total_cmp(&floats[b]);
                    moving_extreme(&values, layout, frames, order, largest)
                }
                _ => {
                    let keys = sort_keys(&values)?;
                    let order = |a: usize, b: usize| keys.row(a).cmp(&keys.row(b));
                    moving_extreme(&values, layout, frames, order, largest)
                }
            };
            take(&values, &chosen, None)?
        }
        WindowFn::Diff | WindowFn::PctChange => {
            let values = argument()?;
            let earlier = |position: usize| {
                let earlier = position.checked_sub(distance);
                earlier.filter(|earlier| *earlier >= layout.start(position))
            };
            let numbers = match call.func {
                WindowFn::Diff => Whole::of(&values)?,
                _ => None,
            };
            if let Some(numbers) = numbers {
                let changes = (0..rows).map(|position| {
                    let (now, then) = (numbers.at(position)?, numbers.at(earlier(position)?)?);
                    Some(now.saturating_sub(then))
                });
                // The change from one moment to another is a length of time.
                let dtype = match values.data_type() {
                    ArrowType::Date32 | ArrowType::Timestamp(..) => arrow_type(DataType::Duration),
                    other => other.clone(),
                };
                whole_column(changes, &dtype)?
            } else {
                let floats = cast(&values, &ArrowType::Float64)?;
                let floats = floats.as_primitive::<Float64Type>();
                let share = call.func == WindowFn::PctChange;
                let changes: Float64Array = (0..rows)
                    .map(|position| {
                        let earlier = earlier(position)?;
                        if floats.is_null(position) || floats.is_null(earlier) {
                            return None;
                        }
                        let (now, then) = (floats.value(position), floats.value(earlier));
                        Some(if share {
                            (now - then) / then
                        } else {
                            now - then
                        })
                    })
                    .collect();
                Arc::new(changes)
            }
        }
        WindowFn::FillForward | WindowFn::FillBackward => {
            let values = argument()?;
            // Each position takes the value at the nearest position that has one, looking
            // back, or looking ahead, and never past the ends of its partition.
            let forward = call.func == WindowFn::FillForward;
            let mut source: Vec<Option<u32>> = vec![None; rows];
            let mut nearest = None;
            let mut fill = |position: usize, slot: &mut Option<u32>| {
                let edge = match forward {
                    true => layout.start(position) == position,
                    false => layout.end(position) == position + 1,
                };
                if edge {
                    nearest = None;
                }
                if values.is_valid(position) {
                    nearest = Some(position as u32);
                }
                *slot = nearest;
            };
            match forward {
                true => source
                    .iter_mut()
                    .enumerate()
                    .for_each(|(at, slot)| fill(at, slot)),
                false => source
                    .iter_mut()
                    .enumerate()
                    .rev()
                    .for_each(|(at, slot)| fill(at, slot)),
            }
            take(&values, &UInt32Array::from(source), None)?
        }
        WindowFn::Agg(func) => {
            let agg = AggCall {
                func,
                arg: call.arg.clone(),
                arg2: None,
                ty: call.ty,
                origin: call.origin,
            };
            let per_partition = aggregate_groups(
                &agg,
                values.as_ref(),
                &layout.partition,
                layout.partitions(),
            )?;
            let partition = UInt32Array::from(layout.partition.clone());
            take(&per_partition, &partition, None)?
        }
    })
}

/// What the functions of a window see: the rows of each partition, in an order.
#[derive(Clone)]
pub struct Over {
    pub partition: Vec<Expr>,
    pub order: Vec<SortKey>,
}

type Funcs = [(Arc<str>, WindowCall)];

pub fn window(
    input: BatchIter,
    over: &Over,
    funcs: &Funcs,
    input_schema: &Schema,
    schema: &Arc<Schema>,
) -> Result<BatchIter> {
    let numbers_rows = |(_, call): &(Arc<str>, WindowCall)| call.func == WindowFn::RowNumber;
    if over.partition.is_empty() && over.order.is_empty() && funcs.iter().all(numbers_rows) {
        return Ok(numbered(input, funcs.len(), schema.clone()));
    }
    let mut held = Held::new(input, input_schema)?;
    let computed = functions(&mut held, over, funcs)?;
    // The rows stay as they are. Each batch of them gets its part of the new columns.
    let mut first = 0;
    let batches = held.batches().iter().map(|batch| {
        let rows = batch.num_rows();
        let mut columns = batch.columns().to_vec();
        columns.extend(computed.iter().map(|column| column.slice(first, rows)));
        first += rows;
        make_batch(schema, columns, rows)
    });
    let batches = batches.collect::<Result<Vec<_>>>()?;
    Ok(Box::new(batches.into_iter().flat_map(slices)))
}

/// The rows as they come, with `count` columns that number them from 1. The table need not be
/// held for it.
fn numbered(input: BatchIter, count: usize, schema: Arc<Schema>) -> BatchIter {
    let mut before = 0;
    Box::new(input.map(move |batch| {
        let batch = batch?;
        let rows = batch.num_rows();
        let numbers = before + 1..=before + rows as i64;
        before += rows as i64;
        let numbers: ArrayRef = Arc::new(Int64Array::from_iter_values(numbers));
        let mut columns = batch.columns().to_vec();
        columns.extend(std::iter::repeat_n(numbers, count));
        make_batch(&schema, columns, rows)
    }))
}

/// If all that `funcs` do is to number or to rank rows, and `condition` wants no row whose
/// number is above some limit: which function that is, and the limit.
fn wanted_first(funcs: &Funcs, condition: &Expr) -> Option<(usize, i64)> {
    let ranks = |func| {
        use WindowFn::{DenseRank, Rank, RowNumber};
        matches!(func, RowNumber | Rank | DenseRank)
    };
    if !funcs.iter().all(|(_, call)| ranks(call.func)) {
        return None;
    }
    let ExprKind::Binary(op, left, right) = &condition.kind else {
        return None;
    };
    if *op == BinaryOp::And {
        let sides = [left, right].map(|side| wanted_first(funcs, side));
        return sides.into_iter().flatten().min_by_key(|(_, most)| *most);
    }
    let (number, op, most) = match (&left.kind, &right.kind) {
        (ExprKind::Column(name), ExprKind::Literal(Scalar::Int(most))) => (name, *op, *most),
        (ExprKind::Literal(Scalar::Int(most)), ExprKind::Column(name)) => match op {
            BinaryOp::Ge => (name, BinaryOp::Le, *most),
            BinaryOp::Gt => (name, BinaryOp::Lt, *most),
            BinaryOp::Eq => (name, BinaryOp::Eq, *most),
            _ => return None,
        },
        _ => return None,
    };
    let most = match op {
        BinaryOp::Le | BinaryOp::Eq => most,
        BinaryOp::Lt => most.saturating_sub(1),
        _ => return None,
    };
    let func = funcs.iter().position(|(name, _)| name == number)?;
    Some((func, most))
}

/// `input` without rows that cannot pass `condition`, a condition on the result of the window.
/// The first rows of a partition are among the first of their batch, so that the others need
/// not be held. Those that are left get the numbers and ranks that they have among all rows,
/// or, where the condition drops them, numbers that it drops as well: all the rows before a row
/// that passes are left, and of those before any other, enough.
pub fn first_of_each(
    mut input: BatchIter,
    over: &Over,
    funcs: &Funcs,
    condition: &Expr,
) -> Result<BatchIter> {
    // A row that is left may get another number than it has among all rows. The condition
    // must not stop the program because of it.
    let wanted = wanted_first(funcs, condition).filter(|_| !condition.can_fail());
    let Some((func, most)) = wanted else {
        return Ok(input);
    };
    let func = funcs[func].clone();
    let over = over.clone();
    let first = move |batch: RecordBatch| -> Result<RecordBatch> {
        let mut held = Held::of(vec![batch.clone()])?;
        let numbers = functions(&mut held, &over, std::slice::from_ref(&func))?;
        let numbers = numbers[0].as_primitive::<Int64Type>().values();
        let keep: Vec<bool> = numbers.iter().map(|number| *number <= most).collect();
        Ok(filter_record_batch(&batch, &BooleanArray::from(keep))?)
    };
    // Where most partitions have few rows, most rows are left, and to look for them does not
    // pay. The first batch tells.
    let Some(batch) = input.next() else {
        return Ok(input);
    };
    let batch = batch?;
    let left = first(batch.clone())?;
    if left.num_rows() > batch.num_rows() / 2 {
        return Ok(Box::new(std::iter::once(Ok(batch)).chain(input)));
    }
    Ok(Box::new(
        std::iter::once(Ok(left)).chain(par_map(input, first)),
    ))
}

/// Large windows may have fewer functions than workers. Split only where a
/// new partition starts, so every frame, peer group and running sum is intact.
/// Each slice still maps to the original input rows. String results keep one
/// layout to preserve the array size checks of the original calculation.
fn sections(
    sorted: &UInt32Array,
    new_partition: &[bool],
    order_changes: &[bool],
    times: Vec<i64>,
    workers: usize,
) -> Vec<(UInt32Array, Layout)> {
    let rows = sorted.len();
    let target = rows.div_ceil(workers.max(1)).max(32_768);
    let mut ranges = Vec::new();
    let mut start = 0;
    while rows - start > target {
        let next = start + target;
        let Some(offset) = new_partition[next..].iter().position(|&starts| starts) else {
            break;
        };
        let end = next + offset;
        ranges.push(start..end);
        start = end;
    }
    if ranges.is_empty() {
        return vec![(sorted.clone(), layout(new_partition, order_changes, times))];
    }
    ranges.push(start..rows);
    ranges
        .into_par_iter()
        .map(|range| {
            let sorted = sorted.slice(range.start, range.len());
            let times = if times.is_empty() {
                Vec::new()
            } else {
                times[range.clone()].to_vec()
            };
            let layout = layout(&new_partition[range.clone()], &order_changes[range], times);
            (sorted, layout)
        })
        .collect()
}

/// A column for each function, with a value for each of the rows that `held` has.
fn functions(
    held: &mut Held,
    Over { partition, order }: &Over,
    funcs: &Funcs,
) -> Result<Vec<ArrayRef>> {
    let rows = held.rows();
    let mut partition_columns = Vec::with_capacity(partition.len());
    for expr in partition {
        partition_columns.push(held.eval(expr)?);
    }
    let mut order_columns = Vec::with_capacity(order.len());
    for key in order {
        order_columns.push(held.eval(&key.expr)?);
    }
    let options = |descending, nulls_first| SortOptions {
        descending,
        nulls_first,
    };
    let by_partition = partition_columns
        .iter()
        .map(|column| (column.clone(), options(false, false)));
    let by_order = order_columns.iter().zip(order);
    let by_order =
        by_order.map(|(column, key)| (column.clone(), options(key.descending, key.nulls_first)));
    let sorted = sort_indices(rows, by_partition.chain(by_order), None)?;

    let new_partition = changes(&partition_columns, &sorted)?;
    let order_changes = match order_columns.is_empty() {
        // With no order, no row comes before another: all of a partition are peers.
        true => vec![false; rows],
        false => changes(&order_columns, &sorted)?,
    };
    let by_time = funcs
        .iter()
        .any(|(_, call)| matches!(call.reach, Reach::Time(_)));
    let times = match (order_columns.first(), order.first()) {
        (Some(column), Some(key)) if by_time => {
            times_of(&take(column, &sorted, None)?, key.descending)?
        }
        (None, _) if by_time => {
            return Err(Error::new("internal error: `over` without an order"));
        }
        _ => Vec::new(),
    };
    let workers =
        if partition.is_empty() || funcs.iter().any(|(_, call)| call.ty.dtype == DataType::Str) {
            1
        } else {
            rayon::current_num_threads().div_ceil(funcs.len().max(1))
        };
    let sections = sections(&sorted, &new_partition, &order_changes, times, workers);

    // `sorted[position]` is an input row; `positions[row]` is where that row sorted to.
    let mut positions = vec![0u32; rows];
    for (position, row) in sorted.values().iter().enumerate() {
        positions[*row as usize] = position as u32;
    }
    let positions = UInt32Array::from(positions);

    let mut arguments: Vec<Option<ArrayRef>> = Vec::with_capacity(funcs.len());
    for (at, (_, call)) in funcs.iter().enumerate() {
        let same = funcs[..at]
            .iter()
            .position(|(_, other)| other.arg == call.arg);
        arguments.push(match (&call.arg, same) {
            (_, Some(same)) => arguments[same].clone(),
            (Some(arg), None) => Some(held.eval(arg).map_err(|err| err.at(call.origin))?),
            (None, None) => None,
        });
    }

    // The functions do not depend on each other: each is computed on a core of its own.
    let computed = funcs.par_iter().zip(&arguments);
    let computed = computed.map(|((_, call), argument)| -> Result<ArrayRef> {
        let part = |(sorted, layout): &(UInt32Array, Layout)| {
            crate::stop::check()?;
            compute(call, argument.as_ref(), sorted, layout)
        };
        let computed = if let [only] = &sections[..] {
            part(only)
        } else {
            in_order(sections.par_iter().map(part).collect()).and_then(|arrays| {
                let values = arrays.iter().map(|a| a.as_ref()).collect::<Vec<_>>();
                Ok(concat(&values)?)
            })
        };
        let in_sorted_order = canonical(computed.map_err(|err| err.at(call.origin))?);
        let mut column = take(&in_sorted_order, &positions, None)?;
        if call.ty.dtype == DataType::Date && column.data_type() != &ArrowType::Date32 {
            column = cast(&column, &ArrowType::Date32)?;
        }
        Ok(column)
    });
    in_order(computed.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use biggo_plan::ColType;

    #[test]
    fn large_window_sections_keep_partitions_and_time_peers_intact() {
        let rows = 135_017;
        let starts: Vec<_> = (0..rows).map(|i| i % 1009 == 0).collect();
        let changes: Vec<_> = (0..rows).map(|i| i % 3 == 0).collect();
        let times: Vec<_> = (0..rows).map(|i| (i / 3) as i64).collect();
        let sorted = UInt32Array::from_iter_values((0..rows as u32).rev());
        let argument: ArrayRef = Arc::new(Float64Array::from_iter(
            (0..rows).map(|i| (i % 13 != 0).then_some(i as f64 / 3.0)),
        ));
        let whole = layout(&starts, &changes, times.clone());
        let chunks = sections(&sorted, &starts, &changes, times, 4);
        assert_eq!(chunks.len(), 4);
        for func in [
            WindowFn::Rank,
            WindowFn::CumSum,
            WindowFn::MovingAvg,
            WindowFn::MovingStddev,
        ] {
            let call = WindowCall {
                func,
                arg: None,
                reach: Reach::Time(Expr::literal(
                    Scalar::Duration(9),
                    ColType::required(DataType::Duration),
                )),
                ty: ColType::nullable(DataType::Float),
                origin: Default::default(),
            };
            let full = compute(&call, Some(&argument), &sorted, &whole).unwrap();
            let mut offset = 0;
            for (order, layout) in &chunks {
                let part = compute(&call, Some(&argument), order, layout).unwrap();
                assert_eq!(part.as_ref(), full.slice(offset, part.len()).as_ref());
                offset += part.len();
            }
            assert_eq!(offset, rows);
        }
    }
}
