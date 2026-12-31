//! Text functions on single values. The engine and the virtual machine both compute with
//! these, so a function gives the same answer on a column as on a value.

use std::sync::Arc;

use regex::Regex;

use crate::Quoted;

/// The longest string that padding may produce.
pub const MAX_PADDED: i64 = 1_000_000;

/// The byte offset of the character at `index`, or the length of `text` if it is shorter.
fn offset(text: &str, index: usize) -> usize {
    match text.char_indices().nth(index) {
        Some((at, _)) => at,
        None => text.len(),
    }
}

/// The part of `text` that starts at character `start` and is `length` characters long, or
/// runs to the end. A negative `start` counts from the end. A position outside the text is
/// brought to its nearest end, so the result is shorter rather than an error.
pub fn substring(text: &str, start: i64, length: Option<i64>) -> &str {
    let chars = text.chars().count() as i64;
    let start = match start < 0 {
        true => chars.saturating_add(start).max(0),
        false => start.min(chars),
    };
    let end = match length {
        Some(length) => start.saturating_add(length.max(0)).min(chars),
        None => chars,
    };
    let from = offset(text, start as usize);
    let to = from + offset(&text[from..], (end - start) as usize);
    &text[from..to]
}

/// `text` with every `from` replaced by `to`. An empty `from` matches nothing.
pub fn replace(text: &str, from: &str, to: &str) -> String {
    match from.is_empty() {
        true => text.to_string(),
        false => text.replace(from, to),
    }
}

/// The pieces of `text` between its separators. An empty separator splits nothing.
pub fn split<'t>(text: &'t str, separator: &str) -> Vec<&'t str> {
    match separator.is_empty() {
        true => vec![text],
        false => text.split(separator).collect(),
    }
}

/// The piece of `text` at `index`, counted from 0, or from the last piece when negative.
/// `None` if there are not that many pieces.
pub fn split_part<'t>(text: &'t str, separator: &str, index: i64) -> Option<&'t str> {
    if separator.is_empty() {
        return matches!(index, 0 | -1).then_some(text);
    }
    match index < 0 {
        true => text
            .rsplit(separator)
            .nth(usize::try_from(-(index + 1)).ok()?),
        false => text.split(separator).nth(usize::try_from(index).ok()?),
    }
}

/// `text` made `width` characters long by adding `fill` before or after it, repeated and cut
/// as needed. A text that is already that long is returned as it is, and so is any text when
/// `fill` is empty.
pub fn pad(text: &str, width: i64, fill: &str, before: bool) -> Result<String, String> {
    let have = text.chars().count() as i64;
    if width <= have || fill.is_empty() {
        return Ok(text.to_string());
    }
    if width > MAX_PADDED {
        return Err(format!(
            "cannot pad a string to {width} characters; the most is {MAX_PADDED}"
        ));
    }
    let padding = fill.chars().cycle().take((width - have) as usize);
    let mut padded = String::with_capacity(text.len() + (width - have) as usize);
    match before {
        true => {
            padded.extend(padding);
            padded.push_str(text);
        }
        false => {
            padded.push_str(text);
            padded.extend(padding);
        }
    }
    Ok(padded)
}

/// Where `part` first occurs in `text`, counted in characters from 0.
pub fn index_of(text: &str, part: &str) -> Option<i64> {
    let at = text.find(part)?;
    Some(text[..at].chars().count() as i64)
}

/// `text` without the characters of `chars` at its start, at its end, or both. With no
/// `chars`, what is cut is whitespace.
pub fn trim<'t>(text: &'t str, chars: Option<&str>, start: bool, end: bool) -> &'t str {
    let cut = |c: char| match chars {
        Some(chars) => chars.contains(c),
        None => c.is_whitespace(),
    };
    let text = if start {
        text.trim_start_matches(cut)
    } else {
        text
    };
    if end {
        text.trim_end_matches(cut)
    } else {
        text
    }
}

/// The first `count` characters of `text`, or the last.
pub fn edge(text: &str, count: i64, first: bool) -> &str {
    let count = count.max(0);
    match first {
        true => substring(text, 0, Some(count)),
        false => {
            let chars = text.chars().count() as i64;
            substring(text, (chars - count).max(0), None)
        }
    }
}

