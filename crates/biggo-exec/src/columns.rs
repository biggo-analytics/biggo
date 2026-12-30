//! What is known of the columns of a file while its values are looked at, and what they are
//! declared as in the end.

use std::collections::BTreeSet;

use biggo_plan::read::{self, Unread};
use biggo_plan::{ColType, DataType, Field, Name, Quoted, Zone};

use crate::fields::shortened;
use crate::written::{Form, Style, Written, has_digit};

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

/// A text that differs from the others, how many rows have it, and where the first of them is.
#[derive(Clone)]
struct Word {
    text: String,
    rows: usize,
    place: String,
}

/// More different words than this in a column are no slips.
const FEW: usize = 3;

/// Takes note of `rows` more rows with `text`. `false` if it is one more than there is room for.
fn count(words: &mut Vec<Word>, text: &str, rows: usize, place: impl Fn() -> String) -> bool {
    match words.iter().position(|word| word.text == text) {
        Some(known) => words[known].rows += rows,
        None if words.len() == FEW => return false,
        None => words.push(Word {
            text: text.to_string(),
            rows,
            place: place(),
        }),
    }
    true
}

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
    /// The same of the texts with a digit that no type reads as they are.
    others: Vec<Word>,
    many_others: bool,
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
            others: Vec::new(),
            many_others: false,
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
            DataType::Str if has_digit(text) => {
                self.many_others |= !count(&mut self.others, text, 1, place);
            }
            DataType::Str => self.wordy |= !count(&mut self.words, text, 1, place),
            DataType::DateTime => {
                self.zones.extend(offset_of(text));
                self.kind = self.kind.with(Kind::Of(dtype));
            }
            _ => self.kind = self.kind.with(Kind::Of(dtype)),
        }
    }

    /// Takes note of what is known of the column of that name in another file.
    pub(crate) fn join(&mut self, other: &Column) {
        self.kind = self.kind.with(other.kind);
        self.missing |= other.missing;
        self.marks.extend(other.marks.iter().cloned());
        self.rows += other.rows;
        self.wordy |= other.wordy;
        self.many_others |= other.many_others;
        for word in &other.words {
            let place = || word.place.clone();
            self.wordy |= !count(&mut self.words, &word.text, word.rows, place);
        }
        for word in &other.others {
            let place = || word.place.clone();
            self.many_others |= !count(&mut self.others, &word.text, word.rows, place);
        }
        self.written.join(&other.written);
        let compact = self.compact.take().zip(other.compact.clone());
        self.compact = compact.map(|(first, others)| first.or(others));
        self.zones.extend(other.zones.iter().cloned());
    }

    /// Has the places of its words name the file that they are in.
    pub(crate) fn name_places(&mut self, shown: &str) {
        for word in self.words.iter_mut().chain(&mut self.others) {
            word.place = format!("{shown}, {}", word.place);
        }
    }

    /// Whether nothing more is known of it than that it holds text.
    pub(crate) fn is_text(&self) -> bool {
        self.rows > 0 && !self.settle(false, &Forms::default()).known
    }

    /// Whether a type reads every value but the words as it is.
    fn is_plain(&self) -> bool {
        self.others.is_empty() && !matches!(self.kind, Kind::Of(DataType::Str))
    }

    /// How the values are written, if all of them may have one form that no type reads as it is.
    fn formed(&self) -> Option<&Written> {
        (!self.is_plain() && self.words.is_empty()).then_some(&self.written)
    }

    fn settle(&self, comma: bool, forms: &Forms) -> Settled {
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
        if let Some((form, dtype)) = forms.reads(self) {
            return Settled {
                dtype,
                note: Some(self.written.note_of_form(name, form)),
                known: true,
            };
        }
        let dtype = self.kind.dtype();
        let plain = self.is_plain();
        if plain && self.words.is_empty() {
            let day = self.compact.as_ref().and_then(Option::as_ref);
            let day = day.filter(|_| dtype == DataType::Int);
            let note = day.map(|day| {
                format!(
                    "`{name}` holds numbers that look like days: declared as `date`, {day} is {}",
                    compact_day(day).unwrap_or_default()
                )
            });
            let points = || self.written.note_of_points(name).filter(|_| comma);
            return Settled {
                dtype,
                note: note.or_else(points),
                known: self.kind != Kind::Unknown,
            };
        }
        // Some words among many numbers or dates are remarks, or slips.
        let words: usize = self.words.iter().map(|word| word.rows).sum();
        if self.wordy || words * 3 > self.rows || (plain && self.kind == Kind::Unknown) {
            return text(None);
        }
        let but = |words: &[Word]| {
            let shown = words.iter();
            let shown =
                shown.map(|word| format!("{} in {}", Quoted(&shortened(&word.text)), word.place));
            (!words.is_empty()).then(|| shown.collect::<Vec<_>>().join(" and "))
        };
        if !plain && let Some(note) = self.written.note(name, but(&self.words).as_deref(), comma) {
            return text(Some(note));
        }
        // So are a few texts with a digit, such as a day that no month has, but not where nearly
        // every value would be such a text: those are codes.
        let others: usize = self.others.iter().map(|word| word.rows).sum();
        let of_a_type = !matches!(self.kind, Kind::Unknown | Kind::Of(DataType::Str));
        if !of_a_type || self.many_others || (others > 0 && (others + words) * 3 > self.rows) {
            return text(None);
        }
        let zone = self.zones.first();
        let zone = zone.map_or(String::new(), |zone| format!(", {}", Quoted(zone)));
        let odd = [&self.others[..], &self.words].concat();
        text(but(&odd).map(|but| {
            format!(
                "`{name}` is {} but for {but}: try_to_{}({}{zone}) makes null of that",
                dtype.with_article(),
                dtype.name(),
                Name(name)
            )
        }))
    }
}

