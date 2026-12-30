use std::ops::Range;

use crate::diag::Diagnostic;
use crate::span::Span;
use crate::token::{Token, TokenKind};

pub struct Lexed {
    pub tokens: Vec<Token>,
    pub diags: Vec<Diagnostic>,
    /// The `//` comments, in source order.
    pub comments: Vec<Span>,
    /// The source ends inside a string that can go on in the next line.
    pub unfinished: bool,
}

/// Splits `source` into tokens, ending with `Eof`. Malformed input becomes an `Error` token with
/// a matching diagnostic. `source` must be shorter than 4 GiB so that offsets fit in a `Span`.
pub fn lex(source: &str) -> Lexed {
    let mut lexer = Lexer {
        src: source,
        pos: 0,
        tokens: Vec::new(),
        diags: Vec::new(),
        comments: Vec::new(),
        holes: Vec::new(),
        unfinished: false,
    };
    if source.starts_with('\u{feff}') {
        lexer.pos = '\u{feff}'.len_utf8();
    }
    loop {
        let before = lexer.pos;
        let newline_before = lexer.skip_trivia();
        let ended = lexer.pos == source.len();
        if ended || source[before..lexer.pos].contains('\n') {
            lexer.give_up_holes(before, ended);
        }
        lexer.skip_format_code();
        let start = lexer.pos;
        let kind = lexer.next_kind();
        lexer.tokens.push(Token {
            kind,
            newline_before,
            span: Span::new(start as u32, lexer.pos as u32),
        });
        if kind == TokenKind::Eof {
            return Lexed {
                tokens: lexer.tokens,
                diags: lexer.diags,
                comments: lexer.comments,
                unfinished: lexer.unfinished,
            };
        }
    }
}

/// A value in a string, `{value}`, whose `}` has not come yet.
#[derive(Clone, Copy)]
struct Hole {
    /// Where its `{` is.
    open: usize,
    /// Where the string begins, and whether it is one in `"""`, whose values can go over
    /// several lines.
    string: usize,
    block: bool,
    /// How many `{` are open in the value, and how many `(` and `[`.
    braces: u32,
    brackets: u32,
}

/// Where the text of a string stops.
enum Stop {
    /// At the quotes that close it.
    Quotes,
    /// At the `{` of a value.
    Hole,
    /// At the end of the line, or of the file.
    Nowhere,
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    tokens: Vec<Token>,
    diags: Vec<Diagnostic>,
    comments: Vec<Span>,
    /// The values in strings that are being read, the innermost last.
    holes: Vec<Hole>,
    unfinished: bool,
}

