//! Finds out how the texts of a column are written, to name the call that reads them as what
//! they stand for: dates with the day or the month first, numbers with marks between their
//! thousands, truth values such as `yes`. A call is named only if it reads every text that has
//! been looked at.

use std::sync::LazyLock;

use biggo_plan::dates::{Era, Pattern, make_datetime, split};
use biggo_plan::{DataType, Name, Quoted, Scalar, read, text};

use crate::fields::shortened;

/// One way to write a date, or a date with a time of day.
#[derive(Debug)]
pub(crate) struct Style {
    pub(crate) pattern: Pattern,
    pub(crate) era: Era,
}

/// The way in which all texts of a column are written.
#[derive(Clone, Copy)]
pub(crate) enum Form {
    Dates(&'static Style),
    /// Numbers with this mark before their fraction. They are `whole` if none has one.
    Numbers {
        mark: char,
        whole: bool,
    },
}

static STYLES: LazyLock<Vec<Style>> = LazyLock::new(|| {
    let mut days: Vec<String> = Vec::new();
    for year in ["%Y", "%y"] {
        for mark in ["/", "-", ".", " "] {
            days.push(format!("%d{mark}%m{mark}{year}"));
            days.push(format!("%m{mark}%d{mark}{year}"));
        }
        // A space in a pattern stands for any number of them, and for none.
        for mark in ["-", " ", "/"] {
            days.push(format!("%d{mark}%b{mark}{year}"));
        }
    }
    let others = ["%Y/%m/%d", "%Y.%m.%d", "%d %B %Y", "%b %d, %Y", "%B %d, %Y"];
    days.extend(others.map(String::from));
    let times = [
        "",
        " %H:%M",
        " %H:%M:%S",
        " %H:%M:%S%.f",
        " %I:%M %p",
        " %I:%M:%S %p",
        " %I:%M%p",
    ];
    let mut styles = Vec::new();
    for time in times {
        for day in &days {
            for era in [Era::Common, Era::Buddhist] {
                // A year of two digits does not show which calendar it is of.
                if era == Era::Common || day.contains("%Y") {
                    let pattern = Pattern::new(&format!("{day}{time}"), era);
                    let pattern = pattern.expect("it is a date pattern");
                    styles.push(Style { pattern, era });
                }
            }
        }
    }
    styles
});

impl Style {
    /// The moment that a text names, if it is written in this style.
    fn read(&self, text: &str) -> Option<i64> {
        let moment = self.pattern.parse_datetime(text)?;
        let fits = match self.era {
            Era::Common => self.pattern.text().contains("%Y") || year_has_two_digits(text),
            // The years 2400 to 2699, for 9999 is no year of that calendar, but the one that
            // stands for "without an end".
            Era::Buddhist => {
                let start = |year| make_datetime([year, 1, 1, 0, 0, 0]).expect("it is a date");
                (start(1857)..start(2157)).contains(&moment)
            }
        };
        fits.then_some(moment)
    }

    /// What `call` makes of a text that is written in this style.
    fn value(&self, text: &str) -> String {
        let moment = self.read(text).unwrap_or_default();
        let value = match self.pattern.is_of_whole_days() {
            true => Scalar::Date(split(moment).0 as i32),
            false => Scalar::DateTime(moment),
        };
        value.to_string()
    }

    fn call(&self, column: &str, lenient: bool) -> String {
        let parse = match self.pattern.is_of_whole_days() {
            true => "parse_date",
            false => "parse_datetime",
        };
        let era = match self.era {
            Era::Common => "",
            Era::Buddhist => ", era = \"buddhist\"",
        };
        format!(
            "{}{parse}({}, \"{}\"{era})",
            if lenient { "try_" } else { "" },
            Name(column),
            self.pattern.text()
        )
    }

