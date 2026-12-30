//! Reads and writes Excel workbooks. The cells of a sheet come in no form that could be cut
//! into pieces, so a sheet is read on one core, from its first row to its last.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::datatypes::{
    DataType as ArrowType, Date32Type, Decimal128Type, DurationMicrosecondType, Float64Type,
    Int64Type, TimestampMicrosecondType,
};
use biggo_plan::read::{self, Read, Unread};
use biggo_plan::{DataType, Plan, Quoted, ReadOptions, Scalar, Scan, Schema, scalar, shown_path};
use calamine::{Cell, Data, DataRef, ExcelDateTime, Reader, Sheets, Xlsx, open_workbook_auto};
use rust_xlsxwriter::{Format, Workbook, Worksheet, XlsxError};
use unicode_width::UnicodeWidthStr;

use crate::draft::{Draft, Target};
use crate::expr::to_strings;
use crate::fields::{Fault, checked};
use crate::guard::guarded_write;
use crate::scan::{Batches, Gathered, Piece, Pieces, Shape, Unreadable, watched};
use crate::shared::Shared;
use crate::{Error, Result, execute, optimize};

/// The rows of a sheet, and so the rows of a table that fits in one with its header.
const SHEET_ROWS: usize = 1_048_576;

/// The days from the day Excel counts from, 30 December 1899, to 1 January 1970.
const EPOCH_DAYS: f64 = 25_569.0;

const DAY_SECONDS: f64 = 86_400.0;

/// The whole numbers that Excel, which keeps every number as a float, holds exactly.
const EXACT: i64 = 1 << 53;

/// The row and the column of a cell that is named as Excel names it, counted from 0: `B7` is
/// the second column of the seventh row. `B`, the name of a column, has no row.
fn cell_at(name: &str) -> Option<(Option<u32>, u32)> {
    let digits = name.find(|c: char| c.is_ascii_digit());
    let (letters, row) = name.split_at(digits.unwrap_or(name.len()));
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let mut column = 0u32;
    for letter in letters.chars() {
        let place = u32::from(letter.to_ascii_uppercase()).checked_sub(u32::from('A'))?;
        column = column * 26 + (place < 26).then_some(place + 1)?;
    }
    let row = match row {
        "" => None,
        row => Some(row.parse::<u32>().ok()?.checked_sub(1)?),
    };
    Some((row, column - 1))
}

/// The two corners of a range written as `B3:F200`. Where a row is left out, as in `B:F` and
/// in `B3:F`, the block begins with the first row of the sheet, or goes on to the last.
fn corners(range: &str) -> Result<((u32, u32), (u32, u32))> {
    let parsed = range.split_once(':').and_then(|(from, to)| {
        let (top, left) = cell_at(from.trim())?;
        let (bottom, right) = cell_at(to.trim())?;
        Some((
            (top.unwrap_or(0), left),
            (bottom.unwrap_or(u32::MAX), right),
        ))
    });
    match parsed {
        Some((from, to)) if from.0 <= to.0 && from.1 <= to.1 => Ok((from, to)),
        _ => Err(Error::new(format!(
            "`range` names the first and the last cell of a block, as in \"B3:F200\", or its \
             first and last column, as in \"B:F\"; found {}",
            Quoted(range)
        ))),
    }
}

/// The name of a cell as Excel writes it, the inverse of `cell_at`.
fn cell_name((row, column): (u32, u32)) -> String {
    let mut letters = Vec::new();
    let mut rest = column + 1;
    while rest > 0 {
        letters.push(char::from(b'A' + ((rest - 1) % 26) as u8));
        rest = (rest - 1) / 26;
    }
    letters.iter().rev().collect::<String>() + &(row + 1).to_string()
}

/// A sheet of an open workbook, or the block of it that is read.
pub(crate) struct Sheet {
    workbook: Sheets<BufReader<File>>,
    /// The name of the file in messages.
    shown: String,
    pub(crate) name: String,
    /// The first and the last cell of the block.
    block: Option<((u32, u32), (u32, u32))>,
}

