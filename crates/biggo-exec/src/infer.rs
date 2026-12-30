//! Works out the columns of a file from what is in it, so that the row type a program needs
//! can be written for the person instead of by them.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::datatypes::DataType as ArrowType;
use biggo_plan::{ColType, DataType, Field, Format, Quoted, Spelling, Zone, scalar};
use calamine::DataRef;
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};
use rayon::prelude::*;

use crate::columns::{Column, Kind, declare, kind_of};
use crate::csv::{Place, after_blank_lines, header_names, line_end, line_of, row_end};
use crate::fields::shortened;
use crate::guard::guarded;
use crate::json::{OuterCommas, after_mark, array_items, starts_array};
use crate::packed::{Packing, Unpacked, not_packed};
use crate::scan::{Text, matching};
use crate::written::Style;
use crate::{Error, Result, excel};

/// The rows that the types of a text file are worked out from.
pub const SAMPLE_ROWS: usize = 10_000;

type Object = serde_json::Map<String, serde_json::Value>;

/// The bytes of a JSON array that are looked through for its first items, and of a packed file
/// that are unpacked at first.
const SAMPLE_BYTES: usize = 16 << 20;

/// The bytes of a packed file after which something that is wrong with its rows is not laid to
/// the end of what is unpacked.
const MOST_BYTES: usize = 256 << 20;

/// What is known of a file before it is looked at.
#[derive(Default)]
pub struct Known {
    /// For a CSV file: its delimiter, if it is not to be found out.
    pub delimiter: Option<u8>,
    /// For a CSV file: its encoding, when it is not UTF-8.
    pub encoding: Option<&'static Encoding>,
    /// For a CSV file: the lines before the header.
    pub skip: usize,
    /// For a CSV file: that its first line is a row, not the names of the columns.
    pub no_header: bool,
    /// For a CSV file or a workbook: the texts that stand for a missing value.
    pub nulls: Vec<String>,
    /// For a database: the table. For a workbook: the sheet, when it is not the first.
    pub table: Option<String>,
}

/// The columns of a file, as far as they could be worked out.
#[derive(Debug)]
pub struct Guess {
    pub format: Format,
    pub fields: Vec<Field>,
    /// For a CSV file: its delimiter.
    pub delimiter: u8,
    /// For a CSV file: its encoding, if the file itself says it is not UTF-8.
    pub encoding: Option<&'static Encoding>,
    /// For a workbook: its other sheets, for a note on what else there is to read.
    pub sheets: Vec<String>,
    /// For a database: the query that reads the table.
    pub query: Option<String>,
    /// The zone to read times by that come with their offset from UTC, if there are any.
    pub zone: Option<String>,
    /// How the dates, the times and the numbers are written, if that is to be said.
    pub spelling: Spelling,
    /// The texts that stand for a missing value, those that were known among them.
    pub nulls: Vec<String>,
    /// The rows of each file that were looked at, if that may not be all of them.
    pub sampled: Option<usize>,
    /// What the reader of the result should know: columns left out, and columns whose
    /// values could be read as more than the type they were given.
    pub notes: Vec<String>,
}

/// What is found in one file.
struct Look {
    columns: Vec<Column>,
    delimiter: u8,
    encoding: Option<&'static Encoding>,
    sheets: Vec<String>,
    /// Whether all rows of the file were looked at.
    whole: bool,
    notes: Vec<String>,
}

impl Look {
    /// Has the places of values name the file too, for when there are several.
    fn name_places(&mut self, shown: &str) {
        let columns = self.columns.iter_mut();
        columns.for_each(|column| column.name_places(shown));
    }
}

