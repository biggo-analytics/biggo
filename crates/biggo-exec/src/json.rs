//! Reads JSON files: objects one after another, as a rule with a line for each, or the items
//! of one array. In a piece of a file the wanted fields of each object are found first, and
//! then each column is read from top to bottom.

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use biggo_plan::read::{self, Read, Unread};
use biggo_plan::{JsonPath, Quoted, Scan, Spelling, Step, nearest};
use rayon::prelude::*;
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::csv::{line_end, line_of};
use crate::cuts::{Items, OuterCommas, closing, opening};
use crate::fields::{Fault, Notation, Nulls, Texts, shortened};
use crate::outline::{List, Outline};
use crate::packed::{Cut, Packing, Parts, Unpacked};
use crate::scan::{Batches, Cells, PIECE_BYTES, Piece, Pieces, Shape, Text, failed, reading};
use crate::wanted::{Reader, Seen, Wanted};
use crate::{Error, Result};

/// Where a file starts, after the byte order mark that some programs put there.
pub(crate) fn after_mark(data: &[u8]) -> usize {
    match data.starts_with(b"\xef\xbb\xbf") {
        true => 3,
        false => 0,
    }
}

/// Whether what starts like this is a JSON array.
pub(crate) fn starts_array(data: &[u8]) -> bool {
    let mut text = data[after_mark(data)..].iter();
    text.find(|byte| !byte.is_ascii_whitespace()) == Some(&b'[')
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

/// Cuts a file into ranges of whole objects of about `target` bytes each.
struct Ranges {
    text: Arc<Text>,
    target: usize,
    /// How a list is cut, if the objects are in one.
    items: Option<Items>,
    /// Where the next range starts, unless there is none, in a file of lines.
    start: Option<usize>,
}

impl Ranges {
    /// The ranges of `text`, or of what is between the brackets of a list in it.
    fn new(text: Arc<Text>, list: Option<Range<usize>>, target: usize) -> Self {
        Ranges {
            start: Some(after_mark(&text)),
            text,
            target,
            items: list.map(|list| Items::new(list, target)),
        }
    }
}

impl Iterator for Ranges {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let data: &[u8] = &self.text;
        if let Some(items) = &mut self.items {
            return items.next(data);
        }
        let start = self.start.take()?;
        if let Some(end) = object_start(&data[start..], self.target) {
            self.start = Some(start + end);
            return Some(start..start + end);
        }
        (start < data.len()).then_some(start..data.len())
    }
}

/// Where the first line after `from` is that begins an object, as one does that begins with a
/// brace. One that does not may belong to the object above it.
fn object_start(data: &[u8], from: usize) -> Option<usize> {
    let mut end = from;
    while end < data.len() {
        end = line_end(data, end);
        if data.get(end) == Some(&b'{') {
            return Some(end);
        }
    }
    None
}

/// The objects of a packed file that are not in an array, cut as `Ranges` cuts them.
fn parts(
    unpacked: Unpacked,
    mut held: Vec<u8>,
    target: usize,
) -> Parts<impl FnMut(&[u8]) -> Cut + Send> {
    held.drain(..after_mark(&held));
    Parts::new(unpacked, held, 0, move |held| {
        match object_start(held, target) {
            Some(end) => Cut::At(end),
            None => {
                // Twice as far as was searched for nothing, since it is searched again.
                let searched = held.len().saturating_sub(target);
                Cut::Beyond(target + (2 * searched).max(target / 32))
            }
        }
    })
}

/// What is wanted of the objects of a file.
struct Wants {
    /// Of each row, with a cell for every column that is read.
    row: Wanted,
    /// Of the objects around the rows, if the rows are in lists inside them.
    around: Option<Around>,
}

/// What is wanted of an object that has a list of rows inside it.
struct Around {
    /// The way to the list.
    rows: JsonPath,
    /// The cells are those of the columns, of which it fills some, and one for the list.
    wanted: Wanted,
    list: usize,
    /// The columns whose values stand around the rows.
    columns: Vec<usize>,
    /// Whether one of these has the list in it, or is in the list.
    of_list: bool,
}

/// What a column is named after, if that stands around the rows and not in them: `page` for
/// `$.page`.
fn outermost(name: &str) -> Option<&str> {
    let outer = name.starts_with("$.") || name.starts_with("$[");
    (outer && JsonPath::new(name).is_ok()).then(|| name.strip_prefix("$.").unwrap_or(name))
}

impl Wants {
    /// Wants the columns `names` of the rows, which are in the lists at `rows` if that is given.
    fn new(names: &[&str], rows: Option<&JsonPath>) -> Self {
        let mut row = Wanted::new(names.len());
        let Some(rows) = rows else {
            for (cell, name) in names.iter().enumerate() {
                row.column(name, cell);
            }
            return Wants { row, around: None };
        };
        let list = names.len();
        let mut wanted = Wanted::new(list + 1);
        wanted.path(rows, list);
        let mut columns = Vec::new();
        let mut of_list = false;
        for (cell, name) in names.iter().enumerate() {
            match outermost(name) {
                Some(name) => {
                    wanted.column(name, cell);
                    columns.push(cell);
                    let steps = JsonPath::new(name).map_or(Vec::new(), |path| path.steps);
                    of_list |= steps.starts_with(&rows.steps) || rows.steps.starts_with(&steps);
                }
                None => row.column(name, cell),
            }
        }
        let around = Around {
            rows: rows.clone(),
            wanted,
            list,
            columns,
            of_list,
        };
        Wants {
            row,
            around: Some(around),
        }
    }
}