/// A cell that holds something: its row and column, and what it holds.
type Placed<'w> = ((u32, u32), DataRef<'w>);

/// The rows of a sheet that hold something, from the first to the last.
pub(crate) struct Rows<'w> {
    next: Box<dyn FnMut() -> Result<Option<Placed<'w>>> + 'w>,
    block: Option<((u32, u32), (u32, u32))>,
    /// The first cell of the row after the last one that was read.
    ahead: Option<Placed<'w>>,
    /// That there are no more cells. The reader of a workbook must not be asked again then.
    ended: bool,
    /// Said of the file when its rows are not in order.
    unordered: String,
}

impl<'w> Rows<'w> {
    /// The next cell that holds something and is within the block.
    fn cell(&mut self) -> Result<Option<Placed<'w>>> {
        while !self.ended {
            let Some((place, value)) = (self.next)()? else {
                self.ended = true;
                break;
            };
            let within = |((top, left), (bottom, right)): ((u32, u32), (u32, u32))| {
                (top..=bottom).contains(&place.0) && (left..=right).contains(&place.1)
            };
            if value != DataRef::Empty && self.block.is_none_or(within) {
                return Ok(Some((place, value)));
            }
        }
        Ok(None)
    }

    /// Reads the next row into `cells`, each with the number of its column, and returns the
    /// number of the row, counted from 0. A row in which every cell is empty is passed over.
    pub(crate) fn next(&mut self, cells: &mut Vec<(u32, DataRef<'w>)>) -> Result<Option<u32>> {
        cells.clear();
        let first = match self.ahead.take() {
            Some(first) => Some(first),
            None => self.cell()?,
        };
        let Some(((row, column), value)) = first else {
            return Ok(None);
        };
        cells.push((column, value));
        while let Some(((other, column), value)) = self.cell()? {
            if other == row {
                cells.push((column, value));
                continue;
            }
            if other < row {
                return Err(Error::new(self.unordered.clone()));
            }
            self.ahead = Some(((other, column), value));
            break;
        }
        if !cells.is_sorted_by_key(|(column, _)| *column) {
            cells.sort_by_key(|(column, _)| *column);
        }
        Ok(Some(row))
    }
}

/// A cell of a sheet that is read whole, in the form that the readers of single cells give.
fn owned(cell: Data) -> DataRef<'static> {
    match cell {
        Data::Int(value) => DataRef::Int(value),
        Data::Float(value) => DataRef::Float(value),
        Data::String(text) => DataRef::String(text),
        Data::Bool(value) => DataRef::Bool(value),
        Data::DateTime(value) => DataRef::DateTime(value),
        Data::DateTimeIso(text) => DataRef::DateTimeIso(text),
        Data::DurationIso(text) => DataRef::DurationIso(text),
        Data::Error(error) => DataRef::Error(error),
        Data::Empty => DataRef::Empty,
    }
}

impl Sheet {
    /// Opens the sheet of that name, or the first, of the workbook at `path`, which messages
    /// call `shown`.
    pub(crate) fn open(
        path: &Path,
        shown: &str,
        sheet: Option<&str>,
        range: Option<&str>,
    ) -> Result<Sheet> {
        // Opened first as any file, for the same message as the other readers give.
        crate::open(path, shown)?;
        let workbook = open_workbook_auto(path).map_err(|err| match err {
            calamine::Error::Msg(_) => Error::new(format!(
                "{shown} is not a workbook by its name; those that can be read are \
                 .xlsx, .xlsm, .xlsb, .xls and .ods"
            )),
            err => Error::new(format!("cannot read {shown} as a workbook: {err}")),
        })?;
        let names = workbook.sheet_names();
        let name = match sheet {
            Some(sheet) if names.iter().any(|name| name == sheet) => sheet.to_string(),
            Some(sheet) => {
                return Err(Error::new(format!(
                    "{shown} has no sheet {}; its sheets are {}",
                    Quoted(sheet),
                    names.join(", ")
                )));
            }
            None => match names.first() {
                Some(first) => first.clone(),
                None => return Err(Error::new(format!("{shown} has no sheets"))),
            },
        };
        Ok(Sheet {
            workbook,
            shown: shown.to_string(),
            name,
            block: range.map(corners).transpose()?,
        })
    }

