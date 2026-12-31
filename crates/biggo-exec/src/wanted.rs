//! The values that are wanted of the objects in a JSON file, which can stand inside other
//! objects and lists, and how they are found in one object after the other.

use std::fmt;

use biggo_plan::{JsonPath, Step};
use serde::de::{Deserialize, SeqAccess, Visitor};
use serde::de::{DeserializeSeed, Deserializer, Error as _, IgnoredAny, MapAccess};
use serde_json::value::RawValue;

/// Which values are wanted of an object. The number of a value is that of the cell it goes to.
#[derive(Debug)]
pub(crate) struct Wanted {
    /// The object itself, and then the objects and lists that have something wanted in them.
    levels: Vec<Level>,
    /// A field can have a name that is a path too, and then it is the field that is meant: its
    /// cell, and that of what the path leads to, whose place it takes.
    named: Vec<(usize, usize)>,
    /// The cells that have the same value as another one, which stands first.
    same: Vec<(usize, usize)>,
    /// The number of cells.
    pub(crate) cells: usize,
}

#[derive(Debug)]
struct Level {
    /// How to get there from the object itself.
    path: JsonPath,
    steps: Vec<(Step, Place)>,
    /// The cells of all that is wanted in it, however deep.
    cells: Vec<usize>,
}

impl Level {
    fn new(path: &[Step]) -> Self {
        Level {
            path: JsonPath {
                steps: path.to_vec(),
            },
            steps: Vec::new(),
            cells: Vec::new(),
        }
    }
}

/// Where a value goes that is wanted itself, or has something wanted in it.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    cell: Option<usize>,
    /// What is wanted of an object or a list.
    level: Option<usize>,
}

impl Wanted {
    /// Nothing yet, of objects with the number of `cells` for their values.
    pub(crate) fn new(cells: usize) -> Self {
        Wanted {
            levels: vec![Level::new(&[])],
            named: Vec::new(),
            same: Vec::new(),
            cells,
        }
    }

    /// Wants what `path`, which has at least one step, leads to in the cell `cell`.
    pub(crate) fn path(&mut self, path: &JsonPath, cell: usize) {
        let mut level = 0;
        for (index, step) in path.steps.iter().enumerate() {
            self.levels[level].cells.push(cell);
            let steps = &mut self.levels[level].steps;
            let at = steps.iter().position(|(known, _)| known == step);
            let at = at.unwrap_or_else(|| {
                steps.push((step.clone(), Place::default()));
                steps.len() - 1
            });
            let place = &mut steps[at].1;
            if index + 1 == path.steps.len() {
                match place.cell {
                    Some(first) => self.same.push((first, cell)),
                    None => place.cell = Some(cell),
                }
                return;
            }
            let next = self.levels.len();
            level = *self.levels[level].steps[at].1.level.get_or_insert(next);
            if level == next {
                self.levels.push(Level::new(&path.steps[..=index]));
            }
        }
    }

    /// Wants the field of that name in the cell `cell`, or what stands at the path that the name
    /// is, where there is no such field.
    pub(crate) fn column(&mut self, name: &str, cell: usize) {
        let field = JsonPath {
            steps: vec![Step::Field(name.into())],
        };
        match JsonPath::new(name) {
            Ok(path) if path != field && !path.steps.is_empty() => {
                self.path(&path, cell);
                self.path(&field, self.cells);
                self.named.push((self.cells, cell));
                self.cells += 1;
            }
            _ => self.path(&field, cell),
        }
    }
}

/// How many names of fields are kept for messages, since some programs use the names of fields
/// as values.
const NAMED: usize = 100;

/// What to do with the value of a field.
#[derive(Clone, Copy)]
enum Use {
    /// Nothing is wanted of it.
    Skip,
    /// It goes into this cell, and nothing in it is wanted.
    Keep(u32),
    /// Something in it is wanted, by this step of the level.
    Look(u32),
}

/// The fields of an object in its order, each with what to do with its value.
type Keys = Vec<(Box<str>, Use)>;

