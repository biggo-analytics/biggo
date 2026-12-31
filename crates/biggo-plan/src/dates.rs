//! Calendar functions on single values. A date is a number of days since 1970-01-01, and a
//! datetime a number of microseconds since the start of that day. The engine and the virtual
//! machine both compute with these, so a function gives the same answer on a column as on a
//! value.

use std::fmt::Write;

use biggo_syntax::ast::Date;
use chrono::format::{Fixed, Item, Numeric, Pad, Parsed, StrftimeItems};
use chrono::{Datelike, Months, NaiveDate, NaiveDateTime, NaiveTime, Timelike};

use crate::Quoted;

/// Microseconds in a day.
pub const DAY: i64 = 86_400_000_000;
const SECOND: i64 = 1_000_000;

/// What the year 1 of the common era is in the Buddhist era, which Thai dates are written in.
const BUDDHIST: i64 = 543;

/// The century of a year of the Buddhist era that is written with two digits: 69 is 2569.
const BUDDHIST_CENTURY: i32 = 2500;

/// The message for a result that no date can hold.
pub const OUT_OF_RANGE: &str = "the date is out of range";

/// The names of the months, January first.
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const THAI_MONTHS: [&str; 12] = [
    "มกราคม",
    "กุมภาพันธ์",
    "มีนาคม",
    "เมษายน",
    "พฤษภาคม",
    "มิถุนายน",
    "กรกฎาคม",
    "สิงหาคม",
    "กันยายน",
    "ตุลาคม",
    "พฤศจิกายน",
    "ธันวาคม",
];
const THAI_SHORT_MONTHS: [&str; 12] = [
    "ม.ค.",
    "ก.พ.",
    "มี.ค.",
    "เม.ย.",
    "พ.ค.",
    "มิ.ย.",
    "ก.ค.",
    "ส.ค.",
    "ก.ย.",
    "ต.ค.",
    "พ.ย.",
    "ธ.ค.",
];
const THAI_WEEKDAYS: [&str; 7] = [
    "วันจันทร์",
    "วันอังคาร",
    "วันพุธ",
    "วันพฤหัสบดี",
    "วันศุกร์",
    "วันเสาร์",
    "วันอาทิตย์",
];
const THAI_SHORT_WEEKDAYS: [&str; 7] = ["จ.", "อ.", "พ.", "พฤ.", "ศ.", "ส.", "อา."];

/// The names of the days of the week, Monday first.
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

fn calendar(days: i32) -> Option<NaiveDate> {
    // The library counts days from the year 1; a date column holds the years 0 to 9999.
    Date::from_days(days)?;
    NaiveDate::from_num_days_from_ce_opt(days.checked_add(719_163)?)
}

fn day_number(date: NaiveDate) -> Option<i32> {
    let days = date.num_days_from_ce().checked_sub(719_163)?;
    Date::from_days(days).map(|_| days)
}

/// The day a moment falls on, and how far into that day it is.
pub fn split(micros: i64) -> (i64, i64) {
    (micros.div_euclid(DAY), micros.rem_euclid(DAY))
}

/// The day of a datetime, if it is one a date can hold.
pub fn day_of(micros: i64) -> Option<i32> {
    i32::try_from(split(micros).0).ok()
}

/// 1 for Monday to 7 for Sunday.
pub fn weekday(days: i32) -> i64 {
    // 1970-01-01 was a Thursday.
    (i64::from(days) + 3).rem_euclid(7) + 1
}

/// The number of the ISO week: weeks start on Monday, and week 1 has the first Thursday.
pub fn week(days: i32) -> Option<i64> {
    Some(i64::from(calendar(days)?.iso_week().week()))
}

pub fn quarter(days: i32) -> Option<i64> {
    Some(i64::from((calendar(days)?.month() - 1) / 3 + 1))
}

pub fn day_of_year(days: i32) -> Option<i64> {
    Some(i64::from(calendar(days)?.ordinal()))
}

pub fn month_name(days: i32) -> Option<&'static str> {
    Some(MONTHS[calendar(days)?.month0() as usize])
}

pub fn day_name(days: i32) -> &'static str {
    WEEKDAYS[(weekday(days) - 1) as usize]
}

/// The year of the Buddhist era, which is 543 years ahead.
pub fn buddhist_year(days: i32) -> Option<i64> {
    Some(i64::from(calendar(days)?.year()) + BUDDHIST)
}

/// The fiscal year a date belongs to, named for the calendar year it ends in, when fiscal
/// years start on the first day of `first_month`.
pub fn fiscal_year(days: i32, first_month: i64) -> Result<i64, String> {
    if !(1..=12).contains(&first_month) {
        return Err(format!(
            "the first month of a fiscal year is 1 to 12, not {first_month}"
        ));
    }
    let date = calendar(days).ok_or(OUT_OF_RANGE)?;
    let later = first_month > 1 && i64::from(date.month()) >= first_month;
    Ok(i64::from(date.year()) + i64::from(later))
}

/// The Monday on or before a date.
pub fn start_of_week(days: i32) -> Option<i32> {
    let start = days.checked_sub((weekday(days) - 1) as i32)?;
    Date::from_days(start).map(|_| start)
}

pub fn start_of_month(days: i32) -> Option<i32> {
    day_number(calendar(days)?.with_day(1)?)
}

pub fn start_of_quarter(days: i32) -> Option<i32> {
    let date = calendar(days)?;
    let month = (date.month() - 1) / 3 * 3 + 1;
    day_number(NaiveDate::from_ymd_opt(date.year(), month, 1)?)
}

pub fn start_of_year(days: i32) -> Option<i32> {
    day_number(NaiveDate::from_ymd_opt(calendar(days)?.year(), 1, 1)?)
}

