//! Works out the columns of a file from what is in it, so that the row type a program needs
//! can be written for the person instead of by them.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use arrow::datatypes::DataType as ArrowType;
use biggo_plan::read::{self, Unread};
use biggo_plan::{ColType, DataType, Field, Format, Zone, scalar};
use calamine::DataRef;
use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};

use crate::csv::{Place, after_blank_lines, header_names, line_end, line_of, row_end};
use crate::fields::shortened;
use crate::guard::guarded;
use crate::json::{OuterCommas, after_mark, array_items};
use crate::scan::Text;
use crate::{Error, Result, excel};

/// The rows that the types of a text file are worked out from.
pub const SAMPLE_ROWS: usize = 10_000;

type Object = serde_json::Map<String, serde_json::Value>;

/// The bytes of a JSON array that are looked through for its first items.
const SAMPLE_BYTES: usize = 16 << 20;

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
    /// The rows that were looked at, if that may not be all of them.
    pub sampled: Option<usize>,
    /// What the reader of the result should know: columns left out, and columns whose
    /// values could be read as more than the type they were given.
    pub notes: Vec<String>,
}

/// What the values of a column seen so far can all be read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// No value yet.
    Unknown,
    Bool,
    Int,
    Float,
    Date,
    DateTime,
    Str,
}

impl Kind {
    /// What values of both kinds can be read as.
    fn with(self, other: Kind) -> Kind {
        use Kind::*;
        match (self, other) {
            (Unknown, kind) | (kind, Unknown) => kind,
            (a, b) if a == b => a,
            (Int, Float) | (Float, Int) => Float,
            (Date, DateTime) | (DateTime, Date) => DateTime,
            _ => Str,
        }
    }

    fn dtype(self) -> DataType {
        match self {
            Kind::Bool => DataType::Bool,
            Kind::Int => DataType::Int,
            Kind::Float => DataType::Float,
            Kind::Date => DataType::Date,
            Kind::DateTime => DataType::DateTime,
            Kind::Unknown | Kind::Str => DataType::Str,
        }
    }
}

/// The digits of `text` as a number, if it is nothing but `count` digits.
fn digits(text: &str, count: usize) -> Option<i64> {
    let plain = text.len() == count && text.bytes().all(|byte| byte.is_ascii_digit());
    plain.then(|| text.parse().ok()).flatten()
}

/// What a text of a file can be read as. A number that starts with a zero, as a postal code
/// or a telephone number does, stays text: as a number it would lose the zero.
fn kind_of(text: &str) -> Kind {
    if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false") {
        return Kind::Bool;
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let whole = unsigned.split(['.', 'e', 'E']).next().unwrap_or("");
    let padded = whole.len() > 1 && whole.starts_with('0');
    if !unsigned.is_empty() && unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return match text.parse::<i64>() {
            Ok(_) if !padded => Kind::Int,
            _ => Kind::Str,
        };
    }
    let numeric =
        |byte: u8| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E');
    let number = unsigned.starts_with(|first: char| first.is_ascii_digit() || first == '.')
        && text.bytes().all(numeric)
        && text.parse::<f64>().is_ok();
    if (number && !padded) || matches!(text, "NaN" | "inf" | "-inf") {
        return Kind::Float;
    }
    match read::datetime(text, None) {
        Ok(_) if text.contains(':') => Kind::DateTime,
        Ok(_) => Kind::Date,
        // A time with an offset is a datetime once a zone is named.
        Err(Unread::Offset) => Kind::DateTime,
        Err(_) => Kind::Str,
    }
}

/// The zone that the offset at the end of a time names: `UTC` or as in `+07:00`. `None` if
/// the time has no offset.
fn offset_of(text: &str) -> Option<String> {
    if read::datetime(text, None) != Err(Unread::Offset) {
        return None;
    }
    let text = text.split('[').next().unwrap_or(text).trim_end();
    // The sign of an offset stands after the time, whose parts have colons between them.
    let clock = text.find(':')?;
    let sign = text[clock..].rfind(['+', '-']);
    let zone = sign.and_then(|sign| Zone::named(&text[clock + sign..]).ok());
    Some(match zone.map(|zone| zone.to_string()) {
        Some(zone) if zone != "+00:00" => zone,
        _ => "UTC".to_string(),
    })
}

