//! What is known of the columns of a file while its values are looked at, and what they are
//! declared as in the end.

use std::collections::BTreeSet;

use biggo_plan::read::{self, Unread};
use biggo_plan::{ColType, DataType, Field, Name, Quoted, Zone};

use crate::fields::shortened;
use crate::written::{Written, has_digit};

/// The texts that people and programs often write for a missing value.
const MARKS: [&str; 17] = [
    "NA", "N/A", "n/a", "n.a.", "#N/A", "NULL", "null", "Null", "None", "none", "nil", "-", "--",
    "–", "—", "?", "\\N",
];

/// What the values of a column seen so far can all be read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// No value yet.
    Unknown,
    Of(DataType),
}

impl Kind {
    /// What values of both kinds can be read as.
    pub(crate) fn with(self, other: Kind) -> Kind {
        use DataType::{Date, DateTime, Decimal, Float, Int, Str};
        match (self, other) {
            (Kind::Unknown, kind) | (kind, Kind::Unknown) => kind,
            (Kind::Of(a), Kind::Of(b)) => Kind::Of(match (a, b) {
                _ if a == b => a,
                (Int | Decimal, Float) | (Float, Int | Decimal) => Float,
                (Int, Decimal) | (Decimal, Int) => Decimal,
                (Date, DateTime) | (DateTime, Date) => DateTime,
                _ => Str,
            }),
        }
    }

    pub(crate) fn dtype(self) -> DataType {
        match self {
            Kind::Unknown => DataType::Str,
            Kind::Of(dtype) => dtype,
        }
    }
}

/// What a text of a file can be read as. A number that starts with a zero, as a postal code
/// or a telephone number does, stays text: as a number it would lose the zero. So does one
/// with a plus and as many digits as a telephone number.
pub(crate) fn kind_of(text: &str) -> DataType {
    let text = text.trim();
    if text.eq_ignore_ascii_case("true") || text.eq_ignore_ascii_case("false") {
        return DataType::Bool;
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let whole = unsigned.split(['.', 'e', 'E']).next().unwrap_or("");
    let code =
        (whole.len() > 1 && whole.starts_with('0')) || (text.starts_with('+') && whole.len() > 6);
    if !unsigned.is_empty() && unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
        return match text.parse::<i64>() {
            Ok(_) if !code => DataType::Int,
            _ => DataType::Str,
        };
    }
    let numeric =
        |byte: u8| byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E');
    let number = unsigned.starts_with(|first: char| first.is_ascii_digit() || first == '.')
        && text.bytes().all(numeric)
        && text.parse::<f64>().is_ok();
    if (number && !code) || matches!(text, "NaN" | "inf" | "-inf") {
        return DataType::Float;
    }
    match read::datetime(text, None) {
        Ok(_) if text.contains(':') => DataType::DateTime,
        Ok(_) => DataType::Date,
        // A time with an offset is a datetime once a zone is named.
        Err(Unread::Offset) => DataType::DateTime,
        Err(_) => DataType::Str,
    }
}

/// The zone that the offset at the end of a time names: `UTC` or as in `+07:00`. `None` if
/// the time has no offset.
fn offset_of(text: &str) -> Option<String> {
    if read::datetime(text, None) != Err(Unread::Offset) {
        return None;
    }
    let text = text.split('[').next().unwrap_or(text).trim_end();
    // The sign of an offset stands after the time, whose parts have colons between them.
    let clock = text.find(':')?;
    let sign = text[clock..].rfind(['+', '-']);
    let zone = sign.and_then(|sign| Zone::named(&text[clock + sign..]).ok());
    Some(match zone.map(|zone| zone.to_string()) {
        Some(zone) if zone != "+00:00" => zone,
        _ => "UTC".to_string(),
    })
}

/// The day that eight digits such as 20260131 name, if it is one of these times.
fn compact_day(text: &str) -> Option<String> {
    let likely = text.len() == 8 && matches!(text.as_bytes(), [b'1', b'9', ..] | [b'2', b'0', ..]);
    let day = likely.then(|| read::date(text, None).ok()).flatten()?;
    Some(biggo_plan::Scalar::Date(day).to_string())
}

/// A text without a digit, how many rows have it, and where the first of them is.
#[derive(Clone)]
struct Word {
    text: String,
    rows: usize,
    place: String,
}

/// More different words than this in a column are no slips.
const FEW: usize = 3;

