//! Works out the columns of a JSON file, whose objects can have others inside them.

use std::collections::HashMap;
use std::ops::Range;

use biggo_plan::{DataType, JsonPath, Name, Step};
use serde_json::{Map, Value};

use super::{Known, Look, SAMPLE_BYTES, SAMPLE_ROWS, kind_of_text};
use crate::columns::Column;
use crate::csv::line_of;
use crate::cuts::{OuterCommas, closing, opening};
use crate::fields::shortened;
use crate::json::{after_mark, array_items, is_alone, starts_array};
use crate::outline::{DEEP, Outline};
use crate::{Error, Result};

type Object = Map<String, Value>;

/// The names of more different fields than this in one place are no names of columns, but values,
/// as days are in `{"2026-01-01": 5, "2026-01-02": 7}`.
const MOST_FIELDS: usize = 100;

/// The first objects of a text, and whether they are all of it.
struct Sample {
    objects: Vec<Object>,
    whole: bool,
}

/// What to say of something that is no object where one should be.
fn no_object(shown: &str, place: String, item: &[u8]) -> Error {
    let start = String::from_utf8_lossy(&item[..item.len().min(400)]);
    let start = start.trim_start().lines().next().unwrap_or("").to_string();
    Error::new(format!(
        "{shown}, {place}: every row must be one JSON object, but this one is {}",
        shortened(start.trim_end())
    ))
}

/// Objects one after the other, as a rule with a line for each.
fn sample_lines(text: &[u8], shown: &str) -> Result<Sample> {
    let text = &text[after_mark(text)..];
    let mut objects = Vec::new();
    let mut reader = serde_json::Deserializer::from_slice(text).into_iter::<Object>();
    loop {
        let start = reader.byte_offset();
        let whole = match reader.next() {
            None => true,
            Some(_) if objects.len() == SAMPLE_ROWS => false,
            Some(Ok(object)) => {
                objects.push(object);
                continue;
            }
            Some(Err(_)) => {
                let blank = text[start..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_whitespace());
                let start = start + blank.count();
                let place = format!("line {}", line_of(text, start));
                return Err(no_object(shown, place, &text[start..]));
            }
        };
        return Ok(Sample { objects, whole });
    }
}

/// The items of a list, which are at `items` in the text.
fn sample_items(text: &[u8], items: Range<usize>, shown: &str) -> Result<Sample> {
    let mut objects = Vec::new();
    let looked = &text[items.start..items.end.min(items.start + SAMPLE_BYTES)];
    // What follows the last comma is a whole item only if the list was looked through to its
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
            let whole = false;
            return Ok(Sample { objects, whole });
        }
        let object = serde_json::from_slice(item);
        let place = || format!("item {}", objects.len() + 1);
        objects.push(object.map_err(|_| no_object(shown, place(), item))?);
    }
    Ok(Sample { objects, whole })
}

/// The objects in the lists at `path` inside others, and whether there is such a list.
fn sample_lists(outer: Sample, path: &JsonPath, shown: &str) -> Result<(Sample, bool)> {
    let (mut objects, mut whole, mut found) = (Vec::new(), outer.whole, false);
    for (index, mut object) in outer.objects.into_iter().enumerate() {
        let mut steps = path.steps.iter();
        let Some(Step::Field(first)) = steps.next() else {
            continue;
        };
        let mut at = object.get_mut(&**first);
        for step in steps {
            at = at.and_then(|value| match step {
                Step::Field(name) => value.get_mut(&**name),
                Step::Item(index) => value.get_mut(index),
            });
        }
        let items = match at.map(Value::take) {
            Some(Value::Array(items)) => items,
            None | Some(Value::Null) => continue,
            Some(other) => {
                return Err(Error::new(format!(
                    "{shown}, object {}: `{path}` must be a list of objects, but is {}",
                    index + 1,
                    shortened(&other.to_string())
                )));
            }
        };
        found = true;
        for (number, item) in items.into_iter().enumerate() {
            if objects.len() == SAMPLE_ROWS {
                whole = false;
                break;
            }
            let Value::Object(item) = item else {
                let place = format!("object {}, item {} of `{path}`", index + 1, number + 1);
                return Err(no_object(shown, place, item.to_string().as_bytes()));
            };
            objects.push(item);
        }
    }
    Ok((Sample { objects, whole }, found))
}

/// What there is in the rows for one field, which can be in an object that they have.
struct Field {
    column: Column,
    /// The rows that have a value for it other than null.
    rows: usize,
    /// Whether any of the values is an object, a list, or something else.
    objects: bool,
    lists: bool,
    others: bool,
    inside: Fields,
}

/// The fields of an object, in the order in which they come first.
#[derive(Default)]
struct Fields {
    fields: Vec<Field>,
    places: HashMap<String, usize>,
}

impl Fields {
    /// Takes note of an object at `path` in row `row`.
    fn see(&mut self, object: &Object, path: &JsonPath, row: usize) {
        for (name, value) in object {
            let field = || Step::Field(name.as_str().into());
            let at = self.places.get(name).copied().unwrap_or_else(|| {
                let shown = match path.steps.is_empty() {
                    // The name of a field of the row itself is no path, whatever is in it.
                    true => name.clone(),
                    false => path.then(field()).to_string(),
                };
                self.fields.push(Field {
                    column: Column::new(shown, false),
                    rows: 0,
                    objects: false,
                    lists: false,
                    others: false,
                    inside: Fields::default(),
                });
                self.places.insert(name.clone(), self.fields.len() - 1);
                self.fields.len() - 1
            });
            let known = &mut self.fields[at];
            known.rows += usize::from(!value.is_null());
            known.others |= !matches!(value, Value::Null | Value::Object(_) | Value::Array(_));
            let column = &mut known.column;
            match value {
                Value::Null => {}
                Value::Bool(_) => column.see_kind(DataType::Bool),
                Value::Number(number) if number.is_i64() => column.see_kind(DataType::Int),
                Value::Number(_) => column.see_kind(DataType::Float),
                Value::String(text) => {
                    column.see(text, kind_of_text(text), || format!("object {row}"));
                }
                Value::Array(_) => known.lists = true,
                Value::Object(object) => {
                    known.objects = true;
                    if path.steps.len() + 1 < DEEP && known.inside.fields.len() <= MOST_FIELDS {
                        known.inside.see(object, &path.then(field()), row);
                    }
                }
            }
        }
    }

