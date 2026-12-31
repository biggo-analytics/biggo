//! Keys: the values of a few columns by which rows are grouped or joined, in a form that is
//! quick to hash and to compare, and a table that numbers the different ones.

use std::hash::BuildHasher;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Date32Array, StringArray, make_array};
use arrow::buffer::{Buffer, NullBuffer, OffsetBuffer, ScalarBuffer};
use arrow::datatypes::{DataType as ArrowType, Date32Type};
use arrow::row::{RowConverter, Rows, SortField};
use biggo_plan::DataType;
use hashbrown::{DefaultHashBuilder, HashTable};

use crate::convert::arrow_type;
use crate::{Error, Result};

/// The number that stands for no key at all.
pub const NONE: u32 = u32::MAX;

/// How an operation holds its keys.
pub enum Format {
    /// One column whose values take no more than eight bytes: as they are.
    Word(ArrowType),
    /// One column of texts: their bytes.
    Text,
    /// Anything else: the bytes that the row format of arrow makes of all the columns, which
    /// takes time for each row and room for each group.
    Row(RowConverter),
}

/// The keys of some rows.
pub struct Keys {
    form: Form,
    /// Which rows have a null among their values, if any has.
    nulls: Option<NullBuffer>,
    rows: usize,
}

enum Form {
    Words(ScalarBuffer<u64>),
    Texts(StringArray),
    Rows(Rows),
}

impl Format {
    pub fn new(types: impl IntoIterator<Item = DataType>) -> Result<Self> {
        let types: Vec<ArrowType> = types.into_iter().map(arrow_type).collect();
        Ok(match &types[..] {
            [
                word @ (ArrowType::Int64
                | ArrowType::Float64
                | ArrowType::Date32
                | ArrowType::Timestamp(..)
                | ArrowType::Duration(_)),
            ] => Format::Word(word.clone()),
            [ArrowType::Utf8] => Format::Text,
            _ => {
                let fields = types.into_iter().map(SortField::new);
                Format::Row(RowConverter::new(fields.collect())?)
            }
        })
    }

    /// The keys that `columns` hold, one for each row. Floats have to be in the one form that
    /// stands for all that are equal, in which `eval_array` gives them.
    pub fn keys(&self, columns: &[ArrayRef]) -> Result<Keys> {
        let first = &columns[0];
        let form = match self {
            Format::Word(ArrowType::Date32) => {
                let days = first.as_primitive::<Date32Type>().values();
                Form::Words(
                    days.iter()
                        .map(|day| u64::from(day.cast_unsigned()))
                        .collect(),
                )
            }
            Format::Word(_) => {
                let data = first.to_data();
                let words = data.buffers()[0].clone();
                Form::Words(ScalarBuffer::new(words, data.offset(), first.len()))
            }
            Format::Text => Form::Texts(first.as_string::<i32>().clone()),
            Format::Row(converter) => Form::Rows(converter.convert_columns(columns)?),
        };
        let nulls = columns.iter().fold(None, |nulls, column| {
            NullBuffer::union(nulls.as_ref(), column.nulls())
        });
        Ok(Keys {
            form,
            nulls: nulls.filter(|nulls| nulls.null_count() > 0),
            rows: first.len(),
        })
    }
}

impl Keys {
    /// A word for each row of a fixed-width join key, and which of them are valid.
    pub fn words(&self) -> (&ScalarBuffer<u64>, Option<&NullBuffer>) {
        let Form::Words(words) = &self.form else {
            unreachable!("only joins on one word use a partitioned table");
        };
        (words, self.nulls.as_ref())
    }

    fn is_null(&self, row: usize) -> bool {
        self.nulls.as_ref().is_some_and(|nulls| nulls.is_null(row))
    }
}

/// The different keys that were seen, numbered in the order in which they first appeared.
#[derive(Default)]
pub struct Groups {
    numbers: HashTable<u32>,
    hasher: DefaultHashBuilder,
    known: Known,
    /// The number of the key that is null, where the form of a key does not say that it is.
    null: Option<u32>,
}

/// The keys by their numbers. That of null holds nothing.
enum Known {
    Words(Vec<u64>),
    /// The bytes of the keys, end to end, and where each ends.
    Bytes(Vec<u8>, Vec<usize>),
}

impl Default for Known {
    fn default() -> Self {
        Known::Words(Vec::new())
    }
}