    /// The names of the other sheets of the workbook.
    pub(crate) fn others(&self) -> Vec<String> {
        let names = self.workbook.sheet_names().into_iter();
        names.filter(|name| *name != self.name).collect()
    }

    pub(crate) fn rows<'w>(&'w mut self) -> Result<Rows<'w>> {
        let (shown, name) = (self.shown.clone(), self.name.clone());
        let unordered = format!(
            "the rows of sheet {} of {shown} are not in order, so the file is damaged; \
             a program such as Excel can repair it: open it there, and save it again",
            Quoted(&name)
        );
        fn failed(shown: &str, name: &str, why: impl std::fmt::Display) -> Error {
            Error::new(format!(
                "cannot read sheet {} of {shown}: {why}",
                Quoted(name)
            ))
        }
        fn placed(cell: Cell<DataRef<'_>>) -> Placed<'_> {
            (cell.get_position(), cell.get_value().clone())
        }
        // Where cells can be read one after the other, a sheet takes no more memory than its
        // widest row, however far apart its cells are.
        let next: Box<dyn FnMut() -> Result<Option<Placed<'w>>> + 'w> = match &mut self.workbook {
            Sheets::Xlsx(workbook) => {
                let cells = workbook.worksheet_cells_reader(&name);
                let mut cells = cells.map_err(|err| failed(&shown, &name, err))?;
                Box::new(move || {
                    let cell = cells
                        .next_cell()
                        .map_err(|err| failed(&shown, &name, err))?;
                    Ok(cell.map(placed))
                })
            }
            Sheets::Xlsb(workbook) => {
                let cells = workbook.worksheet_cells_reader(&name);
                let mut cells = cells.map_err(|err| failed(&shown, &name, err))?;
                Box::new(move || {
                    let cell = cells
                        .next_cell()
                        .map_err(|err| failed(&shown, &name, err))?;
                    Ok(cell.map(placed))
                })
            }
            whole => {
                let cells = whole.worksheet_range(&name);
                let cells = cells.map_err(|err| failed(&shown, &name, err))?;
                let (top, left) = cells.start().unwrap_or_default();
                let width = cells.width().max(1);
                let mut cells = cells.into_rows().flatten().enumerate();
                Box::new(move || {
                    let next = cells.find(|(_, cell)| *cell != Data::Empty);
                    Ok(next.map(|(at, cell)| {
                        let place = (top + (at / width) as u32, left + (at % width) as u32);
                        (place, owned(cell))
                    }))
                })
            }
        };
        Ok(Rows {
            next,
            block: self.block,
            ahead: None,
            ended: false,
            unordered,
        })
    }

    /// The first row that is read when `skip` rows are passed over, counted from the first
    /// row of the sheet, or of the block.
    pub(crate) fn first_row(&self, skip: usize) -> u32 {
        let top = self.block.map_or(0, |((top, _), _)| top);
        top.saturating_add(u32::try_from(skip).unwrap_or(u32::MAX))
    }

    /// The first and the last column that hold something in the rows from `first`, or that
    /// the block spans. `None` if there is nothing in them.
    pub(crate) fn columns(&mut self, first: u32) -> Result<Option<(u32, u32)>> {
        if let Some(((_, left), (_, right))) = self.block {
            return Ok(Some((left, right)));
        }
        let mut found: Option<(u32, u32)> = None;
        let mut rows = self.rows()?;
        while let Some(((row, column), _)) = rows.cell()? {
            if row >= first {
                let (left, right) = found.unwrap_or((column, column));
                found = Some((left.min(column), right.max(column)));
            }
        }
        Ok(found)
    }

    /// What to say of a sheet without a row to read.
    pub(crate) fn nothing(&self) -> Error {
        Error::new(format!(
            "sheet {} of {} has no rows to read",
            Quoted(&self.name),
            self.shown
        ))
    }
}

