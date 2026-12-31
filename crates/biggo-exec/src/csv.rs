//! Reads CSV files. A file is cut into pieces of whole rows, which are read on all cores. In
//! a piece the fields are found first, and then each wanted column is read from top to bottom.

use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::ops::Range;
use std::sync::Arc;

use arrow::array::RecordBatch;
use biggo_plan::Scan;
use rayon::prelude::*;

use crate::fields::{Fault, Nulls, Plainly, Spelled, Texts};
use crate::packed::{Cut, Packing, Part, Parts, Unpacked};
use crate::scan::{Batches, Cells, PIECE_BYTES, Pieces, Shape, Text, failed, reading};
use crate::{Error, Result};

/// Where a reader of CSV text stands between two characters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    /// Outside quotes, where a line break ends the row.
    Outside,
    /// Inside a quoted field.
    Inside,
    /// After a quote inside a quoted field, which ends the field unless a quote follows.
    AfterQuote,
}

impl Place {
    /// The place after the quote at `at`. A quote opens a field only as its first
    /// character: the one in `24" wide` is text.
    fn after_quote(self, data: &[u8], at: usize, delimiter: u8) -> Place {
        let first = || match at {
            0 => true,
            _ if data[at - 1] == delimiter || matches!(data[at - 1], b'\n' | b'\r') => true,
            _ => data[..at] == *b"\xef\xbb\xbf",
        };
        match self {
            Place::Inside => Place::AfterQuote,
            Place::AfterQuote => Place::Inside,
            Place::Outside if first() => Place::Inside,
            Place::Outside => Place::Outside,
        }
    }

    /// The place after a character that is no quote.
    fn after_other(self) -> Place {
        match self {
            Place::Inside => Place::Inside,
            _ => Place::Outside,
        }
    }
}

/// The end of the line break that starts at `at`: a line feed, a carriage return, or both,
/// one after the other.
fn after_break(data: &[u8], at: usize) -> usize {
    match data[at..] {
        [b'\r', b'\n', ..] => at + 2,
        _ => at + 1,
    }
}

/// The end of the row that `start` is in: the first line break outside quotes, where
/// `place` says how things stand at `start`.
pub(crate) fn row_end(data: &[u8], start: usize, mut place: Place, delimiter: u8) -> usize {
    for (pos, &byte) in data.iter().enumerate().skip(start) {
        match byte {
            b'"' => place = place.after_quote(data, pos, delimiter),
            b'\n' | b'\r' if place != Place::Inside => return after_break(data, pos),
            _ => place = place.after_other(),
        }
    }
    data.len()
}

/// The end of the last whole row in `data`, which starts where a row does.
fn whole_rows(data: &[u8], delimiter: u8) -> usize {
    let (mut place, mut end) = (Place::Outside, 0);
    for (at, &byte) in data.iter().enumerate() {
        match byte {
            b'"' => place = place.after_quote(data, at, delimiter),
            b'\n' if place != Place::Inside => (place, end) = (Place::Outside, at + 1),
            _ => place = place.after_other(),
        }
    }
    end
}

/// Which of the places that `through` gives is that for a block at whose start a row starts.
const OUTSIDE: usize = Place::Outside as usize;

/// The place at the end of `block` for each place there can be at its start, in the order of
/// `Place`. Only the quotes in it matter, so the rest is passed over quickly.
fn through(data: &[u8], block: Range<usize>, delimiter: u8) -> [Place; 3] {
    let mut places = [Place::Outside, Place::Inside, Place::AfterQuote];
    let mut next = block.start;
    for at in memchr::memchr_iter(b'"', &data[block.clone()]) {
        let at = block.start + at;
        for place in &mut places {
            if at != next {
                *place = place.after_other();
            }
            *place = place.after_quote(data, at, delimiter);
        }
        next = at + 1;
    }
    if next != block.end {
        places = places.map(Place::after_other);
    }
    places
}

/// The end of the line that starts at `start`, whatever is in it.
pub(crate) fn line_end(data: &[u8], start: usize) -> usize {
    let line = memchr::memchr2(b'\n', b'\r', &data[start..]);
    line.map_or(data.len(), |end| after_break(data, start + end))
}

/// The number of the line that `at` is on, counted from 1. A line ends with a line feed, or
/// with a carriage return that none follows.
pub(crate) fn line_of(data: &[u8], at: usize) -> usize {
    let ends = memchr::memchr2_iter(b'\n', b'\r', &data[..at]);
    ends.filter(|&end| data[end] == b'\n' || data.get(end + 1) != Some(&b'\n'))
        .count()
        + 1
}

/// The texts of one row, which is where the names of the columns are.
pub(crate) fn header_names(line: &[u8], delimiter: u8) -> Vec<String> {
    first_row(&String::from_utf8_lossy(line), delimiter).0
}

/// The texts of the first row of `text`, and where the line break after it ends.
fn first_row(text: &str, delimiter: u8) -> (Vec<String>, usize) {
    let mark = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut fields = Fields::default();
    let end = fields.row(text, mark, delimiter);
    let texts = (0..fields.places.len()).map(|index| fields.text(text, index).to_string());
    let after = match end == text.len() {
        true => end,
        false => after_break(text.as_bytes(), end),
    };
    (texts.collect(), after)
}

