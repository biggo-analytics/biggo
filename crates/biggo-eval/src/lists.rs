//! The functions of lists and maps that need nothing but their arguments.

use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::Arc;

use biggo_plan::{DataType, scalar};
use biggo_types::hir::ListOp;

use crate::value::{Decimal, Key, Map, Record, Value};

/// How two values of one type order. Floats go by `scalar::float_cmp`, as they do in a
/// table, and a null comes after every value.
fn order(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Float(a), Value::Float(b)) => scalar::float_cmp(*a, *b),
        (Value::Int(a), Value::Float(b)) => scalar::float_cmp(*a as f64, *b),
        (Value::Float(a), Value::Int(b)) => scalar::float_cmp(*a, *b as f64),
        (Value::Decimal(a), Value::Decimal(b)) => a.scaled().cmp(&b.scaled()),
        (Value::Str(a), Value::Str(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Date(a), Value::Date(b)) => a.cmp(b),
        (Value::DateTime(a), Value::DateTime(b)) => a.cmp(b),
        (Value::Duration(a), Value::Duration(b)) => a.cmp(b),
        // The checker gives these functions values of one ordered type.
        _ => Ordering::Equal,
    }
}

/// Like `order`, with the largest value first. A null still comes last.
fn order_down(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => order(a, b),
        _ => order(b, a),
    }
}

fn list(value: &Value) -> &[Value] {
    match value {
        Value::List(items) => items,
        other => unreachable!("the checker passes a list here, not {other}"),
    }
}

fn int(value: &Value) -> i64 {
    match value {
        Value::Int(number) => *number,
        other => unreachable!("the checker passes an int here, not {other}"),
    }
}

fn map(value: &Value) -> &Map {
    match value {
        Value::Map(map) => map,
        other => unreachable!("the checker passes a map here, not {other}"),
    }
}

/// The part of a list from `start`, counted from the end when negative, for `length` items.
/// What lies outside the list is left out.
fn slice(items: &[Value], start: i64, length: i64) -> &[Value] {
    let count = items.len() as i64;
    let start = match start < 0 {
        true => count.saturating_add(start).max(0),
        false => start.min(count),
    };
    let end = start.saturating_add(length.max(0)).min(count);
    &items[start as usize..end as usize]
}

/// The exact sum of ints, decimals or durations, as whole numbers, and how many there are.
/// Nulls are left out.
fn exact_sum(items: &[Value]) -> (i128, u64) {
    let (mut total, mut count) = (0i128, 0);
    for item in items {
        let number = match item {
            Value::Int(number) | Value::Duration(number) => i128::from(*number),
            Value::Decimal(number) => number.scaled(),
            _ => continue,
        };
        // A sum that ends at the limit is refused as an overflow in the end.
        total = total.saturating_add(number);
        count += 1;
    }
    (total, count)
}

fn floats(items: &[Value]) -> impl Iterator<Item = f64> {
    items.iter().filter_map(|item| match item {
        Value::Float(number) => Some(*number),
        Value::Int(number) => Some(*number as f64),
        _ => None,
    })
}

/// The sum of values of the type `dtype`. That of no values is the zero of the type.
fn sum(items: &[Value], dtype: DataType) -> Result<Value, String> {
    if dtype == DataType::Float {
        return Ok(Value::Float(floats(items).fold(0.0, |sum, x| sum + x)));
    }
    let (total, _) = exact_sum(items);
    if dtype == DataType::Decimal {
        return match total.unsigned_abs() < 10u128.pow(38) {
            true => Ok(Value::Decimal(Decimal::new(total))),
            false => Err("decimal overflow".into()),
        };
    }
    match (i64::try_from(total), dtype) {
        (Ok(total), DataType::Duration) => Ok(Value::Duration(total)),
        (Ok(total), _) => Ok(Value::Int(total)),
        (Err(_), DataType::Duration) => Err("duration overflow".into()),
        (Err(_), _) => Err("integer overflow".into()),
    }
}

/// The mean of numbers of one type, or null if there are none.
fn mean(items: &[Value]) -> Value {
    let decimal = items.iter().any(|item| matches!(item, Value::Decimal(_)));
    let (total, count) = exact_sum(items);
    let float = items.iter().any(|item| matches!(item, Value::Float(_)));
    if count > 0 && !float {
        return Value::Float(scalar::exact_mean(total, count, decimal));
    }
    let count = floats(items).count();
    let total = floats(items).fold(0.0, |sum, x| sum + x);
    match count {
        0 => Value::Null,
        count => Value::Float(total / count as f64),
    }
}