/// Where a row is: where the object starts that it is, or is in, and in that which item of the
/// list it is, counted from 1. That is 0 for one that is in no list.
#[derive(Clone, Copy)]
struct At {
    start: usize,
    item: usize,
}

/// Something that is no row where one should be: where it is, and what is to be said of it.
struct Wrong {
    at: At,
    what: String,
}

/// Why an object gives no rows.
enum Unfit {
    /// It is no object.
    Unread(serde_json::Error),
    /// Something is wrong with the list that they are in.
    Rows(Box<Wrong>),
}

impl From<serde_json::Error> for Unfit {
    fn from(err: serde_json::Error) -> Self {
        Unfit::Unread(err)
    }
}

/// What is wrong with a JSON text, without the place that the reader ends with.
fn reason(err: &serde_json::Error) -> String {
    let mut reason = err.to_string();
    if let Some(place) = reason.find(" at line ") {
        reason.truncate(place);
    }
    reason
}

/// What to say of `part`, a line or an item as `each` says, which `err` says is no object.
fn not_an_object(each: &str, part: &str, err: &serde_json::Error) -> String {
    let part = part.trim();
    match part.starts_with('{') {
        true => format!("the {each} is not a whole JSON object: {}", reason(err)),
        false => format!(
            "every {each} must be one JSON object, but this one is {}",
            shortened(part.lines().next().unwrap_or(""))
        ),
    }
}

/// The values that are wanted of a run of rows, as they are written in the file.
struct Grid<'t, 'w> {
    wants: &'w Wants,
    row: Reader<'w>,
    /// For the objects around the rows, and what is wanted of the last of them.
    around: Option<(Reader<'w>, Vec<Option<&'t str>>)>,
    /// Whether the rows are to be found in the lists of the objects.
    lists: bool,
    /// The number of objects that were looked through for lists.
    objects: usize,
    /// A row after another, each with `width` cells for its values: `None` where the row has no
    /// such field, or null in it.
    cells: Vec<Option<&'t str>>,
    width: usize,
    /// Where each row is.
    places: Vec<At>,
}

impl<'t, 'w> Grid<'t, 'w> {
    fn new(wants: &'w Wants) -> Self {
        let around = wants.around.as_ref();
        let around = around.map(|around| {
            let nothing = vec![None; around.wanted.cells];
            (Reader::new(&around.wanted), nothing)
        });
        Grid {
            wants,
            row: Reader::new(&wants.row),
            lists: around.is_some(),
            around,
            objects: 0,
            width: wants.row.cells,
            cells: Vec::new(),
            places: Vec::new(),
        }
    }

    fn rows(&self) -> usize {
        self.places.len()
    }

    /// Whether any row, or any object around the rows, had a value for the column, if only null.
    fn saw(&self, column: usize) -> bool {
        let around = self.around.as_ref();
        self.row.saw(column) || around.is_some_and(|(reader, _)| reader.saw(column))
    }

    /// Whether any object had the list for its rows, if only null.
    fn saw_list(&self) -> bool {
        match (&self.wants.around, &self.around) {
            (Some(around), Some((reader, _))) => reader.saw(around.list),
            _ => true,
        }
    }

    /// Adds the object that is all of `text`, which starts at `start`, or the rows in it, of
    /// which no more than `most` are wanted.
    fn object(
        &mut self,
        text: &'t str,
        start: usize,
        most: usize,
    ) -> std::result::Result<(), Unfit> {
        if self.lists {
            return self.list(text, start, most);
        }
        let row = self.cells.len();
        self.cells.resize(row + self.width, None);
        if let Err(err) = self.row.read(text, &mut self.cells[row..]) {
            self.cells.truncate(row);
            return Err(err.into());
        }
        self.add(row, At { start, item: 0 });
        Ok(())
    }

    /// Adds the rows in the list of the object that is all of `text`.
    fn list(&mut self, text: &'t str, start: usize, most: usize) -> std::result::Result<(), Unfit> {
        let (Some(around), Some((reader, values))) = (&self.wants.around, &mut self.around) else {
            return Ok(());
        };
        values.fill(None);
        reader.read(text, values)?;
        self.objects += 1;
        let Some(list) = values[around.list] else {
            return Ok(());
        };
        if !list.starts_with('[') {
            let rows = &around.rows;
            let what = format!(
                "`{rows}` must be a list of objects, but is {}",
                shortened(list)
            );
            let at = At { start, item: 0 };
            return Err(Unfit::Rows(Box::new(Wrong { at, what })));
        }
        let before = self.rows();
        let rows = Rows {
            grid: self,
            start,
            most,
        };
        let mut source = serde_json::Deserializer::from_str(list);
        let Err(err) = serde::Deserializer::deserialize_seq(&mut source, rows) else {
            return Ok(());
        };
        let index = self.rows() - before;
        let items: Vec<&RawValue> = serde_json::from_str(list)?;
        let item = items.get(index).map_or("", |item| item.get());
        let what = not_an_object("item", item, &err);
        let at = At {
            start,
            item: index + 1,
        };
        Err(Unfit::Rows(Box::new(Wrong { at, what })))
    }