/// Cuts a text into ranges of whole rows of about `target` bytes each. What a position is
/// inside of depends on all the text before it, so the text is looked at in blocks, several
/// at once, each for every place that it can start in, and the blocks are then put together
/// in order. The ranges do not depend on how many blocks are looked at at once, only on how
/// many are ahead of the reader.
struct Ranges {
    text: Arc<Text>,
    delimiter: u8,
    target: usize,
    /// Where the blocks start.
    first: usize,
    /// The next block to look at, and the place at its start.
    block: usize,
    place: Place,
    /// Where the next range starts.
    start: usize,
    ready: VecDeque<Range<usize>>,
    done: bool,
}

impl Ranges {
    fn new(text: Arc<Text>, start: usize, target: usize, delimiter: u8) -> Self {
        Ranges {
            text,
            delimiter,
            target,
            first: start,
            block: 0,
            place: Place::Outside,
            start,
            ready: VecDeque::new(),
            done: false,
        }
    }

    /// Looks at the next blocks, and gets the ranges ready that end in them.
    fn look(&mut self) {
        let data: &[u8] = &self.text;
        let count = (data.len() - self.first).div_ceil(self.target);
        let ahead = self.block..count.min(self.block + rayon::current_num_threads());
        let at = |block: usize| (self.first + block * self.target).min(data.len());
        let places: Vec<[Place; 3]> = ahead
            .clone()
            .into_par_iter()
            .map(|block| through(data, at(block)..at(block + 1), self.delimiter))
            .collect();
        for (block, places) in ahead.zip(places) {
            // The first block starts where a row does, and so nothing ends there.
            let cut = at(block);
            if block > 0 && cut >= self.start {
                // The search starts in the middle of a row, so it finds where that row ends.
                let end = row_end(data, cut, self.place, self.delimiter);
                if end > self.start && end < data.len() {
                    self.ready.push_back(self.start..end);
                    self.start = end;
                }
            }
            self.place = places[self.place as usize];
            self.block = block + 1;
        }
        if self.block == count {
            self.done = true;
            if self.start < data.len() {
                self.ready.push_back(self.start..data.len());
            }
        }
    }

    /// The last row of the text and its quote that is not closed, if the text ends inside quotes.
    fn unclosed(&self, start: usize) -> Option<(usize, usize)> {
        let runs_away = self.done && self.place == Place::Inside;
        runs_away.then(|| last_quote(&self.text, start, self.delimiter))
    }
}

/// In a text that ends inside quotes, and in which a row starts at `start`: where its last row
/// starts, and the quote that opens a field there and is not closed.
fn last_quote(data: &[u8], mut start: usize, delimiter: u8) -> (usize, usize) {
    loop {
        let end = row_end(data, start, Place::Outside, delimiter);
        if end == data.len() {
            break;
        }
        start = end;
    }
    let (mut place, mut opened) = (Place::Outside, start);
    for (at, &byte) in data.iter().enumerate().skip(start) {
        let next = match byte {
            b'"' => place.after_quote(data, at, delimiter),
            _ => place.after_other(),
        };
        if place == Place::Outside && next == Place::Inside {
            opened = at;
        }
        place = next;
    }
    (start, opened)
}

/// Each range, and for the last one of a text that ends inside quotes, where that begins.
impl Iterator for Ranges {
    type Item = (Range<usize>, Option<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        while self.ready.is_empty() && !self.done {
            self.look();
        }
        let range = self.ready.pop_front()?;
        if range.end == self.text.len()
            && let Some((row, quote)) = self.unclosed(range.start)
        {
            return Some((range.start..row, Some(quote)));
        }
        Some((range, None))
    }
}

/// Where the fields of rows are.
#[derive(Default)]
struct Fields {
    /// The start and the end of each field. A field that is not in the text as it stands is
    /// in `rewritten`, and its place is counted from the end of the text.
    places: Vec<(u32, u32)>,
    rewritten: String,
}

impl Fields {
    fn text<'f>(&'f self, text: &'f str, index: usize) -> &'f str {
        let (start, end) = self.places[index];
        let (start, end) = (start as usize, end as usize);
        match start.checked_sub(text.len()) {
            // An empty field at the very end of the text is not in `rewritten` either.
            Some(start) if end > text.len() => &self.rewritten[start..end - text.len()],
            _ => &text[start..end],
        }
    }

    /// Adds the fields of the row that starts at `start`, and returns where the row ends,
    /// before its line break.
    fn row(&mut self, text: &str, start: usize, delimiter: u8) -> usize {
        let data = text.as_bytes();
        let ends = |byte: u8| byte == delimiter || matches!(byte, b'\n' | b'\r');
        let plain_end = |from: usize| {
            let end = data[from..].iter().position(|&byte| ends(byte));
            end.map_or(data.len(), |end| from + end)
        };
        let mut at = start;
        loop {
            if data.get(at) == Some(&b'"') {
                let mut from = at + 1;
                let begun = self.rewritten.len();
                let closed = loop {
                    let Some(quote) = memchr::memchr(b'"', &data[from..]) else {
                        break data.len();
                    };
                    let quote = from + quote;
                    match data.get(quote + 1) {
                        // Two quotes stand for one.
                        Some(b'"') => {
                            let kept = if self.rewritten.len() == begun {
                                at + 1
                            } else {
                                from
                            };
                            self.rewritten.push_str(&text[kept..=quote]);
                            from = quote + 2;
                        }
                        _ => break quote,
                    }
                };
                // What follows the closing quote belongs to the field as it is written.
                let end = plain_end((closed + 1).min(data.len()));
                let rest = (closed + 1).min(end)..end;
                if self.rewritten.len() == begun && rest.is_empty() {
                    self.places.push((at as u32 + 1, closed as u32));
                } else {
                    let kept = if self.rewritten.len() == begun {
                        at + 1
                    } else {
                        from
                    };
                    self.rewritten.push_str(&text[kept..closed]);
                    self.rewritten.push_str(&text[rest]);
                    let place = |length: usize| (data.len() + length) as u32;
                    self.places
                        .push((place(begun), place(self.rewritten.len())));
                }
                at = end;
            } else {
                let end = plain_end(at);
                self.places.push((at as u32, end as u32));
                at = end;
            }
            match data.get(at) {
                Some(&byte) if byte == delimiter => at += 1,
                _ => return at,
            }
        }
    }
}

