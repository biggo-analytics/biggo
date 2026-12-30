//! Reads JSON files: objects one after another, as a rule with a line for each, or the items
//! of one array. In a piece of a file the wanted fields of each object are found first, and
//! then each column is read from top to bottom.

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::RecordBatch;
use biggo_plan::read::{self, Read, Unread};
use biggo_plan::{Scan, Zone, nearest};
use rayon::prelude::*;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::csv::{line_end, line_of};
use crate::fields::{Fault, Notation, Nulls, Texts, shortened};
use crate::scan::{PIECE_BYTES, Pieces, Shape, Text, reading};
use crate::{Error, Result};

/// Where a file starts, after the byte order mark that some programs put there.
pub(crate) fn after_mark(data: &[u8]) -> usize {
    match data.starts_with(b"\xef\xbb\xbf") {
        true => 3,
        false => 0,
    }
}

/// If `data` is one JSON array, the range of what is between its brackets.
pub(crate) fn array_items(data: &[u8], file: &str) -> Result<Option<Range<usize>>> {
    let space = |byte: &u8| byte.is_ascii_whitespace();
    let start = after_mark(data);
    let Some(open) = data[start..].iter().position(|byte| !space(byte)) else {
        return Ok(None);
    };
    let open = start + open;
    if data[open] != b'[' {
        return Ok(None);
    }
    match data.iter().rposition(|byte| !space(byte)) {
        Some(close) if close > open && data[close] == b']' => Ok(Some(open + 1..close)),
        _ => Err(Error::new(format!(
            "{file} starts a JSON array with `[`, but does not end with `]`"
        ))),
    }
}

/// Finds the commas that are outside every string, object and array: in the items of a JSON
/// array, those between the items.
pub(crate) struct OuterCommas<'t> {
    text: &'t [u8],
    at: usize,
    depth: usize,
}

impl<'t> OuterCommas<'t> {
    pub(crate) fn of(text: &'t [u8]) -> Self {
        OuterCommas {
            text,
            at: 0,
            depth: 0,
        }
    }
}

impl Iterator for OuterCommas<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        while let Some(&byte) = self.text.get(self.at) {
            let at = self.at;
            self.at += 1;
            match byte {
                // A string ends at the first quote with no backslash before it that counts.
                b'"' => loop {
                    let rest = self.text.get(self.at..).unwrap_or_default();
                    let Some(stop) = memchr::memchr2(b'"', b'\\', rest) else {
                        self.at = self.text.len();
                        return None;
                    };
                    self.at += stop + 1;
                    match rest[stop] {
                        b'"' => break,
                        _ => self.at += 1,
                    }
                },
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                b',' if self.depth == 0 => return Some(at),
                _ => {}
            }
        }
        None
    }
}

/// Cuts a file into ranges of whole objects of about `target` bytes each.
struct Ranges {
    text: Arc<Text>,
    target: usize,
    /// What is between the brackets, if the file is an array.
    items: Option<Range<usize>>,
    /// Where the next range starts, unless there is none.
    start: usize,
    done: bool,
}

impl Ranges {
    fn new(text: Arc<Text>, items: Option<Range<usize>>, target: usize) -> Self {
        let start = items
            .as_ref()
            .map_or(after_mark(&text), |items| items.start);
        Ranges {
            text,
            target,
            items,
            start,
            done: false,
        }
    }
}

impl Iterator for Ranges {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let data: &[u8] = &self.text;
        if self.done {
            return None;
        }
        let start = self.start;
        if let Some(items) = &self.items {
            let mut commas = OuterCommas::of(&data[start..items.end]);
            let comma = commas.find(|&comma| comma >= self.target);
            return Some(match comma {
                Some(comma) => {
                    self.start = start + comma + 1;
                    start..start + comma
                }
                None => {
                    self.done = true;
                    start..items.end
                }
            });
        }
        // A line that begins with a brace begins an object. One that does not may belong to
        // the object above it.
        let mut end = start + self.target;
        while end < data.len() {
            end = line_end(data, end);
            if data.get(end) == Some(&b'{') {
                self.start = end;
                return Some(start..end);
            }
        }
        self.done = true;
        (start < data.len()).then_some(start..data.len())
    }
}

