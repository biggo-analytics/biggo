//! Spill hash partitions to anonymous files. Equal keys stay together. An extra
//! ordinal lets the external sorter restore input order, including duplicate joins.
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Seek;
use std::sync::Arc;

use crate::{
    BatchIter, Error, Result, aggregate, convert::arrow_type, expr::eval_array, join, ops,
    scan::BATCH_ROWS, spill, stop, window,
};
use arrow::array::{AsArray, Int64Array, RecordBatch, UInt32Array};
use arrow::compute::{concat_batches, take};
use arrow::datatypes::Int64Type;
use arrow::ipc::{reader::StreamReader, writer::StreamWriter};
use arrow::row::{RowConverter, SortField};
use biggo_plan::{
    AggCall, AggFn, ColType, DataType, Expr, Field, Join, JoinColumn, JoinKind, Schema, SortKey,
    WindowCall,
};

// Fixed fan-out bounds handles. One bucket (including any very hot key) must fit.
const PARTS: usize = 16;
const ORD: &str = "\0ordinal";
const INT: ColType = ColType::required(DataType::Int);
type Named<T> = [(Arc<str>, T)];

enum Input {
    Fits(BatchIter),
    Divide(BatchIter),
}

fn buffered(mut input: BatchIter, limit: usize) -> Result<Input> {
    let mut seen = Vec::new();
    let mut size = 0usize;
    for item in input.by_ref() {
        let b = item?;
        size = size.saturating_add(b.get_array_memory_size());
        seen.push(Ok(b));
        if size > limit {
            return Ok(Input::Divide(Box::new(seen.into_iter().chain(input))));
        }
    }
    Ok(Input::Fits(Box::new(seen.into_iter())))
}

fn io(err: std::io::Error) -> Error {
    Error::new(format!("cannot spill query partitions: {err}"))
}

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Build,
    Group,
    Window,
    Probe,
}

// The upper bits of a window or probe ordinal name the original batch.
// Joins may emit several matches for each probe row, so restoring row order
// alone does not restore where subsequent float aggregations round their sums.
const STRIDE: i64 = 1 << 32;

fn split(input: BatchIter, keys: &[Expr], layout: Layout) -> Result<Vec<BatchIter>> {
    let fields = keys
        .iter()
        .map(|key| SortField::new(arrow_type(key.ty.dtype)))
        .collect();
    let converter = RowConverter::new(fields)?;
    let mut writers: Vec<StreamWriter<File>> = Vec::new();
    let mut offset = 0i64;
    let mut small = 0;
    for item in input {
        stop::check()?;
        let mut b = item?;
        let columns = keys
            .iter()
            .map(|key| eval_array(key, &b))
            .collect::<Result<Vec<_>>>()?;
        let rows = converter.convert_columns(&columns)?;
        let mut indices: [Vec<u32>; PARTS] = std::array::from_fn(|_| Vec::new());
        for (i, row) in rows.iter().enumerate() {
            let mut h = DefaultHasher::new();
            row.as_ref().hash(&mut h);
            indices[h.finish() as usize % PARTS].push(i as u32);
        }
        if layout != Layout::Build {
            // Held::new coalesces adjacent small batches before a window.
            let few = layout == Layout::Window && b.num_rows() < BATCH_ROWS / 4;
            if layout != Layout::Group && (!few || small == 0 || small + b.num_rows() > BATCH_ROWS)
            {
                offset = offset
                    .checked_add(STRIDE - 1)
                    .map(|n| n & !(STRIDE - 1))
                    .ok_or_else(|| Error::new("too many batches to number"))?;
                small = 0;
            }
            if few {
                small += b.num_rows();
            }
            let end = offset
                .checked_add(b.num_rows() as i64)
                .ok_or_else(|| Error::new("too many rows to number"))?;
            let mut fields = b.schema().fields().to_vec();
            fields.push(Arc::new(arrow::datatypes::Field::new(
                ORD,
                arrow_type(DataType::Int),
                false,
            )));
            let mut columns = b.columns().to_vec();
            columns.push(Arc::new(Int64Array::from_iter_values(offset..end)));
            b = RecordBatch::try_new(Arc::new(arrow::datatypes::Schema::new(fields)), columns)?;
            offset = end;
        }
        if writers.is_empty() {
            for _ in 0..PARTS {
                writers.push(StreamWriter::try_new(
                    tempfile::tempfile().map_err(io)?,
                    &b.schema(),
                )?);
            }
        }
        for (writer, idx) in writers.iter_mut().zip(indices) {
            // Even an empty batch counts towards the fixed four-batch runs of float sums.
            if layout != Layout::Group && idx.is_empty() {
                continue;
            }
            let idx = UInt32Array::from(idx);
            let columns = b
                .columns()
                .iter()
                .map(|col| take(col, &idx, None))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            writer.write(&RecordBatch::try_new(b.schema(), columns)?)?;
        }
    }
    if writers.is_empty() {
        return Ok((0..PARTS)
            .map(|_| Box::new(std::iter::empty()) as BatchIter)
            .collect());
    }
    writers
        .into_iter()
        .map(|writer| {
            let mut file = writer.into_inner()?;
            file.rewind().map_err(io)?;
            let reader = StreamReader::try_new(file, None)?;
            Ok(Box::new(reader.map(|b| b.map_err(Error::from))) as BatchIter)
        })
        .collect()
}

fn with_ordinal(schema: &Schema, index: usize) -> Schema {
    let mut result = schema.clone();
    result.fields.insert(index, Field::new(ORD, INT));
    result
}