/// The places of every delimiter and line break in a text, eight bytes at a time.
fn separators(data: &[u8], delimiter: u8) -> Vec<u32> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    let (first, second) = (ONES * u64::from(delimiter), ONES * u64::from(b'\n'));
    // The high bit of each byte that is zero.
    let zeros = |word: u64| !(((word & LOW) + LOW) | word | LOW);
    let mut found = Vec::with_capacity(data.len() / 5);
    let (words, rest) = data.as_chunks::<8>();
    let mut base = 0u32;
    for word in words {
        let word = u64::from_le_bytes(*word);
        let mut hits = zeros(word ^ first) | zeros(word ^ second);
        while hits != 0 {
            found.push(base + (hits.trailing_zeros() >> 3));
            hits &= hits - 1;
        }
        base += 8;
    }
    for (at, &byte) in rest.iter().enumerate() {
        if byte == delimiter || byte == b'\n' {
            found.push(base + at as u32);
        }
    }
    found
}

/// Rows in which nothing is quoted, and which all have as many fields as they should: each
/// field ends at a separator, and the next one starts after it.
struct Regular<'t> {
    text: &'t str,
    width: usize,
    ends: Vec<u32>,
    /// Whether lines end in a carriage return and a line feed.
    returns: bool,
}

impl<'t> Regular<'t> {
    fn of(text: &'t str, delimiter: u8, width: usize) -> Option<Self> {
        let data = text.as_bytes();
        if memchr::memchr(b'"', data).is_some() {
            return None;
        }
        let mut returns = memchr::memchr_iter(b'\r', data).peekable();
        let has_returns = returns.peek().is_some();
        if !returns.all(|at| data.get(at + 1) == Some(&b'\n')) {
            return None;
        }
        let mut ends = separators(data, delimiter);
        if data.last() != Some(&b'\n') {
            ends.push(data.len() as u32);
        }
        let rows = ends.chunks(width);
        let regular = rows.into_iter().all(|row| {
            let (last, others) = row.split_last().expect("a chunk is not empty");
            row.len() == width
                && data.get(*last as usize).is_none_or(|&byte| byte == b'\n')
                && others.iter().all(|&at| data[at as usize] == delimiter)
        });
        let regular = regular.then_some(Regular {
            text,
            width,
            ends,
            returns: has_returns,
        })?;
        // A line with nothing on it is no row. Where a row has one field, it looks like one.
        let blank = |row| regular.text(row, 0) == Some("");
        (width > 1 || !(0..regular.rows()).any(blank)).then_some(regular)
    }

    fn rows(&self) -> usize {
        self.ends.len() / self.width
    }

    /// Where a row starts.
    fn start(&self, row: usize) -> usize {
        let before = (row * self.width).checked_sub(1);
        before.map_or(0, |before| self.ends[before] as usize + 1)
    }
}

impl Texts for Regular<'_> {
    fn text(&self, row: usize, column: usize) -> Option<&str> {
        let at = row * self.width + column;
        let start = match at {
            0 => 0,
            _ => self.ends[at - 1] as usize + 1,
        };
        let text = &self.text[start..self.ends[at] as usize];
        match self.returns && column + 1 == self.width {
            true => Some(text.strip_suffix('\r').unwrap_or(text)),
            false => Some(text),
        }
    }
}

/// Rows of any form, as far as the first that has more or fewer fields than it should.
struct Rows<'t> {
    text: &'t str,
    width: usize,
    fields: Fields,
    /// Where each row starts.
    starts: Vec<u32>,
    /// Where the odd row starts, and how many fields it has.
    odd: Option<(usize, usize)>,
}

impl<'t> Rows<'t> {
    fn of(text: &'t str, delimiter: u8, width: usize) -> Self {
        let data = text.as_bytes();
        let mut rows = Rows {
            text,
            width,
            fields: Fields::default(),
            starts: Vec::new(),
            odd: None,
        };
        let mut at = 0;
        while at < data.len() {
            // Both a line with nothing on it, which is no row, and the second character of
            // the line break that ended a row.
            if matches!(data[at], b'\r' | b'\n') {
                at += 1;
                continue;
            }
            let before = rows.fields.places.len();
            let end = rows.fields.row(text, at, delimiter);
            let count = rows.fields.places.len() - before;
            if count != width {
                rows.fields.places.truncate(before);
                rows.odd = Some((at, count));
                break;
            }
            rows.starts.push(at as u32);
            at = end;
        }
        rows
    }
}

