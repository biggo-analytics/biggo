//! Reads files and databases. A file is split into pieces that are decoded on all cores, a
//! few at a time, so that a reader who wants only the first rows does not pay for the rest.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read as _;
use std::ops::{Deref, DerefMut, Range};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, BooleanArray, Decimal128Array,
    DurationMicrosecondArray, Int64Array, RecordBatch, StringArray, TimestampMicrosecondArray,
    new_null_array,
};
use arrow::compute::{CastOptions, and_kleene, cast_with_options, filter_record_batch};
use arrow::datatypes::{
    DataType as ArrowType, Decimal128Type, Float32Type, Float64Type, Int64Type, TimeUnit,
};
use biggo_plan::read::{self, Read, Unread};
use biggo_plan::source::STANDARD;
use biggo_plan::{
    ColType, DataType, Expr, Field, Format, Notes, Quoted, Scalar, Scan, Schema, Spelling, Zone,
    shown_path,
};
use encoding_rs::{Encoding, UTF_8};
use rayon::prelude::*;

use crate::convert::{arrow_type, batch as make_batch, decimals, scalars_to_array};
use crate::expr::{eval_array, to_strings};
use crate::fields::{Bad, Fault, Lost, Notation, Nulls, Plainly, Texts, checked, column};
use crate::guard::guarded;
use crate::mapped::Mapped;
use crate::packed::{Packing, Unpacked, not_packed};
use crate::{BatchIter, Error, Result, csv, json, parts, stdin, stop, written};

/// Rows per batch. Large enough that per-batch overhead is small, small enough that a batch
/// of a few columns stays in the cache.
pub const BATCH_ROWS: usize = 32_768;

/// The size of the pieces a text file is cut into. It does not depend on the number of
/// cores, so that a query sees the same batches, and gives the same result, on every machine.
pub(crate) const PIECE_BYTES: usize = 2 << 20;

pub fn scan(scan: &Scan) -> Result<BatchIter> {
    let mut files = files(scan)?.into_iter();
    // The first file is opened now, and each of the others when the reader gets to it.
    let first = pieces(&files.next().expect("a scan has a file"))?;
    let rest = files.flat_map(|file| {
        pieces(&file).unwrap_or_else(|err| Box::new(std::iter::once(failed(err))))
    });
    Ok(Box::new(ScanIter {
        pieces: Box::new(first.chain(rest)),
        ready: VecDeque::new(),
        error: None,
        remaining: scan.limit,
        // With a limit, the first piece often has every row that is wanted.
        group: if scan.limit.is_some() {
            1
        } else {
            rayon::current_num_threads()
        },
        lost: Unreadable::default(),
        whole: false,
        notes: scan.notes.clone(),
    }))
}

/// The pieces of one file.
fn pieces(scan: &Scan) -> Result<Pieces> {
    let shape = Arc::new(Shape::new(scan));
    let pieces = guarded(&shape.file, || match scan.format {
        Format::Csv => csv::pieces(scan, &shape),
        Format::Parquet => parts::pieces(scan, &shape),
        Format::Json => json::pieces(scan, &shape),
        Format::Sqlite => sqlite_pieces(scan, &shape),
        Format::Excel => crate::excel::pieces(scan, &shape),
        Format::Postgres => crate::database::pieces(scan, &shape),
        Format::Mysql => crate::database::mysql_pieces(scan, &shape),
    })?;
    Ok(Box::new(pieces.map(move |piece| {
        let shape = shape.clone();
        Box::new(move |batches: &mut Batches| guarded(&shape.file, || piece(batches))) as Piece
    })))
}

/// The files that a scan reads, each as a scan of its own: the file at the path, or those that
/// match it as a pattern.
fn files(scan: &Scan) -> Result<Vec<Scan>> {
    let database = matches!(
        scan.format,
        Format::Sqlite | Format::Postgres | Format::Mysql
    );
    let found = match database {
        true => None,
        false => matching(&scan.path, &scan.display_path)?,
    };
    let Some(found) = found else {
        return Ok(vec![scan.clone()]);
    };
    let files = found.into_iter().map(|(path, shown)| Scan {
        path,
        display_path: shown.into(),
        ..scan.clone()
    });
    Ok(files.collect())
}

/// The files that match `path` as a pattern, of which there has to be one. `None` if the path is
/// no pattern.
pub(crate) fn matching(path: &Path, shown: &str) -> Result<Option<Vec<(PathBuf, String)>>> {
    match matches(path, shown)? {
        Some(found) if found.is_empty() => {
            let place = crate::looked_in(path, shown);
            Err(Error::new(format!("no file matches {shown}{place}")))
        }
        found => Ok(found),
    }
}

/// The names of the files that match a pattern, or of the one file that `path` is the path of: as
/// a program writes them, in the order of their names.
pub fn list_files(path: &Path, shown: &str) -> Result<Vec<String>> {
    Ok(match matches(path, shown)? {
        Some(found) => found.into_iter().map(|(_, shown)| shown).collect(),
        None if path.is_file() => vec![shown.to_string()],
        None => Vec::new(),
    })
}

/// The files that match `path` as a pattern, which `*`, `?` or `[` make it unless there is a
/// file of that name, each with what messages call it. They come in the order of their names, so
/// that a query reads them the same way each time. `None` if the path is no pattern.
fn matches(path: &Path, shown: &str) -> Result<Option<Vec<(PathBuf, String)>>> {
    let pattern = path.to_string_lossy();
    if !pattern.contains(['*', '?', '[']) || path.exists() {
        return Ok(None);
    }
    let matches = glob::glob(&pattern).map_err(|err| {
        Error::new(format!(
            "{} is not a pattern for files: {}",
            Quoted(shown),
            err.msg
        ))
    })?;
    // A file is named as the program names the pattern: without the folder of the program.
    let folder = match shown_path(&*pattern).ends_with(shown) {
        true => pattern.len() - shown.len(),
        false => 0,
    };
    let mut found = Vec::new();
    for path in matches {
        let path =
            path.map_err(|err| Error::new(format!("cannot look for {shown}: {}", err.error())))?;
        if path.is_dir() {
            continue;
        }
        let named = match path.to_string_lossy().get(folder..) {
            Some(name) => shown_path(name),
            None => shown_path(&path),
        };
        found.push((path, named));
    }
    Ok(Some(found))
}

/// The text of a file, or of what came in through standard input, in UTF-8 unless an `encoding`
/// is named. A packed file is unpacked, and the mark that some programs put at the start of a
/// text is not a part of it.
pub fn read_text(path: &Path, shown: &str, encoding: Option<&'static Encoding>) -> Result<String> {
    let text = match shown == STANDARD {
        true => Text::Given(stdin::given()?),
        false => Text::of(crate::open(path, shown)?, shown)?,
    };
    let mut text = Arc::new(text);
    if let Some(packing) = Packing::of(&text) {
        text = Arc::new(Text::Held(
            Unpacked::new(&text, packing, shown)?.rest(Vec::new())?,
        ));
    }
    let encoding = encoding.unwrap_or(UTF_8);
    text.read(shown, |text| match encoding.decode(text) {
        (text, _, false) => Ok(text.into_owned()),
        (_, used, true) => Err(Error::new(format!(
            "{shown} is not {} text; if it is in another encoding, name it, as in \
             `encoding = \"tis-620\"`",
            match used == UTF_8 {
                true => "UTF-8".to_string(),
                false => used.name().to_ascii_lowercase(),
            }
        ))),
    })
}

