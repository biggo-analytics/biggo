//! How text is written in a program and shown to a person: string literals, names in
//! backticks, and what stands for a character that cannot be seen.

use std::borrow::Cow;
use std::fmt::{self, Write};
use std::ops::Range;

use crate::token::TokenKind;

/// Whether a character has no form of its own but changes what is around it: it controls the
/// terminal, breaks the line, or turns the direction of the text.
fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
        )
}

/// Writes `text` with an escape for each character that cannot be seen, and for each in
/// `others`. The letters and marks of every script stay as they are, so Thai text is still
/// Thai text, which it would not be with `{:?}`.
fn write_escaped(out: &mut impl Write, text: &str, others: &[char]) -> fmt::Result {
    for c in text.chars() {
        match c {
            '\n' => out.write_str("\\n")?,
            '\t' => out.write_str("\\t")?,
            '\r' => out.write_str("\\r")?,
            '\0' => out.write_str("\\0")?,
            _ if others.contains(&c) => write!(out, "\\{c}")?,
            _ if unseen(c) => write!(out, "\\u{{{:x}}}", u32::from(c))?,
            _ => out.write_char(c)?,
        }
    }
    Ok(())
}

/// Shows a text as a string literal that stands for it.
pub struct Quoted<'t>(pub &'t str);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("\"")?;
        write_escaped(f, self.0, &['"', '\\'])?;
        f.write_str("\"")
    }
}

/// Shows the name of a column or a field as it is written in a program: in backticks, unless
/// it is a plain word that means nothing else.
pub struct Name<'t>(pub &'t str);

impl fmt::Display for Name<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut chars = self.0.chars();
        let plain = chars
            .next()
            .is_some_and(|c| c == '_' || unicode_ident::is_xid_start(c))
            && chars.all(unicode_ident::is_xid_continue);
        if plain && TokenKind::of_word(self.0) == TokenKind::Ident {
            return f.write_str(self.0);
        }
        f.write_str("`")?;
        write_escaped(f, self.0, &['`', '\\'])?;
        f.write_str("`")
    }
}

/// A text from a file or a server as it is shown among other text. What cannot be seen in it
/// is written out, so that it cannot move the cursor or hide what stands next to it.
pub fn visible(text: &str) -> Cow<'_, str> {
    if !text.contains(unseen) {
        return text.into();
    }
    let mut shown = String::with_capacity(text.len() + 8);
    write_escaped(&mut shown, text, &[]).expect("a string takes any text");
    shown.into()
}

/// The text that the inside of a string literal, or of a name in backticks, stands for. With
/// `holds`, values can stand in the string, so that a brace of the text is written twice. The
/// error has the place of an escape that there is not, and what to say of it.
pub(crate) fn unescape(body: &str, holds: bool) -> Result<Cow<'_, str>, (Range<usize>, String)> {
    let special = |c: char| c == '\\' || (holds && matches!(c, '{' | '}'));
    let Some(first) = body.find(special) else {
        return Ok(body.into());
    };
    let mut text = String::with_capacity(body.len());
    text.push_str(&body[..first]);
    let mut rest = &body[first..];
    while let Some(c) = rest.chars().next() {
        if c != '\\' {
            text.push(c);
            rest = &rest[c.len_utf8()..];
            if holds && matches!(c, '{' | '}') {
                rest = rest.strip_prefix(c).unwrap_or(rest);
            }
            continue;
        }
        let at = body.len() - rest.len();
        // The lexer ends a literal at a quote with no backslash before it, so that only a line
        // of a string in `"""` can end with one.
        let Some(escape) = rest[1..].chars().next() else {
            let message = "a line cannot end with a `\\`; the text goes on in the next line as \
                           it is";
            return Err((at..at + 1, message.to_string()));
        };
        rest = &rest[1 + escape.len_utf8()..];
        text.push(match escape {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '0' => '\0',
            '\\' | '"' | '`' => escape,
            // The number of any character, as in `\u{e3f}`.
            'u' => {
                let number = rest.strip_prefix('{').and_then(|rest| rest.split_once('}'));
                let c = number.and_then(|(digits, after)| {
                    let plain = (1..=6).contains(&digits.len())
                        && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
                    let number = plain.then(|| u32::from_str_radix(digits, 16).ok())??;
                    Some((char::from_u32(number)?, after))
                });
                let Some((c, after)) = c else {
                    let message = "`\\u` takes the number of a character in braces, \
                                   as in `\\u{e3f}`";
                    return Err((at..at + 2, message.to_string()));
                };
                rest = after;
                c
            }
            '{' | '}' if holds => {
                let message = format!("a brace of the text is written `{escape}{escape}`");
                return Err((at..at + 2, message));
            }
            _ => {
                let end = at + 1 + escape.len_utf8();
                return Err((at..end, format!("unknown escape sequence `\\{escape}`")));
            }
        });
    }
    Ok(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_reads_back_as_the_same_text() {
        let texts = [
            "plain",
            "เชียงใหม่ ที่นี่",
            "say \"hi\"",
            "C:\\new\\table",
            "a\nb\tc\r\0",
            "\u{1b}[31mred\u{7}",
            "abc\u{202e}cba",
            "`tick`",
            "\u{feff}mark",
            "",
        ];
        for text in texts {
            for written in [Quoted(text).to_string(), Name(text).to_string()] {
                let body = match written.starts_with(['"', '`']) {
                    true => &written[1..written.len() - 1],
                    false => &written,
                };
                assert_eq!(unescape(body, false).unwrap(), text, "{written}");
                assert!(!written.contains(unseen), "{written}");
            }
        }
        assert_eq!(Quoted("ที่ \"มา\"\u{1b}").to_string(), r#""ที่ \"มา\"\u{1b}""#);
    }

    #[test]
    fn a_name_is_in_backticks_unless_it_is_a_plain_word() {
        for plain in ["qty", "_x9", "ราคาต่อหน่วย", "ที่", "größe"]
        {
            assert_eq!(Name(plain).to_string(), plain);
        }
        let quoted = [
            ("order type", "`order type`"),
            ("in", "`in`"),
            ("type", "`type`"),
            ("9x", "`9x`"),
            ("a–b", "`a–b`"),
            ("x`y", "`x\\`y`"),
            ("Price\n(THB)", "`Price\\n(THB)`"),
        ];
        for (name, written) in quoted {
            assert_eq!(Name(name).to_string(), written);
        }
    }

    #[test]
    fn an_escape_stands_for_one_character() {
        let read = |body, holds| unescape(body, holds).unwrap().into_owned();
        assert_eq!(read(r"a\n\u{e3f}\u{1F600}\\", false), "a\n฿😀\\");
        // Where values can stand in braces, a brace of the text is written twice.
        assert_eq!(read(r"{{}} \u{e3f}{{a}}", true), "{} ฿{a}");
        assert_eq!(read("{{}}", false), "{{}}");
        let bad = |body| unescape(body, false).unwrap_err();
        assert_eq!(bad(r"ab\q"), (2..4, "unknown escape sequence `\\q`".into()));
        assert_eq!(bad(r"ab\").0, 2..3);
        for body in [
            r"\u",
            r"\u{",
            r"\u{}",
            r"\u{d800}",
            r"\u{1234567}",
            r"\u{+1}",
        ] {
            assert_eq!(bad(body).0, 0..2, "{body}");
        }
    }

    #[test]
    fn what_cannot_be_seen_is_shown() {
        assert_eq!(visible("ราคา 5฿"), "ราคา 5฿");
        assert_eq!(visible("a\u{1b}[2Jb\nc\\d"), "a\\u{1b}[2Jb\\nc\\d");
    }
}
