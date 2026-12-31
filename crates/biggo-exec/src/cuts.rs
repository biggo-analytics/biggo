//! Where a JSON text can be cut, and where a list in it ends. That takes no more than its quotes,
//! brackets and commas, so it is found faster than the text is read, and on all cores.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;

use biggo_plan::{JsonPath, Step};
use rayon::prelude::*;

use crate::stop;

/// Where a place in a JSON text is: in a string or not, and how many brackets were opened, less
/// those that were closed, since the place that the count begins at.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Place {
    quoted: bool,
    depth: i64,
}

/// The brackets and commas of a text that are in no string, each with the depth that it is at. A
/// bracket is at the depth of what is outside it.
struct Marks<'t> {
    text: &'t [u8],
    at: usize,
    place: Place,
}

impl<'t> Marks<'t> {
    /// Those from `at` on, which is at `place`.
    fn new(text: &'t [u8], at: usize, place: Place) -> Self {
        Marks { text, at, place }
    }
}

impl Iterator for Marks<'_> {
    type Item = (usize, u8, i64);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // A string ends at the first quote with no backslash before it that counts.
            while self.place.quoted {
                let rest = self.text.get(self.at..).unwrap_or_default();
                let Some(stop) = memchr::memchr2(b'"', b'\\', rest) else {
                    self.at = self.text.len();
                    return None;
                };
                self.at += stop + 1;
                match rest[stop] {
                    b'"' => self.place.quoted = false,
                    _ => self.at += 1,
                }
            }
            let at = self.at;
            let byte = *self.text.get(at)?;
            self.at += 1;
            match byte {
                b'"' => self.place.quoted = true,
                // None stands outside a string in JSON. In a broken text it counts as in one, so
                // that this does not depend on where the text is looked at first.
                b'\\' => self.at += 1,
                b'{' | b'[' => {
                    self.place.depth += 1;
                    return Some((at, byte, self.place.depth - 1));
                }
                b'}' | b']' => {
                    self.place.depth -= 1;
                    return Some((at, byte, self.place.depth));
                }
                b',' => return Some((at, byte, self.place.depth)),
                _ => {}
            }
        }
    }
}

/// Finds the commas that are outside every string, object and list: in the items of a JSON list,
/// those between the items.
pub(crate) struct OuterCommas<'t>(Marks<'t>);

impl<'t> OuterCommas<'t> {
    pub(crate) fn of(text: &'t [u8]) -> Self {
        OuterCommas(Marks::new(text, 0, Place::default()))
    }
}

impl Iterator for OuterCommas<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let comma = |&(_, byte, depth): &(usize, u8, i64)| byte == b',' && depth <= 0;
        self.0.find(comma).map(|(at, ..)| at)
    }
}

/// The bytes that are looked through at once for what they do to the place.
const STRETCH: usize = 1 << 20;

/// What a stretch of text does to the place, for one who comes to it outside every string, and
/// for one who comes to it in a string.
#[derive(Clone, Copy, Debug, Default)]
struct Stretch {
    /// Whether it has an odd number of quotes.
    turns: bool,
    /// By how much it goes deeper, for either.
    deeper: [i64; 2],
    /// The least depth on the way, for either.
    least: [i64; 2],
}

impl Stretch {
    fn of(text: &[u8]) -> Self {
        let (mut quoted, mut deeper, mut least) = (0, [0; 2], [0; 2]);
        let mut at = 0;
        while let Some(&byte) = text.get(at) {
            at += 1;
            match byte {
                b'"' => quoted ^= 1,
                // What follows is no quote that counts.
                b'\\' => at += 1,
                b'{' | b'[' => deeper[quoted] += 1,
                b'}' | b']' => {
                    deeper[quoted] -= 1;
                    least[quoted] = deeper[quoted].min(least[quoted]);
                }
                _ => {}
            }
        }
        Stretch {
            turns: quoted == 1,
            deeper,
            least,
        }
    }
}

/// Goes through a text by stretches, and says where each begins.
struct Stretches {
    /// Where the text that is not looked at yet begins, and where it ends.
    ahead: Range<usize>,
    size: usize,
    /// How many stretches are looked at the next time.
    count: usize,
    found: VecDeque<(Range<usize>, Stretch)>,
    /// The place that the next one begins at.
    place: Place,
}

impl Stretches {
    fn new(range: Range<usize>, size: usize) -> Self {
        Stretches {
            ahead: range,
            size,
            count: 1,
            found: VecDeque::new(),
            place: Place::default(),
        }
    }

