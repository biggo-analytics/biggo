//! Writes tables as text: as CSV, and as JSON with a line for each row. The text goes into a
//! file, to the end of one that is there, or to an output that is open.

use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::Arc;

use arrow::array::{AsArray, Float64Array, RecordBatch, RecordBatchOptions};
use arrow::csv::WriterBuilder;
use arrow::datatypes::{
    DataType as ArrowType, DurationMicrosecondType, Field as ArrowField, Schema as ArrowSchema,
};
use arrow::json::LineDelimitedWriter;
use biggo_plan::{CsvOptions, Plan};
use encoding_rs::{EncoderResult, Encoding};
use rayon::prelude::*;

use crate::csv::{first_row_at, header_names};
use crate::draft::{Draft, Target};
use crate::json::starts_array;
use crate::packed::{Output, Packing};
use crate::scan::Text;
use crate::{Error, Result, convert, execute, expr, optimize, stop};

/// Why rows are not written: the output does not take them, or the query does not give them.
pub enum Unwritten {
    Output(io::Error),
    Query(Error),
}

impl From<Error> for Unwritten {
    fn from(err: Error) -> Self {
        Unwritten::Query(err)
    }
}

impl Unwritten {
    /// The error that a program sees which writes to `target`.
    fn about(self, target: &Target) -> Error {
        match self {
            Unwritten::Output(err) => target.refuse(err),
            Unwritten::Query(err) => err,
        }
    }
}

type Written = std::result::Result<(), Unwritten>;

/// Gives the columns of a batch the form they have in a text file, which is the form the
/// readers take back: a decimal as its digits, a duration as a number of seconds.
pub(crate) fn for_text_file(batch: &RecordBatch) -> Result<RecordBatch> {
    let schema = batch.schema();
    let mut fields = Vec::with_capacity(batch.num_columns());
    let mut columns = Vec::with_capacity(batch.num_columns());
    for (field, column) in schema.fields().iter().zip(batch.columns()) {
        match field.data_type() {
            ArrowType::Decimal128(..) => {
                fields.push(ArrowField::new(field.name(), ArrowType::Utf8, true));
                columns.push(expr::to_strings(column)?);
            }
            ArrowType::Duration(_) => {
                let micros = column.as_primitive::<DurationMicrosecondType>();
                let seconds: Float64Array = micros.unary(|micros| micros as f64 / 1e6);
                fields.push(ArrowField::new(field.name(), ArrowType::Float64, true));
                columns.push(Arc::new(seconds));
            }
            _ => {
                fields.push(field.as_ref().clone());
                columns.push(column.clone());
            }
        }
    }
    let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
    let schema = Arc::new(ArrowSchema::new(fields));
    Ok(RecordBatch::try_new_with_options(
        schema, columns, &options,
    )?)
}

/// Writes what `text` makes of each batch of a query, in order. It is told whether the batch is
/// the first; a query without rows has one that is empty. The texts are made on several cores
/// at once.
fn put(
    plan: &Arc<Plan>,
    output: &mut dyn Write,
    text: impl Fn(&RecordBatch, bool) -> Result<Vec<u8>> + Sync,
) -> Written {
    let mut batches = execute(&optimize(plan))?;
    let mut first = true;
    loop {
        stop::check()?;
        let mut group = Vec::new();
        while group.len() < rayon::current_num_threads()
            && let Some(batch) = batches.next()
        {
            let failed = batch.is_err();
            group.push(batch);
            if failed {
                break;
            }
        }
        if group.is_empty() {
            if first {
                let nothing = RecordBatch::new_empty(convert::arrow_schema(&plan.schema()));
                output
                    .write_all(&text(&nothing, true)?)
                    .map_err(Unwritten::Output)?;
            }
            return Ok(());
        }
        let texts: Vec<Result<Vec<u8>>> = group
            .into_par_iter()
            .enumerate()
            .map(|(index, batch)| text(&batch?, first && index == 0))
            .collect();
        first = false;
        for text in texts {
            output.write_all(&text?).map_err(Unwritten::Output)?;
        }
    }
}