pub fn end_of_month(days: i32) -> Option<i32> {
    let first = calendar(days)?.with_day(1)?;
    day_number(first.checked_add_months(Months::new(1))?.pred_opt()?)
}

pub fn add_days(days: i32, count: i64) -> Option<i32> {
    let moved = i32::try_from(i64::from(days).checked_add(count)?).ok()?;
    Date::from_days(moved).map(|_| moved)
}

/// The date `count` months later, or earlier when negative. A day that the month does not
/// have becomes its last day.
pub fn add_months(days: i32, count: i64) -> Option<i32> {
    let date = calendar(days)?;
    let months = Months::new(u32::try_from(count.unsigned_abs()).ok()?);
    let moved = match count < 0 {
        true => date.checked_sub_months(months)?,
        false => date.checked_add_months(months)?,
    };
    day_number(moved)
}

/// Applies a function of dates to a datetime, keeping its time of day.
pub fn on_day(micros: i64, f: impl FnOnce(i32) -> Option<i32>) -> Option<i64> {
    let (day, time) = split(micros);
    let moved = f(i32::try_from(day).ok()?)?;
    i64::from(moved).checked_mul(DAY)?.checked_add(time)
}

/// The whole days from one moment to another, negative when the second is the earlier.
pub fn days_between(from: i64, to: i64) -> Option<i64> {
    Some(to.checked_sub(from)? / DAY)
}

/// The whole months from one moment to another: a month is complete when the same day of
/// the month and time of day come round again.
pub fn months_between(from: i64, to: i64) -> Option<i64> {
    if to < from {
        return months_between(to, from).map(|months| -months);
    }
    let (start_day, start_time) = split(from);
    let (end_day, end_time) = split(to);
    let start = calendar(i32::try_from(start_day).ok()?)?;
    let end = calendar(i32::try_from(end_day).ok()?)?;
    let months = i64::from(end.year() - start.year()) * 12 + i64::from(end.month())
        - i64::from(start.month());
    // The last month does not count until its day and time are reached. A start on a day
    // that the end month lacks is reached on that month's last day.
    let last_day = end_of_month(end_day as i32).and_then(calendar)?.day();
    let due = start.day().min(last_day);
    let reached = (end.day(), end_time) >= (due, start_time);
    Some(months - i64::from(!reached))
}

pub fn make_date(year: i64, month: i64, day: i64) -> Option<i32> {
    let date = NaiveDate::from_ymd_opt(
        i32::try_from(year).ok()?,
        u32::try_from(month).ok()?,
        u32::try_from(day).ok()?,
    )?;
    day_number(date)
}

pub fn make_datetime(parts: [i64; 6]) -> Option<i64> {
    let [year, month, day, hour, minute, second] = parts;
    let days = make_date(year, month, day)?;
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }
    Some(i64::from(days) * DAY + (hour * 3600 + minute * 60 + second) * SECOND)
}

/// The start of the interval of `size` microseconds that a moment falls in, where intervals
/// are counted from 1970-01-01T00:00:00.
pub fn time_bucket(micros: i64, size: i64) -> Result<i64, String> {
    match size > 0 {
        true => Ok(micros - micros.rem_euclid(size)),
        false => Err("the size of a time bucket must be more than zero".into()),
    }
}

/// How far apart the days, or the moments, of a range are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Every {
    Micros(i64),
    Months(i64),
}

/// The most days or moments that a range has.
const MOST: usize = 10_000_000;

impl Every {
    pub fn named(unit: &str) -> Result<Every, String> {
        Ok(match unit {
            "second" => Every::Micros(SECOND),
            "minute" => Every::Micros(60 * SECOND),
            "hour" => Every::Micros(3600 * SECOND),
            "day" => Every::Micros(DAY),
            "week" => Every::Micros(7 * DAY),
            "month" => Every::Months(1),
            "quarter" => Every::Months(3),
            "year" => Every::Months(12),
            _ => {
                return Err(format!(
                    "`every` is \"day\", \"week\", \"month\", \"quarter\", \"year\", \"hour\", \
                     \"minute\", \"second\", or a duration such as `days(10)`, not {}",
                    Quoted(unit)
                ));
            }
        })
    }

    /// The moments from `first` to `last`, both of them included. For a range of days,
    /// `whole_days`, they have to be whole days apart.
    pub fn range(self, first: i64, last: i64, whole_days: bool) -> Result<Vec<i64>, String> {
        let step = match self {
            Every::Months(months) => {
                // From the first each time, so that the day after 28 February is 31 March.
                let steps = (0..).map(|step: i64| {
                    on_day(first, |day| add_months(day, step.checked_mul(months)?))
                });
                let moments = steps.map_while(|moment| moment.filter(|moment| *moment <= last));
                return Ok(moments.take(MOST).collect());
            }
            Every::Micros(step) if step <= 0 => {
                return Err("`every` must be more than zero".into());
            }
            Every::Micros(step) if whole_days && step % DAY != 0 => {
                return Err(format!(
                    "a range of dates goes by whole days, not by {}; between datetimes, as in \
                     `to_datetime(first)`, it goes by any time",
                    crate::scalar::format_duration(step)
                ));
            }
            Every::Micros(step) => step,
        };
        if last < first {
            return Ok(Vec::new());
        }
        let more = last.abs_diff(first) / step.unsigned_abs();
        match usize::try_from(more) {
            Ok(more) if more < MOST => Ok((0..=more as i64)
                .map(|index| first + index * step)
                .collect()),
            _ => Err(format!(
                "the range would have {} rows; the most is {MOST}",
                u128::from(more) + 1
            )),
        }
    }
}