impl Lexer<'_> {
    fn byte(&self, offset: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + offset).copied()
    }

    fn char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn error(&mut self, start: usize, message: impl Into<String>) {
        let span = Span::new(start as u32, self.pos as u32);
        self.diags.push(Diagnostic::new(span, message));
    }

    /// Reports the characters from `start` on, once for all the places that have them.
    fn error_once(&mut self, start: usize, message: &str) {
        if !self.diags.iter().any(|diag| diag.message == message) {
            self.error(start, message);
        }
    }

    /// Takes a token as another language writes it. The parser goes on with what is meant, so
    /// that one slip has one message.
    fn foreign(&mut self, len: usize, kind: TokenKind, message: &str) -> TokenKind {
        let start = self.pos;
        self.pos += len;
        self.error(start, message);
        kind
    }

    fn skip_line(&mut self) {
        while !matches!(self.byte(0), None | Some(b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    /// Skips whitespace and `//` comments; returns whether a line break was skipped.
    fn skip_trivia(&mut self) -> bool {
        let mut newline = false;
        loop {
            match self.byte(0) {
                Some(b'\n') => {
                    newline = true;
                    self.pos += 1;
                }
                Some(b' ' | b'\t' | b'\r') => self.pos += 1,
                Some(b'/') if self.byte(1) == Some(b'/') => {
                    let start = self.pos;
                    self.skip_line();
                    self.comments.push(Span::new(start as u32, self.pos as u32));
                }
                Some(b'#') => {
                    let start = self.pos;
                    self.pos += 1;
                    self.error_once(start, "a comment begins with `//`, not with `#`");
                    self.skip_line();
                }
                Some(b';') => {
                    let start = self.pos;
                    self.pos += 1;
                    let message = "a statement ends where its line does; leave out the `;`";
                    self.error_once(start, message);
                    newline = true;
                }
                _ => return newline,
            }
        }
    }

    fn next_kind(&mut self) -> TokenKind {
        use TokenKind::*;
        let start = self.pos;
        let Some(c) = self.char() else {
            return Eof;
        };
        if let Some(hole) = self.holes.last_mut() {
            match c {
                '(' | '[' => hole.brackets += 1,
                ')' | ']' => hole.brackets = hole.brackets.saturating_sub(1),
                '{' => hole.braces += 1,
                '}' if hole.braces > 0 => hole.braces -= 1,
                '}' => return self.after_hole(),
                _ => {}
            }
        }
        match c {
            '(' => self.take(1, LParen),
            ')' => self.take(1, RParen),
            '{' => self.take(1, LBrace),
            '}' => self.take(1, RBrace),
            '[' => self.take(1, LBracket),
            ']' => self.take(1, RBracket),
            ',' => self.take(1, Comma),
            ':' => self.take(1, Colon),
            '.' if self.byte(1) == Some(b'.') && self.byte(2) == Some(b'.') => {
                self.take(3, Ellipsis)
            }
            '.' => self.take(1, Dot),
            '+' => self.take(1, Plus),
            '*' if self.byte(1) == Some(b'*') => {
                self.foreign(2, Star, "`a ** b` is written `pow(a, b)`")
            }
            '*' => self.take(1, Star),
            '/' => self.take(1, Slash),
            '%' => self.take(1, Percent),
            '-' => self.either(b'>', Arrow, Minus),
            '=' if self.byte(1) == Some(b'>') => self.take(2, FatArrow),
            '=' if self.byte(1) == Some(b'=') && self.byte(2) == Some(b'=') => {
                self.foreign(3, EqEq, "`===` is written `==`")
            }
            '=' => self.either(b'=', EqEq, Eq),
            '<' if self.byte(1) == Some(b'>') => self.foreign(2, NotEq, "`<>` is written `!=`"),
            '<' => self.either(b'=', LtEq, Lt),
            '>' => self.either(b'=', GtEq, Gt),
            '?' => self.either(b'?', Coalesce, Question),
            '|' if self.byte(1) == Some(b'|') => self.foreign(2, Or, "`||` is written `or`"),
            '|' => self.either(b'>', Pipe, Bar),
            '!' if self.byte(1) == Some(b'=') && self.byte(2) == Some(b'=') => {
                self.foreign(3, NotEq, "`!==` is written `!=`")
            }
            '!' if self.byte(1) == Some(b'=') => self.take(2, NotEq),
            '!' => self.foreign(1, Not, "`!` is written `not`"),
            '~' => self.foreign(1, Not, "`~` is written `not`"),
            '&' if self.byte(1) == Some(b'&') => self.foreign(2, And, "`&&` is written `and`"),
            '&' => self.foreign(1, And, "`&` is written `and`"),
            '"' => self.string(0),
            // A raw string: `r"\d+"` is a backslash, a `d`, and a plus. And one with values in
            // it: `f"{x} pieces"`.
            'r' | 'f' if self.byte(1) == Some(b'"') => self.string(1),
            '`' => self.quoted_name(),
            '@' => self.date(),
            '0'..='9' if self.at_bare_date() => {
                self.date();
                let text = &self.src[start..self.pos];
                let message = format!(
                    "a date has an `@` in front, as in `@{text}`; to subtract, write spaces around `-`"
                );
                self.error(start, message);
                Error
            }
            '0'..='9' => self.number(),
            _ if c == '_' || unicode_ident::is_xid_start(c) => self.word(),
            '\'' | '\u{2018}' | '\u{201c}' => self.other_quotes(c),
            _ => {
                self.pos += c.len_utf8();
                let message = match c {
                    // They come along when text is copied from a page or a document.
                    '\u{a0}' | '\u{202f}' | '\u{2007}' | '\u{3000}' => format!(
                        "this looks like a space and is another character, U+{:04X}; \
                         write a plain space",
                        u32::from(c)
                    ),
                    '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' => format!(
                        "there is a character here that cannot be seen, U+{:04X}; delete it",
                        u32::from(c)
                    ),
                    '\\' => "unexpected character `\\`; a function is written as in \
                             `fn(x) { x + 1 }`"
                        .to_string(),
                    _ => format!("unexpected character {c:?}"),
                };
                self.error(start, message);
                Error
            }
        }
    }

    fn take(&mut self, len: usize, kind: TokenKind) -> TokenKind {
        self.pos += len;
        kind
    }

    /// The two-byte token if `second` comes next, otherwise the one-byte token.
    fn either(&mut self, second: u8, two: TokenKind, one: TokenKind) -> TokenKind {
        if self.byte(1) == Some(second) {
            self.take(2, two)
        } else {
            self.take(1, one)
        }
    }

    fn word(&mut self) -> TokenKind {
        let start = self.pos;
        self.skip_ident();
        TokenKind::of_word(&self.src[start..self.pos])
    }

    fn skip_ident(&mut self) {
        while let Some(c) = self.char()
            && unicode_ident::is_xid_continue(c)
        {
            self.pos += c.len_utf8();
        }
    }

    fn digits(&mut self) {
        while matches!(self.byte(0), Some(b'0'..=b'9' | b'_')) {
            self.pos += 1;
        }
    }

    fn number(&mut self) -> TokenKind {
        let start = self.pos;
        let mut kind = TokenKind::Int;
        self.digits();
        // A dot only starts a fraction when a digit follows, so `1.abs` stays a field access.
        if self.byte(0) == Some(b'.') && self.byte(1).is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
            self.digits();
            kind = TokenKind::Float;
        }
        if matches!(self.byte(0), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(self.byte(1), Some(b'+' | b'-')));
            if self.byte(1 + sign).is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1 + sign;
                self.digits();
                kind = TokenKind::Float;
            }
        }
        // A `d` right after the digits makes the number a decimal: `19.99d`.
        if kind != TokenKind::Float || !self.src[start..self.pos].contains(['e', 'E']) {
            let after = self.src[self.pos..].chars().nth(1);
            if self.byte(0) == Some(b'd') && !after.is_some_and(unicode_ident::is_xid_continue) {
                self.pos += 1;
                return TokenKind::Decimal;
            }
        }
        if self.char().is_some_and(unicode_ident::is_xid_continue) {
            self.skip_ident();
            self.error(start, "invalid number literal");
            return TokenKind::Error;
        }
        kind
    }

    /// Reads a string, up to its first value if it has any. `prefix` is how many letters stand
    /// before its quotes. The parser finds out what its text is.
    fn string(&mut self, prefix: usize) -> TokenKind {
        let start = self.pos;
        let letter = self.byte(0).filter(|_| prefix > 0);
        self.pos += prefix;
        let block = self.src[self.pos..].starts_with("\"\"\"");
        self.pos += if block { 3 } else { 1 };
        match self.text(start, block, letter) {
            Stop::Quotes => TokenKind::Str,
            Stop::Hole => TokenKind::FStrStart,
            Stop::Nowhere => self.unterminated(start, block),
        }
    }

    /// Goes on with the text of a string after the `}` of a value in it.
    fn after_hole(&mut self) -> TokenKind {
        let hole = self.holes.pop().expect("a value of a string is open");
        self.pos += 1;
        match self.text(hole.string, hole.block, Some(b'f')) {
            Stop::Quotes => TokenKind::FStrEnd,
            Stop::Hole => TokenKind::FStrMiddle,
            Stop::Nowhere => self.unterminated(hole.string, hole.block),
        }
    }

    /// Reads the text of the string that begins at `string`, to where it stops. `letter` is
    /// that before its quotes: with `r` a backslash stands for itself, and with `f` a brace
    /// holds a value.
    fn text(&mut self, string: usize, block: bool, letter: Option<u8>) -> Stop {
        let (raw, holds) = (letter == Some(b'r'), letter == Some(b'f'));
        // Whether a `\{` came, which the parser reports. The `}` that goes with it is text too.
        let mut escaped = false;
        loop {
            match self.byte(0) {
                Some(b'"') if !block => {
                    self.pos += 1;
                    return Stop::Quotes;
                }
                Some(b'"') if self.src[self.pos..].starts_with("\"\"\"") => {
                    self.pos += 3;
                    return Stop::Quotes;
                }
                Some(b'\\') if !raw && !matches!(self.byte(1), None | Some(b'\r' | b'\n')) => {
                    let number = self.src[self.pos..].strip_prefix("\\u{");
                    escaped |= self.byte(1) == Some(b'{');
                    self.pos += 2;
                    // The braces of `\u{e3f}` hold no value.
                    let digits = |rest: &str| rest.find(|c: char| !c.is_ascii_hexdigit());
                    if let Some(digits) = number.and_then(digits)
                        && self.byte(digits + 1) == Some(b'}')
                    {
                        self.pos += digits + 2;
                    }
                }
                // Two of them stand for a brace of the text.
                Some(brace @ (b'{' | b'}')) if holds && self.byte(1) == Some(brace) => {
                    self.pos += 2;
                }
                Some(b'{') if holds => {
                    self.holes.push(Hole {
                        open: self.pos,
                        string,
                        block,
                        braces: 0,
                        brackets: 0,
                    });
                    self.pos += 1;
                    return Stop::Hole;
                }
                Some(b'}') if holds && !escaped => {
                    let start = self.pos;
                    self.pos += 1;
                    let message = "there is no `{` to this `}`; a brace of the text is written \
                                   twice, as in `}}`";
                    self.error(start, message);
                }
                None => return Stop::Nowhere,
                Some(b'\n') if !block => return Stop::Nowhere,
                Some(_) => self.pos += 1,
            }
        }
    }

    /// Reports the string that begins at `start` and does not end.
    fn unterminated(&mut self, start: usize, block: bool) -> TokenKind {
        let holes = std::mem::take(&mut self.holes);
        // Inside a value of a string in one line, a quote is most often the one that was to
        // end the string, and what is missing is the `}` before it.
        match holes.iter().rfind(|hole| !hole.block) {
            Some(hole) if !block => self.open_hole(hole.open),
            _ => {
                self.unfinished |= block;
                let message = match block {
                    true => "this string is never closed; it ends with `\"\"\"`",
                    false => "unterminated string literal",
                };
                // Of many lines, the first shows where the string is.
                let line = self.src[start..self.pos].find('\n');
                let end = line.map_or(self.pos, |line| start + line);
                let span = Span::new(start as u32, end as u32);
                self.diags.push(Diagnostic::new(span, message));
            }
        }
        // The program goes on after the string in `"""` that this one stands in.
        if holes.iter().any(|hole| hole.block) {
            let rest = &self.src[self.pos..];
            self.pos += rest.find("\"\"\"").map_or(rest.len(), |end| end + 3);
        }
        TokenKind::Error
    }

    /// Reports the `{` at `open`, whose value does not end.
    fn open_hole(&mut self, open: usize) {
        let message = "this `{` has no `}`; a value stands in braces, and a brace of the text is \
                       written twice, as in `{{`";
        let span = Span::new(open as u32, open as u32 + 1);
        self.diags.push(Diagnostic::new(span, message));
    }

    /// Reports the innermost value of a string that cannot go on after a line break, or after
    /// the end of the file if the source has `ended`. `end` is where the last token ends.
    fn give_up_holes(&mut self, end: usize, ended: bool) {
        let cannot = |hole: &Hole| ended || !hole.block;
        let Some(first) = self.holes.iter().position(cannot) else {
            return;
        };
        let last = *self
            .holes
            .iter()
            .rfind(|hole| cannot(hole))
            .expect("the first");
        self.holes.truncate(first);
        self.unfinished |= last.block;
        self.open_hole(last.open);
        // The parser says nothing more of a token that has been reported.
        self.tokens.push(Token {
            kind: TokenKind::Error,
            newline_before: false,
            span: Span::new(end as u32, end as u32),
        });
    }

    /// Leaves out the `:.2f` of `{x:.2f}`, which another language has there, and says what to
    /// write instead.
    fn skip_format_code(&mut self) {
        let Some(hole) = self.holes.last() else {
            return;
        };
        if hole.braces + hole.brackets > 0 {
            return;
        }
        let value = self.src[hole.open + 1..self.pos].trim();
        // Python's `{x!r}`.
        if self.byte(0) == Some(b'!')
            && matches!(self.byte(1), Some(b'r' | b's' | b'a'))
            && matches!(self.byte(2), Some(b'}' | b':'))
        {
            let start = self.pos;
            self.pos += 2;
            let written = &self.src[start..self.pos];
            self.error(
                start,
                format!("a value in a string has no `{written}`; leave it out"),
            );
        }
        if self.byte(0) != Some(b':') {
            return;
        }
        let start = self.pos;
        let line = self.src[start..]
            .split(['\n', '\r', '"'])
            .next()
            .unwrap_or("");
        let code = &line[1..line.find('}').unwrap_or(line.len())];
        self.pos += 1 + code.len();
        let written = formatted(value, code.trim());
        self.error(
            start,
            format!("a value in a string has no format after a `:`; {written}"),
        );
    }

    /// A string in single quotes, or in those that a word processor writes.
    fn other_quotes(&mut self, open: char) -> TokenKind {
        let start = self.pos;
        let close = match open {
            '\'' => '\'',
            '\u{2018}' => '\u{2019}',
            _ => '\u{201d}',
        };
        self.pos += open.len_utf8();
        let rest = &self.src[self.pos..];
        let line = rest.split(['\n', '\r']).next().unwrap_or(rest);
        match line.find(close) {
            Some(end) => {
                self.pos += end + close.len_utf8();
                let message = match open {
                    '\'' => "a string is written in double quotes, as in `\"text\"`",
                    _ => "a string is written in plain double quotes, as in `\"text\"`",
                };
                self.error(start, message);
            }
            None => self.error(start, format!("unexpected character {open:?}")),
        }
        TokenKind::Error
    }

    /// A name in backticks, which may contain spaces or be a keyword: `` `order type` ``. It
    /// takes the same escapes as a string.
    fn quoted_name(&mut self) -> TokenKind {
        let start = self.pos;
        self.pos += 1;
        while !matches!(self.byte(0), None | Some(b'\n' | b'`')) {
            let escape = self.byte(0) == Some(b'\\') && !matches!(self.byte(1), None | Some(b'\n'));
            self.pos += 1 + usize::from(escape);
        }
        if self.byte(0) != Some(b'`') {
            self.error(start, "unterminated quoted name");
            return TokenKind::Error;
        }
        self.pos += 1;
        if self.pos - start == 2 {
            self.error(start, "a quoted name cannot be empty");
            return TokenKind::Error;
        }
        TokenKind::Ident
    }

    /// Takes everything that could belong to a date literal; the parser validates it.
    /// Whether `2026-01-31` comes next, which would be a subtraction: the year 1994.
    fn at_bare_date(&self) -> bool {
        let next = &self.src.as_bytes()[self.pos..];
        let digits = |range: Range<usize>| {
            let digits = next.get(range);
            digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
        };
        let dash = |place: usize| next.get(place) == Some(&b'-');
        let fits = digits(0..4) && dash(4) && digits(5..7) && dash(7) && digits(8..10);
        let ends = |b: &u8| !b.is_ascii_digit() && !matches!(b, b'_' | b'.');
        fits && next.get(10).is_none_or(ends)
    }

    fn date(&mut self) -> TokenKind {
        self.pos += 1;
        let mut in_time = false;
        loop {
            match self.byte(0) {
                Some(b) if b.is_ascii_alphanumeric() || b == b'-' => {}
                // A colon or a point belongs to a time of day only before a digit: a date
                // may be the key of a map, `{ @2026-01-01: 1 }`, or have a field read.
                Some(b':') if self.byte(1).is_some_and(|b| b.is_ascii_digit()) => in_time = true,
                Some(b'.') if in_time && self.byte(1).is_some_and(|b| b.is_ascii_digit()) => {}
                _ => break,
            }
            self.pos += 1;
        }
        TokenKind::Date
    }
}