/// The forms of dates and numbers that the call which reads a file names. There is one of each for
/// all columns.
#[derive(Debug, Default)]
pub(crate) struct Forms {
    pub(crate) date: Option<&'static Style>,
    pub(crate) datetime: Option<&'static Style>,
    pub(crate) decimal: Option<char>,
}

impl Forms {
    /// The forms that the columns show. A file writes its dates and its numbers in one way, so a
    /// column that can be read in one way only decides for the others.
    fn of(columns: &[Column], comma: bool) -> Forms {
        let plain = |dtype: DataType| {
            let columns = columns.iter();
            columns.filter(move |column| column.is_plain() && column.kind == Kind::Of(dtype))
        };
        let mut formed: Vec<&Written> = columns.iter().filter_map(Column::formed).collect();
        formed.sort_by_key(|written| !written.has_one_mark());
        let mut forms = Forms::default();
        for form in formed.iter().filter_map(|written| written.form(comma)) {
            match form {
                Form::Dates(style) => {
                    let known = [forms.date, forms.datetime];
                    let one_era = known.iter().flatten().all(|known| known.era == style.era);
                    let (known, dtype) = match style.pattern.is_of_whole_days() {
                        true => (&mut forms.date, DataType::Date),
                        false => (&mut forms.datetime, DataType::DateTime),
                    };
                    // Dates that are read as they are would not be any more.
                    if known.is_none() && one_era && plain(dtype).next().is_none() {
                        *known = Some(style);
                    }
                }
                Form::Numbers { mark, .. } => {
                    // With a comma before fractions, a point stands between thousands.
                    let fits = |column: &Column| column.written.numbers(mark).is_some();
                    let fits = mark == '.' || plain(DataType::Float).all(fits);
                    if forms.decimal.is_none() && fits {
                        forms.decimal = Some(mark);
                    }
                }
            }
        }
        forms
    }

    /// Which of the forms the values of a column have, and the type that they are read as. `None`
    /// if they are read as they are, or not at all.
    fn reads(&self, column: &Column) -> Option<(Form, DataType)> {
        let numbers = |written: &Written| match written.numbers(self.decimal?)? {
            form @ Form::Numbers { whole: true, .. } => Some((form, DataType::Int)),
            form => Some((form, DataType::Float)),
        };
        let Some(written) = column.formed() else {
            let points = column.words.is_empty() && column.written.has_points();
            let other = points && column.kind == Kind::Of(DataType::Float);
            return numbers(&column.written).filter(|_| other && self.decimal == Some(','));
        };
        let dates = |style: Option<&'static Style>, dtype: DataType| {
            let form = style.and_then(|style| written.dates(style));
            form.map(|form| (form, dtype))
        };
        let days = dates(self.date, DataType::Date);
        days.or_else(|| dates(self.datetime, DataType::DateTime))
            .or_else(|| written.has_example().then(|| numbers(written)).flatten())
    }
}

/// The columns of a file, or of several, as they are declared.
#[derive(Default)]
pub(crate) struct Declared {
    pub(crate) fields: Vec<Field>,
    /// The texts that stand for a missing value.
    pub(crate) nulls: Vec<String>,
    pub(crate) forms: Forms,
}