impl Texts for Rows<'_> {
    fn text(&self, row: usize, column: usize) -> Option<&str> {
        Some(self.fields.text(self.text, row * self.width + column))
    }
}

/// How the rows of a text are read.
pub(crate) struct Table<'t> {
    pub(crate) shape: &'t Shape,
    pub(crate) delimiter: u8,
    /// The number of fields that a row has, and where in it each column that is read stands.
    pub(crate) width: usize,
    pub(crate) places: &'t [usize],
    pub(crate) nulls: Nulls<'t>,
    /// Names the place in the file of the row that starts at a place in the text.
    pub(crate) place: &'t dyn Fn(usize) -> String,
}

/// What is wrong with a text, and where in it the row starts that it is wrong in.
pub(crate) struct Wrong {
    pub(crate) at: usize,
    pub(crate) what: What,
}

pub(crate) enum What {
    /// A value, with what the message says of it.
    Value(String),
    /// The number of fields that the row has.
    Width(usize),
}

impl Table<'_> {
    /// Reads the rows of `text`, up to `most` of them, into `batches`. Rows before one with
    /// something wrong in it are read too.
    pub(crate) fn read(
        &self,
        text: &str,
        most: usize,
        batches: &mut Batches,
    ) -> Result<Option<Wrong>> {
        // Places are kept in 32 bits, and may be twice as far as the text is long.
        if text.len() > (u32::MAX / 2) as usize {
            let file = &self.shape.file;
            return Err(Error::new(format!("{file} has a row of more than 2 GB")));
        }
        if let Some(rows) = Regular::of(text, self.delimiter, self.width) {
            let count = rows.rows().min(most);
            let wrong = self.values(&rows, count, |row| rows.start(row), batches)?;
            return Ok(wrong.map(|(row, what)| Wrong {
                at: rows.start(row),
                what,
            }));
        }
        let rows = Rows::of(text, self.delimiter, self.width);
        let count = rows.starts.len().min(most);
        let start = |row: usize| rows.starts[row] as usize;
        if let Some((row, what)) = self.values(&rows, count, start, batches)? {
            let at = start(row);
            return Ok(Some(Wrong { at, what }));
        }
        let odd = rows.odd.filter(|_| count < most);
        Ok(odd.map(|(at, fields)| Wrong {
            at,
            what: What::Width(fields),
        }))
    }

    /// Reads the rows that a server sends, as they come in. `failed` says what an error of
    /// the connection means.
    pub(crate) fn receive(
        &self,
        mut source: impl BufRead,
        failed: impl Fn(io::Error) -> Error,
        batches: &mut Batches,
    ) -> Result<()> {
        let (mut text, mut enough) = (Vec::new(), PIECE_BYTES);
        loop {
            let ready = source.fill_buf().map_err(&failed)?;
            let (count, ended) = (ready.len(), ready.is_empty());
            text.extend_from_slice(ready);
            source.consume(count);
            if text.len() < enough && !ended {
                continue;
            }
            let whole = match ended {
                true => text.len(),
                false => whole_rows(&text, self.delimiter),
            };
            let file = &self.shape.file;
            let rows = std::str::from_utf8(&text[..whole])
                .map_err(|_| Error::new(format!("{file} sent text that is not UTF-8")))?;
            match self
                .read(rows, usize::MAX, batches)?
                .map(|wrong| wrong.what)
            {
                Some(What::Value(what)) => return Err(Error::new(format!("{file}: {what}"))),
                Some(What::Width(found)) => {
                    let width = self.width;
                    return Err(Error::new(format!(
                        "{file} sent a row of {found} values instead of {width}"
                    )));
                }
                None => {}
            }
            // The connection must not be asked for more once its rows have ended.
            if ended {
                return Ok(());
            }
            text.drain(..whole);
            // A row that is longer than a piece is not looked through for every part of it.
            enough = PIECE_BYTES.max(text.len() * 2);
        }
    }

    /// Reads the first `count` rows, up to the first with a value that cannot be read. `start`
    /// says where in the text a row starts.
    fn values<T: Texts + Sync>(
        &self,
        texts: &T,
        count: usize,
        start: impl Fn(usize) -> usize,
        batches: &mut Batches,
    ) -> Result<Option<(usize, What)>> {
        let shape = self.shape;
        let cells = Cells {
            texts,
            count,
            places: self.places,
            nulls: self.nulls,
        };
        let what =
            |index: usize, fault: &Fault| shape.told(fault, &shape.read.fields[index], "column");
        let told = |row: usize, index: usize, fault: Fault| {
            format!("{}: {}", (self.place)(start(row)), what(index, &fault))
        };
        let bad = match &shape.spelling {
            None => shape.rows(&cells, &Plainly { zone: shape.zone }, batches, told)?,
            Some(spelling) => shape.rows(&cells, &Spelled(spelling), batches, told)?,
        };
        Ok(bad.map(|(row, index, fault)| (row, What::Value(what(index, &fault)))))
    }
}

/// The first line from `start` on with something on it. One with nothing on it is no row,
/// and no header either.
pub(crate) fn after_blank_lines(data: &[u8], start: usize) -> usize {
    let breaks = data[start..].iter();
    start
        + breaks
            .take_while(|byte| matches!(byte, b'\r' | b'\n'))
            .count()
}