/// `text` written `count` times over.
pub fn repeat(text: &str, count: i64) -> Result<String, String> {
    let count = count.max(0);
    let length = (text.chars().count() as i64).saturating_mul(count);
    if length > MAX_PADDED {
        return Err(format!(
            "cannot repeat a string to {length} characters; the most is {MAX_PADDED}"
        ));
    }
    Ok(text.repeat(count as usize))
}

/// `text` with its characters in the opposite order.
pub fn reverse(text: &str) -> String {
    text.chars().rev().collect()
}

/// `text` with the first letter of each word in upper case and the rest in lower case. A
/// word is a run of letters and digits.
pub fn title(text: &str) -> String {
    let mut titled = String::with_capacity(text.len());
    let mut inside = false;
    for c in text.chars() {
        match (c.is_alphanumeric(), inside) {
            (true, false) => titled.extend(c.to_uppercase()),
            (true, true) => titled.extend(c.to_lowercase()),
            (false, _) => titled.push(c),
        }
        inside = c.is_alphanumeric();
    }
    titled
}

/// Puts `separator` between every three digits of a whole number, counted from the right.
fn grouped(digits: &str, separator: &str) -> String {
    let mut text = String::with_capacity(digits.len() + digits.len() / 3 * separator.len());
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push_str(separator);
        }
        text.push(digit);
    }
    text
}

/// A number from its sign, the digits before the point, and the digits after it.
fn written(negative: bool, whole: &str, fraction: &str, separator: &str) -> String {
    let zero = whole
        .bytes()
        .chain(fraction.bytes())
        .all(|digit| digit == b'0');
    let mut text = String::new();
    // What rounds to zero is written without a sign.
    if negative && !zero {
        text.push('-');
    }
    text.push_str(&grouped(whole, separator));
    if !fraction.is_empty() {
        text.push('.');
        text.push_str(fraction);
    }
    text
}

/// The most digits after the point that a formatted number can have.
const MAX_DECIMALS: i64 = 15;

/// The number of digits that a program wants after the point, or what is wrong with it.
pub fn decimals(count: i64) -> Result<i64, String> {
    match (0..=MAX_DECIMALS).contains(&count) {
        true => Ok(count),
        false => Err(format!(
            "the number of decimals is from 0 to {MAX_DECIMALS}, not {count}"
        )),
    }
}

/// A float with `decimals` digits after the point, rounded as `round` rounds, and with
/// `separator` between the thousands.
pub fn format_float(value: f64, decimals: i64, separator: &str) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let decimals = decimals.clamp(0, MAX_DECIMALS) as usize;
    let scale = 10f64.powi(decimals as i32);
    let scaled = (value * scale).round();
    let rounded = if scaled.is_finite() {
        scaled / scale
    } else {
        value
    };
    let digits = format!("{:.decimals$}", rounded.abs());
    let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
    written(rounded < 0.0, whole, fraction, separator)
}

/// A whole number, likewise. `scale` is the power of ten that `value` is multiplied by, 0
/// for an int and more for a decimal, whose digits after the point it gives exactly.
pub fn format_exact(value: i128, scale: u32, decimals: i64, separator: &str) -> String {
    let decimals = decimals.clamp(0, MAX_DECIMALS) as u32;
    let mut digits = value.unsigned_abs();
    let mut have = scale;
    // Digits past the last one wanted are rounded away, halves away from zero.
    if have > decimals {
        let unit = 10u128.pow(have - decimals);
        digits = (digits + unit / 2) / unit;
        have = decimals;
    }
    let unit = 10u128.pow(have);
    let whole = (digits / unit).to_string();
    let mut fraction = match have {
        0 => String::new(),
        have => format!("{:0width$}", digits % unit, width = have as usize),
    };
    fraction.extend(std::iter::repeat_n('0', (decimals - have) as usize));
    written(value < 0, &whole, &fraction, separator)
}

/// What a SQL `LIKE` pattern matches: `%` stands for any run of characters, `_` for any one,
/// and a backslash makes the next character plain. The usual forms do not need a regular
/// expression, which takes several times as long.
#[derive(Clone, Debug)]
pub enum Like {
    /// `text%`, `%text`, `%text%`, and a pattern without a `%`.
    Starts(Arc<str>),
    Ends(Arc<str>),
    Contains(Arc<str>),
    Is(Arc<str>),
    Other(Regex),
}