/// What the pieces of a file are decoded into: batches of its rows.
#[derive(Default)]
pub(crate) struct Batches {
    list: Vec<RecordBatch>,
    /// The values that are null because they could not be read.
    pub(crate) lost: Unreadable,
}

impl Deref for Batches {
    type Target = Vec<RecordBatch>;

    fn deref(&self) -> &Vec<RecordBatch> {
        &self.list
    }
}

impl DerefMut for Batches {
    fn deref_mut(&mut self) -> &mut Vec<RecordBatch> {
        &mut self.list
    }
}

/// How many values could not be read, with what a message says of the first.
#[derive(Default)]
pub(crate) struct Unreadable {
    count: usize,
    first: Option<String>,
}

impl Unreadable {
    /// Adds values that come after those that are known.
    pub(crate) fn add(&mut self, count: usize, first: impl FnOnce() -> String) {
        if self.count == 0 && count > 0 {
            self.first = Some(first());
        }
        self.count += count;
    }

    fn join(&mut self, others: Unreadable) {
        self.add(others.count, || others.first.unwrap_or_default());
    }

    /// The note about these values, if there are any. A query that did not want all rows does
    /// not know how many more there are.
    fn note(&self, whole: bool) -> Option<String> {
        let first = self.first.as_ref()?;
        Some(match (whole, self.count) {
            (true, 1) => format!("null stands for a value that could not be read: {first}"),
            (true, count) => {
                format!("null stands for {count} values that could not be read; the first: {first}")
            }
            (false, _) => {
                format!("null stands for values that could not be read; the first: {first}")
            }
        })
    }
}

/// A part of a file that can be decoded independently of the others. It adds its batches to
/// those it is given; after an error, the batches before it are there.
pub(crate) type Piece = Box<dyn FnOnce(&mut Batches) -> Result<()> + Send>;

/// The pieces of a file in order, which are made as they are asked for.
pub(crate) type Pieces = Box<dyn Iterator<Item = Piece> + Send>;

/// Stands for a piece that cannot be read.
pub(crate) fn failed(err: Error) -> Piece {
    Box::new(|_| Err(err))
}

/// What is ready to be handed on.
enum Ready {
    Batch(RecordBatch),
    /// What there is to note of the batches after it, which are those of one piece.
    Lost(Unreadable),
}

struct ScanIter {
    pieces: Pieces,
    ready: VecDeque<Ready>,
    /// The error of a piece, to report once the batches of the pieces before it are given.
    error: Option<Error>,
    remaining: Option<usize>,
    group: usize,
    /// The values that were not read in the pieces that the batches so far are of.
    lost: Unreadable,
    /// Whether every piece has been handed on.
    whole: bool,
    notes: Notes,
}

/// A scan is over when nobody wants more of it, which may be before its end.
impl Drop for ScanIter {
    fn drop(&mut self) {
        if let Some(note) = self.lost.note(self.whole) {
            self.notes.add(note);
        }
    }
}

/// A producer may have to inflate a compressed stream or open another file to
/// prepare each piece. Start decoding earlier pieces while it is doing that.
/// Each job owns one slot, so results and errors retain their source order and
/// the number of resident pieces never exceeds the existing read-ahead bound.
fn decode_group(pieces: &mut Pieces, width: usize) -> Vec<(Batches, Result<()>)> {
    fn decode(piece: Piece) -> (Batches, Result<()>) {
        let mut batches = Batches::default();
        let done = piece(&mut batches);
        (batches, done)
    }
    let Some(first) = pieces.next() else {
        return Vec::new();
    };
    if width == 1 {
        return vec![decode(first)];
    }
    let mut slots: Vec<_> = (0..width).map(|_| (Batches::default(), Ok(()))).collect();
    let count = rayon::scope(|scope| {
        let mut count = 0;
        let source = std::iter::once(first).chain(pieces);
        for (slot, piece) in slots.iter_mut().zip(source) {
            count += 1;
            if count == width {
                *slot = decode(piece);
            } else {
                scope.spawn(move |_| *slot = decode(piece));
            }
            if stop::stopped() {
                break;
            }
        }
        count
    });
    slots.truncate(count);
    slots
}

impl Iterator for ScanIter {
    type Item = Result<RecordBatch>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.remaining == Some(0) {
                return None;
            }
            match self.ready.pop_front() {
                Some(Ready::Batch(mut batch)) => {
                    if let Some(remaining) = &mut self.remaining {
                        batch = batch.slice(0, batch.num_rows().min(*remaining));
                        *remaining -= batch.num_rows();
                    }
                    return Some(Ok(batch));
                }
                Some(Ready::Lost(lost)) => {
                    self.lost.join(lost);
                    continue;
                }
                None => {}
            }
            if let Some(err) = self.error.take() {
                self.lost = Unreadable::default();
                return Some(Err(err));
            }
            if let Err(err) = stop::check() {
                self.pieces = Box::new(std::iter::empty());
                return Some(Err(err));
            }
            let decoded = decode_group(&mut self.pieces, self.group);
            if decoded.is_empty() {
                self.whole = true;
                return None;
            }
            self.group = rayon::current_num_threads();
            for (batches, done) in decoded {
                if batches.lost.count > 0 {
                    self.ready.push_back(Ready::Lost(batches.lost));
                }
                let batches = batches.list.into_iter();
                let filled = batches.filter(|batch| batch.num_rows() > 0);
                self.ready.extend(filled.map(Ready::Batch));
                if let Err(err) = done {
                    self.pieces = Box::new(std::iter::empty());
                    self.error = Some(err);
                    break;
                }
            }
        }
    }
}

/// The rows of a piece of text whose values are not read yet.
pub(crate) struct Cells<'a, T> {
    pub(crate) texts: &'a T,
    /// How many of them are to be read, from the first on.
    pub(crate) count: usize,
    /// In which column of `texts` each column that is read stands.
    pub(crate) places: &'a [usize],
    pub(crate) nulls: Nulls<'a>,
}

/// What a scan makes of the columns it decodes: it checks them against their declared
/// types, drops the rows that fail the scan's filters, and keeps the columns asked for.
pub(crate) struct Shape {
    pub(crate) file: String,
    /// The columns that the program declared.
    declared: Arc<Schema>,
    /// The declared columns that are read from the file: those produced and those the
    /// filters need.
    pub(crate) read: Schema,
    /// The column that holds the name of the file, if it is wanted.
    name: Option<Field>,
    output: Schema,
    /// The conditions that every row has to pass which is given on.
    pub(crate) filters: Vec<Expr>,
    /// The zone by whose clocks to read times with an offset from UTC.
    pub(crate) zone: Option<Zone>,
    /// The forms that numbers and dates have, if they are not the usual ones.
    pub(crate) spelling: Option<Spelling>,
    /// Whether a value that cannot be read is null, where a column can hold one.
    pub(crate) lenient: bool,
    /// Whether the call that reads the source can name the forms of numbers and dates.
    takes_forms: bool,
    limit: Option<usize>,
}