/// Where the first row of a file is, after `skip` lines that are not of the table. They are not
/// rows of it, so a quote in them opens nothing.
pub(crate) fn first_row_at(data: &[u8], skip: usize, delimiter: u8) -> Range<usize> {
    let mut start = match data.starts_with(b"\xef\xbb\xbf") {
        true => 3,
        false => 0,
    };
    for _ in 0..skip {
        start = line_end(data, start);
    }
    let start = after_blank_lines(data, start);
    start..row_end(data, start, Place::Outside, delimiter)
}

/// The names of the columns of a file, and where its rows start.
fn layout(scan: &Scan, shape: &Shape, data: &[u8]) -> Result<(Vec<String>, usize)> {
    let shown = &scan.display_path;
    let delimiter = scan.csv.delimiter;
    let row = first_row_at(data, scan.read.skip, delimiter);
    if row.start == data.len() && scan.read.skip > 0 {
        return Err(Error::new(format!(
            "{shown} has nothing after the {} lines that `skip` passes over",
            scan.read.skip
        )));
    }
    let start = row.start;
    let Ok(row) = std::str::from_utf8(&data[row]) else {
        return Err(not_utf8(shown));
    };
    let (first, length) = first_row(row, delimiter);
    if scan.read.header {
        return Ok((first, start + length));
    }
    // Without a header the columns are the declared ones, in the order they are declared,
    // and the first line is a row.
    let mut names = scan.names_in_file();
    if first.len() < names.len() {
        let columns = match first.len() {
            1 => "1 column".to_string(),
            count => format!("{count} columns"),
        };
        return Err(Error::new(format!(
            "{} has {columns}, but its row type has {}",
            shape.file,
            names.len()
        )));
    }
    // Columns after the declared ones are not read.
    names.extend((names.len()..first.len()).map(|index| format!("#{index}")));
    Ok((names, start))
}

/// Where each column that is read stands in a row.
fn places(scan: &Scan, shape: &Shape, names: &[String]) -> Result<Vec<usize>> {
    shape.places(names).map_err(|mut err| {
        // A header that is one long column was probably cut at the wrong character.
        let others = [('\t', "\\t"), (';', ";"), ('|', "|")];
        let other = others
            .iter()
            .find(|(c, _)| names.len() == 1 && names[0].contains(*c));
        if let Some((_, written)) = other.filter(|_| scan.csv.delimiter == b',') {
            err.message.push_str(&format!(
                "; if the file separates its columns with another character, name it, \
                 as in `delimiter = \"{written}\"`"
            ));
        }
        err
    })
}

/// What to say of a file that was read as UTF-8 and is not.
fn not_utf8(file: &str) -> Error {
    Error::new(format!(
        "{file} is not UTF-8 text; if it is in another encoding, name it, \
         as in `encoding = \"tis-620\"`"
    ))
}

/// Rows to read together, which are a part of a text.
struct Block {
    text: Arc<Text>,
    rows: Range<usize>,
    /// The quote after these rows that opens a field and is never closed, if there is one.
    unclosed: Option<usize>,
    /// The lines of the file that are before the text.
    lines: usize,
}

type Blocks = Box<dyn Iterator<Item = Result<Block>> + Send>;

/// The rows of a file that is there as it is, in blocks, and the names of its columns.
fn blocks(scan: &Scan, shape: &Shape, text: Arc<Text>) -> Result<(Vec<String>, Blocks)> {
    if text.is_empty() {
        return Err(Error::new(format!("{} is empty", scan.display_path)));
    }
    // The reader takes UTF-8, so a file in another encoding is converted whole first. A byte
    // order mark at the start of the file overrules the encoding that was named.
    let text = match scan.csv.encoding {
        None => text,
        Some(encoding) => {
            let (decoded, malformed) = text.read(&scan.display_path, |text| {
                let (decoded, _, malformed) = encoding.decode(text);
                Ok((decoded.into_owned(), malformed))
            })?;
            if malformed {
                return Err(Error::new(format!(
                    "{} is not {} text",
                    scan.display_path,
                    encoding.name().to_ascii_lowercase()
                )));
            }
            Arc::new(Text::Held(decoded.into_bytes()))
        }
    };
    let (names, body) = text.read(&scan.display_path, |text| layout(scan, shape, text))?;
    let ranges = Ranges::new(text.clone(), body, PIECE_BYTES, scan.csv.delimiter);
    let blocks = ranges.map(move |(rows, unclosed)| {
        Ok(Block {
            text: text.clone(),
            rows,
            unclosed,
            lines: 0,
        })
    });
    Ok((names, Box::new(blocks)))
}

/// The same for a packed file, of which no more is unpacked than what is asked for.
fn packed_blocks(
    scan: &Scan,
    shape: &Shape,
    mut unpacked: Unpacked,
) -> Result<(Vec<String>, Blocks)> {
    let delimiter = scan.csv.delimiter;
    let mut held = Vec::new();
    let mut enough = PIECE_BYTES;
    loop {
        unpacked.fill_row(&mut held, enough)?;
        let row = first_row_at(&held, scan.read.skip, delimiter);
        if unpacked.ended() || row.end < held.len() {
            break;
        }
        enough = held.len() * 2;
    }
    if held.is_empty() {
        return Err(Error::new(format!("{} is empty", scan.display_path)));
    }
    let (names, body) = layout(scan, shape, &held)?;
    let lines = line_of(&held, body) - 1;
    let held = held.split_off(body);
    let parts = Parts::new(unpacked, held, lines, cutter(PIECE_BYTES, delimiter));
    let blocks = parts.map(move |part| {
        let Part { text, lines, last } = part?;
        let whole = 0..text.len();
        let ends_in = |text: &Text| through(text, 0..text.len(), delimiter)[OUTSIDE];
        let runs_away = last && ends_in(&text) == Place::Inside;
        let (rows, unclosed) = match runs_away {
            true => {
                let (row, quote) = last_quote(&text, 0, delimiter);
                (0..row, Some(quote))
            }
            false => (whole, None),
        };
        Ok(Block {
            text,
            rows,
            unclosed,
            lines,
        })
    });
    Ok((names, Box::new(blocks)))
}