/// The values of the wanted fields of a run of objects, as they are written in the file.
struct Grid<'t, 'n> {
    names: &'n [&'n str],
    /// An object after another, each with a cell for every name: `None` where the object
    /// has no such field, or null in it.
    cells: Vec<Option<&'t str>>,
    /// Where each object starts in the text.
    starts: Vec<usize>,
    /// Which of the names were seen.
    seen: Vec<bool>,
    /// The fields of the last object, in its order, each with its place in `names`. Objects
    /// tend to have the same fields in the same order, so this finds most of them at once.
    keys: Vec<(Box<str>, Option<usize>)>,
    /// The names of the fields of all the objects, for messages. No more than `NAMED` are
    /// kept, since some programs use the names of fields as values.
    known: Vec<Box<str>>,
}

const NAMED: usize = 100;

impl<'t, 'n> Grid<'t, 'n> {
    fn new(names: &'n [&'n str]) -> Self {
        Grid {
            names,
            cells: Vec::new(),
            starts: Vec::new(),
            seen: vec![false; names.len()],
            keys: Vec::new(),
            known: Vec::new(),
        }
    }

    fn rows(&self) -> usize {
        self.starts.len()
    }

    /// Adds the object that is all of `text`, which starts at `start`.
    fn object(&mut self, text: &'t str, start: usize) -> serde_json::Result<()> {
        let row = self.cells.len();
        self.cells.resize(row + self.names.len(), None);
        let mut reader = serde_json::Deserializer::from_str(text);
        let read = Object { grid: self, row }.deserialize(&mut reader);
        match read.and_then(|()| reader.end()) {
            Ok(()) => {
                self.starts.push(start);
                Ok(())
            }
            Err(err) => {
                self.cells.truncate(row);
                Err(err)
            }
        }
    }

    /// Adds the objects of a piece, up to `most` of them. If something in it is no object,
    /// returns where it starts, and what is wrong.
    fn fill(&mut self, text: &'t str, array: bool, most: usize) -> Option<(usize, String)> {
        let each = if array { "item" } else { "line" };
        let wrong = |start: usize, part: &str, err: serde_json::Error| {
            let part = part.trim();
            let what = match part.starts_with('{') {
                true => {
                    // The reader ends with the place, of which only the column is new.
                    let reason = err.to_string();
                    let reason = reason.split(" at line ").next().unwrap_or(&reason);
                    format!("the {each} is not a whole JSON object: {reason}")
                }
                false => format!(
                    "every {each} must be one JSON object, but this one is {}",
                    shortened(part.lines().next().unwrap_or(""))
                ),
            };
            Some((start, what))
        };
        if array {
            let mut start = 0;
            let ends = OuterCommas::of(text.as_bytes()).chain([text.len()]);
            for end in ends {
                let item = &text[start..end];
                // An array with nothing in it has no items.
                let nothing = item.trim().is_empty() && end == text.len() && start == 0;
                if self.rows() == most || nothing {
                    return None;
                }
                if let Err(err) = self.object(item, start + leading(item)) {
                    return wrong(start + leading(item), item, err);
                }
                start = end + 1;
            }
            return None;
        }
        let mut at = 0;
        while at < text.len() && self.rows() < most {
            let end = line_end(text.as_bytes(), at);
            let line = &text[at..end];
            if line.trim().is_empty() {
                at = end;
                continue;
            }
            let Err(err) = self.object(line, at) else {
                at = end;
                continue;
            };
            // The object may go on on the lines below, or share its line with others.
            let start = at + leading(line);
            let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter();
            let next: Option<serde_json::Result<&RawValue>> = values.next();
            let read = match next {
                Some(Ok(value)) if value.get().starts_with('{') => self.object(value.get(), start),
                // One that goes on below may have what is wrong with it there.
                Some(Err(below)) if err.is_eof() => Err(below),
                _ => Err(err),
            };
            if let Err(err) = read {
                return wrong(start, line, err);
            }
            at += values.byte_offset();
        }
        None
    }
}

/// The number of bytes of space that `text` starts with.
fn leading(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// The raw text of the wanted values.
impl Texts for Grid<'_, '_> {
    fn text(&self, row: usize, column: usize) -> Option<&str> {
        self.cells[row * self.names.len() + column]
    }
}

/// Reads one object into the row of a grid whose cells start at `row`.
struct Object<'g, 't, 'n> {
    grid: &'g mut Grid<'t, 'n>,
    row: usize,
}