impl Shape {
    fn new(scan: &Scan) -> Self {
        let wanted = |name: &str| {
            !scan.counted && scan.schema.field(name).is_some()
                || scan
                    .filters
                    .iter()
                    .any(|filter| filter.reads_any(|column| column == name))
        };
        let named = |field: &&Field| scan.read.file_column.as_deref() == Some(&*field.name);
        let declared = scan.declared.fields.iter();
        let (name, in_file): (Vec<&Field>, Vec<&Field>) = declared.partition(named);
        let mut read: Vec<Field> = in_file
            .iter()
            .copied()
            .filter(|f| wanted(&f.name))
            .cloned()
            .collect();
        // A Parquet file says how many rows it has. The rows of the others are counted by
        // reading something of them.
        if read.is_empty() && scan.format != Format::Parquet {
            read.extend(in_file.first().copied().cloned());
        }
        Self {
            file: scan.display_path.to_string(),
            declared: scan.declared.clone(),
            read: Schema::new(read),
            name: name.into_iter().find(|f| wanted(&f.name)).cloned(),
            output: (*scan.schema).clone(),
            filters: scan.filters.clone(),
            zone: scan.read.spelling.zone,
            spelling: Some(&scan.read.spelling)
                .filter(|spelling| !spelling.is_plain())
                .cloned(),
            lenient: scan.read.lenient,
            takes_forms: matches!(scan.format, Format::Csv | Format::Json | Format::Excel),
            limit: scan.limit,
        }
    }

    /// The shape of a scan that reads `fields` and gives them on as they are.
    #[cfg(test)]
    pub(crate) fn plain(file: &str, fields: Vec<Field>) -> Self {
        let schema = Schema::new(fields);
        Self {
            file: file.to_string(),
            declared: Arc::new(schema.clone()),
            read: schema.clone(),
            name: None,
            output: schema,
            filters: Vec::new(),
            zone: None,
            spelling: None,
            lenient: false,
            takes_forms: false,
            limit: None,
        }
    }

    /// The most rows that are wanted of any piece. A row after them is not looked at, so
    /// that `take(5)` does not fail for what is in the sixth. With a condition on the rows
    /// it is not known how many it takes to find as many as are wanted.
    pub(crate) fn most(&self) -> usize {
        self.limit
            .filter(|_| self.filters.is_empty())
            .unwrap_or(usize::MAX)
    }

    /// The message for a value of `field` that cannot stand there, with what may mend it. `kind`
    /// is what the source calls a column.
    pub(crate) fn told(&self, fault: &Fault, field: &Field, kind: &str) -> String {
        let hint = match fault {
            Fault::Unread(text, why) if self.takes_forms => self.hint(text, *why, field),
            _ => String::new(),
        };
        format!("{}{hint}", fault.message(field, kind))
    }

    /// The option of the call that has a value read which is written in another way than usual.
    fn hint(&self, text: &str, why: Unread, field: &Field) -> String {
        let dtype = field.ty.dtype;
        if self.lenient && !field.ty.nullable {
            return format!(
                "; `on_error = \"null\"` makes null of it if the column is declared `{}?`",
                dtype.name()
            );
        }
        // A string of JSON comes with its quotes.
        let bare = text
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'));
        let text = bare.unwrap_or(text);
        let known = self.spelling.as_ref().and_then(|known| known.decimal);
        let option = match dtype {
            _ if why != Unread::Form => None,
            DataType::Int | DataType::Float | DataType::Decimal => match known {
                None => written::number_option(text),
                Some(_) => None,
            },
            DataType::Date | DataType::DateTime => written::date_option(text, dtype),
            _ => None,
        };
        option.map_or(String::new(), |option| {
            format!("; if the file writes them like this, say so with {option}")
        })
    }

    /// The column of that name which the program declared.
    pub(crate) fn declares(&self, name: &str) -> Option<&Field> {
        self.declared.field(name)
    }

    /// Reads the values of `cells`. At one that cannot be read it stops after the rows before
    /// that one, and returns the row, which column it is in, and what it is. Of the values that
    /// are null because they cannot be read, `told` says what a message does.
    pub(crate) fn rows<T: Texts + Sync, N: Notation + Sync>(
        &self,
        cells: &Cells<T>,
        notation: &N,
        batches: &mut Batches,
        told: impl Fn(usize, usize, Fault) -> String,
    ) -> Result<Option<(usize, usize, Fault)>> {
        let &Cells {
            texts,
            count,
            places,
            nulls,
        } = cells;
        for start in (0..count).step_by(BATCH_ROWS) {
            stop::check()?;
            let mut rows = start..(start + BATCH_ROWS).min(count);
            // One piece can occupy the entire scan, especially with a limit or
            // a server cursor. Let idle workers convert its columns too. Retain
            // the serial path for small batches and for exact error positions.
            if rows.len() >= 4096 && places.len() >= 2 && rayon::current_num_threads() > 1 {
                let decoded: std::result::Result<Vec<_>, Bad> = self
                    .read
                    .fields
                    .par_iter()
                    .zip(places)
                    .map(|(field, &place)| {
                        let mut unread = Lost::default();
                        let lost = self.lenient.then_some(&mut unread);
                        let array =
                            column(texts, rows.clone(), place, field, nulls, notation, lost)?;
                        Ok((array, unread))
                    })
                    .collect();
                if let Ok(decoded) = decoded {
                    let mut first: Option<(usize, usize, Fault)> = None;
                    let mut count = 0;
                    let columns = decoded
                        .into_iter()
                        .enumerate()
                        .map(|(index, (array, unread))| {
                            count += unread.count;
                            if let Some((row, fault)) = unread.first
                                && first.as_ref().is_none_or(|(before, ..)| row < *before)
                            {
                                first = Some((row, index, fault));
                            }
                            array
                        })
                        .collect();
                    batches.push(self.finish(columns, rows.len())?);
                    if let Some((row, index, fault)) = first {
                        batches.lost.add(count, || told(row, index, fault));
                    }
                    continue;
                }
            }
            let mut wrong = None;
            let mut columns: Vec<ArrayRef> = Vec::with_capacity(places.len());
            let (mut lost, mut first): (usize, Option<(usize, usize, Fault)>) = (0, None);
            for (index, (field, &place)) in self.read.fields.iter().zip(places).enumerate() {
                let mut unread = Lost::default();
                let mut read = |rows: Range<usize>| -> std::result::Result<ArrayRef, Bad> {
                    let unread = self.lenient.then_some(&mut unread);
                    column(texts, rows, place, field, nulls, notation, unread)
                };
                columns.push(match read(rows.clone()) {
                    Ok(values) => values,
                    // Only the rows before this one count now, in every column.
                    Err((row, fault)) => {
                        rows.end = row;
                        wrong = Some((row, index, fault));
                        read(rows.clone()).expect("the rows before the first fault have none")
                    }
                });
                lost += unread.count;
                if let Some((row, fault)) = unread.first
                    && first.as_ref().is_none_or(|(before, ..)| row < *before)
                {
                    first = Some((row, index, fault));
                }
            }
            for column in &mut columns {
                *column = column.slice(0, rows.len());
            }
            if !rows.is_empty() {
                batches.push(self.finish(columns, rows.len())?);
            }
            if wrong.is_some() {
                return Ok(wrong);
            }
            if let Some((row, index, fault)) = first {
                batches.lost.add(lost, || told(row, index, fault));
            }
        }
        Ok(None)
    }

