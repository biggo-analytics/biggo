//! Reads single values from text: the fields of a file, what a database sends, and what
//! `to_int`, `to_date` and their like are given. There is one set of rules for all of them, so
//! that a value that is written the same is read the same wherever it comes from. Space around
//! a value is passed over.

use std::borrow::Cow;
use std::ops::RangeInclusive;
use std::sync::LazyLock;

use icu_properties::{CodePointMapData, props::GeneralCategory};

use crate::scalar::DECIMAL_SCALE;
use crate::zone::{self, Zone};
use crate::{DataType, Date, Scalar, dates::DAY, text};

/// Convert Unicode decimal digits to their ASCII equivalents. Decimal digit
/// sets run from zero to nine in order. Consecutive sets, such as mathematical
/// digits, can form a single range. Fractions, superscripts and Roman numerals
/// are not decimal digits. Ordinary ASCII and unchanged text need no allocation.
pub fn ascii_digits(text: &str) -> Cow<'_, str> {
    static RANGES: LazyLock<Vec<RangeInclusive<u32>>> = LazyLock::new(|| {
        CodePointMapData::<GeneralCategory>::new()
            .iter_ranges_for_value(GeneralCategory::DecimalNumber)
            .collect()
    });
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    let mut result = String::new();
    let mut start = 0;
    for (offset, ch) in text.char_indices().filter(|(_, ch)| !ch.is_ascii()) {
        let value = u32::from(ch);
        let index = RANGES.partition_point(|range| *range.end() < value);
        if let Some(range) = RANGES.get(index).filter(|range| range.contains(&value)) {
            result.push_str(&text[start..offset]);
            result.push(char::from(b'0' + ((value - range.start()) % 10) as u8));
            start = offset + ch.len_utf8();
        }
    }
    if start == 0 {
        return Cow::Borrowed(text);
    }
    result.push_str(&text[start..]);
    Cow::Owned(result)
}

/// Why a text is not a value of the type that it is read as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The values of the type are not written like this.
    Form,
    /// The value is outside what the type holds.
    Range,
    /// A decimal has more digits after the point than a decimal holds.
    Places,
    /// A number that is read as an int is not whole.
    Fraction,
    /// A time comes with its offset from UTC, and nothing says whose clock it is read by.
    Offset,
    /// A date is not written in the form that was named for the dates of the source.
    Pattern,
}

pub type Read<T> = Result<T, Unread>;

impl Unread {
    /// What the message for a value of a file or a database that cannot be read adds to it:
    /// what is wrong with the value, where that is not plain to see, and what can be done.
    pub fn advice(self, dtype: DataType) -> String {
        match self {
            Unread::Form => String::new(),
            Unread::Range => format!("; it is outside the range of {}", dtype.with_article()),
            Unread::Places => format!(
                "; a decimal has {DECIMAL_SCALE} digits after the point, so read it as \
                 `float`, or as `string`"
            ),
            Unread::Fraction => {
                "; it has digits after the point, so read it as `float` or `decimal`".into()
            }
            Unread::Offset => "; it has an offset from UTC, so say by whose clocks to read it, \
                 as in `zone = \"Asia/Bangkok\"`"
                .into(),
            Unread::Pattern => format!("; it is not written as `{}_format` says", dtype.name()),
        }
    }

    /// The same for a text that a program converts with `to_int`, `to_date` or their like.
    pub fn advice_in_call(self, dtype: DataType) -> String {
        match self {
            Unread::Form | Unread::Range | Unread::Pattern => self.advice(dtype),
            Unread::Places => format!(
                "; a decimal has {DECIMAL_SCALE} digits after the point, and \
                 `to_decimal(to_float(text))` rounds to them"
            ),
            Unread::Fraction => {
                "; it has digits after the point, which `to_int(to_float(text))` drops".into()
            }
            Unread::Offset => format!(
                "; it has an offset from UTC, so say by whose clocks to read it, as in \
                 `to_{}(text, \"Asia/Bangkok\")`",
                dtype.name()
            ),
        }
    }
}