    /// Whether the other style is this one with the day and the month in each other's place.
    fn is_swapped(&self, other: &Style) -> bool {
        let (text, other) = (self.pattern.text(), other.pattern.text());
        let swapped = text.replace("%d", "%!").replace("%m", "%d");
        text != other && swapped.replace("%!", "%m") == other
    }
}

/// Whether the year at the end of a date is written with two digits. The library takes one
/// digit for a year too, and so a version such as `1.2.3` for a date.
fn year_has_two_digits(text: &str) -> bool {
    let date = match text.find(':') {
        Some(colon) => text[..colon].rsplit_once(' ').map_or("", |(date, _)| date),
        None => text,
    };
    let digits = date.bytes().rev().take_while(u8::is_ascii_digit);
    digits.count() == 2
}

/// The marks that stand before the fraction of a number.
const POINTS: [char; 2] = ['.', ','];

fn number_call(column: &str, point: char) -> String {
    let decimal = match point {
        '.' => "",
        _ => ", decimal = \",\"",
    };
    format!("parse_number({}{decimal})", Name(column))
}

/// The number that a text stands for if `mark` is the one before a fraction.
fn number_shown(text: &str, mark: char) -> String {
    let number = text::plain_number(text, mark).unwrap_or_default();
    match (read::int(&number), read::float(&number)) {
        (Ok(value), _) => Scalar::Int(value).to_string(),
        (_, Ok(value)) => Scalar::Float(value).to_string(),
        _ => number,
    }
}

/// The option of the call that reads a file which has a number read that is written like `text`,
/// unless that is read as it is.
pub(crate) fn number_option(text: &str) -> Option<String> {
    let reads = |mark: &char| text::plain_number(text, *mark).is_some();
    let mut marks = POINTS.iter().filter(|mark| reads(mark));
    if read::float(text).is_ok() {
        return None;
    }
    let mut option = format!("`decimal = \"{}\"`", marks.next()?);
    if let Some(other) = marks.next() {
        option += &format!(", or `\"{other}\"` if that is the mark before a fraction");
    }
    Some(option)
}

/// The option of the call that reads a file which has values of `dtype`, dates or times, read that
/// are written like `text`.
pub(crate) fn date_option(text: &str, dtype: DataType) -> Option<String> {
    if !has_digit(text) {
        return None;
    }
    let mut written = Written::new();
    written.see(text, false);
    let style = written.styles(written.era()).next()?;
    let era = match style.era {
        Era::Common => "",
        Era::Buddhist => ", era = \"buddhist\"",
    };
    let pattern = Quoted(style.pattern.text());
    let mut option = format!("`{}_format = {pattern}{era}`", dtype.name());
    if let Some((_, other)) = written.swapped(style.era) {
        let other = Quoted(other.pattern.text());
        option += &format!(", or `{other}` if the month comes first");
    }
    Some(option)
}

/// Whether a text that no type reads as it is has the digits of a code, such as `007`, or of
/// a number that is too long to be one.
fn is_code(text: &str) -> bool {
    let digits = text.trim().trim_start_matches(['+', '-']).as_bytes();
    let padded = matches!(digits, [b'0', next, ..] if next.is_ascii_digit());
    padded || digits.iter().all(u8::is_ascii_digit)
}

/// What is known of how the texts of a column are written.
#[derive(Clone)]
pub(crate) struct Written {
    /// The styles, as places in `STYLES`, that fit every text with a digit so far.
    styles: Vec<usize>,
    /// Whether each text with a digit is a number, with a point or with a comma in it.
    numbers: [bool; 2],
    /// Whether each of these numbers is an int.
    whole: [bool; 2],
    /// Whether every text is a truth value.
    pub(crate) truths: bool,
    /// The first text with a digit that no type reads as it is.
    example: Option<String>,
    /// The first number with a point in it that a type reads as it is.
    pointed: Option<String>,
    /// The first text that two of the ways read differently.
    twofold: Option<String>,
}

impl Written {
    pub(crate) fn new() -> Self {
        Written {
            styles: (0..STYLES.len()).collect(),
            numbers: [true; 2],
            whole: [true; 2],
            truths: true,
            example: None,
            pointed: None,
            twofold: None,
        }
    }

    /// Takes note of an int, which is a number in either way, and no date.
    pub(crate) fn see_int(&mut self, text: &str) {
        self.truths = self.truths && text::to_bool(text).is_some();
        self.styles.clear();
    }