/// Seconds since 1970-01-01T00:00:00, and a moment that many seconds after it.
pub fn to_unix(micros: i64) -> i64 {
    micros.div_euclid(SECOND)
}

pub fn from_unix(seconds: f64) -> Option<i64> {
    let micros = (seconds * SECOND as f64).round();
    let fits = micros.is_finite() && micros.abs() < 2.5e17;
    let micros = fits.then_some(micros as i64)?;
    day_of(micros).and_then(Date::from_days).map(|_| micros)
}

fn moment(micros: i64) -> Option<NaiveDateTime> {
    let (day, time) = split(micros);
    let date = calendar(i32::try_from(day).ok()?)?;
    let seconds = u32::try_from(time / SECOND).ok()?;
    let nanos = u32::try_from(time % SECOND * 1000).ok()?;
    Some(date.and_time(NaiveTime::from_num_seconds_from_midnight_opt(
        seconds, nanos,
    )?))
}

/// Which calendar the years of a pattern are counted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    Common,
    /// 543 years ahead of the common era, as Thai dates are written.
    Buddhist,
}

impl Era {
    pub fn named(name: &str) -> Result<Era, String> {
        match name {
            "common" => Ok(Era::Common),
            "buddhist" => Ok(Era::Buddhist),
            _ => Err(format!(
                "the era is \"common\" or \"buddhist\", not {}",
                Quoted(name)
            )),
        }
    }
}

/// A part of a pattern that most dates are written in: a number of two digits, or of four for the
/// year, or a mark between two of them.
#[derive(Clone, Copy, Debug)]
enum Step {
    Year,
    /// The place of the number among the month, the day, the hour, the minute and the second.
    Two(usize),
    Mark(u8),
}

/// The steps of a pattern that has no other parts.
fn steps(items: &[Item]) -> Option<Vec<Step>> {
    let mut steps = Vec::new();
    for item in items {
        use Numeric::{Day, Hour, Minute, Month, Second, Year};
        steps.push(match item {
            Item::Numeric(Year, Pad::Zero) => Step::Year,
            Item::Numeric(Month, Pad::Zero) => Step::Two(0),
            Item::Numeric(Day, Pad::Zero) => Step::Two(1),
            Item::Numeric(Hour, Pad::Zero) => Step::Two(2),
            Item::Numeric(Minute, Pad::Zero) => Step::Two(3),
            Item::Numeric(Second, Pad::Zero) => Step::Two(4),
            Item::Literal(text) | Item::Space(text) if text.len() == 1 => {
                Step::Mark(text.as_bytes()[0])
            }
            Item::OwnedLiteral(text) | Item::OwnedSpace(text) if text.len() == 1 => {
                Step::Mark(text.as_bytes()[0])
            }
            _ => return None,
        });
    }
    let years = steps.iter().filter(|step| matches!(step, Step::Year));
    let mut twos: Vec<usize> = Vec::new();
    twos.extend(steps.iter().filter_map(|step| match step {
        Step::Two(place) => Some(place),
        _ => None,
    }));
    twos.sort_unstable();
    // A date, and all of a time of day down to the minutes or the seconds, or nothing of it.
    let whole = matches!(twos[..], [0, 1] | [0, 1, 2, 3] | [0, 1, 2, 3, 4]);
    (years.count() == 1 && whole).then_some(steps)
}

/// Thai names replace only the corresponding field. A literal, even the
/// name of a month, must still match as written in the pattern.
fn thai_name(item: &Item) -> Option<(&'static [&'static str], bool)> {
    match item {
        Item::Fixed(Fixed::LongMonthName) => Some((&THAI_MONTHS, true)),
        Item::Fixed(Fixed::ShortMonthName) => Some((&THAI_SHORT_MONTHS, true)),
        Item::Fixed(Fixed::LongWeekdayName) => Some((&THAI_WEEKDAYS, false)),
        Item::Fixed(Fixed::ShortWeekdayName) => Some((&THAI_SHORT_WEEKDAYS, false)),
        _ => None,
    }
}

/// A pattern for writing and reading dates, such as `%d/%m/%Y`.
#[derive(Clone, Debug)]
pub struct Pattern {
    items: Vec<Item<'static>>,
    /// Positions that explicitly request a Thai name for output.
    thai: Vec<usize>,
    era: Era,
    text: String,
    /// Whether it writes the same for all the moments of a day.
    whole_days: bool,
    /// The parts of the pattern, if they are quick to read.
    steps: Option<Vec<Step>>,
}

/// The rest of a pattern follows from its text.
impl PartialEq for Pattern {
    fn eq(&self, other: &Pattern) -> bool {
        (&self.text, self.era) == (&other.text, other.era)
    }
}

impl Eq for Pattern {}

