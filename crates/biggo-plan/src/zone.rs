//! Time zones: what the clocks of a place show at a moment. A `datetime` is what a clock
//! shows and carries no zone, so a program names one where moments come in, as the `zone` of
//! `read_csv`, and where they are moved, as in `to_zone`.

use std::fmt;

use chrono::{DateTime, FixedOffset, LocalResult, NaiveDateTime, Offset, TimeDelta, TimeZone};
use chrono_tz::{TZ_VARIANTS, Tz};

use crate::Quoted;

/// A place in the database of time zones, which is part of the executable, or a fixed
/// distance from UTC.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Place(Tz),
    /// Seconds east of UTC.
    Fixed(FixedOffset),
}

impl Zone {
    /// The zone that `name` names: a place as in `Asia/Bangkok`, `UTC`, or a distance from
    /// UTC as in `+07:00`. The error says which names are close.
    pub fn named(name: &str) -> Result<Zone, String> {
        if let Ok(place) = name.parse::<Tz>() {
            return Ok(Zone::Place(place));
        }
        if name.starts_with(['+', '-'])
            && let Some(seconds) = offset(name)
            && let Some(offset) = FixedOffset::east_opt(seconds)
        {
            return Ok(Zone::Fixed(offset));
        }
        let wanted = name.trim().to_ascii_lowercase().replace(' ', "_");
        let near = |place: &&Tz| {
            let known = place.name().to_ascii_lowercase();
            let city = known.rsplit('/').next().unwrap_or(&known);
            !wanted.is_empty() && (known == wanted || wanted.rsplit('/').next() == Some(city))
        };
        Err(match TZ_VARIANTS.iter().find(near) {
            Some(place) => {
                let place = place.name();
                format!(
                    "there is no time zone {}; did you mean {place:?}?",
                    Quoted(name)
                )
            }
            None => format!(
                "there is no time zone {}; one is named by a place, as in \
                 \"Asia/Bangkok\", by \"UTC\", or by its distance from UTC, as in \"+07:00\"",
                Quoted(name)
            ),
        })
    }

    /// Seconds that the clocks of the zone are ahead of UTC at a moment given in UTC.
    fn ahead(self, moment: &NaiveDateTime) -> i64 {
        let offset = match self {
            Zone::Place(place) => place.offset_from_utc_datetime(moment).fix(),
            Zone::Fixed(offset) => offset,
        };
        i64::from(offset.local_minus_utc())
    }

    /// What the clocks of the zone show at a moment. Both are in microseconds, the moment
    /// since the start of 1970 in UTC. `None` if it is out of range.
    pub fn local(self, moment: i64) -> Option<i64> {
        let utc = DateTime::from_timestamp_micros(moment)?.naive_utc();
        moment.checked_add(self.ahead(&utc) * 1_000_000)
    }

    /// The moment, in UTC, at which the clocks of the zone show `clock`: the inverse of
    /// `local`. When clocks are set back they show an hour twice, and the first time is
    /// meant. When they are set forward they pass over an hour: a time in it is taken as if
    /// they had not been set yet, which gives a moment as long after the change.
    pub fn utc(self, clock: i64) -> Option<i64> {
        let shown = DateTime::from_timestamp_micros(clock)?.naive_utc();
        let ahead = match self {
            Zone::Fixed(offset) => i64::from(offset.local_minus_utc()),
            Zone::Place(place) => match place.offset_from_local_datetime(&shown) {
                LocalResult::Single(offset) | LocalResult::Ambiguous(offset, _) => {
                    i64::from(offset.fix().local_minus_utc())
                }
                LocalResult::None => self.ahead(&shown.checked_sub_signed(TimeDelta::days(1))?),
            },
        };
        clock.checked_sub(ahead * 1_000_000)
    }
}

/// The name by which `Zone::named` finds the zone.
impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Zone::Place(place) => f.write_str(place.name()),
            Zone::Fixed(offset) => write!(f, "{offset}"),
        }
    }
}

impl fmt::Debug for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

