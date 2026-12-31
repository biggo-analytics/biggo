//! What a name stands for: its declaration, every place where it is used, and another name
//! for it.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use biggo_plan::Name;
use biggo_syntax::ast::{Ast, Expr, Pattern, PatternKind, StmtKind};
use biggo_syntax::{Span, Token, TokenKind};
use biggo_types::{Declared, Index, NameKind, Type, Use};
use serde_json::{Value, json};

use crate::Reference;
use crate::completion::ends_value;
use crate::document::{Document, Text, file_path};
use crate::workspace::{Program, Workspace, line_of};

fn holds(span: Span, offset: u32) -> bool {
    span.start <= offset && offset <= span.end
}

/// The name that stands at `offset`.
fn name_at(index: &Index, offset: u32) -> Option<&Use> {
    index.uses.iter().find(|name| holds(name.span, offset))
}

/// Text of a program as a block of Markdown.
fn code(text: &str) -> String {
    format!("```biggo\n{text}\n```")
}

/// What stands at `offset`, in Markdown, and where it begins and ends: a name with its
/// declaration, a built-in function, of which `reference` tells, or else the type of the
/// smallest expression, unless an error hides it.
fn describe(
    document: &Document,
    index: &Index,
    offset: u32,
    reference: Reference,
) -> Option<(Span, String)> {
    if let Some(name) = name_at(index, offset) {
        let mut text = code(&name.head()?);
        if let Some(comment) = name.comment() {
            text.push_str(&format!("\n\n---\n\n{comment}"));
        }
        return Some((name.span, text));
    }
    let ast = &index.input.ast;
    let called = ast.expr_ids().find_map(|id| match ast.expr(id) {
        Expr::Call { callee, .. } => {
            Some(ast.span(*callee)).filter(|callee| holds(*callee, offset))
        }
        _ => None,
    });
    if let Some(span) = called {
        let entries = reference(&document.text[span.range()]);
        if !entries.is_empty() {
            let texts: Vec<String> = entries.iter().map(|entry| entry.markdown()).collect();
            return Some((span, texts.join("\n\n---\n\n")));
        }
    }
    let candidates = ast.expr_ids().filter_map(|id| {
        let ty = index.types[id.index()].as_ref()?;
        Some((ast.span(id), ty)).filter(|(span, _)| holds(*span, offset))
    });
    let smallest = candidates.min_by_key(|(span, _)| span.end - span.start);
    let (span, ty) = smallest.filter(|(_, ty)| !ty.is_error())?;
    Some((span, code(&ty.to_string())))
}

/// Where something is declared: the file, as `Workspace::file` has it, and the place in it.
#[derive(Clone, PartialEq)]
struct Origin {
    file: Arc<Path>,
    span: Span,
}

/// A place in a program where a name changes, and what stands there then.
struct Edit {
    span: Span,
    text: String,
    /// Where the new name begins in `text`.
    name: u32,
}

/// Where `span` is once the `edits` are made, which are in the order of the text.
fn moved(edits: &[Edit], span: Span) -> Span {
    let before = edits.partition_point(|edit| edit.span.start < span.start);
    let grown = |edit: &Edit| edit.text.len() as i64 - i64::from(edit.span.end - edit.span.start);
    let shift: i64 = edits[..before].iter().map(grown).sum();
    let at = |offset: u32| (i64::from(offset) + shift) as u32;
    match edits.get(before) {
        Some(edit) if edit.span == span => {
            let start = at(span.start);
            Span::new(start + edit.name, start + edit.text.len() as u32)
        }
        _ => Span::new(at(span.start), at(span.end)),
    }
}

/// The fields of the record patterns in `ast` whose name is also that of the value.
fn short_fields(ast: &Ast) -> HashSet<u32> {
    fn collect(patterns: &[Pattern], found: &mut HashSet<u32>) {
        for pattern in patterns {
            if let PatternKind::Record(fields) = &pattern.kind {
                for field in fields {
                    if field.patterns.is_empty() {
                        found.insert(field.name.span.start);
                    }
                    collect(&field.patterns, found);
                }
            }
        }
    }
    let mut found = HashSet::new();
    for id in ast.expr_ids() {
        if let Expr::Match { arms, .. } = ast.expr(id) {
            for arm in arms {
                collect(&arm.patterns, &mut found);
            }
        }
    }
    found
}