/// The digits of a plain number such as `-123.45` as one whole number, and how many of them
/// follow the point. `None` sends the number to the slower way of reading it: it has too many
/// digits, an exponent, or space around it, or it is no number.
fn digits(text: &str) -> Option<(bool, u64, usize)> {
    let (negative, rest) = match text.as_bytes() {
        [b'-', rest @ ..] => (true, rest),
        rest => (false, rest),
    };
    if rest.len() > 16 {
        return None;
    }
    let (mut value, mut count, mut after) = (0u64, 0, None);
    for (at, &byte) in rest.iter().enumerate() {
        let digit = byte.wrapping_sub(b'0');
        if digit <= 9 {
            value = value * 10 + u64::from(digit);
            count += 1;
        } else if byte == b'.' && after.is_none() {
            after = Some(rest.len() - at - 1);
        } else {
            return None;
        }
    }
    (1..=15)
        .contains(&count)
        .then_some((negative, value, after.unwrap_or(0)))
}

pub fn int(text: &str) -> Read<i64> {
    if let Some((negative, value, 0)) = digits(text).filter(|_| !text.ends_with('.')) {
        let value = value as i64;
        return Ok(if negative { -value } else { value });
    }
    use std::num::IntErrorKind::{NegOverflow, PosOverflow};
    let normalized = ascii_digits(text);
    let text = normalized.trim();
    text.parse()
        .map_err(|err: std::num::ParseIntError| match err.kind() {
            PosOverflow | NegOverflow => Unread::Range,
            // `5.0` is a number, and someone may have meant it to have more after the point.
            _ if text.contains('.') && float(text).is_ok_and(f64::is_finite) => Unread::Fraction,
            _ => Unread::Form,
        })
}

/// A number whose text knows no difference between ints and floats, as in JSON: `2.0` and
/// `1e3` are whole, and `2.5` is not.
pub fn whole(text: &str) -> Read<i64> {
    int(text).or_else(|why| match why {
        Unread::Range => Err(why),
        _ => match decimal(text) {
            Ok(value) if value % 10i128.pow(DECIMAL_SCALE) == 0 => {
                i64::try_from(value / 10i128.pow(DECIMAL_SCALE)).map_err(|_| Unread::Range)
            }
            Ok(_) | Err(Unread::Places) => Err(Unread::Fraction),
            Err(why) => Err(why),
        },
    })
}

pub fn float(text: &str) -> Read<f64> {
    /// The powers of ten that a float holds exactly, as far as they are needed.
    const POWERS: [f64; 16] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
    ];
    // Both numbers are exact, so the one division gives the float nearest to the text.
    if let Some((negative, value, after)) = digits(text) {
        let value = value as f64 / POWERS[after];
        return Ok(if negative { -value } else { value });
    }
    let normalized = ascii_digits(text);
    let text = normalized.trim();
    let value: f64 = text.parse().map_err(|_| Unread::Form)?;
    // `inf` is written out; a number that comes out as infinite was too large.
    match value.is_infinite() && text.bytes().any(|byte| byte.is_ascii_digit()) {
        true => Err(Unread::Range),
        false => Ok(value),
    }
}

/// A decimal as millionths. More digits after the point than the six that a decimal has
/// room for are refused, not rounded away, unless they are zeros.
pub fn decimal(text: &str) -> Read<i128> {
    if let Some((negative, value, after @ 0..=6)) = digits(text) {
        let value = i128::from(value) * 10i128.pow(DECIMAL_SCALE - after as u32);
        return Ok(if negative { -value } else { value });
    }
    let normalized = ascii_digits(text);
    let text = normalized.trim();
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => {
            (mantissa, exponent.parse::<i32>().map_err(|_| Unread::Form)?)
        }
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Unread::Form);
    }
    // The millionths are these digits, moved by so many places.
    let places = i64::from(DECIMAL_SCALE) + i64::from(exponent) - fraction.len() as i64;
    let digits = digits.trim_start_matches('0');
    let (kept, dropped) = match usize::try_from(-places) {
        Ok(drop) => digits.split_at(digits.len().saturating_sub(drop)),
        Err(_) => (digits, ""),
    };
    if dropped.bytes().any(|digit| digit != b'0') {
        return Err(Unread::Places);
    }
    if kept.is_empty() {
        return Ok(0);
    }
    let value: i128 = kept.parse().map_err(|_| Unread::Range)?;
    let unit = u32::try_from(places.max(0)).ok();
    let value = unit
        .and_then(|places| 10i128.checked_pow(places))
        .and_then(|unit| value.checked_mul(unit))
        .filter(|value| *value < 10i128.pow(38))
        .ok_or(Unread::Range)?;
    Ok(if negative { -value } else { value })
}