/// What is known of one column while its values are looked at.
#[derive(Clone)]
pub(crate) struct Column {
    pub(crate) name: String,
    /// What the values can be read as that a type reads as they are.
    pub(crate) kind: Kind,
    pub(crate) missing: bool,
    /// Whether a reader of the file can be told which texts stand for a missing value.
    nullable: bool,
    /// The texts of the column that seem to.
    marks: BTreeSet<String>,
    /// How many values there are besides.
    rows: usize,
    /// The first few of the texts without a digit.
    words: Vec<Word>,
    /// Whether there are more of them.
    wordy: bool,
    /// Whether a text with a digit is there that no type reads as it is.
    other: bool,
    written: Written,
    /// Whether every value is a day written as in 20260131, and the first.
    compact: Option<Option<String>>,
    /// The zones of the offsets that times come with.
    pub(crate) zones: BTreeSet<String>,
}

/// What a column is declared as.
struct Settled {
    dtype: DataType,
    /// What its reader should know, such as the call that reads its texts.
    note: Option<String>,
    /// Whether it is more than texts that could be anything.
    known: bool,
}

impl Column {
    /// A column of a file whose reader takes `nulls`, or does not.
    pub(crate) fn new(name: String, nullable: bool) -> Self {
        Column {
            name,
            kind: Kind::Unknown,
            missing: false,
            nullable,
            marks: BTreeSet::new(),
            rows: 0,
            words: Vec::new(),
            wordy: false,
            other: false,
            written: Written::new(),
            compact: Some(None),
            zones: BTreeSet::new(),
        }
    }

    /// Takes note of a value that is not text.
    pub(crate) fn see_kind(&mut self, dtype: DataType) {
        self.rows += 1;
        self.kind = self.kind.with(Kind::Of(dtype));
    }

    /// Takes note of a value, which can be read as `dtype`. `place` says where it is.
    pub(crate) fn see(&mut self, text: &str, dtype: DataType, place: impl Fn() -> String) {
        if self.nullable && dtype == DataType::Str && MARKS.contains(&text) {
            if !self.marks.contains(text) {
                self.marks.insert(text.to_string());
            }
            return;
        }
        self.rows += 1;
        if let Some(first) = &mut self.compact {
            match compact_day(text) {
                Some(_) if first.is_some() => {}
                Some(_) => *first = Some(text.to_string()),
                None => self.compact = None,
            }
        }
        match dtype {
            DataType::Int => self.written.see_int(text),
            _ => self.written.see(text, kind_of(text) != DataType::Str),
        }
        match dtype {
            DataType::Str if has_digit(text) => self.other = true,
            DataType::Str => self.word(text, 1, place),
            DataType::DateTime => {
                self.zones.extend(offset_of(text));
                self.kind = self.kind.with(Kind::Of(dtype));
            }
            _ => self.kind = self.kind.with(Kind::Of(dtype)),
        }
    }

    fn word(&mut self, text: &str, rows: usize, place: impl Fn() -> String) {
        match self.words.iter().position(|word| word.text == text) {
            Some(known) => self.words[known].rows += rows,
            None if self.words.len() == FEW => self.wordy = true,
            None => self.words.push(Word {
                text: text.to_string(),
                rows,
                place: place(),
            }),
        }
    }

    /// Takes note of what is known of the column of that name in another file.
    pub(crate) fn join(&mut self, other: &Column) {
        self.kind = self.kind.with(other.kind);
        self.missing |= other.missing;
        self.marks.extend(other.marks.iter().cloned());
        self.rows += other.rows;
        for word in &other.words {
            self.word(&word.text, word.rows, || word.place.clone());
        }
        self.wordy |= other.wordy;
        self.other |= other.other;
        self.written.join(&other.written);
        let compact = self.compact.take().zip(other.compact.clone());
        self.compact = compact.map(|(first, others)| first.or(others));
        self.zones.extend(other.zones.iter().cloned());
    }

    /// Has the places of its words name the file that they are in.
    pub(crate) fn name_places(&mut self, shown: &str) {
        for word in &mut self.words {
            word.place = format!("{shown}, {}", word.place);
        }
    }

    /// Whether nothing more is known of it than that it holds text.
    pub(crate) fn is_text(&self) -> bool {
        self.rows > 0 && !self.settle(false).known
    }

