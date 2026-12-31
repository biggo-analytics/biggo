//! Hash aggregation. Batches are aggregated on all cores into partial results, which are then
//! merged; groups come out in the order their first row appears in the input.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, Date32Array, Decimal128Array, Float64Array,
    Int64Array, PrimitiveArray, RecordBatch, StringArray, UInt32Array, new_null_array,
};
use arrow::compute::{cast, take};
use arrow::datatypes::{DataType as ArrowType, Decimal128Type, Float64Type, Int64Type};
use arrow::row::{RowConverter, SortField};
use biggo_plan::{
    AggCall, AggFn, ColType, DataType, Expr, ExprKind, Extra, Origin, Scalar, Schema, scalar,
};
use hashbrown::{DefaultHashBuilder, HashMap, HashSet};
use rayon::prelude::*;

use crate::convert::{arrow_type, batch as make_batch, decimals, scalar_at, scalars_to_array};
use crate::expr::{canonical, eval_array};
use crate::held::Held;
use crate::keys::{Format, Groups};
use crate::ops::slices;
use crate::{BatchIter, Error, Result, in_order};

/// The running state of one aggregate function, one slot per group.
pub enum Acc {
    Count(Vec<i64>),
    /// The sums are kept wider than an int, so that whether a sum overflows depends on the
    /// sum alone, and not on how the rows that make it up were divided among cores.
    SumInt {
        sums: Vec<i128>,
        seen: Vec<bool>,
    },
    SumFloat {
        sums: Vec<f64>,
        seen: Vec<bool>,
    },
    Mean {
        sums: Vec<f64>,
        counts: Vec<u64>,
    },
    /// The mean of ints or decimals, whose sums are exact.
    ExactMean {
        sums: Vec<i128>,
        counts: Vec<u64>,
        decimal: bool,
    },
    /// Count, mean, and sum of squared distances from the mean, kept up to date per value.
    /// The standard deviation and the variance, of a sample or of a population, follow
    /// from them; `func` says which is wanted.
    Stddev {
        func: AggFn,
        counts: Vec<f64>,
        means: Vec<f64>,
        squares: Vec<f64>,
    },
    /// Minimum or maximum of ints, or of dates as their day numbers.
    ExtremeInt {
        best: Vec<i64>,
        seen: Vec<bool>,
        max: bool,
    },
    ExtremeFloat {
        best: Vec<f64>,
        seen: Vec<bool>,
        max: bool,
    },
    ExtremeStr {
        best: Vec<Option<String>>,
        max: bool,
    },
    /// The value in the first or last row of each group.
    Edge {
        values: Vec<Scalar>,
        seen: Vec<bool>,
        last: bool,
    },
    Median(Vec<Vec<f64>>),
    /// The values of each group, of which the one a share of the way up is found at the end.
    Quantile {
        all: Vec<Vec<f64>>,
        share: f64,
    },
    Product {
        products: Vec<f64>,
        seen: Vec<bool>,
    },
    /// The strings of each group, joined as they come.
    Strings {
        texts: Vec<String>,
        seen: Vec<bool>,
        separator: Arc<str>,
    },
    /// The value of one column in the row where another is largest or smallest. `keys` holds
    /// the best of that other column so far, in a form that compares as its values do.
    ArgExtreme {
        keys: Vec<Vec<u8>>,
        values: Vec<Scalar>,
        seen: Vec<bool>,
        max: bool,
        converter: Arc<RowConverter>,
    },
    SumDecimal {
        sums: Vec<i128>,
        seen: Vec<bool>,
    },
    ExtremeDecimal {
        best: Vec<i128>,
        seen: Vec<bool>,
        max: bool,
    },
    /// What relates two columns `x` and `y`: the number of rows where both have a value,
    /// their means, and the sums of products of their distances from the means. Correlation,
    /// covariance, and the least-squares line all follow from these.
    Pair {
        func: AggFn,
        counts: Vec<f64>,
        mean_x: Vec<f64>,
        mean_y: Vec<f64>,
        cross: Vec<f64>,
        square_x: Vec<f64>,
        square_y: Vec<f64>,
    },
    Distinct {
        sets: Vec<HashSet<Box<[u8]>>>,
        converter: Arc<RowConverter>,
    },
    /// The values of each group, as whole numbers, of which the distinct ones are counted at
    /// the end. Gathering them costs less than keeping a set per group, and the counting
    /// then runs on all cores.
    DistinctFixed(Vec<Vec<i64>>),
    /// The values of each group, of which the most frequent is found at the end: as whole
    /// numbers in the order of the values, as `ordered_keys` gives them, or as decimals.
    ModeFixed(Vec<Vec<i64>>),
    ModeDecimal(Vec<Vec<i128>>),
    /// How often each text occurs in a group.
    ModeStr(Vec<HashMap<String, u64>>),
}

/// Whether the values of a type can be told apart by a whole number each.
fn fixed_width(dtype: DataType) -> bool {
    use DataType::*;
    matches!(dtype, Int | Float | Bool | Date | DateTime | Duration)
}

/// A whole number for each value, the same for two values exactly when they are equal.
fn distinct_keys(values: &ArrayRef) -> Result<ArrayRef> {
    Ok(match values.data_type() {
        ArrowType::Int64 => values.clone(),
        ArrowType::Float64 => {
            let floats = values.as_primitive::<Float64Type>();
            // Zero has two signs and "not a number" many bit patterns; each is one value.
            let keys: Int64Array = floats.unary(|value| {
                if value == 0.0 {
                    0
                } else if value.is_nan() {
                    i64::MAX
                } else {
                    value.to_bits() as i64
                }
            });
            Arc::new(keys)
        }
        _ => cast(values, &ArrowType::Int64)?,
    })
}

/// Turns the bits of a float into a whole number that compares as floats do, with "not a
/// number" as the largest, and such a number back into the bits.
fn ordered(bits: i64) -> i64 {
    // Of the negative ones, those with more bits set are the smaller.
    bits ^ ((bits >> 63).cast_unsigned() >> 1).cast_signed()
}

/// A whole number for each value of a type of fixed width, in the order of the values.
fn ordered_keys(values: &ArrayRef) -> Result<ArrayRef> {
    Ok(match values.data_type() {
        ArrowType::Float64 => {
            let floats = values.as_primitive::<Float64Type>();
            let key = |value| ordered(scalar::float_key(value).to_bits().cast_signed());
            Arc::new(floats.unary::<_, Int64Type>(key))
        }
        _ => cast(values, &ArrowType::Int64)?,
    })
}

/// The values that belong to such keys, in a column of the type `dtype`.
fn from_ordered_keys(keys: Int64Array, dtype: DataType) -> Result<ArrayRef> {
    Ok(match dtype {
        DataType::Float => {
            let floats: Float64Array =
                keys.unary(|key| f64::from_bits(ordered(key).cast_unsigned()));
            Arc::new(floats)
        }
        DataType::Date => {
            let days: Date32Array = keys.unary(|days| days as i32);
            Arc::new(days)
        }
        dtype => cast(&keys, &arrow_type(dtype))?,
    })
}

