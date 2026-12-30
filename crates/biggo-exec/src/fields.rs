//! Turns columns of text into columns of values: what the readers of CSV files, workbooks and
//! database servers have in common. A text is read as `biggo_plan::read` says.

use std::cell::RefCell;
use std::ops::Range;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, BooleanArray, BooleanBufferBuilder, Date32Array, Decimal128Array,
    DurationMicrosecondArray, Float64Array, Int64Array, NullBufferBuilder, StringArray,
    TimestampMicrosecondArray,
};
use arrow::buffer::{Buffer, NullBuffer, OffsetBuffer, ScalarBuffer};
use biggo_plan::read::{self, Read, Unread};
use biggo_plan::{DataType, Field, Quoted, Scalar, Spelling, Zone};

use crate::convert::decimals;
use crate::{Error, Result};

/// Rows of texts.
pub(crate) trait Texts {
    /// The text in a row and a column, or `None` if the source says that there is no value.
    fn text(&self, row: usize, column: usize) -> Option<&str>;
}

impl Texts for StringArray {
    fn text(&self, row: usize, _: usize) -> Option<&str> {
        self.is_valid(row).then(|| self.value(row))
    }
}

/// Which texts stand for a missing value.
#[derive(Clone, Copy)]
pub(crate) enum Nulls<'n> {
    /// The empty text, and these. This is for files, which people and many programs write.
    Empty(&'n [Arc<str>]),
    /// This one text. This is for a server that was told how to write a null.
    Only(&'n str),
    /// None: the source says which values are missing.
    None,
}

impl Nulls<'_> {
    fn has(self, text: &str) -> bool {
        match self {
            Nulls::Empty(others) => text.is_empty() || others.iter().any(|other| **other == *text),
            Nulls::Only(null) => text == null,
            Nulls::None => false,
        }
    }

    /// Whether only the empty text is null, which is never a number, a date or a truth value:
    /// it is then enough to look at the texts that cannot be read.
    fn only_empty(self) -> bool {
        matches!(self, Nulls::Empty([]) | Nulls::None)
    }
}

/// What is wrong with a value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Fault {
    /// There is none, in a column that cannot hold nulls. The text is what stands there.
    Missing(String),
    /// The text is not a value of the type of the column.
    Unread(String, Unread),
}

impl Fault {
    /// The message for a fault in `field`, without the place it was found in. `kind` is what
    /// the source calls such a thing: a column, or a field.
    pub(crate) fn message(&self, field: &Field, kind: &str) -> String {
        let (name, ty) = (&field.name, field.ty.dtype);
        match self {
            Fault::Missing(text) => {
                let found = match text.trim().is_empty() {
                    true => "has no value".to_string(),
                    false => format!("holds {}, which means no value", Quoted(&shortened(text))),
                };
                let ty = ty.name();
                format!("{kind} `{name}` {found}, but is declared `{ty}`; declare it `{ty}?`")
            }
            Fault::Unread(text, why) => {
                // What stands in quotes in the source is shown as it is.
                let text = match text.starts_with('"') {
                    true => shortened(text),
                    false => format!("'{}'", shortened(text)),
                };
                format!(
                    "cannot read {text} as {} for {kind} `{name}`{}",
                    ty.with_article(),
                    why.advice(ty)
                )
            }
        }
    }
}

/// The start of a text, when all of it would drown a message.
pub(crate) fn shortened(text: &str) -> String {
    const SHOWN: usize = 60;
    match text.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// The first row of a column with something wrong in it, and what that is.
pub(crate) type Bad = (usize, Fault);

/// The values of a column that cannot be read, where that does not stop the query: they are
/// null.
#[derive(Default)]
pub(crate) struct Lost {
    pub(crate) count: usize,
    pub(crate) first: Option<Bad>,
}

/// How the texts of a source are read as values, for each type.
pub(crate) trait Notation {
    fn int(&self, text: &str) -> Read<i64>;
    fn float(&self, text: &str) -> Read<f64>;
    fn decimal(&self, text: &str) -> Read<i128>;
    fn boolean(&self, text: &str) -> Read<bool>;
    fn date(&self, text: &str) -> Read<i32>;
    fn datetime(&self, text: &str) -> Read<i64>;
    fn duration(&self, text: &str) -> Read<i64>;
    /// Adds the bytes of the string to those of the strings before it.
    fn string(&self, text: &str, bytes: &mut Vec<u8>) -> Read<()>;
    /// Whether the text says nothing. That is a value of `string` only.
    fn is_blank(&self, text: &str) -> bool {
        text.trim().is_empty()
    }
}

/// Values are written as they are, without marks around them: `biggo_plan::read` says how.
pub(crate) struct Plainly {
    pub(crate) zone: Option<Zone>,
}

/// They are too, but their numbers or dates have the forms that the program named.
pub(crate) struct Spelled<'s>(pub(crate) &'s Spelling);