impl Like {
    pub fn new(pattern: &str) -> Result<Like, String> {
        // The plain texts between the runs of `%`.
        let mut plain = vec![String::new()];
        let mut source = String::from("(?s)^");
        let mut any_one = false;
        let mut chars = pattern.chars();
        while let Some(c) = chars.next() {
            let c = match c {
                '%' => {
                    source.push_str(".*");
                    plain.push(String::new());
                    continue;
                }
                '_' => {
                    source.push('.');
                    any_one = true;
                    continue;
                }
                '\\' => match chars.next() {
                    Some(plain) => plain,
                    None => return Err(format!("the pattern `{pattern}` ends in a backslash")),
                },
                c => c,
            };
            source.push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
            plain.last_mut().expect("never empty").push(c);
        }
        let whole = plain.len() == 1;
        let (from_start, to_end) = (!plain[0].is_empty(), !plain[plain.len() - 1].is_empty());
        let mut parts = plain.into_iter().filter(|part| !part.is_empty());
        let part: Arc<str> = parts.next().unwrap_or_default().into();
        if !any_one && parts.next().is_none() {
            return Ok(match (whole, from_start, to_end) {
                (true, ..) => Like::Is(part),
                (_, true, _) => Like::Starts(part),
                (_, _, true) => Like::Ends(part),
                _ => Like::Contains(part),
            });
        }
        source.push('$');
        let regex = Regex::new(&source);
        regex
            .map(Like::Other)
            .map_err(|_| format!("`{pattern}` is too long a pattern"))
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            Like::Starts(part) => text.starts_with(&**part),
            Like::Ends(part) => text.ends_with(&**part),
            Like::Contains(part) => text.contains(&**part),
            Like::Is(whole) => text == &**whole,
            Like::Other(regex) => regex.is_match(text),
        }
    }
}

/// The SHA-256 digest of the bytes of `text`, as 64 hexadecimal digits, and the MD5 digest
/// as 32.
pub fn sha256(text: &str) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(text.as_bytes()))
}

pub fn md5(text: &str) -> String {
    use md5::Digest;
    hex(&md5::Md5::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        for digit in [byte >> 4, byte & 0xF] {
            text.push(char::from(b"0123456789abcdef"[usize::from(digit)]));
        }
    }
    text
}

/// How many letters have to be put in, taken out, changed, or swapped with the next one to
/// make one word of the other.
fn distance(from: &[char], to: &[char]) -> usize {
    let mut above: Vec<usize> = Vec::new();
    let mut last: Vec<usize> = (0..=to.len()).collect();
    for (row, &a) in from.iter().enumerate() {
        let mut next = vec![row + 1];
        for (column, &b) in to.iter().enumerate() {
            let changed = last[column] + usize::from(a != b);
            let mut least = changed.min(last[column + 1] + 1).min(next[column] + 1);
            if row > 0 && column > 0 && a == to[column - 1] && b == from[row - 1] {
                least = least.min(above[column - 1] + 1);
            }
            next.push(least);
        }
        above = std::mem::replace(&mut last, next);
    }
    last[to.len()]
}

/// The name among `known` that someone who wrote `name` probably meant: the same but for
/// letter case or what stands between its words, or a slip or two away, as `totl` is from
/// `total`. The longer the name, the more slips it may have.
pub fn nearest<'k>(name: &str, known: impl IntoIterator<Item = &'k str>) -> Option<&'k str> {
    let plain = |name: &str| -> Vec<char> {
        let letters = name.chars().filter(|c| !matches!(c, '_' | '-' | ' '));
        letters.flat_map(char::to_lowercase).collect()
    };
    let wanted = plain(name);
    let slips = match wanted.len() {
        0..=2 => 0,
        3..=5 => 1,
        6..=8 => 2,
        _ => 3,
    };
    let near = known.into_iter().filter_map(|known| {
        let other = plain(known);
        // Most names are too short or too long, which is quick to see.
        let near = wanted.len().abs_diff(other.len()) <= slips && !wanted.is_empty();
        let away = near.then(|| distance(&wanted, &other))?;
        (away <= slips).then_some((away, known))
    });
    near.min_by_key(|(away, _)| *away).map(|(_, known)| known)
}