/// The value that occurs most often, and of several such the smallest.
fn most_frequent<T: Ord + Copy>(mut values: Vec<T>) -> Option<T> {
    values.sort_unstable();
    let mut best: Option<(usize, T)> = None;
    for run in values.chunk_by(|a, b| a == b) {
        if best.is_none_or(|(most, _)| run.len() > most) {
            best = Some((run.len(), run[0]));
        }
    }
    best.map(|(_, value)| value)
}

fn overflow() -> Error {
    Error::new("integer overflow")
}

fn decimal_overflow() -> Error {
    Error::new("decimal overflow")
}

/// Calls `f` with the group and value of every non-null element.
fn each_valid<T: ArrowPrimitiveType>(
    values: &PrimitiveArray<T>,
    groups: &[u32],
    mut f: impl FnMut(usize, T::Native),
) {
    let pairs = groups.iter().zip(values.values());
    match values.nulls() {
        None => pairs.for_each(|(&group, &value)| f(group as usize, value)),
        Some(nulls) => {
            for (row, (&group, &value)) in pairs.enumerate() {
                if nulls.is_valid(row) {
                    f(group as usize, value);
                }
            }
        }
    }
}

fn as_floats(values: &ArrayRef) -> Result<ArrayRef> {
    Ok(cast(values, &ArrowType::Float64)?)
}

impl Acc {
    pub fn new(call: &AggCall) -> Result<Acc> {
        let arg = call.arg.as_ref().map(|arg| arg.ty.dtype);
        Ok(match (call.func, arg) {
            (AggFn::Count, _) => Acc::Count(Vec::new()),
            (AggFn::Sum, Some(DataType::Decimal)) => Acc::SumDecimal {
                sums: Vec::new(),
                seen: Vec::new(),
            },
            (AggFn::Corr | AggFn::Cov | AggFn::Slope | AggFn::Intercept, _) => Acc::Pair {
                func: call.func,
                counts: Vec::new(),
                mean_x: Vec::new(),
                mean_y: Vec::new(),
                cross: Vec::new(),
                square_x: Vec::new(),
                square_y: Vec::new(),
            },
            // A duration is summed as its microseconds.
            (AggFn::Sum, Some(DataType::Int | DataType::Duration)) => Acc::SumInt {
                sums: Vec::new(),
                seen: Vec::new(),
            },
            (AggFn::Sum, _) => Acc::SumFloat {
                sums: Vec::new(),
                seen: Vec::new(),
            },
            (AggFn::Mean, Some(dtype @ (DataType::Int | DataType::Decimal))) => Acc::ExactMean {
                sums: Vec::new(),
                counts: Vec::new(),
                decimal: dtype == DataType::Decimal,
            },
            (AggFn::Mean, _) => Acc::Mean {
                sums: Vec::new(),
                counts: Vec::new(),
            },
            (AggFn::Stddev | AggFn::Variance | AggFn::StddevPop | AggFn::VariancePop, _) => {
                Acc::Stddev {
                    func: call.func,
                    counts: Vec::new(),
                    means: Vec::new(),
                    squares: Vec::new(),
                }
            }
            (AggFn::Quantile, _) => {
                let share = match call.arg2.as_ref().map(|share| &share.kind) {
                    Some(ExprKind::Literal(Scalar::Float(share))) => *share,
                    Some(ExprKind::Literal(Scalar::Int(share))) => *share as f64,
                    _ => return Err(Error::new("internal error: `quantile` without a share")),
                };
                if !(0.0..=1.0).contains(&share) {
                    return Err(Error::new(format!(
                        "the share of `quantile` is from 0 to 1, not {share}"
                    )));
                }
                Acc::Quantile {
                    all: Vec::new(),
                    share,
                }
            }
            (AggFn::Product, _) => Acc::Product {
                products: Vec::new(),
                seen: Vec::new(),
            },
            (AggFn::StringAgg, _) => {
                let separator = match call.arg2.as_ref().map(|separator| &separator.kind) {
                    Some(ExprKind::Literal(Scalar::Str(separator))) => separator.clone(),
                    _ => {
                        return Err(Error::new(
                            "internal error: `string_agg` without a separator",
                        ));
                    }
                };
                Acc::Strings {
                    texts: Vec::new(),
                    seen: Vec::new(),
                    separator,
                }
            }
            (AggFn::ArgMax | AggFn::ArgMin, _) => {
                let Some(by) = &call.arg2 else {
                    return Err(Error::new(format!(
                        "internal error: `{}` without a column to go by",
                        call.func.name()
                    )));
                };
                let field = SortField::new(arrow_type(by.ty.dtype));
                Acc::ArgExtreme {
                    keys: Vec::new(),
                    values: Vec::new(),
                    seen: Vec::new(),
                    max: call.func == AggFn::ArgMax,
                    converter: Arc::new(RowConverter::new(vec![field])?),
                }
            }
            (AggFn::Min | AggFn::Max, Some(dtype)) => {
                let max = call.func == AggFn::Max;
                match dtype {
                    DataType::Float => Acc::ExtremeFloat {
                        best: Vec::new(),
                        seen: Vec::new(),
                        max,
                    },
                    DataType::Decimal => Acc::ExtremeDecimal {
                        best: Vec::new(),
                        seen: Vec::new(),
                        max,
                    },
                    DataType::Str => Acc::ExtremeStr {
                        best: Vec::new(),
                        max,
                    },
                    _ => Acc::ExtremeInt {
                        best: Vec::new(),
                        seen: Vec::new(),
                        max,
                    },
                }
            }
            (AggFn::First | AggFn::Last, _) => Acc::Edge {
                values: Vec::new(),
                seen: Vec::new(),
                last: call.func == AggFn::Last,
            },
            (AggFn::Median, _) => Acc::Median(Vec::new()),
            (AggFn::CountDistinct, Some(dtype)) if fixed_width(dtype) => {
                Acc::DistinctFixed(Vec::new())
            }
            (AggFn::Mode, Some(DataType::Decimal)) => Acc::ModeDecimal(Vec::new()),
            (AggFn::Mode, Some(DataType::Str)) => Acc::ModeStr(Vec::new()),
            (AggFn::Mode, Some(_)) => Acc::ModeFixed(Vec::new()),
            (AggFn::CountDistinct, Some(dtype)) => {
                let field = SortField::new(arrow_type(dtype));
                Acc::Distinct {
                    sets: Vec::new(),
                    converter: Arc::new(RowConverter::new(vec![field])?),
                }
            }
            (func, None) => {
                return Err(Error::new(format!(
                    "internal error: `{}` without an argument",
                    func.name()
                )));
            }
        })
    }