    /// The next stretch, the place that it begins at, and the least depth in it.
    fn next(&mut self, text: &[u8]) -> Option<(Range<usize>, Place, i64)> {
        if self.found.is_empty() {
            let mut ranges = Vec::new();
            while ranges.len() < self.count && !self.ahead.is_empty() {
                let start = self.ahead.start;
                let mut end = self.ahead.end.min(start + self.size);
                // What follows a backslash is not looked at without it.
                while end < self.ahead.end && text[end - 1] == b'\\' {
                    end += 1;
                }
                ranges.push(start..end);
                self.ahead.start = end;
            }
            // What is wanted may be close: it is looked for further ahead each time.
            self.count = (self.count * 2).min(4 * rayon::current_num_threads());
            let looked = ranges.into_par_iter().map(|range| {
                let stretch = Stretch::of(&text[range.clone()]);
                (range, stretch)
            });
            self.found = looked.collect::<Vec<_>>().into();
        }
        let (range, stretch) = self.found.pop_front()?;
        let begins = self.place;
        let quoted = usize::from(begins.quoted);
        self.place = Place {
            quoted: begins.quoted != stretch.turns,
            depth: begins.depth + stretch.deeper[quoted],
        };
        Some((range, begins, begins.depth + stretch.least[quoted]))
    }
}

/// Where in `text` the bracket is that closes the list or the object that `from` is in, or if
/// `outer` is more than 0, one of those around it.
pub(crate) fn closing(text: &[u8], from: usize, outer: usize) -> Option<usize> {
    closing_by(text, from, outer, STRETCH)
}

fn closing_by(text: &[u8], from: usize, outer: usize, size: usize) -> Option<usize> {
    let closed = -(outer as i64) - 1;
    let mut stretches = Stretches::new(from..text.len(), size);
    while let Some((range, place, least)) = stretches.next(text) {
        if least <= closed {
            let mut marks = Marks::new(&text[..range.end], range.start, place);
            let closes = |&(_, byte, depth): &(usize, u8, i64)| {
                depth == closed && matches!(byte, b'}' | b']')
            };
            return marks.find(closes).map(|(at, ..)| at);
        }
        if stop::stopped() {
            return None;
        }
    }
    None
}

/// The first byte of `text` from `at` on that is no space.
fn after_space(text: &[u8], at: usize) -> Option<(usize, u8)> {
    let rest = text.get(at..)?.iter();
    let mut rest = rest
        .enumerate()
        .skip_while(|(_, byte)| byte.is_ascii_whitespace());
    rest.next().map(|(space, byte)| (at + space, *byte))
}

/// Where the bracket is that opens the list at the end of `path`, in the object that `text`
/// begins with.
pub(crate) fn opening(text: &[u8], path: &JsonPath) -> Option<usize> {
    let mut at = 0;
    for step in &path.steps {
        let (open, byte) = after_space(text, at)?;
        let fits = match step {
            Step::Field(_) => b'{',
            Step::Item(_) => b'[',
        };
        if byte != fits {
            return None;
        }
        at = open + 1;
        for index in 0.. {
            let found = match step {
                Step::Item(wanted) => index == *wanted,
                Step::Field(name) => {
                    let (quote, b'"') = after_space(text, at)? else {
                        return None;
                    };
                    let mut end = quote + 1;
                    while *text.get(end)? != b'"' {
                        end += if text[end] == b'\\' { 2 } else { 1 };
                    }
                    let key: Cow<str> = serde_json::from_slice(&text[quote..=end]).ok()?;
                    let (colon, b':') = after_space(text, end + 1)? else {
                        return None;
                    };
                    at = colon + 1;
                    *key == **name
                }
            };
            if found {
                break;
            }
            // On to the comma after the value. If there is none, it was the last.
            let mut marks = Marks::new(text, at, Place::default());
            let next = marks.find(|&(_, byte, depth)| depth < 0 || byte == b',' && depth == 0);
            let (comma, b',', _) = next? else {
                return None;
            };
            at = comma + 1;
        }
    }
    let (open, byte) = after_space(text, at)?;
    (byte == b'[').then_some(open)
}

/// Cuts what is between the brackets of a list into ranges of whole items of about `target`
/// bytes each.
pub(crate) struct Items {
    /// What is not cut yet, unless that is all.
    left: Option<Range<usize>>,
    target: usize,
    stretches: Stretches,
    /// The last stretch that was looked at, and the place that it begins at.
    last: (Range<usize>, Place),
}

impl Items {
    pub(crate) fn new(list: Range<usize>, target: usize) -> Self {
        Items::by(list, target, STRETCH)
    }