impl Workspace {
    /// The open file and the place in it that a request is about.
    fn place<'w>(&'w self, params: &'w Value) -> Option<(&'w str, &'w Document, u32)> {
        let (uri, document) = self.document(params)?;
        let offset = document.text.offset(params.get("position")?)?;
        Some((uri, document, offset))
    }

    pub fn hover(&self, params: &Value, reference: Reference) -> Option<Value> {
        let (uri, document, offset) = self.place(params)?;
        let index = self.index(uri, document);
        let (span, text) = describe(document, index, offset, reference)?;
        Some(json!({
            "contents": { "kind": "markdown", "value": text },
            "range": document.text.range(span),
        }))
    }

    /// Where the name at the cursor is declared. For the path of an import, that is the file.
    pub fn definition(&self, params: &Value) -> Option<Value> {
        let (uri, document, offset) = self.place(params)?;
        let index = self.index(uri, document);
        for stmt in &index.input.ast.stmts {
            if let StmtKind::Import {
                path, path_span, ..
            } = &stmt.kind
                && holds(*path_span, offset)
            {
                let own = file_path(uri).unwrap_or_default();
                let folder = own.parent().unwrap_or(Path::new(""));
                let path = biggo_eval::normalize(&folder.join(&**path));
                let start = json!({ "line": 0, "character": 0 });
                let range = json!({ "start": start, "end": start });
                let uri = path.is_file().then(|| self.uri_of(&path))?;
                return Some(json!({ "uri": uri, "range": range }));
            }
        }
        let declared = name_at(index, offset)?.declared.as_ref()?;
        let (uri, range) = match &*declared.input.name {
            "" => (uri.to_string(), document.text.range(declared.span)),
            path => {
                let text = Text::new(declared.input.text.clone());
                (self.uri_of(Path::new(path)), text.range(declared.span))
            }
        };
        Some(json!({ "uri": uri, "range": range }))
    }

    /// The places in the open file where the name at the cursor stands for the same thing.
    pub fn highlight(&self, params: &Value) -> Option<Value> {
        let (uri, document, offset) = self.place(params)?;
        let index = self.index(uri, document);
        let own = self.file_of(uri);
        let origin = self.origin(name_at(index, offset)?.declared.as_ref()?, &own);
        let places = self.uses_of(index, &own, &origin);
        let places = places.map(|name| json!({ "range": document.text.range(name.span) }));
        Some(places.collect())
    }

    /// Where a name is declared that the program in the file `own` uses. That program has no name
    /// in its own index.
    fn origin(&self, declared: &Declared, own: &Arc<Path>) -> Origin {
        Origin {
            file: match &*declared.input.name {
                "" => own.clone(),
                other => self.file(Path::new(other)),
            },
            span: declared.span,
        }
    }

    /// The places in the program in the file `own` that name what is declared at `origin`.
    fn uses_of<'i>(
        &'i self,
        index: &'i Index,
        own: &'i Arc<Path>,
        origin: &'i Origin,
    ) -> impl Iterator<Item = &'i Use> {
        index.uses.iter().filter(move |name| {
            let declared = name.declared.as_ref();
            declared.is_some_and(|declared| self.origin(declared, own) == *origin)
        })
    }

    /// Where the name at the cursor is declared, and the programs that may use it. All of them
    /// are looked at anew, so that they are what is on the disk now. None if a file has changed
    /// even so.
    fn users(&self, params: &Value) -> Option<(Origin, Vec<Program>)> {
        let (uri, document, offset) = self.place(params)?;
        let program = self.program(uri, document);
        let declared = name_at(&program.index, offset)?.declared.clone()?;
        let origin = self.origin(&declared, &program.file);
        let programs = match declared.is_shared() && program.path.is_some() {
            true => self.users_of(&origin.file),
            false => vec![program],
        };
        let declares = |program: &Program| {
            program.file == origin.file && *program.text == *declared.input.text
        };
        programs.iter().any(declares).then_some((origin, programs))
    }

    /// Every place where the name at the cursor is used, in all the programs that can use it.
    pub fn references(&self, params: &Value) -> Option<Value> {
        let (origin, programs) = self.users(params)?;
        let declaration = params.pointer("/context/includeDeclaration") != Some(&json!(false));
        let mut places = Vec::new();
        for program in &programs {
            for name in self.uses_of(&program.index, &program.file, &origin) {
                let declares = program.file == origin.file && name.span == origin.span;
                if declaration || !declares {
                    let range = program.text.range(name.span);
                    places.push(json!({ "uri": program.uri, "range": range }));
                }
            }
        }
        Some(json!(places))
    }

    /// The name at the cursor and its place, if it can have another one.
    pub fn can_rename(&self, params: &Value) -> Result<Value, String> {
        let nothing = "there is no name here that can be changed";
        let (uri, document, offset) = self.place(params).ok_or(nothing)?;
        let name = name_at(self.index(uri, document), offset).ok_or(nothing)?;
        if name.kind == NameKind::Column {
            return Err(format!(
                "`{}` is a column: its name comes from the data, or from the call that adds it",
                name.name
            ));
        }
        name.declared.as_ref().ok_or(nothing)?;
        let range = document.text.range(name.span);
        Ok(json!({ "range": range, "placeholder": &*name.name }))
    }

    /// The edits that give what stands at the cursor the name that is asked for, wherever it is
    /// used. There are none if a program would not pass any more, or if some name would stand
    /// for something else.
    pub fn rename(&self, params: &Value) -> Result<Value, String> {
        self.can_rename(params)?;
        let wanted = params["newName"].as_str().unwrap_or("").trim();
        let written = Name(wanted).to_string();
        let lexed = biggo_syntax::lex(&written);
        let is_name = matches!(&lexed.tokens[..], [name, _] if name.kind == TokenKind::Ident);
        if wanted.is_empty() || !is_name {
            return Err(format!("`{wanted}` cannot be a name"));
        }
        let changing = "a file is being written to; try again";
        let (origin, programs) = self.users(params).ok_or(changing)?;
        let declares = |program: &&Program| program.file == origin.file;
        let name = programs.iter().find(declares);
        let name = name.map_or("", |program| unquoted(&program.text[origin.span.range()]));
        for program in &programs {
            let Some(line) = self.unsettled(program, &origin, name) else {
                continue;
            };
            let file = program.file_name();
            return Err(match program.index.errors.is_empty() {
                true => format!(
                    "`{name}` in line {line} of `{file}` can stand for a column instead: the \
                     table there can be any that the function is given"
                ),
                false => format!(
                    "`{file}` has mistakes, and `{name}` in line {line} may be this name too; \
                     mend them first"
                ),
            });
        }
        let mut changes = Vec::new();
        for program in &programs {
            let short = short_fields(&program.index.input.ast);
            let edits = self.uses_of(&program.index, &program.file, &origin);
            let edits = edits.map(|name| {
                // In `{ qty }`, the field keeps its name.
                let field = match short.contains(&name.span.start) {
                    true => format!("{}: ", &program.text[name.span.range()]),
                    false => String::new(),
                };
                Edit {
                    span: name.span,
                    name: field.len() as u32,
                    text: field + &written,
                }
            });
            changes.push(edits.collect::<Vec<Edit>>());
        }
        self.allow(&programs, &changes, &origin, wanted)?;
        let changes = programs.iter().zip(&changes);
        let changes = changes.filter(|(_, edits)| !edits.is_empty());
        let changes = changes.map(|(program, edits)| {
            let edits = edits.iter().map(
                |edit| json!({ "range": program.text.range(edit.span), "newText": edit.text }),
            );
            (program.uri.clone(), edits.collect::<Value>())
        });
        let changes: serde_json::Map<String, Value> = changes.collect();
        Ok(json!({ "changes": changes }))
    }

    /// Checks that the programs mean the same once the `changes` are made, those of each
    /// program at its place in the list, with which `wanted` is what is declared at `declared`.
    fn allow(
        &self,
        programs: &[Program],
        changes: &[Vec<Edit>],
        declared: &Origin,
        wanted: &str,
    ) -> Result<(), String> {
        let changed: Vec<Arc<str>> = programs
            .iter()
            .zip(changes)
            .map(|(program, edits)| {
                let mut text = String::new();
                let mut kept = 0;
                for edit in edits {
                    text.push_str(&program.text[kept..edit.span.start as usize]);
                    text.push_str(&edit.text);
                    kept = edit.span.end as usize;
                }
                text.push_str(&program.text[kept..]);
                text.into()
            })
            .collect();
        let shifted = |origin: Origin| {
            let program = programs.iter().position(|other| other.file == origin.file);
            let edits = program.map_or(&[][..], |program| &changes[program]);
            Origin {
                span: moved(edits, origin.span),
                file: origin.file,
            }
        };
        for ((program, edits), text) in programs.iter().zip(changes).zip(&changed) {
            let mut session = self.session(program.path.as_deref());
            for (other, text) in programs.iter().zip(&changed) {
                session.provide(&other.file, text.clone());
            }
            let (before, after) = (&program.index, session.index(text));
            // The mistakes that were there before stay where they are, if they stay at all.
            let mistakes = before.errors.iter();
            let mistakes = mistakes.map(|error| moved(edits, error.span).start);
            let mistakes: HashSet<u32> = mistakes.collect();
            let mut errors = after.errors.iter();
            if let Some(error) = errors.find(|error| !mistakes.contains(&error.span.start)) {
                let error = &error.message;
                return Err(format!("`{wanted}` cannot be the name here: {error}"));
            }
            let taken = |word: &str, line: u32| {
                Err(format!(
                    "`{wanted}` cannot be the name here: it is taken, and `{word}` in line {line} \
                     of {} would mean something else",
                    program.file_name()
                ))
            };
            let own = &program.file;
            let origin = |name: &Use| Some(self.origin(name.declared.as_ref()?, own));
            let same = |one: &Use| {
                let span = moved(edits, one.span);
                let uses = &after.uses;
                let other = uses.partition_point(|other| other.span.start < span.start);
                uses.get(other).is_some_and(|other| {
                    let still = origin(one).map(shifted) == origin(other);
                    other.span == span && other.kind == one.kind && still
                })
            };
            if let Some(name) = before.uses.iter().find(|name| !same(name)) {
                return taken(&name.name, program.line(name.span));
            }
            // Nothing else has the name now, unless it was a mistake that is gone.
            let own_places = edits.iter().map(|edit| moved(edits, edit.span).start);
            let known: HashSet<u32> = own_places.chain(mistakes).collect();
            let renamed = shifted(declared.clone());
            let mut uses = self.uses_of(&after, own, &renamed);
            if let Some(name) = uses.find(|name| !known.contains(&name.span.start)) {
                return taken(&name.name, line_of(text, name.span));
            }
            // With another name, a mistake can be gone, and more is known then.
            let known = |ty: &Option<Type>| ty.as_ref().is_some_and(|ty| !ty.is_error());
            let mut types = before.types.iter().zip(&after.types);
            if types.any(|(before, after)| known(before) && before != after) {
                return Err(format!("`{wanted}` cannot be the name here"));
            }
        }
        Ok(())
    }

    /// The line of a place in `program` where `name`, which is declared at `origin`, may stand for
    /// that or for something else. In a program with mistakes these can keep from being known
    /// what a word stands for that the checker did not come to.
    fn unsettled(&self, program: &Program, origin: &Origin, name: &str) -> Option<u32> {
        let Index {
            input,
            errors,
            uses,
            ..
        } = &program.index;
        let columns = uses.iter().filter(|column| column.kind == NameKind::Column);
        let columns = columns.filter(|column| &*column.name == name);
        let doubtful = self.uses_of(&program.index, &program.file, origin);
        let doubtful = doubtful.chain(columns).filter(|name| !name.sure);
        let doubtful: Vec<Span> = doubtful.map(|name| name.span).collect();
        if errors.is_empty() {
            return doubtful.first().map(|span| program.line(*span));
        }
        let known = uses.iter().map(|name| name.span);
        let known = known.filter(|span| !doubtful.contains(span));
        let mut known: HashSet<u32> = known.map(|span| span.start).collect();
        // What a built-in function is given by name is its own, or a column, unless that is the
        // mistake.
        let built_in = biggo_types::builtin_names();
        let mistakes: HashSet<u32> = errors.iter().map(|error| error.span.start).collect();
        for id in input.ast.expr_ids() {
            if let Expr::Call { callee, args, .. } = input.ast.expr(id) {
                let callee = input.ast.span(*callee);
                if built_in.contains(&&program.text[callee.range()])
                    && !known.contains(&callee.start)
                {
                    let names = args.iter().filter_map(|arg| arg.name);
                    let names = names.map(|name| name.span.start);
                    known.extend(names.filter(|name| !mistakes.contains(name)));
                }
            }
        }
        let named = |file: bool| -> HashSet<&str> {
            let uses = uses.iter();
            let uses = uses.filter(|name| (name.kind == NameKind::Module) == file);
            uses.map(|name| &*name.name).collect()
        };
        let (files, others) = (named(true), named(false));
        let tokens = biggo_syntax::lex(&program.text).tokens;
        let within = brackets(&tokens);
        let kind = |index: usize| tokens.get(index).map(|token| token.kind);
        let word = |index: usize| {
            let name = kind(index) == Some(TokenKind::Ident);
            name.then(|| unquoted(&program.text[tokens[index].span.range()]))
        };
        let mut places = (0..tokens.len()).filter(|&index| {
            let Span { start, .. } = tokens[index].span;
            let before = |steps: usize| index.checked_sub(steps).and_then(kind);
            // The name of a field. After a dot it is one unless the name before that can be the
            // name of a file.
            let field = match before(1) {
                Some(TokenKind::Dot) => match before(2) {
                    Some(TokenKind::Ident) if before(3) != Some(TokenKind::Dot) => {
                        let record = word(index - 2);
                        record.is_some_and(|name| others.contains(name) && !files.contains(name))
                    }
                    Some(before) => ends_value(before),
                    None => false,
                },
                Some(TokenKind::LBrace | TokenKind::Comma) => {
                    let named = kind(index + 1) == Some(TokenKind::Colon);
                    named && within[index] == Some(TokenKind::LBrace)
                }
                _ => false,
            };
            word(index) == Some(name) && !field && !known.contains(&start)
        });
        let hidden = places.next().map(|index| tokens[index].span);
        // A string without an end takes the rest of the line with it, and an `@` the next word.
        // One that lacks the `{` of a value has it in its text.
        let mut broken = tokens.iter().filter(|token| {
            let Span { start, end } = token.span;
            match token.kind {
                TokenKind::Error | TokenKind::Date => true,
                TokenKind::Ident => false,
                _ => mistakes.iter().any(|at| start < *at && *at < end),
            }
        });
        let swallowed = broken.find_map(|token| {
            let word = word_in(&program.text[token.span.range()], name)?;
            let start = token.span.start + word as u32;
            Some(Span::new(start, start + name.len() as u32))
        });
        let place = hidden.into_iter().chain(swallowed);
        let place = place.min_by_key(|span| span.start)?;
        Some(program.line(place))
    }
}

/// The innermost bracket that is open at each of the `tokens`.
fn brackets(tokens: &[Token]) -> Vec<Option<TokenKind>> {
    use TokenKind::{LBrace, LBracket, LParen, RBrace, RBracket, RParen};
    let mut open = Vec::new();
    let innermost = tokens.iter().map(|token| {
        let innermost = open.last().copied();
        match token.kind {
            LParen | LBracket | LBrace => open.push(token.kind),
            RParen | RBracket | RBrace => drop(open.pop()),
            _ => (),
        }
        innermost
    });
    innermost.collect()
}

/// Where `name` stands in `text` as a whole word.
fn word_in(text: &str, name: &str) -> Option<usize> {
    let part = |c: char| c == '_' || c.is_alphanumeric();
    let places = text.match_indices(name).map(|(start, _)| start);
    let mut places = places.filter(|start| !text[..*start].ends_with(part));
    places.find(|start| !text[start + name.len()..].starts_with(part))
}

/// A name without the backquotes that it may be written in.
fn unquoted(name: &str) -> &str {
    name.trim_matches('`')
}