/// The seconds of a distance from UTC, written `+07`, `+0700`, `+07:00` or `+07:00:00`.
pub(crate) fn offset(text: &str) -> Option<i32> {
    let (sign, rest) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let two = |text: &str| -> Option<i32> {
        let digits = text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| text.parse().ok()).flatten()
    };
    let parts: Vec<&str> = match (rest.contains(':'), rest.len()) {
        (true, _) => rest.split(':').collect(),
        (false, 4) if rest.is_ascii() => vec![&rest[..2], &rest[2..]],
        _ => vec![rest],
    };
    let (hours, minutes, seconds) = match parts[..] {
        [hours] => (two(hours)?, 0, 0),
        [hours, minutes] => (two(hours)?, two(minutes)?, 0),
        [hours, minutes, seconds] => (two(hours)?, two(minutes)?, two(seconds)?),
        _ => return None,
    };
    let ahead = hours * 3600 + minutes * 60 + seconds;
    (hours <= 18 && minutes < 60 && seconds < 60).then_some(sign * ahead)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scalar::{format_datetime, parse_datetime};

    fn at(text: &str) -> i64 {
        parse_datetime(text).unwrap()
    }

    #[test]
    fn zones_have_names() {
        for name in [
            "Asia/Bangkok",
            "UTC",
            "America/New_York",
            "+07:00",
            "-03:30",
        ] {
            assert_eq!(Zone::named(name).unwrap().to_string(), name);
        }
        assert_eq!(Zone::named("+0530").unwrap().to_string(), "+05:30");
        let hint = |name: &str| Zone::named(name).unwrap_err();
        assert!(hint("bangkok").ends_with("did you mean \"Asia/Bangkok\"?"));
        assert!(hint("asia/bangkok").ends_with("did you mean \"Asia/Bangkok\"?"));
        assert!(hint("New York").ends_with("did you mean \"America/New_York\"?"));
        for bad in ["", "Mars", "+7", "+25:00", "+07:60", "07:00"] {
            assert!(hint(bad).contains("named by a place"), "{bad}");
        }
    }

    #[test]
    fn clocks_follow_their_zone() {
        let cases = [
            ("Asia/Bangkok", "2025-02-28T19:15:00", "2025-03-01T02:15:00"),
            ("+07:00", "2025-02-28T19:15:00", "2025-03-01T02:15:00"),
            ("UTC", "2025-02-28T19:15:00", "2025-02-28T19:15:00"),
            ("Asia/Kolkata", "2025-06-01T00:00:00", "2025-06-01T05:30:00"),
            // Winter and summer time.
            ("Europe/Paris", "2025-01-01T12:00:00", "2025-01-01T13:00:00"),
            ("Europe/Paris", "2025-07-01T12:00:00", "2025-07-01T14:00:00"),
            (
                "America/New_York",
                "2026-03-08T07:00:00",
                "2026-03-08T03:00:00",
            ),
            (
                "America/New_York",
                "2060-07-01T12:00:00",
                "2060-07-01T08:00:00",
            ),
        ];
        for (name, utc, local) in cases {
            let zone = Zone::named(name).unwrap();
            assert_eq!(
                format_datetime(zone.local(at(utc)).unwrap()),
                local,
                "{name}"
            );
            assert_eq!(format_datetime(zone.utc(at(local)).unwrap()), utc, "{name}");
        }
    }

    #[test]
    fn a_change_of_the_clocks_has_one_answer() {
        let zone = Zone::named("America/New_York").unwrap();
        let utc = |clock: &str| format_datetime(zone.utc(at(clock)).unwrap());
        // From 2 to 1 o'clock on 1 November 2026: 1:30 comes twice, in summer time first.
        assert_eq!(utc("2026-11-01T01:30:00"), "2026-11-01T05:30:00");
        assert_eq!(utc("2026-11-01T02:30:00"), "2026-11-01T07:30:00");
        // From 2 to 3 o'clock on 8 March 2026: there is no 2:30.
        assert_eq!(utc("2026-03-08T02:30:00"), "2026-03-08T07:30:00");
        assert_eq!(zone.local(i64::MAX), None);
        assert_eq!(zone.utc(i64::MIN), None);
    }
}