/// A date or a time of a cell as text: a date alone when the time is midnight.
fn moment(cell: &ExcelDateTime) -> Option<String> {
    let moment = cell.as_datetime()?;
    let day = moment.format("%Y-%m-%d");
    let time = moment.format("%H:%M:%S%.f").to_string();
    Some(match time == "00:00:00" {
        true => day.to_string(),
        false => format!("{day}T{time}"),
    })
}

/// The seconds of a length of time, which Excel keeps in days.
fn seconds(cell: &ExcelDateTime) -> f64 {
    (cell.as_f64() * DAY_SECONDS * 1e6).round() / 1e6
}

/// The text of a cell, as the text of the same value in a CSV file would be: a whole number
/// has no `.0`, and a length of time is a number of seconds. `None` for a cell with nothing
/// in it, or with an error such as `#N/A`.
pub(crate) fn text(cell: &DataRef) -> Option<String> {
    Some(match cell {
        DataRef::Empty | DataRef::Error(_) => return None,
        DataRef::String(text) | DataRef::DateTimeIso(text) | DataRef::DurationIso(text) => {
            text.clone()
        }
        DataRef::SharedString(text) => text.to_string(),
        DataRef::Int(value) => value.to_string(),
        DataRef::Float(value) => value.to_string(),
        DataRef::Bool(value) => value.to_string(),
        DataRef::DateTime(value) if value.is_duration() => seconds(value).to_string(),
        DataRef::DateTime(value) => moment(value).unwrap_or_else(|| value.as_f64().to_string()),
    })
}

/// Reads a cell as a value of the type `dtype`. A cell knows what it holds, a number, text,
/// a truth value or a time, whatever its column is declared as.
fn value(cell: &DataRef, dtype: DataType, options: &ReadOptions) -> Read<Scalar> {
    let spelling = &options.spelling;
    let is_null = |text: &str| {
        // Text around a number or a date is typed by hand, and often has a space after it.
        let null = |null: &Arc<str>| match dtype {
            DataType::Str => **null == *text,
            _ => **null == *text.trim(),
        };
        text.is_empty() || options.nulls.iter().any(null)
    };
    let of_text = |text: &str| match is_null(text) {
        true => Ok(Scalar::Null),
        false => spelling.value(text, dtype),
    };
    match cell {
        DataRef::Empty | DataRef::Error(_) => Ok(Scalar::Null),
        DataRef::String(text) => of_text(text),
        DataRef::SharedString(text) => of_text(text),
        // The program that wrote the workbook gives these their form.
        DataRef::DateTimeIso(text) | DataRef::DurationIso(text) => match is_null(text) {
            true => Ok(Scalar::Null),
            false => read::value(text, dtype, spelling.zone),
        },
        DataRef::Int(value) => read::of_int(*value, dtype),
        DataRef::Float(value) => read::of_float(*value, dtype),
        DataRef::Bool(value) => match dtype {
            DataType::Bool => Ok(Scalar::Bool(*value)),
            DataType::Str => Ok(Scalar::Str(value.to_string().into())),
            _ => Err(Unread::Form),
        },
        DataRef::DateTime(value) if value.is_duration() || dtype == DataType::Duration => {
            read::of_float(seconds(value), dtype)
        }
        DataRef::DateTime(value) => {
            let text = moment(value).ok_or(Unread::Range)?;
            read::value(&text, dtype, None)
        }
    }
}

/// The names of the columns from the cells of a header, each with the number of its column.
/// The spaces around a name, which cannot be seen in a sheet, are not part of it.
pub(crate) fn header(cells: &[(u32, DataRef)]) -> Vec<(u32, String)> {
    let named = cells.iter().filter_map(|(column, cell)| {
        let name = text(cell)?.trim().to_string();
        (!name.is_empty()).then_some((*column, name))
    });
    named.collect()
}

