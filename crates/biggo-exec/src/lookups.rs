//! `recode` and `cut`: a value looked up in a map or in ranges that the program gives, which
//! are the same for every row.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, RecordBatch, StringArray, UInt32Array, new_null_array,
};
use arrow::compute::{concat, interleave, take};
use arrow::datatypes::{DataType as ArrowType, Decimal128Type, Float64Type, Int64Type};
use biggo_plan::{DataType, Expr, ExprKind, Ranges, Scalar};

use crate::convert::{arrow_type, scalars_to_array};
use crate::expr::{Col, eval};
use crate::keys::{Format, Groups, NONE};
use crate::{Error, Result};

/// The value that a map has for each value of the first argument, and for one that it does not
/// have the third, or null. A null is looked for nowhere, and stays one.
pub fn recode(args: &[Expr], dtype: DataType, batch: &RecordBatch) -> Result<Col> {
    let (value, mapping, default) = match args {
        [value, mapping] => (value, mapping, None),
        [value, mapping, default] => (value, mapping, Some(default)),
        _ => return Err(Error::new("internal error: `recode` without its map")),
    };
    let entries: &[(Scalar, Scalar)] = match &mapping.kind {
        ExprKind::Literal(Scalar::Map(entries)) => entries,
        // A map that is not there has nothing for anyone.
        ExprKind::Literal(Scalar::Null) => &[],
        _ => return Err(Error::new("internal error: `recode` without its map")),
    };
    let key = value.ty.dtype;
    let format = Format::new([key])?;
    let mut known = Groups::new(&format);
    // The keys all differ, so that each has the number of its entry.
    let keys = scalars_to_array(entries.iter().map(|(key, _)| key.clone()), key)?;
    known.number(&format.keys(&[keys])?);
    let values = scalars_to_array(entries.iter().map(|(_, value)| value.clone()), dtype)?;

    let value = eval(value, batch)?;
    let found = |array: &ArrayRef| -> Result<Vec<u32>> {
        Ok(known.find(&format.keys(std::slice::from_ref(array))?))
    };
    let default = match default {
        Some(default) => eval(default, batch)?,
        None => {
            return value.map(|array| {
                let entry = found(array)?.into_iter();
                let entry: UInt32Array = entry
                    .map(|entry| (entry != NONE).then_some(entry))
                    .collect();
                Ok(take(&values, &entry, None)?)
            });
        }
    };
    if let Col::Scalar(default) = &default {
        // What stands for all others comes after the entries.
        let values = concat(&[&values, default])?;
        let other = entries.len() as u32;
        return value.map(|array| {
            let entry = found(array)?.into_iter().enumerate();
            let entry = entry.map(|(row, entry)| match entry {
                NONE if array.is_null(row) => None,
                NONE => Some(other),
                entry => Some(entry),
            });
            Ok(take(&values, &entry.collect::<UInt32Array>(), None)?)
        });
    }
    let rows = batch.num_rows();
    let array = value.into_array(rows)?;
    let default = default.into_array(rows)?;
    let nothing = new_null_array(&arrow_type(dtype), 1);
    let sources: Vec<(usize, usize)> = found(&array)?
        .into_iter()
        .enumerate()
        .map(|(row, entry)| match entry {
            NONE if array.is_null(row) => (2, 0),
            NONE => (1, row),
            entry => (0, entry as usize),
        })
        .collect();
    let chosen = interleave(&[&values, &default, &nothing], &sources)?;
    Ok(Col::Array(chosen))
}

/// The name of the range that each number falls in, or null for one that is in none.
pub fn cut(args: &[Expr], batch: &RecordBatch) -> Result<Col> {
    let listed = |arg: Option<&Expr>| match arg.map(|arg| &arg.kind) {
        Some(ExprKind::Literal(Scalar::List(items))) => Some(items.clone()),
        _ => None,
    };
    let (Some(value), Some(edges)) = (args.first(), listed(args.get(1))) else {
        return Err(Error::new("internal error: `cut` without its edges"));
    };
    let labels = listed(args.get(2));
    let ranges = Ranges::new(&edges, labels.as_deref(), value.ty.dtype).map_err(Error::new)?;
    let labels: ArrayRef = Arc::new(StringArray::from_iter_values(
        ranges.labels.iter().map(|label| &**label),
    ));
    eval(value, batch)?.map(|array| {
        let place = |place: Option<usize>| place.map(|place| place as u32);
        let places: UInt32Array = match array.data_type() {
            ArrowType::Int64 => {
                let ints = array.as_primitive::<Int64Type>().iter();
                ints.map(|v| place(ranges.of_int(v?))).collect()
            }
            ArrowType::Decimal128(..) => {
                let decimals = array.as_primitive::<Decimal128Type>().iter();
                decimals.map(|v| place(ranges.of_decimal(v?))).collect()
            }
            _ => {
                let floats = array.as_primitive::<Float64Type>().iter();
                floats.map(|v| place(ranges.of_float(v?))).collect()
            }
        };
        Ok(take(&labels, &places, None)?)
    })
}