    /// A column as the file has it, once it is clear that it has no missing values if it is
    /// declared to have none.
    pub(crate) fn checked(&self, field: &Field, column: ArrayRef) -> Result<ArrayRef> {
        if column.null_count() > 0 && !field.ty.nullable {
            return Err(Error::new(format!(
                "column `{0}` of {1} has missing values, but is declared `{2}`; \
                 declare it `{2}?`",
                field.name,
                self.file,
                field.ty.dtype.name()
            )));
        }
        // A file can hold negative zero and any "not a number"; a column holds one of each.
        Ok(crate::expr::canonical(column))
    }

    /// Turns decoded columns, which are those of `read` in order and in type, into output.
    pub(crate) fn finish(&self, decoded: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
        let fields: Vec<&Field> = self.read.fields.iter().collect();
        let (batch, wanted) = self.tested(&fields, decoded, rows, false)?;
        let columns = &batch.columns()[..fields.len()];
        let output = self.output(&[(&fields, columns)], batch.num_rows())?;
        Ok(match wanted {
            Some(wanted) => filter_record_batch(&output, &wanted)?,
            None => output,
        })
    }

    /// The rows that pass the conditions, which read no other column of the file than
    /// `fields`: the values of these columns, and the places the rows have in the batch.
    pub(crate) fn passing(
        &self,
        fields: &[&Field],
        decoded: Vec<ArrayRef>,
        rows: usize,
    ) -> Result<(Vec<ArrayRef>, Int64Array)> {
        let (mut batch, wanted) = self.tested(fields, decoded, rows, true)?;
        if let Some(wanted) = wanted {
            batch = filter_record_batch(&batch, &wanted)?;
        }
        let places = batch.column(batch.num_columns() - 1);
        let places = places.as_primitive::<Int64Type>().clone();
        Ok((batch.columns()[..fields.len()].to_vec(), places))
    }

    /// Puts the decoded columns `fields` to the conditions. Returns a batch with these columns,
    /// from which some rows may be gone, and which of its rows pass; all, if that is `None`.
    /// Where the rows are `placed`, its last column has the place of each.
    fn tested(
        &self,
        fields: &[&Field],
        decoded: Vec<ArrayRef>,
        rows: usize,
        placed: bool,
    ) -> Result<(RecordBatch, Option<BooleanArray>)> {
        let mut schema: Vec<Field> = Vec::with_capacity(fields.len() + 2);
        let mut columns = Vec::with_capacity(fields.len() + 2);
        for (field, column) in fields.iter().zip(decoded) {
            schema.push((*field).clone());
            columns.push(self.checked(field, column)?);
        }
        if let Some(name) = &self.name {
            schema.push(name.clone());
            columns.push(self.file_name(rows));
        }
        if placed {
            // No column of a table has an empty name.
            schema.push(Field::new("", ColType::required(DataType::Int)));
            columns.push(Arc::new(Int64Array::from_iter_values(0..rows as i64)));
        }
        // A Parquet predicate on encoded text needs the physical types until the filter
        // has been applied. Only columns that reach the output need to be expanded.
        let encoded = columns
            .iter()
            .any(|column| matches!(column.data_type(), ArrowType::Dictionary(..)));
        let mut batch = if encoded {
            let names = schema.iter().map(|field| &*field.name);
            RecordBatch::try_from_iter(names.zip(columns))?
        } else {
            make_batch(&Schema::new(schema), columns, rows)?
        };
        // Which rows of the batch are wanted. To take them out of every column costs more than
        // a cheap condition for all rows, so it is put off for as long as it can be: at best
        // it is done once, for the columns that are still needed.
        let mut wanted: Option<BooleanArray> = None;
        for filter in &self.filters {
            // A condition that can stop the program must not meet a row that one before it
            // drops, and one that takes long should not.
            if (filter.can_fail() || filter.calls_a_function())
                && let Some(wanted) = wanted.take()
            {
                batch = filter_record_batch(&batch, &wanted)?;
            }
            let keep = eval_array(filter, &batch)?.as_boolean().clone();
            wanted = Some(match wanted {
                Some(wanted) => and_kleene(&wanted, &keep)?,
                None => keep,
            });
        }
        if encoded && let Some(keep) = wanted.take() {
            batch = filter_record_batch(&batch, &keep)?;
        }
        Ok((batch, wanted))
    }

    fn file_name(&self, rows: usize) -> ArrayRef {
        let names: StringArray = std::iter::repeat_n(Some(self.file.as_str()), rows).collect();
        Arc::new(names)
    }

    /// A batch of the columns that are asked for, out of those in `parts`.
    pub(crate) fn output(
        &self,
        parts: &[(&[&Field], &[ArrayRef])],
        rows: usize,
    ) -> Result<RecordBatch> {
        let columns = self.output.fields.iter().map(|field| {
            let mut found = parts.iter().filter_map(|(fields, columns)| {
                let place = fields.iter().position(|other| other.name == field.name)?;
                Some(columns[place].clone())
            });
            match found.next() {
                Some(column) => column,
                None if self
                    .name
                    .as_ref()
                    .is_some_and(|name| name.name == field.name) =>
                {
                    self.file_name(rows)
                }
                // Only the rows are counted.
                None => new_null_array(&arrow_type(field.ty.dtype), rows),
            }
        });
        let columns = columns.map(|column| match column.data_type() {
            ArrowType::Dictionary(..) => arrow::compute::cast(&column, &ArrowType::Utf8),
            _ => Ok(column),
        });
        make_batch(
            &self.output,
            columns.collect::<std::result::Result<_, _>>()?,
            rows,
        )
    }

    /// Where each column that is read stands among those named `available`.
    pub(crate) fn places(&self, available: &[String]) -> Result<Vec<usize>> {
        let place = |field: &Field| {
            let place = available.iter().position(|name| *name == *field.name);
            place.ok_or_else(|| self.missing_column(&field.name, available))
        };
        self.read.fields.iter().map(place).collect()
    }

    pub(crate) fn missing_column(&self, name: &str, available: &[String]) -> Error {
        Error::new(format!(
            "{} has no column `{name}`; its columns are {}",
            self.file,
            available.join(", ")
        ))
    }
}

/// Rows that a source gives a value at a time, on their way into batches.
pub(crate) struct Gathered<'s> {
    shape: &'s Shape,
    /// The values of each column that is read, and how many rows of them there are.
    columns: Vec<Vec<Scalar>>,
    rows: usize,
    /// The rows that are still wanted.
    left: usize,
}