/// The cell in a column of a row, whose cells are in the order of their columns.
pub(crate) fn cell_in<'c, 'w>(cells: &'c [(u32, DataRef<'w>)], column: u32) -> &'c DataRef<'w> {
    let after = cells.partition_point(|(other, _)| *other <= column);
    match after.checked_sub(1).map(|at| &cells[at]) {
        Some((other, cell)) if *other == column => cell,
        _ => &DataRef::Empty,
    }
}

fn read(scan: &Scan, shape: &Shape, batches: &mut Batches) -> Result<()> {
    let (file, options) = (&shape.file, &scan.read);
    let (name, range) = (options.sheet.as_deref(), options.range.as_deref());
    let mut sheet = Sheet::open(&scan.path, file, name, range)?;
    let first = sheet.first_row(options.skip);
    let nothing = sheet.nothing();
    let name = Quoted(&sheet.name).to_string();
    // Without a header the columns are the declared ones, in their order.
    let declared: Option<Vec<(u32, String)>> = match options.header {
        true => None,
        false => {
            let names = scan.names_in_file();
            let Some((left, right)) = sheet.columns(first)? else {
                return Err(nothing);
            };
            let width = (right - left + 1) as usize;
            if width < names.len() {
                let columns = if width == 1 { "column" } else { "columns" };
                return Err(Error::new(format!(
                    "sheet {name} of {file} has {width} {columns}, but its row type has {}",
                    names.len()
                )));
            }
            Some((left..).zip(names).collect())
        }
    };

    let mut rows = sheet.rows()?;
    let mut cells = Vec::new();
    // The first row from `first` on that holds something.
    let mut next = rows.next(&mut cells)?;
    while next.is_some_and(|row| row < first) {
        next = rows.next(&mut cells)?;
    }
    let names = match declared {
        Some(names) => names,
        None if next.is_none() => return Err(nothing),
        None => {
            let names = header(&cells);
            next = rows.next(&mut cells)?;
            names
        }
    };
    let mut places = Vec::with_capacity(shape.read.fields.len());
    for field in &shape.read.fields {
        let place = names.iter().find(|(_, name)| *name == *field.name);
        places.push(place.map(|(column, _)| *column).ok_or_else(|| {
            let names: Vec<String> = names.iter().map(|(_, name)| name.clone()).collect();
            shape.missing_column(&field.name, &names)
        })?);
    }

    let mut gathered = Gathered::new(shape);
    let mut lost = Unreadable::default();
    while let Some(row) = next.filter(|_| gathered.wants_more()) {
        gathered.row(batches, |index, field| {
            let cell = cell_in(&cells, places[index]);
            let value = value(cell, field.ty.dtype, options);
            let value = checked(value, field, || match cell {
                DataRef::Error(error) => error.to_string(),
                cell => text(cell).unwrap_or_default(),
            });
            value.or_else(|fault| {
                let message = || {
                    let place = cell_name((row, places[index]));
                    let what = shape.told(&fault, field, "column");
                    format!("{file}, sheet {name}, cell {place}: {what}")
                };
                if shape.lenient && field.ty.nullable && matches!(fault, Fault::Unread(..)) {
                    lost.add(1, message);
                    return Ok(Scalar::Null);
                }
                Err(Error::new(message()))
            })
        })?;
        next = match rows.next(&mut cells) {
            Ok(next) => next,
            Err(err) => {
                gathered.flush(batches)?;
                return Err(err);
            }
        };
    }
    batches.lost = lost;
    gathered.flush(batches)
}

