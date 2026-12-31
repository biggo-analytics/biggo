//! How a source writes its numbers and dates, where the call that reads it says that it is in
//! another way than the one that `read` takes.

use std::fmt;
use std::sync::Arc;

use crate::dates::{Era, Pattern};
use crate::read::{self, Read, Unread};
use crate::zone::Zone;
use crate::{DataType, Quoted, Scalar, text};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spelling {
    /// The zone whose clocks a time that comes with its offset from UTC is read by.
    pub zone: Option<Zone>,
    /// The mark before the fraction of a number. Where it is named, numbers can be written as
    /// people write them, as `parse_number` takes them.
    pub decimal: Option<char>,
    /// The form of the dates.
    pub date: Option<Arc<Pattern>>,
    /// The form of the dates with a time of day.
    pub datetime: Option<Arc<Pattern>>,
}

/// The longest number that is given its point without a new text being made for it.
const SHORT: usize = 32;

/// A number of digits with a comma before its fraction, with a point in its place. `None` if
/// something else is in it.
fn with_point<'t>(text: &str, room: &'t mut [u8; SHORT]) -> Option<&'t str> {
    let written = room.get_mut(..text.len())?;
    let mut marks = 0;
    for (byte, to) in text.bytes().zip(written.iter_mut()) {
        *to = match byte {
            b'0'..=b'9' | b'-' => byte,
            b',' => {
                marks += 1;
                b'.'
            }
            _ => return None,
        };
    }
    match marks <= 1 {
        true => std::str::from_utf8(written).ok(),
        false => None,
    }
}

impl Spelling {
    /// The spelling of a source of which no more is known than the zone.
    pub fn plain(zone: Option<Zone>) -> Self {
        Spelling {
            zone,
            ..Spelling::default()
        }
    }

    /// Whether `read` takes everything as it is written.
    pub fn is_plain(&self) -> bool {
        self.decimal.is_none() && self.date.is_none() && self.datetime.is_none()
    }

    /// What `read` makes of a number once that is written plainly.
    fn number<T>(&self, text: &str, read: impl Fn(&str) -> Read<T>) -> Read<T> {
        let Some(mark) = self.decimal else {
            return read(text);
        };
        let digits = read::ascii_digits(text);
        let text = digits.as_ref();
        let room = &mut [0; SHORT];
        let plain = match mark {
            '.' => Some(text),
            _ => with_point(text, room),
        };
        match plain.map(&read) {
            None | Some(Err(Unread::Form)) => {}
            Some(known) => return known,
        }
        match text::plain_number(text, mark) {
            Some(plain) => read(&plain),
            // Such as `NaN`.
            None if !text.bytes().any(|byte| byte.is_ascii_digit()) => read(text),
            None => Err(Unread::Form),
        }
    }

    pub fn int(&self, text: &str) -> Read<i64> {
        self.number(text, read::int)
    }

    pub fn float(&self, text: &str) -> Read<f64> {
        self.number(text, read::float)
    }

    pub fn decimal(&self, text: &str) -> Read<i128> {
        self.number(text, read::decimal)
    }

    pub fn duration(&self, text: &str) -> Read<i64> {
        self.number(text, read::duration)
    }

    pub fn date(&self, text: &str) -> Read<i32> {
        match &self.date {
            None => read::date(text, self.zone),
            Some(form) => form.parse_date(text.trim()).ok_or(Unread::Pattern),
        }
    }

    pub fn datetime(&self, text: &str) -> Read<i64> {
        match &self.datetime {
            None => read::datetime(text, self.zone),
            Some(form) => form.parse_datetime(text.trim()).ok_or(Unread::Pattern),
        }
    }

    /// Reads a text as a value of the type `dtype`, as `read::value` does.
    pub fn value(&self, text: &str, dtype: DataType) -> Read<Scalar> {
        if self.is_plain() || text.trim().is_empty() {
            return read::value(text, dtype, self.zone);
        }
        Ok(match dtype {
            DataType::Str | DataType::Bool => return read::value(text, dtype, self.zone),
            DataType::Int => Scalar::Int(self.int(text)?),
            DataType::Float => Scalar::Float(self.float(text)?),
            DataType::Decimal => Scalar::Decimal(self.decimal(text)?),
            DataType::Date => Scalar::Date(self.date(text)?),
            DataType::DateTime => Scalar::DateTime(self.datetime(text)?),
            DataType::Duration => Scalar::Duration(self.duration(text)?),
        })
    }
}