impl<'s> Gathered<'s> {
    pub(crate) fn new(shape: &'s Shape) -> Self {
        Gathered {
            shape,
            columns: vec![Vec::new(); shape.read.fields.len()],
            rows: 0,
            left: shape.most(),
        }
    }

    pub(crate) fn wants_more(&self) -> bool {
        self.left > 0
    }

    /// Adds a row, for which `value` gives the value of each column that is read. If one of
    /// them is an error, the rows before this one are handed on first.
    pub(crate) fn row(
        &mut self,
        batches: &mut Batches,
        mut value: impl FnMut(usize, &Field) -> Result<Scalar>,
    ) -> Result<()> {
        for (index, field) in self.shape.read.fields.iter().enumerate() {
            match value(index, field) {
                Ok(value) => self.columns[index].push(value),
                Err(err) => {
                    self.flush(batches)?;
                    return Err(err);
                }
            }
        }
        self.rows += 1;
        self.left -= 1;
        match self.rows == BATCH_ROWS {
            true => self.flush(batches),
            false => Ok(()),
        }
    }

    /// Makes a batch of the rows that no batch has yet.
    pub(crate) fn flush(&mut self, batches: &mut Batches) -> Result<()> {
        let rows = std::mem::take(&mut self.rows);
        if rows == 0 {
            return Ok(());
        }
        stop::check()?;
        let columns = self.shape.read.fields.iter().zip(&mut self.columns);
        let arrays = columns.map(|(field, values)| {
            // A row that was not finished may have left a value.
            let values = std::mem::take(values).into_iter().take(rows);
            scalars_to_array(values, field.ty.dtype)
        });
        let arrays: Result<Vec<ArrayRef>> = arrays.collect();
        batches.push(self.shape.finish(arrays?, rows)?);
        Ok(())
    }
}

pub(crate) fn open(scan: &Scan) -> Result<File> {
    crate::open(&scan.path, &scan.display_path)
}

/// The bytes of a file: the file itself, mapped into memory, or a copy. Or what was given to
/// the program through standard input.
pub(crate) enum Text {
    Mapped(Box<Mapped>),
    Held(Vec<u8>),
    Given(&'static [u8]),
}

impl Text {
    pub(crate) fn open(scan: &Scan) -> Result<Text> {
        match scan.path == Path::new(STANDARD) {
            true => Ok(Text::Given(stdin::given()?)),
            false => Text::of(open(scan)?, &scan.display_path),
        }
    }

    /// The text of an open file, which messages call `shown`.
    pub(crate) fn of(mut file: File, shown: &str) -> Result<Text> {
        let fail = |err| Error::new(format!("cannot read {shown}: {err}"));
        // Something that is no file on a disk, such as a pipe, has no length, and can only
        // be read from its start to its end. So has a file that a system makes up as it is
        // read, which is said to be empty.
        let known = file.metadata().map_err(fail)?;
        if known.is_file()
            && known.len() > 0
            && let Some(mapped) = Mapped::of(&file, known).map_err(fail)?
        {
            return Ok(Text::Mapped(Box::new(mapped)));
        }
        let mut held = Vec::new();
        file.read_to_end(&mut held).map_err(fail)?;
        Ok(Text::Held(held))
    }

    /// What `read` makes of the text of the file that messages call `shown`. If the file
    /// changes meanwhile, that is worth nothing, and so is an error about what is in it.
    pub(crate) fn read<T>(&self, shown: &str, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
        let made = guarded(shown, || read(self));
        match self.changed() {
            true => Err(changed(shown)),
            false => made,
        }
    }

    /// Whether another program wrote to the file since it was opened.
    pub(crate) fn changed(&self) -> bool {
        matches!(self, Text::Mapped(data) if data.changed())
    }
}

/// What to say of a file that another program wrote to while it was read.
pub(crate) fn changed(shown: &str) -> Error {
    Error::new(format!(
        "another program changed {shown} while it was being read"
    ))
}

/// A piece that reads `text`, the text of `file`.
pub(crate) fn reading(
    text: &Arc<Text>,
    file: &str,
    piece: impl FnOnce(&mut Batches) -> Result<()> + Send + 'static,
) -> Piece {
    let (text, file) = (text.clone(), file.to_string());
    Box::new(move |batches| watched(&file, || text.changed(), batches, piece))
}

/// Runs `piece`, which reads a part of `file`. What it makes of it only counts if `written`
/// does not say afterwards that another program wrote to the file meanwhile.
pub(crate) fn watched(
    file: &str,
    written: impl FnOnce() -> bool,
    batches: &mut Batches,
    piece: impl FnOnce(&mut Batches) -> Result<()>,
) -> Result<()> {
    let before = batches.len();
    let done = guarded(file, || piece(batches));
    if written() {
        batches.truncate(before);
        batches.lost = Unreadable::default();
        return Err(changed(file));
    }
    done
}

impl Deref for Text {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Text::Mapped(data) => data,
            Text::Held(data) => data,
            Text::Given(data) => data,
        }
    }
}

fn cast(column: &ArrayRef, to: &ArrowType) -> std::result::Result<ArrayRef, Unread> {
    let options = CastOptions {
        safe: false,
        ..CastOptions::default()
    };
    cast_with_options(column, to, &options).map_err(|_| Unread::Range)
}

/// Reads each value of a column with `read`. The error has the first value that has no
/// equal of the wanted type.
fn each<P: ArrowPrimitiveType, V>(
    column: &ArrayRef,
    read: impl Fn(P::Native) -> Read<V>,
) -> std::result::Result<Vec<Option<V>>, (usize, Unread)> {
    let values = column.as_primitive::<P>().iter().enumerate();
    values
        .map(|(row, value)| value.map(&read).transpose().map_err(|why| (row, why)))
        .collect()
}