pub(crate) fn pieces(scan: &Scan, shape: &Arc<Shape>) -> Result<Pieces> {
    let (scan, shape) = (scan.clone(), shape.clone());
    let piece = move |batches: &mut Batches| {
        let source = Shared::open(&scan.path, &shape.file)?;
        watched(
            &shape.file,
            || source.changed(),
            batches,
            |batches| read(&scan, &shape, batches),
        )
    };
    Ok(Box::new(std::iter::once(Box::new(piece) as Piece)))
}

/// Checks that a workbook with the one sheet `sheet` can take the place of what is at `path`:
/// the sheets that somebody else put into a workbook are not removed.
fn check_replaced(target: &Target, sheet: &str) -> Result<()> {
    let refuse = |why: String| Err(target.refuse(why));
    let existing = std::fs::metadata(&target.path).ok();
    // What is no file, such as a pipe, has no sheets, and may have any name.
    if existing.as_ref().is_some_and(|found| !found.is_file()) {
        return Ok(());
    }
    let extension = target.path.extension().and_then(|name| name.to_str());
    if !extension.is_some_and(|name| name.eq_ignore_ascii_case("xlsx")) {
        return refuse("the name of a workbook has to end in .xlsx".into());
    }
    if existing.is_none_or(|found| found.len() == 0) {
        return Ok(());
    }
    let way_out = "write to another file, or delete this one first";
    let file = BufReader::new(crate::open(&target.path, &target.shown)?);
    let names = match Xlsx::new(file) {
        Ok(workbook) => workbook.sheet_names(),
        Err(err) => {
            return refuse(format!(
                "the file that is there cannot be read as a workbook ({err}); {way_out}"
            ));
        }
    };
    // Excel takes two names that differ only in the case of their letters for one.
    let same = |name: &String| name.to_lowercase() == sheet.to_lowercase();
    let others: Vec<String> = names.into_iter().filter(|name| !same(name)).collect();
    match others.is_empty() {
        true => Ok(()),
        false => refuse(format!(
            "the workbook that is there has other sheets, which would be lost: {}; {way_out}",
            others.join(", ")
        )),
    }
}

/// Writes a table as a workbook with one sheet, with the names of the columns in its
/// first row. The rows wait in a temporary file until the workbook is put together, and only
/// the texts, each of them once, in memory.
pub fn write_excel(plan: &Arc<Plan>, target: &Target, sheet: &str) -> Result<()> {
    check_replaced(target, sheet)?;
    let batches = execute(&optimize(plan))?;
    let mut book = guarded_write(target, || Book::new(&plan.schema(), target, sheet))?;
    for batch in batches {
        let batch = batch?;
        guarded_write(target, || book.add(&batch))?;
    }
    let (file, draft) = Draft::create(target)?;
    guarded_write(target, || book.save(file))?;
    draft.keep()
}

/// A workbook that is being written.
struct Book<'t> {
    workbook: Workbook,
    target: &'t Target,
    day: Format,
    moment: Format,
    /// How many letters the widest value of each column takes.
    widths: Vec<usize>,
    /// The rows that have been written, with the header.
    rows: usize,
}