    fn resize(&mut self, groups: usize) {
        match self {
            Acc::Count(counts) => counts.resize(groups, 0),
            Acc::SumInt { sums, seen } => {
                sums.resize(groups, 0);
                seen.resize(groups, false);
            }
            Acc::SumFloat { sums, seen } => {
                sums.resize(groups, 0.0);
                seen.resize(groups, false);
            }
            Acc::Mean { sums, counts } => {
                sums.resize(groups, 0.0);
                counts.resize(groups, 0);
            }
            Acc::ExactMean { sums, counts, .. } => {
                sums.resize(groups, 0);
                counts.resize(groups, 0);
            }
            Acc::Stddev {
                counts,
                means,
                squares,
                ..
            } => {
                counts.resize(groups, 0.0);
                means.resize(groups, 0.0);
                squares.resize(groups, 0.0);
            }
            Acc::ExtremeInt { best, seen, .. } => {
                best.resize(groups, 0);
                seen.resize(groups, false);
            }
            Acc::ExtremeFloat { best, seen, .. } => {
                best.resize(groups, 0.0);
                seen.resize(groups, false);
            }
            Acc::ExtremeStr { best, .. } => best.resize(groups, None),
            Acc::Edge { values, seen, .. } => {
                values.resize(groups, Scalar::Null);
                seen.resize(groups, false);
            }
            Acc::Median(values) => values.resize(groups, Vec::new()),
            Acc::Quantile { all, .. } => all.resize(groups, Vec::new()),
            Acc::Product { products, seen } => {
                products.resize(groups, 1.0);
                seen.resize(groups, false);
            }
            Acc::Strings { texts, seen, .. } => {
                texts.resize(groups, String::new());
                seen.resize(groups, false);
            }
            Acc::ArgExtreme {
                keys, values, seen, ..
            } => {
                keys.resize(groups, Vec::new());
                values.resize(groups, Scalar::Null);
                seen.resize(groups, false);
            }
            Acc::SumDecimal { sums, seen } => {
                sums.resize(groups, 0);
                seen.resize(groups, false);
            }
            Acc::ExtremeDecimal { best, seen, .. } => {
                best.resize(groups, 0);
                seen.resize(groups, false);
            }
            Acc::Pair {
                counts,
                mean_x,
                mean_y,
                cross,
                square_x,
                square_y,
                ..
            } => {
                for sums in [counts, mean_x, mean_y, cross, square_x, square_y] {
                    sums.resize(groups, 0.0);
                }
            }
            Acc::Distinct { sets, .. } => sets.resize(groups, HashSet::new()),
            Acc::DistinctFixed(all) | Acc::ModeFixed(all) => all.resize(groups, Vec::new()),
            Acc::ModeDecimal(all) => all.resize(groups, Vec::new()),
            Acc::ModeStr(counts) => counts.resize(groups, HashMap::new()),
        }
    }

    fn reduce_on_device(&mut self, values: &Int64Array) -> bool {
        use crate::gpu::{Reduction, reduce};
        match self {
            Acc::SumInt { sums, seen } => {
                let Some(total) = reduce(values, Reduction::Sum) else {
                    return false;
                };
                sums[0] += total;
                seen[0] = true;
            }
            Acc::ExactMean {
                sums,
                counts,
                decimal: false,
            } => {
                let Some(total) = reduce(values, Reduction::Sum) else {
                    return false;
                };
                sums[0] += total;
                counts[0] += values.len() as u64;
            }
            Acc::ExtremeInt { best, seen, max } => {
                let Some(value) =
                    reduce(values, if *max { Reduction::Max } else { Reduction::Min })
                else {
                    return false;
                };
                let value = value as i64;
                if !seen[0]
                    || (if *max {
                        value > best[0]
                    } else {
                        value < best[0]
                    })
                {
                    best[0] = value;
                    seen[0] = true;
                }
            }
            _ => return false,
        }
        true
    }