    /// Takes note of a text. It is `plain` if a type reads it as it is.
    pub(crate) fn see(&mut self, text: &str, plain: bool) {
        self.truths = self.truths && text::to_bool(text).is_some();
        if !has_digit(text) {
            return;
        }
        let example = match plain {
            true if text.contains('.') => Some(&mut self.pointed),
            true => None,
            false => Some(&mut self.example),
        };
        if let Some(example) = example.filter(|example| example.is_none()) {
            *example = Some(text.to_string());
        }
        self.styles
            .retain(|&style| STYLES[style].read(text).is_some());
        let code = !plain && is_code(text);
        for (at, point) in POINTS.into_iter().enumerate() {
            let number = text::parse_number(text, point).and(text::plain_number(text, point));
            self.numbers[at] &= !code && number.is_some();
            self.whole[at] &= number.is_some_and(|number| read::int(&number).is_ok());
        }
        if self.twofold.is_none() && self.reads_differently(text) {
            self.twofold = Some(text.to_string());
        }
    }

    fn reads_differently(&self, text: &str) -> bool {
        if self.numbers == [true; 2] {
            let [point, comma] = POINTS.map(|point| text::parse_number(text, point));
            return point != comma;
        }
        let swapped = self.swapped(self.era());
        swapped.is_some_and(|(first, other)| first.read(text) != other.read(text))
    }

    /// Takes note of what is known of the texts of another file.
    pub(crate) fn join(&mut self, other: &Written) {
        self.styles.retain(|style| other.styles.contains(style));
        for at in 0..POINTS.len() {
            self.numbers[at] &= other.numbers[at];
            self.whole[at] &= other.whole[at];
        }
        self.truths = self.truths && other.truths;
        self.example = self.example.take().or_else(|| other.example.clone());
        self.pointed = self.pointed.take().or_else(|| other.pointed.clone());
        self.twofold = self.twofold.take().or_else(|| other.twofold.clone());
    }

    /// The calendar that the dates are of.
    fn era(&self) -> Era {
        let mut eras = self.styles.iter().map(|&style| STYLES[style].era);
        match eras.any(|era| era == Era::Buddhist) {
            true => Era::Buddhist,
            false => Era::Common,
        }
    }

    fn styles(&self, era: Era) -> impl Iterator<Item = &'static Style> {
        let styles = self.styles.iter().map(|&style| &STYLES[style]);
        styles.filter(move |style| style.era == era)
    }

    /// Two styles that differ in whether the day or the month comes first.
    fn swapped(&self, era: Era) -> Option<(&'static Style, &'static Style)> {
        let first = self.styles(era).next()?;
        let mut others = self.styles(era);
        Some((first, others.find(|other| first.is_swapped(other))?))
    }

    /// Whether the texts are numbers that can be read in one way only.
    pub(crate) fn has_one_mark(&self) -> bool {
        self.numbers[0] != self.numbers[1]
    }

    /// The form of all texts, unless a type reads them as they are, or some of them can be read in
    /// two ways. Where a number may have a point or a comma before its fraction, it has a `comma`
    /// if the file suggests it.
    pub(crate) fn form(&self, comma: bool) -> Option<Form> {
        self.example.as_ref()?;
        let era = self.era();
        if let Some(style) = self.styles(era).next() {
            return match self.swapped(era) {
                Some(_) => None,
                None => Some(Form::Dates(style)),
            };
        }
        let mark = match (self.numbers, &self.twofold) {
            ([true, true], None) if comma => ',',
            ([true, true], None) | ([true, false], _) => '.',
            ([false, true], _) => ',',
            _ => return None,
        };
        self.numbers(mark)
    }

    /// Whether there are texts with a digit that no type reads as they are.
    pub(crate) fn has_example(&self) -> bool {
        self.example.is_some()
    }

    /// Whether there are numbers with a point that a type reads as they are.
    pub(crate) fn has_points(&self) -> bool {
        self.pointed.is_some()
    }

    /// The form of all texts, if they can be numbers with this mark before their fraction.
    pub(crate) fn numbers(&self, mark: char) -> Option<Form> {
        let at = POINTS.iter().position(|point| *point == mark)?;
        let whole = self.whole[at];
        self.numbers[at].then_some(Form::Numbers { mark, whole })
    }