impl Book<'_> {
    fn new<'t>(schema: &Schema, target: &'t Target, sheet: &str) -> Result<Book<'t>> {
        let refuse = |err: XlsxError| target.refuse(err);
        let mut workbook = Workbook::new();
        let folder = std::env::temp_dir();
        let no_file = |err: XlsxError| {
            let folder = shown_path(&folder);
            let why = match err {
                XlsxError::TempFileError(_, why) => why.to_string(),
                err => err.to_string(),
            };
            target.refuse(format!("no temporary file can be made in {folder}: {why}"))
        };
        workbook.set_tempdir(&folder).map_err(no_file)?;
        let page = workbook.add_worksheet_with_low_memory().map_err(no_file)?;
        page.set_name(sheet).map_err(|_| {
            Error::new(format!(
                "a sheet cannot be named {}: a name has 1 to 31 characters, \
                 none of them [ ] : * ? / \\, and no ' at either end",
                Quoted(sheet)
            ))
        })?;
        let bold = Format::new().set_bold();
        for (place, name) in schema.names().enumerate() {
            page.write_string_with_format(0, place as u16, &**name, &bold)
                .map_err(refuse)?;
        }
        // The names stay in sight however far down the reader goes.
        page.set_freeze_panes(1, 0).map_err(refuse)?;
        Ok(Book {
            workbook,
            target,
            day: Format::new().set_num_format("yyyy-mm-dd"),
            moment: Format::new().set_num_format("yyyy-mm-dd hh:mm:ss"),
            widths: schema.names().map(|name| name.width()).collect(),
            rows: 1,
        })
    }

    fn page(&mut self) -> Result<&mut Worksheet> {
        let page = self.workbook.worksheet_from_index(0);
        page.map_err(|err| self.target.refuse(err))
    }

    /// Writes the rows of a batch one after the other: those before the last one written are
    /// not in memory any more.
    fn add(&mut self, batch: &RecordBatch) -> Result<()> {
        if self.rows + batch.num_rows() > SHEET_ROWS {
            return Err(Error::new(format!(
                "a sheet holds {} rows under its header, and the table has more",
                SHEET_ROWS - 1
            )));
        }
        for (width, column) in self.widths.iter_mut().zip(batch.columns()) {
            *width = (*width).max(widest(column)?);
        }
        let (day, moment) = (self.day.clone(), self.moment.clone());
        let (first, target) = (self.rows, self.target);
        let page = self.page()?;
        for row in 0..batch.num_rows() {
            for (place, column) in batch.columns().iter().enumerate() {
                if column.is_valid(row) {
                    let at = ((first + row) as u32, place as u16);
                    let written = write_cell(page, at, column, row, &day, &moment);
                    written.map_err(|err| target.refuse(err))?;
                }
            }
        }
        self.rows += batch.num_rows();
        Ok(())
    }

    fn save(mut self, file: File) -> Result<()> {
        let (widths, target) = (std::mem::take(&mut self.widths), self.target);
        let page = self.page()?;
        for (place, width) in widths.into_iter().enumerate() {
            // A little more than the text takes, as Excel itself leaves.
            let width = width.clamp(NARROWEST, WIDEST) as f64 + 1.5;
            let set = page.set_column_width(place as u16, width);
            set.map_err(|err| target.refuse(err))?;
        }
        let saved = self.workbook.save_to_writer(file);
        saved.map_err(|err| target.refuse(err))
    }
}

/// Writes the value of a column in one of its rows, which is not null, to a cell.
fn write_cell(
    page: &mut Worksheet,
    (row, place): (u32, u16),
    column: &ArrayRef,
    index: usize,
    day: &Format,
    moment: &Format,
) -> std::result::Result<(), XlsxError> {
    match column.data_type() {
        ArrowType::Int64 => {
            let value = column.as_primitive::<Int64Type>().value(index);
            // A number too large to be kept exactly is written as text.
            match value.unsigned_abs() <= EXACT as u64 {
                true => page.write_number(row, place, value as f64),
                false => page.write_string(row, place, value.to_string()),
            }
        }
        ArrowType::Float64 => {
            let value = column.as_primitive::<Float64Type>().value(index);
            // A sheet has no cell for a number that is not finite.
            match value.is_finite() {
                true => page.write_number(row, place, value),
                false => page.write_string(row, place, value.to_string()),
            }
        }
        ArrowType::Boolean => page.write_boolean(row, place, column.as_boolean().value(index)),
        ArrowType::Date32 => {
            let days = column.as_primitive::<Date32Type>().value(index);
            let serial = f64::from(days) + EPOCH_DAYS;
            page.write_number_with_format(row, place, serial, day)
        }
        ArrowType::Timestamp(..) => {
            let micros = column.as_primitive::<TimestampMicrosecondType>();
            let serial = micros.value(index) as f64 / (DAY_SECONDS * 1e6) + EPOCH_DAYS;
            page.write_number_with_format(row, place, serial, moment)
        }
        ArrowType::Duration(_) => {
            let micros = column.as_primitive::<DurationMicrosecondType>();
            page.write_number(row, place, micros.value(index) as f64 / 1e6)
        }
        ArrowType::Decimal128(..) => {
            let value = column.as_primitive::<Decimal128Type>().value(index);
            let scale = 10f64.powi(scalar::DECIMAL_SCALE as i32);
            page.write_number(row, place, value as f64 / scale)
        }
        _ => page.write_string(row, place, column.as_string::<i32>().value(index)),
    }
    .map(|_| ())
}