    /// Adds the row whose cells start at `row`, of which those are still to be filled that have
    /// what stands around the rows.
    fn add(&mut self, row: usize, at: At) {
        if let (Some(around), Some((_, values))) = (&self.wants.around, &self.around) {
            for &column in &around.columns {
                self.cells[row + column] = values[column];
            }
        }
        self.places.push(at);
    }

    /// Adds the rows of a piece, up to `most` of them. If something in it is none, returns
    /// where that is, and what is wrong.
    fn fill(&mut self, text: &'t str, array: bool, most: usize) -> Option<Wrong> {
        let each = if array { "item" } else { "line" };
        let wrong = |start: usize, part: &str, err: &serde_json::Error| {
            let at = At { start, item: 0 };
            let what = not_an_object(each, part, err);
            Some(Wrong { at, what })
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
                let at = start + leading(item);
                match self.object(item, at, most) {
                    Ok(()) => start = end + 1,
                    Err(Unfit::Unread(err)) => return wrong(at, item, &err),
                    Err(Unfit::Rows(wrong)) => return Some(*wrong),
                }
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
            let err = match self.object(line, at, most) {
                Ok(()) => {
                    at = end;
                    continue;
                }
                Err(Unfit::Unread(err)) => err,
                Err(Unfit::Rows(wrong)) => return Some(*wrong),
            };
            // The object may go on on the lines below, or share its line with others.
            let start = at + leading(line);
            let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter();
            let next: Option<serde_json::Result<&RawValue>> = values.next();
            let read = match next {
                Some(Ok(value)) if value.get().starts_with('{') => {
                    self.object(value.get(), start, most)
                }
                // One that goes on below may have what is wrong with it there.
                Some(Err(below)) if err.is_eof() => {
                    if below.line() > 1 && !below.is_eof() {
                        let lines = text[at..].split_inclusive('\n').take(below.line() - 1);
                        let start = at + lines.map(str::len).sum::<usize>();
                        let what = format!("the JSON object is broken here: {}", reason(&below));
                        let at = At { start, item: 0 };
                        return Some(Wrong { at, what });
                    }
                    Err(below.into())
                }
                _ => Err(err.into()),
            };
            match read {
                Ok(()) => at += values.byte_offset(),
                Err(Unfit::Unread(err)) => return wrong(start, line, &err),
                Err(Unfit::Rows(wrong)) => return Some(*wrong),
            }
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
        self.cells[row * self.width + column]
    }
}

/// Reads a list of objects as rows of a grid.
struct Rows<'g, 't, 'w> {
    grid: &'g mut Grid<'t, 'w>,
    /// Where the object starts that the list is in.
    start: usize,
    most: usize,
}

impl<'t> Visitor<'t> for Rows<'_, 't, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of objects")
    }

    fn visit_seq<A: SeqAccess<'t>>(self, mut items: A) -> std::result::Result<(), A::Error> {
        let Rows { grid, start, most } = self;
        for item in 1.. {
            if grid.rows() == most {
                while items.next_element::<IgnoredAny>()?.is_some() {}
                break;
            }
            let row = grid.cells.len();
            grid.cells.resize(row + grid.width, None);
            let object = grid.row.object(&mut grid.cells[row..]);
            let read = items.next_element_seed(object);
            if let Ok(Some(())) = read {
                grid.add(row, At { start, item });
                continue;
            }
            grid.cells.truncate(row);
            return read.map(drop);
        }
        Ok(())
    }
}

/// How JSON writes values: a text between quotes, with escapes in it, and others as they are. The
/// forms that the program named are those of the texts.
struct Json(Spelling);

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
            true => self.0.int(&said(raw)?),
            false => read::whole(raw),
        }
    }
    fn float(&self, raw: &str) -> Read<f64> {
        match raw.starts_with('"') {
            true => self.0.float(&said(raw)?),
            false => read::float(raw),
        }
    }
    fn decimal(&self, raw: &str) -> Read<i128> {
        match raw.starts_with('"') {
            true => self.0.decimal(&said(raw)?),
            false => read::decimal(raw),
        }
    }
    fn boolean(&self, raw: &str) -> Read<bool> {
        read::boolean(&said(raw)?)
    }
    fn date(&self, raw: &str) -> Read<i32> {
        self.0.date(&said(raw)?)
    }
    fn datetime(&self, raw: &str) -> Read<i64> {
        self.0.datetime(&said(raw)?)
    }
    fn duration(&self, raw: &str) -> Read<i64> {
        match raw.starts_with('"') {
            true => self.0.duration(&said(raw)?),
            false => read::duration(raw),
        }
    }
    /// Any other value is a string too: that of its text.
    fn string(&self, raw: &str, bytes: &mut Vec<u8>) -> Read<()> {
        bytes.extend_from_slice(said(raw)?.as_bytes());
        Ok(())
    }
    fn is_blank(&self, raw: &str) -> bool {
        said(raw).is_ok_and(|text| text.trim().is_empty())
    }
}

/// What stands around the rows of a file that is one object with a list of them in it: the
/// values that `Around` wants.
struct Frame {
    values: Vec<Option<String>>,
    seen: Seen,
}