impl<'t> DeserializeSeed<'t> for Object<'_, 't, '_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'t>>(
        self,
        reader: D,
    ) -> std::result::Result<(), D::Error> {
        reader.deserialize_map(self)
    }
}

impl<'t> Visitor<'t> for Object<'_, 't, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'t>>(self, mut fields: A) -> std::result::Result<(), A::Error> {
        let grid = self.grid;
        let mut index = 0;
        while let Some(place) = fields.next_key_seed(Key {
            names: grid.names,
            keys: &mut grid.keys,
            known: &mut grid.known,
            index,
        })? {
            index += 1;
            let Some(place) = place else {
                fields.next_value::<IgnoredAny>()?;
                continue;
            };
            let value: &'t RawValue = fields.next_value()?;
            grid.seen[place] = true;
            grid.cells[self.row + place] = Some(value.get()).filter(|raw| *raw != "null");
        }
        Ok(())
    }
}

/// Reads the name of a field as its place among the wanted ones.
struct Key<'g, 'n> {
    names: &'n [&'n str],
    keys: &'g mut Vec<(Box<str>, Option<usize>)>,
    known: &'g mut Vec<Box<str>>,
    index: usize,
}

impl<'t> DeserializeSeed<'t> for Key<'_, '_> {
    type Value = Option<usize>;

    fn deserialize<D: serde::Deserializer<'t>>(
        self,
        reader: D,
    ) -> std::result::Result<Option<usize>, D::Error> {
        reader.deserialize_str(self)
    }
}

impl Visitor<'_> for Key<'_, '_> {
    type Value = Option<usize>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the name of a field")
    }

    fn visit_str<E>(self, key: &str) -> std::result::Result<Option<usize>, E> {
        if let Some((known, place)) = self.keys.get(self.index)
            && **known == *key
        {
            return Ok(*place);
        }
        let place = self.names.iter().position(|name| *name == key);
        self.keys.truncate(self.index);
        self.keys.push((key.into(), place));
        if self.known.len() < NAMED && !self.known.iter().any(|known| **known == *key) {
            self.known.push(key.into());
        }
        Ok(place)
    }
}

/// How JSON writes values: a text between quotes, with escapes in it, and others as they are.
struct Json {
    zone: Option<Zone>,
}

/// What a JSON string says, and any other value as it is written.
fn said(raw: &str) -> Read<Cow<'_, str>> {
    if !raw.starts_with('"') {
        return Ok(raw.into());
    }
    let inner = &raw[1..raw.len() - 1];
    if !inner.contains('\\') {
        return Ok(inner.into());
    }
    // The escapes of half a character make no text.
    let text: String = serde_json::from_str(raw).map_err(|_| Unread::Form)?;
    Ok(text.into())
}

impl Notation for Json {
    fn int(&self, raw: &str) -> Read<i64> {
        // A number in JSON is not an int or a float: `2.0` is 2.
        match raw.starts_with('"') {
            true => read::int(&said(raw)?),
            false => read::whole(raw),
        }
    }
    fn float(&self, raw: &str) -> Read<f64> {
        read::float(&said(raw)?)
    }
    fn decimal(&self, raw: &str) -> Read<i128> {
        read::decimal(&said(raw)?)
    }
    fn boolean(&self, raw: &str) -> Read<bool> {
        read::boolean(&said(raw)?)
    }
    fn date(&self, raw: &str) -> Read<i32> {
        read::date(&said(raw)?, self.zone)
    }
    fn datetime(&self, raw: &str) -> Read<i64> {
        read::datetime(&said(raw)?, self.zone)
    }
    fn duration(&self, raw: &str) -> Read<i64> {
        read::duration(&said(raw)?)
    }
    /// A number or a truth value is a string too: that of its text.
    fn string(&self, raw: &str, bytes: &mut Vec<u8>) -> Read<()> {
        if raw.starts_with(['{', '[']) {
            return Err(Unread::Form);
        }
        bytes.extend_from_slice(said(raw)?.as_bytes());
        Ok(())
    }
    fn is_blank(&self, raw: &str) -> bool {
        said(raw).is_ok_and(|text| text.trim().is_empty())
    }
}