/// What there was in the objects that were read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Seen {
    /// Whether there was a value for each cell, if only null.
    cells: Vec<bool>,
    /// The names of the fields, as paths, for messages.
    pub(crate) names: Vec<String>,
}

/// Finds what is wanted in one object after the other.
pub(crate) struct Reader<'w> {
    wanted: &'w Wanted,
    /// The fields of the last object of each level. Objects tend to have the same fields in the
    /// same order, so this finds most of them at once.
    keys: Vec<Keys>,
    pub(crate) seen: Seen,
}

impl<'w> Reader<'w> {
    pub(crate) fn new(wanted: &'w Wanted) -> Self {
        let seen = Seen {
            cells: vec![false; wanted.cells],
            names: Vec::new(),
        };
        Reader::after(wanted, seen)
    }

    /// One that has read some objects already.
    pub(crate) fn after(wanted: &'w Wanted, seen: Seen) -> Self {
        Reader {
            wanted,
            keys: vec![Keys::new(); wanted.levels.len()],
            seen,
        }
    }

    /// Whether any object had what goes to the cell `cell`, if only null.
    pub(crate) fn saw(&self, cell: usize) -> bool {
        let seen = &self.seen.cells;
        let mut others = self.wanted.named.iter().chain(&self.wanted.same);
        seen[cell] || others.any(|(from, to)| *to == cell && seen[*from])
    }

    /// Reads the next object, and puts what is wanted of it into `cells`, which have nothing in
    /// them yet, as it is written there. Null is nothing.
    pub(crate) fn object<'r, 't>(
        &'r mut self,
        cells: &'r mut [Option<&'t str>],
    ) -> Object<'r, 'w, 't> {
        Object {
            reader: self,
            cells,
        }
    }

    /// Reads the object that is all of `text`.
    pub(crate) fn read<'t>(
        &mut self,
        text: &'t str,
        cells: &mut [Option<&'t str>],
    ) -> serde_json::Result<()> {
        let mut source = serde_json::Deserializer::from_str(text);
        self.object(cells).deserialize(&mut source)?;
        source.end()
    }

    fn put<'t>(&mut self, cell: usize, value: &'t str, cells: &mut [Option<&'t str>]) {
        self.seen.cells[cell] = true;
        cells[cell] = Some(value).filter(|value| *value != "null");
    }
}

/// Reads one object.
pub(crate) struct Object<'r, 'w, 't> {
    reader: &'r mut Reader<'w>,
    cells: &'r mut [Option<&'t str>],
}

impl<'t> DeserializeSeed<'t> for Object<'_, '_, 't> {
    type Value = ();

    fn deserialize<D: Deserializer<'t>>(self, source: D) -> Result<(), D::Error> {
        let Object { reader, cells } = self;
        let wanted = reader.wanted;
        source.deserialize_map(Inside {
            reader,
            level: 0,
            cells,
        })?;
        for &(named, cell) in &wanted.named {
            cells[cell] = cells[named].or(cells[cell]);
        }
        for &(first, cell) in &wanted.same {
            cells[cell] = cells[first];
        }
        Ok(())
    }
}

/// Reads what has something wanted in it, if it is an object or a list. In any other value there
/// is nothing.
struct Inside<'r, 'w, 't> {
    reader: &'r mut Reader<'w>,
    level: usize,
    cells: &'r mut [Option<&'t str>],
}