/// The zone to read the times of a file by, with a note on what it decides. When all of them
/// have one offset, that is the clock they were written by.
fn zone_of(columns: &[Column], notes: &mut Vec<String>) -> Option<String> {
    let datetime = Kind::Of(DataType::DateTime);
    let timed = |column: &&Column| column.kind == datetime && !column.zones.is_empty();
    let timed: Vec<&Column> = columns.iter().filter(timed).collect();
    let zones: BTreeSet<&String> = timed.iter().flat_map(|column| &column.zones).collect();
    let zone = match (zones.len(), zones.first()) {
        (0, _) | (_, None) => return None,
        (1, Some(only)) => only.to_string(),
        _ => "UTC".to_string(),
    };
    let names: Vec<String> = timed
        .iter()
        .map(|column| format!("`{}`", column.name))
        .collect();
    notes.push(format!(
        "{} {} times with their offset from UTC: `zone` says by whose clocks they are read",
        names.join(", "),
        if names.len() == 1 { "holds" } else { "hold" }
    ));
    Some(zone)
}

/// What `look` finds in the text of a file.
fn of_text(path: &Path, shown: &str, look: impl Fn(&[u8], &str) -> Result<Look>) -> Result<Look> {
    let text = Arc::new(Text::of(crate::open(path, shown)?, shown)?);
    let empty = || Error::new(format!("{shown} is empty"));
    let Some(packing) = Packing::of(&text) else {
        if text.is_empty() {
            return Err(empty());
        }
        return text.read(shown, |text| look(text, shown));
    };
    // Of a packed file no more is unpacked than it takes.
    let mut unpacked = Unpacked::new(&text, packing, shown)?;
    let mut held = Vec::new();
    unpacked.fill(&mut held, SAMPLE_BYTES)?;
    if held.is_empty() {
        return Err(empty());
    }
    if starts_array(&held) {
        return look(&unpacked.rest(held)?, shown);
    }
    loop {
        let found = look(&held, shown);
        // Where the bytes that are there end, a row or a character may not. That is far behind
        // the rows that are looked at, unless these are very long.
        let sure = match &found {
            Ok(look) => !look.whole,
            Err(_) => held.len() >= MOST_BYTES,
        };
        if sure || unpacked.ended() {
            return found;
        }
        let enough = held.len() * 4;
        unpacked.fill(&mut held, enough)?;
    }
}

/// The delimiter that cuts the first rows of a file into the same number of fields, and
/// into the most of them.
fn find_delimiter(rows: &[&[u8]]) -> u8 {
    let fields = |delimiter: u8| {
        let mut counts = rows.iter().map(|row| header_names(row, delimiter).len());
        let first = counts.next().unwrap_or(1);
        counts.all(|count| count == first).then_some(first)
    };
    let found = b",;\t|"
        .iter()
        .copied()
        .filter_map(|delimiter| Some((fields(delimiter)?, delimiter)))
        // The first of those with the most fields.
        .rev()
        .max_by_key(|(count, _)| *count);
    match found {
        Some((count, delimiter)) if count > 1 => delimiter,
        _ => b',',
    }
}