/// A file of JSON objects. A field that an object lacks reads as null.
struct File {
    shape: Arc<Shape>,
    text: Arc<Text>,
    items: Option<Range<usize>>,
}

impl File {
    fn array(&self) -> bool {
        self.items.is_some()
    }

    fn text(&self, range: Range<usize>) -> Result<&str> {
        std::str::from_utf8(&self.text[range])
            .map_err(|_| Error::new(format!("{} is not UTF-8 text", self.shape.file)))
    }

    /// Says where in the file `at` is, for a message: on which line, or in which item.
    fn place(&self, at: usize) -> String {
        match &self.items {
            Some(items) => {
                let before = OuterCommas::of(&self.text[items.start..at]).count();
                format!("{}, item {}", self.shape.file, before + 1)
            }
            None => format!("{}, line {}", self.shape.file, line_of(&self.text, at)),
        }
    }

    /// Whether any object of the file has the field `name`.
    fn has(&self, name: &str) -> bool {
        let ranges = Ranges::new(self.text.clone(), self.items.clone(), PIECE_BYTES);
        let ranges: Vec<Range<usize>> = ranges.collect();
        ranges.into_par_iter().any(|range| {
            let names = [name];
            let mut grid = Grid::new(&names);
            let text = self.text(range).unwrap_or("");
            grid.fill(text, self.array(), usize::MAX);
            grid.seen[0]
        })
    }

    /// What to say of a field that no object of the file has. `others` are the names of
    /// fields that some do.
    fn no_field(&self, name: &str, others: &[&str]) -> Error {
        let file = &self.shape.file;
        let hint = match (self.inner_list(), nearest(name, others.iter().copied())) {
            (Some((list, count)), _) => format!(
                "the file is one object, whose field `{list}` holds a list of {count} objects: \
                 to read those, write that list to a file of its own"
            ),
            (None, Some(near)) => format!("did you mean `{near}`?"),
            (None, None) => format!("its fields are {}", others.join(", ")),
        };
        Error::new(format!("no object of {file} has a field `{name}`; {hint}"))
    }

    /// If the file is one object with a list of objects in it, as what a web service answers
    /// often is, the field that holds the list, and how many objects are in it.
    fn inner_list(&self) -> Option<(String, usize)> {
        use serde_json::{Map, Value};
        let text = &self.text[after_mark(&self.text)..];
        let one: Map<String, Value> = serde_json::from_slice(text).ok()?;
        one.into_iter().find_map(|(name, value)| match value {
            Value::Array(items) if !items.is_empty() && items.iter().all(Value::is_object) => {
                Some((name, items.len()))
            }
            _ => None,
        })
    }

    /// Reads a piece of the file. The first one also looks for wanted fields that are not in
    /// the file at all.
    fn read(&self, range: Range<usize>, first: bool, batches: &mut Vec<RecordBatch>) -> Result<()> {
        let shape = &*self.shape;
        let names: Vec<&str> = shape.read.fields.iter().map(|field| &*field.name).collect();
        let mut grid = Grid::new(&names);
        let text = self.text(range.clone())?;
        let wrong = grid.fill(text, self.array(), shape.most());
        if first && grid.rows() > 0 {
            // A field that may be missing may be missing everywhere: programs leave out the
            // fields that have no value. But when a field has the name of a wanted one but
            // for a letter, or none of the wanted ones is there, the type is wrong.
            let known = grid.known.iter().map(|name| &**name);
            let undeclared: Vec<&str> = known
                .filter(|name| shape.declares(name).is_none())
                .collect();
            let none = !grid.seen.contains(&true);
            let fields = shape.read.fields.iter().zip(&grid.seen);
            for (field, _) in fields.filter(|(_, seen)| !**seen) {
                let suspect = none || nearest(&field.name, undeclared.iter().copied()).is_some();
                if suspect && !self.has(&field.name) {
                    return Err(self.no_field(&field.name, &undeclared));
                }
            }
        }

        let places: Vec<usize> = (0..names.len()).collect();
        let notation = Json { zone: shape.zone };
        let rows = grid.rows();
        let bad = shape.rows(&grid, rows, &places, Nulls::None, &notation, batches)?;
        if let Some((row, place, fault)) = bad {
            let field = &shape.read.fields[place];
            // Which is the word for it when no object has the field.
            if matches!(fault, Fault::Missing(_)) && !self.has(&field.name) {
                let known: Vec<&str> = grid.known.iter().map(|name| &**name).collect();
                return Err(self.no_field(&field.name, &known));
            }
            let place = self.place(range.start + grid.starts[row]);
            return Err(Error::new(format!(
                "{place}: {}",
                fault.message(field, "field")
            )));
        }
        match wrong {
            Some((at, what)) => {
                let place = self.place(range.start + at);
                Err(Error::new(format!("{place}: {what}")))
            }
            None => Ok(()),
        }
    }
}

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let text = Arc::new(Text::open(scan)?);
    let items = text.read(&scan.display_path, |text| {
        array_items(text, &scan.display_path)
    })?;
    let ranges = Ranges::new(text.clone(), items.clone(), PIECE_BYTES);
    let file = Arc::new(File {
        shape: shape.clone(),
        text,
        items,
    });
    let pieces = ranges.enumerate().map(move |(index, range)| {
        let (text, shown) = (file.text.clone(), file.shape.file.clone());
        let file = file.clone();
        reading(&text, &shown, move |batches| {
            file.read(range, index == 0, batches)
        })
    });
    Ok(Box::new(pieces))
}