/// What is known of one column while its values are looked at.
#[derive(Clone)]
struct Column {
    name: String,
    kind: Kind,
    missing: bool,
    /// A value that made the column text, to show what is in it.
    example: Option<String>,
    /// Whether every value so far is a date written with slashes, dots or dashes between a
    /// day, a month and a year of four digits; and the largest of each part.
    day_first: Option<[i64; 3]>,
    /// The zones of the offsets that times come with.
    zones: BTreeSet<String>,
}

impl Column {
    fn new(name: String) -> Self {
        Column {
            name,
            kind: Kind::Unknown,
            missing: false,
            example: None,
            day_first: Some([0; 3]),
            zones: BTreeSet::new(),
        }
    }

    /// Takes note of a value, which can be read as `kind`.
    fn see(&mut self, text: &str, kind: Kind) {
        self.kind = self.kind.with(kind);
        if self.kind == Kind::Str && self.example.is_none() {
            self.example = Some(text.to_string());
        }
        if kind == Kind::DateTime {
            self.zones.extend(offset_of(text));
        }
        self.day_first = self.day_first.and_then(|largest| {
            let parts: Vec<&str> = text.split(['/', '.', '-']).collect();
            let [first, second, year] = parts[..] else {
                return None;
            };
            let part = |text: &str| {
                let short = (1..=2).contains(&text.len());
                short.then(|| digits(text, text.len())).flatten()
            };
            let (first, second, year) = (part(first)?, part(second)?, digits(year, 4)?);
            Some([
                largest[0].max(first),
                largest[1].max(second),
                largest[2].max(year),
            ])
        });
    }

    fn missing(&mut self) {
        self.missing = true;
    }

    /// How a column of text that holds dates written another way can be read as dates.
    fn date_hint(&self) -> Option<String> {
        let [first, second, year] = self.day_first.filter(|_| self.kind == Kind::Str)?;
        let example = self.example.as_deref()?;
        let separator = example.chars().find(|c| !c.is_ascii_digit())?;
        // The part that goes above 12 is the day. When neither does, the day comes first,
        // as it does in most of the world.
        let order = match (first > 12, second > 12) {
            (false, true) => ["%m", "%d"],
            _ => ["%d", "%m"],
        };
        let pattern = format!("{}{separator}{}{separator}%Y", order[0], order[1]);
        // A year far ahead of today is counted in the Buddhist era.
        let era = if year > 2400 {
            ", era = \"buddhist\""
        } else {
            ""
        };
        let name = biggo_plan::Name(&self.name);
        Some(format!(
            "`{}` holds dates written like {example}: \
             parse_date({name}, \"{pattern}\"{era}) reads them",
            self.name
        ))
    }

    fn field(&self) -> Field {
        let nullable = self.missing || self.kind == Kind::Unknown;
        Field::new(&*self.name, ColType::new(self.kind.dtype(), nullable))
    }
}

/// The fields of the columns that can be declared, and notes on those that cannot: a row
/// type cannot have a column without a name, or two of one name.
fn declare(columns: &[Column], notes: &mut Vec<String>) -> Vec<Field> {
    let mut fields: Vec<Field> = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        if column.name.is_empty() {
            notes.push(format!("column {} has no name, and is left out", index + 1));
        } else if fields.iter().any(|field| *field.name == *column.name) {
            notes.push(format!(
                "column {} is the second named `{}`, and is left out",
                index + 1,
                column.name
            ));
        } else {
            fields.push(column.field());
            notes.extend(column.date_hint());
        }
    }
    fields
}

