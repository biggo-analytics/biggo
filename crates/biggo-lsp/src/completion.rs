//! The names that can be written at the cursor. The text around it is still being written, so a
//! copy in which every bracket and every statement is whole is what the checker sees.

use biggo_plan::Name;
use biggo_syntax::{Span, Token, TokenKind};
use biggo_types::{NameKind, Names, Place};
use serde_json::{Value, json};

/// The name that stands at the cursor in the text that is analyzed for a completion.
const WANTED: &str = "wanted_here";

/// The types that the language has built in.
const TYPES: [&str; 11] = [
    "int", "float", "bool", "string", "date", "datetime", "duration", "decimal", "list", "map",
    "table",
];

/// Whether a statement that begins with this keyword still waits for the rest: a `let` for
/// its `=`, an `if`, a `match`, or a `fn` for its block.
fn owes(kind: TokenKind) -> bool {
    use TokenKind::*;
    matches!(kind, Let | If | Match | Fn)
}

/// Something that is not closed yet: a bracket, the value in a string, or the keyword of a
/// statement that still waits for its rest.
#[derive(Clone, Copy)]
struct Opened {
    kind: TokenKind,
    span: Span,
    /// For the brace of a `match`, how far its arms have come.
    arms: Option<Arm>,
}

/// Where in the arms of a `match` something stands.
#[derive(Clone, Copy, PartialEq)]
enum Arm {
    Between,
    /// Before the `=>` of an arm.
    Pattern,
    /// After it.
    Body,
}

/// What is open at a place of the text, outermost first.
#[derive(Clone, Default)]
struct Open {
    things: Vec<Opened>,
    /// The token before that place.
    previous: Option<TokenKind>,
}

impl Open {
    /// Goes on past `token`. Returns what the token leaves behind for good without its
    /// closing, innermost first.
    fn follow(&mut self, token: &Token) -> Vec<Opened> {
        use TokenKind::*;
        let previous = self.previous.replace(token.kind);
        let open = &mut self.things;
        let mut left = Vec::new();
        if token.newline_before {
            let over = |kind: TokenKind| match token.kind {
                // A declaration begins a statement whatever is open, as it does for the parser.
                Let | Type | Import => kind != LBrace,
                LBrace => false,
                // A statement that its line leaves unfinished never gets its rest.
                _ => owes(kind),
            };
            while let Some(opened) = open.pop_if(|opened| over(opened.kind)) {
                left.push(opened);
            }
        }
        let arms = open.last_mut().and_then(|opened| opened.arms.as_mut());
        let in_pattern = arms.is_some_and(|arms| {
            *arms = match (*arms, token.kind) {
                (Arm::Body, Comma) => Arm::Between,
                (Arm::Body, kind) if token.newline_before && begins_pattern(kind) => Arm::Pattern,
                (Arm::Between, kind) if kind != RBrace => Arm::Pattern,
                (arm, _) => arm,
            };
            *arms == Arm::Pattern
        });
        let mut opened = Opened {
            kind: token.kind,
            span: token.span,
            arms: None,
        };
        match token.kind {
            // The condition of an arm has no block.
            If if in_pattern => {}
            LParen | LBracket | FStrStart | Let | If | Match | Fn => open.push(opened),
            LBrace => {
                // The block that an `if`, a `match`, or a `fn` waited for. That of an `else` is
                // its own, and what stands right after `match` is a record.
                let waits = |opened: &mut Opened| matches!(opened.kind, If | Match | Fn);
                if !matches!(previous, Some(Else | Match)) {
                    while let Some(waited) = open.pop_if(waits) {
                        // The types of a function can have more `fn`s in them.
                        if waited.kind != Fn {
                            opened.arms = (waited.kind == Match).then_some(Arm::Between);
                            break;
                        }
                    }
                }
                open.push(opened);
            }
            FatArrow => {
                let arm = |opened: &Opened| opened.arms == Some(Arm::Pattern);
                if let Some(arm) = open.iter().rposition(arm) {
                    left.extend(open.drain(arm + 1..).rev());
                    open[arm].arms = Some(Arm::Body);
                }
            }
            Eq => {
                // A `fn` between a `let` and its `=` is in the type of the variable.
                let kinds = |opened: &Opened| !owes(opened.kind) || opened.kind == Let;
                let last = open.iter().rposition(kinds);
                if let Some(last) = last.filter(|last| open[*last].kind == Let) {
                    open.truncate(last);
                }
            }
            // The next value of a string leaves what was open in the last one.
            FStrMiddle => {
                if let Some(string) = open.iter().rposition(|opened| opened.kind == FStrStart) {
                    left.extend(open.drain(string + 1..).rev());
                }
            }
            RParen | RBracket | RBrace | FStrEnd => {
                let opener = match token.kind {
                    RParen => LParen,
                    RBracket => LBracket,
                    FStrEnd => FStrStart,
                    _ => LBrace,
                };
                if let Some(opened) = open.iter().rposition(|opened| opened.kind == opener) {
                    left.extend(open.drain(opened + 1..).rev());
                    open.pop();
                }
            }
            _ => {}
        }
        left
    }
}

