//! The arguments that a call takes, shown while they are written.

use std::ops::Range;

use biggo_syntax::{Span, Token, TokenKind};
use biggo_types::Index;
use serde_json::{Value, json};

use crate::Reference;
use crate::completion::whole_at;
use crate::document::file_path;
use crate::workspace::Workspace;

/// A call that is being written.
#[derive(Debug, PartialEq)]
struct Call<'t> {
    /// Where the name of the function stands, without that of its file.
    callee: Span,
    /// How many arguments are before the cursor, with what comes from a `|>`.
    before: usize,
    /// The name of the argument at the cursor, if it has one.
    named: Option<&'t str>,
    /// Where that argument stands, as far as it is written.
    argument: Span,
}

/// The call whose arguments the cursor is in, the innermost one.
fn call_at(text: &str, cursor: u32) -> Option<Call<'_>> {
    use TokenKind::*;
    let lexed = biggo_syntax::lex(text);
    let ended = |token: &Token| token.span.end <= cursor && token.kind != Eof;
    let tokens = &lexed.tokens[..lexed.tokens.partition_point(ended)];
    // The brackets that are open, each with the commas after it and where the last of them is.
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            LParen | LBracket | LBrace | FStrStart => open.push((index, 0, index)),
            RParen | RBracket | RBrace | FStrEnd => {
                open.pop();
            }
            Comma => {
                if let Some((_, commas, last)) = open.last_mut() {
                    *commas += 1;
                    *last = index;
                }
            }
            _ => {}
        }
    }
    for (inner, (bracket, commas, last)) in open.into_iter().rev().enumerate() {
        match tokens[bracket].kind {
            LParen => {}
            // An item of a list belongs to the argument that the list is.
            LBracket => continue,
            _ => return None,
        }
        let mut name = bracket.checked_sub(1)?;
        if tokens[name].kind == Gt && !tokens[bracket].newline_before {
            // The types between the name and the arguments, as in `read_csv<Sale>(`.
            let mut depth = 0;
            name = tokens[..bracket].iter().rposition(|token| {
                depth += match token.kind {
                    Gt => 1,
                    Lt => -1,
                    _ => 0,
                };
                depth == 0
            })?;
            name = name.checked_sub(1)?;
        }
        let before = |index: usize, back: usize| Some(tokens[index.checked_sub(back)?].kind);
        if tokens[name].kind != Ident || tokens[bracket].newline_before {
            // A bracket around a value: the call is further out. That of a `fn` is no call.
            match tokens[name].kind {
                Fn => return None,
                _ => continue,
            }
        }
        // `shop.total(` begins with the name of a file.
        let first = match (before(name, 1), before(name, 2)) {
            (Some(Dot), Some(Ident)) => name - 2,
            _ => name,
        };
        let piped = match before(first, 1) {
            Some(Fn) => return None,
            before => before == Some(Pipe),
        };
        let named = match tokens.get(last + 1..) {
            Some([name, eq, ..]) if name.kind == Ident && eq.kind == Eq => {
                Some(&text[name.span.range()])
            }
            _ => None,
        };
        let end = end_of_argument(&lexed.tokens[tokens.len()..], inner, cursor);
        return Some(Call {
            callee: tokens[name].span,
            before: commas + usize::from(piped),
            named,
            argument: Span::new(tokens[last].span.end, end),
        });
    }
    None
}

/// Where an argument ends that the cursor is in, as far as it has to be left out together: with
/// the word at the cursor, and the brackets that are open there, of which it has `open`.
/// `after` are the tokens from the cursor on.
fn end_of_argument(after: &[Token], open: usize, cursor: u32) -> u32 {
    use TokenKind::*;
    let mut depth = open;
    for token in after.iter().filter(|_| open > 0) {
        match token.kind {
            LParen | LBracket | LBrace | FStrStart => depth += 1,
            RParen | RBracket | RBrace | FStrEnd => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return token.span.end;
        }
    }
    match after.first() {
        Some(token) if token.span.start < cursor => token.span.end,
        _ => cursor,
    }
}