    /// The columns for these fields in `rows` rows. The fields of an object are columns of their
    /// own, unless it is something else elsewhere.
    fn columns(self, rows: usize, columns: &mut Vec<Column>, notes: &mut Vec<String>) {
        for field in self.fields {
            let many = field.inside.fields.len() > MOST_FIELDS;
            let mixed = field.others || field.lists;
            if field.objects && !mixed && !many && !field.inside.fields.is_empty() {
                field.inside.columns(rows, columns, notes);
                continue;
            }
            let mut column = field.column;
            if field.objects || field.lists {
                let name = &column.name;
                let shown = Name(name);
                notes.push(match (field.objects, field.others) {
                    (false, false) => format!(
                        "`{name}` holds lists, read as their JSON text: explode({shown}, json = \
                         true) makes a row of each item"
                    ),
                    (true, false) if many && !field.lists => format!(
                        "`{name}` holds objects with more than {MOST_FIELDS} different fields, \
                         read as their JSON text: json_get({shown}, \"...\") takes one out"
                    ),
                    (_, false) => format!("`{name}` holds objects, read as their JSON text"),
                    (_, true) => format!(
                        "`{name}` holds objects or lists among other values, read as their JSON \
                         text"
                    ),
                });
                column = Column::new(column.name, false);
                column.see_kind(DataType::Str);
            }
            column.missing = field.rows < rows;
            columns.push(column);
        }
    }
}

/// The columns of a file, and the way to the list that its rows are in, if they are in one: the
/// one that is named, or the longest in a file that is one object.
pub(super) fn look_at(text: &[u8], shown: &str, known: &Known) -> Result<Look> {
    let named = known.table.as_deref().map(JsonPath::to_rows);
    let mut path = named.transpose().map_err(Error::new)?;
    let mut notes = Vec::new();
    let alone = !starts_array(text) && is_alone(text);
    let start = after_mark(text);
    let outline = match alone {
        true => match std::str::from_utf8(&text[start..]) {
            Ok(text) => Outline::of(text),
            Err(_) => return Err(Error::new(format!("{shown} is not UTF-8 text"))),
        },
        false => Outline::default(),
    };
    if path.is_none() {
        let longest = outline.lists.iter().max_by_key(|list| list.items.len());
        path = longest.map(|list| list.path.clone());
    }
    let missing = |path: &JsonPath, lists: &[String]| {
        let lists = match lists {
            [] => "no list of objects is in the first one".to_string(),
            lists => format!("the first one has `{}`", lists.join("`, `")),
        };
        Error::new(format!("no object of {shown} has a list `{path}`; {lists}"))
    };
    let lists = |outline: &Outline| -> Vec<String> {
        let paths = outline.lists.iter().map(|list| list.path.to_string());
        paths.collect()
    };
    let sample = match (&path, alone) {
        // A file that is one object is not taken apart for the rest of what is in it.
        (Some(path), true) => {
            let open = opening(&text[start..], path).map(|open| start + open + 1);
            let items = open.and_then(|open| Some(open..closing(text, open, 0)?));
            let items = items.ok_or_else(|| missing(path, &lists(&outline)))?;
            let around = outline.fields.iter().filter(|field| {
                let steps = &field.steps;
                !path.steps.starts_with(steps) && !steps.starts_with(&path.steps)
            });
            let around: Vec<String> = around.map(|field| format!("`$.{field}`")).collect();
            notes.push(format!(
                "The rows are the objects in the list `{path}`{}",
                match &around[..] {
                    [] => String::new(),
                    [one] => format!("; a column can have what is around it too: {one}"),
                    some => format!(
                        "; columns can have what is around it too: {}{}",
                        some[..some.len().min(5)].join(", "),
                        if some.len() > 5 { " and others" } else { "" }
                    ),
                }
            ));
            sample_items(text, items, shown)?
        }
        (path, _) => {
            let sample = match array_items(text, shown)? {
                Some(items) => sample_items(text, items, shown)?,
                None => sample_lines(text, shown)?,
            };
            match path {
                None => sample,
                Some(path) => {
                    let first = sample.objects.first().map(|first| {
                        let first = Value::Object(first.clone()).to_string();
                        lists(&Outline::of(&first))
                    });
                    let (sample, found) = sample_lists(sample, path, shown)?;
                    if !found {
                        return Err(missing(path, &first.unwrap_or_default()));
                    }
                    sample
                }
            }
        }
    };
    let mut fields = Fields::default();
    let outermost = JsonPath { steps: Vec::new() };
    for (row, object) in sample.objects.iter().enumerate() {
        fields.see(object, &outermost, row + 1);
    }
    let mut columns = Vec::new();
    fields.columns(sample.objects.len(), &mut columns, &mut notes);
    Ok(Look {
        columns,
        delimiter: b',',
        encoding: None,
        sheets: Vec::new(),
        rows: path.map(|path| path.to_string()),
        whole: sample.whole,
        notes,
    })
}