#[cfg(test)]
mod tests {
    use biggo_plan::{ColType, DataType, Field};

    use super::*;

    /// Reads a text as a file cut into pieces of about `target` bytes: the rows as text, and
    /// the message if there is one.
    fn read(text: &str, fields: &[(&str, ColType)], target: usize) -> (Vec<String>, String) {
        let fields = fields
            .iter()
            .map(|(name, ty)| Field::new(*name, *ty))
            .collect();
        let shape = Arc::new(Shape::plain("x.json", fields));
        let text = Arc::new(Text::Held(text.as_bytes().to_vec()));
        let mut batches = Vec::new();
        let mut run = || {
            let items = array_items(&text, "x.json")?;
            let ranges = Ranges::new(text.clone(), items.clone(), target);
            let file = File {
                shape: shape.clone(),
                text: text.clone(),
                items,
            };
            for (index, range) in ranges.enumerate() {
                file.read(range, index == 0, &mut batches)?;
            }
            Ok(())
        };
        let message = run().err().map_or(String::new(), |err: Error| err.message);
        let mut rows = Vec::new();
        for batch in &batches {
            let texts = batch.columns().iter().map(|column| {
                let texts = crate::expr::to_strings(column).unwrap();
                let texts = arrow::array::AsArray::as_string::<i32>(&texts).iter();
                texts.map(|text| text.unwrap_or("-").to_string()).collect()
            });
            let texts: Vec<Vec<String>> = texts.collect();
            for row in 0..batch.num_rows() {
                let row: Vec<&str> = texts.iter().map(|column| &*column[row]).collect();
                rows.push(row.join(" "));
            }
        }
        (rows, message)
    }

    const INT: ColType = ColType::required(DataType::Int);
    const TEXT: ColType = ColType::nullable(DataType::Str);