impl<'t> Visitor<'t> for Inside<'_, '_, 't> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'t>>(self, mut fields: A) -> Result<(), A::Error> {
        let Inside {
            reader,
            level,
            cells,
        } = self;
        let wanted = &reader.wanted.levels[level];
        let mut index = 0;
        while let Some(next) = fields.next_key_seed(Key {
            wanted,
            keys: &mut reader.keys[level],
            names: &mut reader.seen.names,
            index,
        })? {
            index += 1;
            match next {
                Use::Skip => {
                    fields.next_value::<IgnoredAny>()?;
                }
                Use::Keep(cell) => {
                    let value: &'t RawValue = fields.next_value()?;
                    reader.put(cell as usize, value.get(), cells);
                }
                Use::Look(step) => fields.next_value_seed(Value {
                    reader,
                    place: wanted.steps[step as usize].1,
                    cells,
                })?,
            }
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'t>>(self, mut items: A) -> Result<(), A::Error> {
        let Inside {
            reader,
            level,
            cells,
        } = self;
        let steps = &reader.wanted.levels[level].steps;
        for index in 0.. {
            let at = steps.iter().find(|(step, _)| *step == Step::Item(index));
            let more = match at {
                None => items.next_element::<IgnoredAny>()?.is_some(),
                Some(&(_, place)) => {
                    let value = Value {
                        reader,
                        place,
                        cells,
                    };
                    items.next_element_seed(value)?.is_some()
                }
            };
            if !more {
                break;
            }
        }
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
}

/// Reads a value that is wanted, or has something wanted in it.
struct Value<'r, 'w, 't> {
    reader: &'r mut Reader<'w>,
    place: Place,
    cells: &'r mut [Option<&'t str>],
}

impl<'t> DeserializeSeed<'t> for Value<'_, '_, 't> {
    type Value = ();

    fn deserialize<D: Deserializer<'t>>(self, source: D) -> Result<(), D::Error> {
        let Value {
            reader,
            place,
            cells,
        } = self;
        // Of two fields with one name the last counts, with all that is in it.
        if let Some(level) = place.level {
            for &cell in &reader.wanted.levels[level].cells {
                cells[cell] = None;
            }
        }
        match (place.cell, place.level) {
            (None, None) => IgnoredAny::deserialize(source).map(drop),
            (None, Some(level)) => source.deserialize_any(Inside {
                reader,
                level,
                cells,
            }),
            (Some(cell), level) => {
                let value = <&'t RawValue>::deserialize(source)?.get();
                reader.put(cell, value, cells);
                let Some(level) = level else {
                    return Ok(());
                };
                let inside = Inside {
                    reader,
                    level,
                    cells,
                };
                let mut source = serde_json::Deserializer::from_str(value);
                source.deserialize_any(inside).map_err(D::Error::custom)
            }
        }
    }
}

/// Reads the name of a field as what to do with its value.
struct Key<'r, 'w> {
    wanted: &'w Level,
    keys: &'r mut Keys,
    names: &'r mut Vec<String>,
    index: usize,
}

impl<'t> DeserializeSeed<'t> for Key<'_, '_> {
    type Value = Use;

    fn deserialize<D: Deserializer<'t>>(self, source: D) -> Result<Use, D::Error> {
        source.deserialize_str(self)
    }
}

impl Visitor<'_> for Key<'_, '_> {
    type Value = Use;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the name of a field")
    }

    fn visit_str<E>(self, key: &str) -> Result<Use, E> {
        match self.keys.get(self.index) {
            Some((known, next)) if **known == *key => Ok(*next),
            _ => Ok(self.look_up(key)),
        }
    }
}