/// Turns a column as a typed file holds it into one of the type of `field`. A value has to
/// be the same in both types: a fraction is not cut off to make an int of a float. `None` if
/// values of the one type are not values of the other.
pub(crate) fn declared(
    column: &ArrayRef,
    field: &Field,
    zone: Option<Zone>,
) -> std::result::Result<Option<ArrayRef>, Fault> {
    use ArrowType::*;
    let wanted = arrow_type(field.ty.dtype);
    let from = column.data_type();
    if *from == wanted {
        return Ok(Some(column.clone()));
    }
    // What a message says of a value that has no equal: the value as the file holds it.
    let shown = |row: usize, why: Unread| {
        let (plain, mark) = match from {
            Timestamp(unit, Some(_)) => (Timestamp(*unit, None), "Z"),
            _ => (from.clone(), ""),
        };
        let text = cast(&column.slice(row, 1), &plain).and_then(|value| cast(&value, &Utf8));
        let text = text.map(|text| format!("{}{mark}", text.as_string::<i32>().value(0)));
        Fault::Unread(text.unwrap_or_else(|_| from.to_string()), why)
    };
    let whole = |why: Unread| Fault::Unread(format!("a column of {from}"), why);
    let recast = |to: &ArrowType| cast(column, to).map_err(whole);
    let int = matches!(
        from,
        Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64
    );
    let float = matches!(from, Float16 | Float32 | Float64);
    let decimal = matches!(
        from,
        Decimal32(..) | Decimal64(..) | Decimal128(..) | Decimal256(..)
    );
    Ok(Some(match (from, field.ty.dtype) {
        (Dictionary(_, values), _) => return declared(&recast(values)?, field, zone),
        (Utf8 | LargeUtf8 | Utf8View | Binary | LargeBinary | BinaryView, dtype) => {
            let texts = recast(&Utf8)?;
            if dtype == DataType::Str {
                return Ok(Some(texts));
            }
            let texts: &StringArray = texts.as_string();
            // That a value is missing which should not be is for `Shape::finish` to say.
            let field = Field::new(field.name.clone(), ColType::nullable(dtype));
            let rows = 0..texts.len();
            let read =
                crate::fields::column(texts, rows, 0, &field, Nulls::None, &Plainly { zone }, None);
            return read.map(Some).map_err(|(_, fault)| fault);
        }
        (_, DataType::Int) if int => recast(&wanted)?,
        (_, DataType::Int) if float => {
            let floats = recast(&Float64)?;
            let ints = each::<Float64Type, _>(&floats, read::int_of_float);
            let ints = ints.map_err(|(row, why)| shown(row, why))?;
            Arc::new(Int64Array::from(ints))
        }
        (
            Decimal32(_, scale) | Decimal64(_, scale) | Decimal128(_, scale) | Decimal256(_, scale),
            DataType::Int,
        ) => {
            let scale = (*scale).max(0);
            let exact = recast(&Decimal128(38, scale))?;
            let unit = 10i128.pow(scale as u32);
            let ints = each::<Decimal128Type, _>(&exact, |value| match value % unit {
                0 => i64::try_from(value / unit).map_err(|_| Unread::Range),
                _ => Err(Unread::Fraction),
            });
            Arc::new(Int64Array::from(
                ints.map_err(|(row, why)| shown(row, why))?,
            ))
        }
        (_, DataType::Float) if int || float || decimal => recast(&wanted)?,
        (_, DataType::Decimal) if int => recast(&wanted)?,
        (Float32, DataType::Decimal) => {
            // The digits that a short float is sure of are those it is written with.
            let read = |value: f32| read::decimal(&value.to_string());
            let values = each::<Float32Type, _>(column, read);
            let values = values.map_err(|(row, why)| shown(row, why))?;
            decimals(Decimal128Array::from(values)).map_err(|_| whole(Unread::Range))?
        }
        (_, DataType::Decimal) if float => {
            let floats = recast(&Float64)?;
            let values = each::<Float64Type, _>(&floats, read::decimal_of_float);
            let values = values.map_err(|(row, why)| shown(row, why))?;
            decimals(Decimal128Array::from(values)).map_err(|_| whole(Unread::Range))?
        }
        (
            Decimal32(_, scale) | Decimal64(_, scale) | Decimal128(_, scale) | Decimal256(_, scale),
            DataType::Decimal,
        ) => match u32::try_from(*scale - 6) {
            // The digits past the sixth place have to be zeros.
            Ok(more @ 1..) => {
                let exact = recast(&Decimal128(38, *scale))?;
                let unit = 10i128.pow(more);
                let values = each::<Decimal128Type, _>(&exact, |value| match value % unit {
                    0 => Ok(value / unit),
                    _ => Err(Unread::Places),
                });
                let values = values.map_err(|(row, why)| shown(row, why))?;
                decimals(Decimal128Array::from(values)).map_err(|_| whole(Unread::Range))?
            }
            _ => recast(&wanted)?,
        },
        // 0 and 1 stand for the truth values where there are no others.
        (_, DataType::Bool) if int || float => {
            let numbers = recast(&Float64)?;
            let read = |value: f64| match value {
                0.0 => Ok(false),
                1.0 => Ok(true),
                _ => Err(Unread::Form),
            };
            let values = each::<Float64Type, _>(&numbers, read);
            let values = values.map_err(|(row, why)| shown(row, why))?;
            Arc::new(BooleanArray::from(values))
        }
        (Date64, DataType::Date) | (Date32 | Date64, DataType::DateTime) => recast(&wanted)?,
        (Timestamp(unit, place), DataType::Date | DataType::DateTime) => {
            let micros = |value: i64| match unit {
                TimeUnit::Second => value.checked_mul(1_000_000),
                TimeUnit::Millisecond => value.checked_mul(1000),
                TimeUnit::Microsecond => Some(value),
                TimeUnit::Nanosecond => Some(value.div_euclid(1000)),
            };
            // With a zone, whichever it is, the values are moments in UTC, which a clock
            // somewhere shows.
            let read = |value: i64| {
                let value = micros(value).ok_or(Unread::Range)?;
                match place {
                    None => Ok(value),
                    Some(_) => {
                        let zone = zone.ok_or(Unread::Offset)?;
                        zone.local(value).ok_or(Unread::Range)
                    }
                }
            };
            let clocks = each::<Int64Type, _>(&recast(&Int64)?, read);
            let clocks = clocks.map_err(|(row, why)| shown(row, why))?;
            let clocks: ArrayRef = Arc::new(TimestampMicrosecondArray::from(clocks));
            match field.ty.dtype {
                DataType::Date => cast(&clocks, &wanted).map_err(whole)?,
                _ => clocks,
            }
        }
        (Duration(_), DataType::Duration) => recast(&wanted)?,
        // A number is a length of time in seconds.
        (_, DataType::Duration) if int || float || decimal => {
            let seconds = recast(&Float64)?;
            let values = each::<Float64Type, _>(&seconds, read::seconds);
            let values = values.map_err(|(row, why)| shown(row, why))?;
            Arc::new(DurationMicrosecondArray::from(values))
        }
        // The text of a value is what it is printed as.
        (Timestamp(..), DataType::Str) => {
            let moment = Field::new(field.name.clone(), ColType::nullable(DataType::DateTime));
            let clocks = declared(column, &moment, zone)?.expect("it is a time");
            to_strings(&clocks).map_err(|_| whole(Unread::Range))?
        }
        (Float32 | Float64, DataType::Str) => {
            let floats = recast(&Float64)?;
            to_strings(&floats).map_err(|_| whole(Unread::Range))?
        }
        (Boolean | Date32 | Date64 | Time32(_) | Time64(_), DataType::Str) => recast(&wanted)?,
        (_, DataType::Str) if int || float || decimal => recast(&wanted)?,
        _ => return Ok(None),
    }))
}

/// Reads a value of a SQLite row as one of the type of its column.
fn sql_value(
    value: rusqlite::types::ValueRef,
    field: &Field,
    zone: Option<Zone>,
) -> std::result::Result<Scalar, Fault> {
    use rusqlite::types::ValueRef;
    let dtype = field.ty.dtype;
    let read = match value {
        ValueRef::Null => Ok(Scalar::Null),
        ValueRef::Integer(value) => read::of_int(value, dtype),
        ValueRef::Real(value) => read::of_float(value, dtype),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map_err(|_| Unread::Form)
            .and_then(|text| read::value(text, dtype, zone)),
        ValueRef::Blob(_) => Err(Unread::Form),
    };
    checked(read, field, || match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(value) => value.to_string(),
        ValueRef::Real(value) => value.to_string(),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        ValueRef::Blob(_) => "a blob".to_string(),
    })
}

