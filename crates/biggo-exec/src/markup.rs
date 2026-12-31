//! A small XML text of which a few places are changed. All the rest of it stays as it was
//! written, with what this program knows nothing of.

use std::borrow::Cow;
use std::ops::Range;

use quick_xml::Reader;
use quick_xml::escape::{escape, unescape};
use quick_xml::events::{BytesStart, Event};

/// Why a text cannot be read, as a part of a message.
pub(crate) type Unreadable = String;

/// An element, and where it is in the text.
#[derive(Clone, Debug)]
pub(crate) struct Element {
    /// Its name without the prefix that names its namespace.
    pub(crate) name: String,
    /// The prefix with its colon, or nothing.
    pub(crate) prefix: String,
    /// How many elements are around it.
    depth: usize,
    /// The tag that opens it, and the one that closes it. An empty element has one tag for both.
    open: Range<usize>,
    close: Range<usize>,
}

impl Element {
    fn is_empty(&self) -> bool {
        self.open == self.close
    }

    /// All of it, with its tags.
    fn whole(&self) -> Range<usize> {
        self.open.start..self.close.end
    }
}

/// An attribute: its name as it is written, its value, and where both are in the text, the
/// value without its quotes.
struct Attribute {
    name: String,
    value: String,
    named: usize,
    place: Range<usize>,
}

/// An XML text, its elements in their order, and what is to be changed in it.
pub(crate) struct Markup {
    text: String,
    elements: Vec<Element>,
    /// The places that get another text, which do not overlap.
    changes: Vec<(Range<usize>, String)>,
}

impl Markup {
    pub(crate) fn read(bytes: Vec<u8>) -> Result<Markup, Unreadable> {
        let mut text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8".to_string())?;
        if text.starts_with('\u{feff}') {
            text.drain(..'\u{feff}'.len_utf8());
        }
        let mut elements: Vec<Element> = Vec::new();
        // The elements that are not closed yet.
        let mut around: Vec<usize> = Vec::new();
        let mut reader = Reader::from_str(&text);
        loop {
            let start = reader.buffer_position() as usize;
            let event = reader.read_event().map_err(|err| err.to_string())?;
            let place = start..reader.buffer_position() as usize;
            let (tag, empty) = match &event {
                Event::Start(tag) => (tag, false),
                Event::Empty(tag) => (tag, true),
                Event::End(_) => {
                    let open = around
                        .pop()
                        .ok_or("an element is closed that is not open")?;
                    elements[open].close = place;
                    continue;
                }
                Event::Eof => break,
                _ => continue,
            };
            let name = tag.local_name().as_ref().to_string();
            let written = tag.name().as_ref().to_string();
            if !empty {
                around.push(elements.len());
            }
            elements.push(Element {
                prefix: written[..written.len() - name.len()].to_string(),
                name,
                depth: around.len() - usize::from(!empty),
                open: place.clone(),
                close: place,
            });
        }
        if elements.is_empty() || !around.is_empty() {
            return Err("it is cut off".into());
        }
        Ok(Markup {
            text,
            elements,
            changes: Vec::new(),
        })
    }

    pub(crate) fn root(&self) -> &Element {
        &self.elements[0]
    }

    /// The elements right inside another.
    pub(crate) fn inside<'m>(&'m self, outer: &'m Element) -> impl Iterator<Item = &'m Element> {
        let after = self
            .elements
            .partition_point(|element| element.open.start < outer.open.end);
        self.elements[after..]
            .iter()
            .take_while(|element| element.open.start < outer.close.start)
            .filter(|element| element.depth == outer.depth + 1)
    }

    /// The first element of that name right inside the outermost.
    pub(crate) fn section(&self, name: &str) -> Option<&Element> {
        self.inside(self.root()).find(|inner| inner.name == name)
    }

    /// What is between the tags of an element.
    pub(crate) fn inner_text(&self, element: &Element) -> &str {
        match element.is_empty() {
            true => "",
            false => &self.text[element.open.end..element.close.start],
        }
    }

    fn attributes(&self, element: &Element) -> Vec<Attribute> {
        let end = match element.is_empty() {
            true => element.open.end - "/>".len(),
            false => element.open.end - ">".len(),
        };
        let content = &self.text[element.open.start + "<".len()..end];
        let name = element.prefix.len() + element.name.len();
        let tag = BytesStart::from_content(content, name);
        let mut found = Vec::new();
        // What is no attribute has been refused by whoever reads the workbook otherwise.
        for attribute in tag.attributes().with_checks(false).flatten() {
            let Cow::Borrowed(value) = attribute.value else {
                continue;
            };
            let place = |part: &str| {
                let start = part.as_ptr() as usize - content.as_ptr() as usize;
                element.open.start + "<".len() + start
            };
            let (name, start) = (attribute.key.as_ref(), place(value));
            found.push(Attribute {
                named: place(name),
                name: name.to_string(),
                value: unescape(value).map_or_else(|_| value.to_string(), Cow::into_owned),
                place: start..start + value.len(),
            });
        }
        found
    }

    /// The names and the values of the attributes of an element.
    pub(crate) fn pairs(&self, element: &Element) -> Vec<(String, String)> {
        let attributes = self.attributes(element).into_iter();
        attributes.map(|one| (one.name, one.value)).collect()
    }

    /// The value of an attribute, by its name as it is written.
    pub(crate) fn value(&self, element: &Element, name: &str) -> Option<String> {
        let attributes = self.attributes(element).into_iter();
        let mut found = attributes.filter(|one| one.name == name);
        found.next().map(|one| one.value)
    }