fn look_at_csv(text: &[u8], shown: &str, known: &Known) -> Result<Look> {
    // A file that starts with the mark of UTF-16 says so itself.
    let marked = match text.get(..2) {
        Some([0xff, 0xfe]) => Some(UTF_16LE),
        Some([0xfe, 0xff]) => Some(UTF_16BE),
        _ => None,
    };
    let encoding = known.encoding.or(marked);
    let decoded;
    let data: &[u8] = match encoding {
        Some(encoding) => {
            let (text, _, malformed) = encoding.decode(text);
            if malformed {
                let name = encoding.name().to_ascii_lowercase();
                return Err(Error::new(format!("{shown} is not {name} text")));
            }
            decoded = text.into_owned();
            decoded.as_bytes()
        }
        None => text,
    };

    let mut start = 0;
    for _ in 0..known.skip {
        start = line_end(data, start);
    }
    let limit = SAMPLE_ROWS + usize::from(!known.no_header);
    let table = after_blank_lines(data, start);
    let rows_with = |delimiter: u8| {
        let (mut start, mut rows): (usize, Vec<Range<usize>>) = (table, Vec::new());
        while start < data.len() && rows.len() < limit {
            let end = row_end(data, start, Place::Outside, delimiter);
            rows.push(start..end);
            start = end;
        }
        rows
    };
    let mut rows = rows_with(known.delimiter.unwrap_or(b','));
    let delimiter = match known.delimiter {
        Some(delimiter) => delimiter,
        None => {
            let first: Vec<&[u8]> = rows.iter().take(20).map(|row| &data[row.clone()]).collect();
            find_delimiter(&first)
        }
    };
    // Which quotes open a field, and so where rows end, depends on the delimiter.
    if known.delimiter.is_none() && delimiter != b',' {
        rows = rows_with(delimiter);
    }
    start = rows.last().map_or(table, |row| row.end);
    let whole = start == data.len();
    if std::str::from_utf8(&data[..start]).is_err() {
        return Err(Error::new(format!(
            "{shown} is not UTF-8 text; if it is in another encoding, name it, \
             as in `--encoding tis-620`"
        )));
    }
    let Some(first) = rows.first() else {
        return Err(Error::new(format!(
            "{shown} has nothing after the {} lines that `--skip` passes over",
            known.skip
        )));
    };
    let first = header_names(&data[first.clone()], delimiter);
    let (names, body) = match known.no_header {
        true => {
            let numbered = (1..=first.len()).map(|number| format!("column_{number}"));
            (numbered.collect(), &rows[..])
        }
        false => (first, &rows[1..]),
    };
    let names = names.into_iter();
    let mut columns: Vec<Column> = names.map(|name| Column::new(name, true)).collect();
    for row in body {
        let values = header_names(&data[row.clone()], delimiter);
        // A line with nothing on it, as at the end of a file, is not a row.
        if values.len() == 1 && values[0].is_empty() && columns.len() > 1 {
            continue;
        }
        if values.len() != columns.len() {
            return Err(Error::new(format!(
                "{shown}, line {}: the row has {} fields, but the first row has {}; \
                 if the delimiter is not {:?}, name it with `--delimiter`",
                line_of(data, row.start),
                values.len(),
                columns.len(),
                char::from(delimiter)
            )));
        }
        for (column, value) in columns.iter_mut().zip(&values) {
            match value.trim().is_empty() || known.nulls.contains(value) {
                true => column.missing = true,
                false => column.see(value, kind_of(value), || {
                    format!("line {}", line_of(data, row.start))
                }),
            }
        }
    }
    Ok(Look {
        columns,
        delimiter,
        encoding: marked.filter(|_| known.encoding.is_none()),
        sheets: Vec::new(),
        whole,
        notes: Vec::new(),
    })
}

/// The first objects of a JSON file, and whether they are all of it.
fn sample_objects(text: &[u8], shown: &str) -> Result<(Vec<Object>, bool)> {
    let bad = |place: String, item: &[u8]| {
        let start = String::from_utf8_lossy(&item[..item.len().min(400)]);
        let start = start.trim_start().lines().next().unwrap_or("").to_string();
        Error::new(format!(
            "{shown}, {place}: every row must be one JSON object, but this one is {}",
            shortened(start.trim_end())
        ))
    };
    let mut objects = Vec::new();
    let Some(items) = array_items(text, shown)? else {
        // Objects one after the other, as a rule with a line for each.
        let text = &text[after_mark(text)..];
        let mut reader = serde_json::Deserializer::from_slice(text).into_iter::<Object>();
        loop {
            let start = reader.byte_offset();
            match reader.next() {
                None => return Ok((objects, true)),
                Some(_) if objects.len() == SAMPLE_ROWS => return Ok((objects, false)),
                Some(Ok(object)) => objects.push(object),
                Some(Err(_)) => {
                    let blank = text[start..]
                        .iter()
                        .take_while(|byte| byte.is_ascii_whitespace());
                    let start = start + blank.count();
                    return Err(bad(
                        format!("line {}", line_of(text, start)),
                        &text[start..],
                    ));
                }
            }
        }
    };
    let looked = &text[items.start..items.end.min(items.start + SAMPLE_BYTES)];
    // What follows the last comma is a whole item only if the array was looked through to its
    // end.
    let whole = items.end - items.start == looked.len();
    let last = whole.then_some(looked.len());
    let mut start = 0;
    for end in OuterCommas::of(looked).chain(last) {
        let item = &looked[start..end];
        start = end + 1;
        if item.iter().all(u8::is_ascii_whitespace) && end == looked.len() {
            break;
        }
        if objects.len() == SAMPLE_ROWS {
            return Ok((objects, false));
        }
        let object = serde_json::from_slice(item);
        let place = || format!("item {}", objects.len() + 1);
        objects.push(object.map_err(|_| bad(place(), item))?);
    }
    Ok((objects, whole))
}