/// Push only the first filter of a plain table scan. A value of another
/// storage class (including NULL) still has to go through Biggo's conversions,
/// even in a row that fails the filter. The original filter runs again there.
/// The row number preserves downstream batch boundaries for floating sums.
fn sqlite_filter(query: &str, shape: &Shape) -> Option<(String, i64)> {
    use biggo_plan::{BinaryOp, ExprKind};

    let mut words = query.trim().trim_end_matches(';').split_ascii_whitespace();
    for word in ["select", "*", "from"] {
        if !words.next()?.eq_ignore_ascii_case(word) {
            return None;
        }
    }
    let table = words.next()?;
    if words.next().is_some()
        || !table
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || shape
            .read
            .fields
            .iter()
            .any(|field| field.ty.dtype != DataType::Int)
    {
        return None;
    }
    let ExprKind::Binary(op, left, right) = &shape.filters.first()?.kind else {
        return None;
    };
    let name = left.as_column()?;
    let ExprKind::Literal(Scalar::Int(value)) = &right.kind else {
        return None;
    };
    let op = match op {
        BinaryOp::Eq => "=",
        BinaryOp::Ne => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        _ => return None,
    };
    let table = crate::sql_name(table);
    let column = crate::sql_name(name);
    // Unary + removes affinity rules. Compare integer storage with a bound integer.
    let mut sql = format!(
        "SELECT * FROM (SELECT *, row_number() OVER () FROM {table}) WHERE +{column} {op} ?1"
    );
    for field in &shape.read.fields {
        let column = crate::sql_name(&field.name);
        sql.push_str(&format!(" OR typeof({column}) <> 'integer'"));
    }
    Some((sql, *value))
}