/// Shows what is not the usual way, each with a space before it.
impl fmt::Display for Spelling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(mark) = self.decimal {
            write!(f, " decimal {}", Quoted(&mark.to_string()))?;
        }
        for (form, what) in [(&self.date, "dates"), (&self.datetime, "datetimes")] {
            if let Some(form) = form {
                write!(f, " {what} {}", Quoted(form.text()))?;
                if form.era() == Era::Buddhist {
                    f.write_str(" buddhist")?;
                }
            }
        }
        if let Some(zone) = &self.zone {
            write!(f, " zone {zone}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(mark: char) -> Spelling {
        Spelling {
            decimal: Some(mark),
            ..Spelling::default()
        }
    }

    #[test]
    fn numbers_are_read_exactly_with_either_mark() {
        let comma = with(',');
        assert_eq!(comma.float("1234,5"), Ok(1234.5));
        assert_eq!(comma.float("๑.๒๓๔,๕"), Ok(1234.5));
        assert_eq!(comma.float("๑.๒"), Err(Unread::Form));
        assert_eq!(comma.float("-0,1"), Ok(-0.1));
        assert_eq!(comma.float("1.234,5"), Ok(1234.5));
        assert_eq!(comma.float("1.234.567"), Ok(1_234_567.0));
        assert_eq!(comma.int("1.234"), Ok(1234));
        assert_eq!(
            comma.int("9.007.199.254.740.993"),
            Ok(9_007_199_254_740_993)
        );
        assert_eq!(comma.int("12,5"), Err(Unread::Fraction));
        // More digits than a float holds.
        assert_eq!(
            comma.decimal("12.345.678.901.234.567,891234"),
            Ok(12_345_678_901_234_567_891_234)
        );
        assert_eq!(comma.decimal("0,1234567"), Err(Unread::Places));

        let point = with('.');
        assert_eq!(point.float("1,234.5"), Ok(1234.5));
        assert_eq!(point.float("1234.5"), Ok(1234.5));
        assert_eq!(point.float("฿1,234.50"), Ok(1234.5));
        assert_eq!(point.float("(12.5)"), Ok(-12.5));
        assert_eq!(point.float("45%"), Ok(0.45));
        assert_eq!(point.decimal("45%"), Ok(450_000));
        assert_eq!(point.int("1,234"), Ok(1234));
        assert!(point.float("NaN").unwrap().is_nan());
        for wrong in ["12,34", "1.2.3", "abc", "1,2,3", "", "-", ",", "1-2"] {
            assert_eq!(point.float(wrong), Err(Unread::Form), "{wrong}");
        }
        for wrong in ["1,2,3", "1.23", "abc", "--1", "1-2", ","] {
            assert_eq!(comma.float(wrong), Err(Unread::Form), "{wrong}");
        }
    }

    #[test]
    fn numbers_are_what_parse_number_makes_of_them() {
        let digits = "0123456789";
        let mut seed = 1u64;
        let mut below = |limit: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % limit
        };
        for _ in 0..20_000 {
            let length = below(12) + 1;
            let text: String = (0..length)
                .map(|_| match below(4) {
                    0 => ['.', ',', '-', '%', ' ', '('][below(6)],
                    _ => digits.as_bytes()[below(10)].into(),
                })
                .collect();
            for mark in ['.', ','] {
                let known = text::parse_number(&text, mark);
                assert_eq!(with(mark).float(&text).ok(), known, "{text:?} with {mark}");
            }
        }
    }

    #[test]
    fn dates_are_read_in_their_form_only() {
        let form = |text: &str, era| Some(Arc::new(Pattern::new(text, era).unwrap()));
        let spelling = Spelling {
            date: form("%d/%m/%Y", Era::Buddhist),
            datetime: form("%d/%m/%Y %H:%M", Era::Common),
            ..Spelling::default()
        };
        let day = |text: &str| read::date(text, None).unwrap();
        assert_eq!(spelling.date("31/12/2569"), Ok(day("2026-12-31")));
        assert_eq!(spelling.date(" 1/2/2569 "), Ok(day("2026-02-01")));
        assert_eq!(spelling.date("29/02/2567"), Ok(day("2024-02-29")));
        assert_eq!(spelling.date("2026-12-31"), Err(Unread::Pattern));
        assert_eq!(spelling.date("31/02/2569"), Err(Unread::Pattern));
        assert_eq!(
            spelling.datetime("31/12/2026 23:45"),
            read::datetime("2026-12-31 23:45", None)
        );
        assert_eq!(spelling.datetime("31/12/2026"), Err(Unread::Pattern));
        assert_eq!(
            spelling.to_string(),
            " dates \"%d/%m/%Y\" buddhist datetimes \"%d/%m/%Y %H:%M\""
        );
    }
}