/// Declares the columns, with notes on those that cannot be, and on those of which there is
/// more to say: a row type cannot have a column without a name, or two of one name. `nulls` are
/// the texts that are known to stand for a missing value. `forms` says whether the call that
/// reads the file can name the forms of dates and numbers.
pub(crate) fn declare(
    columns: &[Column],
    comma: bool,
    nulls: &[String],
    forms: bool,
    notes: &mut Vec<String>,
) -> Declared {
    let forms = match forms {
        true => Forms::of(columns, comma),
        false => Forms::default(),
    };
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
            let mut settled = column.settle(comma, &forms);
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
        forms,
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
        let declared = declare(columns, false, &[], false, &mut notes);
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

    /// The types of columns with these texts, and the forms that a call names for them.
    fn formed(columns: &[Column], comma: bool) -> (Vec<String>, String) {
        let declared = declare(columns, comma, &[], true, &mut Vec::new());
        let types = declared.fields.iter().map(|field| field.ty.to_string());
        let form = |style: Option<&'static Style>| style.map_or("-", |style| style.pattern.text());
        let Forms {
            date,
            datetime,
            decimal,
        } = &declared.forms;
        let decimal = decimal.unwrap_or('-');
        let forms = format!("{} {} {decimal}", form(*date), form(*datetime));
        (types.collect(), forms)
    }

    #[test]
    fn a_file_writes_its_dates_and_its_numbers_in_one_way() {
        let day = column("day", &["31/12/2025", "13/06/2025"]);
        let due = column("due", &["01/02/2025", "03/04/2025"]);
        let iso = column("iso", &["2025-12-31"]);
        let at = column("at", &["31/12/2025 10:30"]);
        let thai = column("thai", &["31/12/2568"]);
        let price = column("price", &["1,234.50", "3"]);
        let count = column("count", &["1,000", "20"]);
        let euro = column("euro", &["1.234,50", "3"]);
        let share = column("share", &["12%", "7%"]);
        let plain = column("plain", &["1.5", "2"]);

        // A column that can be read in two ways follows one that cannot.
        let columns = [due.clone(), day.clone(), at.clone()];
        let (types, forms) = formed(&columns, false);
        assert_eq!(types, ["date", "date", "datetime"]);
        assert_eq!(forms, "%d/%m/%Y %d/%m/%Y %H:%M -");
        let (types, forms) = formed(&[count.clone(), price.clone()], false);
        assert_eq!(types, ["int", "float"]);
        assert_eq!(forms, "- - .");
        let (types, forms) = formed(&[count.clone(), share.clone(), euro.clone()], false);
        assert_eq!(types, ["float", "float", "float"]);
        assert_eq!(forms, "- - ,");
        // On its own it stays text.
        assert_eq!(formed(&[due, count], false).0, ["string", "string"]);

        // What is read as it is has to stay so.
        let (types, forms) = formed(&[iso, day.clone()], false);
        assert_eq!(types, ["date", "string"]);
        assert_eq!(forms, "- - -");
        let (types, forms) = formed(&[plain.clone(), euro], false);
        assert_eq!(types, ["float", "string"]);
        assert_eq!(forms, "- - -");
        assert_eq!(formed(&[plain, price], false).0, ["float", "float"]);
        // A point that a type takes for the one before a fraction may be none.
        let grouped = column("grouped", &["1.200", "7", "12.000"]);
        let mixed = column("mixed", &["1.234,50", "0,5"]);
        let (types, forms) = formed(&[grouped.clone(), mixed.clone()], true);
        assert_eq!(types, ["int", "float"]);
        assert_eq!(forms, "- - ,");
        let notes = |columns: &[Column], comma| {
            let mut notes = Vec::new();
            declare(columns, comma, &[], true, &mut notes);
            notes
        };
        assert_eq!(
            notes(&[grouped.clone(), mixed], true)[0],
            "`grouped` holds numbers written like 1.200: `decimal` says how they are read, that \
             one as 1200"
        );
        assert_eq!(
            notes(std::slice::from_ref(&grouped), true),
            [
                "`grouped` holds numbers that can be read in two ways, such as 1.200: that one is \
              1.2, and with `decimal = \",\"` it is 1200"
            ]
        );
        assert!(notes(&[grouped], false).is_empty());
        // There is one calendar for all of the file.
        let (types, forms) = formed(&[thai, day], false);
        assert_eq!(types, ["date", "string"]);
        assert_eq!(forms, "%d/%m/%Y - -");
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
            column("on", &["2025-06-13", "2025-02-30", "2025-06-15"]),
            column("room", &["101", "102", "102b", "2a"]),
            column("part", &["7", "8", "9", "9", "10-1", "TBD", "11", "12"]),
        ];
        let (types, nulls, notes) = declared(&columns);
        assert_eq!(
            types,
            [
                "string", "string", "string", "string", "string", "int", "string", "string",
                "string"
            ]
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
                "`on` is a date but for \"2025-02-30\" in line 3: try_to_date(on) makes null of that",
                "`part` is an int but for \"10-1\" in line 6 and \"TBD\" in line 7: \
                 try_to_int(part) makes null of that",
            ]
        );
    }
}