fn look_at_json(text: &[u8], shown: &str) -> Result<Look> {
    let (objects, whole) = sample_objects(text, shown)?;
    let mut columns: Vec<Column> = Vec::new();
    let mut nested: Vec<String> = Vec::new();
    for (rows, object) in objects.iter().enumerate() {
        for (name, value) in object {
            let at = match columns.iter().position(|column| column.name == *name) {
                Some(at) => at,
                None => {
                    let mut column = Column::new(name.clone(), false);
                    // The objects before this one do not have the field.
                    column.missing = rows > 0;
                    columns.push(column);
                    columns.len() - 1
                }
            };
            let column = &mut columns[at];
            use serde_json::Value;
            match value {
                Value::Null => column.missing = true,
                Value::Bool(_) => column.see_kind(DataType::Bool),
                Value::Number(number) if number.is_i64() => column.see_kind(DataType::Int),
                Value::Number(_) => column.see_kind(DataType::Float),
                Value::String(text) => {
                    column.see(text, kind_of_text(text), || format!("object {}", rows + 1))
                }
                Value::Array(_) | Value::Object(_) => {
                    if !nested.contains(name) {
                        nested.push(name.clone());
                    }
                }
            }
        }
        for column in &mut columns {
            if !object.contains_key(&column.name) {
                column.missing = true;
            }
        }
    }
    let mut notes = Vec::new();
    columns.retain(|column| !nested.contains(&column.name));
    for name in nested {
        notes.push(format!(
            "`{name}` holds lists or objects, which a column cannot, and is left out"
        ));
    }
    Ok(Look {
        columns,
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        whole,
        notes,
    })
}

/// What a text can be read as in a format that tells text from numbers. A number that was
/// written as text there stays text.
fn kind_of_text(text: &str) -> DataType {
    match kind_of(text) {
        kind @ (DataType::Date | DataType::DateTime) => kind,
        _ => DataType::Str,
    }
}

fn look_at_parquet(path: &Path, shown: &str) -> Result<Look> {
    let file = crate::open(path, shown)?;
    let metadata = ArrowReaderMetadata::load(&file, ArrowReaderOptions::new());
    if metadata.is_err() {
        not_packed(path, shown)?;
    }
    let metadata =
        metadata.map_err(|err| Error::new(format!("{shown} is not a Parquet file: {err}")))?;
    let mut notes = Vec::new();
    let mut columns = Vec::new();
    for field in metadata.schema().fields() {
        use ArrowType::*;
        let name = field.name();
        let mut column = Column::new(name.clone(), false);
        let dtype = match field.data_type() {
            Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 => DataType::Int,
            Float16 | Float32 | Float64 => DataType::Float,
            Boolean => DataType::Bool,
            Utf8 | LargeUtf8 | Utf8View => DataType::Str,
            Date32 | Date64 => DataType::Date,
            Timestamp(_, zone) => {
                // Moments in UTC, with the zone of the clocks that they were read from.
                if let Some(zone) = zone {
                    let known = Zone::named(zone).map(|zone| zone.to_string());
                    let known = known.unwrap_or_else(|_| "UTC".to_string());
                    column.zones.insert(known);
                }
                DataType::DateTime
            }
            Duration(_) => DataType::Duration,
            Decimal32(_, scale)
            | Decimal64(_, scale)
            | Decimal128(_, scale)
            | Decimal256(_, scale)
                if *scale > scalar::DECIMAL_SCALE as i8 =>
            {
                notes.push(format!(
                    "`{name}` has {scale} digits after the point, more than a decimal holds, \
                     and is read as a float"
                ));
                DataType::Float
            }
            Decimal32(..) | Decimal64(..) | Decimal128(..) | Decimal256(..) => DataType::Decimal,
            other => {
                notes.push(format!(
                    "`{name}` is of the Parquet type {other}, which a column cannot hold, \
                     and is left out"
                ));
                continue;
            }
        };
        column.kind = Kind::Of(dtype);
        column.missing = field.is_nullable();
        columns.push(column);
    }
    Ok(Look {
        columns,
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        whole: true,
        notes,
    })
}