impl Frame {
    /// If `text` is one object with the list of its rows in it, what is between the brackets of
    /// the list, and what stands around it.
    fn of(text: &[u8], around: &Around) -> Option<(Range<usize>, Frame)> {
        if around.of_list {
            return None;
        }
        let start = after_mark(text);
        let open = start + opening(&text[start..], &around.rows)?;
        let close = closing(text, open + 1, 0)?;
        let end = closing(text, close + 1, around.rows.steps.len() - 1)?;
        if !text[end + 1..].trim_ascii().is_empty() {
            return None;
        }
        // The object without its rows is read as others are, and has to be one.
        let object = [&text[start..=open], &text[close..=end]].concat();
        let object = String::from_utf8(object).ok()?;
        let mut reader = Reader::new(&around.wanted);
        let mut values = vec![None; around.wanted.cells];
        reader.read(&object, &mut values).ok()?;
        // Of two lists with one name the last counts, and that is another one.
        let place = |value: &str| value.as_ptr() as usize - object.as_ptr() as usize;
        if values[around.list].map(place) != Some(open - start) {
            return None;
        }
        let frame = Frame {
            values: values
                .iter()
                .map(|value| value.map(str::to_string))
                .collect(),
            seen: reader.seen,
        };
        Some((open + 1..close, frame))
    }
}

/// Whether nothing follows the first object of a text, as far as can be seen: the text may have
/// been cut short.
pub(crate) fn is_alone(text: &[u8]) -> bool {
    let start = after_mark(text);
    let start = start + text[start..].len() - text[start..].trim_ascii_start().len();
    let end = closing(text, (start + 1).min(text.len()), 0);
    end.is_none_or(|end| text[end + 1..].trim_ascii().is_empty())
}

/// The name among `known`, those of the fields that are there, that someone who wrote `name`
/// probably meant. A field that is `taken` is another column already.
fn meant(name: &str, known: &[String], taken: impl Fn(&str) -> bool) -> Option<String> {
    let known: Vec<&str> = known.iter().map(|name| &**name).collect();
    let free = known.iter().copied().filter(|name| !taken(name));
    if let Some(near) = nearest(name, free) {
        return Some(near.to_string());
    }
    // The slip may be in the name of an object on the way to the value.
    let steps = JsonPath::new(name).ok()?.steps;
    for end in 1..steps.len() {
        let (outer, inner) = steps.split_at(end);
        let outer = outer.to_vec();
        let outer = JsonPath { steps: outer }.to_string();
        if !known.contains(&&*outer) {
            let near = JsonPath::new(nearest(&outer, known)?).ok()?;
            let path = inner
                .iter()
                .cloned()
                .fold(near, |path, step| path.then(step));
            return Some(path.to_string());
        }
    }
    None
}

/// A file of JSON objects, or a part of a packed one. A field that an object lacks reads as null.
struct File {
    shape: Arc<Shape>,
    wants: Arc<Wants>,
    text: Arc<Text>,
    /// What is between the brackets, if the text is one list, or the rows are in one.
    items: Option<Range<usize>>,
    /// If that list is in an object that is all there is, what stands around it.
    frame: Option<Frame>,
    /// The lines of the file that are before the text.
    lines: usize,
    /// For a part, all of the file, as it is packed.
    whole: Option<(Arc<Text>, Packing)>,
}

impl File {
    /// A whole file, whose text is `bytes`.
    fn of(shape: Arc<Shape>, wants: Arc<Wants>, text: Arc<Text>, bytes: &[u8]) -> Result<Self> {
        let mut items = array_items(bytes, &shape.file)?;
        let mut frame = None;
        if let (None, Some(around)) = (&items, &wants.around)
            && let Some((list, found)) = Frame::of(bytes, around)
        {
            items = Some(list);
            frame = Some(found);
        }
        Ok(File {
            shape,
            wants,
            text,
            items,
            frame,
            lines: 0,
            whole: None,
        })
    }

    fn array(&self) -> bool {
        self.items.is_some()
    }

    /// The way to the lists that the rows are in, if they are in lists.
    fn rows(&self) -> Option<&JsonPath> {
        self.wants.around.as_ref().map(|around| &around.rows)
    }

    fn text(&self, range: Range<usize>) -> Result<&str> {
        std::str::from_utf8(&self.text[range])
            .map_err(|_| Error::new(format!("{} is not UTF-8 text", self.shape.file)))
    }

    /// Says where in the file `at` is, for a message: on which line, or in which item.
    fn place(&self, at: At) -> String {
        let file = &self.shape.file;
        let place = match &self.items {
            Some(items) => {
                let before = OuterCommas::of(&self.text[items.start..at.start]).count();
                format!("item {}", before + 1)
            }
            None => format!("line {}", self.lines + line_of(&self.text, at.start)),
        };
        match self.rows() {
            Some(rows) if self.frame.is_some() => format!("{file}, {place} of `{rows}`"),
            Some(rows) if at.item > 0 => format!("{file}, {place}, item {} of `{rows}`", at.item),
            _ => format!("{file}, {place}"),
        }
    }

    /// Whether `test` holds for any piece of the file, when `wants` is what is looked for.
    fn any(&self, wants: &Wants, test: impl Fn(&Grid) -> bool + Sync) -> bool {
        let holds = |text: &[u8]| {
            let mut grid = Grid::new(wants);
            // Of a list that all the rows are in, the pieces have no more than rows.
            grid.lists &= self.frame.is_none();
            let text = std::str::from_utf8(text).unwrap_or("");
            grid.fill(text, self.array(), usize::MAX);
            test(&grid)
        };
        if let Some((packed, packing)) = &self.whole {
            let unpacked = Unpacked::new(packed, *packing, &self.shape.file);
            let parts = unpacked.map(|unpacked| parts(unpacked, Vec::new(), PIECE_BYTES));
            let mut parts = parts.into_iter().flatten().map_while(Result::ok);
            return parts.any(|part| holds(&part.text));
        }
        let ranges = Ranges::new(self.text.clone(), self.items.clone(), PIECE_BYTES);
        let ranges: Vec<Range<usize>> = ranges.collect();
        ranges.into_par_iter().any(|range| holds(&self.text[range]))
    }