    /// Adds the rows of a batch. `groups` gives the group of each row, and `values` the
    /// argument of the aggregate for each row, if it has one.
    pub fn update(
        &mut self,
        values: Option<&ArrayRef>,
        groups: &[u32],
        count: usize,
    ) -> Result<()> {
        self.resize(count);
        let Some(values) = values else {
            let Acc::Count(counts) = self else {
                return Err(Error::new("internal error: aggregate without values"));
            };
            groups.iter().for_each(|&group| counts[group as usize] += 1);
            return Ok(());
        };
        // A single group has no scatter or inter-group dependencies. Preserve
        // wide integer accumulation and keep ordered floating point work on CPU.
        if count == 1
            && values.len() == groups.len()
            && let Some(ints) = values.as_any().downcast_ref::<Int64Array>()
            && self.reduce_on_device(ints)
        {
            return Ok(());
        }
        match self {
            Acc::Count(counts) => {
                for (row, &group) in groups.iter().enumerate() {
                    counts[group as usize] += i64::from(values.is_valid(row));
                }
            }
            Acc::SumInt { sums, seen } => {
                let ints = cast(values, &ArrowType::Int64)?;
                each_valid(ints.as_primitive::<Int64Type>(), groups, |group, value| {
                    sums[group] += i128::from(value);
                    seen[group] = true;
                });
            }
            Acc::SumFloat { sums, seen } => {
                each_valid(
                    values.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        sums[group] += value;
                        seen[group] = true;
                    },
                );
            }
            Acc::Mean { sums, counts } => {
                let floats = as_floats(values)?;
                each_valid(
                    floats.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        sums[group] += value;
                        counts[group] += 1;
                    },
                );
            }
            Acc::Stddev {
                counts,
                means,
                squares,
                ..
            } => {
                let floats = as_floats(values)?;
                each_valid(
                    floats.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        counts[group] += 1.0;
                        let delta = value - means[group];
                        means[group] += delta / counts[group];
                        squares[group] += delta * (value - means[group]);
                    },
                );
            }
            Acc::ExtremeInt { best, seen, max } => {
                let ints = cast(values, &ArrowType::Int64)?;
                each_valid(ints.as_primitive::<Int64Type>(), groups, |group, value| {
                    let better = if *max {
                        value > best[group]
                    } else {
                        value < best[group]
                    };
                    if better || !seen[group] {
                        best[group] = value;
                        seen[group] = true;
                    }
                });
            }
            Acc::ExtremeFloat { best, seen, max } => {
                each_valid(
                    values.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        // "Not a number" compares as the largest, as it sorts; taken as
                        // unordered, it would win or lose by where it stood among the rows.
                        let order = value.total_cmp(&best[group]);
                        let better = if *max { order.is_gt() } else { order.is_lt() };
                        if better || !seen[group] {
                            best[group] = value;
                            seen[group] = true;
                        }
                    },
                );
            }
            Acc::ExtremeStr { best, max } => {
                let strings = values.as_string::<i32>();
                for (row, &group) in groups.iter().enumerate() {
                    if strings.is_null(row) {
                        continue;
                    }
                    let value = strings.value(row);
                    let slot = &mut best[group as usize];
                    let better = match slot.as_deref() {
                        Some(best) => {
                            if *max {
                                value > best
                            } else {
                                value < best
                            }
                        }
                        None => true,
                    };
                    if better {
                        *slot = Some(value.to_string());
                    }
                }
            }
            Acc::Edge {
                values: edge,
                seen,
                last,
            } => {
                // Only one row of each group matters: find it before reading any value.
                const NONE: u32 = u32::MAX;
                let mut chosen = vec![NONE; count];
                for (row, &group) in groups.iter().enumerate() {
                    let slot = &mut chosen[group as usize];
                    if *last || *slot == NONE {
                        *slot = row as u32;
                    }
                }
                for (group, &row) in chosen.iter().enumerate() {
                    if row != NONE && (*last || !seen[group]) {
                        edge[group] = scalar_at(values, row as usize)?;
                        seen[group] = true;
                    }
                }
            }
            Acc::SumDecimal { sums, seen } => {
                let mut overflowed = false;
                each_valid(
                    values.as_primitive::<Decimal128Type>(),
                    groups,
                    |group, value| {
                        let (sum, wrapped) = sums[group].overflowing_add(value);
                        sums[group] = sum;
                        overflowed |= wrapped;
                        seen[group] = true;
                    },
                );
                if overflowed {
                    return Err(decimal_overflow());
                }
            }
            Acc::ExactMean {
                sums,
                counts,
                decimal,
            } => {
                let mut overflowed = false;
                let mut add = |group: usize, value: i128| {
                    let (sum, wrapped) = sums[group].overflowing_add(value);
                    sums[group] = sum;
                    counts[group] += 1;
                    overflowed |= wrapped;
                };
                match decimal {
                    true => each_valid(values.as_primitive::<Decimal128Type>(), groups, add),
                    false => {
                        let ints = values.as_primitive::<Int64Type>();
                        each_valid(ints, groups, |group, value| add(group, value.into()));
                    }
                }
                if overflowed {
                    return Err(decimal_overflow());
                }
            }
            Acc::ExtremeDecimal { best, seen, max } => {
                each_valid(
                    values.as_primitive::<Decimal128Type>(),
                    groups,
                    |group, value| {
                        let better = if *max {
                            value > best[group]
                        } else {
                            value < best[group]
                        };
                        if better || !seen[group] {
                            best[group] = value;
                            seen[group] = true;
                        }
                    },
                );
            }
            Acc::Pair { .. } => {
                return Err(Error::new(
                    "internal error: a pair aggregate needs two columns",
                ));
            }
            Acc::Median(all) | Acc::Quantile { all, .. } => {
                let floats = as_floats(values)?;
                each_valid(
                    floats.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        all[group].push(value);
                    },
                );
            }
            Acc::Product { products, seen } => {
                let floats = as_floats(values)?;
                each_valid(
                    floats.as_primitive::<Float64Type>(),
                    groups,
                    |group, value| {
                        products[group] *= value;
                        seen[group] = true;
                    },
                );
            }
            Acc::Strings {
                texts,
                seen,
                separator,
            } => {
                let strings = values.as_string::<i32>();
                for (row, &group) in groups.iter().enumerate() {
                    if strings.is_null(row) {
                        continue;
                    }
                    let group = group as usize;
                    if seen[group] {
                        texts[group].push_str(separator);
                    }
                    texts[group].push_str(strings.value(row));
                    seen[group] = true;
                }
            }
            Acc::ArgExtreme { .. } => {
                return Err(Error::new(
                    "internal error: an aggregate of two columns was given one",
                ));
            }
            Acc::DistinctFixed(all) => {
                let keys = distinct_keys(values)?;
                each_valid(keys.as_primitive::<Int64Type>(), groups, |group, key| {
                    all[group].push(key);
                });
            }
            Acc::ModeFixed(all) => {
                let keys = ordered_keys(values)?;
                each_valid(keys.as_primitive::<Int64Type>(), groups, |group, key| {
                    all[group].push(key);
                });
            }
            Acc::ModeDecimal(all) => {
                let decimals = values.as_primitive::<Decimal128Type>();
                each_valid(decimals, groups, |group, value| all[group].push(value));
            }
            Acc::ModeStr(counts) => {
                let strings = values.as_string::<i32>();
                for (row, &group) in groups.iter().enumerate() {
                    if strings.is_valid(row) {
                        let counts = &mut counts[group as usize];
                        *counts.entry_ref(strings.value(row)).or_insert(0) += 1;
                    }
                }
            }
            Acc::Distinct { sets, converter } => {
                let rows = converter.convert_columns(std::slice::from_ref(values))?;
                for (row, &group) in groups.iter().enumerate() {
                    if values.is_valid(row) {
                        let key = rows.row(row);
                        let set = &mut sets[group as usize];
                        if !set.contains(key.as_ref()) {
                            set.insert(key.as_ref().into());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Adds the rows of a batch to an aggregate of two columns. For the line through the
    /// points, `first` is `y` and `second` is `x`. Rows that lack either value are skipped.
    fn update_pair(
        &mut self,
        first: &ArrayRef,
        second: &ArrayRef,
        groups: &[u32],
        count: usize,
    ) -> Result<()> {
        self.resize(count);
        if let Acc::ArgExtreme {
            keys,
            values,
            seen,
            max,
            converter,
        } = self
        {
            // `second` is the column to go by. A row where it is null is never the best.
            let by = converter.convert_columns(std::slice::from_ref(second))?;
            for (row, &group) in groups.iter().enumerate() {
                if second.is_null(row) {
                    continue;
                }
                let (group, key) = (group as usize, by.row(row));
                let key = key.as_ref();
                // An equal key does not replace: the first row with the best one is kept.
                let better = match (seen[group], *max) {
                    (false, _) => true,
                    (true, true) => key > keys[group].as_slice(),
                    (true, false) => key < keys[group].as_slice(),
                };
                if better {
                    keys[group].clear();
                    keys[group].extend_from_slice(key);
                    values[group] = scalar_at(first, row)?;
                    seen[group] = true;
                }
            }
            return Ok(());
        }
        let Acc::Pair {
            counts,
            mean_x,
            mean_y,
            cross,
            square_x,
            square_y,
            ..
        } = self
        else {
            return Err(Error::new("internal error: not a pair aggregate"));
        };
        let (ys, xs) = (as_floats(first)?, as_floats(second)?);
        let (ys, xs) = (
            ys.as_primitive::<Float64Type>(),
            xs.as_primitive::<Float64Type>(),
        );
        for (row, &group) in groups.iter().enumerate() {
            if xs.is_null(row) || ys.is_null(row) {
                continue;
            }
            let (group, x, y) = (group as usize, xs.value(row), ys.value(row));
            counts[group] += 1.0;
            let (dx, dy) = (x - mean_x[group], y - mean_y[group]);
            mean_x[group] += dx / counts[group];
            mean_y[group] += dy / counts[group];
            cross[group] += dx * (y - mean_y[group]);
            square_x[group] += dx * (x - mean_x[group]);
            square_y[group] += dy * (y - mean_y[group]);
        }
        Ok(())
    }

    /// Adds the selected groups of `other`, which covers later rows. The mapping
    /// contains just the pairs (source group, destination group) for this partition.
    fn merge(&mut self, other: &Acc, mapping: &[(u32, u32)], count: usize) -> Result<()> {
        self.resize(count);
        let pairs = || {
            mapping
                .iter()
                .map(|&(from, to)| (from as usize, to as usize))
        };
        match (self, other) {
            (Acc::Count(counts), Acc::Count(other)) => {
                pairs().for_each(|(from, to)| counts[to] += other[from]);
            }
            (
                Acc::SumInt { sums, seen },
                Acc::SumInt {
                    sums: other,
                    seen: other_seen,
                },
            ) => {
                for (from, to) in pairs() {
                    sums[to] += other[from];
                    seen[to] |= other_seen[from];
                }
            }
            (
                Acc::SumFloat { sums, seen },
                Acc::SumFloat {
                    sums: other,
                    seen: other_seen,
                },
            ) => {
                for (from, to) in pairs() {
                    sums[to] += other[from];
                    seen[to] |= other_seen[from];
                }
            }
            (
                Acc::Mean { sums, counts },
                Acc::Mean {
                    sums: other,
                    counts: other_counts,
                },
            ) => {
                for (from, to) in pairs() {
                    sums[to] += other[from];
                    counts[to] += other_counts[from];
                }
            }
            (
                Acc::ExactMean { sums, counts, .. },
                Acc::ExactMean {
                    sums: other,
                    counts: other_counts,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let sum = sums[to].checked_add(other[from]);
                    sums[to] = sum.ok_or_else(decimal_overflow)?;
                    counts[to] += other_counts[from];
                }
            }
            (
                Acc::Stddev {
                    counts,
                    means,
                    squares,
                    ..
                },
                Acc::Stddev {
                    counts: other_counts,
                    means: other_means,
                    squares: other_squares,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let (a, b) = (counts[to], other_counts[from]);
                    if b == 0.0 {
                        continue;
                    }
                    let delta = other_means[from] - means[to];
                    squares[to] += other_squares[from] + delta * delta * a * b / (a + b);
                    means[to] += delta * b / (a + b);
                    counts[to] = a + b;
                }
            }
            (
                Acc::ExtremeInt { best, seen, max },
                Acc::ExtremeInt {
                    best: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let value = other[from];
                    let better = if *max {
                        value > best[to]
                    } else {
                        value < best[to]
                    };
                    if other_seen[from] && (better || !seen[to]) {
                        best[to] = value;
                        seen[to] = true;
                    }
                }
            }
            (
                Acc::ExtremeFloat { best, seen, max },
                Acc::ExtremeFloat {
                    best: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let value = other[from];
                    let order = value.total_cmp(&best[to]);
                    let better = if *max { order.is_gt() } else { order.is_lt() };
                    if other_seen[from] && (better || !seen[to]) {
                        best[to] = value;
                        seen[to] = true;
                    }
                }
            }
            (Acc::ExtremeStr { best, max }, Acc::ExtremeStr { best: other, .. }) => {
                for (from, to) in pairs() {
                    let Some(value) = &other[from] else {
                        continue;
                    };
                    let better = match &best[to] {
                        Some(best) => {
                            if *max {
                                value > best
                            } else {
                                value < best
                            }
                        }
                        None => true,
                    };
                    if better {
                        best[to] = Some(value.clone());
                    }
                }
            }
            (
                Acc::Edge { values, seen, last },
                Acc::Edge {
                    values: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    if other_seen[from] && (*last || !seen[to]) {
                        values[to] = other[from].clone();
                        seen[to] = true;
                    }
                }
            }
            (Acc::Median(all), Acc::Median(other))
            | (Acc::Quantile { all, .. }, Acc::Quantile { all: other, .. }) => {
                pairs().for_each(|(from, to)| all[to].extend_from_slice(&other[from]));
            }
            (
                Acc::Product { products, seen },
                Acc::Product {
                    products: other,
                    seen: other_seen,
                },
            ) => {
                for (from, to) in pairs() {
                    products[to] *= other[from];
                    seen[to] |= other_seen[from];
                }
            }
            (
                Acc::Strings {
                    texts,
                    seen,
                    separator,
                },
                Acc::Strings {
                    texts: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                // `other` covers later rows, so its strings go after these.
                for (from, to) in pairs() {
                    if !other_seen[from] {
                        continue;
                    }
                    if seen[to] {
                        texts[to].push_str(separator);
                    }
                    texts[to].push_str(&other[from]);
                    seen[to] = true;
                }
            }
            (
                Acc::ArgExtreme {
                    keys,
                    values,
                    seen,
                    max,
                    ..
                },
                Acc::ArgExtreme {
                    keys: other_keys,
                    values: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    if !other_seen[from] {
                        continue;
                    }
                    let better = match (seen[to], *max) {
                        (false, _) => true,
                        (true, true) => other_keys[from] > keys[to],
                        (true, false) => other_keys[from] < keys[to],
                    };
                    if better {
                        keys[to].clone_from(&other_keys[from]);
                        values[to] = other[from].clone();
                        seen[to] = true;
                    }
                }
            }
            (Acc::Distinct { sets, .. }, Acc::Distinct { sets: other, .. }) => {
                pairs().for_each(|(from, to)| sets[to].extend(other[from].iter().cloned()));
            }
            (Acc::DistinctFixed(all), Acc::DistinctFixed(other))
            | (Acc::ModeFixed(all), Acc::ModeFixed(other)) => {
                pairs().for_each(|(from, to)| all[to].extend_from_slice(&other[from]));
            }
            (Acc::ModeDecimal(all), Acc::ModeDecimal(other)) => {
                pairs().for_each(|(from, to)| all[to].extend_from_slice(&other[from]));
            }
            (Acc::ModeStr(counts), Acc::ModeStr(other)) => {
                for (from, to) in pairs() {
                    for (text, count) in &other[from] {
                        *counts[to].entry_ref(text.as_str()).or_insert(0) += count;
                    }
                }
            }
            (
                Acc::SumDecimal { sums, seen },
                Acc::SumDecimal {
                    sums: other,
                    seen: other_seen,
                },
            ) => {
                for (from, to) in pairs() {
                    let sum = sums[to].checked_add(other[from]);
                    sums[to] = sum.ok_or_else(decimal_overflow)?;
                    seen[to] |= other_seen[from];
                }
            }
            (
                Acc::ExtremeDecimal { best, seen, max },
                Acc::ExtremeDecimal {
                    best: other,
                    seen: other_seen,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let value = other[from];
                    let better = if *max {
                        value > best[to]
                    } else {
                        value < best[to]
                    };
                    if other_seen[from] && (better || !seen[to]) {
                        best[to] = value;
                        seen[to] = true;
                    }
                }
            }
            (
                Acc::Pair {
                    counts,
                    mean_x,
                    mean_y,
                    cross,
                    square_x,
                    square_y,
                    ..
                },
                Acc::Pair {
                    counts: other_counts,
                    mean_x: other_x,
                    mean_y: other_y,
                    cross: other_cross,
                    square_x: other_square_x,
                    square_y: other_square_y,
                    ..
                },
            ) => {
                for (from, to) in pairs() {
                    let (a, b) = (counts[to], other_counts[from]);
                    if b == 0.0 {
                        continue;
                    }
                    let (dx, dy) = (other_x[from] - mean_x[to], other_y[from] - mean_y[to]);
                    let weight = a * b / (a + b);
                    cross[to] += other_cross[from] + dx * dy * weight;
                    square_x[to] += other_square_x[from] + dx * dx * weight;
                    square_y[to] += other_square_y[from] + dy * dy * weight;
                    mean_x[to] += dx * b / (a + b);
                    mean_y[to] += dy * b / (a + b);
                    counts[to] = a + b;
                }
            }
            _ => return Err(Error::new("internal error: mismatched aggregate states")),
        }
        Ok(())
    }

    /// The result for each group. A group with no value to give is null where the result
    /// type allows it; a sum that the type says is never null is 0 there.
    pub fn finish(self, ty: ColType, count: usize) -> Result<ArrayRef> {
        let mut acc = self;
        acc.resize(count);
        let optional = |seen: bool| seen || !ty.nullable;
        Ok(match acc {
            Acc::Count(counts) => Arc::new(Int64Array::from(counts)),
            Acc::SumInt { sums, seen } => {
                let mut narrowed = Vec::with_capacity(sums.len());
                for (sum, seen) in sums.into_iter().zip(seen) {
                    let sum = i64::try_from(sum).map_err(|_| overflow())?;
                    narrowed.push(optional(seen).then_some(sum));
                }
                cast(&Int64Array::from(narrowed), &arrow_type(ty.dtype))?
            }
            Acc::SumFloat { sums, seen } => {
                let sums = sums.into_iter().zip(seen);
                Arc::new(
                    sums.map(|(sum, seen)| optional(seen).then_some(sum))
                        .collect::<Float64Array>(),
                )
            }
            Acc::Mean { sums, counts } => {
                let means = sums.into_iter().zip(counts);
                let means = means.map(|(sum, count)| (count > 0).then_some(sum / count as f64));
                Arc::new(means.collect::<Float64Array>())
            }
            Acc::ExactMean {
                sums,
                counts,
                decimal,
            } => {
                let means = sums.into_iter().zip(counts);
                let means = means.map(|(sum, count)| {
                    (count > 0).then(|| scalar::exact_mean(sum, count, decimal))
                });
                Arc::new(means.collect::<Float64Array>())
            }
            Acc::Stddev {
                func,
                counts,
                squares,
                ..
            } => {
                // A sample of one value has no spread to speak of; a population of one has none.
                let population = matches!(func, AggFn::StddevPop | AggFn::VariancePop);
                let root = matches!(func, AggFn::Stddev | AggFn::StddevPop);
                let spreads = squares.into_iter().zip(counts).map(|(squares, count)| {
                    let divisor = if population { count } else { count - 1.0 };
                    let variance = (divisor > 0.0).then_some(squares / divisor)?;
                    Some(if root { variance.sqrt() } else { variance })
                });
                Arc::new(spreads.collect::<Float64Array>())
            }
            Acc::ExtremeInt { best, seen, .. } => {
                let best = best
                    .into_iter()
                    .zip(seen)
                    .map(|(best, seen)| seen.then_some(best));
                match ty.dtype {
                    DataType::Date => Arc::new(
                        best.map(|days| days.map(|days| days as i32))
                            .collect::<Date32Array>(),
                    ),
                    // Datetimes and durations were compared as their microseconds.
                    dtype => cast(&best.collect::<Int64Array>(), &arrow_type(dtype))?,
                }
            }
            Acc::ExtremeFloat { best, seen, .. } => {
                let best = best
                    .into_iter()
                    .zip(seen)
                    .map(|(best, seen)| seen.then_some(best));
                Arc::new(best.collect::<Float64Array>())
            }
            Acc::ExtremeStr { best, .. } => scalars_to_array(
                best.into_iter()
                    .map(|best| best.map_or(Scalar::Null, |s| Scalar::Str(s.into()))),
                ty.dtype,
            )?,
            Acc::Edge { values, .. } => scalars_to_array(values.into_iter(), ty.dtype)?,
            Acc::SumDecimal { sums, seen } => {
                let sums = sums.into_iter().zip(seen);
                decimals(
                    sums.map(|(sum, seen)| optional(seen).then_some(sum))
                        .collect::<Decimal128Array>(),
                )?
            }
            Acc::ExtremeDecimal { best, seen, .. } => {
                let best = best.into_iter().zip(seen);
                decimals(
                    best.map(|(best, seen)| seen.then_some(best))
                        .collect::<Decimal128Array>(),
                )?
            }
            Acc::Pair {
                func,
                counts,
                mean_x,
                mean_y,
                cross,
                square_x,
                square_y,
            } => {
                let results = (0..count).map(|group| {
                    let (n, cross, square_x) = (counts[group], cross[group], square_x[group]);
                    let value = match func {
                        AggFn::Cov if n >= 2.0 => cross / (n - 1.0),
                        AggFn::Corr if n >= 2.0 => cross / (square_x * square_y[group]).sqrt(),
                        AggFn::Slope if n >= 2.0 => cross / square_x,
                        AggFn::Intercept if n >= 2.0 => {
                            mean_y[group] - cross / square_x * mean_x[group]
                        }
                        _ => f64::NAN,
                    };
                    // No rows, or no spread to divide by: there is no answer.
                    value.is_finite().then_some(value)
                });
                Arc::new(results.collect::<Float64Array>())
            }
            Acc::Median(all) => {
                let medians = all.into_iter().map(|mut values| {
                    values.sort_unstable_by(f64::total_cmp);
                    let middle = values.len() / 2;
                    match values.len() {
                        0 => None,
                        len if len % 2 == 1 => Some(values[middle]),
                        _ => Some((values[middle - 1] + values[middle]) / 2.0),
                    }
                });
                Arc::new(medians.collect::<Float64Array>())
            }
            Acc::Quantile { all, share } => {
                let quantiles = all.into_iter().map(|mut values| {
                    values.sort_unstable_by(f64::total_cmp);
                    // The position a share of the way from the first value to the last,
                    // and between two values in proportion to how far it is past the lower.
                    let position = share * (values.len().checked_sub(1)? as f64);
                    let below = position.floor() as usize;
                    let above = (below + 1).min(values.len() - 1);
                    let past = position - below as f64;
                    Some(values[below] + (values[above] - values[below]) * past)
                });
                Arc::new(quantiles.collect::<Float64Array>())
            }
            Acc::Product { products, seen } => {
                let products = products.into_iter().zip(seen);
                let products: Float64Array = products
                    .map(|(product, seen)| optional(seen).then_some(product))
                    .collect();
                Arc::new(products)
            }
            Acc::Strings { texts, seen, .. } => {
                let bytes: usize = texts.iter().map(String::len).sum();
                if i32::try_from(bytes).is_err() {
                    return Err(Error::new(
                        "the texts that `string_agg` puts together take more than 2 GB",
                    ));
                }
                let texts = texts.into_iter().zip(seen);
                let texts: StringArray = texts.map(|(text, seen)| seen.then_some(text)).collect();
                Arc::new(texts)
            }
            Acc::ArgExtreme { values, .. } => scalars_to_array(values.into_iter(), ty.dtype)?,
            Acc::Distinct { sets, .. } => Arc::new(
                sets.iter()
                    .map(|set| set.len() as i64)
                    .collect::<Int64Array>(),
            ),
            Acc::DistinctFixed(all) => {
                let distinct = |mut keys: Vec<i64>| {
                    keys.sort_unstable();
                    keys.dedup();
                    keys.len() as i64
                };
                let counts: Vec<i64> = all.into_par_iter().map(distinct).collect();
                Arc::new(Int64Array::from(counts))
            }
            Acc::ModeFixed(all) => {
                let modes: Vec<Option<i64>> = all.into_par_iter().map(most_frequent).collect();
                from_ordered_keys(Int64Array::from(modes), ty.dtype)?
            }
            Acc::ModeDecimal(all) => {
                let modes: Vec<Option<i128>> = all.into_par_iter().map(most_frequent).collect();
                decimals(Decimal128Array::from(modes))?
            }
            Acc::ModeStr(counts) => {
                let modes = counts.iter().map(|counts| {
                    let best = counts.iter().reduce(|best, next| {
                        let better = next.1 > best.1 || (next.1 == best.1 && next.0 < best.0);
                        if better { next } else { best }
                    });
                    best.map(|(text, _)| text.as_str())
                });
                Arc::new(modes.collect::<StringArray>())
            }
        })
    }
}

/// Aggregates `values` within the groups given by `groups`, and returns one value per group.
pub fn aggregate_groups(
    call: &AggCall,
    values: Option<&ArrayRef>,
    groups: &[u32],
    count: usize,
) -> Result<ArrayRef> {
    let mut acc = Acc::new(call)?;
    acc.update(values, groups, count)?;
    Ok(canonical(acc.finish(call.ty, count)?))
}

/// Lays an error of an aggregate to the call that asks for it.
fn traced<T>(result: Result<T>, origin: Origin) -> Result<T> {
    result.map_err(|err| err.at(origin))
}

type Named<T> = [(Arc<str>, T)];

/// The groups and aggregate states of some of the input.
struct State {
    /// What the keys look like. Without keys the whole input is one group.
    format: Option<Arc<Format>>,
    groups: Groups,
    /// Where these groups are the totals of others: for each of those, the one it belongs to.
    whole: Vec<u32>,
    /// Each aggregate, and where the program asks for it.
    accs: Vec<(Acc, Origin)>,
}

impl State {
    fn new(format: &Option<Arc<Format>>, aggs: &Named<AggCall>) -> Result<State> {
        let accs = aggs
            .iter()
            .map(|(_, call)| Ok((Acc::new(call)?, call.origin)));
        Ok(State {
            format: format.clone(),
            groups: match format {
                Some(format) => Groups::new(format),
                None => Groups::default(),
            },
            whole: Vec::new(),
            accs: accs.collect::<Result<_>>()?,
        })
    }

    /// The group of each row that has the key in `columns`.
    fn number(&mut self, columns: &[ArrayRef], rows: usize) -> Result<Vec<u32>> {
        match &self.format {
            Some(format) => Ok(self.groups.number(&format.keys(columns)?)),
            None => Ok(vec![0; rows]),
        }
    }

    /// The group of each row, as `number` gives it, where `parts` are the groups of the rows by
    /// more keys. Each of those belongs to one group here, and is looked up only once.
    fn number_parts(&mut self, columns: &[ArrayRef], parts: &[u32]) -> Result<Vec<u32>> {
        let mut known = self.whole.len() as u32;
        let mut new = Vec::new();
        for (row, part) in (0u32..).zip(parts) {
            if *part == known {
                new.push(row);
                known += 1;
            }
        }
        if !new.is_empty() {
            let rows = UInt32Array::from(new);
            let mut firsts = Vec::with_capacity(columns.len());
            for column in columns {
                firsts.push(take(column, &rows, None)?);
            }
            let whole = self.number(&firsts, rows.len())?;
            self.whole.extend(whole);
        }
        Ok(parts
            .iter()
            .map(|part| self.whole[*part as usize])
            .collect())
    }

    fn count(&self) -> usize {
        match self.format {
            Some(_) => self.groups.len(),
            None => 1,
        }
    }

    /// Merges in `ids` from `other`, which covers rows that come after this state's
    /// rows. Returns the ids, in `other`, of the groups that are new here.
    fn merge(&mut self, other: &State, ids: impl Iterator<Item = u32>) -> Result<Vec<u32>> {
        let mut added = Vec::new();
        let mapping: Vec<(u32, u32)> = match self.format {
            Some(_) => ids
                .map(|id| {
                    let known = self.groups.len();
                    let group = self.groups.number_of(&other.groups, id);
                    if group as usize == known {
                        added.push(id);
                    }
                    (id, group)
                })
                .collect(),
            None => vec![(0, 0)],
        };
        let count = self.count();
        for ((acc, origin), (other, _)) in self.accs.iter_mut().zip(&other.accs) {
            traced(acc.merge(other, &mapping, count), *origin)?;
        }
        Ok(added)
    }

    /// The result: one row per group, in group order. A key that the groups are not made by is
    /// null in all of them.
    fn finish(self, aggs: &Named<AggCall>, schema: &Schema) -> Result<RecordBatch> {
        let count = self.count();
        let mut columns: Vec<ArrayRef> = match &self.format {
            Some(format) => self.groups.into_columns(format)?,
            None => Vec::new(),
        };
        let keys = schema.fields.len() - aggs.len();
        for key in &schema.fields[columns.len()..keys] {
            columns.push(new_null_array(&arrow_type(key.ty.dtype), count));
        }
        for ((acc, origin), (_, call)) in self.accs.into_iter().zip(aggs) {
            columns.push(canonical(traced(acc.finish(call.ty, count), origin)?));
        }
        make_batch(schema, columns, count)
    }
}

/// Adds the rows of a batch to its groups, and to the groups by fewer keys that follow.
fn update(
    levels: &mut [State],
    batch: &RecordBatch,
    keys: &Named<Expr>,
    aggs: &Named<AggCall>,
) -> Result<()> {
    let mut columns = Vec::with_capacity(keys.len());
    for (_, key) in keys {
        columns.push(eval_array(key, batch)?);
    }
    let mut groups: Vec<Vec<u32>> = Vec::with_capacity(levels.len());
    for (left_out, level) in levels.iter_mut().enumerate() {
        let columns = &columns[..keys.len() - left_out];
        groups.push(match groups.last() {
            None => level.number(columns, batch.num_rows())?,
            Some(parts) => level.number_parts(columns, parts)?,
        });
    }
    let arguments = |call: &AggCall| -> Result<_> {
        let values = match &call.arg {
            Some(arg) => Some(eval_array(arg, batch)?),
            None => None,
        };
        let second = match &call.arg2 {
            Some(second) if call.func.extra() == Extra::Column => Some(eval_array(second, batch)?),
            _ => None,
        };
        Ok((values, second))
    };
    let apply = |(acc, origin): &mut (Acc, Origin),
                 groups: &[u32],
                 count,
                 (values, second): &(Option<ArrayRef>, Option<ArrayRef>)| {
        let updated = match (values, second) {
            (Some(first), Some(second)) => acc.update_pair(first, second, groups, count),
            _ => acc.update(values.as_ref(), groups, count),
        };
        traced(updated, *origin)
    };
    // For a short input or the last few runs, there may be fewer runs than
    // workers. Independent aggregates can share the immutable group numbers.
    if let [level] = levels
        && aggs.len() > 1
        && batch.num_rows() >= 8192
        && rayon::current_num_threads() > 1
    {
        let count = level.count();
        let updates = level
            .accs
            .par_iter_mut()
            .zip(aggs)
            .map(|(acc, (_, call))| apply(acc, &groups[0], count, &arguments(call)?));
        in_order(updates.collect())?;
    } else {
        for (index, (_, call)) in aggs.iter().enumerate() {
            let values = arguments(call)?;
            for (level, groups) in levels.iter_mut().zip(&groups) {
                let count = level.count();
                apply(&mut level.accs[index], groups, count, &values)?;
            }
        }
    }
    Ok(())
}

/// How many consecutive batches one core aggregates into a partial result.
const RUN: usize = 4;

/// With fewer groups than this in the partial results, merging them one after another is
/// faster than dividing the work.
const PARTITION_MIN: usize = 50_000;

pub fn aggregate(
    mut input: BatchIter,
    keys: &Named<Expr>,
    aggs: &Named<AggCall>,
    totals: bool,
    schema: &Schema,
) -> Result<BatchIter> {
    // The rows are grouped by all of the keys and, with totals, by one less each time, at the
    // end by none. The totals are not those of the groups before them, but of the rows: that is
    // how a float sum, or the first value, is the one that `agg` without the key gives.
    let fewest = if totals { 0 } else { keys.len() };
    let mut formats = Vec::new();
    for count in (fewest..=keys.len()).rev() {
        let types = keys[..count].iter().map(|(_, key)| key.ty.dtype);
        formats.push(match count {
            0 => None,
            _ => Some(Arc::new(Format::new(types)?)),
        });
    }
    // The input is taken a window at a time, so that it is never all in memory at once. Its
    // batches are aggregated in runs, each on its own core. Runs have a fixed size: how the
    // rows are grouped into partial results, and with it the rounding of a floating-point
    // sum, must not depend on the machine.
    let mut runs: Vec<Vec<State>> = formats.iter().map(|_| Vec::new()).collect();
    let window = RUN * rayon::current_num_threads();
    loop {
        let batches: Vec<RecordBatch> = input.by_ref().take(window).collect::<Result<_>>()?;
        if batches.is_empty() {
            break;
        }
        let aggregated = batches.par_chunks(RUN).map(|run| -> Result<Vec<State>> {
            let levels = formats.iter().map(|format| State::new(format, aggs));
            let mut levels = levels.collect::<Result<Vec<_>>>()?;
            for batch in run {
                update(&mut levels, batch, keys, aggs)?;
            }
            Ok(levels)
        });
        for levels in in_order(aggregated.collect())? {
            for (runs, level) in runs.iter_mut().zip(levels) {
                runs.push(level);
            }
        }
    }
    // Of no rows there is no total.
    if totals && runs[0].iter().all(|run| run.groups.is_empty()) {
        runs.truncate(1);
    }
    let mut results = Vec::with_capacity(runs.len());
    for (format, runs) in formats.iter().zip(runs) {
        results.push(merged(&runs, format, aggs, schema)?);
    }
    Ok(match results.len() {
        1 => results.remove(0),
        _ => Box::new(results.into_iter().flatten()),
    })
}

/// The groups of all runs together, in the order in which they first appear.
fn merged(
    runs: &[State],
    format: &Option<Arc<Format>>,
    aggs: &Named<AggCall>,
    schema: &Schema,
) -> Result<BatchIter> {
    let new_state = || State::new(format, aggs);
    let groups: usize = runs.iter().map(|run| run.groups.len()).sum();
    let partitions = rayon::current_num_threads();
    if groups >= PARTITION_MIN && partitions > 1 {
        return merge_partitioned(runs, partitions, &new_state, aggs, schema);
    }
    let mut total = new_state()?;
    for run in runs {
        total.merge(run, 0..run.groups.len() as u32)?;
    }
    Ok(slices(total.finish(aggs, schema)?))
}

/// Merges runs that hold many groups. The groups are divided by a hash of their key, and
/// each part is merged on its own core. A group is still merged from the runs in order, so
/// the result is what merging run after run gives; the rows are then put back in the order
/// in which the groups first appear in the input.
fn merge_partitioned(
    runs: &[State],
    partitions: usize,
    new_state: &(impl Fn() -> Result<State> + Sync),
    aggs: &Named<AggCall>,
    schema: &Schema,
) -> Result<BatchIter> {
    let hasher = DefaultHashBuilder::default();
    // Bucket each group's id once. A worker visits only its own ids, including
    // during each aggregate's merge. Pushing in source order preserves first/last.
    let buckets: Vec<Vec<Vec<u32>>> = runs
        .par_iter()
        .map(|run| {
            let mut buckets = vec![Vec::new(); partitions];
            for id in 0..run.groups.len() as u32 {
                let part = (run.groups.hash(&hasher, id) >> 32) as usize % partitions;
                buckets[part].push(id);
            }
            buckets
        })
        .collect();

    // For each part: its rows, and for each row where its group first appears, as the number
    // of the run and the group's id in that run.
    let merged = (0..partitions)
        .into_par_iter()
        .map(|part| -> Result<(RecordBatch, Vec<u64>)> {
            let mut total = new_state()?;
            let mut first_seen = Vec::new();
            for (index, run) in runs.iter().enumerate() {
                let ids = &buckets[index][part];
                if ids.is_empty() {
                    continue;
                }
                let added = total.merge(run, ids.iter().copied())?;
                first_seen.extend(added.iter().map(|id| (index as u64) << 32 | u64::from(*id)));
            }
            Ok((total.finish(aggs, schema)?, first_seen))
        })
        .collect::<Vec<_>>();
    let merged = in_order(merged)?;

    let mut order: Vec<(u64, u32)> = merged
        .iter()
        .flat_map(|(_, first_seen)| first_seen)
        .zip(0u32..)
        .map(|(first_seen, row)| (*first_seen, row))
        .collect();
    order.par_sort_unstable();
    let rows = UInt32Array::from_iter_values(order.into_iter().map(|(_, row)| row));
    let parts = Held::of(merged.into_iter().map(|(batch, _)| batch).collect())?;
    Ok(parts.in_order_of(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use biggo_plan::Field;

    #[test]
    fn partitioned_merges_keep_group_order_and_float_boundaries() {
        let int = ColType::required(DataType::Int);
        let float = ColType::nullable(DataType::Float);
        let input = Schema::new(vec![Field::new("id", int), Field::new("v", float)]);
        let keys = [(Arc::<str>::from("id"), Expr::column("id", int))];
        let mut fields = vec![Field::new("id", int)];
        let aggs = [
            ("first", AggFn::First),
            ("last", AggFn::Last),
            ("total", AggFn::Sum),
        ]
        .map(|(name, func)| {
            fields.push(Field::new(name, float));
            (
                Arc::<str>::from(name),
                AggCall {
                    func,
                    ty: float,
                    arg: Some(Expr::column("v", float)),
                    arg2: None,
                    origin: Origin::default(),
                },
            )
        });
        let output = Schema::new(fields);
        let batches: Vec<_> = (0..12)
            .map(|batch| {
                // Each key occurs once in each of three consecutive runs.
                let rows = 13_750;
                let values = [1e16, -1e16, 1.0];
                let ids =
                    Int64Array::from_iter_values((0..rows).map(|i| (batch * rows + i) % 55_000));
                let values = Float64Array::from_iter(
                    (0..rows).map(|i| (i % 19 != 0).then_some(values[batch as usize / RUN])),
                );
                make_batch(&input, vec![Arc::new(ids), Arc::new(values)], rows as usize).unwrap()
            })
            .collect();
        let run = |threads| {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let input = Box::new(batches.clone().into_iter().map(Ok));
                aggregate(input, &keys, &aggs, false, &output)
                    .unwrap()
                    .collect::<Result<Vec<_>>>()
                    .unwrap()
            })
        };
        let expected = run(1);
        assert_eq!(expected.iter().map(|b| b.num_rows()).sum::<usize>(), 55_000);
        let totals = expected[0].column(3).as_primitive::<Float64Type>();
        assert!(totals.is_null(0));
        assert_eq!(totals.value(1), 1.0);
        assert_eq!(run(4), expected);
    }
}