impl Key<'_, '_> {
    #[cold]
    fn look_up(self, key: &str) -> Use {
        let mut steps = self.wanted.steps.iter();
        let at = steps.position(|(step, _)| matches!(step, Step::Field(name) if **name == *key));
        let next = match at.map(|at| (at, self.wanted.steps[at].1)) {
            None => Use::Skip,
            Some((
                _,
                Place {
                    cell: Some(cell),
                    level: None,
                },
            )) => Use::Keep(cell as u32),
            Some((at, _)) => Use::Look(at as u32),
        };
        self.keys.truncate(self.index);
        self.keys.push((key.into(), next));
        if self.names.len() < NAMED {
            // The name of a field of the object itself is no path, whatever is in it.
            let name = match self.wanted.path.steps.is_empty() {
                true => key.to_string(),
                false => self.wanted.path.then(Step::Field(key.into())).to_string(),
            };
            if !self.names.contains(&name) {
                self.names.push(name);
            }
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What stands in each object for the columns `names`.
    fn found(names: &[&str], objects: &[&str]) -> Vec<String> {
        let mut wanted = Wanted::new(names.len());
        for (cell, name) in names.iter().enumerate() {
            wanted.column(name, cell);
        }
        let mut reader = Reader::new(&wanted);
        let shown = objects.iter().map(|object| {
            let mut cells = vec![None; wanted.cells];
            match reader.read(object, &mut cells) {
                Ok(()) => {
                    let cells = cells[..names.len()].iter();
                    let cells: Vec<&str> = cells.map(|cell| cell.unwrap_or("-")).collect();
                    cells.join(" ")
                }
                Err(err) => err.to_string(),
            }
        });
        shown.collect()
    }

    #[test]
    fn values_are_found_by_their_paths() {
        let names = ["id", "a.b", "a.c.d", "list[1]", "list[0].x", "a"];
        let objects = [
            r#"{"id":1,"a":{"b":2,"c":{"d":3}},"list":[{"x":4},5,6]}"#,
            // The same fields in another order, with others between them.
            r#"{"list":[{"y":[1],"x":"]"}],"z":0,"a":{"c":{"e":1,"d":"}"},"b":null},"id":2}"#,
            // Nothing is in a number, a text, null or the other kind of brackets.
            r#"{"id":3,"a":7,"list":{"x":1}}"#,
            r#"{"id":4,"a":[1,2],"list":null}"#,
            r#"{"id":5,"a":"b","list":[]}"#,
            "{}",
        ];
        assert_eq!(
            found(&names, &objects),
            [
                r#"1 2 3 5 4 {"b":2,"c":{"d":3}}"#,
                r#"2 - "}" - "]" {"c":{"e":1,"d":"}"},"b":null}"#,
                "3 - - - - 7",
                "4 - - - - [1,2]",
                r#"5 - - - - "b""#,
                "- - - - - -",
            ]
        );
    }

    #[test]
    fn a_field_with_the_whole_name_comes_first() {
        let objects = [
            r#"{"a.b":1,"a":{"b":2}}"#,
            r#"{"a":{"b":2},"a.b":1}"#,
            r#"{"a":{"b":2}}"#,
            r#"{"a.b":null,"a":{"b":2}}"#,
        ];
        assert_eq!(found(&["a.b"], &objects), ["1", "1", "2", "2"]);
        // One value for two columns, and a name that is no path.
        assert_eq!(found(&["x", "$.x"], &[r#"{"x":5}"#]), ["5 5"]);
        assert_eq!(found(&["a..b", "Nr."], &[r#"{"a..b":1,"Nr.":2}"#]), ["1 2"]);
    }

    #[test]
    fn the_last_field_of_a_name_counts() {
        let objects = [
            r#"{"a":{"b":1,"c":2},"a":{"c":3}}"#,
            r#"{"a":{"b":1,"c":2},"a":4}"#,
            r#"{"a":{"b":1,"b":2}}"#,
        ];
        assert_eq!(found(&["a.b", "a.c"], &objects), ["- 3", "- -", "2 -"]);
    }

    #[test]
    fn what_is_seen_is_known() {
        let mut wanted = Wanted::new(3);
        for (cell, name) in ["a.b", "a.x", "c"].into_iter().enumerate() {
            wanted.column(name, cell);
        }
        let mut reader = Reader::new(&wanted);
        let mut cells = vec![None; wanted.cells];
        let object = r#"{"a":{"b":null,"first name":1},"e.f":{"g":1}}"#;
        reader.read(object, &mut cells).unwrap();
        assert_eq!([0, 1, 2].map(|cell| reader.saw(cell)), [true, false, false]);
        assert_eq!(reader.seen.names, ["a", "a.b", "a.first name", "e.f"]);
        assert!(reader.read("[1]", &mut cells).is_err());
        assert!(reader.read("{} {}", &mut cells).is_err());
    }
}