/// The truth value that `text` spells out, in any letter case and with space around it.
pub fn to_bool(text: &str) -> Option<bool> {
    let digits = crate::read::ascii_digits(text);
    let text = digits.trim();
    match text {
        "จริง" | "ใช่" => return Some(true),
        "เท็จ" | "ไม่ใช่" => return Some(false),
        _ => {}
    }
    let is = |words: &[&str]| words.iter().any(|word| text.eq_ignore_ascii_case(word));
    if is(&["true", "t", "yes", "y", "on", "1"]) {
        Some(true)
    } else if is(&["false", "f", "no", "n", "off", "0"]) {
        Some(false)
    } else {
        None
    }
}

/// The codes of the currencies that are in use, as ISO 4217 lists them.
const CURRENCIES: &str = "AED AFN ALL AMD ANG AOA ARS AUD AWG AZN BAM BBD BDT BGN BHD BIF BMD \
    BND BOB BRL BSD BTN BWP BYN BZD CAD CDF CHF CLP CNY COP CRC CUP CVE CZK DJF DKK DOP DZD EGP \
    ERN ETB EUR FJD FKP GBP GEL GHS GIP GMD GNF GTQ GYD HKD HNL HTG HUF IDR ILS INR IQD IRR ISK \
    JMD JOD JPY KES KGS KHR KMF KPW KRW KWD KYD KZT LAK LBP LKR LRD LSL LYD MAD MDL MGA MKD MMK \
    MNT MOP MRU MUR MVR MWK MXN MYR MZN NAD NGN NIO NOK NPR NZD OMR PAB PEN PGK PHP PKR PLN PYG \
    QAR RON RSD RUB RWF SAR SBD SCR SDG SEK SGD SHP SLE SOS SRD SSP STN SYP SZL THB TJS TMT TND \
    TOP TRY TTD TWD TZS UAH UGX USD UYU UZS VES VND VUV WST XAF XCD XCG XOF \
    XPF YER ZAR ZMW ZWG";

/// Whether `word` stands for a currency: a sign, which may have letters before it, as in
/// `US$`, a code in capitals, or the Thai word for the baht.
fn is_currency(word: &str) -> bool {
    let sign = |c: char| matches!(c, '$' | '¢'..='¥' | '฿' | '៛' | '৳' | '\u{20a0}'..='\u{20cf}' | '﷼' | '＄' | '￡' | '￥' | '￦');
    match word.strip_suffix(sign) {
        Some(letters) => letters.len() <= 3 && letters.bytes().all(|b| b.is_ascii_uppercase()),
        None => word == "บาท" || CURRENCIES.split_ascii_whitespace().any(|code| code == word),
    }
}

/// The mark between the whole part of a number and its fraction that `text` names.
pub fn decimal_mark(text: &str) -> Result<char, String> {
    match text {
        "." => Ok('.'),
        "," => Ok(','),
        _ => Err(format!(
            "`decimal` is the mark before the fraction of a number, \".\" or \",\"; found {}",
            Quoted(text)
        )),
    }
}

/// The digits of a whole number without the marks between its thousands: `1,234,567`, or
/// `12,34,567` as in India. `None` if the marks do not stand where they should, for then they
/// may mean something else: `12,90` is twelve and ninety hundredths to someone.
fn ungrouped(whole: &str, decimal: char) -> Option<String> {
    let Some(mark) = whole.chars().find(|c| !c.is_ascii_digit()) else {
        return Some(whole.to_string());
    };
    let thousands = if decimal == ',' { '.' } else { ',' };
    let spaces = [' ', '\u{a0}', '\u{2009}', '\u{202f}', '\'', '’', '_'];
    if mark != thousands && !spaces.contains(&mark) {
        return None;
    }
    let groups: Vec<&str> = whole.split(mark).collect();
    let (first, rest) = groups.split_first()?;
    let (last, middle) = rest.split_last()?;
    let of = |length: usize| middle.iter().all(|group| group.len() == length);
    let placed = ((1..=3).contains(&first.len()) && of(3))
        || ((1..=2).contains(&first.len()) && of(2) && mark == ',');
    let digits = |group: &&str| group.bytes().all(|byte| byte.is_ascii_digit());
    let fits = placed && last.len() == 3 && !first.starts_with('0') && groups.iter().all(digits);
    fits.then(|| groups.concat())
}