    fn settle(&self, comma: bool) -> Settled {
        let name = &self.name;
        let text = |note: Option<String>| Settled {
            dtype: DataType::Str,
            known: note.is_some(),
            note,
        };
        if let Some(first) = self.words.first().filter(|_| self.written.truths) {
            return text(Some(format!(
                "`{name}` holds truth values written like {}: to_bool({}) reads them",
                first.text,
                Name(name)
            )));
        }
        let dtype = self.kind.dtype();
        // Whether a type reads every value but the words.
        let plain = !self.other && !matches!(self.kind, Kind::Of(DataType::Str));
        if plain && self.words.is_empty() {
            let day = self.compact.as_ref().and_then(Option::as_ref);
            let day = day.filter(|_| dtype == DataType::Int);
            let note = day.map(|day| {
                format!(
                    "`{name}` holds numbers that look like days: declared as `date`, {day} is {}",
                    compact_day(day).unwrap_or_default()
                )
            });
            return Settled {
                dtype,
                note,
                known: self.kind != Kind::Unknown,
            };
        }
        // Some words among many numbers or dates are remarks, or slips.
        let words: usize = self.words.iter().map(|word| word.rows).sum();
        if self.wordy || words * 3 > self.rows || (plain && self.kind == Kind::Unknown) {
            return text(None);
        }
        let shown: Vec<String> = self
            .words
            .iter()
            .map(|word| format!("{} in {}", Quoted(&shortened(&word.text)), word.place))
            .collect();
        let but = (!shown.is_empty()).then(|| shown.join(" and "));
        if !plain {
            return text(self.written.note(name, but.as_deref(), comma));
        }
        let zone = self.zones.first();
        let zone = zone.map_or(String::new(), |zone| format!(", {}", Quoted(zone)));
        text(but.map(|but| {
            format!(
                "`{name}` is {} but for {but}: try_to_{}({}{zone}) makes null of that",
                dtype.with_article(),
                dtype.name(),
                Name(name)
            )
        }))
    }
}

/// The columns of a file, or of several, as they are declared.
#[derive(Default)]
pub(crate) struct Declared {
    pub(crate) fields: Vec<Field>,
    /// The texts that stand for a missing value.
    pub(crate) nulls: Vec<String>,
}