fn bytes_of<'k>(bytes: &'k [u8], ends: &[usize], number: u32) -> &'k [u8] {
    let number = number as usize;
    let start = if number == 0 { 0 } else { ends[number - 1] };
    &bytes[start..ends[number]]
}

impl Groups {
    pub fn new(format: &Format) -> Self {
        let known = match format {
            Format::Word(_) => Known::Words(Vec::new()),
            Format::Text | Format::Row(_) => Known::Bytes(Vec::new(), Vec::new()),
        };
        Groups {
            known,
            ..Groups::default()
        }
    }

    pub fn len(&self) -> usize {
        match &self.known {
            Known::Words(words) => words.len(),
            Known::Bytes(_, ends) => ends.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of each key. Those that are new get one, and null is a key like any other.
    pub fn number(&mut self, keys: &Keys) -> Vec<u32> {
        let nulls = match keys.form {
            // The bytes say where there is a null, and in which column.
            Form::Rows(_) => false,
            _ => keys.nulls.is_some(),
        };
        self.number_rows(keys, |groups, row| {
            (nulls && keys.is_null(row)).then(|| groups.number_null())
        })
    }

    /// The number of each key, and `NONE` for one with a null: in a join it equals no other.
    pub fn number_whole(&mut self, keys: &Keys) -> Vec<u32> {
        let nulls = keys.nulls.is_some();
        self.number_rows(keys, |_, row| (nulls && keys.is_null(row)).then_some(NONE))
    }

    /// Makes room for so many more keys.
    pub fn reserve(&mut self, more: usize) {
        let (hasher, known) = (&self.hasher, &self.known);
        let hash = |number: &u32| known.hash(hasher, *number);
        self.numbers.reserve(more, hash);
    }

    fn number_rows(
        &mut self,
        keys: &Keys,
        null: impl Fn(&mut Self, usize) -> Option<u32>,
    ) -> Vec<u32> {
        let rows = 0..keys.rows;
        // The numbers would start again from 0, and different keys share them.
        let most = self.len() + keys.rows;
        assert!(most < NONE as usize, "{most} keys are too many");
        let mut numbers = Vec::with_capacity(keys.rows);
        // Rows with the same key often follow one another.
        let mut last = None;
        match &keys.form {
            Form::Words(words) => {
                for row in rows {
                    let word = words[row];
                    numbers.push(match (null(self, row), last) {
                        (Some(number), _) => number,
                        (None, Some((same, number))) if same == word => number,
                        _ => {
                            let number = self.number_word(word);
                            last = Some((word, number));
                            number
                        }
                    });
                }
            }
            Form::Texts(texts) => {
                for row in rows {
                    numbers.push(match null(self, row) {
                        Some(number) => number,
                        None => self.number_bytes(texts.value(row).as_bytes()),
                    });
                }
            }
            Form::Rows(all) => {
                for row in rows {
                    numbers.push(match null(self, row) {
                        Some(number) => number,
                        None => self.number_bytes(all.row(row).as_ref()),
                    });
                }
            }
        }
        numbers
    }

    fn number_null(&mut self) -> u32 {
        if let Some(number) = self.null {
            return number;
        }
        let number = self.len() as u32;
        match &mut self.known {
            Known::Words(words) => words.push(0),
            Known::Bytes(bytes, ends) => ends.push(bytes.len()),
        }
        self.null = Some(number);
        number
    }

    fn number_word(&mut self, word: u64) -> u32 {
        let Known::Words(words) = &mut self.known else {
            unreachable!("the format decides what the keys are");
        };
        let hasher = &self.hasher;
        let hash = hasher.hash_one(word);
        let same = |number: &u32| words[*number as usize] == word;
        if let Some(number) = self.numbers.find(hash, same) {
            return *number;
        }
        let number = words.len() as u32;
        words.push(word);
        let rehash = |number: &u32| hasher.hash_one(words[*number as usize]);
        self.numbers.insert_unique(hash, number, rehash);
        number
    }

    fn number_bytes(&mut self, key: &[u8]) -> u32 {
        let Known::Bytes(bytes, ends) = &mut self.known else {
            unreachable!("the format decides what the keys are");
        };
        let hasher = &self.hasher;
        let hash = hasher.hash_one(key);
        let same = |number: &u32| bytes_of(bytes, ends, *number) == key;
        if let Some(number) = self.numbers.find(hash, same) {
            return *number;
        }
        let number = ends.len() as u32;
        bytes.extend_from_slice(key);
        ends.push(bytes.len());
        let rehash = |number: &u32| hasher.hash_one(bytes_of(bytes, ends, *number));
        self.numbers.insert_unique(hash, number, rehash);
        number
    }

    /// The number of each key as it stands, and `NONE` for one that is not known or has a null.
    pub fn find(&self, keys: &Keys) -> Vec<u32> {
        match (&self.known, &keys.form) {
            (Known::Words(known), Form::Words(words)) => self.find_rows(keys, |row| {
                let word = words[row];
                let same = |number: &u32| known[*number as usize] == word;
                self.numbers.find(self.hasher.hash_one(word), same)
            }),
            (Known::Bytes(..), Form::Texts(texts)) => {
                self.find_rows(keys, |row| self.find_bytes(texts.value(row).as_bytes()))
            }
            (Known::Bytes(..), Form::Rows(rows)) => {
                self.find_rows(keys, |row| self.find_bytes(rows.row(row).as_ref()))
            }
            _ => unreachable!("the format decides what the keys are"),
        }
    }

    fn find_rows<'s>(&'s self, keys: &Keys, find: impl Fn(usize) -> Option<&'s u32>) -> Vec<u32> {
        let nulls = keys.nulls.is_some();
        let known = |row| match nulls && keys.is_null(row) {
            true => NONE,
            false => find(row).copied().unwrap_or(NONE),
        };
        (0..keys.rows).map(known).collect()
    }

    fn find_bytes(&self, key: &[u8]) -> Option<&u32> {
        let Known::Bytes(bytes, ends) = &self.known else {
            unreachable!("the format decides what the keys are");
        };
        let same = |number: &u32| bytes_of(bytes, ends, *number) == key;
        self.numbers.find(self.hasher.hash_one(key), same)
    }

    /// The number here of the key that has the number `number` in `other`. A new key gets one.
    pub fn number_of(&mut self, other: &Groups, number: u32) -> u32 {
        if other.null == Some(number) {
            return self.number_null();
        }
        match &other.known {
            Known::Words(words) => self.number_word(words[number as usize]),
            Known::Bytes(bytes, ends) => self.number_bytes(bytes_of(bytes, ends, number)),
        }
    }

    /// A hash of the key with the number `number`, the same wherever `hasher` is.
    pub fn hash(&self, hasher: &DefaultHashBuilder, number: u32) -> u64 {
        match self.null == Some(number) {
            true => 0,
            false => self.known.hash(hasher, number),
        }
    }

    /// The columns that the keys were made of, a row for each key in the order of the numbers.
    pub fn into_columns(self, format: &Format) -> Result<Vec<ArrayRef>> {
        let count = self.len();
        let nulls = self.null.map(|null| {
            let valid = (0..count as u32).map(|number| number != null);
            NullBuffer::from(valid.collect::<Vec<_>>())
        });
        Ok(match (format, self.known) {
            (Format::Word(ArrowType::Date32), Known::Words(words)) => {
                let days = words.into_iter().map(|word| (word as u32).cast_signed());
                vec![Arc::new(Date32Array::new(days.collect(), nulls))]
            }
            (Format::Word(dtype), Known::Words(words)) => {
                let data = arrow::array::ArrayData::builder(dtype.clone())
                    .len(count)
                    .add_buffer(Buffer::from_vec(words))
                    .nulls(nulls);
                vec![make_array(data.build()?)]
            }
            (Format::Text, Known::Bytes(bytes, ends)) => {
                if i32::try_from(bytes.len()).is_err() {
                    return Err(Error::new("the texts of the groups take more than 2 GB"));
                }
                let offsets = std::iter::once(0).chain(ends.into_iter().map(|end| end as i32));
                let offsets = OffsetBuffer::new(offsets.collect());
                vec![Arc::new(StringArray::try_new(
                    offsets,
                    bytes.into(),
                    nulls,
                )?)]
            }
            (Format::Row(converter), Known::Bytes(bytes, ends)) => {
                let parser = converter.parser();
                let keys = 0..count as u32;
                converter
                    .convert_rows(keys.map(|key| parser.parse(bytes_of(&bytes, &ends, key))))?
            }
            _ => unreachable!("the format decides what the keys are"),
        })
    }
}

impl Known {
    fn hash(&self, hasher: &DefaultHashBuilder, number: u32) -> u64 {
        match self {
            Known::Words(words) => hasher.hash_one(words[number as usize]),
            Known::Bytes(bytes, ends) => hasher.hash_one(bytes_of(bytes, ends, number)),
        }
    }
}

#[cfg(test)]
mod tests {
    use arrow::array::{Float64Array, Int64Array};