    /// Whether there is anything in the file for the column `name`.
    fn has(&self, name: &str) -> bool {
        // What stands around the only list was looked at when that was found.
        let looked = self.frame.is_some() && outermost(name).is_some();
        !looked && self.any(&Wants::new(&[name], self.rows()), |grid| grid.saw(0))
    }

    /// The first object of the text, or the first row of a list that has them all.
    fn first(&self) -> &str {
        let text = match &self.items {
            Some(items) => {
                let items = &self.text[items.clone()];
                &items[..OuterCommas::of(items).next().unwrap_or(items.len())]
            }
            None => &self.text[after_mark(&self.text)..],
        };
        let mut values = serde_json::Deserializer::from_slice(text).into_iter::<&RawValue>();
        let first = values.next().and_then(|value| value.ok());
        first.map_or("", |value| value.get())
    }

    /// What to say of a list for the rows that no object of the file has.
    fn no_list(&self, rows: &JsonPath) -> Error {
        let outline = Outline::of(self.first());
        let lists = outline.lists.iter().map(|list| list.path.to_string());
        let lists: Vec<String> = lists.collect();
        let near = nearest(&rows.to_string(), lists.iter().map(|list| &**list));
        let hint = match (near, &lists[..]) {
            (Some(near), _) => format!("did you mean `{near}`?"),
            (None, []) => "no field of the first one holds a list of objects".to_string(),
            (None, [list]) => format!("the first one has `{list}`"),
            (None, lists) => format!("the first one has `{}`", lists.join("`, `")),
        };
        let file = &self.shape.file;
        Error::new(format!("no object of {file} has a list `{rows}`; {hint}"))
    }

    /// What to say of a column that there is nothing for in the file. `grid` has seen some of the
    /// fields that there are.
    fn no_field(&self, name: &str, grid: &Grid) -> Error {
        let file = &self.shape.file;
        let taken = |name: &str| self.shape.declares(name).is_some();
        let fields = |names: &[String]| match names {
            [] => "it has no fields".to_string(),
            names => format!("its fields are {}", names.join(", ")),
        };
        let in_rows = &grid.row.seen.names;
        let near = |name: &str, known: &[String]| {
            let near = meant(name, known, taken);
            near.map(|near| format!("did you mean `{near}`?"))
        };
        // A field of that name deeper in the first object.
        let deeper = |outline: &Outline| {
            let last = |path: &&JsonPath| {
                let last = path.steps.last();
                path.steps.len() > 1 && matches!(last, Some(Step::Field(last)) if **last == *name)
            };
            let path = outline.fields.iter().find(last)?;
            Some(format!("did you mean `{path}`?"))
        };
        let (whose, hint) = match (self.rows(), &grid.around, outermost(name)) {
            // A value around the rows.
            (Some(_), Some((around, _)), Some(outer)) => {
                let known = &around.seen.names;
                let hint = if in_rows.iter().any(|known| *known == outer) {
                    format!("the rows have one: name the column `{outer}`")
                } else if let Some(near) = meant(outer, known, |_| false) {
                    format!("did you mean `$.{near}`?")
                } else {
                    fields(known)
                };
                let message = format!("no object of {file} has a field `{outer}`; {hint}");
                return Error::new(message);
            }
            (Some(rows), Some((around, _)), None) => {
                let whose = format!("no item of `{rows}` in {file}");
                let hint = if around.seen.names.iter().any(|known| *known == *name) {
                    format!("the object around them has one: name the column `$.{name}`")
                } else {
                    let near = near(name, in_rows);
                    near.unwrap_or_else(|| fields(in_rows))
                };
                (whose, hint)
            }
            _ => {
                let first = self.first();
                let outline = Outline::of(first);
                let has = |list: &&List| {
                    let wants = Wants::new(&[name], None);
                    let mut grid = Grid::new(&wants);
                    grid.fill(list.first(), true, 1);
                    grid.saw(0)
                };
                let list = |list: &List| {
                    let (path, count) = (&list.path, list.count());
                    format!(
                        "its field `{path}` holds a list of {count} objects: to read those, add \
                         `rows = {}`",
                        Quoted(&path.to_string())
                    )
                };
                let with_it = outline.lists.iter().find(has).map(list);
                let hint = with_it
                    .or_else(|| near(name, in_rows))
                    .or_else(|| deeper(&outline))
                    .or_else(|| {
                        let alone = !self.array() && is_alone(&self.text);
                        outline.lists.first().filter(|_| alone).map(list)
                    });
                let whose = format!("no object of {file}");
                (whose, hint.unwrap_or_else(|| fields(in_rows)))
            }
        };
        Error::new(format!("{whose} has a field `{name}`; {hint}"))
    }