/// Cuts a text that becomes known bit by bit at the places where `Ranges` cuts it, so that a
/// query gives the same for a file and for the same file when it is packed.
fn cutter(target: usize, delimiter: u8) -> impl FnMut(&[u8]) -> Cut + Send {
    // The next cut is where the row ends that this block starts in. The part starts at `start`.
    let (mut block, mut start) = (1, 0);
    move |held| {
        while block * target < start {
            block += 1;
        }
        let at = block * target - start;
        if held.len() <= at {
            return Cut::Beyond(at + target / 32);
        }
        let place = through(held, 0..at, delimiter)[OUTSIDE];
        let end = row_end(held, at, place, delimiter);
        if end == held.len() {
            return Cut::Beyond(held.len() * 2);
        }
        block += 1;
        start += end;
        Cut::At(end)
    }
}

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let mut text = Arc::new(Text::open(scan)?);
    let (names, blocks) = match Packing::of(&text) {
        None => blocks(scan, shape, text)?,
        Some(packing) => {
            let unpacked = Unpacked::new(&text, packing, &scan.display_path)?;
            match scan.csv.encoding {
                None => packed_blocks(scan, shape, unpacked)?,
                Some(_) => {
                    text = Arc::new(Text::Held(unpacked.rest(Vec::new())?));
                    self::blocks(scan, shape, text)?
                }
            }
        }
    };
    let places: Arc<[usize]> = places(scan, shape, &names)?.into();
    let (delimiter, width, header) = (scan.csv.delimiter, names.len(), scan.read.header);
    let nulls: Arc<[Arc<str>]> = scan.read.nulls.clone().into();
    let (shape, most) = (shape.clone(), shape.most());
    let pieces = blocks.flat_map(move |block| {
        let Block {
            text,
            rows: range,
            unclosed,
            lines,
        } = match block {
            Ok(block) => block,
            Err(err) => return std::iter::once(failed(err)).chain(None),
        };
        let (source, file) = (text.clone(), shape.file.clone());
        let shape = shape.clone();
        let (places, nulls) = (places.clone(), nulls.clone());
        let open = unclosed.map(|quote| {
            let line = lines + line_of(&text, quote);
            failed(Error::new(format!(
                "{}, line {line}: the quote that opens a field here is never closed",
                shape.file
            )))
        });
        let piece = move |batches: &mut Batches| {
            let start = range.start;
            let place = |at: usize| {
                let line = lines + line_of(&text, start + at);
                format!("{}, line {line}", shape.file)
            };
            let table = Table {
                shape: &shape,
                delimiter,
                width,
                places: &places,
                nulls: Nulls::Empty(&nulls),
                place: &place,
            };
            let (rows, broken) = match std::str::from_utf8(&text[range.clone()]) {
                Ok(rows) => (rows, false),
                Err(err) => {
                    // The rows before the one with the first bad byte are read.
                    let bad = range.start + err.valid_up_to();
                    let mut start = range.start;
                    loop {
                        let end = row_end(&text, start, Place::Outside, delimiter);
                        if end > bad {
                            break;
                        }
                        start = end;
                    }
                    let whole = std::str::from_utf8(&text[range.start..start]);
                    (whole.expect("the text before is UTF-8"), true)
                }
            };
            let before = batches.len();
            let Some(Wrong { at, what }) = table.read(rows, most, batches)? else {
                let read: usize = batches[before..].iter().map(RecordBatch::num_rows).sum();
                return match broken && read < most {
                    true => Err(not_utf8(&shape.file)),
                    false => Ok(()),
                };
            };
            let what = match what {
                What::Value(what) => what,
                What::Width(found) => {
                    let found = match found {
                        1 => "1 field".to_string(),
                        found => format!("{found} fields"),
                    };
                    // The number of columns of a file is that of its first line.
                    let first = if header { "header" } else { "first row" };
                    format!("the row has {found}, but the {first} has {width}")
                }
            };
            Err(Error::new(format!("{}: {what}", place(at))))
        };
        std::iter::once(reading(&source, &file, piece)).chain(open)
    });
    Ok(Box::new(pieces))
}

#[cfg(test)]
mod tests {
    use biggo_plan::{ColType, DataType, Field};

    use super::*;
    use crate::packed::tests::gzip;

    fn ranges(data: &[u8], target: usize, delimiter: u8) -> Vec<Range<usize>> {
        let text = Arc::new(Text::Held(data.to_vec()));
        let ranges = Ranges::new(text, 0, target, delimiter);
        ranges.map(|(range, _)| range).collect()
    }