    use super::*;

    /// The keys that `columns` hold, numbered in pieces and joined up again, are the rows that
    /// differ, in the order in which they come.
    fn check(types: &[DataType], columns: &[ArrayRef]) {
        let format = Format::new(types.iter().copied()).unwrap();
        let keys = format.keys(columns).unwrap();
        let mut groups = Groups::new(&format);
        let numbers = groups.number(&keys);
        // Each row has the values that stand under its number.
        let mut whole = Groups::new(&format);
        let again: Vec<u32> = (0..groups.len() as u32)
            .map(|number| whole.number_of(&groups, number))
            .collect();
        assert!(again.iter().copied().eq(0..groups.len() as u32));
        assert_eq!(whole.find(&keys).len(), numbers.len());
        for (row, (number, found)) in numbers.iter().zip(whole.find(&keys)).enumerate() {
            assert_eq!(found, if keys.is_null(row) { NONE } else { *number });
        }
        let distinct = groups.into_columns(&format).unwrap();
        let places = arrow::array::UInt32Array::from(numbers.clone());
        for (column, distinct) in columns.iter().zip(&distinct) {
            let back = arrow::compute::take(distinct, &places, None).unwrap();
            assert_eq!(&back, column);
        }
        let mut highest = 0;
        for number in numbers {
            assert!(number <= highest, "{number} comes before {highest}");
            highest = highest.max(number + 1);
        }
    }