/// The rows of a query on a SQLite database, read by one piece.
fn sqlite_pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let Some(query) = scan.query.clone() else {
        return Err(Error::new("internal error: a SQLite scan without a query"));
    };
    not_packed(&scan.path, &shape.file)?;
    let (path, shape) = (scan.path.clone(), shape.clone());
    let piece = move |batches: &mut Batches| {
        use rusqlite::OpenFlags;
        let fail = |err: rusqlite::Error| Error::new(format!("{}: {err}", shape.file));
        // No other thread uses the connection, so SQLite does not have to guard it.
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = rusqlite::Connection::open_with_flags(&path, flags).map_err(fail)?;
        let mut statement = connection.prepare(&query).map_err(fail)?;
        let names = statement
            .column_names()
            .map(String::from)
            .collect::<Vec<_>>();
        let places = shape.places(&names)?;
        let mut parameter = None;
        if std::env::var_os("BIGGO_SQLITE_PUSHDOWN").is_some_and(|v| v == "1")
            && let Some((sql, value)) = sqlite_filter(&query, &shape)
            && let Ok(filtered) = connection.prepare(&sql)
        {
            statement = filtered;
            parameter = Some(value);
        }
        let mut gathered = Gathered::new(&shape);
        let mut rows = statement
            .query(rusqlite::params_from_iter(parameter))
            .map_err(fail)?;
        let mut group = 0;
        while gathered.wants_more() {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(err) => {
                    gathered.flush(batches)?;
                    return Err(fail(err));
                }
            };
            if parameter.is_some() {
                let ordinal: i64 = row.get(names.len()).map_err(fail)?;
                let next = (ordinal - 1) / BATCH_ROWS as i64;
                if group != next {
                    gathered.flush(batches)?;
                    group = next;
                }
            }
            gathered.row(batches, |index, field| {
                let value = row.get_ref(places[index]).map_err(fail)?;
                sql_value(value, field, shape.zone).map_err(|fault| {
                    Error::new(format!(
                        "{}: {}",
                        shape.file,
                        fault.message(field, "column")
                    ))
                })
            })?;
        }
        gathered.flush(batches)
    };
    Ok(Box::new(std::iter::once(Box::new(piece) as Piece)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{
        Date32Array, Date64Array, DictionaryArray, Float32Array, Float64Array, Int32Array,
        LargeStringArray, ListArray, Time64MicrosecondArray, TimestampMillisecondArray,
        TimestampNanosecondArray, UInt64Array,
    };
    use arrow::datatypes::Int32Type;

    #[test]
    fn parallel_column_conversion_preserves_the_first_bad_cell() {
        struct Input;
        impl Texts for Input {
            fn text(&self, row: usize, column: usize) -> Option<&str> {
                Some(match (row, column) {
                    (6012, 0) | (5170, 1) | (5170, 2) => "bad",
                    _ => "๑๒๓",
                })
            }
        }
        let run = |threads, lenient| {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let fields =
                    ["x", "y", "z"].map(|name| Field::new(name, ColType::nullable(DataType::Int)));
                let mut shape = Shape::plain("file", fields.to_vec());
                shape.lenient = lenient;
                let cells = Cells {
                    texts: &Input,
                    count: 7000,
                    places: &[0, 1, 2],
                    nulls: Nulls::None,
                };
                let mut batches = Batches::default();
                let bad = shape
                    .rows(
                        &cells,
                        &Plainly { zone: None },
                        &mut batches,
                        |row, field, _| format!("{row},{field}"),
                    )
                    .unwrap();
                let note = batches.lost.note(true);
                let error = bad.map(|(row, field, _)| (row, field));
                (batches.list, note, error)
            })
        };
        let strict = run(4, false);
        assert_eq!(strict, run(1, false));
        assert_eq!(strict.2, Some((5170, 1)));
        assert_eq!(strict.0[0].num_rows(), 5170);
        let lenient = run(4, true);
        assert_eq!(lenient, run(1, true));
        let note = lenient.1.unwrap();
        assert!(note.contains("3 values") && note.ends_with("5170,1"));
        assert_eq!(lenient.0[0].num_rows(), 7000);
    }

    #[test]
    fn sqlite_filter_keeps_dynamic_values_and_ordinals() {
        use biggo_plan::{BinaryOp, ExprKind};
        let int = ColType::required(DataType::Int);
        let mut shape = Shape::plain("db", vec![Field::new("n", int), Field::new("v", int)]);
        shape.filters.push(Expr::new(
            ExprKind::Binary(
                BinaryOp::Ge,
                Box::new(Expr::column("n", int)),
                Box::new(Expr::literal(Scalar::Int(3), int)),
            ),
            ColType::required(DataType::Bool),
        ));
        for q in [
            "select * from t order by n",
            "select * from t; drop table t",
            "select n from t",
        ] {
            assert!(sqlite_filter(q, &shape).is_none());
        }
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("create table t(n, v); insert into t values (1, 2), (3, 1), ('4', 1), (0, 'bad'), (NULL, 2), (2, 2);").unwrap();
        let (sql, parameter) = sqlite_filter("SELECT * FROM t;", &shape).unwrap();
        let mut query = db.prepare(&sql).unwrap();
        let ordinals = query
            .query_map([parameter], |row| row.get::<_, i64>(2))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(ordinals, [2, 3, 4, 5]);
    }

    /// The values of a column of a typed file, read as `dtype` by the clocks of `zone`, or
    /// what a message says of the first that cannot be read.
    fn read(column: impl Array + 'static, dtype: DataType, zone: &str) -> String {
        let field = Field::new("v", ColType::nullable(dtype));
        let zone = (!zone.is_empty()).then(|| Zone::named(zone).unwrap());
        let values = match declared(&(Arc::new(column) as ArrayRef), &field, zone) {
            Ok(Some(values)) => values,
            Ok(None) => return "no".into(),
            Err(fault) => return fault.message(&field, "column"),
        };
        assert_eq!(*values.data_type(), arrow_type(dtype));
        let texts = to_strings(&values).unwrap();
        let texts = texts.as_string::<i32>().iter();
        let texts: Vec<&str> = texts.map(|text| text.unwrap_or("null")).collect();
        texts.join(" ")
    }

    #[test]
    fn numbers_of_a_typed_file_keep_their_value() {
        use DataType::*;
        let ints = || Int32Array::from(vec![Some(1), None, Some(-5)]);
        assert_eq!(read(ints(), Int, ""), "1 null -5");
        assert_eq!(read(ints(), Float, ""), "1.0 null -5.0");
        assert_eq!(read(ints(), Decimal, ""), "1 null -5");
        assert_eq!(read(ints(), Str, ""), "1 null -5");
        assert_eq!(read(ints(), Date, ""), "no");
        assert_eq!(read(Int64Array::from(vec![0, 1]), Bool, ""), "false true");
        assert!(read(Int64Array::from(vec![2]), Bool, "").starts_with("cannot read '2' as a bool"));
        assert_eq!(
            read(Float32Array::from(vec![Some(1.0), None]), Bool, ""),
            "true null"
        );
        assert_eq!(read(Int64Array::from(vec![90]), Duration, ""), "00:01:30");
        let large = read(UInt64Array::from(vec![u64::MAX]), Int, "");
        assert!(large.contains("outside the range of an int"), "{large}");

        let floats = |values: &[f64]| Float64Array::from(values.to_vec());
        assert_eq!(read(floats(&[2.0, -3.0]), Int, ""), "2 -3");
        assert_eq!(
            read(floats(&[2.0, 2.5]), Int, ""),
            "cannot read '2.5' as an int for column `v`; it has digits after the point, so \
             read it as `float` or `decimal`"
        );
        assert_eq!(read(floats(&[0.1 + 0.2]), Decimal, ""), "0.3");
        assert_eq!(read(Float32Array::from(vec![0.1]), Decimal, ""), "0.1");
        assert_eq!(
            read(floats(&[0.1234567]), Decimal, ""),
            "cannot read '0.1234567' as a decimal for column `v`; a decimal has 6 digits after \
             the point, so read it as `float`, or as `string`"
        );

        let decimals = |digits: u8, scale: i8, values: &[i128]| {
            let values = Decimal128Array::from(values.to_vec());
            values.with_precision_and_scale(digits, scale).unwrap()
        };
        assert_eq!(
            read(decimals(10, 2, &[1999, 2000]), Decimal, ""),
            "19.99 20"
        );
        assert_eq!(
            read(decimals(10, 2, &[1999, 2000]), Float, ""),
            "19.99 20.0"
        );
        assert_eq!(read(decimals(10, 2, &[1900, 2000]), Int, ""), "19 20");
        let cents = read(decimals(10, 2, &[1900, 1999]), Int, "");
        assert!(
            cents.starts_with("cannot read '19.99' as an int"),
            "{cents}"
        );
        assert_eq!(
            read(decimals(38, 10, &[15_000_000_000]), Decimal, ""),
            "1.5"
        );
        // It is not 2, however close it is.
        let close = || decimals(38, 10, &[19_999_999_999]);
        assert!(read(close(), Int, "").contains("has digits after the point"));
        assert!(read(close(), Decimal, "").contains("a decimal has 6 digits after the point"));
    }

    #[test]
    fn moments_of_a_typed_file_need_a_zone() {
        use DataType::*;
        // 1969-12-31T20:00:00.5, as three programs keep it.
        let millis = || TimestampMillisecondArray::from(vec![-14_399_500]);
        let nanos = || TimestampNanosecondArray::from(vec![-14_399_500_000_001]);
        assert_eq!(read(millis(), DateTime, ""), "1969-12-31T20:00:00.5");
        assert_eq!(read(millis(), Date, "Asia/Bangkok"), "1969-12-31");
        assert_eq!(read(nanos(), DateTime, ""), "1969-12-31T20:00:00.499999");
        let utc = || millis().with_timezone("UTC");
        let refused = read(utc(), DateTime, "");
        assert!(
            refused.starts_with("cannot read '1969-12-31T20:00:00.500Z' as a datetime")
                && refused.contains("say by whose clocks"),
            "{refused}"
        );
        assert_eq!(read(utc(), DateTime, "UTC"), "1969-12-31T20:00:00.5");
        assert_eq!(
            read(utc(), DateTime, "Asia/Bangkok"),
            "1970-01-01T03:00:00.5"
        );
        assert_eq!(read(utc(), Date, "Asia/Bangkok"), "1970-01-01");
        assert_eq!(read(utc(), Date, "UTC"), "1969-12-31");
        assert_eq!(read(utc(), Str, "+07:00"), "1970-01-01T03:00:00.5");
        // Where nothing is written, no zone is missed.
        let none = TimestampMicrosecondArray::from(vec![None, None]).with_timezone("UTC");
        assert_eq!(read(none, DateTime, ""), "null null");

        assert_eq!(
            read(Date32Array::from(vec![-1]), DateTime, ""),
            "1969-12-31T00:00:00"
        );
        assert_eq!(
            read(Date64Array::from(vec![86_400_000]), Date, ""),
            "1970-01-02"
        );
        assert_eq!(read(Date32Array::from(vec![0]), Int, ""), "no");
        let time = Time64MicrosecondArray::from(vec![34_200_000_000]);
        assert_eq!(read(time, Str, ""), "09:30:00");
    }

    #[test]
    fn texts_of_a_typed_file_are_read_like_those_of_others() {
        use DataType::*;
        let texts = || LargeStringArray::from(vec![Some("5"), None, Some(" 7 ")]);
        assert_eq!(read(texts(), Int, ""), "5 null 7");
        assert_eq!(read(texts(), Str, ""), "5 null  7 ");
        let words: DictionaryArray<Int32Type> = vec!["a", "b", "a"].into_iter().collect();
        assert_eq!(read(words, Str, ""), "a b a");
        // The file says itself what is missing, so an empty text is one.
        assert_eq!(read(StringArray::from(vec!["", "x"]), Str, ""), " x");
        let offset = StringArray::from(vec!["2026-01-05T02:30:00Z"]);
        assert_eq!(read(offset, DateTime, "+07:00"), "2026-01-05T09:30:00");
        let lists = ListArray::from_iter_primitive::<Int32Type, _, _>([Some([Some(1)])]);
        assert_eq!(read(lists, Str, ""), "no");
    }
}