/// The type that a column of a database is declared as, by the rules SQLite itself uses to
/// read a declaration, with the names of dates and truth values added.
fn declared_type(declared: &str) -> Option<DataType> {
    let declared = declared.to_ascii_uppercase();
    let has = |part: &str| declared.contains(part);
    Some(if has("INT") {
        DataType::Int
    } else if has("CHAR") || has("CLOB") || has("TEXT") {
        DataType::Str
    } else if has("REAL") || has("FLOA") || has("DOUB") {
        DataType::Float
    } else if has("BOOL") {
        DataType::Bool
    } else if has("DATETIME") || has("TIMESTAMP") {
        DataType::DateTime
    } else if has("DATE") {
        DataType::Date
    } else if has("DEC") || has("NUMERIC") {
        DataType::Decimal
    } else {
        return None;
    })
}

fn infer_sqlite(path: &Path, shown: &str, known: &Known) -> Result<Guess> {
    let fail = |err: rusqlite::Error| Error::new(format!("{shown}: {err}"));
    not_packed(path, shown)?;
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let connection = rusqlite::Connection::open_with_flags(path, flags).map_err(fail)?;
    let tables: Vec<String> = {
        let query = "select name from sqlite_master \
                     where type in ('table', 'view') and name not like 'sqlite_%' order by name";
        let mut statement = connection.prepare(query).map_err(fail)?;
        let names = statement.query_map([], |row| row.get(0)).map_err(fail)?;
        names.collect::<rusqlite::Result<_>>().map_err(fail)?
    };
    let listed = match tables.is_empty() {
        true => "it has no tables".to_string(),
        false => format!("its tables are {}", tables.join(", ")),
    };
    let Some(table) = &known.table else {
        return Err(Error::new(format!(
            "a database needs the name of a table after it; in {shown}, {listed}"
        )));
    };
    if !tables.contains(table) {
        return Err(Error::new(format!(
            "{shown} has no table `{table}`; {listed}"
        )));
    }
    let quoted = format!("\"{}\"", table.replace('"', "\"\""));
    let mut columns: Vec<(String, Option<DataType>, bool)> = {
        let query = format!("pragma table_info({quoted})");
        let mut statement = connection.prepare(&query).map_err(fail)?;
        let rows = statement
            .query_map([], |row| {
                let (name, declared): (String, String) = (row.get(1)?, row.get(2)?);
                let (required, key): (bool, i64) = (row.get(3)?, row.get(5)?);
                Ok((name, declared_type(&declared), !required && key == 0))
            })
            .map_err(fail)?;
        rows.collect::<rusqlite::Result<_>>().map_err(fail)?
    };
    // A column declared with no type, or one that is not known, goes by what it holds.
    let sample = format!("select * from {quoted} limit {SAMPLE_ROWS}");
    let mut statement = connection.prepare(&sample).map_err(fail)?;
    let named = columns.iter();
    let mut held: Vec<Column> = named
        .map(|(name, ..)| Column::new(name.clone(), false))
        .collect();
    let mut rows = statement.query([]).map_err(fail)?;
    let mut seen = 0;
    while let Some(row) = rows.next().map_err(fail)? {
        for (index, column) in held.iter_mut().enumerate() {
            use rusqlite::types::ValueRef;
            match row.get_ref(index).map_err(fail)? {
                ValueRef::Null => {}
                ValueRef::Integer(_) => column.see_kind(DataType::Int),
                ValueRef::Real(_) => column.see_kind(DataType::Float),
                ValueRef::Text(text) => {
                    let text = String::from_utf8_lossy(text);
                    column.see(&text, kind_of_text(&text), || format!("row {}", seen + 1));
                }
                ValueRef::Blob(_) => column.see_kind(DataType::Str),
            }
        }
        seen += 1;
    }
    let mut notes = Vec::new();
    let found = declare(&held, false, &[], false, &mut notes).fields;
    let fields = columns
        .drain(..)
        .zip(&found)
        .map(|((name, declared, nullable), found)| {
            use DataType::{Date, DateTime, Str};
            let dtype = match (declared, found.ty.dtype) {
                // A database has no type for dates: they are kept as text.
                (Some(Str), found @ (Date | DateTime)) => found,
                (Some(declared), _) => declared,
                (None, found) => found,
            };
            Field::new(&*name, ColType::new(dtype, nullable))
        });
    let fields: Vec<Field> = fields.collect();
    let timed = |column: &Column| {
        let field = fields.iter().find(|field| *field.name == *column.name);
        field.is_some_and(|field| matches!(field.ty.dtype, DataType::DateTime | DataType::Date))
    };
    held.retain(timed);
    // The name of the table needs its quotes when it is a word of SQL, or no word at all.
    let plain = table
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && connection
            .prepare(&format!("select * from {table}"))
            .is_ok();
    let query = format!("select * from {}", if plain { table } else { &quoted });
    Ok(Guess {
        format: Format::Sqlite,
        zone: zone_of(&held, &mut notes),
        fields,
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        query: Some(query),
        spelling: Spelling::default(),
        nulls: Vec::new(),
        sampled: None,
        notes,
    })
}