/// The text as it could be once `call` is finished, where what is before the argument at the
/// cursor has kept its place.
fn finished(text: &str, call: &Call) -> Option<String> {
    let argument = call.argument.range();
    let blank = " ".repeat(argument.len());
    let without = format!(
        "{}{blank}{}",
        &text[..argument.start],
        &text[argument.end..]
    );
    let (whole, _) = whole_at(&without, call.argument.end, false)?;
    Some(whole)
}

/// Where the parameters stand in the form of a call, such as `join(a, b, on = k)`.
fn parameters(form: &str) -> Vec<Range<usize>> {
    let Some(start) = form.find('(') else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let (mut from, mut depth, mut quoted) = (start + 1, 0, false);
    for (at, c) in form.char_indices().skip_while(|(at, _)| *at <= start) {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ',' if depth == 0 => {
                let part = &form[from..at];
                let blank = part.len() - part.trim_start().len();
                if !part.trim().is_empty() {
                    found.push(from + blank..from + part.trim_end().len());
                }
                from = at + 1;
                if c == ')' {
                    break;
                }
            }
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    found
}

/// A way to call a function.
struct Form {
    /// As it is written, `total(amount: float, tax: float = 0.07) -> float`.
    label: String,
    /// Where the parameters stand in it.
    parameters: Vec<Range<usize>>,
    /// What is said of it, in Markdown.
    meaning: Option<String>,
}

impl Form {
    /// The parameter that the cursor is at in `call`, if there is one.
    fn active(&self, call: &Call) -> Option<usize> {
        let mut texts = self
            .parameters
            .iter()
            .map(|place| &self.label[place.clone()]);
        if let Some(named) = call.named {
            return texts.position(|text| {
                let after = text.strip_prefix(named);
                after.is_some_and(|after| after.trim_start().starts_with([':', '=']))
            });
        }
        match texts.next_back() {
            // `...` stands for as many more as there are.
            Some("...") => Some(call.before.min(self.parameters.len() - 1)),
            _ => Some(call.before).filter(|index| *index < self.parameters.len()),
        }
    }

    /// The form as the protocol has it.
    fn described(&self) -> Value {
        let units = |text: &str| text.encode_utf16().count();
        let parameters = self.parameters.iter().map(|place| {
            let start = units(&self.label[..place.start]);
            json!({ "label": [start, start + units(&self.label[place.clone()])] })
        });
        let parameters: Vec<Value> = parameters.collect();
        let mut described = json!({ "label": self.label, "parameters": parameters });
        if let Some(meaning) = &self.meaning {
            described["documentation"] = json!({ "kind": "markdown", "value": meaning });
        }
        described
    }
}

impl Workspace {
    /// The forms of the call whose arguments the cursor is in, and which argument that is.
    pub fn signature(&self, params: &Value, reference: Reference) -> Option<Value> {
        let (uri, document) = self.document(params)?;
        let cursor = document.text.offset(params.get("position")?)?;
        let call = call_at(&document.text, cursor)?;
        let declared = |index: &Index| {
            let name = index.uses.iter().find(|name| name.span == call.callee)?;
            Some((name.call()?, name.comment()))
        };
        let declared = declared(self.index(uri, document)).or_else(|| {
            let whole = finished(&document.text, &call)?;
            declared(&self.session(file_path(uri).as_deref()).index(&whole))
        });
        let forms = match declared {
            Some(((before, parameters, after), meaning)) => {
                let label = format!("{before}{}{after}", parameters.join(", "));
                let mut at = before.len();
                let parameters = parameters.iter().map(|parameter| {
                    let place = at..at + parameter.len();
                    at = place.end + ", ".len();
                    place
                });
                let parameters = parameters.collect();
                vec![Form {
                    label,
                    parameters,
                    meaning,
                }]
            }
            None => self.forms_of(&document.text[call.callee.range()], reference),
        };
        let active = forms.iter().map(|form| form.active(&call));
        let active: Vec<Option<usize>> = active.collect();
        let best = active.iter().position(Option::is_some).unwrap_or(0);
        // A parameter that there is not marks none of them.
        let none = forms.get(best)?.parameters.len();
        let forms: Vec<Value> = forms.iter().map(Form::described).collect();
        Some(json!({
            "signatures": forms,
            "activeSignature": best,
            "activeParameter": active[best].unwrap_or(none),
        }))
    }

    /// The ways to call the built-in function `name`.
    fn forms_of(&self, name: &str, reference: Reference) -> Vec<Form> {
        let mut forms = Vec::new();
        for entry in reference(name) {
            for label in entry.forms {
                let after = label.strip_prefix(name);
                if after.is_some_and(|after| after.starts_with(['(', '<'])) {
                    forms.push(Form {
                        parameters: parameters(&label),
                        label,
                        meaning: Some(entry.meaning.clone()),
                    });
                }
            }
        }
        forms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name of the call at the `$` in `text`, and which argument stands there.
    fn at(text: &str) -> Option<(String, usize, Option<String>)> {
        let cursor = text.find('$').unwrap();
        let text = text.replace('$', "");
        let call = call_at(&text, cursor as u32)?;
        let name = text[call.callee.range()].to_string();
        Some((name, call.before, call.named.map(str::to_string)))
    }

    #[test]
    fn the_innermost_call_is_found() {
        let cases = [
            ("total($", Some(("total", 0, None))),
            ("total(1, $", Some(("total", 1, None))),
            ("total(1, 2)$", None),
            ("total(one(1), $two(2))", Some(("total", 1, None))),
            ("total(1, two($2))", Some(("two", 0, None))),
            ("total([1, 2, $3], 4)", Some(("total", 0, None))),
            ("total((1 + $2) * 3)", Some(("total", 0, None))),
            ("total(\"a, b$\", 2)", Some(("total", 0, None))),
            ("t |> where($)", Some(("where", 1, None))),
            ("t |> shop.where(1, $", Some(("where", 2, None))),
            ("read_csv<Sale>($", Some(("read_csv", 0, None))),
            (
                "read<map<string, { a: int }>>(1, $",
                Some(("read", 1, None)),
            ),
            (
                "t |> join(b, on = $",
                Some(("join", 2, Some("on".to_string()))),
            ),
            (
                "t |> join(b, on = [a, $",
                Some(("join", 2, Some("on".to_string()))),
            ),
            // Neither a declaration nor a block in an argument is one.
            ("fn total(a: int, $", None),
            ("map(xs, fn($", None),
            ("map(xs, fn(x) { $", None),
            ("let x = 1$", None),
            ("f\"{total(1, $)}\"", Some(("total", 1, None))),
        ];
        for (text, expected) in cases {
            let expected = expected.map(|(name, before, named)| (name.to_string(), before, named));
            assert_eq!(at(text), expected, "{text}");
        }
    }

    #[test]
    fn the_parameters_of_a_form_are_told_apart() {
        let cases = [
            ("now()", vec![]),
            ("trim(s, chars)", vec!["s", "chars"]),
            (
                "join(a, b, on = [k, x == y], ...)",
                vec!["a", "b", "on = [k, x == y]", "..."],
            ),
            (
                "read_csv<T>(path, delimiter = \",\")",
                vec!["path", "delimiter = \",\""],
            ),
            ("each(xs, fn(x, y) { })", vec!["xs", "fn(x, y) { }"]),
        ];
        for (form, expected) in cases {
            let found = parameters(form).into_iter().map(|place| &form[place]);
            assert_eq!(found.collect::<Vec<_>>(), expected, "{form}");
        }
    }
}
