//! External stable merge sort. A run holds at most the requested input bytes or
//! one input batch, whichever is larger. This is a soft budget per sort, not a
//! limit on the process: keys, permutations and merge buffers need space too.

use std::fs::File;
use std::io::{BufReader, Seek};

use arrow::array::RecordBatch;
use arrow::compute::{SortOptions, interleave_record_batch};
use arrow::ipc::reader::StreamReader;
use arrow::ipc::writer::StreamWriter;
use arrow::row::{RowConverter, Rows, SortField};
use biggo_plan::{Schema, SortKey};

use crate::convert::arrow_type;
use crate::expr::eval_array;
use crate::ops::sort_in_memory;
use crate::scan::BATCH_ROWS;
use crate::{BatchIter, Error, Result, stop};

pub(crate) fn limit() -> Result<Option<usize>> {
    std::env::var_os("BIGGO_MEMORY_LIMIT")
        .map(|value| {
            value
                .to_str()
                .and_then(|v| v.parse().ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| Error::new("BIGGO_MEMORY_LIMIT must be a positive number of bytes"))
        })
        .transpose()
}

fn io_error(err: std::io::Error) -> Error {
    Error::new(format!("cannot use a temporary file for the sort: {err}"))
}

/// Anonymous files are removed when the last handle closes, including on
/// cancellation, downstream errors and a consumer dropping the stream early.
fn save(mut batches: impl Iterator<Item = Result<RecordBatch>>) -> Result<File> {
    stop::check()?;
    let first = batches
        .next()
        .transpose()?
        .ok_or_else(|| Error::new("empty sort run"))?;
    let file = tempfile::tempfile().map_err(io_error)?;
    let mut writer = StreamWriter::try_new(file, first.schema_ref())?;
    writer.write(&first)?;
    drop(first);
    for batch in batches {
        stop::check()?;
        writer.write(&batch?)?;
    }
    let mut file = writer.into_inner()?;
    file.rewind().map_err(io_error)?;
    Ok(file)
}

type Reader = StreamReader<BufReader<File>>;

fn read(file: File) -> Result<Reader> {
    Ok(StreamReader::try_new_buffered(file, None)?)
}

struct Cursor {
    reader: Reader,
    batch: RecordBatch,
    values: Rows,
    row: usize,
    done: bool,
}

fn encode(batch: &RecordBatch, keys: &[SortKey], converter: &RowConverter) -> Result<Rows> {
    let values = keys
        .iter()
        .map(|key| eval_array(&key.expr, batch))
        .collect::<Result<Vec<_>>>()?;
    Ok(converter.convert_columns(&values)?)
}

impl Cursor {
    fn new(file: File, keys: &[SortKey], converter: &RowConverter) -> Result<Self> {
        let mut reader = read(file)?;
        let batch = reader
            .next()
            .transpose()?
            .ok_or_else(|| Error::new("empty sort run"))?;
        let values = encode(&batch, keys, converter)?;
        Ok(Self {
            reader,
            batch,
            values,
            row: 0,
            done: false,
        })
    }

    fn advance(&mut self, keys: &[SortKey], converter: &RowConverter) -> Result<()> {
        self.row += 1;
        if self.row == self.batch.num_rows() {
            if let Some(batch) = self.reader.next().transpose()? {
                self.values = encode(&batch, keys, converter)?;
                self.batch = batch;
                self.row = 0;
            } else {
                self.done = true;
            }
        }
        Ok(())
    }
}

/// Always take equal keys from the earlier run first. Re-form full batches so
/// the boundaries that downstream floating point sums see stay the same.
fn merge(left: File, right: File, keys: &[SortKey], fetch: Option<usize>) -> Result<File> {
    let fields = keys.iter().map(|key| {
        let options = SortOptions {
            descending: key.descending,
            nulls_first: key.nulls_first,
        };
        SortField::new_with_options(arrow_type(key.expr.ty.dtype), options)
    });
    let converter = RowConverter::new(fields.collect())?;
    let mut cursors = [
        Cursor::new(left, keys, &converter)?,
        Cursor::new(right, keys, &converter)?,
    ];
    let mut remaining = fetch.unwrap_or(usize::MAX);
    let mut next = || -> Result<Option<RecordBatch>> {
        let mut batches = Vec::new();
        let mut index = [None; 2];
        let mut places = Vec::with_capacity(BATCH_ROWS.min(remaining));
        while places.len() < BATCH_ROWS && remaining > 0 {
            let [left, right] = &cursors;
            if left.done && right.done {
                break;
            }
            let side = usize::from(
                left.done
                    || (!right.done && left.values.row(left.row) > right.values.row(right.row)),
            );
            let cursor = &mut cursors[side];
            let batch = *index[side].get_or_insert_with(|| {
                batches.push(cursor.batch.clone());
                batches.len() - 1
            });
            places.push((batch, cursor.row));
            remaining -= 1;
            cursor.advance(keys, &converter)?;
            if cursor.row == 0 {
                index[side] = None;
            }
        }
        if places.is_empty() {
            return Ok(None);
        }
        let refs = batches.iter().collect::<Vec<_>>();
        Ok(Some(interleave_record_batch(&refs, &places)?))
    };
    save(std::iter::from_fn(|| next().transpose()))
}

