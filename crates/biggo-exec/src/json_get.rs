//! `json_get`: a value out of the JSON text that a string holds.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, StringBuilder};
use biggo_plan::{JsonPath, Quoted, Step};
use serde::Deserialize;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

use crate::expr::Col;
use crate::fields::shortened;
use crate::{Error, Result};

/// Finds the value of one step in an object or an array, as it is written there.
struct Find<'p>(&'p Step);

impl<'t> DeserializeSeed<'t> for Find<'_> {
    type Value = Option<&'t RawValue>;

    fn deserialize<D: serde::Deserializer<'t>>(
        self,
        reader: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        match self.0 {
            Step::Field(_) => reader.deserialize_map(self),
            Step::Item(_) => reader.deserialize_seq(self),
        }
    }
}

impl<'t> Visitor<'t> for Find<'_> {
    type Value = Option<&'t RawValue>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object or an array")
    }

    fn visit_map<A: MapAccess<'t>>(
        self,
        mut fields: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(name) = fields.next_key::<Cow<'_, str>>()? {
            // Of two fields with one name the last counts, as in a file that is read.
            match self.0 {
                Step::Field(wanted) if **wanted == *name => found = Some(fields.next_value()?),
                _ => {
                    fields.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(found)
    }

    fn visit_seq<A: SeqAccess<'t>>(
        self,
        mut items: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        if let Step::Item(place) = self.0 {
            for _ in 0..*place {
                if items.next_element::<IgnoredAny>()?.is_none() {
                    return Ok(None);
                }
            }
        }
        let found = items.next_element()?;
        while items.next_element::<IgnoredAny>()?.is_some() {}
        Ok(found)
    }
}

/// What stands at the end of a path in a JSON text, as it is written there: `None` if there is
/// nothing. All of the text has to be JSON, whatever the path leads to.
fn at_path<'t>(text: &'t str, path: &JsonPath) -> serde_json::Result<Option<&'t str>> {
    let mut found = text;
    for step in &path.steps {
        let first = found.trim_start().bytes().next();
        let inside = match (step, first) {
            (Step::Field(_), Some(b'{')) | (Step::Item(_), Some(b'[')) => {
                let mut reader = serde_json::Deserializer::from_str(found);
                let inside = Find(step).deserialize(&mut reader)?;
                reader.end()?;
                inside
            }
            // Nothing stands below a number or a text.
            _ => {
                serde_json::from_str::<IgnoredAny>(found)?;
                None
            }
        };
        match inside {
            Some(value) => found = value.get(),
            None => return Ok(None),
        }
    }
    Ok(Some(serde_json::from_str::<&RawValue>(found)?.get()))
}

/// A value as a string: a text without its quotes, null as nothing, and any other as it is
/// written.
fn as_text(value: &str) -> serde_json::Result<Option<Cow<'_, str>>> {
    Ok(match value.as_bytes().first() {
        Some(b'n') => None,
        Some(b'"') if !value.contains('\\') => Some(value[1..value.len() - 1].into()),
        Some(b'"') => {
            let mut reader = serde_json::Deserializer::from_str(value);
            Some(Cow::Owned(String::deserialize(&mut reader)?))
        }
        _ => Some(value.into()),
    })
}

/// The items of a JSON list as strings, as `as_text` gives them, or what is wrong with it.
pub(crate) fn items(list: &str) -> std::result::Result<Vec<Option<Cow<'_, str>>>, String> {
    let unreadable = |err: serde_json::Error| unreadable(list, &err).message;
    let list = match serde_json::from_str::<&RawValue>(list) {
        Ok(value) if value.get().starts_with('[') => value.get(),
        Ok(value) => {
            let shown = Quoted(&shortened(value.get())).to_string();
            return Err(format!("the string {shown} is no JSON list"));
        }
        Err(err) => return Err(unreadable(err)),
    };
    let items: Vec<&RawValue> = serde_json::from_str(list).map_err(unreadable)?;
    let texts = items.into_iter().map(|item| as_text(item.get()));
    texts.collect::<serde_json::Result<_>>().map_err(unreadable)
}

/// The value at the path that the second of `args` names, in each text of the first. A text
/// that is no JSON is an error, or null if the program asked for that.
pub fn call(args: &[Col], or_null: bool) -> Result<Col> {
    let [texts, path] = args else {
        return Err(Error::new("internal error: `json_get` without its path"));
    };
    let paths = path.values().as_string::<i32>();
    if paths.is_empty() {
        return Err(Error::new("internal error: `json_get` without its path"));
    }
    let path = match paths.iter().next().flatten() {
        Some(path) => Some(JsonPath::new(path).map_err(Error::new)?),
        None => None,
    };
    let get = |array: &ArrayRef| -> Result<ArrayRef> {
        let texts = array.as_string::<i32>();
        let mut found = StringBuilder::new();
        for text in texts {
            let (Some(text), Some(path)) = (text, &path) else {
                found.append_null();
                continue;
            };
            let value = at_path(text, path).and_then(|value| match value {
                Some(value) => as_text(value),
                None => Ok(None),
            });
            match value {
                Ok(value) => found.append_option(value),
                Err(_) if or_null => found.append_null(),
                Err(err) => return Err(unreadable(text, &err)),
            }
        }
        Ok(Arc::new(found.finish()))
    };
    texts.clone().map(get)
}

#[cold]
fn unreadable(text: &str, err: &serde_json::Error) -> Error {
    if text.trim().is_empty() {
        return Error::new("an empty string is not JSON");
    }
    let reason = err.to_string();
    let reason = reason.split(" at line ").next().unwrap_or(&reason);
    let shown = Quoted(&shortened(text)).to_string();
    Error::new(format!("the string {shown} is not JSON: {reason}"))
}