/// A decimal from a float that a file or a database holds. A float is sure of 15 digits, so
/// those are read: 0.1 + 0.2, which is 0.30000000000000004, is 0.3.
pub fn decimal_of_float(value: f64) -> Read<i128> {
    if !value.is_finite() {
        return Err(Unread::Form);
    }
    // A whole number is what it is, however many digits it has.
    match value.fract() == 0.0 {
        true => decimal(&format!("{value:.0}")),
        false => decimal(&format!("{value:.14e}")),
    }
}

/// An int from a float that a file holds, which has to be whole.
pub fn int_of_float(value: f64) -> Read<i64> {
    // The bounds are floats themselves: -2^63, which is an int, and 2^63, which is not.
    match value {
        _ if value.is_nan() => Err(Unread::Form),
        _ if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&value) => {
            Err(Unread::Range)
        }
        _ if value.fract() != 0.0 => Err(Unread::Fraction),
        _ => Ok(value as i64),
    }
}

pub fn boolean(text: &str) -> Read<bool> {
    text::to_bool(text).ok_or(Unread::Form)
}

/// The number that `text` starts with, of up to `most` digits, and what follows it.
fn number(text: &str, most: usize) -> Option<(i64, &str)> {
    let digits = text.bytes().take(most + 1);
    let count = digits.take_while(u8::is_ascii_digit).count();
    match count {
        0 => None,
        _ if count > most => None,
        _ => Some((text[..count].parse().ok()?, &text[count..])),
    }
}

/// The date that `text` starts with, `2026-01-05` or `2026-1-5`, and what follows it.
/// `20260105` is a date when nothing does.
fn leading_date(text: &str) -> Option<(Date, &str)> {
    if let Some(date) = text.get(..10).and_then(Date::parse) {
        return Some((date, &text[10..]));
    }
    if text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_digit()) {
        let written = format!("{}-{}-{}", &text[..4], &text[4..6], &text[6..]);
        return Some((Date::parse(&written)?, ""));
    }
    let (year, rest) = number(text, 4).filter(|(_, rest)| text.len() - rest.len() == 4)?;
    let (month, rest) = number(rest.strip_prefix('-')?, 2)?;
    let (day, rest) = number(rest.strip_prefix('-')?, 2)?;
    let date = Date::parse(&format!("{year:04}-{month:02}-{day:02}"))?;
    Some((date, rest))
}

/// The time of day that `text` starts with, `09:30`, `09:30:00` or `09:30:00.25`, in
/// microseconds since midnight, and what follows it. Digits after those of the microseconds
/// are passed over.
fn leading_clock(text: &str) -> Option<(i64, &str)> {
    let (hour, rest) = number(text, 2)?;
    let two = |text: &'_ str| -> Option<i64> {
        let digits = text.get(..2)?;
        let plain = digits.bytes().all(|byte| byte.is_ascii_digit());
        plain.then(|| digits.parse().ok()).flatten()
    };
    let rest = rest.strip_prefix(':')?;
    let minute = two(rest)?;
    let mut rest = &rest[2..];
    let (mut second, mut micros) = (0, 0);
    if let Some(seconds) = rest.strip_prefix(':') {
        second = two(seconds)?;
        rest = &seconds[2..];
        if let Some(fraction) = rest.strip_prefix(['.', ',']) {
            let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if count == 0 {
                return None;
            }
            for place in 0..6 {
                let digit = fraction.as_bytes().get(place).filter(|_| place < count);
                micros = micros * 10 + digit.map_or(0, |digit| i64::from(digit - b'0'));
            }
            rest = &fraction[count..];
        }
    }
    // The second that is put in now and then to keep clocks with the sun is the 61st.
    if hour > 23 || minute > 59 || second > 59 + i64::from(minute == 59) {
        return None;
    }
    let seconds = hour * 3600 + minute * 60 + second;
    Some((seconds * 1_000_000 + micros, rest))
}