    #[test]
    fn a_packed_text_is_cut_where_the_text_is() {
        let parts = [
            "a",
            "b",
            ",",
            "\"",
            "\"",
            "\n",
            "\n",
            "\r\n",
            "\r",
            "\"\"",
            "some words",
        ];
        let mut below = chance();
        for _ in 0..500 {
            let count = below(60) + 1;
            let text: String = (0..count).map(|_| parts[below(parts.len())]).collect();
            let packed = Arc::new(Text::Held(gzip(text.as_bytes())));
            for target in [1, 2, 3, 5, 8, 13, 40] {
                let unpacked = Unpacked::new(&packed, Packing::Gzip, "x.csv.gz").unwrap();
                let parts = Parts::new(unpacked, Vec::new(), 0, cutter(target, b','));
                let (mut at, mut found) = (0, Vec::new());
                for part in parts {
                    let Part {
                        text: part, lines, ..
                    } = part.unwrap();
                    assert_eq!(lines, line_of(text.as_bytes(), at) - 1, "{text:?}");
                    assert_eq!(part[..], text.as_bytes()[at..at + part.len()]);
                    found.push(at..at + part.len());
                    at += part.len();
                }
                // The last range of a text that ends inside quotes leaves out its last row.
                let mut known = ranges(text.as_bytes(), target, b',');
                known.last_mut().unwrap().end = text.len();
                assert_eq!(found, known, "{text:?} cut at {target}");
            }
        }
    }

    /// The rows of a text as the `csv` crate finds them, which knows the format well.
    fn records(data: &[u8], delimiter: u8) -> Vec<Vec<String>> {
        let mut builder = ::csv::ReaderBuilder::new();
        builder
            .has_headers(false)
            .flexible(true)
            .delimiter(delimiter);
        let records = builder.from_reader(data).into_records();
        records
            .map(|record| record.unwrap().iter().map(str::to_string).collect())
            .collect()
    }

    /// The rows of a text as this reader finds them, as far as they have `width` fields.
    fn rows(text: &str, delimiter: u8, width: usize) -> (Vec<Vec<String>>, Option<usize>) {
        fn texts(texts: &impl Texts, rows: usize, width: usize) -> Vec<Vec<String>> {
            let row = |row| (0..width).map(move |column| texts.text(row, column).unwrap().into());
            (0..rows).map(|at| row(at).collect()).collect()
        }
        let slow = Rows::of(text, delimiter, width);
        let found = texts(&slow, slow.starts.len(), width);
        // The quick way is only taken when it finds the same.
        if let Some(quick) = Regular::of(text, delimiter, width) {
            assert_eq!(texts(&quick, quick.rows(), width), found, "{text:?}");
            assert!(slow.odd.is_none(), "{text:?}");
            for (row, &start) in slow.starts.iter().enumerate() {
                assert_eq!(quick.start(row), start as usize, "{text:?}");
            }
        }
        (found, slow.odd.map(|(_, fields)| fields))
    }