/// The rows of a batch as CSV, after a line with the names of the columns if there is a `header`.
fn csv_text(batch: &RecordBatch, options: CsvOptions, header: bool) -> Result<Vec<u8>> {
    let mut text = Vec::new();
    let builder = WriterBuilder::new()
        .with_header(header)
        .with_delimiter(options.delimiter);
    builder.build(&mut text).write(&for_text_file(batch)?)?;
    let Some(encoding) = options.encoding else {
        return Ok(text);
    };
    encoded(&String::from_utf8_lossy(&text), encoding)
}

fn json_text(batch: &RecordBatch) -> Result<Vec<u8>> {
    let mut writer = LineDelimitedWriter::new(Vec::new());
    writer.write_batches(&[&for_text_file(batch)?])?;
    writer.finish()?;
    Ok(writer.into_inner())
}

/// `text` in `encoding`, which has to have all of its characters.
fn encoded(text: &str, encoding: &'static Encoding) -> Result<Vec<u8>> {
    encode(text, encoding).map_err(|c| {
        let name = encoding.name().to_ascii_lowercase();
        Error::new(format!("{c:?} cannot be written as {name}"))
    })
}

/// `text` in `encoding`, or the first character that the encoding does not have.
fn encode(text: &str, encoding: &'static Encoding) -> std::result::Result<Vec<u8>, char> {
    let mut encoder = encoding.new_encoder();
    let mut bytes = Vec::new();
    let mut rest = text;
    loop {
        let room = encoder.max_buffer_length_from_utf8_without_replacement(rest.len());
        bytes.reserve(room.unwrap_or(rest.len()).max(16));
        let (result, read) =
            encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut bytes, true);
        rest = &rest[read..];
        match result {
            EncoderResult::InputEmpty => return Ok(bytes),
            EncoderResult::OutputFull => {}
            EncoderResult::Unmappable(c) => return Err(c),
        }
    }
}

/// Writes the rows of `plan` to `output` as CSV, after a line with the names of the columns if
/// there is to be a `header`.
pub fn csv_to(
    plan: &Arc<Plan>,
    output: &mut dyn Write,
    options: CsvOptions,
    header: bool,
) -> Written {
    put(plan, output, |batch, first| {
        csv_text(batch, options, header && first)
    })
}

/// Writes one JSON object per row to `output`, a row per line.
pub fn json_to(plan: &Arc<Plan>, output: &mut dyn Write) -> Written {
    put(plan, output, |batch, _| json_text(batch))
}

/// Writes a file, packed if its name says so. It gets its name when it is whole.
fn whole_file(target: &Target, write: impl FnOnce(&mut dyn Write) -> Written) -> Result<()> {
    let refuse = |err: io::Error| target.refuse(err);
    let (file, draft) = Draft::create(target)?;
    let mut output = Output::new(file, &target.path).map_err(refuse)?;
    write(&mut output).map_err(|why| why.about(target))?;
    output.finish().map_err(refuse)?;
    draft.keep()
}

pub fn write_csv(plan: &Arc<Plan>, target: &Target, options: CsvOptions) -> Result<()> {
    whole_file(target, |output| csv_to(plan, output, options, true))
}

pub fn write_json(plan: &Arc<Plan>, target: &Target) -> Result<()> {
    whole_file(target, |output| json_to(plan, output))
}