    #[test]
    fn keys_of_every_form_are_numbered_and_given_back() {
        let ints: ArrayRef = Arc::new(Int64Array::from(vec![
            Some(5),
            None,
            Some(0),
            Some(5),
            Some(-1),
            None,
            Some(0),
        ]));
        let floats = [1.5, 0.0, f64::NAN, 1.5, -2.0, 0.0, f64::NAN];
        let floats: ArrayRef = Arc::new(Float64Array::from(floats.to_vec()));
        let texts = vec![
            Some("b"),
            Some(""),
            None,
            Some("b"),
            Some("ข้าว"),
            None,
            Some(""),
        ];
        let texts: ArrayRef = Arc::new(StringArray::from(texts));
        let days = vec![
            Some(-1),
            Some(0),
            None,
            Some(-1),
            Some(20_000),
            None,
            Some(0),
        ];
        let days: ArrayRef = Arc::new(Date32Array::from(days));
        check(&[DataType::Int], std::slice::from_ref(&ints));
        check(&[DataType::Float], std::slice::from_ref(&floats));
        check(&[DataType::Str], std::slice::from_ref(&texts));
        check(&[DataType::Date], std::slice::from_ref(&days));
        check(
            &[DataType::Int, DataType::Str, DataType::Date],
            &[ints.clone(), texts.clone(), days],
        );
        // A slice starts within the memory of the whole.
        check(&[DataType::Int], &[ints.slice(2, 4)]);
        check(&[DataType::Str], &[texts.slice(1, 5)]);
        check(&[DataType::Int], &[ints.slice(3, 0)]);
    }

    #[test]
    fn a_key_with_a_null_joins_nothing() {
        let ints: ArrayRef = Arc::new(Int64Array::from(vec![Some(7), None, Some(7), Some(8)]));
        let texts: ArrayRef = Arc::new(StringArray::from(vec![Some("a"), Some("a"), None, None]));
        let format = Format::new([DataType::Int]).unwrap();
        let keys = format.keys(std::slice::from_ref(&ints)).unwrap();
        let numbers = Groups::new(&format).number_whole(&keys);
        assert_eq!(numbers, [0, NONE, 0, 1]);
        let format = Format::new([DataType::Int, DataType::Str]).unwrap();
        let keys = format.keys(&[ints, texts]).unwrap();
        let numbers = Groups::new(&format).number_whole(&keys);
        assert_eq!(numbers, [0, NONE, NONE, NONE]);
    }
}