/// The offset from UTC in seconds that is all of `text`: `Z`, `UTC`, or as in `+07:00`. The
/// name of a zone may follow in brackets, as some programs write it.
fn offset(text: &str) -> Option<i64> {
    let text = match text.split_once('[') {
        Some((offset, name)) if name.ends_with(']') => offset,
        _ => text,
    };
    match ["z", "utc", "gmt"]
        .iter()
        .any(|utc| text.eq_ignore_ascii_case(utc))
    {
        true => Some(0),
        false => zone::offset(text).map(i64::from),
    }
}

/// A datetime in microseconds: a date, then `T` or a space, and a time of day. A date alone
/// is its first moment. One with an offset from UTC is what the clocks of `zone` show then.
pub fn datetime(text: &str, zone: Option<Zone>) -> Read<i64> {
    let normalized = ascii_digits(text);
    let text = normalized.trim();
    let (date, rest) = leading_date(text).ok_or(Unread::Form)?;
    let midnight = i64::from(date.to_days()) * DAY;
    if rest.is_empty() {
        return Ok(midnight);
    }
    let time = rest.strip_prefix(['T', 't', ' ']).ok_or(Unread::Form)?;
    let (time, rest) = leading_clock(time.trim_start()).ok_or(Unread::Form)?;
    let clock = midnight + time;
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Ok(clock);
    }
    let ahead = offset(rest).ok_or(Unread::Form)?;
    let zone = zone.ok_or(Unread::Offset)?;
    zone.local(clock - ahead * 1_000_000).ok_or(Unread::Range)
}

/// A date as days since 1970-01-01. That of a datetime is its day, which with an offset from
/// UTC is the day in `zone`.
pub fn date(text: &str, zone: Option<Zone>) -> Read<i32> {
    let normalized = ascii_digits(text);
    let text = normalized.trim();
    match leading_date(text) {
        Some((date, "")) => Ok(date.to_days()),
        Some(_) => datetime(text, zone).map(|micros| micros.div_euclid(DAY) as i32),
        None => Err(Unread::Form),
    }
}

/// A length of time in microseconds from a number of seconds.
pub fn seconds(seconds: f64) -> Read<i64> {
    let micros = (seconds * 1e6).round();
    match micros.abs() < 9.2e18 {
        true => Ok(micros as i64),
        // "Not a number" is no length of time either.
        false => Err(Unread::Range),
    }
}

/// A length of time, which is written as a number of seconds.
pub fn duration(text: &str) -> Read<i64> {
    float(text).and_then(seconds)
}

/// Reads a text as a value of the type `dtype`. Blanks are a value of `string` only; for the
/// other types they are null.
pub fn value(text: &str, dtype: DataType, zone: Option<Zone>) -> Read<Scalar> {
    if dtype != DataType::Str && text.trim().is_empty() {
        return Ok(Scalar::Null);
    }
    Ok(match dtype {
        DataType::Str => Scalar::Str(text.into()),
        DataType::Int => Scalar::Int(int(text)?),
        DataType::Float => Scalar::Float(float(text)?),
        DataType::Decimal => Scalar::Decimal(decimal(text)?),
        DataType::Bool => Scalar::Bool(boolean(text)?),
        DataType::Date => Scalar::Date(date(text, zone)?),
        DataType::DateTime => Scalar::DateTime(datetime(text, zone)?),
        DataType::Duration => Scalar::Duration(duration(text)?),
    })
}