fn look_at_excel(path: &Path, shown: &str, known: &Known) -> Result<Look> {
    let mut sheet = excel::Sheet::open(path, shown, known.table.as_deref(), None)?;
    let (nothing, sheets) = (sheet.nothing(), sheet.others());
    let first = sheet.first_row(known.skip);
    let spanned = match known.no_header {
        true => sheet.columns(first)?,
        false => None,
    };
    let mut rows = sheet.rows()?;
    let mut cells = Vec::new();
    let mut next = rows.next(&mut cells)?;
    while next.is_some_and(|row| row < first) {
        next = rows.next(&mut cells)?;
    }
    if next.is_none() {
        return Err(nothing);
    }
    // Each column with its number in the sheet.
    let mut columns: Vec<(u32, Column)> = match spanned {
        Some((left, right)) => (left..=right)
            .zip(1..)
            .map(|(place, number)| (place, Column::new(format!("column_{number}"), true)))
            .collect(),
        None => {
            let names = excel::header(&cells);
            next = rows.next(&mut cells)?;
            let named = names.into_iter();
            named
                .map(|(place, name)| (place, Column::new(name, true)))
                .collect()
        }
    };
    let mut seen = 0;
    while next.is_some() && seen < SAMPLE_ROWS {
        seen += 1;
        for (place, column) in &mut columns {
            let cell = excel::cell_in(&cells, *place);
            let present = |text: &String| !text.trim().is_empty() && !known.nulls.contains(text);
            let Some(text) = excel::text(cell).filter(present) else {
                column.missing = true;
                continue;
            };
            let kind = match cell {
                DataRef::String(_) | DataRef::SharedString(_) => kind_of_text(&text),
                _ => kind_of(&text),
            };
            column.see(&text, kind, || {
                format!("row {}", next.map_or(0, |row| row + 1))
            });
        }
        next = rows.next(&mut cells)?;
    }
    Ok(Look {
        columns: columns.into_iter().map(|(_, column)| column).collect(),
        delimiter: b',',
        encoding: None,
        sheets,
        whole: next.is_none(),
        notes: Vec::new(),
    })
}