/// Whether a line of a `match` that begins with `kind` can be a new arm. Any other goes on
/// with the arm of the line before.
fn begins_pattern(kind: TokenKind) -> bool {
    use TokenKind::*;
    let literal = matches!(
        kind,
        Int | Float | Decimal | Str | Date | True | False | Null
    );
    literal || matches!(kind, Ident | Minus | Lt | LtEq | Gt | GtEq | LBrace)
}

/// Whether a value can end with a token of this `kind`, so that a string cannot begin after it.
pub fn ends_value(kind: TokenKind) -> bool {
    use TokenKind::*;
    let literal = matches!(
        kind,
        Int | Float | Decimal | Str | FStrEnd | Date | True | False | Null
    );
    literal || matches!(kind, Ident | RParen | RBracket | RBrace)
}

/// A copy of `text` that can be analyzed while the statement at `cursor` is still being
/// written, with the offset of the cursor in it. A name stands in for the one being written
/// there, or where none is written yet, and what is open at the cursor and never closed is
/// closed: brackets, a `let` without its value, an `if`, `match`, or `fn` without its block.
/// With `in_type`, a `<` just before the cursor is taken to open the argument of a type, as
/// in `table<`, and is closed too; there is no copy if there is no such `<`.
pub fn whole_at(text: &str, cursor: u32, in_type: bool) -> Option<(String, u32)> {
    whole(text, cursor, in_type, true)
}

/// The same. With `mends`, the value of a string that lacks its `}` gets one first.
fn whole(text: &str, cursor: u32, in_type: bool, mends: bool) -> Option<(String, u32)> {
    use TokenKind::*;
    // The offsets of tokens are 32 bits wide.
    u32::try_from(text.len()).ok()?;
    let lexed = biggo_syntax::lex(text);
    let tokens = &lexed.tokens;
    // A name that is being written may spell a keyword so far.
    let keyword = |kind| TokenKind::KEYWORDS.iter().any(|(_, known)| *known == kind);
    let word = |token: &Token| token.kind == Ident || keyword(token.kind);
    let touches = |token: &Token| token.span.start <= cursor && cursor <= token.span.end;
    // A string that does not end. The cursor at its end is still in it.
    let unended = |token: &Token| token.kind == Error && text[token.span.range()].starts_with('"');
    let written = tokens
        .iter()
        .position(|token| word(token) && touches(token));
    // The tokens on either side of the name being written, or of the empty place for one.
    let (before, name, after) = match written {
        Some(index) => (&tokens[..index], tokens[index].span, &tokens[index + 1..]),
        None => {
            let within = |token: &Token| {
                cursor < token.span.end || (cursor == token.span.end && unended(token))
            };
            let split = tokens.partition_point(|token| token.kind != Eof && !within(token));
            let empty = Span::new(cursor, cursor);
            (&tokens[..split], empty, &tokens[split..])
        }
    };
    let (start, end) = (name.start as usize, name.end as usize);
    let previous = before.last();
    if in_type && previous.is_none_or(|token| token.kind != Lt) {
        return None;
    }

    let mut open = Open::default();
    for token in before {
        open.follow(token);
    }
    let after_previous = previous.map_or(0, |token| token.span.end as usize);
    let stand_in = Token {
        kind: Ident,
        newline_before: text[after_previous..start].contains('\n'),
        span: name,
    };
    open.follow(&stand_in);

    let closer = |opened: &Opened| match opened.kind {
        LParen => ")",
        LBracket => "]",
        LBrace if opened.arms == Some(Arm::Pattern) => " => 0 }",
        LBrace => "}",
        FStrStart if text[opened.span.range()].starts_with("f\"\"\"") => "}\n\"\"\"",
        FStrStart => "}\"",
        Let => " = 0",
        _ => " {}",
    };
    // What is added goes on the line of the cursor, before a comment that ends the line.
    let line = end + text[end..].find('\n').unwrap_or(text.len() - end);
    let mut comments = lexed.comments.iter().map(|comment| comment.start as usize);
    let line_end = comments
        .find(|comment| (end..line).contains(comment))
        .unwrap_or(line);
    // From where on the text after the cursor is kept.
    let mut copied = end;
    // The cursor may be in a value of a string that is still being written.
    let strings = |opened: &Opened| opened.kind == FStrStart;
    if let Some(string) = open.things.iter().rposition(strings) {
        let mut open_later = open.clone();
        for token in after {
            let ends = previous.is_some_and(|token| ends_value(token.kind));
            if mends && unended(token) && (cursor <= token.span.start || ends) {
                // Only the `}` is missing: these quotes close the string, and do not begin one
                // in the value. The cursor can be behind them.
                let at = end.min(token.span.start as usize);
                let left = open.things[string + 1..].iter().rev();
                let left = left.map(closer).collect::<String>() + "}";
                let moved = if at < start { left.len() as u32 } else { 0 };
                let closed = format!("{}{left}{}", &text[..at], &text[at..]);
                return whole(&closed, cursor.checked_add(moved)?, in_type, false);
            }
            if token.kind == Error {
                copied = line_end;
                break;
            }
            open_later.follow(token);
            if open_later.things.len() <= string + usize::from(token.kind == FStrMiddle) {
                break;
            }
        }
    }
    let after = &after[after.partition_point(|token| (token.span.start as usize) < copied)..];

    let mut copy = String::from(&text[..start]);
    copy.push_str(WANTED);
    // A stage of a pipeline is a call.
    let called = |token: &Token| token.kind == LParen && !token.newline_before;
    if previous.is_some_and(|token| token.kind == Pipe) && !after.first().is_some_and(called) {
        copy.push_str("()");
    }
    if in_type {
        copy.push('>');
    }
    // How many of the open things were opened before the cursor.
    let mut ours = open.things.len();
    for token in after {
        let later = open.things.len() - ours;
        let left = open.follow(token);
        // What the token opens itself came after the cursor.
        let opens = matches!(
            token.kind,
            LParen | LBracket | LBrace | FStrStart | Let | If | Match | Fn
        );
        ours = ours.min(open.things.len() - usize::from(opens));
        // What a later token leaves unclosed is closed just before it.
        let upto = (token.span.start as usize).clamp(copied, line_end);
        copy.push_str(&text[copied..upto]);
        copy.extend(left.iter().skip(later).map(closer));
        copied = upto;
    }
    // A block that is never closed ends with the file, so that the statements after the
    // cursor stay in it. Everything else ends with the line.
    let ours = &open.things[..ours];
    let blocks = ours.iter().take_while(|opened| opened.kind == LBrace);
    let mut blocks = blocks.count();
    // A pattern without its `=>` ends with the line too.
    let arm = ours[..blocks]
        .iter()
        .position(|opened| opened.arms == Some(Arm::Pattern));
    blocks = arm.map_or(blocks, |arm| arm + 1);
    copy.push_str(&text[copied..line_end]);
    copy.extend(ours[blocks..].iter().rev().map(closer));
    if arm.is_some() {
        copy.push_str(" => 0");
    }
    copy.push_str(&text[line_end..]);
    copy.push_str(&"\n}".repeat(blocks));
    Some((copy, name.start + 1))
}