    #[test]
    fn objects_are_found_however_they_are_laid_out() {
        let rows = ["1 a,b", "2 }{", "3 -", "4 \"q\"", "5 c"];
        let lines = r#"{"id":1,"s":"a,b"}
{"s":"}{","id":2,"more":[{"id":9},"]"]}

{"id":3,"s":null}
{"id":4,"s":"\"q\""}
{"id":5,"s":"c","more":{"id":7}}"#;
        let array = format!(
            "[{}]",
            lines.trim().replace("\n\n", "\n").replace('\n', ",\n")
        );
        let wide = lines.replace(r#"{"id":4,"#, "{\n  \"id\": 4,\n  ");
        let texts = [
            lines.to_string(),
            lines.replace('\n', "\r\n") + "\r\n",
            lines.replace("\n\n", " ").replace('\n', ""),
            wide,
            array.clone(),
            format!(" \n{} \n", array.replace(",\n", " , \n ")),
            format!("\u{feff}{lines}"),
            format!("\u{feff}{array}"),
        ];
        for text in &texts {
            // Pieces are cut at whole objects, wherever the size that is wanted falls.
            for target in [1, 5, 20, 33, 60, 1000] {
                let found = read(text, &[("id", INT), ("s", TEXT)], target);
                assert_eq!(found.1, "", "{text} cut at {target}");
                assert_eq!(found.0, rows, "{text} cut at {target}");
            }
        }
        for empty in ["", "\n", "[]", " [ \n ] "] {
            assert_eq!(read(empty, &[("id", INT)], 10), (vec![], String::new()));
        }
    }

    #[test]
    fn a_message_says_where_a_value_is() {
        let message = |text: &str, ty| {
            let (rows, message) = read(text, &[("id", ty)], 1000);
            (rows.len(), message)
        };
        let lines = "{\"id\":1}\n\n{\"id\":1.75}\n";
        let fraction = "cannot read '1.75' as an int for field `id`; it has digits after the \
                        point, so read it as `float` or `decimal`";
        assert_eq!(
            message(lines, INT),
            (1, format!("x.json, line 3: {fraction}"))
        );
        let array = "[{\"id\":1},{\"id\":2.0},\n{\"id\":1.75}]";
        assert_eq!(
            message(array, INT),
            (2, format!("x.json, item 3: {fraction}"))
        );
        assert_eq!(
            message("{\"id\":1}\n{\"id\":\"one\"}", INT),
            (
                1,
                "x.json, line 2: cannot read \"one\" as an int for field `id`".into()
            )
        );
        assert_eq!(
            message("{\"id\":1}\n{\"id\":null}", INT),
            (
                1,
                "x.json, line 2: field `id` has no value, but is declared `int`; \
                 declare it `int?`"
                    .into()
            )
        );
        assert_eq!(
            message("{\"id\":{}}", TEXT),
            (
                0,
                "x.json, line 1: cannot read '{}' as a string for field `id`".into()
            )
        );
        assert_eq!(
            message("{\"id\":1}\n5\n", INT),
            (
                1,
                "x.json, line 2: every line must be one JSON object, but this one is 5".into()
            )
        );
        assert_eq!(
            message("[{\"id\":1},[2]]", INT),
            (
                1,
                "x.json, item 2: every item must be one JSON object, but this one is [2]".into()
            )
        );
        let (rows, cut) = message("{\"id\":1}\n{\"id\":2\n", INT);
        assert!(
            rows == 1 && cut.starts_with("x.json, line 2: the line is not a whole"),
            "{cut}"
        );
    }

    #[test]
    fn a_field_that_no_object_has_is_a_mistake() {
        let optional = ColType::nullable(DataType::Float);
        let lines = "{\"id\":1,\"total\":5}\n{\"id\":2,\"note\":\"x\"}\n";
        let message = |fields: &[(&str, ColType)]| read(lines, fields, 1000).1;
        assert_eq!(
            message(&[("id", INT), ("totl", optional)]),
            "no object of x.json has a field `totl`; did you mean `total`?"
        );
        assert_eq!(
            message(&[("name", TEXT)]),
            "no object of x.json has a field `name`; its fields are id, total, note"
        );
        assert_eq!(
            message(&[("id", INT), ("price", INT)]),
            "no object of x.json has a field `price`; its fields are id, total, note"
        );
        // One that is left out where it has no value may be left out everywhere.
        assert_eq!(message(&[("id", INT), ("discount", optional)]), "");
        // A later object has it.
        assert_eq!(message(&[("note", TEXT)]), "");

        let answer = r#"{"page":1,"next":null,"data":[{"id":1},{"id":2}]}"#;
        let (rows, message) = read(answer, &[("id", INT)], 1000);
        assert!(rows.is_empty());
        assert!(
            message.contains("whose field `data` holds a list of 2 objects"),
            "{message}"
        );
    }

    #[test]
    fn commas_inside_an_item_do_not_end_it() {
        let commas = |text: &str| OuterCommas::of(text.as_bytes()).collect::<Vec<_>>();
        assert_eq!(commas("1,2"), [1]);
        assert_eq!(commas(r#"{"a":[1,2]},"x,\"y",3"#), [11, 19]);
        assert_eq!(commas(r#""\\",5"#), [4]);
        assert!(commas("\"never closed, or so").is_empty());
    }
}