impl Pattern {
    /// Compiles a pattern. The error says what is wrong with it.
    pub fn new(text: &str, era: Era) -> Result<Pattern, String> {
        let wrong = || format!("`{text}` is not a date pattern; one looks like `%d/%m/%Y`");
        let mut items = Vec::new();
        let mut thai = Vec::new();
        let mut start = 0;
        let mut chars = text.char_indices();
        while let Some((at, ch)) = chars.next() {
            // Consuming the next character here also skips escaped %%.
            if ch != '%' || !matches!(chars.next(), Some((_, 'O'))) {
                continue;
            }
            let fixed = match chars.next() {
                Some((_, 'B')) => Fixed::LongMonthName,
                Some((_, 'b')) => Fixed::ShortMonthName,
                Some((_, 'A')) => Fixed::LongWeekdayName,
                Some((_, 'a')) => Fixed::ShortWeekdayName,
                _ => return Err(wrong()),
            };
            items.extend(
                StrftimeItems::new(&text[start..at])
                    .parse_to_owned()
                    .map_err(|_| wrong())?,
            );
            thai.push(items.len());
            items.push(Item::Fixed(fixed));
            start = at + 3;
        }
        items.extend(
            StrftimeItems::new(&text[start..])
                .parse_to_owned()
                .map_err(|_| wrong())?,
        );
        let mut pattern = Pattern {
            steps: steps(&items),
            items,
            thai,
            era,
            text: text.to_string(),
            whole_days: false,
        };
        // A part that a datetime cannot supply, such as a time zone, shows when one is
        // written, so one is written now.
        let sample = NaiveDate::from_ymd_opt(2000, 1, 1)
            .expect("a real date")
            .and_time(NaiveTime::MIN);
        // Whatever part of a time of day a pattern shows is another one at this moment.
        let later = sample + chrono::Duration::microseconds(47_655_678_901);
        match pattern.write(sample) {
            Some(written) => {
                pattern.whole_days = pattern.write(later) == Some(written);
                Ok(pattern)
            }
            None => Err(format!(
                "`{text}` asks for a part that a date does not have, such as a time zone"
            )),
        }
    }