/// Marks the built-in functions among the names that are offered.
pub const BUILTIN: &str = "built-in";

/// The names to offer at a place: those the checker found there, then the built-in functions,
/// the keywords, and the built-in types where the place takes them.
pub fn items(found: &Names) -> Vec<Value> {
    // The numbers that the protocol gives the kinds of names.
    const FUNCTION: u8 = 3;
    const FIELD: u8 = 5;
    const VARIABLE: u8 = 6;
    const MODULE: u8 = 9;
    const KEYWORD: u8 = 14;
    const STRUCT: u8 = 22;
    let mut items = Vec::new();
    for named in &found.names {
        let kind = match named.kind {
            NameKind::Column | NameKind::Field => FIELD,
            NameKind::Variable => VARIABLE,
            NameKind::Function => FUNCTION,
            NameKind::Type => STRUCT,
            NameKind::Module => MODULE,
        };
        // A name that is not a plain word is written in backticks.
        let written = Name(&named.name).to_string();
        let mut item = json!({ "label": written, "kind": kind });
        if written != *named.name {
            item["filterText"] = json!(&*named.name);
        }
        if let Some(ty) = &named.ty {
            item["detail"] = json!(ty);
        }
        if let Some(comment) = &named.comment {
            item["documentation"] = json!({ "kind": "markdown", "value": comment });
        }
        items.push(item);
    }
    let fixed = |kind: u8| move |name: &str| json!({ "label": name, "kind": kind });
    if matches!(found.place, Place::Expr | Place::Callee) {
        let builtins = biggo_types::builtin_names().into_iter();
        // What each of them does is told when the editor shows it: see `resolve`.
        let marked = |mut item: Value| {
            item["data"] = json!(BUILTIN);
            item
        };
        items.extend(builtins.map(fixed(FUNCTION)).map(marked));
    }
    if found.place == Place::Expr {
        items.extend(
            TokenKind::KEYWORDS
                .into_iter()
                .map(|(word, _)| fixed(KEYWORD)(word)),
        );
    }
    if matches!(found.place, Place::Expr | Place::Type) {
        items.extend(TYPES.into_iter().map(fixed(STRUCT)));
    }
    // The editor lists the names in this order, the nearest first, not by the alphabet.
    for (index, item) in items.iter_mut().enumerate() {
        item["sortText"] = json!(format!("{index:04}"));
    }
    items
}