/// As in the ordinary join, split each probe batch's output into pieces
/// of BATCH_ROWS, ending with its short tail. A sorted batch may contain the
/// tail of one piece and the start of another.
fn original_batches(sorted: BatchIter, index: usize) -> BatchIter {
    let mut sorted = sorted.peekable();
    let mut start = 0;
    let mut next = move || -> Result<Option<RecordBatch>> {
        let mut pieces = Vec::new();
        let mut remaining = BATCH_ROWS;
        let mut group = None;
        while remaining > 0 {
            let batch = match sorted.peek() {
                Some(Ok(batch)) => batch,
                Some(Err(_)) => return sorted.next().transpose(),
                None => break,
            };
            let ordinals = batch.column(index).as_primitive::<Int64Type>().values();
            let number = ordinals[start] / STRIDE;
            if group.is_some_and(|previous| previous != number) {
                break;
            }
            group = Some(number);
            let here = &ordinals[start..];
            let count = here
                .partition_point(|n| n / STRIDE == number)
                .min(remaining);
            pieces.push(batch.slice(start, count));
            start += count;
            remaining -= count;
            if start == batch.num_rows() {
                sorted.next();
                start = 0;
            }
        }
        if pieces.len() <= 1 {
            return Ok(pieces.pop());
        }
        Ok(Some(concat_batches(&pieces[0].schema(), &pieces)?))
    };
    Box::new(std::iter::from_fn(move || next().transpose()))
}

fn restore(
    parts: impl Iterator<Item = Result<BatchIter>> + Send + 'static,
    schema: Schema,
    index: usize,
    layout: Layout,
) -> Result<BatchIter> {
    let rows =
        parts.flat_map(|part| part.unwrap_or_else(|err| Box::new(std::iter::once(Err(err)))));
    let key = SortKey {
        expr: Expr::column(ORD, INT),
        descending: false,
        nulls_first: false,
    };
    let sorted = ops::sort(Box::new(rows), &[key], None, &schema)?;
    let sorted = if layout == Layout::Group {
        sorted
    } else {
        original_batches(sorted, index)
    };
    let keep: Vec<_> = (0..schema.fields.len()).filter(|i| *i != index).collect();
    Ok(Box::new(sorted.map(move |b| Ok(b?.project(&keep)?))))
}

pub fn grouped(
    mut input: BatchIter,
    keys: &Named<Expr>,
    aggs: &Named<AggCall>,
    totals: bool,
    schema: &Schema,
) -> Result<BatchIter> {
    if !keys.is_empty()
        && !totals
        && let Some(limit) = spill::limit()?
    {
        match buffered(input, limit)? {
            Input::Fits(rows) => input = rows,
            Input::Divide(rows) => {
                let exprs = keys.iter().map(|(_, key)| key.clone()).collect::<Vec<_>>();
                let parts = split(rows, &exprs, Layout::Group)?;
                let mut aggs = aggs.to_vec();
                aggs.push((
                    ORD.into(),
                    crate::agg(AggFn::First, Some(Expr::column(ORD, INT)), INT),
                ));
                let index = schema.fields.len();
                let out = with_ordinal(schema, index);
                let layout = out.clone();
                let keys = keys.to_vec();
                return restore(
                    parts
                        .into_iter()
                        .map(move |rows| aggregate::aggregate(rows, &keys, &aggs, false, &layout)),
                    out,
                    index,
                    Layout::Group,
                );
            }
        }
    }
    aggregate::aggregate(input, keys, aggs, totals, schema)
}

pub fn windowed(
    mut input: BatchIter,
    over: &window::Over,
    funcs: &Named<WindowCall>,
    schema: &Schema,
    out: &Arc<Schema>,
) -> Result<BatchIter> {
    if !over.partition.is_empty()
        && let Some(limit) = spill::limit()?
    {
        match buffered(input, limit)? {
            Input::Fits(rows) => input = rows,
            Input::Divide(rows) => {
                let parts = split(rows, &over.partition, Layout::Window)?;
                let index = schema.fields.len();
                let schema = with_ordinal(schema, index);
                let out = with_ordinal(out, index);
                let layout = Arc::new(out.clone());
                let over = over.clone();
                let funcs = funcs.to_vec();
                return restore(
                    parts
                        .into_iter()
                        .map(move |rows| window::window(rows, &over, &funcs, &schema, &layout)),
                    out,
                    index,
                    Layout::Window,
                );
            }
        }
    }
    window::window(input, over, funcs, schema, out)
}

pub fn joined(left: BatchIter, right: BatchIter, plan: &Join) -> Result<BatchIter> {
    if !plan.on.is_empty()
        && plan.kind != JoinKind::Full
        && plan.once.is_none()
        && let Some(limit) = spill::limit()?
    {
        // As in join_few, an empty left input requires no right rows.
        let mut probe = left
            .skip_while(|b| matches!(b, Ok(b) if b.num_rows() == 0))
            .peekable();
        if probe.peek().is_none() {
            return Ok(Box::new(std::iter::empty()));
        }
        let left: BatchIter = Box::new(probe);
        match buffered(right, limit)? {
            Input::Fits(rows) => return join::join(left, rows, plan),
            Input::Divide(rows) => {
                let (l, r): (Vec<_>, Vec<_>) = plan.on.iter().cloned().unzip();
                let right = split(rows, &r, Layout::Build)?;
                let left = split(left, &l, Layout::Probe)?;
                let mut plan = plan.clone();
                let index = plan.schema.fields.len();
                let out = with_ordinal(&plan.schema, index);
                plan.schema = Arc::new(out.clone());
                plan.columns
                    .push((ORD.into(), JoinColumn::Left(ORD.into())));
                return restore(
                    left.into_iter()
                        .zip(right)
                        .map(move |(l, r)| join::join(l, r, &plan)),
                    out,
                    index,
                    Layout::Probe,
                );
            }
        }
    }
    join::join(left, right, plan)
}