/// The path without the ending that says how the file is packed, if it has one: that of
/// `sales.csv.gz` is `sales.csv`.
pub fn unpacked_path(path: &Path) -> PathBuf {
    match Packing::named(path) {
        Some(_) => path.with_extension(""),
        None => path.to_path_buf(),
    }
}

/// The format that the name of a file says it is in.
pub fn format_of(path: &Path) -> Option<Format> {
    let path = unpacked_path(path);
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "csv" | "tsv" | "txt" => Format::Csv,
        "parquet" | "pq" => Format::Parquet,
        "json" | "jsonl" | "ndjson" => Format::Json,
        "db" | "sqlite" | "sqlite3" => Format::Sqlite,
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => Format::Excel,
        _ => return None,
    })
}

fn look(path: &Path, shown: &str, format: Format, known: &Known) -> Result<Look> {
    guarded(shown, || match format {
        Format::Csv => of_text(path, shown, |text, shown| look_at_csv(text, shown, known)),
        Format::Json => of_text(path, shown, look_at_json),
        Format::Parquet => look_at_parquet(path, shown),
        Format::Excel => look_at_excel(path, shown, known),
        Format::Sqlite | Format::Postgres | Format::Mysql => {
            unreachable!("a database is not looked at as a file")
        }
    })
}

/// Puts together what is found in the files that one call reads. The columns are those that it
/// can read from all of them.
fn together(files: &[(PathBuf, String)], looks: Vec<Look>, format: Format) -> Result<Look> {
    let count = files.len();
    let mut looks = looks.into_iter().zip(files.iter().map(|(_, shown)| shown));
    let (mut all, first) = looks.next().expect("a pattern matches a file");
    // Of each column, the files that lack it, and those in which it is no more than text.
    let mut lacking: Vec<(String, Vec<&String>)> = Vec::new();
    let mut texts: Vec<(String, Vec<&String>)> = Vec::new();
    let mut lacks = |name: &str, shown| match lacking.iter_mut().find(|(other, _)| other == name) {
        Some((_, files)) => files.push(shown),
        None => lacking.push((name.to_string(), vec![shown])),
    };
    let mut note_text = |column: &Column, shown| {
        if column.is_text() {
            match texts.iter_mut().find(|(other, _)| *other == column.name) {
                Some((_, files)) => files.push(shown),
                None => texts.push((column.name.clone(), vec![shown])),
            }
        }
    };
    all.name_places(first);
    all.columns
        .iter()
        .for_each(|column| note_text(column, first));
    let mut earlier = vec![first];
    for (mut look, shown) in looks {
        if look.delimiter != all.delimiter {
            let shown_as = |delimiter: u8| Quoted(&char::from(delimiter).to_string()).to_string();
            return Err(Error::new(format!(
                "one call cannot read all of the files: {first} has {} between its columns, and \
                 {shown} has {}",
                shown_as(all.delimiter),
                shown_as(look.delimiter)
            )));
        }
        if look.encoding != all.encoding {
            return Err(Error::new(format!(
                "one call cannot read all of the files: {first} and {shown} are not in the same \
                 encoding"
            )));
        }
        look.name_places(shown);
        for column in &mut all.columns {
            match look.columns.iter().find(|other| other.name == column.name) {
                Some(other) => {
                    note_text(other, shown);
                    column.join(other);
                }
                None => {
                    lacks(&column.name, shown);
                    column.missing = true;
                }
            }
        }
        for mut column in look.columns {
            if !all.columns.iter().any(|other| other.name == column.name) {
                earlier.iter().for_each(|shown| lacks(&column.name, shown));
                note_text(&column, shown);
                column.missing = true;
                all.columns.push(column);
            }
        }
        let new = look.notes.into_iter();
        let new: Vec<String> = new.filter(|note| !all.notes.contains(note)).collect();
        all.notes.extend(new);
        all.whole &= look.whole;
        earlier.push(shown);
    }
    let named = |files: &[&String]| match files {
        [only] => only.to_string(),
        [first, ..] => format!("{} files, such as {first}", files.len()),
        [] => String::new(),
    };
    let mut notes = vec![format!(
        "{count} files match, and the types are those that fit all of them"
    )];
    // An object without a field has a null there. Any other file has to have the column.
    if format != Format::Json {
        all.columns
            .retain(|column| !lacking.iter().any(|(name, _)| *name == column.name));
        notes.extend(
            lacking.iter().map(|(name, files)| {
                format!("`{name}` is not in {}, and is left out", named(files))
            }),
        );
    }
    for column in all.columns.iter().filter(|column| column.is_text()) {
        let text = texts.iter().find(|(name, _)| *name == column.name);
        if let Some((name, files)) = text.filter(|(_, files)| files.len() < count) {
            notes.push(format!(
                "`{name}` holds text in {}, and something else in the others",
                named(files)
            ));
        }
    }
    notes.append(&mut all.notes);
    Ok(Look { notes, ..all })
}