    /// An error if no text can be read by the pattern: as a date, or as a moment if it is to give
    /// the `time` as well. A pattern that writes dates may leave a part of them out.
    pub fn reads(&self, time: bool) -> Result<(), String> {
        // Two moments, for digits that run into each other can be read at some and not at others.
        let samples = [[2010, 11, 12, 10, 11, 12], [2001, 2, 3, 4, 5, 6]];
        let mut samples = samples.iter().filter_map(|sample| make_datetime(*sample));
        let read = samples.any(|moment| {
            let text = self.format(moment).unwrap_or_default();
            match time {
                true => self.parse_datetime(&text).is_some(),
                false => self.parse_date(&text).is_some(),
            }
        });
        match read {
            true => Ok(()),
            false if time && self.reads(false).is_ok() => Err(format!(
                "no time can be read by `{}`: it lacks the hour, or whether that is before noon; \
                 `%H:%M` and `%I:%M %p` tell the time",
                self.text
            )),
            false => Err(format!(
                "no date can be read by `{}`: it has to have the day, the month and the year, as \
                 `%d/%m/%Y` has",
                self.text
            )),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn era(&self) -> Era {
        self.era
    }

    /// Whether the pattern shows no part of the time of day.
    pub fn is_of_whole_days(&self) -> bool {
        self.whole_days
    }

    fn write(&self, moment: NaiveDateTime) -> Option<String> {
        let mut text = String::new();
        let mut thai = self.thai.iter().copied().peekable();
        for (at, item) in self.items.iter().enumerate() {
            if thai.next_if_eq(&at).is_some() {
                let (names, month) = thai_name(item)?;
                let index = if month {
                    moment.month0()
                } else {
                    moment.weekday().num_days_from_monday()
                };
                text.push_str(names[index as usize]);
                continue;
            }
            // Years of another era are written here; the library writes everything else.
            let year = i64::from(moment.year()) + BUDDHIST;
            let shifted = match (self.era, item) {
                (Era::Buddhist, Item::Numeric(Numeric::Year, pad)) => Some((year, 4, *pad)),
                (Era::Buddhist, Item::Numeric(Numeric::YearDiv100, pad)) => {
                    Some((year.div_euclid(100), 2, *pad))
                }
                (Era::Buddhist, Item::Numeric(Numeric::YearMod100, pad)) => {
                    Some((year.rem_euclid(100), 2, *pad))
                }
                _ => None,
            };
            let written = match shifted {
                Some((number, _, Pad::None)) => write!(text, "{number}"),
                Some((number, width, Pad::Space)) => write!(text, "{number:width$}"),
                Some((number, width, Pad::Zero)) => write!(text, "{number:0width$}"),
                None => write!(text, "{}", moment.format_with_items(std::iter::once(item))),
            };
            written.ok()?;
        }
        Some(text)
    }

    /// A datetime as text. `None` if the moment is outside the years a date can hold.
    pub fn format(&self, micros: i64) -> Option<String> {
        self.write(moment(micros)?)
    }

    fn parsed(&self, text: &str) -> Option<Parsed> {
        let digits = crate::read::ascii_digits(text);
        let text = digits.as_ref();
        let mut parsed = Parsed::new();
        if text.is_ascii() && self.text.is_ascii() {
            chrono::format::parse(&mut parsed, text, self.items.iter()).ok()?;
        } else {
            let mut rest = text;
            for item in &self.items {
                // A literal with digits must still read back after normalizing the input.
                if let Item::OwnedLiteral(literal) = item {
                    rest = rest.strip_prefix(crate::read::ascii_digits(literal).as_ref())?;
                } else if let Some((names, month)) = thai_name(item)
                    && let Some((index, after)) = names.iter().enumerate().find_map(|(i, name)| {
                        rest.strip_prefix(name)
                            .or_else(|| rest.strip_prefix(name.strip_prefix("วัน")?))
                            .map(|after| (i, after))
                    })
                {
                    if month {
                        parsed.set_month(index as i64 + 1).ok()?;
                    } else {
                        parsed
                            .set_weekday(chrono::Weekday::try_from(index as u8).ok()?)
                            .ok()?;
                    }
                    rest = after;
                } else {
                    rest = chrono::format::parse_and_remainder(
                        &mut parsed,
                        rest,
                        std::iter::once(item),
                    )
                    .ok()?;
                }
            }
            if !rest.is_empty() {
                return None;
            }
        }
        // The library takes `25` for the year 25. `%Y` is a year of four digits.
        let full = |item: &Item| matches!(item, Item::Numeric(Numeric::Year, _));
        if self.items.iter().any(full) {
            let year = format!("{:04}", parsed.year()?);
            text.contains(&year).then_some(())?;
        }
        Some(parsed)
    }

    fn date_of(&self, parsed: &Parsed) -> Option<NaiveDate> {
        match self.era {
            Era::Common => parsed.to_naive_date().ok(),
            // The year is another calendar's, so the date is put together here.
            Era::Buddhist => {
                let year = match (parsed.year(), parsed.year_div_100()) {
                    (None, None) => parsed.year_mod_100()? + BUDDHIST_CENTURY,
                    (None, Some(century)) => century * 100 + parsed.year_mod_100()?,
                    (year, _) => year?,
                };
                let year = i64::from(year) - BUDDHIST;
                let date = NaiveDate::from_ymd_opt(
                    i32::try_from(year).ok()?,
                    parsed.month()?,
                    parsed.day()?,
                )?;
                parsed
                    .weekday()
                    .is_none_or(|weekday| date.weekday() == weekday)
                    .then_some(date)
            }
        }
    }

    /// The day that a text spells and the seconds since its start, if the pattern has quick steps
    /// and every number in the text has all of its digits. `None` says nothing about any other
    /// text: the library reads that.
    fn quick(&self, text: &str) -> Option<(i32, i64)> {
        let mut rest = text.as_bytes();
        let mut year = 0;
        let mut numbers = [0; 5];
        let digit = |byte: u8| Some(i64::from(byte.wrapping_sub(b'0'))).filter(|digit| *digit < 10);
        for step in self.steps.as_ref()? {
            match (*step, rest) {
                (Step::Year, [a, b, c, d, after @ ..]) => {
                    let digits = [digit(*a)?, digit(*b)?, digit(*c)?, digit(*d)?];
                    year = digits.iter().fold(0, |year, digit| year * 10 + digit);
                    rest = after;
                }
                (Step::Two(place), [a, b, after @ ..]) => {
                    numbers[place] = digit(*a)? * 10 + digit(*b)?;
                    rest = after;
                }
                (Step::Mark(mark), [byte, after @ ..]) if *byte == mark => rest = after,
                _ => return None,
            }
        }
        let [month, day, hour, minute, second] = numbers;
        if !rest.is_empty() || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let year = match self.era {
            Era::Common => year,
            Era::Buddhist => year - BUDDHIST,
        };
        let day = make_date(year, month, day)?;
        Some((day, hour * 3600 + minute * 60 + second))
    }

    /// The date that `text` spells in this pattern, as days since 1970-01-01.
    pub fn parse_date(&self, text: &str) -> Option<i32> {
        match self.quick(text) {
            Some((day, _)) => Some(day),
            None => day_number(self.date_of(&self.parsed(text)?)?),
        }
    }

    /// The moment that `text` spells in this pattern. A pattern with no time of day gives
    /// the start of the day.
    pub fn parse_datetime(&self, text: &str) -> Option<i64> {
        if let Some((day, seconds)) = self.quick(text) {
            return Some(i64::from(day) * DAY + seconds * SECOND);
        }
        let parsed = self.parsed(text)?;
        let days = day_number(self.date_of(&parsed)?)?;
        let timed = self.items.iter().any(|item| {
            matches!(
                item,
                Item::Numeric(
                    Numeric::Hour
                        | Numeric::Hour12
                        | Numeric::Minute
                        | Numeric::Second
                        | Numeric::Nanosecond
                        | Numeric::Timestamp,
                    _
                ) | Item::Fixed(Fixed::Nanosecond | Fixed::LowerAmPm | Fixed::UpperAmPm)
            )
        });
        let time = match timed {
            true => parsed.to_naive_time().ok()?,
            false => NaiveTime::MIN,
        };
        let micros = i64::from(time.num_seconds_from_midnight()) * SECOND
            + i64::from(time.nanosecond() / 1000);
        Some(i64::from(days) * DAY + micros)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> i32 {
        Date::parse(text).unwrap().to_days()
    }

    fn at(text: &str) -> i64 {
        biggo_syntax::scalar::parse_datetime(text).unwrap()
    }

    #[test]
    fn patterns_know_whether_they_show_the_time() {
        let whole_days = |text: &str| Pattern::new(text, Era::Common).unwrap().is_of_whole_days();
        for days in ["%d/%m/%Y", "%Y-%m", "%A %-d %B", "%j", "week %V", ""] {
            assert!(whole_days(days), "{days}");
        }
        for times in [
            "%H",
            "%I",
            "%p",
            "%M",
            "%S",
            "%.3f",
            "%s",
            "%T",
            "%Y-%m-%dT%H:%M",
        ] {
            assert!(!whole_days(times), "{times}");
        }
    }

    #[test]
    fn the_quick_way_to_read_a_date_is_that_of_the_library() {
        let mut seed = 1u64;
        let mut below = |limit: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % limit
        };
        let patterns = [
            "%d/%m/%Y",
            "%Y-%m-%d",
            "%Y%m%d",
            "%m.%d.%Y %H:%M",
            "%d/%m/%Y %H:%M:%S",
            "%Y-%m-%dT%H:%M",
            "%d/%m/%Y %H",
            "%M:%H %d/%m/%Y",
            "%d/%m/%d/%Y",
        ];
        let mut quick = 0;
        for pattern in patterns {
            for era in [Era::Common, Era::Buddhist] {
                let pattern = Pattern::new(pattern, era).unwrap();
                let plain = Pattern {
                    steps: None,
                    ..pattern.clone()
                };
                for _ in 0..3000 {
                    // Mostly texts that nearly are in the pattern.
                    let year = [2026, 2569, 2024, 2567, 1, 10_000, 543][below(7)];
                    let (month, day) = (below(14), below(33));
                    let (hour, minute, second) = (below(26), below(62), below(62));
                    let mut text = pattern
                        .text()
                        .replace("%Y", &format!("{year:04}"))
                        .replace("%m", &format!("{month:02}"))
                        .replace("%d", &format!("{day:02}"))
                        .replace("%H", &format!("{hour:02}"))
                        .replace("%M", &format!("{minute:02}"))
                        .replace("%S", &format!("{second:02}"));
                    if below(3) == 0 {
                        let at = below(text.len());
                        match below(3) {
                            0 => drop(text.remove(at)),
                            1 => text.insert(at, ['0', ' ', '/', 'x', '-'][below(5)]),
                            _ => text.insert(at, '9'),
                        }
                    }
                    quick += usize::from(pattern.quick(&text).is_some());
                    let (date, moment) = (plain.parse_date(&text), plain.parse_datetime(&text));
                    assert_eq!(
                        pattern.parse_date(&text),
                        date,
                        "{text} in {}",
                        pattern.text()
                    );
                    assert_eq!(
                        pattern.parse_datetime(&text),
                        moment,
                        "{text} in {}",
                        pattern.text()
                    );
                }
            }
        }
        assert!(quick > 5000, "{quick}");
    }

    #[test]
    fn weeks_start_on_monday() {
        assert_eq!(weekday(day("2026-10-09")), 5);
        assert_eq!(weekday(day("2026-10-11")), 7);
        assert_eq!(weekday(day("1969-12-29")), 1);
        assert_eq!(day_name(day("2026-10-12")), "Monday");
        assert_eq!(start_of_week(day("2026-10-09")), Some(day("2026-10-05")));
        assert_eq!(start_of_week(day("2026-10-05")), Some(day("2026-10-05")));
        // The first days of 2027 belong to the last week of 2026.
        assert_eq!(week(day("2027-01-01")), Some(53));
        assert_eq!(week(day("2027-01-04")), Some(1));
    }

    #[test]
    fn periods_have_first_and_last_days() {
        let d = day("2024-02-15");
        assert_eq!(start_of_month(d), Some(day("2024-02-01")));
        assert_eq!(end_of_month(d), Some(day("2024-02-29")));
        assert_eq!(end_of_month(day("2023-02-01")), Some(day("2023-02-28")));
        assert_eq!(start_of_quarter(day("2026-08-20")), Some(day("2026-07-01")));
        assert_eq!(start_of_year(d), Some(day("2024-01-01")));
        assert_eq!(quarter(day("2026-12-31")), Some(4));
        assert_eq!(day_of_year(day("2024-12-31")), Some(366));
        assert_eq!(month_name(d), Some("February"));
        assert_eq!(end_of_month(day("9999-12-05")), Some(day("9999-12-31")));
    }

    #[test]
    fn months_keep_to_the_end_of_the_month() {
        assert_eq!(add_months(day("2026-01-31"), 1), Some(day("2026-02-28")));
        assert_eq!(add_months(day("2024-01-31"), 1), Some(day("2024-02-29")));
        assert_eq!(add_months(day("2026-03-31"), -1), Some(day("2026-02-28")));
        assert_eq!(add_months(day("2026-05-15"), 12), Some(day("2027-05-15")));
        assert_eq!(add_months(day("2024-02-29"), 12), Some(day("2025-02-28")));
        assert_eq!(add_months(day("9999-12-01"), 1), None);
        assert_eq!(add_months(day("2026-01-01"), i64::MAX), None);
        assert_eq!(add_days(day("2026-12-31"), 1), Some(day("2027-01-01")));
        assert_eq!(add_days(day("9999-12-31"), 1), None);
        assert_eq!(
            on_day(at("2026-01-31T10:30:00"), |d| add_months(d, 1)),
            Some(at("2026-02-28T10:30:00"))
        );
    }

    #[test]
    fn ranges_have_both_of_their_ends() {
        let midnight = |text: &str| i64::from(day(text)) * DAY;
        let days = |first: &str, last: &str, every: &str| -> Vec<String> {
            let every = Every::named(every).unwrap();
            let (first, last) = (midnight(first), midnight(last));
            let moments = every.range(first, last, true).unwrap();
            let shown = moments
                .iter()
                .map(|moment| crate::scalar::format_datetime(*moment));
            shown.map(|text| text[..10].to_string()).collect()
        };
        let months = ["2026-01-31", "2026-02-28", "2026-03-31", "2026-04-30"];
        assert_eq!(days("2026-01-31", "2026-05-30", "month"), months);
        assert_eq!(
            days("2026-02-27", "2026-03-01", "day"),
            ["2026-02-27", "2026-02-28", "2026-03-01"]
        );
        assert_eq!(days("2026-02-27", "2026-02-27", "day"), ["2026-02-27"]);
        assert_eq!(days("9999-10-01", "9999-12-31", "quarter"), ["9999-10-01"]);
        assert!(days("2026-02-27", "2026-02-26", "day").is_empty());
        assert!(days("2026-02-27", "2026-02-26", "year").is_empty());

        let hours = Every::Micros(6 * 3600 * SECOND);
        let (first, last) = (at("2026-01-01T03:00"), at("2026-01-01T21:00"));
        assert_eq!(hours.range(first, last, false).unwrap().len(), 4);
        assert!(hours.range(first, last, true).is_err());
        assert!(Every::Micros(0).range(first, last, false).is_err());
        assert!(Every::Micros(1).range(first, last, false).is_err());
        let (first, last) = (midnight("0000-01-01"), midnight("9999-12-31"));
        let days = Every::Micros(DAY).range(first, last, true).unwrap();
        assert_eq!(days.len(), 3_652_425);
    }

    #[test]
    fn whole_units_between_moments() {
        let between = |from: &str, to: &str| months_between(at(from), at(to)).unwrap();
        assert_eq!(between("2026-01-15T00:00", "2026-02-15T00:00"), 1);
        assert_eq!(between("2026-01-15T00:00", "2026-02-14T00:00"), 0);
        assert_eq!(between("2026-01-15T12:00", "2026-02-15T11:59"), 0);
        assert_eq!(between("2026-01-31T00:00", "2026-02-28T00:00"), 1);
        assert_eq!(between("2026-02-15T00:00", "2026-01-15T00:00"), -1);
        assert_eq!(between("2026-02-14T00:00", "2026-01-15T00:00"), 0);
        // Born on a leap day: a year older on the last day of February.
        assert_eq!(between("2000-02-29T00:00", "2026-02-28T00:00") / 12, 26);
        assert_eq!(between("2000-02-29T00:00", "2026-02-27T00:00") / 12, 25);
        assert_eq!(
            days_between(at("2026-01-01T12:00"), at("2026-01-03T11:00")),
            Some(1)
        );
        assert_eq!(
            days_between(at("2026-01-03T00:00"), at("2026-01-01T00:00")),
            Some(-2)
        );
    }

    #[test]
    fn dates_are_made_from_parts() {
        assert_eq!(make_date(2024, 2, 29), Some(day("2024-02-29")));
        assert_eq!(make_date(2026, 2, 29), None);
        assert_eq!(make_date(2026, 13, 1), None);
        assert_eq!(make_date(-1, 1, 1), None);
        assert_eq!(make_date(10_000, 1, 1), None);
        assert_eq!(
            make_datetime([2026, 1, 2, 3, 4, 5]),
            Some(at("2026-01-02T03:04:05"))
        );
        assert_eq!(make_datetime([2026, 1, 2, 24, 0, 0]), None);
        assert_eq!(fiscal_year(day("2025-10-01"), 10), Ok(2026));
        assert_eq!(fiscal_year(day("2025-09-30"), 10), Ok(2025));
        assert_eq!(fiscal_year(day("2025-09-30"), 1), Ok(2025));
        assert!(fiscal_year(day("2025-09-30"), 13).is_err());
        assert_eq!(buddhist_year(day("2026-10-09")), Some(2569));
    }

    #[test]
    fn moments_fall_in_buckets() {
        let quarter_hour = 15 * 60 * SECOND;
        assert_eq!(
            time_bucket(at("2026-01-02T10:44:59"), quarter_hour),
            Ok(at("2026-01-02T10:30:00"))
        );
        assert_eq!(
            time_bucket(at("1969-12-31T23:59:00"), quarter_hour),
            Ok(at("1969-12-31T23:45:00"))
        );
        assert!(time_bucket(0, 0).is_err());
        assert_eq!(to_unix(at("1970-01-01T00:01:00")), 60);
        assert_eq!(to_unix(-1), -1);
        assert_eq!(from_unix(60.5), Some(60_500_000));
        assert_eq!(from_unix(f64::NAN), None);
        assert_eq!(from_unix(1e18), None);
    }

    #[test]
    fn patterns_write_and_read_dates() {
        let slashes = Pattern::new("%d/%m/%Y", Era::Common).unwrap();
        assert_eq!(
            slashes.format(at("2026-01-05T00:00")).unwrap(),
            "05/01/2026"
        );
        assert_eq!(slashes.parse_date("05/01/2026"), Some(day("2026-01-05")));
        assert_eq!(slashes.parse_date("5/1/2026"), Some(day("2026-01-05")));
        assert_eq!(slashes.parse_date("31/02/2026"), None);
        assert_eq!(slashes.parse_date("2026-01-05"), None);
        // Which century `25` is in cannot be told.
        assert_eq!(slashes.parse_date("31/12/25"), None);
        assert_eq!(slashes.parse_date("31/12/0025"), Some(day("0025-12-31")));
        let short = Pattern::new("%d/%m/%y", Era::Common).unwrap();
        assert_eq!(short.parse_date("31/12/25"), Some(day("2025-12-31")));
        assert_eq!(
            slashes.parse_datetime("05/01/2026"),
            Some(at("2026-01-05T00:00"))
        );
        let timed = Pattern::new("%Y%m%d %H:%M:%S", Era::Common).unwrap();
        assert_eq!(
            timed.parse_datetime("20260105 10:30:15"),
            Some(at("2026-01-05T10:30:15"))
        );
        assert_eq!(timed.parse_datetime("20260105"), None);
        assert_eq!(
            timed.format(at("2026-01-05T10:30:15")).unwrap(),
            "20260105 10:30:15"
        );
        let named = Pattern::new("%A %-d %B %Y", Era::Common).unwrap();
        assert_eq!(
            named.format(at("2026-10-09T00:00")).unwrap(),
            "Friday 9 October 2026"
        );
    }

    #[test]
    fn buddhist_years_are_543_ahead() {
        let thai = Pattern::new("%d/%m/%Y", Era::Buddhist).unwrap();
        assert_eq!(thai.format(at("2026-10-09T00:00")).unwrap(), "09/10/2569");
        assert_eq!(thai.parse_date("09/10/2569"), Some(day("2026-10-09")));
        // 2567 is not a leap year, but the year it stands for is.
        assert_eq!(thai.parse_date("29/02/2567"), Some(day("2024-02-29")));
        assert_eq!(thai.parse_date("29/02/2568"), None);
        let short = Pattern::new("%d/%m/%y", Era::Buddhist).unwrap();
        assert_eq!(short.format(at("2026-10-09T00:00")).unwrap(), "09/10/69");
        assert_eq!(short.parse_date("09/10/69"), Some(day("2026-10-09")));
        assert_eq!(short.parse_date("29/02/68"), None);
        assert_eq!(short.parse_date("01/01/00"), Some(day("1957-01-01")));
        assert_eq!(Era::named("buddhist"), Ok(Era::Buddhist));
        assert!(Era::named("be").is_err());
    }

    #[test]
    fn localized_calendar_names_and_digits() {
        let full = Pattern::new("%A %d %B %Y", Era::Buddhist).unwrap();
        let leap_day = day("2024-02-29");
        assert_eq!(full.parse_date("วันพฤหัสบดี ๒๙ กุมภาพันธ์ ๒๕๖๗"), Some(leap_day));
        assert_eq!(full.parse_date("Thursday 29 February 2567"), Some(leap_day));
        assert_eq!(full.parse_date("วันศุกร์ ๒๙ กุมภาพันธ์ ๒๕๖๗"), None);
        assert_eq!(full.parse_date("วันพฤหัสบดี ๒๙ กุมภาพันธ์ ๒๕๖๘"), None);
        let short = Pattern::new("%a %d %b %Y %H:%M", Era::Buddhist).unwrap();
        assert_eq!(
            short.parse_datetime("พฤ. ๒๙ ก.พ. ๒๕๖๗ ๑๔:๕๐"),
            Some(at("2024-02-29T14:50"))
        );
        assert_eq!(short.parse_datetime("พฤ. ๒๙ ก.พ. ๒๕๖๗ ๒๔:๕๐"), None);
        let common = Pattern::new("%d %B %Y", Era::Common).unwrap();
        assert_eq!(common.parse_date("๒๙ กุมภาพันธ์ ๒๐๒๔"), Some(leap_day));
        assert_eq!(
            common.format(at("2024-02-29T00:00")).unwrap(),
            "29 February 2024"
        );
        let numeric = Pattern::new("%d/%m/%Y", Era::Buddhist).unwrap();
        assert_eq!(numeric.parse_date("๒๙/๐๒/๒๕๖๗"), Some(leap_day));
        assert_eq!(numeric.parse_date("๒๙/๐๒/๖๗"), None);
        assert_eq!(numeric.parse_date("๒๙/๐๒/๒๕๖๘"), None);
    }

    #[test]
    fn thai_names_are_explicit_on_output() {
        let literal = Pattern::new("รุ่น๑ %d %B %Y", Era::Buddhist).unwrap();
        assert_eq!(
            literal.parse_date("รุ่น๑ ๒๙ กุมภาพันธ์ ๒๕๖๗"),
            Some(day("2024-02-29"))
        );
        let full = Pattern::new("%OA %-d %OB พ.ศ. %Y %%OB", Era::Buddhist).unwrap();
        let written = full.format(at("2024-02-29T00:00")).unwrap();
        assert_eq!(written, "วันพฤหัสบดี 29 กุมภาพันธ์ พ.ศ. 2567 %OB");
        assert_eq!(full.parse_date(&written), Some(day("2024-02-29")));
        assert!(Pattern::new("%Od", Era::Common).is_err());
        let short = Pattern::new("%Oa %d %Ob %y", Era::Buddhist).unwrap();
        assert_eq!(
            short.format(at("2024-02-29T00:00")).unwrap(),
            "พฤ. 29 ก.พ. 67"
        );
        for month in 1..=12 {
            let date = format!("2026-{month:02}-01");
            for pattern in [&short, &full] {
                let text = pattern.format(at(&format!("{date}T00:00"))).unwrap();
                assert_eq!(pattern.parse_date(&text), Some(day(&date)), "{text}");
            }
        }
    }

    #[test]
    fn a_pattern_that_reads_has_every_part_of_a_date() {
        let reads = |text: &str, era, time| Pattern::new(text, era).unwrap().reads(time);
        for text in [
            "%d/%m/%Y",
            "%d/%m/%y",
            "%F",
            "%d %b %Y",
            "%Y-%j",
            "%G-W%V-%u",
            "%-d%-m%Y",
            "%C%y%m%d",
        ] {
            assert_eq!(reads(text, Era::Common, false), Ok(()), "{text}");
            assert_eq!(reads(text, Era::Common, true), Ok(()), "{text}");
        }
        for text in ["%d/%m/%Y", "%d/%m/%y", "%-d %B %Y"] {
            assert_eq!(reads(text, Era::Buddhist, false), Ok(()), "{text}");
        }
        for text in [
            "%d/%m/%Y %H:%M",
            "%d/%m/%Y %I:%M %p",
            "%d/%m/%Y %H:%M:%S%.f",
        ] {
            assert_eq!(reads(text, Era::Common, true), Ok(()), "{text}");
        }
        for text in ["dd/mm/yyyy", "%d/%m", "%m/%Y", "%H:%M", "%A %d %B"] {
            let error = reads(text, Era::Common, false).unwrap_err();
            assert!(error.starts_with(&format!("no date can be read by `{text}`: ")));
            assert_eq!(reads(text, Era::Common, true), Err(error));
        }
        for text in ["%d/%m/%Y %I:%M", "%d/%m/%Y %M:%S"] {
            assert_eq!(reads(text, Era::Common, false), Ok(()), "{text}");
            let error = reads(text, Era::Common, true).unwrap_err();
            assert!(error.starts_with(&format!("no time can be read by `{text}`: ")));
        }
    }

    #[test]
    fn bad_patterns_are_refused() {
        assert!(Pattern::new("%Q", Era::Common).is_err());
        assert!(Pattern::new("%Y-%m-%d %Z", Era::Common).is_err());
        assert!(Pattern::new("plain text", Era::Common).is_ok());
    }
}