/// Adds what `write` writes to the end of a file, all of it or nothing. `fits` is given what is in
/// the file, and returns what has to come between that and the rest, unless the rest cannot
/// stand behind it. Returns whether there is such a file: one that is not there, or has nothing in
/// it, is to be written from its start.
fn at_the_end(
    target: &Target,
    fits: impl FnOnce(&[u8]) -> std::result::Result<&'static [u8], String>,
    write: impl FnOnce(&mut dyn Write) -> Written,
) -> Result<bool> {
    let found = std::fs::metadata(&target.path);
    if !found.is_ok_and(|found| found.is_file() && found.len() > 0) {
        return Ok(false);
    }
    let refuse = |why: &str| Error::new(format!("cannot add to {}: {why}", target.shown));
    let between = {
        let text = Text::of(crate::open(&target.path, &target.shown)?, &target.shown)?;
        text.read(&target.shown, |text| {
            if Packing::of(text).is_some() || Packing::named(&target.path).is_some() {
                return Err(refuse(
                    "it is a packed file, which can only be written whole",
                ));
            }
            fits(text).map_err(|why| refuse(&why))
        })?
    };
    let (mut file, draft) = Draft::create(target)?;
    let written = file.write_all(between).map_err(Unwritten::Output);
    let written = written.and_then(|()| write(&mut file));
    written.map_err(|why| why.about(target))?;
    draft.add()?;
    Ok(true)
}

/// What has to come between `text` and a new line after it.
fn line_break(text: &[u8]) -> &'static [u8] {
    match text.ends_with(b"\n") {
        true => b"",
        false => b"\n",
    }
}

/// Writes `text` to `output`, in UTF-8 unless an `encoding` is named.
pub fn text_to(text: &str, output: &mut dyn Write, encoding: Option<&'static Encoding>) -> Written {
    let bytes = match encoding {
        None => Cow::Borrowed(text.as_bytes()),
        Some(encoding) => encoded(text, encoding)?.into(),
    };
    output.write_all(&bytes).map_err(Unwritten::Output)
}

/// Writes a file that holds `text`, or adds that to the end of the file.
pub fn write_text(
    text: &str,
    target: &Target,
    encoding: Option<&'static Encoding>,
    adding: bool,
) -> Result<()> {
    let write = |output: &mut dyn Write| text_to(text, output, encoding);
    match adding && at_the_end(target, |_| Ok(b""), write)? {
        true => Ok(()),
        false => whole_file(target, write),
    }
}

/// Adds the rows of `plan` to a CSV file, which has to have the same columns. The file is
/// written if it is not there.
pub fn add_csv(plan: &Arc<Plan>, target: &Target, options: CsvOptions) -> Result<()> {
    let schema = plan.schema();
    let names: Vec<&str> = schema.fields.iter().map(|field| &*field.name).collect();
    let fits = |text: &[u8]| {
        let header = &text[first_row_at(text, 0, options.delimiter)];
        let header = match options.encoding {
            None => String::from_utf8_lossy(header),
            Some(encoding) => encoding.decode(header).0,
        };
        let there = header_names(header.as_bytes(), options.delimiter);
        if there == names {
            return Ok(line_break(text));
        }
        let mut sorted = (there.clone(), names.clone());
        sorted.0.sort_unstable();
        sorted.1.sort_unstable();
        let advice = match sorted.0 == sorted.1 {
            true => "; `select` puts them in that order",
            false => "",
        };
        Err(format!(
            "its columns are {}, and those of the table are {}{advice}",
            there.join(", "),
            names.join(", ")
        ))
    };
    let rows = |output: &mut dyn Write| csv_to(plan, output, options, false);
    match at_the_end(target, fits, rows)? {
        true => Ok(()),
        false => write_csv(plan, target, options),
    }
}

/// Adds the rows of `plan` to a file with a JSON object on each line.
pub fn add_json(plan: &Arc<Plan>, target: &Target) -> Result<()> {
    let fits = |text: &[u8]| match starts_array(text) {
        true => Err("it holds one array, and not an object on each line".to_string()),
        false => Ok(line_break(text)),
    };
    match at_the_end(target, fits, |output| json_to(plan, output))? {
        true => Ok(()),
        false => write_json(plan, target),
    }
}