/// Works out the columns of the file at `path`, which messages call `shown`, or of the files
/// that match it as a pattern.
pub fn infer(path: &Path, shown: &str, known: &Known) -> Result<Guess> {
    let Some(format) = format_of(path) else {
        return Err(Error::new(format!(
            "cannot tell what kind of file {shown} is from its name; the kinds are known by \
             .csv, .tsv, .txt, .json, .jsonl, .ndjson, .parquet, .xlsx, .xls, .ods, .db, \
             .sqlite and .sqlite3"
        )));
    };
    let guess = if format == Format::Sqlite {
        guarded(shown, || infer_sqlite(path, shown, known))?
    } else {
        let files = match matching(path, shown)? {
            Some(files) => files,
            None => vec![(path.to_path_buf(), shown.to_string())],
        };
        let looks = files.par_iter();
        let looks: Vec<Result<Look>> = looks
            .map(|(path, shown)| look(path, shown, format, known))
            .collect();
        let mut looks = looks.into_iter().collect::<Result<Vec<Look>>>()?;
        let mut look = match files.len() {
            1 => looks.remove(0),
            _ => together(&files, looks, format)?,
        };
        // Where a semicolon stands between the columns, a comma does in the numbers.
        let comma = look.delimiter == b';';
        let forms = format != Format::Parquet;
        let declared = declare(&look.columns, comma, &known.nulls, forms, &mut look.notes);
        let form = |style: Option<&Style>| style.map(|style| Arc::new(style.pattern.clone()));
        Guess {
            format,
            fields: declared.fields,
            spelling: Spelling {
                zone: None,
                decimal: declared.forms.decimal,
                date: form(declared.forms.date),
                datetime: form(declared.forms.datetime),
            },
            zone: zone_of(&look.columns, &mut look.notes),
            delimiter: look.delimiter,
            encoding: look.encoding,
            sheets: look.sheets,
            query: None,
            nulls: declared.nulls,
            sampled: (!look.whole).then_some(SAMPLE_ROWS),
            notes: look.notes,
        }
    };
    if guess.fields.is_empty() {
        return Err(Error::new(format!(
            "{shown} has no column that can be declared"
        )));
    }
    Ok(guess)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delimiter_is_the_one_that_gives_even_rows() {
        let rows = |text: &'static str| text.split('\n').map(str::as_bytes).collect::<Vec<_>>();
        assert_eq!(find_delimiter(&rows("a,b,c\n1,2,3")), b',');
        assert_eq!(find_delimiter(&rows("a;b;c\n1,5;2;3")), b';');
        assert_eq!(find_delimiter(&rows("a\tb\n1\t2")), b'\t');
        assert_eq!(find_delimiter(&rows("a|b\n\"x,y\"|2")), b'|');
        assert_eq!(find_delimiter(&rows("only\none")), b',');
    }
}