/// Applies a function to its arguments, which the checker has typed.
pub fn list_op(op: ListOp, mut args: Vec<Value>) -> Result<Value, String> {
    let collected = |items: Vec<Value>| Value::List(items.into());
    Ok(match op {
        ListOp::Sort => {
            let mut items = list(&args[0]).to_vec();
            // The sort is stable, so items that compare equal keep their order.
            match &args[1] {
                Value::Bool(true) => items.sort_by(order_down),
                _ => items.sort_by(order),
            }
            collected(items)
        }
        ListOp::SortBy => {
            let (items, keys) = (list(&args[0]), list(&args[1]));
            let mut positions: Vec<usize> = (0..items.len()).collect();
            positions.sort_by(|a, b| order(&keys[*a], &keys[*b]));
            collected(positions.into_iter().map(|at| items[at].clone()).collect())
        }
        ListOp::Sum(dtype) => sum(list(&args[0]), dtype)?,
        ListOp::Mean => mean(list(&args[0])),
        ListOp::Min | ListOp::Max => {
            let values = list(&args[0])
                .iter()
                .filter(|item| !matches!(item, Value::Null));
            // Of values that compare equal, the first is given.
            let best = values.reduce(|best, value| {
                let better = match op {
                    ListOp::Min => order(value, best).is_lt(),
                    _ => order(value, best).is_gt(),
                };
                if better { value } else { best }
            });
            best.cloned().unwrap_or(Value::Null)
        }
        ListOp::Contains => {
            let found = list(&args[0])
                .iter()
                .any(|item| order(item, &args[1]).is_eq());
            Value::Bool(found)
        }
        ListOp::IndexOf => {
            let at = list(&args[0])
                .iter()
                .position(|item| order(item, &args[1]).is_eq());
            at.map_or(Value::Null, |at| Value::Int(at as i64))
        }
        ListOp::Join => {
            let Value::Str(separator) = &args[1] else {
                unreachable!("the checker passes a string here");
            };
            let parts = list(&args[0]).iter().filter_map(|item| match item {
                Value::Str(text) => Some(&**text),
                _ => None,
            });
            Value::Str(parts.collect::<Vec<&str>>().join(separator).into())
        }
        ListOp::Reverse => collected(list(&args[0]).iter().rev().cloned().collect()),
        ListOp::Distinct => {
            let items = list(&args[0]);
            // The positions in sorted order bring equal items together; of each such run
            // the first to appear is kept, and what is kept stays in its order.
            let mut positions: Vec<usize> = (0..items.len()).collect();
            positions.sort_by(|a, b| order(&items[*a], &items[*b]));
            let mut kept = vec![false; items.len()];
            for (index, at) in positions.iter().enumerate() {
                let repeats = index > 0 && order(&items[positions[index - 1]], &items[*at]).is_eq();
                kept[*at] = !repeats;
            }
            let kept = items.iter().zip(kept).filter(|(_, kept)| *kept);
            collected(kept.map(|(item, _)| item.clone()).collect())
        }
        ListOp::Take => collected(slice(list(&args[0]), 0, int(&args[1])).to_vec()),
        ListOp::Skip => {
            let items = list(&args[0]);
            let skipped = int(&args[1]).clamp(0, items.len() as i64) as usize;
            collected(items[skipped..].to_vec())
        }
        ListOp::Slice => collected(slice(list(&args[0]), int(&args[1]), int(&args[2])).to_vec()),
        ListOp::First => list(&args[0]).first().cloned().unwrap_or(Value::Null),
        ListOp::Last => list(&args[0]).last().cloned().unwrap_or(Value::Null),
        ListOp::Flatten => {
            let inner = list(&args[0])
                .iter()
                .flat_map(|items| list(items).iter().cloned());
            collected(inner.collect())
        }
        ListOp::NotEmpty => Value::Bool(!list(&args[0]).is_empty()),
        ListOp::SameLength => Value::Bool(list(&args[0]).len() == list(&args[1]).len()),
        ListOp::Remove => {
            let gone = Key::from_value(&args[1]);
            let mut rest = Map::default();
            for (key, value) in map(&args[0]).entries() {
                if Some(key) != gone.as_ref() {
                    rest.insert(key.clone(), value.clone());
                }
            }
            Value::Map(Rc::new(rest))
        }
        ListOp::Merge => {
            // The entries of the second map replace those of the first with the same key.
            let (second, first) = (args.pop(), args.pop());
            let (Some(Value::Map(mut merged)), Some(Value::Map(second))) = (first, second) else {
                unreachable!("the checker passes two maps here");
            };
            if !second.is_empty() {
                // This copies the first map only if somebody else still holds it.
                let merged = Rc::make_mut(&mut merged);
                for (key, value) in second.entries() {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Value::Map(merged)
        }
        ListOp::Entries => {
            let names: Arc<[Arc<str>]> = Arc::new(["key".into(), "value".into()]);
            let entries = map(&args[0]).entries().iter().map(|(key, value)| {
                Value::Record(Rc::new(Record {
                    names: names.clone(),
                    values: vec![key.to_value(), value.clone()],
                }))
            });
            collected(entries.collect())
        }
    })
}