impl Notation for Spelled<'_> {
    fn int(&self, text: &str) -> Read<i64> {
        self.0.int(text)
    }
    fn float(&self, text: &str) -> Read<f64> {
        self.0.float(text)
    }
    fn decimal(&self, text: &str) -> Read<i128> {
        self.0.decimal(text)
    }
    fn boolean(&self, text: &str) -> Read<bool> {
        read::boolean(text)
    }
    fn date(&self, text: &str) -> Read<i32> {
        self.0.date(text)
    }
    fn datetime(&self, text: &str) -> Read<i64> {
        self.0.datetime(text)
    }
    fn duration(&self, text: &str) -> Read<i64> {
        self.0.duration(text)
    }
    fn string(&self, text: &str, bytes: &mut Vec<u8>) -> Read<()> {
        bytes.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

impl Notation for Plainly {
    fn int(&self, text: &str) -> Read<i64> {
        read::int(text)
    }
    fn float(&self, text: &str) -> Read<f64> {
        read::float(text)
    }
    fn decimal(&self, text: &str) -> Read<i128> {
        read::decimal(text)
    }
    fn boolean(&self, text: &str) -> Read<bool> {
        read::boolean(text)
    }
    fn date(&self, text: &str) -> Read<i32> {
        read::date(text, self.zone)
    }
    fn datetime(&self, text: &str) -> Read<i64> {
        read::datetime(text, self.zone)
    }
    fn duration(&self, text: &str) -> Read<i64> {
        read::duration(text)
    }
    fn string(&self, text: &str, bytes: &mut Vec<u8>) -> Read<()> {
        bytes.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

/// Reads the texts of a column in the rows `rows` as values of the type of `field`. If there is
/// a `lost`, a value that cannot be read is null where the column can hold one, and is noted
/// there.
pub(crate) fn column<T: Texts, N: Notation>(
    texts: &T,
    rows: Range<usize>,
    place: usize,
    field: &Field,
    nulls: Nulls,
    notation: &N,
    lost: Option<&mut Lost>,
) -> std::result::Result<ArrayRef, Bad> {
    let required = !field.ty.nullable;
    let from = Column {
        texts,
        rows,
        place,
        nulls,
        required,
        lost: RefCell::new(lost.filter(|_| !required)),
    };
    Ok(match field.ty.dtype {
        DataType::Int => {
            let (values, valid) = from.values(notation, |text| notation.int(text))?;
            Arc::new(Int64Array::new(ScalarBuffer::from(values), valid))
        }
        DataType::Float => {
            let (values, valid) = from.values(notation, |text| notation.float(text))?;
            Arc::new(Float64Array::new(ScalarBuffer::from(values), valid))
        }
        DataType::Decimal => {
            let (values, valid) = from.values(notation, |text| notation.decimal(text))?;
            let values = Decimal128Array::new(ScalarBuffer::from(values), valid);
            decimals(values).expect("a decimal that was read is in range")
        }
        DataType::Date => {
            let (values, valid) = from.values(notation, |text| notation.date(text))?;
            Arc::new(Date32Array::new(ScalarBuffer::from(values), valid))
        }
        DataType::DateTime => {
            let (values, valid) = from.values(notation, |text| notation.datetime(text))?;
            let values = ScalarBuffer::from(values);
            Arc::new(TimestampMicrosecondArray::new(values, valid))
        }
        DataType::Duration => {
            let (values, valid) = from.values(notation, |text| notation.duration(text))?;
            Arc::new(DurationMicrosecondArray::new(
                ScalarBuffer::from(values),
                valid,
            ))
        }
        DataType::Bool => {
            let (values, valid) = from.values(notation, |text| notation.boolean(text))?;
            let mut bits = BooleanBufferBuilder::new(values.len());
            values.iter().for_each(|&value| bits.append(value));
            Arc::new(BooleanArray::new(bits.finish(), valid))
        }
        DataType::Str => from.strings(notation)?,
    })
}

struct Column<'t, T> {
    texts: &'t T,
    rows: Range<usize>,
    place: usize,
    nulls: Nulls<'t>,
    required: bool,
    lost: RefCell<Option<&'t mut Lost>>,
}

impl<T: Texts> Column<'_, T> {
    /// Notes a value that cannot be read. It is an error, unless it is to be null.
    fn unread(
        &self,
        row: usize,
        text: &str,
        why: Unread,
        valid: &mut NullBufferBuilder,
    ) -> std::result::Result<(), Bad> {
        let bad = || (row, Fault::Unread(text.to_string(), why));
        let mut lost = self.lost.borrow_mut();
        let Some(lost) = lost.as_deref_mut() else {
            return Err(bad());
        };
        lost.count += 1;
        lost.first.get_or_insert_with(bad);
        valid.append_null();
        Ok(())
    }

    /// Notes a missing value, which a column that cannot hold nulls does not have.
    fn missing(
        &self,
        row: usize,
        text: &str,
        valid: &mut NullBufferBuilder,
    ) -> std::result::Result<(), Bad> {
        if self.required {
            return Err((row, Fault::Missing(text.to_string())));
        }
        valid.append_null();
        Ok(())
    }

    /// The values that `read` makes of the texts, with a value of no meaning for each null.
    fn values<V: Copy + Default>(
        &self,
        notation: &impl Notation,
        read: impl Fn(&str) -> Read<V>,
    ) -> std::result::Result<(Vec<V>, Option<NullBuffer>), Bad> {
        let count = self.rows.len();
        let mut values: Vec<V> = Vec::with_capacity(count);
        let mut valid = NullBufferBuilder::new(count);
        let only_empty = self.nulls.only_empty();
        for row in self.rows.clone() {
            let Some(text) = self.texts.text(row, self.place) else {
                self.missing(row, "", &mut valid)?;
                values.push(V::default());
                continue;
            };
            if !only_empty && self.nulls.has(text.trim()) {
                self.missing(row, text, &mut valid)?;
                values.push(V::default());
                continue;
            }
            match read(text) {
                Ok(value) => {
                    values.push(value);
                    valid.append_non_null();
                }
                Err(_) if notation.is_blank(text) => {
                    self.missing(row, text, &mut valid)?;
                    values.push(V::default());
                }
                Err(why) => {
                    self.unread(row, text, why, &mut valid)?;
                    values.push(V::default());
                }
            }
        }
        Ok((values, valid.finish()))
    }

    fn strings(&self, notation: &impl Notation) -> std::result::Result<ArrayRef, Bad> {
        let count = self.rows.len();
        let mut ends: Vec<i32> = Vec::with_capacity(count + 1);
        let mut bytes: Vec<u8> = Vec::with_capacity(count * 8);
        let mut valid = NullBufferBuilder::new(count);
        ends.push(0);
        for row in self.rows.clone() {
            match self.texts.text(row, self.place) {
                Some(text) if !self.nulls.has(text) => match notation.string(text, &mut bytes) {
                    Ok(()) => valid.append_non_null(),
                    Err(why) => self.unread(row, text, why, &mut valid)?,
                },
                text => self.missing(row, text.unwrap_or(""), &mut valid)?,
            }
            let Ok(end) = i32::try_from(bytes.len()) else {
                let text = "a batch of texts of more than 2 GB".to_string();
                return Err((row, Fault::Unread(text, Unread::Range)));
            };
            ends.push(end);
        }
        let ends = OffsetBuffer::new(ScalarBuffer::from(ends));
        // The bytes are those of whole texts, one after the other.
        let strings = StringArray::new(ends, Buffer::from_vec(bytes), valid.finish());
        Ok(Arc::new(strings))
    }
}

/// Converts texts as a program asks with `to_int`, `to_date` and their like. A text that does
/// not convert is an error, or null if the program asked for that.
pub(crate) fn convert(
    texts: &StringArray,
    to: DataType,
    zone: Option<Zone>,
    or_null: bool,
) -> Result<ArrayRef> {
    fn values<V, A: FromIterator<Option<V>>>(
        texts: &StringArray,
        to: DataType,
        or_null: bool,
        read: impl Fn(&str) -> Read<V>,
    ) -> Result<A> {
        let values = texts.iter().map(|text| {
            let Some(text) = text else {
                return Ok(None);
            };
            match read(text) {
                Ok(value) => Ok(Some(value)),
                Err(_) if or_null => Ok(None),
                Err(why) => Err(Error::new(format!(
                    "cannot convert '{}' to {}{}",
                    shortened(text),
                    to.with_article(),
                    why.advice_in_call(to)
                ))),
            }
        });
        values.collect()
    }
    Ok(match to {
        DataType::Int => Arc::new(values::<_, Int64Array>(texts, to, or_null, read::int)?),
        DataType::Float => {
            let floats: Float64Array = values(texts, to, or_null, read::float)?;
            crate::expr::canonical(Arc::new(floats))
        }
        DataType::Decimal => decimals(values(texts, to, or_null, read::decimal)?)?,
        DataType::Date => {
            let read = |text: &str| read::date(text, zone);
            Arc::new(values::<_, Date32Array>(texts, to, or_null, read)?)
        }
        DataType::DateTime => {
            let read = |text: &str| read::datetime(text, zone);
            Arc::new(values::<_, TimestampMicrosecondArray>(
                texts, to, or_null, read,
            )?)
        }
        DataType::Duration => Arc::new(values::<_, DurationMicrosecondArray>(
            texts,
            to,
            or_null,
            read::duration,
        )?),
        DataType::Bool => Arc::new(values::<_, BooleanArray>(
            texts,
            to,
            or_null,
            read::boolean,
        )?),
        DataType::Str => Arc::new(texts.clone()),
    })
}

/// The value that was read for `field`, if it can stand there. `text` is what it was read
/// from, for a message.
pub(crate) fn checked(
    value: Read<Scalar>,
    field: &Field,
    text: impl FnOnce() -> String,
) -> std::result::Result<Scalar, Fault> {
    match value {
        Ok(Scalar::Null) if !field.ty.nullable => Err(Fault::Missing(text())),
        Ok(value) => Ok(value),
        Err(why) => Err(Fault::Unread(text(), why)),
    }
}