/// A number as people write it: with marks between its thousands (`1,234.5`), a percent sign
/// (`45%` is 0.45), the sign or the code of a currency, and for a negative amount a minus on
/// either side or parentheses (`(120)`). `decimal` is the mark before the fraction. `None`
/// for anything else.
pub fn parse_number(text: &str, decimal: char) -> Option<f64> {
    // The words that are floats too, such as `inf`, are not numbers of this kind.
    let value: f64 = plain_number(text, decimal)?.parse().ok()?;
    value.is_finite().then_some(value)
}

/// The same number as `read` takes it: `-1234.5`, or `45e-2` for a percentage.
pub fn plain_number(text: &str, decimal: char) -> Option<String> {
    let digits = crate::read::ascii_digits(text);
    let text = digits.as_ref();
    let (mut text, mut negative) = (text.trim(), false);
    let (mut signed, mut unit, mut percent) = (false, false, false);
    // What stands around the number, from the outside in, and each of it once.
    loop {
        let inside = text
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'));
        let bare = if let Some(rest) = inside.filter(|_| !signed) {
            (signed, negative) = (true, true);
            rest
        } else if let Some(rest) = text.strip_prefix(['-', '−', '+']).filter(|_| !signed) {
            (signed, negative) = (true, !text.starts_with('+'));
            rest
        } else if let Some(rest) = text.strip_suffix(['-', '−']).filter(|_| !signed) {
            (signed, negative) = (true, true);
            rest
        } else if let Some(rest) = text.strip_suffix('%').filter(|_| !unit) {
            (unit, percent) = (true, true);
            rest
        } else if !unit && text.contains(|c: char| c.is_ascii_digit()) {
            // A sign may stand between the currency and the number, and so may a parenthesis.
            let digit = |c: char| {
                c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '−' | '+' | '(' | ')')
            };
            let start = text.find(digit).unwrap_or(0);
            let end = text.rfind(digit).map_or(text.len(), |last| {
                last + text[last..].chars().next().map_or(0, char::len_utf8)
            });
            let (before, after) = (text[..start].trim(), text[end..].trim());
            let word = match (before.is_empty(), after.is_empty()) {
                (true, true) => break,
                (false, true) => before,
                (true, false) => after,
                (false, false) => return None,
            };
            if !is_currency(word) {
                return None;
            }
            unit = true;
            &text[start..end]
        } else {
            break;
        };
        text = bare.trim();
    }
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (whole, fraction) = mantissa.split_once(decimal).unwrap_or((mantissa, ""));
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let whole = ungrouped(whole, decimal)?;
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let exponent = exponent.checked_sub(if percent { 2 } else { 0 })?;
    let mut plain = String::with_capacity(whole.len() + fraction.len() + 2);
    plain.push_str(if negative { "-" } else { "" });
    plain.push_str(&whole);
    if !fraction.is_empty() {
        plain.push('.');
        plain.push_str(fraction);
    }
    if exponent != 0 {
        plain.push_str(&format!("e{exponent}"));
    }
    Some(plain)
}

/// Compiles a regular expression. The error says what is wrong with `pattern` on one line.
pub fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|err| {
        // The library draws the pattern with a marker under the fault, over several lines.
        let text = err.to_string();
        let reason = text.rsplit("error: ").next().unwrap_or(&text).trim();
        format!("`{pattern}` is not a regular expression: {reason}")
    })
}

/// Checks that `regex` has a group numbered `group`, where 0 is the whole match.
pub fn regex_group(regex: &Regex, group: i64) -> Result<usize, String> {
    let groups = regex.captures_len() - 1;
    match usize::try_from(group) {
        Ok(group) if group <= groups => Ok(group),
        _ => {
            let has = match groups {
                0 => "no groups".to_string(),
                1 => "1 group".to_string(),
                n => format!("{n} groups"),
            };
            Err(format!(
                "there is no group {group}: `{}` has {has}",
                regex.as_str()
            ))
        }
    }
}