/// Reads an int, which a source holds as one, as a value of the type `dtype`.
pub fn of_int(value: i64, dtype: DataType) -> Read<Scalar> {
    Ok(match dtype {
        DataType::Int => Scalar::Int(value),
        DataType::Float => Scalar::Float(value as f64),
        DataType::Decimal => Scalar::Decimal(i128::from(value) * 10i128.pow(DECIMAL_SCALE)),
        DataType::Str => Scalar::Str(value.to_string().into()),
        DataType::Duration => Scalar::Duration(value.checked_mul(1_000_000).ok_or(Unread::Range)?),
        // What has no truth values keeps them as these two numbers.
        DataType::Bool => match value {
            0 => Scalar::Bool(false),
            1 => Scalar::Bool(true),
            _ => return Err(Unread::Form),
        },
        DataType::Date | DataType::DateTime => return Err(Unread::Form),
    })
}

/// Reads a float, which a source holds as one, as a value of the type `dtype`.
pub fn of_float(value: f64, dtype: DataType) -> Read<Scalar> {
    Ok(match dtype {
        DataType::Int => Scalar::Int(int_of_float(value)?),
        DataType::Float => Scalar::Float(value),
        DataType::Decimal => Scalar::Decimal(decimal_of_float(value)?),
        DataType::Str => Scalar::Str(value.to_string().into()),
        DataType::Duration => Scalar::Duration(seconds(value)?),
        // Some programs keep every number as a float.
        DataType::Bool => of_int(int_of_float(value).map_err(|_| Unread::Form)?, dtype)?,
        DataType::Date | DataType::DateTime => return Err(Unread::Form),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::{format_datetime, format_decimal};
    use Unread::*;

    #[test]
    fn native_decimal_digits() {
        assert_eq!(ascii_digits("ราคา ๑๒๓.４５ บาท"), "ราคา 123.45 บาท");
        assert_eq!(ascii_digits("𝟘𝟗𝟚𝟛𝟜𝟝𝟨𝟩𝟪𝟫"), "0923456789");
        assert_eq!(int("-१२४"), Ok(-124));
        assert_eq!(float("۱۲.۵e٢"), Ok(1250.0));
        assert_eq!(decimal("๒.๓๔"), Ok(2_340_000));
        assert_eq!(decimal("๒.๓๔๕๖๗๘๙"), Err(Places));
        assert_eq!(int("９２２３３７２０３６８５４７７５８０８"), Err(Range));
        assert_eq!(duration("๑.๕"), Ok(1_500_000));
        for word in ["จริง", " ใช่ ", "๑", "１"] {
            assert_eq!(boolean(word), Ok(true));
        }
        for word in ["เท็จ", " ไม่ใช่ ", "๐", "٠"] {
            assert_eq!(boolean(word), Ok(false));
        }
        assert_eq!(date("๒๐๒๔-๐๒-๒๙", None), date("2024-02-29", None));
        assert_eq!(
            datetime("২০২৬-০১-০৫ ১৪:৩০", None),
            datetime("2026-01-05 14:30", None)
        );
        for untouched in ["123.45", "กรุงเทพ", "²Ⅲ½"] {
            assert!(matches!(ascii_digits(untouched), Cow::Borrowed(_)));
        }
    }

    #[test]
    fn ints() {
        let good = [
            ("0", 0),
            ("-5", -5),
            ("+5", 5),
            ("005", 5),
            ("٣", 3),
            (" 12 ", 12),
            ("999999999999999", 999_999_999_999_999),
            ("9223372036854775807", i64::MAX),
            ("-9223372036854775808", i64::MIN),
        ];
        for (text, value) in good {
            assert_eq!(int(text), Ok(value), "{text}");
        }
        for bad in [
            "", " ", "-", "--5", "1e3", "1,234", "5_000", "0x10", "Ⅲ", "5.x",
        ] {
            assert_eq!(int(bad), Err(Form), "{bad}");
        }
        for bad in ["5.", "5.0", "-0.5", " 12.25 "] {
            assert_eq!(int(bad), Err(Fraction), "{bad}");
        }
        assert_eq!(int("9223372036854775808"), Err(Range));
        // In JSON a whole number may be written with a point or an exponent.
        assert_eq!(whole("2.0"), Ok(2));
        assert_eq!(whole("1e3"), Ok(1000));
        assert_eq!(whole("-7"), Ok(-7));
        assert_eq!(whole("1.75"), Err(Fraction));
        assert_eq!(whole("2.9999999"), Err(Fraction));
        assert_eq!(whole("1e30"), Err(Range));
        assert_eq!(whole("abc"), Err(Form));
        assert_eq!(int_of_float(3.0), Ok(3));
        assert_eq!(int_of_float(3.5), Err(Fraction));
        assert_eq!(int_of_float(1e19), Err(Range));
        assert_eq!(int_of_float(f64::NAN), Err(Form));
        assert_eq!(int_of_float(-9_223_372_036_854_775_808.0), Ok(i64::MIN));
    }

    #[test]
    fn numbers_of_other_kinds() {
        use DataType::*;
        assert_eq!(of_int(5, Decimal), Ok(Scalar::Decimal(5_000_000)));
        assert_eq!(of_int(90, Duration), Ok(Scalar::Duration(90_000_000)));
        assert_eq!(of_int(1, Bool), Ok(Scalar::Bool(true)));
        assert_eq!(of_int(2, Bool), Err(Form));
        assert_eq!(of_int(46_027, Date), Err(Form));
        assert_eq!(of_float(12.0, Str), Ok(Scalar::Str("12".into())));
        assert_eq!(of_float(12.5, Int), Err(Fraction));
        assert_eq!(of_float(0.0, Bool), Ok(Scalar::Bool(false)));
        assert_eq!(of_float(0.5, Bool), Err(Form));
        assert_eq!(value(" ", Int, None), Ok(Scalar::Null));
        assert_eq!(value(" ", Str, None), Ok(Scalar::Str(" ".into())));
        assert_eq!(value("on", Bool, None), Ok(Scalar::Bool(true)));
    }

    #[test]
    fn floats_are_the_nearest_to_their_text() {
        for text in [
            "0",
            "-0",
            "1.5",
            ".5",
            "5.",
            "+1.5",
            " 1.5 ",
            "0.1",
            "123456789.123456",
            "99999999999999.9",
            "1e3",
            "1E-3",
            "1234567890123456789.5",
            "2.2250738585072014e-308",
            "0.30000000000000004",
            "8.41e21",
            "9007199254740993",
        ] {
            let nearest: f64 = text.trim().parse().unwrap();
            assert_eq!(float(text).unwrap().to_bits(), nearest.to_bits(), "{text}");
        }
        assert_eq!(float("inf"), Ok(f64::INFINITY));
        assert_eq!(float("-Infinity"), Ok(f64::NEG_INFINITY));
        assert!(float("NaN").unwrap().is_nan());
        assert_eq!(float("1e400"), Err(Range));
        for bad in ["", ".", "-", "1e", "1_000.5", "1,5", "0x1p3", "1d", "1.2.3"] {
            assert_eq!(float(bad), Err(Form), "{bad}");
        }
    }

    #[test]
    fn decimals_are_exact_or_refused() {
        let good = [
            ("19.99", "19.99"),
            ("-0.000001", "-0.000001"),
            (".5", "0.5"),
            ("5.", "5"),
            ("+1.5", "1.5"),
            (" 1.5 ", "1.5"),
            ("1e3", "1000"),
            ("1.5e-2", "0.015"),
            ("1.2345670", "1.234567"),
            ("1.0000000000000000000000000000000000000000", "1"),
            ("0.0000000000", "0"),
            ("0e-99", "0"),
            (
                "12345678901234567890123456789012.5",
                "12345678901234567890123456789012.5",
            ),
        ];
        for (text, value) in good {
            assert_eq!(
                decimal(text).map(format_decimal).as_deref(),
                Ok(value),
                "{text}"
            );
        }
        for text in [
            "1.2345678",
            "0.00000049",
            "1e-7",
            "0.30000000000000004",
            "1e-99",
        ] {
            assert_eq!(decimal(text), Err(Places), "{text}");
        }
        for text in ["123456789012345678901234567890123.5", "1e32", "1e999999999"] {
            assert_eq!(decimal(text), Err(Range), "{text}");
        }
        for bad in [
            "", ".", "-", "1e", "1e1.5", "abc", "1.2.3", "inf", "nan", "1_0",
        ] {
            assert_eq!(decimal(bad), Err(Form), "{bad}");
        }
        let of = |value: f64| decimal_of_float(value).map(format_decimal);
        assert_eq!(of(0.1 + 0.2).as_deref(), Ok("0.3"));
        assert_eq!(of(19.99).as_deref(), Ok("19.99"));
        assert_eq!(of(-1234.5).as_deref(), Ok("-1234.5"));
        assert_eq!(
            of(123_456_789_012_345_680.0).as_deref(),
            Ok("123456789012345680")
        );
        assert_eq!(of(0.1234567), Err(Places));
        assert_eq!(of(f64::NAN), Err(Form));
    }

    #[test]
    fn times_are_read_by_the_clock_that_is_named() {
        let bangkok = Zone::named("Asia/Bangkok").ok();
        let read = |text: &str| datetime(text, None).map(format_datetime);
        let good = [
            ("2026-01-05T09:30:00", "2026-01-05T09:30:00"),
            ("2026-01-05t09:30", "2026-01-05T09:30:00"),
            ("2026-1-5 9:30:00", "2026-01-05T09:30:00"),
            (" 2026-01-05 ", "2026-01-05T00:00:00"),
            ("20260105", "2026-01-05T00:00:00"),
            ("2026-01-05 09:30:00.5", "2026-01-05T09:30:00.5"),
            ("2026-01-05 09:30:00,123", "2026-01-05T09:30:00.123"),
            (
                "2026-01-05T09:30:00.123456789",
                "2026-01-05T09:30:00.123456",
            ),
            ("2026-01-05T23:59:60", "2026-01-06T00:00:00"),
        ];
        for (text, value) in good {
            assert_eq!(read(text).as_deref(), Ok(value), "{text}");
        }
        for bad in [
            "",
            "2026-02-30",
            "2026-01-05T",
            "2026-01-05T09",
            "2026-01-05T9:3",
            "2026-13-01T10:00",
            "2026-01-05T24:00:00",
            "2026-01-05T10:60",
            "2026-01-05T10:00:60",
            "26-01-05",
            "2026-01-05T09:30:00.",
            "2026-01-05T09:30:00 Mars",
            "2026-01-05Z",
            "05/01/2026",
            "2026-01-05T09:30:00+7",
            "2026-01-05T09:30:00+25:00",
            "2026-01-05x09:30",
        ] {
            assert_eq!(datetime(bad, bangkok), Err(Form), "{bad}");
        }
        for text in [
            "2025-02-28T19:15:00Z",
            "2025-02-28T19:15:00z",
            "2025-02-28 19:15:00 UTC",
            "2025-02-28T19:15Z",
            "2025-03-01T02:15:00+07:00",
            "2025-03-01T02:15:00+0700",
            "2025-03-01 02:15:00+07",
            "2025-03-01 02:15:00 +0700",
            "2025-03-01T02:15:00+07:00[Asia/Bangkok]",
            "2025-02-28T14:15:00.000-05:00",
        ] {
            assert_eq!(datetime(text, None), Err(Offset), "{text}");
            assert_eq!(date(text, None), Err(Offset), "{text}");
            let there = datetime(text, bangkok).map(format_datetime);
            assert_eq!(there.as_deref(), Ok("2025-03-01T02:15:00"), "{text}");
            let day = Date::parse("2025-03-01").unwrap().to_days();
            assert_eq!(date(text, bangkok), Ok(day), "{text}");
        }
        // Without an offset, the zone changes nothing.
        let day = Date::parse("2026-01-05").unwrap().to_days();
        for text in ["2026-01-05", "2026-1-5", "20260105", "2026-01-05 23:59:59"] {
            assert_eq!(date(text, bangkok), Ok(day), "{text}");
        }
        assert_eq!(date("2026-01-05T09:30:00 Mars", None), Err(Form));
    }

    #[test]
    fn lengths_of_time_are_seconds() {
        assert_eq!(duration("1.5"), Ok(1_500_000));
        assert_eq!(duration(" -3 "), Ok(-3_000_000));
        assert_eq!(duration("inf"), Err(Range));
        assert_eq!(duration("nan"), Err(Range));
        assert_eq!(duration("00:01:30"), Err(Form));
    }
}