/// Declares the columns, with notes on those that cannot be, and on those of which there is
/// more to say: a row type cannot have a column without a name, or two of one name. `nulls` are
/// the texts that are known to stand for a missing value.
pub(crate) fn declare(
    columns: &[Column],
    comma: bool,
    nulls: &[String],
    notes: &mut Vec<String>,
) -> Declared {
    let mut kept: Vec<(&Column, Settled)> = Vec::new();
    for (index, column) in columns.iter().enumerate() {
        if column.name.is_empty() {
            notes.push(format!("column {} has no name, and is left out", index + 1));
        } else if kept.iter().any(|(other, _)| other.name == column.name) {
            notes.push(format!(
                "column {} is the second named `{}`, and is left out",
                index + 1,
                column.name
            ));
        } else {
            let mut settled = column.settle(comma);
            notes.extend(settled.note.take());
            kept.push((column, settled));
        }
    }
    let marks = |known: bool| {
        let columns = kept
            .iter()
            .filter(move |(_, settled)| settled.known == known);
        columns.map(|(column, _)| *column)
    };
    let has = |mark: &str| marks(true).any(|column| column.marks.contains(mark));
    let found: Vec<&str> = MARKS.into_iter().filter(|mark| has(mark)).collect();
    if !found.is_empty() {
        let shown: Vec<String> = found.iter().map(|mark| Quoted(mark).to_string()).collect();
        let marked = |column: &&Column| found.iter().any(|mark| column.marks.contains(*mark));
        let too: Vec<String> = marks(false)
            .filter(marked)
            .map(|column| format!("`{}`", column.name))
            .collect();
        let (seems, names) = match found.len() {
            1 => ("seems to stand for a missing value", "it"),
            _ => ("seem to stand for missing values", "them"),
        };
        let too = match too.is_empty() {
            true => String::new(),
            false => format!("; that makes null of {names} in {} too", too.join(", ")),
        };
        notes.push(format!(
            "{} {seems}, and `nulls` names {names}{too}",
            shown.join(" and ")
        ));
    }
    let known = nulls.iter().cloned();
    let nulls: Vec<String> = known.chain(found.iter().map(|&mark| mark.into())).collect();
    let fields = kept.iter().map(|(column, settled)| {
        let empty = column.missing || column.kind == Kind::Unknown && column.rows == 0;
        let marked = nulls.iter().any(|null| column.marks.contains(null));
        let ty = ColType::new(settled.dtype, empty || marked);
        Field::new(column.name.as_str(), ty)
    });
    Declared {
        fields: fields.collect(),
        nulls,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_read_as_the_narrowest_type_that_holds_it() {
        use DataType::{Bool, Date, DateTime, Float, Int, Str};
        let kinds = [
            ("12", Int),
            ("-7", Int),
            ("+5", Int),
            (" 5", Int),
            ("0", Int),
            ("1.5", Float),
            ("-0.25", Float),
            ("1e6", Float),
            (".5", Float),
            ("NaN", Float),
            ("true", Bool),
            ("FALSE", Bool),
            ("2026-01-31", Date),
            ("2026-01-31T08:30:00", DateTime),
            ("2026-01-31 08:30:00.25", DateTime),
            // Numbers that would lose a zero or a plus, or do not fit, and dates that do not
            // exist.
            ("007", Str),
            ("0812345678", Str),
            ("+66812345678", Str),
            ("00.5", Str),
            ("123456789012345678901", Str),
            ("2026-02-30", Str),
            ("2026-01-31T25:00:00", Str),
            ("31/01/2026", Str),
            ("1,000", Str),
            ("-", Str),
            ("e5", Str),
            ("north", Str),
        ];
        for (text, kind) in kinds {
            assert_eq!(kind_of(text), kind, "{text}");
        }
    }

    #[test]
    fn kinds_widen_as_values_are_seen() {
        use DataType::{Bool, Date, DateTime, Decimal, Float, Int, Str};
        let with = |a, b| Kind::Of(a).with(Kind::Of(b)).dtype();
        assert_eq!(Kind::Unknown.with(Kind::Of(Int)), Kind::Of(Int));
        assert_eq!(with(Int, Float), Float);
        assert_eq!(with(Decimal, Int), Decimal);
        assert_eq!(with(Date, DateTime), DateTime);
        assert_eq!(with(Int, Date), Str);
        assert_eq!(with(Bool, Int), Str);
    }

    fn column(name: &str, texts: &[&str]) -> Column {
        let mut column = Column::new(name.to_string(), true);
        for (index, text) in texts.iter().enumerate() {
            column.see(text, kind_of(text), || format!("line {}", index + 2));
        }
        column
    }

    /// The types of columns with these texts, the texts for null, and the notes.
    fn declared(columns: &[Column]) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut notes = Vec::new();
        let declared = declare(columns, false, &[], &mut notes);
        let types = declared.fields.iter().map(|field| field.ty.to_string());
        (types.collect(), declared.nulls, notes)
    }

    #[test]
    fn the_marks_of_missing_values_hide_no_type() {
        let columns = [
            column("qty", &["5", "N/A", "7"]),
            column("day", &["-", "31/12/2025", "13/06/2025"]),
            column("name", &["Ann", "-", "Bo"]),
            column("country", &["TH", "NA", "SG"]),
        ];
        let (types, nulls, notes) = declared(&columns);
        assert_eq!(types, ["int?", "string?", "string?", "string"]);
        // `NA` is a country, for all that is known.
        assert_eq!(nulls, ["N/A", "-"]);
        assert_eq!(
            notes,
            [
                "`day` holds dates written like 31/12/2025: \
                 parse_date(day, \"%d/%m/%Y\") reads them",
                "\"N/A\" and \"-\" seem to stand for missing values, and `nulls` names them; \
                 that makes null of them in `name` too",
            ]
        );
    }

    #[test]
    fn a_word_among_numbers_is_named() {
        let columns = [
            column("qty", &["5", "7", "TBD", "8"]),
            column("due", &["13/06/2025", "14/06/2025", "soon"]),
            column("code", &["5", "A7", "TBD"]),
            column("size", &["S", "M", "7"]),
            column("paid", &["Yes", "no", "YES"]),
            column("day", &["20250613", "20250614"]),
        ];
        let (types, nulls, notes) = declared(&columns);
        assert_eq!(
            types,
            ["string", "string", "string", "string", "string", "int"]
        );
        assert!(nulls.is_empty());
        assert_eq!(
            notes,
            [
                "`qty` is an int but for \"TBD\" in line 4: try_to_int(qty) makes null of that",
                "`due` holds dates written like 13/06/2025, but for \"soon\" in line 4: \
                 try_parse_date(due, \"%d/%m/%Y\") reads them and makes null of the rest",
                "`paid` holds truth values written like Yes: to_bool(paid) reads them",
                "`day` holds numbers that look like days: \
                 declared as `date`, 20250613 is 2025-06-13",
            ]
        );
    }
}