/// The first match of `regex` in `text`, or the part of it that group `group` matched.
pub fn regex_extract<'t>(regex: &Regex, text: &'t str, group: usize) -> Option<&'t str> {
    Some(regex.captures(text)?.get(group)?.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_people_write_them() {
        let good = [
            ("1,234.50", 1234.5),
            ("1234.5", 1234.5),
            ("1,234,567", 1_234_567.0),
            ("12,34,567.8", 1_234_567.8),
            ("1 234.50", 1234.5),
            ("1\u{a0}234\u{a0}567", 1_234_567.0),
            ("1'234.50", 1234.5),
            ("1_000", 1000.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("1.5e3", 1500.0),
            ("1e3", 1000.0),
            ("45%", 0.45),
            ("33.3 %", 0.333),
            ("(120)", -120.0),
            ("-120", -120.0),
            ("−120", -120.0),
            ("1,234.50-", -1234.5),
            ("+7", 7.0),
            ("$5.00", 5.0),
            ("-$5.00", -5.0),
            ("$-5.00", -5.0),
            ("($5.00)", -5.0),
            ("฿(1,234.50)", -1234.5),
            ("(1,000.00) €", -1000.0),
            ("฿1,234.50", 1234.5),
            ("1,500 บาท", 1500.0),
            ("US$ 12", 12.0),
            ("THB 1,500", 1500.0),
            ("1,500.25 THB", 1500.25),
            (" 17 ", 17.0),
        ];
        for (text, value) in good {
            assert_eq!(parse_number(text, '.'), Some(value), "{text}");
        }
        let bad = [
            "",
            "-",
            ".",
            "%",
            "()",
            "1,",
            "1,,2",
            "1.2.3",
            "12abc",
            "12 kg",
            "12 (kg)",
            "(12",
            "-(12)",
            "€ (12) €",
            "twelve",
            "inf",
            "nan",
            "12,90",
            "7,5",
            "0,99",
            "0,123",
            "1.234,50",
            "1.5,5",
            "1,234.5,6",
            "1,,234",
            ",234",
            "1,234,",
            "1,2345",
            "1 2",
            "--5",
            "(-5)",
            "(5",
            "5)",
            "$5 THB",
            "top 10",
            "5%%",
            "1e",
            "e5",
            "1e999",
            "0x10",
            "1/2",
            "2026-01-05",
            "Ⅲ",
        ];
        for text in bad {
            assert_eq!(parse_number(text, '.'), None, "{text}");
        }
        assert_eq!(parse_number("๓", '.'), Some(3.0));
        assert_eq!(parse_number("฿๑,๒๓๔.๕๐", '.'), Some(1234.5));
        let comma = [
            ("१.२३४,५०", 1234.5),
            ("1.234,50", 1234.5),
            ("12,90", 12.9),
            ("7,5", 7.5),
            ("1.000,00", 1000.0),
            ("1 234,50 €", 1234.5),
            ("1.234.567", 1_234_567.0),
            ("-12,5 %", -0.125),
        ];
        for (text, value) in comma {
            assert_eq!(parse_number(text, ','), Some(value), "{text}");
        }
        for text in ["1,234.50", "12.90", "1.234,50,1"] {
            assert_eq!(parse_number(text, ','), None, "{text}");
        }
        assert_eq!(decimal_mark(","), Ok(','));
        assert!(decimal_mark(";").is_err());
    }

    #[test]
    fn a_name_with_a_slip_in_it_is_found() {
        let known = [
            "id",
            "total",
            "invoice_no",
            "Customer Name",
            "ราคา",
            "units",
        ];
        let nearest = |name| nearest(name, known);
        assert_eq!(nearest("totl"), Some("total"));
        assert_eq!(nearest("toatl"), Some("total"));
        assert_eq!(nearest("Total"), Some("total"));
        assert_eq!(nearest("customer_name"), Some("Customer Name"));
        assert_eq!(nearest("invoiceno"), Some("invoice_no"));
        assert_eq!(nearest("invoice_num"), Some("invoice_no"));
        assert_eq!(nearest("ID"), Some("id"));
        assert_eq!(nearest("ราค"), Some("ราคา"));
        for far in ["ie", "price", "", "_", "unit_price"] {
            assert_eq!(nearest(far), None, "{far}");
        }
    }

    #[test]
    fn substrings_count_characters() {
        assert_eq!(substring("hello", 1, Some(3)), "ell");
        assert_eq!(substring("hello", 2, None), "llo");
        assert_eq!(substring("hello", -3, None), "llo");
        assert_eq!(substring("hello", -3, Some(2)), "ll");
        assert_eq!(substring("hello", -9, Some(2)), "he");
        assert_eq!(substring("hello", 9, None), "");
        assert_eq!(substring("hello", 3, Some(99)), "lo");
        assert_eq!(substring("hello", 1, Some(-1)), "");
        assert_eq!(substring("hello", i64::MIN, Some(i64::MAX)), "hello");
        assert_eq!(substring("größe", 2, Some(2)), "öß");
        assert_eq!(substring("", 0, None), "");
    }

    #[test]
    fn splitting_and_replacing_leave_an_empty_pattern_alone() {
        assert_eq!(replace("a-b-c", "-", "+"), "a+b+c");
        assert_eq!(replace("abc", "", "+"), "abc");
        assert_eq!(split("a,b,,c", ","), ["a", "b", "", "c"]);
        assert_eq!(split("abc", ""), ["abc"]);
        assert_eq!(split("", ","), [""]);
        assert_eq!(split_part("a,b,c", ",", 0), Some("a"));
        assert_eq!(split_part("a,b,c", ",", 2), Some("c"));
        assert_eq!(split_part("a,b,c", ",", 3), None);
        assert_eq!(split_part("a,b,c", ",", -1), Some("c"));
        assert_eq!(split_part("a,b,c", ",", -3), Some("a"));
        assert_eq!(split_part("a,b,c", ",", -4), None);
        assert_eq!(split_part("a,b,c", ",", i64::MIN), None);
        assert_eq!(split_part("abc", "", 0), Some("abc"));
        assert_eq!(split_part("abc", "", 1), None);
    }

    #[test]
    fn padding_repeats_and_cuts_the_fill() {
        assert_eq!(pad("7", 3, "0", true).unwrap(), "007");
        assert_eq!(pad("7", 3, "0", false).unwrap(), "700");
        assert_eq!(pad("ab", 7, "xyz", true).unwrap(), "xyzxyab");
        assert_eq!(pad("hello", 3, "0", true).unwrap(), "hello");
        assert_eq!(pad("a", 3, "", true).unwrap(), "a");
        assert_eq!(pad("é", 3, "ü", false).unwrap(), "éüü");
        assert!(pad("a", MAX_PADDED + 1, " ", true).is_err());
    }

    #[test]
    fn positions_are_in_characters() {
        assert_eq!(index_of("größe", "ß"), Some(3));
        assert_eq!(index_of("abc", ""), Some(0));
        assert_eq!(index_of("abc", "x"), None);
    }

    #[test]
    fn numbers_are_written_for_people() {
        assert_eq!(format_float(1234567.891, 2, ","), "1,234,567.89");
        assert_eq!(format_float(-1234.5, 0, ","), "-1,235");
        assert_eq!(format_float(0.5, 0, ","), "1");
        assert_eq!(format_float(-0.004, 2, ","), "0.00");
        assert_eq!(format_float(999.9995, 3, " "), "1 000.000");
        assert_eq!(format_float(12.0, 3, ""), "12.000");
        assert_eq!(format_float(f64::NAN, 2, ","), "NaN");
        assert_eq!(format_float(f64::INFINITY, 2, ","), "inf");
        assert_eq!(format_float(1e15, 0, ","), "1,000,000,000,000,000");
        // A float this large is written out in full: 301 digits, a point, and two more.
        assert_eq!(format_float(1e300, 2, "").len(), 304);
        assert_eq!(format_exact(1234567, 0, 2, ","), "1,234,567.00");
        assert_eq!(format_exact(-999, 0, 0, ","), "-999");
        assert_eq!(format_exact(1_234_567_895_000, 6, 2, ","), "1,234,567.90");
        assert_eq!(format_exact(-2_500_000, 6, 0, ","), "-3");
        assert_eq!(format_exact(1_500_000, 6, 8, ","), "1.50000000");
        assert_eq!(format_exact(-4_000, 6, 2, ","), "0.00");
        assert_eq!(
            format_exact(i128::from(i64::MIN), 0, 0, ","),
            "-9,223,372,036,854,775,808"
        );
    }

    #[test]
    fn strings_are_cut_and_reshaped() {
        assert_eq!(trim("  a b  ", None, true, false), "a b  ");
        assert_eq!(trim("  a b  ", None, false, true), "  a b");
        assert_eq!(trim("xxhixyx", Some("xy"), true, true), "hi");
        assert_eq!(trim("abc", Some(""), true, true), "abc");
        assert_eq!(edge("hello", 2, true), "he");
        assert_eq!(edge("hello", 2, false), "lo");
        assert_eq!(edge("hello", 9, false), "hello");
        assert_eq!(edge("hello", -1, true), "");
        assert_eq!(repeat("ab", 3).unwrap(), "ababab");
        assert_eq!(repeat("ab", -1).unwrap(), "");
        assert!(repeat("ab", MAX_PADDED).is_err());
        assert_eq!(reverse("größe"), "eßörg");
        assert_eq!(title("hELLO wORLD-wide 2nd"), "Hello World-Wide 2nd");
        assert_eq!(
            sha256("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(md5("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn like_patterns_match_whole_strings() {
        let matches = |pattern: &str, text: &str| Like::new(pattern).unwrap().matches(text);
        assert!(matches("wid%", "widget"));
        assert!(!matches("wid%", "a widget"));
        assert!(matches("%get", "widget"));
        assert!(matches("w_dget", "widget"));
        assert!(!matches("w_dget", "wdget"));
        assert!(matches("50\\%", "50%"));
        assert!(!matches("50\\%", "500"));
        assert!(matches("a.b", "a.b"));
        assert!(!matches("a.b", "axb"));
        assert!(matches("%", "two\nlines"));
        assert!(Like::new("oops\\").is_err());

        // The forms that need no regular expression match what one would.
        let texts = [
            "", "a", "ab", "ba", "aba", "xay", "a%", "%a", "x%", "\na\n", "ก", "กa", "aa",
        ];
        for pattern in [
            "", "%", "%%", "a", "a%", "%a", "%a%", "a%%", "%%a", "a%a", "%a%a%", "_", "_a", "a_%",
            "a\\%", "\\%a", "%\\%%", "ก%", "%ก",
        ] {
            let slow = format!("{pattern}%").replace("%%", "%");
            let regex = |pattern: &str| {
                let mut source = String::from("(?s)^");
                let mut plain = false;
                for c in pattern.chars() {
                    match c {
                        '%' if !plain => source.push_str(".*"),
                        '_' if !plain => source.push('.'),
                        '\\' if !plain => {
                            plain = true;
                            continue;
                        }
                        c => source.push_str(&regex::escape(&c.to_string())),
                    }
                    plain = false;
                }
                Regex::new(&(source + "$")).unwrap()
            };
            for text in texts {
                for pattern in [pattern, &slow] {
                    let expected = regex(pattern).is_match(text);
                    assert_eq!(matches(pattern, text), expected, "{pattern:?} {text:?}");
                }
            }
        }
    }

    #[test]
    fn truth_values_are_read_as_people_write_them() {
        assert_eq!(to_bool(" Yes "), Some(true));
        assert_eq!(to_bool("on"), Some(true));
        assert_eq!(to_bool("FALSE"), Some(false));
        assert_eq!(to_bool("0"), Some(false));
        assert_eq!(to_bool("2"), None);
        assert_eq!(to_bool(""), None);
    }

    #[test]
    fn regex_errors_fit_on_one_line() {
        let message = regex("a(b").unwrap_err();
        assert_eq!(message, "`a(b` is not a regular expression: unclosed group");
        let regex = regex(r"(\d+)-(\d+)").unwrap();
        assert_eq!(regex_group(&regex, 2), Ok(2));
        assert_eq!(
            regex_group(&regex, 3).unwrap_err(),
            r"there is no group 3: `(\d+)-(\d+)` has 2 groups"
        );
        assert!(regex_group(&regex, -1).is_err());
        assert_eq!(regex_extract(&regex, "at 12-34.", 0), Some("12-34"));
        assert_eq!(regex_extract(&regex, "at 12-34.", 2), Some("34"));
        assert_eq!(regex_extract(&regex, "none", 0), None);
    }
}