/// How a program writes `value` in the form that `code` stands for in a string of Python.
fn formatted(value: &str, code: &str) -> String {
    let digits = |code: &str, end: char| {
        let digits = code.strip_suffix(end)?.trim_start_matches(',');
        let digits = digits.strip_prefix('.').unwrap_or("0");
        let plain = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        plain.then(|| digits.to_string())
    };
    if let Some(digits) = digits(code, 'f') {
        return format!("write `{{format_number({value}, {digits})}}`");
    }
    if let Some(digits) = digits(code, '%') {
        return format!("write `{{format_percent({value}, {digits})}}`");
    }
    if matches!(code, "," | ",d" | "_") {
        return format!("write `{{format_number({value}, 0)}}`");
    }
    if code.starts_with('%') {
        return format!("write `{{format_date({value}, \"{code}\")}}`");
    }
    "`format_number`, `format_percent`, `format_date`, `pad_left` and `pad_right` give a value its \
     form"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenKind::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        let lexed = lex(source);
        assert!(
            lexed.diags.is_empty(),
            "unexpected diagnostics: {:?}",
            lexed.diags
        );
        lexed.tokens.iter().map(|t| t.kind).collect()
    }

    fn errors(source: &str) -> Vec<String> {
        lex(source).diags.into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn values_stand_in_strings() {
        assert_eq!(
            kinds(r#"f"{a} and {b + 1}" + "x""#),
            [
                FStrStart, Ident, FStrMiddle, Ident, Plus, Int, FStrEnd, Plus, Str, Eof
            ]
        );
        // Without a value it is a string like another, and two braces are one of the text.
        assert_eq!(kinds(r#"f"none {{}} \u{e3f}""#), [Str, Eof]);
        assert_eq!(kinds(r#""{a}" r"{b}""#), [Str, Str, Eof]);
        // The braces, quotes and strings of a value are its own.
        assert_eq!(
            kinds(r#"f"{m["k"]}{ {a: 1}.a }{f"{x}"}""#),
            [
                FStrStart, Ident, LBracket, Str, RBracket, FStrMiddle, LBrace, Ident, Colon, Int,
                RBrace, Dot, Ident, FStrMiddle, FStrStart, Ident, FStrEnd, FStrEnd, Eof
            ]
        );
    }

    #[test]
    fn a_string_in_three_quotes_has_lines() {
        let source = "\"\"\"\n a \"b\" \\\"\"\" c\n \"\"\" r\"\"\"\n\\\n\"\"\"";
        assert_eq!(kinds(source), [Str, Str, Eof]);
        let source = "f\"\"\"\n{a +\n b} {\"x\"}\n\"\"\"";
        assert_eq!(
            kinds(source),
            [FStrStart, Ident, Plus, Ident, FStrMiddle, Str, FStrEnd, Eof]
        );
        for open in ["\"\"\"\nabc", "r\"\"\"\n", "f\"\"\"\n{a", "f\"\"\"\n{a} b"] {
            assert!(lex(open).unfinished, "{open}");
            assert_eq!(lex(open).diags.len(), 1, "{open}");
        }
        for over in ["\"abc", "f\"{a", "f\"{a\n", "f\"{a} b\n"] {
            assert!(!lex(over).unfinished, "{over}");
            assert_eq!(lex(over).diags.len(), 1, "{over}");
        }
    }

    #[test]
    fn a_value_that_does_not_end_is_reported_once() {
        let brace = "this `{` has no `}`; a value stands in braces, and a brace of the text is \
                     written twice, as in `{{`";
        let sources = [
            "f\"a {x\"\nlet y = 1",
            "f\"a {x\nlet y = 1",
            "f\"a {f(x\" // why",
            "f\"{a} {b[\"\n",
            "f\"\"\"\n{f\"{x\"}\n\"\"\"\nlet y = 1",
        ];
        for source in sources {
            let lexed = lex(source);
            let messages: Vec<_> = lexed.diags.iter().map(|diag| &*diag.message).collect();
            assert_eq!(messages, [brace], "{source}");
            let at = lexed.diags[0].span.range();
            assert_eq!(&source[at], "{", "{source}");
        }
        // What follows the string is read as the program that it is.
        let after = lex("f\"a {x\nlet y = 1");
        let after: Vec<_> = after.tokens.iter().map(|token| token.kind).collect();
        assert_eq!(after, [FStrStart, Ident, Error, Let, Ident, Eq, Int, Eof]);
        assert_eq!(
            errors("f\"a } b\""),
            ["there is no `{` to this `}`; a brace of the text is written twice, as in `}}`"]
        );
    }

    #[test]
    fn a_format_code_is_named_for_what_it_is() {
        let cases = [
            ("f\"{x:.2f}\"", "write `{format_number(x, 2)}`"),
            ("f\"{a + b:,.1f}\"", "write `{format_number(a + b, 1)}`"),
            ("f\"{n:,}\"", "write `{format_number(n, 0)}`"),
            ("f\"{r:.1%}\"", "write `{format_percent(r, 1)}`"),
            ("f\"{t:%H:%M}\"", "write `{format_date(t, \"%H:%M\")}`"),
            (
                "f\"{x:>10}\"",
                "`format_number`, `format_percent`, `format_date`, `pad_left` and `pad_right` give \
                 a value its form",
            ),
        ];
        for (source, advice) in cases {
            let message = format!("a value in a string has no format after a `:`; {advice}");
            assert_eq!(errors(source), [message]);
        }
        assert_eq!(
            errors("f\"{x!r} {y!s}\""),
            [
                "a value in a string has no `!r`; leave it out",
                "a value in a string has no `!s`; leave it out"
            ]
        );
        // A colon in brackets belongs to the value.
        assert_eq!(
            errors("f\"{f(fn(x: int) { x })} { {a: 1}.a }\""),
            [] as [&str; 0]
        );
    }

    #[test]
    fn quoted_names_and_comments() {
        assert_eq!(kinds("`order type` + `if`"), [Ident, Plus, Ident, Eof]);
        assert_eq!(errors("`abc"), ["unterminated quoted name"]);
        assert_eq!(errors("``"), ["a quoted name cannot be empty"]);
        assert_eq!(kinds(r"`a\`b` + `c\\`"), [Ident, Plus, Ident, Eof]);
        assert_eq!(errors("`abc\\"), ["unterminated quoted name"]);
        let lexed = lex("a // one\n// two\nb");
        let comments: Vec<_> = lexed.comments.iter().map(|span| span.range()).collect();
        assert_eq!(comments, [2..8, 9..15]);
    }

    #[test]
    fn operators_and_punctuation() {
        assert_eq!(
            kinds("|> ?? ? -> - == = != <= < >= > ( ) { } [ ] , : . + * / %"),
            [
                Pipe, Coalesce, Question, Arrow, Minus, EqEq, Eq, NotEq, LtEq, Lt, GtEq, Gt,
                LParen, RParen, LBrace, RBrace, LBracket, RBracket, Comma, Colon, Dot, Plus, Star,
                Slash, Percent, Eof
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds("1 1_000 1.5 2e9 1.5e-3 7.abs"),
            [Int, Int, Float, Float, Float, Int, Dot, Ident, Eof]
        );
    }

    #[test]
    fn decimals_and_match_tokens() {
        assert_eq!(
            kinds("19.99d 5d 1.5 x => y | z match import"),
            [
                Decimal, Decimal, Float, Ident, FatArrow, Ident, Bar, Ident, Match, Import, Eof
            ]
        );
        assert_eq!(errors("1e3d"), ["invalid number literal"]);
        assert_eq!(errors("5days"), ["invalid number literal"]);
        for date in ["2026-01-31", "2026-01-31T18:30:00.5"] {
            let message = format!(
                "a date has an `@` in front, as in `@{date}`; to subtract, write spaces around `-`"
            );
            assert_eq!(errors(date), [&*message]);
            assert_eq!(errors(&format!("f({date})")), [message]);
        }
        assert_eq!(kinds("2026-1-31"), [Int, Minus, Int, Minus, Int, Eof]);
        assert_eq!(kinds("2026-01-311"), [Int, Minus, Int, Minus, Int, Eof]);
    }

    #[test]
    fn keywords_and_identifiers() {
        assert_eq!(
            kinds("let lets _x if else and or not true false null fn type"),
            [
                Let, Ident, Ident, If, Else, And, Or, Not, True, False, Null, Fn, Type, Eof
            ]
        );
    }

    #[test]
    fn identifiers_may_be_unicode() {
        let Lexed { tokens, diags, .. } = lex("ยอดขาย ร้าน2 größe");
        assert!(diags.is_empty());
        let spans: Vec<_> = tokens.iter().map(|t| (t.kind, t.span.range())).collect();
        assert_eq!(
            spans,
            [
                (Ident, 0..18),
                (Ident, 19..32),
                (Ident, 33..40),
                (Eof, 40..40)
            ]
        );
    }

    #[test]
    fn strings_and_dates() {
        assert_eq!(
            kinds(r#""a \" b" @2026-01-01 "ไทย""#),
            [Str, Date, Str, Eof]
        );
    }

    #[test]
    fn comments_and_line_breaks() {
        let tokens = lex("a // note |> x\n  |> b c\n").tokens;
        let flags: Vec<_> = tokens.iter().map(|t| (t.kind, t.newline_before)).collect();
        assert_eq!(
            flags,
            [
                (Ident, false),
                (Pipe, true),
                (Ident, false),
                (Ident, false),
                (Eof, true)
            ]
        );
    }

    #[test]
    fn skips_byte_order_mark() {
        assert_eq!(kinds("\u{feff}let"), [Let, Eof]);
    }

    #[test]
    fn reports_malformed_input() {
        assert_eq!(errors("\"abc\nlet"), ["unterminated string literal"]);
        assert_eq!(errors("\"abc\\"), ["unterminated string literal"]);
        assert_eq!(errors("12abc"), ["invalid number literal"]);
        assert_eq!(errors("a $ b"), ["unexpected character '$'"]);
    }

    #[test]
    fn what_other_languages_write_is_understood() {
        let lexed = |source: &str| {
            let lexed = lex(source);
            let kinds: Vec<_> = lexed.tokens.iter().map(|token| token.kind).collect();
            let said: Vec<_> = lexed.diags.into_iter().map(|diag| diag.message).collect();
            (kinds, said)
        };
        for (source, kind, said) in [
            ("a && b", And, "`&&` is written `and`"),
            ("a & b", And, "`&` is written `and`"),
            ("a || b", Or, "`||` is written `or`"),
            ("a <> b", NotEq, "`<>` is written `!=`"),
            ("a === b", EqEq, "`===` is written `==`"),
            ("a !== b", NotEq, "`!==` is written `!=`"),
            ("a ** b", Star, "`a ** b` is written `pow(a, b)`"),
        ] {
            let expected = (vec![Ident, kind, Ident, Eof], vec![said.to_string()]);
            assert_eq!(lexed(source), expected, "{source}");
        }
        assert_eq!(kinds("a != b"), [Ident, NotEq, Ident, Eof]);
        assert_eq!(lexed("!a").0, [Not, Ident, Eof]);
        // A semicolon ends the statement, as was meant, and is reported once.
        let (kinds, said) = lexed("a; b;");
        assert_eq!(kinds, [Ident, Ident, Eof]);
        assert_eq!(
            said,
            ["a statement ends where its line does; leave out the `;`"]
        );
        assert!(lex("a; b").tokens[1].newline_before);
        let (kinds, said) = lexed("a # one\nb # two");
        assert_eq!(kinds, [Ident, Ident, Eof]);
        assert_eq!(said, ["a comment begins with `//`, not with `#`"]);
        assert_eq!(
            errors("'North'"),
            ["a string is written in double quotes, as in `\"text\"`"]
        );
        assert_eq!(
            errors("“North”"),
            ["a string is written in plain double quotes, as in `\"text\"`"]
        );
        assert_eq!(errors("don't"), ["unexpected character '\\''"]);
        assert_eq!(
            errors("a\u{a0}b"),
            ["this looks like a space and is another character, U+00A0; write a plain space"]
        );
        assert_eq!(
            errors("a \u{200b}b"),
            ["there is a character here that cannot be seen, U+200B; delete it"]
        );
    }
}