    fn by(list: Range<usize>, target: usize, size: usize) -> Self {
        Items {
            target,
            stretches: Stretches::new(list.clone(), size),
            last: (list.start..list.start, Place::default()),
            left: Some(list),
        }
    }

    /// The next range of `text`, which is the same text each time.
    pub(crate) fn next(&mut self, text: &[u8]) -> Option<Range<usize>> {
        let Range { start, end } = self.left.take()?;
        let wanted = start.saturating_add(self.target);
        while self.last.0.end <= wanted {
            let Some((range, place, _)) = self.stretches.next(text) else {
                return Some(start..end);
            };
            self.last = (range, place);
        }
        let (stretch, place) = &self.last;
        let mut marks = Marks::new(&text[..end], stretch.start, *place);
        let cut = marks.find(|&(at, byte, depth)| byte == b',' && depth == 0 && at >= wanted);
        let Some((comma, ..)) = cut else {
            return Some(start..end);
        };
        self.left = Some(comma + 1..end);
        Some(start..comma)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commas_inside_an_item_do_not_end_it() {
        let commas = |text: &str| OuterCommas::of(text.as_bytes()).collect::<Vec<_>>();
        assert_eq!(commas("1,2"), [1]);
        assert_eq!(commas(r#"{"a":[1,2]},"x,\"y",3"#), [11, 19]);
        assert_eq!(commas(r#""\\",5"#), [4]);
        assert!(commas("\"never closed, or so").is_empty());
    }

    /// Texts of all that decides where one can be cut, in any order.
    fn texts() -> impl Iterator<Item = Vec<u8>> {
        let mut state = 7_u64;
        let mut random = move |below: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as usize % below
        };
        (0..3000).map(move |_| {
            let length = random(60);
            let bytes = (0..length).map(|_| b"\"\"\\\\{}[],,,,a "[random(14)]);
            bytes.collect()
        })
    }

    #[test]
    fn a_text_is_looked_through_by_stretches_as_in_one_go() {
        for text in texts() {
            let shown = String::from_utf8_lossy(&text).to_string();
            for size in [1, 2, 3, 7, 100] {
                for outer in 0..3 {
                    let mut marks = Marks::new(&text, 0, Place::default());
                    let closed = -1 - outer as i64;
                    let known = marks.find(|&(_, byte, depth)| byte != b',' && depth == closed);
                    let found = closing_by(&text, 0, outer, size);
                    assert_eq!(found, known.map(|(at, ..)| at), "{shown} by {size}");
                }
                for target in [0, 1, 5, 20] {
                    let mut known = Vec::new();
                    let mut start = 0;
                    for (at, byte, depth) in Marks::new(&text, 0, Place::default()) {
                        if byte == b',' && depth == 0 && at >= start + target {
                            known.push(start..at);
                            start = at + 1;
                        }
                    }
                    known.push(start..text.len());
                    let mut items = Items::by(0..text.len(), target, size);
                    let found = std::iter::from_fn(|| items.next(&text));
                    let found: Vec<_> = found.collect();
                    assert_eq!(found, known, "{shown} at {target} by {size}");
                }
            }
        }
    }

    #[test]
    fn a_list_is_found_by_its_path() {
        let text =
            r#" { "a,\"{" : [ {"b" : 1}, "]" , {"list\n": [1, [2]] , "c": 3 } ] , "d": {} } {}"#;
        let list = |path: &str| {
            let path = JsonPath::new(path).unwrap();
            let open = opening(text.as_bytes(), &path)?;
            let close = closing(text.as_bytes(), open + 1, 0)?;
            let end = closing(text.as_bytes(), close + 1, path.steps.len() - 1)?;
            Some((&text[open..=close], text[end + 1..].trim()))
        };
        assert_eq!(list("['a,\"{'][2]['list\n']"), Some(("[1, [2]]", "{}")));
        assert_eq!(list("['a,\"{'][2]['list\n'][1]"), Some(("[2]", "{}")));
        for none in [
            "d",
            "e",
            "['a,\"{'][0].b",
            "['a,\"{'][7]",
            "d.a",
            "d[0]",
            "[0]",
        ] {
            assert_eq!(list(none), None, "{none}");
        }
        for broken in [
            "",
            "{",
            "{\"a",
            "{\"a\"",
            "{\"a\":",
            "{\"a\": [",
            "{a: []}",
            "{\"b\" [1]}",
        ] {
            let path = JsonPath::new("a").unwrap();
            let open = opening(broken.as_bytes(), &path);
            assert_eq!(
                open.and_then(|open| closing(broken.as_bytes(), open + 1, 0)),
                None
            );
        }
    }
}