    /// The value of an attribute that has a prefix, by its name without it.
    pub(crate) fn prefixed_value(&self, element: &Element, name: &str) -> Option<String> {
        let mut attributes = self.attributes(element).into_iter();
        let found = attributes.find(|one| {
            let written = one.name.split_once(':');
            written.is_some_and(|(prefix, local)| prefix != "xmlns" && local == name)
        });
        found.map(|one| one.value)
    }

    /// Gives an attribute of an element another value, or adds it.
    pub(crate) fn set(&mut self, element: &Element, name: &str, value: &str) {
        let attributes = self.attributes(element);
        let change = match attributes.into_iter().find(|one| one.name == name) {
            Some(there) => (there.place, escape(value).into_owned()),
            None => {
                let after = element.open.start + "<".len();
                let after = after + element.prefix.len() + element.name.len();
                (after..after, format!(" {name}=\"{}\"", escape(value)))
            }
        };
        self.changes.push(change);
    }

    /// Takes an attribute away.
    pub(crate) fn unset(&mut self, element: &Element, name: &str) {
        let attributes = self.attributes(element);
        if let Some(there) = attributes.into_iter().find(|one| one.name == name) {
            let end = there.place.end + "\"".len();
            self.changes.push((there.named..end, String::new()));
        }
    }

    /// Adds a text right after an element.
    pub(crate) fn add_after(&mut self, element: &Element, text: String) {
        let end = element.close.end;
        self.changes.push((end..end, text));
    }

    /// Adds a text at the front of what is inside the outermost element.
    pub(crate) fn add_first(&mut self, text: String) {
        let after = self.root().open.end;
        self.changes.push((after..after, text));
    }

    /// Adds a text at the end of what is inside an element.
    pub(crate) fn add_inside(&mut self, element: &Element, text: String) {
        let change = match element.is_empty() {
            true => {
                let end = element.open.end;
                let written = format!(">{text}</{}{}>", element.prefix, element.name);
                (end - "/>".len()..end, written)
            }
            false => (element.close.start..element.close.start, text),
        };
        self.changes.push(change);
    }

    pub(crate) fn remove(&mut self, element: &Element) {
        self.changes.push((element.whole(), String::new()));
    }

    /// The text with all changes made.
    pub(crate) fn changed(mut self) -> String {
        // What is added in front of something that goes comes first.
        self.changes
            .sort_by_key(|(place, _)| (place.start, place.end));
        let mut changed = String::with_capacity(self.text.len() + 256);
        let mut done = 0;
        for (place, text) in &self.changes {
            changed.push_str(&self.text[done..place.start]);
            changed.push_str(text);
            done = place.end;
        }
        changed.push_str(&self.text[done..]);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "<?xml version=\"1.0\"?>\r\n<!-- <a> --><x:list xmlns:x='urn:x' count = '2'>\
        <x:one name=\"a &amp; b\" r:id='1'><x:one/></x:one>\n<x:one name='>'/><none/></x:list>";

    fn read(text: &str) -> Markup {
        Markup::read(text.as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn elements_have_their_place() {
        let list = read(TEXT);
        let root = list.root().clone();
        assert_eq!((&*root.prefix, &*root.name), ("x:", "list"));
        let ones: Vec<&Element> = list.inside(&root).filter(|one| one.name == "one").collect();
        assert_eq!(ones.len(), 2);
        assert_eq!(list.value(ones[0], "name").unwrap(), "a & b");
        assert_eq!(list.value(ones[1], "name").unwrap(), ">");
        assert_eq!(list.prefixed_value(ones[0], "id").unwrap(), "1");
        assert_eq!(list.prefixed_value(&root, "x"), None);
        assert_eq!(list.inner_text(ones[0]), "<x:one/>");
        assert_eq!(list.inner_text(ones[1]), "");
        assert_eq!(TEXT[ones[1].whole()], *"<x:one name='>'/>");
        assert_eq!(list.section("none").unwrap().prefix, "");
        assert!(list.section("list").is_none());
    }

    #[test]
    fn only_what_is_changed_changes() {
        assert_eq!(read(TEXT).changed(), TEXT);
        assert_eq!(read(&format!("\u{feff}{TEXT}")).changed(), TEXT);
        let mut list = read(TEXT);
        let root = list.root().clone();
        let inside: Vec<Element> = list.inside(&root).cloned().collect();
        list.set(&root, "count", "3 \"");
        list.unset(&root, "xmlns:x");
        list.unset(&root, "none");
        list.set(&inside[1], "new", "<");
        list.remove(&inside[0]);
        list.add_inside(&inside[2], "<x/>".into());
        list.add_inside(&root, "<y/>".into());
        list.add_after(&inside[1], "<z/>".into());
        list.add_first("<w/>".into());
        assert_eq!(
            list.changed(),
            "<?xml version=\"1.0\"?>\r\n<!-- <a> --><x:list  count = '3 &quot;'><w/>\n\
             <x:one new=\"&lt;\" name='>'/><z/><none><x/></none><y/></x:list>"
        );
    }

    #[test]
    fn what_is_no_xml_is_refused() {
        for text in ["", "no", "<a>", "<a></b>", "</a>", "<a", "<a><b></a>"] {
            assert!(Markup::read(text.as_bytes().to_vec()).is_err(), "{text}");
        }
        assert!(Markup::read(vec![b'<', 0xff, b'/', b'>']).is_err());
    }
}