    /// Once the first piece is read, looks for what is wanted and nowhere in the file.
    fn check(&self, grid: &Grid) -> Result<()> {
        if let Some(rows) = self.rows()
            && grid.objects > 0
            && !grid.saw_list()
            && !self.any(&Wants::new(&[], Some(rows)), |grid| grid.saw_list())
        {
            return Err(self.no_list(rows));
        }
        if grid.rows() == 0 {
            return Ok(());
        }
        // A field that may be missing may be missing everywhere: programs leave out the
        // fields that have no value. But when a field has the name of a wanted one but
        // for a letter, or stands around the rows and not in them, or none of the wanted
        // ones is there, the type is wrong.
        let fields = self.shape.read.fields.iter().enumerate();
        let none = fields.clone().all(|(column, _)| !grid.saw(column));
        let taken = |name: &str| self.shape.declares(name).is_some();
        let in_rows = &grid.row.seen.names;
        for (_, field) in fields.filter(|(column, _)| !grid.saw(*column)) {
            let named = |known: &[String], name: &str| known.iter().any(|known| *known == *name);
            let suspect = match (outermost(&field.name), &grid.around) {
                (Some(outer), Some((around, _))) => {
                    let near = meant(outer, &around.seen.names, |_| false);
                    near.is_some() || named(in_rows, outer)
                }
                (None, Some((around, _))) if named(&around.seen.names, &field.name) => true,
                _ => meant(&field.name, in_rows, taken).is_some(),
            };
            if (none || suspect) && !self.has(&field.name) {
                return Err(self.no_field(&field.name, grid));
            }
        }
        Ok(())
    }

    /// Reads a piece of the file. The first one also looks for wanted fields that are not in
    /// the file at all.
    fn read(&self, range: Range<usize>, first: bool, batches: &mut Batches) -> Result<()> {
        let shape = &*self.shape;
        let mut grid = Grid::new(&self.wants);
        if let (Some(frame), Some(around)) = (&self.frame, &self.wants.around) {
            let values = frame.values.iter().map(|value| value.as_deref());
            let reader = Reader::after(&around.wanted, frame.seen.clone());
            grid.around = Some((reader, values.collect()));
            grid.lists = false;
        }
        let text = self.text(range.clone())?;
        let wrong = grid.fill(text, self.array(), shape.most());
        if first {
            self.check(&grid)?;
        }

        let place = |at: At| {
            self.place(At {
                start: range.start + at.start,
                item: at.item,
            })
        };
        let places: Vec<usize> = (0..shape.read.fields.len()).collect();
        let plain = || Spelling::plain(shape.zone);
        let notation = Json(shape.spelling.clone().unwrap_or_else(plain));
        let cells = Cells {
            texts: &grid,
            count: grid.rows(),
            places: &places,
            nulls: Nulls::None,
        };
        let told = |row: usize, index: usize, fault: Fault| {
            let what = shape.told(&fault, &shape.read.fields[index], "field");
            format!("{}: {what}", place(grid.places[row]))
        };
        let bad = shape.rows(&cells, &notation, batches, told)?;
        if let Some((row, index, fault)) = bad {
            let field = &shape.read.fields[index];
            // Which is the word for it when no object has the field.
            if matches!(fault, Fault::Missing(_)) && !self.has(&field.name) {
                return Err(self.no_field(&field.name, &grid));
            }
            return Err(Error::new(told(row, index, fault)));
        }
        match wrong {
            Some(Wrong { at, what }) => Err(Error::new(format!("{}: {what}", place(at)))),
            None => Ok(()),
        }
    }
}

/// A piece that reads a part of `file`, which may be its first.
fn piece(file: Arc<File>, range: Range<usize>, first: bool) -> Piece {
    let (text, shown) = (file.text.clone(), file.shape.file.clone());
    reading(&text, &shown, move |batches| {
        file.read(range, first, batches)
    })
}

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let shown = &scan.display_path;
    let names: Vec<&str> = shape.read.fields.iter().map(|field| &*field.name).collect();
    let wants = Arc::new(Wants::new(&names, scan.read.rows.as_ref()));
    let mut text = Arc::new(Text::open(scan)?);
    if let Some(packing) = Packing::of(&text) {
        let mut unpacked = Unpacked::new(&text, packing, shown)?;
        let mut held = Vec::new();
        unpacked.fill(&mut held, PIECE_BYTES)?;
        // A list, or an object that has all the rows in it, is looked at from both of its ends.
        if !starts_array(&held) && (wants.around.is_none() || !is_alone(&held)) {
            let shape = shape.clone();
            let parts = parts(unpacked, held, PIECE_BYTES).enumerate();
            return Ok(Box::new(parts.map(move |(index, part)| match part {
                Err(err) => failed(err),
                Ok(part) => {
                    let whole = 0..part.text.len();
                    let file = File {
                        shape: shape.clone(),
                        wants: wants.clone(),
                        text: part.text,
                        items: None,
                        frame: None,
                        lines: part.lines,
                        whole: Some((text.clone(), packing)),
                    };
                    piece(Arc::new(file), whole, index == 0)
                }
            })));
        }
        text = Arc::new(Text::Held(unpacked.rest(held)?));
    }
    let file = Arc::new(text.read(shown, |bytes| {
        File::of(shape.clone(), wants, text.clone(), bytes)
    })?);
    let pieces = Ranges::new(text, file.items.clone(), PIECE_BYTES).enumerate();
    Ok(Box::new(pieces.map(move |(index, range)| {
        piece(file.clone(), range, index == 0)
    })))
}

#[cfg(test)]
mod tests {
    use biggo_plan::{ColType, DataType, Field};

