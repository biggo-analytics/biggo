//! What is in a JSON object, for the messages about a field that is not found in it and for the
//! type that would fit it.

use std::fmt;

use biggo_plan::{JsonPath, Step};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::cuts::OuterCommas;

/// How deep objects are looked for in others.
pub(crate) const DEEP: usize = 8;

/// The fields of an object in its order, with their values as they are written.
struct Fields<'t>(Vec<(String, &'t str)>);

impl<'t> Deserialize<'t> for Fields<'t> {
    fn deserialize<D: Deserializer<'t>>(source: D) -> Result<Self, D::Error> {
        struct Object;

        impl<'t> Visitor<'t> for Object {
            type Value = Fields<'t>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'t>>(self, mut fields: A) -> Result<Fields<'t>, A::Error> {
                let mut found = Vec::new();
                while let Some((name, value)) = fields.next_entry::<String, &'t RawValue>()? {
                    found.push((name, value.get()));
                }
                Ok(Fields(found))
            }
        }

        source.deserialize_map(Object)
    }
}

/// A list of objects that is somewhere in an object.
pub(crate) struct List<'t> {
    pub(crate) path: JsonPath,
    /// What is between its brackets.
    pub(crate) items: &'t str,
}

impl<'t> List<'t> {
    /// Its first object.
    pub(crate) fn first(&self) -> &'t str {
        let end = OuterCommas::of(self.items.as_bytes()).next();
        self.items[..end.unwrap_or(self.items.len())].trim()
    }

    /// The number of its objects.
    pub(crate) fn count(&self) -> usize {
        OuterCommas::of(self.items.as_bytes()).count() + 1
    }
}

/// What an object has inside it, however deep in other objects.
#[derive(Default)]
pub(crate) struct Outline<'t> {
    /// The ways to the fields.
    pub(crate) fields: Vec<JsonPath>,
    pub(crate) lists: Vec<List<'t>>,
}

impl<'t> Outline<'t> {
    /// Of a text that is no object nothing is known.
    pub(crate) fn of(object: &'t str) -> Self {
        let mut outline = Outline::default();
        outline.look(object, &JsonPath { steps: Vec::new() });
        outline
    }

    fn look(&mut self, object: &'t str, path: &JsonPath) {
        let Ok(Fields(fields)) = serde_json::from_str(object) else {
            return;
        };
        for (name, value) in fields {
            let path = path.then(Step::Field(name.into()));
            if value.starts_with('{') && path.steps.len() < DEEP {
                self.look(value, &path);
            }
            let items = value.strip_prefix('[');
            let items = items.and_then(|items| items.strip_suffix(']'));
            if let Some(items) = items.filter(|items| items.trim_start().starts_with('{')) {
                let path = path.clone();
                self.lists.push(List { path, items });
            }
            self.fields.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outline_has_all_that_is_in_objects() {
        let object = r#"{"page":1,"meta":{"next":null,"by":{"a.b":2}},"tags":["x"],"none":[],
            "data":{"rows":[ {"id":1}, {"id":2} , 5],"more":[{}]}}"#;
        let outline = Outline::of(object);
        let shown: Vec<String> = outline.fields.iter().map(JsonPath::to_string).collect();
        assert_eq!(
            shown,
            [
                "page",
                "meta.next",
                "meta.by[\"a.b\"]",
                "meta.by",
                "meta",
                "tags",
                "none",
                "data.rows",
                "data.more",
                "data"
            ]
        );
        let lists = outline.lists.iter();
        let lists: Vec<_> = lists
            .map(|list| (list.path.to_string(), list.count(), list.first()))
            .collect();
        assert_eq!(
            lists,
            [
                ("data.rows".to_string(), 3, r#"{"id":1}"#),
                ("data.more".to_string(), 1, "{}")
            ]
        );
        assert!(Outline::of("5").fields.is_empty());
    }
}