    /// The form of all texts, if they can be dates in this style.
    pub(crate) fn dates(&self, style: &'static Style) -> Option<Form> {
        self.example.as_ref()?;
        let mut styles = self.styles.iter().map(|&style| &STYLES[style]);
        let fits = styles.any(|other| std::ptr::eq(other, style));
        fits.then_some(Form::Dates(style))
    }

    /// Says how the texts of `column` are written, which an option of the call that reads the file
    /// has read.
    pub(crate) fn note_of_form(&self, column: &str, form: Form) -> String {
        let example = self.example.as_ref().or(self.pointed.as_ref());
        let example = example.map_or("", String::as_str);
        let (kind, option, value) = match form {
            Form::Dates(style) if style.pattern.is_of_whole_days() => {
                ("dates", "date_format", style.value(example))
            }
            Form::Dates(style) => ("times", "datetime_format", style.value(example)),
            Form::Numbers { mark, .. } => ("numbers", "decimal", number_shown(example, mark)),
        };
        format!(
            "`{column}` holds {kind} written like {}: `{option}` says how they are read, that one \
             as {value}",
            shortened(example)
        )
    }

    /// What to say of numbers that a type reads as they are, if every point in them may as well
    /// stand between thousands.
    pub(crate) fn note_of_points(&self, column: &str) -> Option<String> {
        let example = self.pointed.as_deref().filter(|_| self.numbers[1])?;
        Some(format!(
            "`{column}` holds numbers that can be read in two ways, such as {}: that one is {}, \
             and with `decimal = \",\"` it is {}",
            shortened(example),
            number_shown(example, '.'),
            number_shown(example, ',')
        ))
    }

    /// Says how the texts of `column` are written and which call reads them. There may be a few
    /// that are not, as `but` says, of which the call makes nulls. Where a number may have a
    /// point or a comma before its fraction, it has a `comma` if the file suggests it.
    pub(crate) fn note(&self, column: &str, but: Option<&str>, comma: bool) -> Option<String> {
        let example = shortened(self.example.as_deref()?);
        let (except, rest) = match but {
            Some(but) => (format!(", but for {but}"), " and makes null of the rest"),
            None => (String::new(), ""),
        };
        let twofold = |kind: &str, read: [(String, String); 2]| {
            let text = shortened(self.twofold.as_deref().unwrap_or(&example));
            let [(call, value), (other, another)] = read;
            format!(
                "`{column}` holds {kind} that can be read in two ways, such as {text}{except}: \
                 {call} reads that one as {value}, and {other} as {another}"
            )
        };
        let era = self.era();
        if let Some(style) = self.styles(era).next() {
            let kind = match style.pattern.is_of_whole_days() {
                true => "dates",
                false => "times",
            };
            if let Some((first, other)) = self.swapped(era) {
                let text = self.twofold.as_deref().unwrap_or(&example);
                let read = |style: &Style| (style.call(column, but.is_some()), style.value(text));
                return Some(twofold(kind, [read(first), read(other)]));
            }
            let call = style.call(column, but.is_some());
            return Some(format!(
                "`{column}` holds {kind} written like {example}{except}: {call} reads them{rest}"
            ));
        }
        let read = |point: char, text: &str| {
            let value = text::parse_number(text, point).unwrap_or(f64::NAN);
            (number_call(column, point), Scalar::Float(value).to_string())
        };
        let mut points = POINTS;
        if comma {
            points.reverse();
        }
        let [first, other] = points;
        match (self.numbers, &self.twofold) {
            ([true, true], Some(text)) => {
                Some(twofold("numbers", [read(first, text), read(other, text)]))
            }
            ([false, false], _) => None,
            (numbers, _) => {
                let fits = |point: char| numbers[usize::from(point == ',')];
                let (call, value) = read(if fits(first) { first } else { other }, &example);
                Some(format!(
                    "`{column}` holds numbers written like {example}{except}: {call} reads that \
                     one as {value}{rest}"
                ))
            }
        }
    }
}