    use super::*;
    use crate::packed::tests::gzip;

    /// Reads a text as a file cut into pieces of about `target` bytes: the rows as text, and
    /// the message if there is one.
    fn read(text: &str, fields: &[(&str, ColType)], target: usize) -> (Vec<String>, String) {
        read_in(None, text, fields, target)
    }

    /// The same for rows that are in lists inside the objects.
    fn read_in(
        rows: Option<&str>,
        text: &str,
        fields: &[(&str, ColType)],
        target: usize,
    ) -> (Vec<String>, String) {
        let rows = rows.map(|rows| JsonPath::to_rows(rows).unwrap());
        let columns = fields.iter().map(|(name, ty)| Field::new(*name, *ty));
        let shape = Arc::new(Shape::plain("x.json", columns.collect()));
        let text = Arc::new(Text::Held(text.as_bytes().to_vec()));
        let mut batches = Batches::default();
        let mut run = || {
            let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
            let wants = Arc::new(Wants::new(&names, rows.as_ref()));
            let file = File::of(shape.clone(), wants, text.clone(), &text)?;
            let ranges = Ranges::new(text.clone(), file.items.clone(), target);
            for (index, range) in ranges.enumerate() {
                file.read(range, index == 0, &mut batches)?;
            }
            Ok(())
        };
        let message = run().err().map_or(String::new(), |err: Error| err.message);
        let mut rows = Vec::new();
        for batch in batches.iter() {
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
    fn a_packed_text_is_cut_where_the_text_is() {
        let long = format!("{{\"id\":1,\"s\":\"{}\"}}\n", "x".repeat(300));
        let texts = [
            "{\"id\":1}\n{\"id\":2}\r\n\n{\"id\":3}\r{\n\"id\":4}\n".to_string(),
            "{\"id\":1} {\"id\":2}\n  {\"id\":3}\n{\"id\":4}".to_string(),
            format!("\u{feff}{{\"id\":0}}\n{long}{{\"id\":2}}\n{long}{long}"),
            "\n\n{\"id\":1}\n".to_string(),
            "{\"id\":1".to_string(),
            String::new(),
        ];
        for text in &texts {
            let source = Arc::new(Text::Held(text.as_bytes().to_vec()));
            let packed = Arc::new(Text::Held(gzip(text.as_bytes())));
            for target in [1, 7, 11, 40, 64, 320, 1000] {
                let ranges = Ranges::new(source.clone(), None, target);
                let known: Vec<&[u8]> = ranges.map(|range| &source[range]).collect();
                let mut unpacked = Unpacked::new(&packed, Packing::Gzip, "x.json.gz").unwrap();
                let mut held = Vec::new();
                unpacked.fill(&mut held, 5).unwrap();
                let parts = parts(unpacked, held, target).map(|part| part.unwrap().text);
                let found: Vec<Arc<Text>> = parts.collect();
                let found: Vec<&[u8]> = found.iter().map(|part| &part[..]).collect();
                assert_eq!(found, known, "{text:?} cut at {target}");
            }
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
            message("{\"id\":{}}", INT),
            (
                0,
                "x.json, line 1: cannot read '{}' as an int for field `id`".into()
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
        assert_eq!(
            message("{\"id\":1}\n{\n\"id\":2,\n\"s\":x\n}\n", INT),
            (
                1,
                "x.json, line 4: the JSON object is broken here: expected value".into()
            )
        );
    }

    #[test]
    fn values_inside_objects_and_lists_have_their_path_as_a_name() {
        let lines = r#"{"id":1,"by":{"name":"Ann","at":{"city":"Lampang"}},"tags":["x","y"]}
{"id":2,"by":{"at":null},"tags":[]}
{"id":3,"by.name":"Bo","tags":[{"n": 1}, null, 5]}
{"id":4,"by":"Cy","tags":"none"}"#;
        let columns = [
            ("id", INT),
            ("by.name", TEXT),
            ("by.at.city", TEXT),
            ("tags[1]", TEXT),
            ("tags", TEXT),
            ("by", TEXT),
        ];
        let rows = [
            r#"1 Ann Lampang y ["x","y"] {"name":"Ann","at":{"city":"Lampang"}}"#,
            r#"2 - - - [] {"at":null}"#,
            r#"3 Bo - - [{"n": 1}, null, 5] -"#,
            "4 - - - none Cy",
        ];
        let array = format!("[{}]", lines.replace('\n', ","));
        for (text, target) in [(lines, 1), (lines, 1000), (&array, 1), (&array, 1000)] {
            let found = read(text, &columns, target);
            assert_eq!(found, (rows.map(String::from).to_vec(), String::new()));
        }
        let message = |column, ty| read(lines, &[("id", INT), (column, ty)], 1000).1;
        assert_eq!(
            message("by.name", ColType::required(DataType::Str)),
            "x.json, line 2: field `by.name` has no value, but is declared `string`; declare it \
             `string?`"
        );
        assert_eq!(
            message("by.at", INT),
            "x.json, line 1: cannot read '{\"city\":\"Lampang\"}' as an int for field `by.at`"
        );
        assert_eq!(
            message("by.nam", TEXT),
            "no object of x.json has a field `by.nam`; did you mean `by.name`?"
        );
        assert_eq!(
            message("tag[0]", TEXT),
            "no object of x.json has a field `tag[0]`; did you mean `tags[0]`?"
        );
        assert_eq!(
            message("city", INT),
            "no object of x.json has a field `city`; did you mean `by.at.city`?"
        );
        // One that is only missing is null.
        assert_eq!(message("by.phone", TEXT), "");
    }

    #[test]
    fn rows_can_stand_in_the_lists_of_objects() {
        let columns = [
            ("$.id", INT),
            ("sku", TEXT),
            ("n.of", INT),
            ("$.by.name", TEXT),
        ];
        let columns = columns.map(|(name, ty)| (name, ColType::nullable(ty.dtype)));
        let lines = r#"{"id":1,"by":{"name":"Ann"},"items":[{"sku":"a","n":{"of":1}},{"sku":"]"}]}
{"id":2,"items":[]}
{"id":3}
{"items":[{"n.of":4,"sku":"c"},{}],"id":4}
{"items":null}"#;
        let rows = ["1 a 1 Ann", "1 ] - Ann", "4 c 4 -", "4 - - -"].map(String::from);
        let spread = lines.replace(",\"items\"", ",\n  \"items\"");
        let array = format!("[{}]", lines.replace('\n', ","));
        for text in [lines, &spread, &array] {
            for target in [1, 30, 1000] {
                let found = read_in(Some("items"), text, &columns, target);
                assert_eq!(
                    found,
                    (rows.to_vec(), String::new()),
                    "{text} cut at {target}"
                );
            }
        }

        // One object that has them all is cut between the rows.
        let one = r#" {"id": 7, "answer": {"items": [{"sku": "a", "n": {"of": 1}} , {"sku": "b"},
            {"n.of": 3}]}, "by": {"name": "Cy"}} "#;
        let rows = ["7 a 1 Cy", "7 b - Cy", "7 - 3 Cy"].map(String::from);
        for target in [1, 30, 1000] {
            let found = read_in(Some("answer.items"), one, &columns, target);
            assert_eq!(found, (rows.to_vec(), String::new()), "cut at {target}");
        }
        for empty in [
            r#"{"items":[]}"#,
            r#"{"items": [ ] }"#,
            r#"{"items":null}"#,
            "",
            "[]",
        ] {
            let found = read_in(Some("items"), empty, &columns, 1000);
            assert_eq!(found, (vec![], String::new()), "{empty}");
        }
    }

    #[test]
    fn a_message_says_which_item_of_a_list_is_wrong() {
        let columns = [("n", INT), ("$.id", INT)];
        let message = |text: &str| read_in(Some("items"), text, &columns, 1000).1;
        let several = |last: &str| format!("{{\"items\":[],\"id\":1}}\n{last}");
        assert_eq!(
            message(&several(r#"{"id":2,"items":[{"n":1},{"n":1.5}]}"#)),
            "x.json, line 2, item 2 of `items`: cannot read '1.5' as an int for field `n`; it has \
             digits after the point, so read it as `float` or `decimal`"
        );
        assert_eq!(
            message(&several(r#"{"id":2,"items":[{"n":1},{"n":2},[3]]}"#)),
            "x.json, line 2, item 3 of `items`: every item must be one JSON object, but this one \
             is [3]"
        );
        assert_eq!(
            message(&several(r#"{"id":2,"items":{"n":1}}"#)),
            "x.json, line 2: `items` must be a list of objects, but is {\"n\":1}"
        );
        assert_eq!(
            message(r#"{"id":2,"items":[{"n":1},{"n":2},5]}"#),
            "x.json, item 3 of `items`: every item must be one JSON object, but this one is 5"
        );
        assert_eq!(
            message(r#"{"id":2,"items":[{"n":1},{}]}"#),
            "x.json, item 2 of `items`: field `n` has no value, but is declared `int`; declare it \
             `int?`"
        );
        assert_eq!(
            message(r#"{"id":2,"item":[{"n":1}]}"#),
            "no object of x.json has a list `items`; did you mean `item`?"
        );
        assert_eq!(
            message(r#"{"id":2,"data":{"rows":[{"n":1}]}}"#),
            "no object of x.json has a list `items`; the first one has `data.rows`"
        );
        assert_eq!(
            message(r#"{"id":2,"names":["n"]}"#),
            "no object of x.json has a list `items`; no field of the first one holds a list of \
             objects"
        );
        assert_eq!(
            message(r#"{"items":[{"n":1}]}"#),
            "no object of x.json has a field `id`; its fields are items"
        );

        let one = r#"{"id":2,"page":1,"items":[{"n":1,"id":5,"by":{"name":"Ann"}}]}"#;
        let message = |column| read_in(Some("items"), one, &[(column, TEXT), ("n", INT)], 1000).1;
        for (column, expected) in [
            (
                "page",
                "no item of `items` in x.json has a field `page`; the object around them has one: \
                 name the column `$.page`",
            ),
            (
                "$.n",
                "no object of x.json has a field `n`; the rows have one: name the column `n`",
            ),
            (
                "$.pages",
                "no object of x.json has a field `pages`; did you mean `$.page`?",
            ),
            (
                "by.nam",
                "no item of `items` in x.json has a field `by.nam`; did you mean `by.name`?",
            ),
        ] {
            assert_eq!(message(column), expected);
        }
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
        assert_eq!(
            message,
            "no object of x.json has a field `id`; its field `data` holds a list of 2 objects: to \
             read those, add `rows = \"data\"`"
        );
    }
}