/// How many letters wide a column of a sheet is at least and at most.
const NARROWEST: usize = 7;
const WIDEST: usize = 60;

/// How many letters the widest of the first values of a column takes. Those after them seldom
/// need more, and to look at every one would take longer than to write them.
fn widest(column: &ArrayRef) -> Result<usize> {
    const LOOKED_AT: usize = 1000;
    let first = column.slice(0, column.len().min(LOOKED_AT));
    let texts = to_strings(&first)?;
    let widths = texts.as_string::<i32>().iter().flatten().map(|text| {
        // A cell shows the lines of its text one after another.
        text.lines().map(UnicodeWidthStr::width).max().unwrap_or(0)
    });
    Ok(widths.max().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_have_names() {
        let cells = [
            ("A1", (0, 0)),
            ("B7", (6, 1)),
            ("b7", (6, 1)),
            ("AA10", (9, 26)),
            ("ZZ1", (0, 701)),
            ("XFD1048576", (1_048_575, 16_383)),
        ];
        for (name, place) in cells {
            let (row, column) = place;
            assert_eq!(cell_at(name), Some((Some(row), column)), "{name}");
        }
        assert_eq!(cell_at("AA"), Some((None, 26)));
        for bad in ["", "7", "B0", "7B", "ABCD1", "ABCD", "B-1", "é1"] {
            assert_eq!(cell_at(bad), None, "{bad}");
        }
        for column in [0, 25, 26, 51, 52, 701, 702, 16_383] {
            assert_eq!(cell_at(&cell_name((4, column))), Some((Some(4), column)));
        }
    }

    #[test]
    fn a_range_has_two_corners() {
        assert_eq!(corners("B3:F200").unwrap(), ((2, 1), (199, 5)));
        assert_eq!(corners(" a1 : a1 ").unwrap(), ((0, 0), (0, 0)));
        assert_eq!(corners("B:F").unwrap(), ((0, 1), (u32::MAX, 5)));
        assert_eq!(corners("B3:F").unwrap(), ((2, 1), (u32::MAX, 5)));
        for bad in ["B3", "F200:B3", "B3:", ":B3", "F:B", "B3:F200:G1"] {
            assert!(corners(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cells_have_the_text_of_the_same_value_in_a_csv_file() {
        let shown = |cell: DataRef<'static>| text(&cell).unwrap_or_default();
        assert_eq!(shown(DataRef::Float(12.0)), "12");
        assert_eq!(shown(DataRef::Float(-3.0)), "-3");
        assert_eq!(shown(DataRef::Float(0.1)), "0.1");
        assert_eq!(shown(DataRef::Float(1e20)), "100000000000000000000");
        assert_eq!(shown(DataRef::Bool(true)), "true");
        assert_eq!(text(&DataRef::Empty), None);
    }

    #[test]
    fn a_cell_is_found_by_its_column() {
        let cells = [
            (1, DataRef::Int(1)),
            (4, DataRef::Int(2)),
            (4, DataRef::Int(3)),
        ];
        assert_eq!(cell_in(&cells, 0), &DataRef::Empty);
        assert_eq!(cell_in(&cells, 1), &DataRef::Int(1));
        assert_eq!(cell_in(&cells, 2), &DataRef::Empty);
        assert_eq!(cell_in(&cells, 4), &DataRef::Int(3));
        assert_eq!(cell_in(&cells, 9), &DataRef::Empty);
    }
}