/// The zone to read the times of a file by, with a note on what it decides. When all of them
/// have one offset, that is the clock they were written by.
fn zone_of(columns: &[Column], notes: &mut Vec<String>) -> Option<String> {
    let timed = |column: &&Column| column.kind == Kind::DateTime && !column.zones.is_empty();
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

/// What `infer` finds in the text of a file.
fn of_text(
    path: &Path,
    shown: &str,
    infer: impl FnOnce(&[u8], &str) -> Result<Guess>,
) -> Result<Guess> {
    let text = Text::of(crate::open(path, shown)?, shown)?;
    if text.is_empty() {
        return Err(Error::new(format!("{shown} is empty")));
    }
    text.read(shown, |text| infer(text, shown))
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

fn infer_csv(text: &[u8], shown: &str, known: &Known) -> Result<Guess> {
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
    let mut columns: Vec<Column> = names.into_iter().map(Column::new).collect();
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
            match value.trim().is_empty() {
                true => column.missing(),
                false => column.see(value, kind_of(value)),
            }
        }
    }
    let mut notes = Vec::new();
    let fields = declare(&columns, &mut notes);
    Ok(Guess {
        format: Format::Csv,
        fields,
        zone: zone_of(&columns, &mut notes),
        delimiter,
        encoding: marked.filter(|_| known.encoding.is_none()),
        sheets: Vec::new(),
        query: None,
        sampled: (!whole).then_some(SAMPLE_ROWS),
        notes,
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

fn infer_json(text: &[u8], shown: &str) -> Result<Guess> {
    let (objects, whole) = sample_objects(text, shown)?;
    let mut columns: Vec<Column> = Vec::new();
    let mut nested: Vec<String> = Vec::new();
    for (rows, object) in objects.iter().enumerate() {
        for (name, value) in object {
            let at = match columns.iter().position(|column| column.name == *name) {
                Some(at) => at,
                None => {
                    let mut column = Column::new(name.clone());
                    // The objects before this one do not have the field.
                    column.missing = rows > 0;
                    columns.push(column);
                    columns.len() - 1
                }
            };
            let column = &mut columns[at];
            use serde_json::Value;
            match value {
                Value::Null => column.missing(),
                Value::Bool(_) => column.kind = column.kind.with(Kind::Bool),
                Value::Number(number) if number.is_i64() => {
                    column.kind = column.kind.with(Kind::Int);
                }
                Value::Number(_) => column.kind = column.kind.with(Kind::Float),
                // In JSON a number in quotes was written as text, and stays text.
                Value::String(text) => match kind_of(text) {
                    kind @ (Kind::Date | Kind::DateTime) => column.see(text, kind),
                    _ => column.see(text, Kind::Str),
                },
                Value::Array(_) | Value::Object(_) => {
                    if !nested.contains(name) {
                        nested.push(name.clone());
                    }
                }
            }
        }
        for column in &mut columns {
            if !object.contains_key(&column.name) {
                column.missing();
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
    let fields = declare(&columns, &mut notes);
    Ok(Guess {
        format: Format::Json,
        fields,
        zone: zone_of(&columns, &mut notes),
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        query: None,
        sampled: (!whole).then_some(SAMPLE_ROWS),
        notes,
    })
}

fn infer_parquet(path: &Path, shown: &str) -> Result<Guess> {
    let file = crate::open(path, shown)?;
    let metadata = ArrowReaderMetadata::load(&file, ArrowReaderOptions::new())
        .map_err(|err| Error::new(format!("{shown} is not a Parquet file: {err}")))?;
    let mut notes = Vec::new();
    let mut fields = Vec::new();
    let mut zones = BTreeSet::new();
    for field in metadata.schema().fields() {
        use ArrowType::*;
        let name = field.name();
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
                    zones.insert(known.unwrap_or_else(|_| "UTC".to_string()));
                    notes.push(format!(
                        "`{name}` holds moments: `zone` says by whose clocks they are read"
                    ));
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
        let ty = ColType::new(dtype, field.is_nullable());
        fields.push(Field::new(name.as_str(), ty));
    }
    let zone = match zones.len() {
        2.. => Some("UTC".to_string()),
        _ => zones.into_iter().next(),
    };
    Ok(Guess {
        format: Format::Parquet,
        fields,
        zone,
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        query: None,
        sampled: None,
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
    if !path.exists() {
        return Err(Error::new(format!(
            "cannot open {shown}: there is no such file"
        )));
    }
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
    let named = columns.iter().map(|(name, ..)| Column::new(name.clone()));
    let mut held: Vec<Column> = named.collect();
    let mut rows = statement.query([]).map_err(fail)?;
    while let Some(row) = rows.next().map_err(fail)? {
        for (index, column) in held.iter_mut().enumerate() {
            use rusqlite::types::ValueRef;
            let found = match row.get_ref(index).map_err(fail)? {
                ValueRef::Null => Kind::Unknown,
                ValueRef::Integer(_) => Kind::Int,
                ValueRef::Real(_) => Kind::Float,
                ValueRef::Text(text) => {
                    let text = String::from_utf8_lossy(text);
                    let kind = match kind_of(&text) {
                        kind @ (Kind::Date | Kind::DateTime) => kind,
                        _ => Kind::Str,
                    };
                    column.see(&text, kind);
                    continue;
                }
                ValueRef::Blob(_) => Kind::Str,
            };
            column.kind = column.kind.with(found);
        }
    }
    let fields = columns
        .drain(..)
        .zip(&held)
        .map(|((name, declared, nullable), held)| {
            let dtype = match (declared, held.kind) {
                // A database has no type for dates: they are kept as text.
                (Some(DataType::Str), Kind::Date | Kind::DateTime) => held.kind.dtype(),
                (Some(declared), _) => declared,
                (None, held) => held.dtype(),
            };
            Field::new(&*name, ColType::new(dtype, nullable))
        });
    let fields: Vec<Field> = fields.collect();
    let timed = |column: &Column| {
        let field = fields.iter().find(|field| *field.name == *column.name);
        field.is_some_and(|field| matches!(field.ty.dtype, DataType::DateTime | DataType::Date))
    };
    held.retain(timed);
    let mut notes = Vec::new();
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
        sampled: None,
        notes,
    })
}

fn infer_excel(path: &Path, shown: &str, known: &Known) -> Result<Guess> {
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
            .map(|(place, number)| (place, Column::new(format!("column_{number}"))))
            .collect(),
        None => {
            let names = excel::header(&cells);
            next = rows.next(&mut cells)?;
            let named = names.into_iter();
            named
                .map(|(place, name)| (place, Column::new(name)))
                .collect()
        }
    };
    let mut seen = 0;
    while next.is_some() && seen < SAMPLE_ROWS {
        seen += 1;
        for (place, column) in &mut columns {
            let cell = excel::cell_in(&cells, *place);
            let Some(text) = excel::text(cell).filter(|text| !text.trim().is_empty()) else {
                column.missing();
                continue;
            };
            // A cell knows what it holds, so text that looks like a number stays text.
            let kind = match cell {
                DataRef::String(_) | DataRef::SharedString(_) => match kind_of(&text) {
                    kind @ (Kind::Date | Kind::DateTime) => kind,
                    _ => Kind::Str,
                },
                _ => kind_of(&text),
            };
            column.see(&text, kind);
        }
        next = rows.next(&mut cells)?;
    }
    let columns: Vec<Column> = columns.into_iter().map(|(_, column)| column).collect();
    let mut notes = Vec::new();
    let fields = declare(&columns, &mut notes);
    Ok(Guess {
        format: Format::Excel,
        fields,
        zone: zone_of(&columns, &mut notes),
        delimiter: b',',
        encoding: None,
        sheets,
        query: None,
        sampled: next.is_some().then_some(SAMPLE_ROWS),
        notes,
    })
}

/// The format that the name of a file says it is in.
pub fn format_of(path: &Path) -> Option<Format> {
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

/// Works out the columns of the file at `path`, which messages call `shown`.
pub fn infer(path: &Path, shown: &str, known: &Known) -> Result<Guess> {
    let Some(format) = format_of(path) else {
        return Err(Error::new(format!(
            "cannot tell what kind of file {shown} is from its name; the kinds are known by \
             .csv, .tsv, .txt, .json, .jsonl, .ndjson, .parquet, .xlsx, .xls, .ods, .db, \
             .sqlite and .sqlite3"
        )));
    };
    let guess = guarded(shown, || match format {
        Format::Csv => of_text(path, shown, |text, shown| infer_csv(text, shown, known)),
        Format::Json => of_text(path, shown, infer_json),
        Format::Parquet => infer_parquet(path, shown),
        Format::Sqlite => infer_sqlite(path, shown, known),
        Format::Excel => infer_excel(path, shown, known),
        Format::Postgres | Format::Mysql => {
            unreachable!("no name of a file says it is a server")
        }
    })?;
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
    fn a_text_is_read_as_the_narrowest_type_that_holds_it() {
        let kinds = [
            ("12", Kind::Int),
            ("-7", Kind::Int),
            ("0", Kind::Int),
            ("1.5", Kind::Float),
            ("-0.25", Kind::Float),
            ("1e6", Kind::Float),
            (".5", Kind::Float),
            ("NaN", Kind::Float),
            ("true", Kind::Bool),
            ("FALSE", Kind::Bool),
            ("2026-01-31", Kind::Date),
            ("2026-01-31T08:30:00", Kind::DateTime),
            ("2026-01-31 08:30:00.25", Kind::DateTime),
            // Numbers that would lose a zero, or do not fit, and dates that do not exist.
            ("007", Kind::Str),
            ("0812345678", Kind::Str),
            ("00.5", Kind::Str),
            ("123456789012345678901", Kind::Str),
            ("2026-02-30", Kind::Str),
            ("2026-01-31T25:00:00", Kind::Str),
            ("31/01/2026", Kind::Str),
            ("1,000", Kind::Str),
            ("-", Kind::Str),
            ("e5", Kind::Str),
            ("north", Kind::Str),
        ];
        for (text, kind) in kinds {
            assert_eq!(kind_of(text), kind, "{text}");
        }
    }

    #[test]
    fn kinds_widen_as_values_are_seen() {
        assert_eq!(Kind::Unknown.with(Kind::Int), Kind::Int);
        assert_eq!(Kind::Int.with(Kind::Float), Kind::Float);
        assert_eq!(Kind::Date.with(Kind::DateTime), Kind::DateTime);
        assert_eq!(Kind::Int.with(Kind::Date), Kind::Str);
        assert_eq!(Kind::Bool.with(Kind::Int), Kind::Str);
    }

    #[test]
    fn the_delimiter_is_the_one_that_gives_even_rows() {
        let rows = |text: &'static str| text.split('\n').map(str::as_bytes).collect::<Vec<_>>();
        assert_eq!(find_delimiter(&rows("a,b,c\n1,2,3")), b',');
        assert_eq!(find_delimiter(&rows("a;b;c\n1,5;2;3")), b';');
        assert_eq!(find_delimiter(&rows("a\tb\n1\t2")), b'\t');
        assert_eq!(find_delimiter(&rows("a|b\n\"x,y\"|2")), b'|');
        assert_eq!(find_delimiter(&rows("only\none")), b',');
    }

    #[test]
    fn dates_written_another_way_get_a_hint() {
        let mut column = Column::new("paid on".to_string());
        ["05/01/2569", "31/12/2568"]
            .iter()
            .for_each(|text| column.see(text, kind_of(text)));
        let hint = column.date_hint().unwrap();
        let reads = "parse_date(`paid on`, \"%d/%m/%Y\", era = \"buddhist\") reads them";
        assert!(hint.ends_with(reads), "{hint}");

        let mut column = Column::new("day".to_string());
        ["1.25.2026", "12.31.2025"]
            .iter()
            .for_each(|text| column.see(text, kind_of(text)));
        assert!(column.date_hint().unwrap().contains("\"%m.%d.%Y\")"));

        let mut column = Column::new("code".to_string());
        ["05/01/2569", "n/a"]
            .iter()
            .for_each(|text| column.see(text, kind_of(text)));
        assert_eq!(column.date_hint(), None);
    }
}
