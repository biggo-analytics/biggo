//! A language server: an editor sends it the text of open files over standard input and gets
//! back errors as the user types, what stands under the cursor, the names that can be written
//! there, and formatting. It speaks the Language Server Protocol, JSON-RPC messages framed by a
//! `Content-Length` header.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};

use biggo_eval::{Session, normalize};
use biggo_plan::Name;
use biggo_syntax::ast::Expr;
use biggo_syntax::{Diagnostic, Interner, Span, Token, TokenKind};
use biggo_types::{Index, NameKind, Names, Place};
use serde_json::{Value, json};

/// What is known about one open file.
struct Document {
    text: String,
    diagnostics: Vec<Diagnostic>,
    /// What there is to know about its expressions and names, once something is asked.
    index: OnceCell<Index>,
    /// The files it imports, directly or through others, whether they are there or not.
    imports: HashSet<PathBuf>,
}

/// The path of the file that a `file:` URI names, without `.` and `..` in it.
fn file_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut rest = encoded.as_bytes();
    while let [first, tail @ ..] = rest {
        // `%41` stands for the byte 0x41.
        let escaped = match (first, tail) {
            (b'%', [high, low, ..]) => std::str::from_utf8(&[*high, *low])
                .ok()
                .and_then(|digits| u8::from_str_radix(digits, 16).ok()),
            _ => None,
        };
        match escaped {
            Some(byte) => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    let path = String::from_utf8(bytes).ok()?;
    let path = match path.as_bytes() {
        // On Windows, `file:///c%3A/sales` is the folder `c:/sales`.
        [b'/', drive, b':', ..] if cfg!(windows) && drive.is_ascii_alphabetic() => &path[1..],
        _ => &path,
    };
    Some(normalize(Path::new(path)))
}

impl Document {
    /// A text that has not been analyzed yet.
    fn new(text: String) -> Self {
        Self {
            text,
            diagnostics: Vec::new(),
            index: OnceCell::new(),
            imports: HashSet::new(),
        }
    }

    /// Analyzes the text in `session`, which finds the files it imports.
    fn analyze(&mut self, mut session: Session<io::Sink>) {
        self.index = OnceCell::new();
        let parsed = biggo_syntax::parse(&self.text, &mut Interner::new());
        if !parsed.diagnostics.is_empty() {
            // What the text imported before its last slip is a better guess than nothing.
            self.diagnostics = parsed.diagnostics;
            return;
        }
        let checked = catch_unwind(AssertUnwindSafe(|| session.check("", &self.text)));
        self.imports = session.into_asked_for();
        self.diagnostics = match checked {
            Ok(Ok(_)) => Vec::new(),
            // Errors in an imported file show where this file imports it.
            Ok(Err(errors)) => match errors.import {
                Some(import) => {
                    let first = errors.diagnostics.first();
                    let first = first.map_or("", |diagnostic| &diagnostic.message);
                    let message = format!("`{}` has errors: {first}", errors.name);
                    vec![Diagnostic::new(import, message)]
                }
                None => errors.diagnostics,
            },
            Err(_) => {
                let message = "biggo made a mistake here; please report it with this file";
                vec![Diagnostic::new(Span::new(0, 0), message)]
            }
        };
    }

    /// Converts a byte offset to a line and a column counted in UTF-16 units, as the
    /// protocol counts them.
    fn position(&self, offset: u32) -> Value {
        let before = &self.text[..(offset as usize).min(self.text.len())];
        let line = before.matches('\n').count();
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        let character: usize = before[line_start..].chars().map(char::len_utf16).sum();
        json!({ "line": line, "character": character })
    }

    fn range(&self, span: Span) -> Value {
        json!({ "start": self.position(span.start), "end": self.position(span.end) })
    }

    /// The inverse of `position`.
    fn offset(&self, position: &Value) -> Option<u32> {
        let line = position.get("line")?.as_u64()? as usize;
        let character = position.get("character")?.as_u64()? as usize;
        let mut line_start = 0;
        for _ in 0..line {
            line_start += self.text[line_start..].find('\n')? + 1;
        }
        let mut units = 0;
        for (index, c) in self.text[line_start..].char_indices() {
            if units >= character || c == '\n' {
                return Some((line_start + index) as u32);
            }
            units += c.len_utf16();
        }
        Some(self.text.len() as u32)
    }

    /// What stands at `offset`, in Markdown, and where it begins and ends: a name with its
    /// declaration, a built-in function, of which `reference` tells, or else the type of the
    /// smallest expression, unless an error hides it. `session` finds the files that the text
    /// imports.
    fn describe(
        &self,
        offset: u32,
        mut session: Session<io::Sink>,
        reference: Reference,
    ) -> Option<(Span, String)> {
        let index = self.index.get_or_init(|| session.index(&self.text));
        let holds = |span: Span| span.start <= offset && offset <= span.end;
        if let Some(name) = index.uses.iter().find(|name| holds(name.span)) {
            let mut text = code(&name.head()?);
            if let Some(comment) = name.comment() {
                text.push_str(&format!("\n\n---\n\n{comment}"));
            }
            return Some((name.span, text));
        }
        let ast = &index.input.ast;
        let called = ast.expr_ids().find_map(|id| match ast.expr(id) {
            Expr::Call { callee, .. } => Some(ast.span(*callee)).filter(|span| holds(*span)),
            _ => None,
        });
        if let Some(span) = called
            && let Some(text) = reference(&self.text[span.start as usize..span.end as usize])
        {
            return Some((span, text));
        }
        let candidates = ast.expr_ids().filter_map(|id| {
            let ty = index.types[id.index()].as_ref()?;
            Some((ast.span(id), ty)).filter(|(span, _)| holds(*span))
        });
        let smallest = candidates.min_by_key(|(span, _)| span.end - span.start);
        let (span, ty) = smallest.filter(|(_, ty)| !ty.is_error())?;
        Some((span, code(&ty.to_string())))
    }
}

/// What the reference says of a built-in function, in Markdown.
pub type Reference = fn(&str) -> Option<String>;

/// Text of a program as a block of Markdown.
fn code(text: &str) -> String {
    format!("```biggo\n{text}\n```")
}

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

/// A copy of `text` that can be analyzed while the statement at `cursor` is still being
/// written, with the offset of the cursor in it. A name stands in for the one being written
/// there, or where none is written yet, and what is open at the cursor and never closed is
/// closed: brackets, a `let` without its value, an `if`, `match`, or `fn` without its block.
/// With `in_type`, a `<` just before the cursor is taken to open the argument of a type, as
/// in `table<`, and is closed too; there is no copy if there is no such `<`.
fn whole_at(text: &str, cursor: u32, in_type: bool) -> Option<(String, u32)> {
    use TokenKind::*;
    // The offsets of tokens are 32 bits wide.
    u32::try_from(text.len()).ok()?;
    let lexed = biggo_syntax::lex(text);
    let tokens = &lexed.tokens;
    // A name that is being written may spell a keyword so far.
    let keyword = |kind| TokenKind::KEYWORDS.iter().any(|(_, known)| *known == kind);
    let word = |token: &Token| token.kind == Ident || keyword(token.kind);
    let touches = |token: &Token| token.span.start <= cursor && cursor <= token.span.end;
    let written = tokens
        .iter()
        .position(|token| word(token) && touches(token));
    // The tokens on either side of the name being written, or of the empty place for one.
    let (before, name, after) = match written {
        Some(index) => (&tokens[..index], tokens[index].span, &tokens[index + 1..]),
        None => {
            let ended = |token: &Token| token.span.end <= cursor && token.kind != Eof;
            let split = tokens.partition_point(ended);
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
            if token.kind == Error && text[token.span.range()].starts_with('"') {
                // Only the `}` is missing: these quotes close the string, and do not begin one
                // in the value.
                let left = open.things[string + 1..].iter().rev();
                let left: String = left.map(closer).collect();
                let whole = format!("{}{left}}}{}", &text[..end], &text[end..]);
                return whole_at(&whole, cursor, in_type);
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

    let mut whole = String::from(&text[..start]);
    whole.push_str(WANTED);
    // A stage of a pipeline is a call.
    let called = |token: &Token| token.kind == LParen && !token.newline_before;
    if previous.is_some_and(|token| token.kind == Pipe) && !after.first().is_some_and(called) {
        whole.push_str("()");
    }
    if in_type {
        whole.push('>');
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
        whole.push_str(&text[copied..upto]);
        whole.extend(left.iter().skip(later).map(closer));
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
    whole.push_str(&text[copied..line_end]);
    whole.extend(ours[blocks..].iter().rev().map(closer));
    if arm.is_some() {
        whole.push_str(" => 0");
    }
    whole.push_str(&text[line_end..]);
    whole.push_str(&"\n}".repeat(blocks));
    Some((whole, name.start + 1))
}

/// Marks the built-in functions among the names that are offered.
const BUILTIN: &str = "built-in";

/// The names to offer at a place: those the checker found there, then the built-in functions,
/// the keywords, and the built-in types where the place takes them.
fn items(found: &Names) -> Vec<Value> {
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

/// What comes from the editor.
enum Incoming {
    Message(Value),
    /// The body of a message that is not JSON, with the reason.
    Malformed(String),
    /// Nothing after this can be read: where the next message starts is not known.
    Lost(io::Error),
}

/// Reads the next message; none at the end of the input.
fn read_message(input: &mut impl BufRead) -> io::Result<Option<Incoming>> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if input.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("Content-Length")
        {
            length = value.trim().parse::<u64>().ok();
        }
    }
    let Some(length) = length else {
        return Err(io::Error::other("message without Content-Length"));
    };
    // The memory grows with what arrives, not with what the header says.
    let mut body = Vec::new();
    if input.take(length).read_to_end(&mut body)? < length as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(match serde_json::from_slice(&body) {
        Ok(message) => Incoming::Message(message),
        Err(err) => Incoming::Malformed(err.to_string()),
    }))
}

/// Hands on every message as it arrives, so that the server knows what is still to come.
fn read_messages(mut input: impl BufRead, messages: &Sender<Incoming>) {
    loop {
        let incoming = match read_message(&mut input) {
            Ok(Some(incoming)) => incoming,
            Ok(None) => return,
            Err(err) => Incoming::Lost(err),
        };
        // An editor may wait for the server to end before it closes the input.
        let last = match &incoming {
            Incoming::Message(message) => message["method"] == "exit",
            Incoming::Malformed(_) => false,
            Incoming::Lost(_) => true,
        };
        if messages.send(incoming).is_err() || last {
            return;
        }
    }
}

fn write_message(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}

struct Server<W> {
    output: W,
    reference: Reference,
    documents: HashMap<String, Document>,
    /// The open files that have to be analyzed again, and whether the editor hears the result
    /// even if it is the one it knows.
    stale: Vec<(String, bool)>,
}

impl<W: Write> Server<W> {
    fn respond(&mut self, id: &Value, result: Value) -> io::Result<()> {
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        )
    }

    /// A session for the file `uri`. The files it imports are read from the unsaved text of
    /// the files the editor has open, before the disk.
    fn session(&self, uri: &str) -> Session<io::Sink> {
        let mut session = Session::new(io::sink());
        if let Some(dir) = file_path(uri).as_deref().and_then(Path::parent) {
            session.vm().set_base_dir(dir);
        }
        for (other, document) in &self.documents {
            if let Some(path) = file_path(other).filter(|_| other != uri) {
                session.provide(&path, document.text.clone());
            }
        }
        session
    }

    /// Takes the text of a file, or with none closes it. Nothing is analyzed yet: the editor may
    /// have sent a newer text already.
    fn update(&mut self, uri: &str, text: Option<String>) -> io::Result<()> {
        match text {
            Some(text) => {
                let known = self.documents.remove(uri);
                let mut document = Document::new(text);
                document.imports = known.map(|known| known.imports).unwrap_or_default();
                self.documents.insert(uri.to_string(), document);
                self.stale.retain(|(stale, _)| stale != uri);
                self.stale.push((uri.to_string(), true));
            }
            None => {
                self.documents.remove(uri);
                self.publish(uri, &[])?;
            }
        }
        // What this file says has a say in whether those that import it are right.
        let path = file_path(uri);
        let importers = self.documents.iter().filter(|(other, document)| {
            let imports = |path| document.imports.contains(path);
            *other != uri && path.as_ref().is_some_and(imports)
        });
        let mut importers: Vec<_> = importers.map(|(other, _)| other.clone()).collect();
        importers.sort();
        for importer in importers {
            if !self.stale.iter().any(|(stale, _)| *stale == importer) {
                self.stale.push((importer, false));
            }
        }
        Ok(())
    }

    /// Analyzes the files that have changed since they were analyzed, and tells the editor
    /// their errors.
    fn settle(&mut self) -> io::Result<()> {
        for (uri, always) in std::mem::take(&mut self.stale) {
            let session = self.session(&uri);
            let Some(document) = self.documents.get_mut(&uri) else {
                continue;
            };
            let known = std::mem::take(&mut document.diagnostics);
            // A mistake of biggo itself must not take the open files with it.
            let analyzed = catch_unwind(AssertUnwindSafe(|| document.analyze(session)));
            if analyzed.is_err() || (!always && document.diagnostics == known) {
                continue;
            }
            let diagnostics = document.diagnostics.iter().map(|diagnostic| {
                json!({
                    "range": document.range(diagnostic.span),
                    "severity": 1,
                    "source": "biggo",
                    "message": diagnostic.message,
                })
            });
            let diagnostics: Vec<Value> = diagnostics.collect();
            self.publish(&uri, &diagnostics)?;
        }
        Ok(())
    }

    fn publish(&mut self, uri: &str, diagnostics: &[Value]) -> io::Result<()> {
        let params = json!({ "uri": uri, "diagnostics": diagnostics });
        let method = "textDocument/publishDiagnostics";
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
        )
    }

    fn hover(&self, params: &Value) -> Value {
        let found = || {
            let uri = params.pointer("/textDocument/uri")?.as_str()?;
            let document = self.documents.get(uri)?;
            let offset = document.offset(params.get("position")?)?;
            let (span, text) = document.describe(offset, self.session(uri), self.reference)?;
            Some(json!({
                "contents": { "kind": "markdown", "value": text },
                "range": document.range(span),
            }))
        };
        found().unwrap_or(Value::Null)
    }

    /// Adds what the reference says to `item`, a name that was offered, if it is that of a
    /// built-in function.
    fn resolve(&self, item: &Value) -> Value {
        let mut item = item.clone();
        let label = item["label"].as_str().filter(|_| item["data"] == BUILTIN);
        if let Some(text) = label.and_then(self.reference) {
            item["documentation"] = json!({ "kind": "markdown", "value": text });
        }
        item
    }

    /// The names that can be written at the cursor; none where the text around it cannot be
    /// analyzed. The editor keeps those that match what is typed so far.
    fn completion(&self, params: &Value) -> Value {
        let found = || {
            let uri = params.pointer("/textDocument/uri")?.as_str()?;
            let document = self.documents.get(uri)?;
            let cursor = document.offset(params.get("position")?)?;
            // A `<` before the cursor compares two values, or else opens the argument of a
            // type.
            [false, true].into_iter().find_map(|in_type| {
                let (text, cursor) = whole_at(&document.text, cursor, in_type)?;
                self.session(uri).names_at(&text, cursor)
            })
        };
        json!(found().map_or(Vec::new(), |found| items(&found)))
    }

    /// The edit that replaces a file with its formatted text; none if it has syntax errors.
    fn formatting(&self, params: &Value) -> Value {
        let edits = || {
            let uri = params.pointer("/textDocument/uri")?.as_str()?;
            let document = self.documents.get(uri)?;
            let formatted = biggo_fmt::format(&document.text).ok()?;
            if formatted == document.text {
                return Some(json!([]));
            }
            let whole = Span::new(0, document.text.len() as u32);
            Some(json!([{ "range": document.range(whole), "newText": formatted }]))
        };
        edits().unwrap_or(Value::Null)
    }

    fn refuse(&mut self, id: &Value, code: i32, message: &str) -> io::Result<()> {
        let error = json!({ "code": code, "message": message });
        write_message(
            &mut self.output,
            &json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        )
    }

    /// Handles one message, and survives a mistake in doing so: the editor goes on with the
    /// next one. Returns false when the editor says to exit.
    fn serve(&mut self, message: &Value) -> io::Result<bool> {
        let handled = catch_unwind(AssertUnwindSafe(|| self.handle(message)));
        handled.unwrap_or_else(|_| {
            if let Some(id) = message.get("id") {
                self.refuse(id, -32603, "biggo made a mistake")?;
            }
            Ok(true)
        })
    }

    fn handle(&mut self, message: &Value) -> io::Result<bool> {
        // An answer is about the texts as they are now.
        if message.get("id").is_some() {
            self.settle()?;
        }
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").unwrap_or(&Value::Null);
        let text_of = |pointer: &str| {
            let text = params.pointer(pointer).and_then(Value::as_str);
            text.map(str::to_string)
        };
        match (method, message.get("id")) {
            ("initialize", Some(id)) => {
                let capabilities = json!({
                    // The editor sends the whole text on every change.
                    "textDocumentSync": 1,
                    "hoverProvider": true,
                    "completionProvider": { "triggerCharacters": ["."], "resolveProvider": true },
                    "documentFormattingProvider": true,
                });
                let info = json!({ "name": "biggo", "version": env!("CARGO_PKG_VERSION") });
                self.respond(
                    id,
                    json!({ "capabilities": capabilities, "serverInfo": info }),
                )?;
            }
            ("textDocument/didOpen", _) => {
                if let (Some(uri), Some(text)) =
                    (text_of("/textDocument/uri"), text_of("/textDocument/text"))
                {
                    self.update(&uri, Some(text))?;
                }
            }
            ("textDocument/didChange", _) => {
                let text = text_of("/contentChanges/0/text");
                if let (Some(uri), Some(text)) = (text_of("/textDocument/uri"), text) {
                    self.update(&uri, Some(text))?;
                }
            }
            ("textDocument/didClose", _) => {
                if let Some(uri) = text_of("/textDocument/uri") {
                    self.update(&uri, None)?;
                }
            }
            ("textDocument/hover", Some(id)) => {
                let result = self.hover(params);
                self.respond(id, result)?;
            }
            ("textDocument/completion", Some(id)) => {
                let result = self.completion(params);
                self.respond(id, result)?;
            }
            ("completionItem/resolve", Some(id)) => {
                let result = self.resolve(params);
                self.respond(id, result)?;
            }
            ("textDocument/formatting", Some(id)) => {
                let result = self.formatting(params);
                self.respond(id, result)?;
            }
            ("shutdown", Some(id)) => self.respond(id, Value::Null)?,
            ("exit", _) => return Ok(false),
            // A request this server does not know must still get an answer.
            (_, Some(id)) => {
                self.refuse(id, -32601, &format!("unknown method `{method}`"))?;
            }
            _ => {}
        }
        Ok(true)
    }
}

/// Whether the editor does not want the answer to `request` any more, as when the user has typed
/// on.
fn given_up(request: &Value, later: &VecDeque<Incoming>) -> bool {
    let Some(id) = request.get("id") else {
        return false;
    };
    later.iter().any(|incoming| match incoming {
        Incoming::Message(message) => {
            message["method"] == "$/cancelRequest" && message.pointer("/params/id") == Some(id)
        }
        _ => false,
    })
}

/// Serves an editor until it says to exit or closes the input. When it types faster than the
/// texts can be analyzed, only the last one is.
pub fn serve(
    input: impl BufRead + Send,
    output: impl Write,
    reference: Reference,
) -> io::Result<()> {
    let mut server = Server {
        output,
        reference,
        documents: HashMap::new(),
        stale: Vec::new(),
    };
    let (sender, messages) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || read_messages(input, &sender));
        let mut waiting = VecDeque::new();
        loop {
            waiting.extend(messages.try_iter());
            let incoming = match waiting.pop_front() {
                Some(incoming) => incoming,
                None => {
                    server.settle()?;
                    match messages.recv() {
                        Ok(incoming) => incoming,
                        Err(_) => return Ok(()),
                    }
                }
            };
            let message = match incoming {
                Incoming::Message(message) => message,
                Incoming::Malformed(reason) => {
                    server.refuse(&Value::Null, -32700, &reason)?;
                    continue;
                }
                Incoming::Lost(err) => return Err(err),
            };
            if given_up(&message, &waiting) {
                server.refuse(&message["id"], -32800, "cancelled")?;
            } else if !server.serve(&message)? {
                return Ok(());
            }
        }
    })
}