pub(crate) fn has_digit(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The note on a column `x` that holds these texts.
    fn note(texts: &[&str]) -> Option<String> {
        let mut written = Written::new();
        texts.iter().for_each(|text| written.see(text, false));
        written.note("x", None, false)
    }

    #[test]
    fn dates_are_known_by_all_texts_of_a_column() {
        let cases: [(&[&str], &str); 13] = [
            (&["05/01/2025", "31/12/2024"], "parse_date(x, \"%d/%m/%Y\")"),
            (&["1.25.2026", "12.31.2025"], "parse_date(x, \"%m.%d.%Y\")"),
            (&["1-Jun-25", "30-May-24"], "parse_date(x, \"%d-%b-%y\")"),
            (&["13JUN2025"], "parse_date(x, \"%d %b %Y\")"),
            (
                &["1 May 2025", "13 June 2025"],
                "parse_date(x, \"%d %B %Y\")",
            ),
            (&["Jun 1, 2025"], "parse_date(x, \"%b %d, %Y\")"),
            (&["2025/06/13"], "parse_date(x, \"%Y/%m/%d\")"),
            (&["13/06/25"], "parse_date(x, \"%d/%m/%y\")"),
            (
                &["05/01/2569", "29/02/2567"],
                "parse_date(x, \"%d/%m/%Y\", era = \"buddhist\")",
            ),
            (
                &["13/06/2025 14:30"],
                "parse_datetime(x, \"%d/%m/%Y %H:%M\")",
            ),
            (
                &["06/13/2025 2:30 PM"],
                "parse_datetime(x, \"%m/%d/%Y %I:%M %p\")",
            ),
            (
                &["13/06/2025 14:30:15", "13/06/2025 14:30:15.25"],
                "parse_datetime(x, \"%d/%m/%Y %H:%M:%S%.f\")",
            ),
            // The year of a date without an end belongs to no other calendar.
            (&["31/12/2025", "31/12/9999"], "parse_date(x, \"%d/%m/%Y\")"),
        ];
        for (texts, call) in cases {
            let note = note(texts).unwrap_or_default();
            assert!(note.ends_with(&format!(": {call} reads them")), "{note}");
        }
    }

    #[test]
    fn numbers_are_shown_with_what_becomes_of_them() {
        let cases: [(&[&str], &str); 5] = [
            (
                &["12.5%", "3%"],
                "12.5%: parse_number(x) reads that one as 0.125",
            ),
            (
                &["(5.00)", "3.25"],
                "(5.00): parse_number(x) reads that one as -5.0",
            ),
            (
                &["1,234.50"],
                "1,234.50: parse_number(x) reads that one as 1234.5",
            ),
            (
                &["฿1,500", "฿3.50"],
                "฿1,500: parse_number(x) reads that one as 1500.0",
            ),
            (
                &["12,90", "1.234,50"],
                "12,90: parse_number(x, decimal = \",\") reads that one as 12.9",
            ),
        ];
        for (texts, expected) in cases {
            let note = note(texts).unwrap_or_default();
            let expected = format!("`x` holds numbers written like {expected}");
            assert_eq!(note, expected);
        }
    }

    #[test]
    fn what_can_be_read_in_two_ways_is_shown_in_both() {
        assert_eq!(
            note(&["01/01/2025", "02/01/2025"]).unwrap(),
            "`x` holds dates that can be read in two ways, such as 02/01/2025: \
             parse_date(x, \"%d/%m/%Y\") reads that one as 2025-01-02, and \
             parse_date(x, \"%m/%d/%Y\") as 2025-02-01"
        );
        assert_eq!(
            note(&["900 €", "1,234"]).unwrap(),
            "`x` holds numbers that can be read in two ways, such as 1,234: \
             parse_number(x) reads that one as 1234.0, and \
             parse_number(x, decimal = \",\") as 1.234"
        );
    }

    #[test]
    fn codes_are_neither_dates_nor_numbers() {
        for texts in [
            &["007", "012"][..],
            &["+66812345678"],
            &["123456789012345678901"],
            &["1.2.3", "2.10.1"],
            &["A12", "B7"],
            &["12:30"],
            &["31/02/2025"],
            &["05/01/2025", "n/a 5"],
        ] {
            assert_eq!(note(texts), None, "{texts:?}");
        }
    }
}