pub fn sort(
    input: BatchIter,
    keys: &[SortKey],
    fetch: Option<usize>,
    schema: &Schema,
    budget: usize,
) -> Result<BatchIter> {
    let ordered = |rows: Vec<RecordBatch>| {
        sort_in_memory(Box::new(rows.into_iter().map(Ok)), keys, fetch, schema)
    };
    // Combine neighbouring runs of the same level as they become available.
    // Even if each batch spills, the number of open files stays logarithmic.
    let mut runs: Vec<Option<File>> = Vec::new();
    let mut pending = Vec::new();
    let mut bytes = 0usize;
    for batch in input {
        let batch = batch?;
        if batch.num_rows() == 0 {
            continue;
        }
        let size = batch.get_array_memory_size();
        if !pending.is_empty() && bytes.saturating_add(size) > budget {
            let mut run = save(ordered(std::mem::take(&mut pending))?)?;
            let mut level = 0;
            while level < runs.len() {
                let Some(earlier) = runs[level].take() else {
                    break;
                };
                run = merge(earlier, run, keys, fetch)?;
                level += 1;
            }
            if level == runs.len() {
                runs.push(None);
            }
            runs[level] = Some(run);
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
        pending.push(batch);
    }
    let last = ordered(pending)?;
    if runs.is_empty() {
        return Ok(last);
    }
    let mut result = save(last)?;
    for earlier in runs.into_iter().flatten() {
        result = merge(earlier, result, keys, fetch)?;
    }
    Ok(Box::new(read(result)?.map(|batch| {
        stop::check()?;
        Ok(batch?)
    })))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::array::{Int64Array, StringArray};
    use biggo_plan::{ColType, DataType, Expr, ExprKind, Field};

    use super::*;
    use crate::convert::batch;

    #[test]
    fn spilled_runs_keep_ties_and_batch_boundaries() -> Result<()> {
        let int = ColType::required(DataType::Int);
        let text = ColType::nullable(DataType::Str);
        let schema = Schema::new(vec![
            Field::new("name", text),
            Field::new("value", int),
            Field::new("ordinal", int),
        ]);
        let keys = [
            SortKey {
                expr: Expr::column("name", text),
                descending: true,
                nulls_first: true,
            },
            SortKey {
                expr: Expr::new(ExprKind::Neg(Box::new(Expr::column("value", int))), int),
                descending: false,
                nulls_first: false,
            },
        ];
        let input = || -> BatchIter {
            let schema = schema.clone();
            Box::new((0..11).map(move |run| {
                let len = 7000;
                let rows = run * len..(run + 1) * len;
                let names = [None, Some("abc"), Some("ก"), Some(""), Some("abcdef")];
                let name = StringArray::from_iter(rows.clone().map(|i| names[i % names.len()]));
                let value = Int64Array::from_iter_values(rows.clone().map(|i| (i % 13) as i64));
                let ordinal = Int64Array::from_iter_values(rows.map(|i| i as i64));
                batch(
                    &schema,
                    vec![Arc::new(name), Arc::new(value), Arc::new(ordinal)],
                    len,
                )
            }))
        };
        for fetch in [None, Some(35_000)] {
            let expected =
                sort_in_memory(input(), &keys, fetch, &schema)?.collect::<Result<Vec<_>>>()?;
            let actual = sort(input(), &keys, fetch, &schema, 1)?.collect::<Result<Vec<_>>>()?;
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    fn errors_after_spilling_are_not_lost() -> Result<()> {
        let int = ColType::required(DataType::Int);
        let schema = Schema::new(vec![Field::new("n", int)]);
        let keys = [SortKey {
            expr: Expr::column("n", int),
            descending: false,
            nulls_first: false,
        }];
        let rows = batch(&schema, vec![Arc::new(Int64Array::from(vec![2, 1]))], 2)?;
        let input = [
            Ok(rows.clone()),
            Ok(rows),
            Err(Error::new("last batch failed")),
        ];
        let result = sort(Box::new(input.into_iter()), &keys, None, &schema, 1);
        assert_eq!(result.err(), Some(Error::new("last batch failed")));
        Ok(())
    }
}