    /// Numbers that look like chance, the same in every run.
    fn chance() -> impl FnMut(usize) -> usize {
        let mut seed = 1u64;
        move |limit| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % limit
        }
    }

    #[test]
    fn rows_are_those_that_the_csv_crate_finds() {
        let parts = [
            "a", "b", "é", ",", ",", ",", ";", "\"", "\"", "\n", "\n", "\r\n", "\r", "\"\"",
        ];
        let mut below = chance();
        for _ in 0..20_000 {
            let count = below(30) + 1;
            let text: String = (0..count).map(|_| parts[below(parts.len())]).collect();
            for &delimiter in b",;" {
                let known = records(text.as_bytes(), delimiter);
                for width in 1..4 {
                    let even = known.iter().take_while(|row| row.len() == width);
                    let even: Vec<Vec<String>> = even.cloned().collect();
                    let odd = known.get(even.len()).map(Vec::len);
                    assert_eq!(rows(&text, delimiter, width), (even, odd), "{text:?}");
                }
            }
        }
    }

    #[test]
    fn regular_rows_are_read_the_quick_way() {
        let quick = |text: &str, width| Regular::of(text, b',', width).is_some();
        assert!(quick("a,b\nc,d\n", 2));
        assert!(quick("a,b\r\nc,d", 2));
        assert!(quick("a\nb\n", 1));
        assert!(!quick("a,\"b\"\n", 2));
        assert!(!quick("a,b\n\nc,d\n", 2));
        assert!(!quick("a\n\nb\n", 1));
        assert!(!quick("a,b,c\n", 2));
        assert!(!quick("a\rb\n", 1));
    }

    #[test]
    fn pieces_have_the_rows_of_the_whole() {
        let parts = [
            "a", "b", ",", ",", "\"", "\"", "\n", "\n", "\r\n", "\r", "\"\"",
        ];
        let mut below = chance();
        for _ in 0..1_000 {
            let count = below(40) + 1;
            let text: String = (0..count).map(|_| parts[below(parts.len())]).collect();
            let data = text.as_bytes();
            for target in [1, 2, 3, 5, 8, 13] {
                let cut = Ranges::new(Arc::new(Text::Held(data.to_vec())), 0, target, b',');
                let mut whole = Vec::new();
                let mut found = Vec::new();
                for (range, unclosed) in cut {
                    // The row that a quote runs away with is left out, and that is said.
                    let end = if unclosed.is_some() {
                        data.len()
                    } else {
                        range.end
                    };
                    whole.extend_from_slice(&data[range.start..end]);
                    found.extend(records(&data[range.start..end], b','));
                }
                assert_eq!(whole, data);
                assert_eq!(found, records(data, b','), "{text:?} cut at {target}");
            }
        }
    }

    #[test]
    fn pieces_do_not_depend_on_how_many_are_looked_at_at_once() {
        let mut below = chance();
        let parts = ["ab,", "\"x\ny\"\n", "1\n", "\"", ",", "\r\n"];
        let text: String = (0..3_000).map(|_| parts[below(parts.len())]).collect();
        let on = |threads| {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build();
            pool.unwrap().install(|| ranges(text.as_bytes(), 64, b','))
        };
        let one = on(1);
        assert!(one.len() > 20);
        assert_eq!(one, on(7));
    }

    #[test]
    fn a_quote_that_is_never_closed_is_found() {
        let found = |text: &str| {
            let text = Arc::new(Text::Held(text.as_bytes().to_vec()));
            let mut last = None;
            for (range, unclosed) in Ranges::new(text, 0, 4, b',') {
                last = unclosed.map(|quote| (range.end, quote));
            }
            last
        };
        assert_eq!(found("a,b\nc,\"d\ne,f\n"), Some((4, 6)));
        assert_eq!(found("a,b\nc,\"d\ne\",f\"g\n"), None);
        // The quote after the inches opens nothing.
        assert_eq!(found("a,b\n24\",d\n"), None);
    }

    #[test]
    fn delimiters_and_line_breaks_are_found_eight_bytes_at_a_time() {
        let mut below = chance();
        // The bytes one above and one below those looked for, and others with the high bit.
        let bytes = [
            b',',
            b'\n',
            b',' + 1,
            b',' - 1,
            9,
            11,
            0,
            0x80,
            0xac,
            0x8a,
            0xff,
            b'a',
        ];
        for _ in 0..2_000 {
            let data: Vec<u8> = (0..below(40)).map(|_| bytes[below(bytes.len())]).collect();
            let plainly = (0..data.len()).filter(|&at| matches!(data[at], b',' | b'\n'));
            let plainly: Vec<u32> = plainly.map(|at| at as u32).collect();
            assert_eq!(separators(&data, b','), plainly, "{data:?}");
        }
    }

    #[test]
    fn the_first_row_ends_where_the_next_one_starts() {
        let first = |text: &str, delimiter| {
            let (names, after) = first_row(text, delimiter);
            (names, text[after..].to_string())
        };
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            first("a,b c,\"d,e\",\"f\"\"g\"\r\n1,2,3,4\n", b','),
            (names(&["a", "b c", "d,e", "f\"g"]), "1,2,3,4\n".to_string())
        );
        assert_eq!(
            first("\u{feff}id,ชื่อ\r1,x\r", b','),
            (names(&["id", "ชื่อ"]), "1,x\r".to_string())
        );
        assert_eq!(
            first("a,b\t\"c\td\"", b'\t'),
            (names(&["a,b", "c\td"]), String::new())
        );
    }

    #[test]
    fn lines_are_counted_whatever_ends_them() {
        for text in ["a\nb\nc", "a\r\nb\r\nc", "a\rb\rc"] {
            assert_eq!(line_of(text.as_bytes(), text.len() - 1), 3, "{text:?}");
            assert_eq!(
                line_end(text.as_bytes(), 0),
                text.find('b').unwrap(),
                "{text:?}"
            );
        }
    }

    /// Hands out a text a few bytes at a time, as a connection does.
    struct Dripping<'t>(&'t [u8], usize);

    impl io::Read for Dripping<'_> {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            let count = self.1.min(self.0.len()).min(into.len());
            into[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[test]
    fn rows_of_a_server_are_read_as_they_come() {
        let fields = vec![
            Field::new("id", ColType::required(DataType::Int)),
            Field::new("note", ColType::nullable(DataType::Str)),
        ];
        let shape = Shape::plain("a server", fields);
        let table = Table {
            shape: &shape,
            delimiter: b',',
            width: 2,
            places: &[0, 1],
            nulls: Nulls::Only("\\N"),
            place: &|_| String::new(),
        };
        let mut text = String::new();
        for id in 0..150_000 {
            text += match id % 3 {
                0 => "7,\"two\nlines, and \"\"quotes\"\"\"\n",
                1 => "8,\\N\n",
                _ => "9,\"\"\n",
            };
        }
        let mut batches = Batches::default();
        let source = io::BufReader::with_capacity(1 << 16, Dripping(text.as_bytes(), 9_999));
        let read = table.receive(source, |err| Error::new(err.to_string()), &mut batches);
        read.unwrap();
        let count: usize = batches.iter().map(RecordBatch::num_rows).sum();
        assert_eq!(count, 150_000);
        let missing: usize = batches
            .iter()
            .map(|batch| batch.column(1).null_count())
            .sum();
        assert_eq!(missing, 50_000);

        let mut batches = Batches::default();
        let source = io::BufReader::new(&b"1,a\nx,b\n"[..]);
        let read = table.receive(source, |err| Error::new(err.to_string()), &mut batches);
        let message = read.unwrap_err().message;
        assert_eq!(
            message,
            "a server: cannot read 'x' as an int for column `id`"
        );
        assert_eq!(batches[0].num_rows(), 1);
    }
}
