use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use crate::ast::{
    Arg, Ast, BinaryOp, Date, Expr, ExprId, FieldPattern, FieldType, Ident, LambdaParam, MatchArm,
    Param, Pattern, PatternKind, Stmt, StmtKind, TypeExpr, TypeKind, UnaryOp,
};
use crate::diag::Diagnostic;
use crate::foreign;
use crate::intern::{Interner, Symbol};
use crate::lexer::{Lexed, lex};
use crate::quote::unescape;
use crate::scalar;
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// The result of parsing one source file. When there are diagnostics, `ast` holds only the
/// statements that parsed cleanly.
#[derive(Debug)]
pub struct Parsed {
    pub ast: Ast,
    pub diagnostics: Vec<Diagnostic>,
    /// The `//` comments, in source order, for tools that rewrite the source.
    pub comments: Vec<Span>,
    /// The only problem is that the input stops too early, as in `f(1,` or an unclosed block.
    /// An interactive prompt should read another line instead of reporting the error.
    pub incomplete: bool,
}

pub fn parse(source: &str, interner: &mut Interner) -> Parsed {
    if u32::try_from(source.len()).is_err() {
        let diag = Diagnostic::new(Span::new(0, 0), "source file is larger than 4 GiB");
        return Parsed {
            ast: Ast::default(),
            diagnostics: vec![diag],
            comments: Vec::new(),
            incomplete: false,
        };
    }
    let Lexed {
        tokens,
        diags,
        comments,
        unfinished,
    } = lex(source);
    let mut parser = Parser {
        src: source,
        tokens,
        pos: 0,
        depth: 0,
        nesting: 0,
        hit_eof: false,
        speculating: false,
        ast: Ast::default(),
        diags,
        interner,
    };
    parser.program();
    parser.diags.sort_by_key(|diag| diag.span.start);
    Parsed {
        ast: parser.ast,
        comments,
        incomplete: (parser.hit_eof || unfinished) && parser.diags.len() == 1,
        diagnostics: parser.diags,
    }
}

/// How a string is written.
#[derive(Clone, Copy)]
struct Form {
    /// `r"..."`: a backslash stands for itself.
    raw: bool,
    /// `f"..."`: values stand in it, in braces.
    holds: bool,
    /// Between `"""`, over several lines.
    block: bool,
}

impl Form {
    /// The form of the string that `text` begins with.
    fn of(text: &str) -> Form {
        let (raw, holds) = (text.starts_with('r'), text.starts_with('f'));
        let block = text.trim_start_matches(['r', 'f']).starts_with("\"\"\"");
        Form { raw, holds, block }
    }

    /// How long the quotes at either end are.
    fn quotes(self) -> usize {
        if self.block { 3 } else { 1 }
    }

    /// How long what stands before the text is.
    fn opening(self) -> usize {
        self.quotes() + usize::from(self.raw || self.holds)
    }
}

/// Marks a syntax error whose diagnostic has already been recorded.
struct ParseError;

type PResult<T> = Result<T, ParseError>;

enum Infix {
    Pipe,
    Binary(BinaryOp),
}

/// How deeply expressions and types may nest. The parser and everything that walks the tree
/// recurse once per level, so this bounds their stack use.
const MAX_NESTING: u32 = 256;

/// How long a chain may be: the terms of a sum, the steps of a pipeline, the arms of a `match`
/// or of an `if`. A chain is as deep a tree as it is long. The engine leaves room for this many
/// (`WORKER_STACK` in biggo-exec).
const MAX_LINKS: u32 = 10_000;

/// What an arm of a `match` begins with, and what follows it, in messages.
const PATTERN: &str = "a pattern, such as `5`, `1 to 5`, `> 5` or `_`";
const ARROW: &str = "`=>`";
/// What stands in a pattern after `>` and its like, and after `to`.
const COMPARED: &str = "a literal to compare with";
const RANGE_END: &str = "a literal at the end of the range";
/// What `import` waits for.
const PATH: &str = "the path of a file, in quotes";
/// What stands between the `<` and `>` of a function, and what follows its name.
const TYPE_PARAM: &str = "a name for a type, such as `T`";
const PARAMS: &str = "`(`";

const NOT_POWER: u8 = 7;
const NEG_POWER: u8 = 17;

/// The left and right binding powers of an infix operator; a higher power binds tighter.
fn infix(kind: TokenKind) -> Option<(Infix, u8, u8)> {
    let (op, left, right) = match kind {
        TokenKind::Pipe => return Some((Infix::Pipe, 1, 2)),
        TokenKind::Or => (BinaryOp::Or, 3, 4),
        TokenKind::And => (BinaryOp::And, 5, 6),
        TokenKind::EqEq => (BinaryOp::Eq, 9, 10),
        TokenKind::NotEq => (BinaryOp::Ne, 9, 10),
        TokenKind::Lt => (BinaryOp::Lt, 9, 10),
        TokenKind::LtEq => (BinaryOp::Le, 9, 10),
        TokenKind::Gt => (BinaryOp::Gt, 9, 10),
        TokenKind::GtEq => (BinaryOp::Ge, 9, 10),
        TokenKind::In => (BinaryOp::In, 9, 10),
        // Right-associative: `a ?? b ?? c` is `a ?? (b ?? c)`.
        TokenKind::Coalesce => (BinaryOp::Coalesce, 12, 11),
        TokenKind::Plus => (BinaryOp::Add, 13, 14),
        TokenKind::Minus => (BinaryOp::Sub, 13, 14),
        TokenKind::Star => (BinaryOp::Mul, 15, 16),
        TokenKind::Slash => (BinaryOp::Div, 15, 16),
        TokenKind::Percent => (BinaryOp::Rem, 15, 16),
        _ => return None,
    };
    Some((Infix::Binary(op), left, right))
}

fn starts_expr(kind: TokenKind) -> bool {
    use TokenKind::*;
    matches!(
        kind,
        Ident
            | Int
            | Float
            | Str
            | FStrStart
            | Decimal
            | Date
            | Match
            | True
            | False
            | Null
            | LParen
            | LBracket
            | LBrace
            | If
            | Minus
            | Not
    )
}

struct Parser<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    /// Number of `(` and `[` open in the current block. A line break can end a statement only
    /// while this is zero.
    depth: u32,
    /// Current recursion depth of `nested`.
    nesting: u32,
    /// Whether an error was reported because the input ended.
    hit_eof: bool,
    /// Set while trying a parse that may be undone, which must not change the tokens.
    speculating: bool,
    ast: Ast,
    diags: Vec<Diagnostic>,
    interner: &'a mut Interner,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Token {
        self.tokens[self.pos]
    }

    fn peek_second(&self) -> Token {
        self.tokens[(self.pos + 1).min(self.tokens.len() - 1)]
    }

    /// The kind of the token `n` places after the current one.
    fn peek_nth(&self, n: usize) -> TokenKind {
        self.tokens[(self.pos + n).min(self.tokens.len() - 1)].kind
    }

    fn at(&self, kind: TokenKind) -> bool {
        self.peek().kind == kind
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek();
        if tok.kind != TokenKind::Eof {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: TokenKind) -> bool {
        let found = self.at(kind);
        if found {
            self.bump();
        }
        found
    }

    fn text(&self, span: Span) -> &'a str {
        &self.src[span.range()]
    }

    /// Interns the name written by an identifier token: for one in backticks, what is
    /// between them.
    fn name(&mut self, span: Span) -> Symbol {
        let text = self.text(span);
        let quoted = text
            .strip_prefix('`')
            .and_then(|text| text.strip_suffix('`'));
        let Some(body) = quoted else {
            return self.interner.intern(text);
        };
        let name = self.unescape(body, span.start as usize + 1, false);
        let name = name.unwrap_or(body.into());
        // The compiler gives such names to what it adds to a query itself.
        if name.contains('\0') {
            self.error(span, "a name cannot hold the character `\\0`");
        }
        self.interner.intern(&name)
    }

    /// The text that `body`, which starts at `start`, stands for with its escapes. With
    /// `holds`, values can stand in it in braces.
    fn unescape(&mut self, body: &'a str, start: usize, holds: bool) -> PResult<Cow<'a, str>> {
        unescape(body, holds).map_err(|(place, message)| {
            let span = Span::new((start + place.start) as u32, (start + place.end) as u32);
            self.error(span, message)
        })
    }

    /// The end of the last consumed token.
    fn prev_end(&self) -> u32 {
        match self.pos.checked_sub(1) {
            Some(prev) => self.tokens[prev].span.end,
            None => 0,
        }
    }

    fn error(&mut self, span: Span, message: impl Into<String>) -> ParseError {
        self.diags.push(Diagnostic::new(span, message));
        ParseError
    }

    /// Reports that the current token is not `what`.
    fn expected(&mut self, what: &str) -> ParseError {
        let tok = self.peek();
        match tok.kind {
            // The lexer has already reported this token.
            TokenKind::Error => ParseError,
            TokenKind::Eof => {
                self.hit_eof = true;
                // The end of the file is seldom the place to look at.
                if let Some(open) = self.unclosed() {
                    let message = format!("this `{}` is never closed", self.text(open));
                    return self.error(open, message);
                }
                let end = self.prev_end();
                let message = format!("expected {what}, found end of file");
                self.error(Span::new(end, end), message)
            }
            // When the line ran out, point at where it stopped, not at whatever follows.
            _ if tok.newline_before && self.pos > 0 => {
                let end = self.prev_end();
                let message = format!("expected {what}, found end of line");
                self.error(Span::new(end, end), message)
            }
            _ => {
                let span = match tok.kind {
                    // Of a string that goes on after a value, only the `}` is in the way.
                    TokenKind::FStrMiddle | TokenKind::FStrEnd => {
                        Span::new(tok.span.start, tok.span.start + 1)
                    }
                    _ => tok.span,
                };
                let mut message = format!("expected {what}, found `{}`", self.text(span));
                if let Some(advice) = self.advice(what) {
                    message.push_str("; ");
                    message.push_str(&advice);
                }
                self.error(span, message)
            }
        }
    }

    /// The bracket that is still open when the file ends.
    fn unclosed(&self) -> Option<Span> {
        use TokenKind::*;
        let mut open = Vec::new();
        for token in &self.tokens {
            match token.kind {
                LParen | LBracket | LBrace | FStrStart => open.push(token.span),
                RParen | RBracket | RBrace | FStrEnd => drop(open.pop()),
                _ => {}
            }
        }
        open.pop()
    }

    /// What to write in place of the current token, which stands where `what` is expected,
    /// when another language has it there.
    fn advice(&self, what: &str) -> Option<String> {
        use TokenKind::*;
        let tok = self.peek();
        let before = self.tokens[self.pos.checked_sub(1)?];
        let text = self.text(tok.span);
        let after_value = matches!(
            before.kind,
            Ident
                | Int
                | Float
                | Str
                | FStrEnd
                | Decimal
                | Date
                | True
                | False
                | Null
                | RParen
                | RBracket
        );
        let advice = match tok.kind {
            // `map(xs, lambda x: x + 1)`
            _ if before.kind == Ident && foreign::first(self.text(before.span)).is_some() => {
                foreign::first(self.text(before.span))?
            }
            _ if what == ARROW && self.arm_advice().is_some() => self.arm_advice()?,
            _ if what == PATTERN => self.pattern_advice()?,
            // `> limit => ...`
            Ident if what == COMPARED || what == RANGE_END => {
                let op = if what == COMPARED {
                    self.text(before.span)
                } else {
                    "<="
                };
                return Some(format!(
                    "a condition stands after `if`, as in `n if n {op} {text}`"
                ));
            }
            // `import shop from "shop.bgo"`
            Ident | LBrace | Star if what == PATH => {
                return Some(r#"as in `import "lib/shop.bgo" as shop`"#.to_string());
            }
            Ident | If if after_value => foreign::after_value(text)?,
            // `{ x = 1 }`
            Eq if what == "`,` or `}`" && before.kind == Ident => {
                return Some(format!(
                    "a field stands before a colon, as in `{{ {}: 1 }}`",
                    self.text(before.span)
                ));
            }
            // `fn first[T](xs: list<T>)`
            LBracket if what == PARAMS => {
                "names for types stand in `<` and `>`, as in `fn first<T>(xs: list<T>)`"
            }
            // `fn<T>(xs: list<T>) { xs[0] }`
            Lt if before.kind == Fn => {
                "names for types follow the name of a function, as in `fn first<T>(xs: list<T>)`"
            }
            // `fn largest<T: float>(xs: list<T>)`
            Colon if what == "`,` or `>`" => {
                "it stands for any type that the function can work with, without a condition"
            }
            // `type Pair<T> = { a: T, b: T }`
            Lt if what == "`=`" && self.tokens[self.pos - 2].kind == Type => {
                "only a function has names for types, as in `fn first<T>(xs: list<T>)`"
            }
            // `{ "x": 1 }`, `import "x.bgo" as "x"`
            Str if what == "a field name" || what == "a name for the file" => {
                "a name stands without quotes"
            }
            // `rename("New name" = old)`
            Eq if before.kind == Str => {
                let name = self.text(before.span).trim_matches('"');
                return Some(format!(
                    "a name with a space in it is in backticks: `{name}`"
                ));
            }
            Eq if after_value => "`==` compares, and `let x = 1` gives a name its value",
            Bar if after_value => "`or` joins conditions, and `|>` goes on with a pipeline",
            // `map(xs, |x| x + 1)`
            Bar if what == "an expression" => "a function is written as in `fn(x) { x + 1 }`",
            Question if after_value => "`if a { b } else { c }` chooses a value",
            // The arm of a `match` goes on too early.
            FatArrow if what == RANGE_END || what == "`,` or `}`" => return None,
            FatArrow | Arrow if after_value => "a function is written as in `fn(x) { x + 1 }`",
            Colon if what.contains('{') => "a block is written in braces, as in `if a { b }`",
            Colon if what.contains(')') && before.kind == Ident => {
                let name = self.text(before.span);
                return Some(format!(
                    "an argument gets its name with `=`, as in `{name} = 1`"
                ));
            }
            Gt if before.kind == Percent => "a pipeline is written with `|>`",
            // `F"{x}"`, `rf"{x}"`
            Str if before.kind == Ident && before.span.end == tok.span.start => {
                match self.text(before.span).to_lowercase().as_str() {
                    "f" => "a string with values in it is written `f\"{x}\"`, with a small `f`",
                    "r" => {
                        "a string that takes `\\` as it is, is written `r\"\\d\"`, with a small `r`"
                    }
                    "rf" | "fr" => "a string has one letter before it, `f` or `r`",
                    _ => "a string with values in it is written `f\"{x}\"`",
                }
            }
            Str | FStrStart if after_value && !tok.newline_before => {
                "texts are put together with `+`, or in one, as in `f\"{a} {b}\"`"
            }
            Eq if matches!(before.kind, Plus | Minus | Star | Slash) => {
                "a variable does not change; `let x = x + 1` makes a new one of that name"
            }
            Star if before.kind == LParen => {
                "`count()` counts rows, and a table has all of its columns without a `*`"
            }
            _ => return None,
        };
        Some(advice.to_string())
    }

    /// Advice for a token that follows a pattern in place of `=>`.
    fn arm_advice(&self) -> Option<&'static str> {
        use TokenKind::*;
        let range = "a range is written `1 to 5`, which takes both ends in";
        Some(match self.peek().kind {
            // `1 or 2 => ...`
            Or | Comma => "the values of one arm stand between `|`, as in `1 | 2`",
            // `< 0|> 5 => ...`
            Pipe => "a space stands between `|` and `>`, as in `< 0 | > 5`",
            // `1..5 => ...`, `1-5 => ...`, `1:5 => ...`
            Dot | Minus => range,
            Colon if self.peek_nth(2) == FatArrow => range,
            Colon | Arrow | Eq => "`=>` stands between a pattern and its value",
            // `> 1 and < 5 => ...`
            And => "a condition stands after `if`, as in `n if n > 1 and n < 5`",
            Ident => match &*self.text(self.peek().span).to_lowercase() {
                "when" | "where" => "a condition stands after `if`, as in `n if n > 5`",
                "and" => "a range is written `1 to 5`",
                _ => return None,
            },
            _ => return None,
        })
    }

    /// Advice for a token that no pattern begins with.
    fn pattern_advice(&self) -> Option<&'static str> {
        use TokenKind::*;
        Some(match self.peek().kind {
            Else => "`_` takes what the arms above it leave",
            EqEq => "a value to compare with stands alone, as in `5 => ...`",
            Not | NotEq => "the value has an arm of its own, and `_` below it takes the others",
            In => "the values of one arm stand between `|`, as in `1 | 2`",
            LParen => "several values are matched as a record, as in `{ a: 1, b: 2 }`",
            LBracket => "a list cannot be taken apart",
            FStrStart => {
                "a pattern has no values in it; compare after `if`, as in `s if s == f\"{x}\"`"
            }
            _ => return None,
        })
    }

    /// Whether the current token is a word of the language that can only have been meant as a
    /// name, where a name can be.
    fn at_keyword_as_name(&self) -> bool {
        let tok = self.peek();
        let keyword =
            tok.kind != TokenKind::Ident && TokenKind::of_word(self.text(tok.span)) == tok.kind;
        // At the start of a line, `let x` is a statement that something unfinished ran into.
        let second = self.peek_second().kind;
        let declares = tok.newline_before && matches!(second, TokenKind::Ident | TokenKind::Str);
        keyword && !declares && !self.speculating
    }

    /// Reports a word of the language that stands where a name is wanted, and takes it for
    /// the name, so that one slip has one message.
    fn keyword_as_name(&mut self) -> Ident {
        let tok = self.bump();
        let word = self.text(tok.span);
        let message = format!(
            "`{word}` is a word of the language; a column, a field or a variable of that name is \
             written in backticks: `{word}`"
        );
        self.error(tok.span, message);
        Ident {
            name: self.interner.intern(word),
            span: tok.span,
        }
    }

    fn expect(&mut self, kind: TokenKind, what: &str) -> PResult<Token> {
        if self.at(kind) {
            Ok(self.bump())
        } else {
            Err(self.expected(what))
        }
    }

    fn ident(&mut self, what: &str) -> PResult<Ident> {
        if self.at_keyword_as_name() {
            return Ok(self.keyword_as_name());
        }
        let tok = self.expect(TokenKind::Ident, what)?;
        Ok(Ident {
            name: self.name(tok.span),
            span: tok.span,
        })
    }

    /// Consumes the token that closes a list. The `>` that closes type arguments may be the
    /// first half of a `>=`, as in `let x: list<int>= []`; the `=` is then left as a token.
    fn eat_close(&mut self, close: TokenKind) -> bool {
        if close == TokenKind::Gt && self.at(TokenKind::GtEq) && !self.speculating {
            let token = &mut self.tokens[self.pos];
            token.kind = TokenKind::Eq;
            token.span.start += 1;
            token.newline_before = false;
            return true;
        }
        self.eat(close)
    }

    /// Parses `item, item, ...` with an optional trailing comma, through the closing token.
    /// The opening token must already be consumed.
    fn comma_list<T>(
        &mut self,
        close: TokenKind,
        close_text: &str,
        mut item: impl FnMut(&mut Self) -> PResult<T>,
    ) -> PResult<Vec<T>> {
        let mut items = Vec::new();
        while !self.eat_close(close) {
            items.push(item(self)?);
            if !self.eat(TokenKind::Comma) {
                if !self.eat_close(close) {
                    return Err(self.expected(&format!("`,` or {close_text}")));
                }
                break;
            }
        }
        Ok(items)
    }

    /// Counts one more link of a chain, which must not become too long.
    fn link(&mut self, links: u32, what: &str) -> PResult<u32> {
        if links < MAX_LINKS {
            return Ok(links + 1);
        }
        let message = format!(
            "this expression has more than {MAX_LINKS} {what}; values that belong together can \
             stand in a list, or in a table to `join`"
        );
        Err(self.error(self.peek().span, message))
    }

    /// Runs one level of a recursive rule, rejecting input that nests too deeply.
    fn nested<T>(&mut self, rule: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        if self.nesting == MAX_NESTING {
            let span = self.peek().span;
            let message = format!("nesting is deeper than {MAX_NESTING} levels");
            return Err(self.error(span, message));
        }
        self.nesting += 1;
        let result = rule(self);
        self.nesting -= 1;
        result
    }

    fn program(&mut self) {
        loop {
            let mut stmts = self.stmts();
            self.ast.stmts.append(&mut stmts);
            if self.at(TokenKind::Eof) {
                return;
            }
            let brace = self.bump();
            self.error(brace.span, "unmatched `}`");
        }
    }

    /// Parses statements up to a `}` or the end of the file. A statement with a syntax error is
    /// reported and dropped, and parsing resumes at the next statement.
    fn stmts(&mut self) -> Vec<Stmt> {
        let mut stmts = Vec::new();
        while !matches!(self.peek().kind, TokenKind::Eof | TokenKind::RBrace) {
            let start = self.pos;
            match self.stmt() {
                Ok(stmt) => stmts.push(stmt),
                Err(ParseError) => {
                    self.synchronize();
                    if self.pos == start {
                        self.bump();
                    }
                }
            }
        }
        stmts
    }

    /// Skips to where the next statement most likely starts.
    fn synchronize(&mut self) {
        use TokenKind::*;
        // Brackets that the failed statement left open.
        let mut depth = std::mem::take(&mut self.depth);
        loop {
            let tok = self.peek();
            match tok.kind {
                Eof => return,
                // A declaration at the start of a line begins a statement even when a bracket is
                // unclosed; otherwise one missing `)` would swallow the rest of the file.
                Let | Type | Fn | Import if tok.newline_before => return,
                RBrace if depth == 0 => return,
                kind if depth == 0 && tok.newline_before && starts_expr(kind) => return,
                LParen | LBracket | LBrace | FStrStart => depth += 1,
                RParen | RBracket | RBrace | FStrEnd => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.bump();
        }
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        let first = self.peek();
        let kind = match first.kind {
            TokenKind::Let => self.let_stmt()?,
            TokenKind::Type => self.type_stmt()?,
            // `fn (` starts a lambda, which is an expression.
            TokenKind::Fn if self.peek_second().kind != TokenKind::LParen => self.fn_stmt()?,
            TokenKind::Import => self.import_stmt()?,
            _ => StmtKind::Expr(self.expr()?),
        };
        let span = Span::new(first.span.start, self.prev_end());
        let next = self.peek();
        if !next.newline_before && !matches!(next.kind, TokenKind::Eof | TokenKind::RBrace) {
            if let StmtKind::Expr(expr) = kind
                && let Some(error) = self.foreign_statement(first, expr)
            {
                return Err(error);
            }
            return Err(self.expected("end of line"));
        }
        Ok(Stmt {
            kind,
            span,
            first: first.kind,
        })
    }

    /// Reports a statement that is not finished where the parser stopped, if it begins as one
    /// of another language does. `first` is its first token, and `expr` what was read of it.
    fn foreign_statement(&mut self, first: Token, expr: ExprId) -> Option<ParseError> {
        use TokenKind::*;
        let word = self.text(first.span);
        let next = self.peek();
        let only_a_name =
            matches!(self.ast.expr(expr), Expr::Name(_)) && self.ast.span(expr) == first.span;
        // `select * from t` looks like a product at first.
        let all_columns = word.eq_ignore_ascii_case("select")
            && matches!(
                self.ast.expr(expr),
                Expr::Binary {
                    op: BinaryOp::Mul,
                    ..
                }
            );
        // `def f(x)`, and `while (x) {`, whose start looks like a call.
        if (only_a_name || all_columns || next.kind == LBrace)
            && !matches!(next.kind, Error | Eq)
            && let Some(advice) = foreign::first(word)
        {
            let message = format!("`{word}` does not begin a statement here; {advice}");
            return Some(self.error(first.span, message));
        }
        let assigned = next.kind == Eq || (next.kind == Colon && self.peek_second().kind == Eq);
        if !only_a_name || !assigned {
            return None;
        }
        let begins_block = self.pos >= 2 && self.tokens[self.pos - 2].kind == LBrace;
        let message = match begins_block {
            true => format!(
                "the fields of a record are written with a colon, as in `{{ {word}: 1 }}`, and a \
                 variable gets its value as in `let {word} = 1`"
            ),
            false => format!(
                "a variable gets its value as in `let {word} = 1`; it does not change, and \
                 another `let` makes a new one of that name"
            ),
        };
        Some(self.error(next.span, message))
    }

    fn import_stmt(&mut self) -> PResult<StmtKind> {
        self.bump();
        let path = self.expect(TokenKind::Str, PATH)?;
        // `as` is a word of the language only here.
        let next = self.peek();
        let named = next.kind == TokenKind::Ident && !next.newline_before;
        let alias = match named && self.text(next.span) == "as" {
            true => {
                self.bump();
                Some(self.ident("a name for the file")?)
            }
            false => None,
        };
        Ok(StmtKind::Import {
            path: self.str_value(path.span)?,
            path_span: path.span,
            alias,
        })
    }

    fn let_stmt(&mut self) -> PResult<StmtKind> {
        self.bump();
        let name = self.ident("a variable name")?;
        let ty = if self.eat(TokenKind::Colon) {
            Some(self.type_expr()?)
        } else {
            None
        };
        self.expect(TokenKind::Eq, "`=`")?;
        let value = self.expr()?;
        Ok(StmtKind::Let { name, ty, value })
    }

    fn type_stmt(&mut self) -> PResult<StmtKind> {
        self.bump();
        let name = self.ident("a type name")?;
        self.expect(TokenKind::Eq, "`=`")?;
        let ty = self.type_expr()?;
        Ok(StmtKind::Type { name, ty })
    }

    fn fn_stmt(&mut self) -> PResult<StmtKind> {
        self.bump();
        let name = self.ident("a function name")?;
        let mut type_params = Vec::new();
        if self.eat(TokenKind::Lt) {
            if self.at(TokenKind::Gt) {
                return Err(self.expected(TYPE_PARAM));
            }
            let one = |parser: &mut Self| parser.ident(TYPE_PARAM);
            type_params = self.comma_list(TokenKind::Gt, "`>`", one)?;
        }
        self.expect(TokenKind::LParen, PARAMS)?;
        let params = self.comma_list(TokenKind::RParen, "`)`", Self::param)?;
        let ret = if self.eat(TokenKind::Arrow) {
            Some(self.type_expr()?)
        } else {
            None
        };
        let body = self.block()?;
        Ok(StmtKind::Fn {
            name,
            type_params,
            params,
            ret,
            body,
        })
    }

    fn param(&mut self) -> PResult<Param> {
        let name = self.ident("a parameter name")?;
        self.expect(TokenKind::Colon, "`:`")?;
        let ty = self.type_expr()?;
        let default = match self.eat(TokenKind::Eq) {
            true => Some(self.expr()?),
            false => None,
        };
        Ok(Param { name, ty, default })
    }

    fn type_expr(&mut self) -> PResult<TypeExpr> {
        self.nested(Self::type_expr_level)
    }

    fn type_expr_level(&mut self) -> PResult<TypeExpr> {
        let start = self.peek().span.start;
        let kind = match self.peek().kind {
            TokenKind::Ident => {
                let mut name = self.ident("a type")?;
                // `shop.Sale` is a type of an imported file.
                let mut module = None;
                if self.eat(TokenKind::Dot) {
                    module = Some(name);
                    name = self.ident("a type")?;
                }
                let args = if self.eat(TokenKind::Lt) {
                    self.comma_list(TokenKind::Gt, "`>`", Self::type_expr)?
                } else {
                    Vec::new()
                };
                TypeKind::Named { module, name, args }
            }
            TokenKind::LBrace => {
                self.bump();
                TypeKind::Record(self.comma_list(TokenKind::RBrace, "`}`", Self::field_type)?)
            }
            TokenKind::Fn => {
                self.bump();
                self.expect(TokenKind::LParen, "`(`")?;
                let params = self.comma_list(TokenKind::RParen, "`)`", Self::type_expr)?;
                let ret = match self.eat(TokenKind::Arrow) {
                    true => Some(Box::new(self.type_expr()?)),
                    false => None,
                };
                // `fn() -> int?` returns a nullable int; the function itself is not nullable.
                let span = Span::new(start, self.prev_end());
                let kind = TypeKind::Fn { params, ret };
                return Ok(TypeExpr { kind, span });
            }
            _ => return Err(self.expected("a type")),
        };
        let ty = TypeExpr {
            kind,
            span: Span::new(start, self.prev_end()),
        };
        if !self.eat(TokenKind::Question) {
            return Ok(ty);
        }
        Ok(TypeExpr {
            kind: TypeKind::Nullable(Box::new(ty)),
            span: Span::new(start, self.prev_end()),
        })
    }

    fn field_type(&mut self) -> PResult<FieldType> {
        let name = self.ident("a field name")?;
        self.expect(TokenKind::Colon, "`:`")?;
        let ty = self.type_expr()?;
        Ok(FieldType { name, ty })
    }

    fn expr(&mut self) -> PResult<ExprId> {
        self.expr_bp(0)
    }

    /// Pratt parser: parses an expression whose infix operators all bind at least as tightly as
    /// `min_power`.
    fn expr_bp(&mut self, min_power: u8) -> PResult<ExprId> {
        self.nested(|parser| parser.expr_level(min_power))
    }

    fn expr_level(&mut self, min_power: u8) -> PResult<ExprId> {
        // Spans run from the first token to the last one consumed, so that they take in the
        // parentheses around an operand: all of `a * (b + c)`, not `a * (b + c`.
        let start = self.peek().span.start;
        let mut lhs = self.prefix()?;
        // Whether `lhs` is a comparison written without parentheses.
        let mut lhs_is_comparison = false;
        let mut links = 0;
        loop {
            let tok = self.peek();
            links = self.link(links, "parts in a row")?;
            // Tokens that can also begin a statement (`(` and `-`) only continue this expression
            // from the same line, unless an open bracket shows the expression is unfinished.
            let same_line = !tok.newline_before || self.depth > 0;
            if !same_line && self.at_comparing_arm() {
                break;
            }
            match tok.kind {
                TokenKind::LParen if same_line => {
                    lhs = self.call(start, lhs, Vec::new())?;
                    continue;
                }
                TokenKind::LBracket if same_line => {
                    self.bump();
                    self.depth += 1;
                    let index = self.expr()?;
                    self.expect(TokenKind::RBracket, "`]`")?;
                    self.depth -= 1;
                    let span = Span::new(start, self.prev_end());
                    lhs = self.ast.alloc(Expr::Index { base: lhs, index }, span);
                    continue;
                }
                TokenKind::Dot => {
                    self.bump();
                    let name = self.ident("a field name")?;
                    let span = Span::new(start, name.span.end);
                    lhs = self.ast.alloc(Expr::Field { base: lhs, name }, span);
                    continue;
                }
                TokenKind::Lt if same_line && self.is_path(lhs) => {
                    if let Some(type_args) = self.type_args() {
                        lhs = self.call(start, lhs, type_args)?;
                        continue;
                    }
                }
                _ => {}
            }

            // `not in` is one operator. A `not` on a new line begins a statement instead.
            let not_in =
                tok.kind == TokenKind::Not && same_line && self.peek_second().kind == TokenKind::In;
            let operator = match not_in {
                true => Some((Infix::Binary(BinaryOp::NotIn), 9, 10)),
                false => infix(tok.kind),
            };
            let Some((op, left, right)) = operator else {
                break;
            };
            if left < min_power || (tok.kind == TokenKind::Minus && !same_line) {
                break;
            }
            self.bump();
            if not_in {
                self.bump();
            }
            let rhs = self.expr_bp(right)?;
            let span = Span::new(start, self.prev_end());
            let expr = match op {
                Infix::Pipe => {
                    self.check_pipe_stage(rhs)?;
                    lhs_is_comparison = false;
                    Expr::Pipe { lhs, rhs }
                }
                Infix::Binary(op) => {
                    if op.is_comparison() && lhs_is_comparison {
                        let message =
                            "comparison operators cannot be chained; use `and` to combine them";
                        return Err(self.error(tok.span, message));
                    }
                    lhs_is_comparison = op.is_comparison();
                    Expr::Binary { op, lhs, rhs }
                }
            };
            lhs = self.ast.alloc(expr, span);
        }
        Ok(lhs)
    }

    fn check_pipe_stage(&mut self, stage: ExprId) -> PResult<()> {
        // `|>` binds loosest, so in `t |> count() > 1` the stage is `count() > 1`.
        let hint = match self.ast.expr(stage) {
            Expr::Call { .. } => return Ok(()),
            Expr::Binary { .. } => {
                "; put the pipeline in parentheses to use its result in a larger expression"
            }
            _ => "",
        };
        let message = format!("the right side of `|>` must be a function call{hint}");
        Err(self.error(self.ast.span(stage), message))
    }

    fn is_path(&self, expr: ExprId) -> bool {
        matches!(self.ast.expr(expr), Expr::Name(_) | Expr::Field { .. })
    }

    /// Tries to read `<T, ...>` as the type arguments of a call, consuming nothing if it is not.
    /// `f < a > (b)` could also be two comparisons; as in C# and Swift it is a call, because the
    /// `>` is followed by `(`.
    fn type_args(&mut self) -> Option<Vec<TypeExpr>> {
        let (pos, diags) = (self.pos, self.diags.len());
        self.bump();
        self.speculating = true;
        let args = self.comma_list(TokenKind::Gt, "`>`", Self::type_expr);
        self.speculating = false;
        if let Ok(args) = args
            && !args.is_empty()
            && self.at(TokenKind::LParen)
        {
            return Some(args);
        }
        self.pos = pos;
        self.diags.truncate(diags);
        None
    }

    /// Parses the argument list of a call whose callee began at `start`.
    fn call(&mut self, start: u32, callee: ExprId, type_args: Vec<TypeExpr>) -> PResult<ExprId> {
        self.bump();
        self.depth += 1;
        let args = self.comma_list(TokenKind::RParen, "`)`", Self::arg)?;
        self.depth -= 1;
        let span = Span::new(start, self.prev_end());
        let call = Expr::Call {
            callee,
            type_args,
            args,
        };
        Ok(self.ast.alloc(call, span))
    }

    fn arg(&mut self) -> PResult<Arg> {
        let named = self.at(TokenKind::Ident) || self.at_keyword_as_name();
        let name = if named && self.peek_second().kind == TokenKind::Eq {
            let name = self.ident("an argument name")?;
            self.bump();
            Some(name)
        } else {
            None
        };
        let value = self.expr()?;
        Ok(Arg { name, value })
    }

    fn prefix(&mut self) -> PResult<ExprId> {
        let tok = self.peek();
        let expr = match tok.kind {
            TokenKind::Int => Expr::Int(self.int_value(tok.span)?),
            TokenKind::Float => Expr::Float(self.float_value(tok.span)?),
            TokenKind::Str => Expr::Str(self.str_value(tok.span)?),
            TokenKind::FStrStart => return self.interpolated(),
            TokenKind::Decimal => Expr::Decimal(self.decimal_value(tok.span)?),
            TokenKind::Date if self.text(tok.span).contains('T') => {
                Expr::DateTime(self.datetime_value(tok.span)?)
            }
            TokenKind::Date => Expr::Date(self.date_value(tok.span)?),
            TokenKind::True => Expr::Bool(true),
            TokenKind::False => Expr::Bool(false),
            TokenKind::Null => Expr::Null,
            TokenKind::Ident => Expr::Name(self.name(tok.span)),
            TokenKind::Minus => return self.unary(UnaryOp::Neg, NEG_POWER),
            TokenKind::Not => return self.unary(UnaryOp::Not, NOT_POWER),
            TokenKind::LParen => {
                self.bump();
                self.depth += 1;
                let inner = self.expr()?;
                self.expect(TokenKind::RParen, "`)`")?;
                self.depth -= 1;
                return Ok(inner);
            }
            TokenKind::LBracket => {
                self.bump();
                self.depth += 1;
                let items = self.comma_list(TokenKind::RBracket, "`]`", Self::expr)?;
                self.depth -= 1;
                let span = Span::new(tok.span.start, self.prev_end());
                return Ok(self.ast.alloc(Expr::List(items), span));
            }
            TokenKind::LBrace => return self.brace(),
            TokenKind::If => return self.if_expr(),
            TokenKind::Match => return self.match_expr(),
            TokenKind::Fn => return self.lambda(),
            // A column may be called so.
            TokenKind::Type | TokenKind::Import | TokenKind::Let | TokenKind::In
                if self.at_keyword_as_name() =>
            {
                let name = self.keyword_as_name();
                return Ok(self.ast.alloc(Expr::Name(name.name), name.span));
            }
            _ => return Err(self.expected("an expression")),
        };
        self.bump();
        Ok(self.ast.alloc(expr, tok.span))
    }

    fn unary(&mut self, op: UnaryOp, power: u8) -> PResult<ExprId> {
        let start = self.bump().span.start;
        let operand = self.expr_bp(power)?;
        let span = Span::new(start, self.prev_end());
        Ok(self.ast.alloc(Expr::Unary { op, operand }, span))
    }

    /// Parses `{ ...base, name: value }`: a record made from another.
    fn update(&mut self) -> PResult<ExprId> {
        let open = self.peek().span;
        self.bump();
        self.bump();
        self.depth += 1;
        let base = self.expr()?;
        let fields = match self.eat(TokenKind::Comma) {
            true => self.comma_list(TokenKind::RBrace, "`}`", |parser| {
                let name = parser.ident("a field name")?;
                parser.expect(TokenKind::Colon, "`:`")?;
                Ok((name, parser.expr()?))
            })?,
            false => {
                self.expect(TokenKind::RBrace, "`,` or `}`")?;
                Vec::new()
            }
        };
        self.depth -= 1;
        let span = Span::new(open.start, self.prev_end());
        Ok(self.ast.alloc(Expr::Update { base, fields }, span))
    }

    /// Parses what a `{` starts: a record `{ name: value }`, a map `{ "key": value }`, or a
    /// block. No statement begins with a name or a literal followed by `:`.
    fn brace(&mut self) -> PResult<ExprId> {
        let first = self.peek_second().kind;
        if first == TokenKind::Ellipsis {
            return self.update();
        }
        let then = self.peek_nth(2);
        if then != TokenKind::Colon {
            return self.block();
        }
        let open = self.peek().span;
        let literal = |kind| {
            use TokenKind::*;
            matches!(kind, Str | Int | Float | Decimal | Date | True | False)
        };
        self.pos += 1;
        let named = first == TokenKind::Ident || (!literal(first) && self.at_keyword_as_name());
        self.pos -= 1;
        let expr = if named {
            self.bump();
            self.depth += 1;
            let fields = self.comma_list(TokenKind::RBrace, "`}`", |parser| {
                let name = parser.ident("a field name")?;
                parser.expect(TokenKind::Colon, "`:`")?;
                Ok((name, parser.expr()?))
            })?;
            Expr::Record(fields)
        } else if literal(first) {
            self.bump();
            self.depth += 1;
            let entries = self.comma_list(TokenKind::RBrace, "`}`", |parser| {
                let key = parser.expr()?;
                parser.expect(TokenKind::Colon, "`:`")?;
                Ok((key, parser.expr()?))
            })?;
            Expr::Map(entries)
        } else {
            return self.block();
        };
        self.depth -= 1;
        Ok(self.ast.alloc(expr, Span::new(open.start, self.prev_end())))
    }

    fn lambda(&mut self) -> PResult<ExprId> {
        let start = self.bump().span.start;
        self.expect(TokenKind::LParen, "`(`")?;
        let params = self.comma_list(TokenKind::RParen, "`)`", |parser| {
            let name = parser.ident("a parameter name")?;
            let ty = match parser.eat(TokenKind::Colon) {
                true => Some(parser.type_expr()?),
                false => None,
            };
            Ok(LambdaParam { name, ty })
        })?;
        let ret = match self.eat(TokenKind::Arrow) {
            true => Some(self.type_expr()?),
            false => None,
        };
        let body = self.block()?;
        let span = Span::new(start, self.prev_end());
        Ok(self.ast.alloc(Expr::Lambda { params, ret, body }, span))
    }

    fn match_expr(&mut self) -> PResult<ExprId> {
        let start = self.bump().span.start;
        let scrutinee = self.expr()?;
        self.expect(TokenKind::LBrace, "`{`")?;
        // Like the statements of a block, arms end at a line break.
        let outer_depth = std::mem::take(&mut self.depth);
        let Ok(arms) = self.match_arms() else {
            // Error recovery skips to the end of what is open, the brace of the match with it.
            self.depth += 1;
            return Err(ParseError);
        };
        self.depth = outer_depth;
        self.bump();
        let span = Span::new(start, self.prev_end());
        Ok(self.ast.alloc(Expr::Match { scrutinee, arms }, span))
    }

    /// Parses the arms of a `match` up to its closing brace.
    fn match_arms(&mut self) -> PResult<Vec<MatchArm>> {
        let mut arms = Vec::new();
        let mut links = 0;
        while !self.at(TokenKind::RBrace) {
            let patterns = self.patterns(&mut links)?;
            let guard = match self.eat(TokenKind::If) {
                true => Some(self.expr()?),
                false => None,
            };
            self.expect(TokenKind::FatArrow, ARROW)?;
            let body = self.expr()?;
            arms.push(MatchArm {
                patterns,
                guard,
                body,
            });
            let next = self.peek();
            if !self.eat(TokenKind::Comma) && next.kind != TokenKind::RBrace && !next.newline_before
            {
                return Err(self.expected("`,` or a new line"));
            }
        }
        Ok(arms)
    }

    /// Parses `pattern | pattern`. `links` counts the patterns of the whole `match`.
    fn patterns(&mut self, links: &mut u32) -> PResult<Vec<Pattern>> {
        let mut patterns = Vec::new();
        loop {
            *links = self.link(*links, "patterns")?;
            patterns.push(self.nested(|parser| parser.pattern(links))?);
            if !self.eat(TokenKind::Bar) {
                return Ok(patterns);
            }
        }
    }

    /// Whether an arm such as `> 5 => ...` starts here, and not the right side of a comparison
    /// that began on the line before.
    fn at_comparing_arm(&self) -> bool {
        use TokenKind::*;
        let negative = self.peek_nth(1) == Minus;
        matches!(self.peek().kind, Lt | LtEq | Gt | GtEq)
            && matches!(
                self.peek_nth(2 + usize::from(negative)),
                FatArrow | Bar | If
            )
    }

    fn pattern(&mut self, links: &mut u32) -> PResult<Pattern> {
        let tok = self.peek();
        let compare = match tok.kind {
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::LtEq => Some(BinaryOp::Le),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::GtEq => Some(BinaryOp::Ge),
            _ => None,
        };
        let kind = if let Some(op) = compare {
            self.bump();
            PatternKind::Compare(op, self.literal(COMPARED)?)
        } else if tok.kind == TokenKind::LBrace {
            self.record_pattern(links)?
        } else if tok.kind == TokenKind::Ident {
            self.bump();
            match self.text(tok.span) {
                "_" => PatternKind::Wildcard,
                _ => PatternKind::Name(self.name(tok.span)),
            }
        } else {
            let low = self.literal(PATTERN)?;
            // `to` is a word of the language only here.
            if self.at(TokenKind::Ident) && self.text(self.peek().span) == "to" {
                self.bump();
                PatternKind::Range(low, self.literal(RANGE_END)?)
            } else {
                PatternKind::Value(low)
            }
        };
        let span = Span::new(tok.span.start, self.prev_end());
        Ok(Pattern { kind, span })
    }

    /// Parses a value that is written out: a number, which can be negative, a string, a date,
    /// `true`, `false` or `null`.
    fn literal(&mut self, what: &str) -> PResult<ExprId> {
        use TokenKind::*;
        let start = self.peek().span.start;
        let negative = self.eat(Minus);
        match self.peek().kind {
            Int | Float | Decimal => {}
            _ if negative => return Err(self.expected("a number")),
            Str | Date | True | False | Null => {}
            _ => return Err(self.expected(what)),
        }
        let value = self.prefix()?;
        if !negative {
            return Ok(value);
        }
        let negated = Expr::Unary {
            op: UnaryOp::Neg,
            operand: value,
        };
        let span = Span::new(start, self.prev_end());
        Ok(self.ast.alloc(negated, span))
    }

    /// Parses `{ name: pattern, name }`.
    fn record_pattern(&mut self, links: &mut u32) -> PResult<PatternKind> {
        self.bump();
        self.depth += 1;
        let fields = self.comma_list(TokenKind::RBrace, "`}`", |parser| {
            let name = parser.ident("a field name")?;
            let patterns = match parser.eat(TokenKind::Colon) {
                true => parser.patterns(links)?,
                false => Vec::new(),
            };
            Ok(FieldPattern { name, patterns })
        })?;
        self.depth -= 1;
        Ok(PatternKind::Record(fields))
    }

    fn block(&mut self) -> PResult<ExprId> {
        let open = self.expect(TokenKind::LBrace, "`{`")?;
        // Line breaks separate statements inside the block even if it sits inside parentheses.
        let outer_depth = std::mem::take(&mut self.depth);
        let stmts = self.stmts();
        self.depth = outer_depth;
        let close = self.expect(TokenKind::RBrace, "`}`")?;
        Ok(self.ast.alloc(Expr::Block(stmts), open.span.to(close.span)))
    }

    fn if_expr(&mut self) -> PResult<ExprId> {
        let mut arms = Vec::new();
        let mut links = 0;
        // What is left when none of the conditions holds.
        let mut otherwise = None;
        loop {
            links = self.link(links, "conditions")?;
            let start = self.bump().span.start;
            let cond = self.expr()?;
            arms.push((start, cond, self.block()?));
            if !self.eat(TokenKind::Else) {
                break;
            }
            if !self.at(TokenKind::If) {
                otherwise = Some(self.block()?);
                break;
            }
        }
        let end = self.prev_end();
        for (start, cond, then_branch) in arms.into_iter().rev() {
            let expr = Expr::If {
                cond,
                then_branch,
                else_branch: otherwise,
            };
            otherwise = Some(self.ast.alloc(expr, Span::new(start, end)));
        }
        Ok(otherwise.expect("an `if` has a condition"))
    }

    fn int_value(&mut self, span: Span) -> PResult<i64> {
        // The lexer guarantees digits and underscores, so overflow is the only way to fail.
        match self.text(span).replace('_', "").parse() {
            Ok(value) => Ok(value),
            Err(_) => Err(self.error(span, "integer literal is too large")),
        }
    }

    fn float_value(&mut self, span: Span) -> PResult<f64> {
        match self.text(span).replace('_', "").parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(value),
            _ => Err(self.error(span, "float literal is out of range")),
        }
    }

    /// The text of a string in which no value stands.
    fn str_value(&mut self, span: Span) -> PResult<Arc<str>> {
        let form = Form::of(self.text(span));
        let (start, end) = (span.start as usize + form.opening(), span.end as usize);
        let body = start..end - form.quotes();
        if form.block {
            let mut texts = self.block_texts(&[body], form)?;
            return Ok(texts.remove(0));
        }
        self.string_text(body, form)
    }

    /// Parses a string with values in it, from the part before the first one on.
    fn interpolated(&mut self) -> PResult<ExprId> {
        let (outer, reported) = (self.depth, self.diags.len());
        let first = self.peek().span;
        let form = Form::of(self.text(first));
        let mut values = Vec::new();
        let bodies = self.values_in_string(form, &mut values).inspect_err(|_| {
            // Where the lexer gave up, which it has reported, the string is over, and what was
            // open in it.
            if let Some(end) = self.given_up() {
                self.diags.truncate(reported);
                self.pos = end;
                self.depth = outer;
            }
        })?;
        let texts = match form.block {
            true => self.block_texts(&bodies, form)?,
            false => {
                let texts = bodies.into_iter().map(|body| self.string_text(body, form));
                texts.collect::<PResult<_>>()?
            }
        };
        let span = Span::new(first.start, self.prev_end());
        Ok(self.ast.alloc(Expr::Interpolated { texts, values }, span))
    }

    /// Parses the values of a string up to its end. Returns where the texts before, between and
    /// after them are, without the quotes and the braces.
    fn values_in_string(
        &mut self,
        form: Form,
        values: &mut Vec<ExprId>,
    ) -> PResult<Vec<Range<usize>>> {
        let first = self.bump().span;
        let mut bodies = Vec::new();
        bodies.push(first.start as usize + form.opening()..first.end as usize - 1);
        self.depth += 1;
        loop {
            let tok = self.peek();
            if matches!(tok.kind, TokenKind::FStrMiddle | TokenKind::FStrEnd) {
                let brace = Span::new(self.prev_end() - 1, tok.span.start + 1);
                let message = "a value has to stand between these braces; a brace of the text is \
                               written twice, as in `{{`";
                return Err(self.error(brace, message));
            }
            values.push(self.expr()?);
            let part = self.peek();
            let end = match part.kind {
                TokenKind::FStrMiddle => 1,
                TokenKind::FStrEnd => form.quotes(),
                _ => return Err(self.expected("`}`")),
            };
            self.bump();
            bodies.push(part.span.start as usize + 1..part.span.end as usize - end);
            if part.kind == TokenKind::FStrEnd {
                self.depth -= 1;
                return Ok(bodies);
            }
        }
    }

    /// Where the lexer gave up on the string that the parser is in a value of, if it did.
    fn given_up(&self) -> Option<usize> {
        let mut inner = 0;
        for (at, token) in self.tokens.iter().enumerate().skip(self.pos) {
            match token.kind {
                TokenKind::Error => return Some(at),
                TokenKind::FStrStart => inner += 1,
                TokenKind::FStrEnd if inner == 0 => return None,
                TokenKind::FStrEnd => inner -= 1,
                _ => {}
            }
        }
        None
    }

    /// The text that a part of a string stands for, as it is written in one line.
    fn string_text(&mut self, body: Range<usize>, form: Form) -> PResult<Arc<str>> {
        let start = body.start;
        let body = &self.src[body];
        match form.raw {
            true => Ok(body.into()),
            false => self.unescape(body, start, form.holds).map(Arc::from),
        }
    }

    /// The texts of a string in `"""`, which stands in `bodies` with values between them. It
    /// begins in the line after the quotes. Those that close it stand in a line of their own,
    /// and the space before them, which is there for the sake of the program, is taken off
    /// every line.
    fn block_texts(&mut self, bodies: &[Range<usize>], form: Form) -> PResult<Vec<Arc<str>>> {
        let first = &self.src[bodies[0].clone()];
        let opening = first
            .find('\n')
            .filter(|end| first[..*end].trim().is_empty());
        let Some(opening) = opening else {
            let start = bodies[0].start;
            let line = first.find('\n').unwrap_or(first.len());
            let message = "the text of a string in `\"\"\"` begins in the line after them";
            return Err(self.error(Span::new(start as u32, (start + line) as u32), message));
        };
        let last = bodies.last().expect("a string has a text").clone();
        let closing = self.src[last.clone()]
            .rfind('\n')
            .map(|end| last.start + end + 1);
        let indent = closing.map(|start| &self.src[start..last.end]);
        let Some(indent) = indent.filter(|indent| indent.trim().is_empty()) else {
            let message = "the `\"\"\"` that close a string stand in a line of their own, and \
                           the space before them is taken off every line";
            return Err(self.error(Span::new(last.end as u32, last.end as u32 + 3), message));
        };
        let mut texts = Vec::with_capacity(bodies.len());
        for (index, body) in bodies.iter().enumerate() {
            let mut body = body.clone();
            if index == 0 {
                body.start += opening + 1;
            }
            let last = index + 1 == bodies.len();
            if let Some(closing) = closing.filter(|_| last) {
                // The line break before the closing quotes is not part of the text.
                let text = &self.src[..closing - 1];
                let text = text.strip_suffix('\r').unwrap_or(text);
                body.end = text.len().max(body.start);
            }
            texts.push(self.block_text(body, [index == 0, last], indent, form)?);
        }
        Ok(texts)
    }

    /// One text of a string in `"""`. `ends` says whether it is the first one, which begins at
    /// the start of a line, and whether it is the last, which no value follows.
    fn block_text(
        &mut self,
        body: Range<usize>,
        ends: [bool; 2],
        indent: &str,
        form: Form,
    ) -> PResult<Arc<str>> {
        let [first, last] = ends;
        let mut text = String::with_capacity(body.len());
        let mut start = body.start;
        for (number, line) in self.src[body.clone()].split('\n').enumerate() {
            let next = start + line.len() + 1;
            let ended = next <= body.end;
            let mut line = start..start + line.len();
            if number > 0 {
                text.push('\n');
            }
            // The text is the same however the file ends its lines.
            if ended && self.src[line.clone()].ends_with('\r') {
                line.end -= 1;
            }
            if number > 0 || first {
                let written = &self.src[line.clone()];
                if written.starts_with(indent) {
                    line.start += indent.len();
                } else if written.trim().is_empty() && (ended || last) {
                    line.start = line.end;
                } else {
                    let space = written.len() - written.trim_start().len();
                    let message = match space < indent.len() {
                        true => {
                            "this line begins before the `\"\"\"` that close the string, whose \
                             space is taken off every line"
                        }
                        false => {
                            "this line begins with other space than the `\"\"\"` that close the \
                             string: tabs in the one place, spaces in the other"
                        }
                    };
                    let at = Span::new(line.start as u32, (line.start + space.max(1)) as u32);
                    return Err(self.error(at, message));
                }
            }
            text.push_str(&self.string_text(line, form)?);
            start = next;
        }
        Ok(text.into())
    }

    fn decimal_value(&mut self, span: Span) -> PResult<i128> {
        let text = self.text(span).trim_end_matches('d').replace('_', "");
        match scalar::parse_decimal(&text) {
            Some(value) => Ok(value),
            None => {
                let places = scalar::DECIMAL_SCALE;
                let message = format!(
                    "a decimal holds at most {places} digits after the point and 32 before it"
                );
                Err(self.error(span, message))
            }
        }
    }

    fn datetime_value(&mut self, span: Span) -> PResult<i64> {
        let text = self.text(span);
        match scalar::parse_datetime(&text[1..]) {
            Some(micros) => Ok(micros),
            None => {
                let message = format!(
                    "invalid datetime literal `{text}`; expected a real date and time written \
                     as `@YYYY-MM-DDTHH:MM:SS`"
                );
                Err(self.error(span, message))
            }
        }
    }

    fn date_value(&mut self, span: Span) -> PResult<Date> {
        let text = self.text(span);
        match Date::parse(&text[1..]) {
            Some(date) => Ok(date),
            None => {
                let message = format!(
                    "invalid date literal `{text}`; expected a calendar date written as `@YYYY-MM-DD`"
                );
                Err(self.error(span, message))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dump(source: &str) -> String {
        let mut interner = Interner::new();
        let parsed = parse(source, &mut interner);
        assert!(
            parsed.diagnostics.is_empty(),
            "unexpected diagnostics for {source:?}: {:?}",
            parsed.diagnostics
        );
        parsed.ast.dump(&interner).trim_end().to_string()
    }

    fn errors(source: &str) -> Vec<String> {
        let parsed = parse(source, &mut Interner::new());
        parsed.diagnostics.into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn arithmetic_precedence() {
        assert_eq!(dump("1 + 2 * 3"), "(+ 1 (* 2 3))");
        assert_eq!(dump("(1 + 2) * 3"), "(* (+ 1 2) 3)");
        assert_eq!(dump("a - b - c"), "(- (- a b) c)");
        assert_eq!(dump("a / b % c"), "(% (/ a b) c)");
        assert_eq!(dump("-a * b"), "(* (- a) b)");
        assert_eq!(dump("-f(x).y"), "(- (. (call f x) y))");
    }

    #[test]
    fn logic_and_comparison_precedence() {
        assert_eq!(
            dump("not a == b and c or d"),
            "(or (and (not (== a b)) c) d)"
        );
        assert_eq!(dump("a + 1 >= b * 2"), "(>= (+ a 1) (* b 2))");
        assert_eq!(dump("(a < b) == c"), "(== (< a b) c)");
    }

    #[test]
    fn coalesce_is_right_associative_and_tighter_than_comparison() {
        assert_eq!(dump("a ?? b ?? c + 1 > 2"), "(> (?? a (?? b (+ c 1))) 2)");
    }

    #[test]
    fn pipe_binds_loosest_and_chains_left() {
        assert_eq!(
            dump("a + b |> f() |> g(1)"),
            "(|> (+ a b) (call f) (call g 1))"
        );
        assert_eq!(dump("(t |> count()) > 1"), "(> (|> t (call count)) 1)");
    }

    #[test]
    fn strings_with_values() {
        assert_eq!(dump(r#"f"{a}""#), r#"(text "" a "")"#);
        assert_eq!(
            dump(r#"f"{n + 1} of {{{total}}}\n" + "x""#),
            r#"(+ (text "" (+ n 1) " of {" total "}\n") "x")"#
        );
        assert_eq!(dump(r#"f"{{}} \u{e3f}""#), r#""{} ฿""#);
        assert_eq!(
            dump(r#"f"{m["k"]} {f"{x}"}" |> print()"#),
            r#"(|> (text "" (index m "k") " " (text "" x "") "") (call print))"#
        );
        // A line that begins with a string begins a statement.
        assert_eq!(dump("a\nf\"{b}\""), "a\n(text \"\" b \"\")");
    }

    #[test]
    fn strings_of_several_lines() {
        let text = |source: &str| dump(source);
        assert_eq!(text("\"\"\"\nabc\n\"\"\""), r#""abc""#);
        // The space of the closing quotes is taken off every line, and no more.
        assert_eq!(
            text("\"\"\"\n  a\n    b \n\n \n  \\\"\"\"\n  \"\"\""),
            r#""a\n  b \n\n\n\"\"\"""#
        );
        assert_eq!(text("\"\"\"\n\"\"\""), r#""""#);
        assert_eq!(text("\"\"\"  \n\n  \"\"\""), r#""""#);
        assert_eq!(text("\"\"\"\n\n\n\"\"\""), r#""\n""#);
        // The text does not depend on how the file ends its lines.
        assert_eq!(text("\"\"\"\r\n\ta\r\n\t\tb\r\n\t\"\"\""), r#""a\n\tb""#);
        assert_eq!(text("r\"\"\"\n \\d \"x\"\n \"\"\""), r#""\\d \"x\"""#);
        assert_eq!(
            text("f\"\"\"\n  {a}: {\n b +\nc}\n\n  {{d}}\n    {e}\n  \"\"\""),
            r#"(text "" a ": " (+ b c) "\n\n{d}\n  " e "")"#
        );
    }

    #[test]
    fn mistakes_in_strings_have_one_message() {
        let begins = "the text of a string in `\"\"\"` begins in the line after them";
        assert_eq!(errors("\"\"\"abc\"\"\""), [begins]);
        assert_eq!(errors("f\"\"\"{a}\n\"\"\""), [begins]);
        assert_eq!(errors("\"\"\"\"\"\""), [begins]);
        let closes = "the `\"\"\"` that close a string stand in a line of their own, and the space \
                      before them is taken off every line";
        assert_eq!(errors("\"\"\"\nabc\"\"\""), [closes]);
        assert_eq!(errors("f\"\"\"\n{a}\"\"\""), [closes]);
        let before = "this line begins before the `\"\"\"` that close the string, whose space is \
                      taken off every line";
        assert_eq!(errors("\"\"\"\n  a\n b\n  \"\"\""), [before]);
        assert_eq!(errors("f\"\"\"\n {a}\n  \"\"\""), [before]);
        let other = "this line begins with other space than the `\"\"\"` that close the string: \
                     tabs in the one place, spaces in the other";
        assert_eq!(errors("\"\"\"\n    a\n\t\"\"\""), [other]);
        let empty = "a value has to stand between these braces; a brace of the text is written \
                     twice, as in `{{`";
        assert_eq!(errors("f\"a {} b\""), [empty]);
        assert_eq!(errors("print(f\"{ }\")\nlet x = 1"), [empty]);
        assert_eq!(errors("f\"{a b}\""), ["expected `}`, found `b`"]);
        assert_eq!(errors("f\"{a +}\""), ["expected an expression, found `}`"]);
        let open = "this `{` has no `}`; a value stands in braces, and a brace of the text is \
                    written twice, as in `{{`";
        for source in [
            "f\"{a b {c}\"",
            "f\"{f(a b\"",
            "f\"{f\"{a b\"} {c}\"",
            "f\"{a b\n",
        ] {
            assert_eq!(errors(source), [open], "{source}");
        }
        assert_eq!(
            errors("f\"\\{a\\}\""),
            ["a brace of the text is written `{{`"]
        );
        assert_eq!(
            errors("\"\"\"\na \\\nb\n\"\"\""),
            ["a line cannot end with a `\\`; the text goes on in the next line as it is"]
        );
        for (source, advice) in [
            (
                "F\"{a}\"",
                "a string with values in it is written `f\"{x}\"`, with a small `f`",
            ),
            ("rf\"{a}\"", "a string has one letter before it, `f` or `r`"),
            (
                "\"a\" \"b\"",
                "texts are put together with `+`, or in one, as in `f\"{a} {b}\"`",
            ),
        ] {
            let messages = errors(source);
            assert_eq!(messages.len(), 1, "{messages:?}");
            assert!(messages[0].ends_with(advice), "{messages:?}");
        }
        // The next statement is read again, whatever was open in the string.
        let parsed = parse("f\"{f(a\nlet x = 1\nprint(x)", &mut Interner::new());
        assert_eq!((parsed.diagnostics.len(), parsed.ast.stmts.len()), (1, 2));
        assert!(parse("print(\"\"\"\nabc", &mut Interner::new()).incomplete);
        assert!(parse("print(f\"\"\"\n{a", &mut Interner::new()).incomplete);
        assert!(!parse("print(f\"{a", &mut Interner::new()).incomplete);
    }

    #[test]
    fn calls_and_named_arguments() {
        assert_eq!(
            dump("f(a, b = 1 + 2, c = g(),)"),
            "(call f a (b: (+ 1 2)) (c: (call g)))"
        );
        assert_eq!(dump("f(a == b)"), "(call f (== a b))");
        assert_eq!(dump("a.b.c(1)(2)"), "(call (call (. (. a b) c) 1) 2)");
    }

    #[test]
    fn generic_call_or_comparison() {
        assert_eq!(dump("f<T>(x)"), "(call f <T> x)");
        assert_eq!(
            dump("read<T, table<{a: int?}>>(x).name"),
            "(. (call read <T, table<{a: int?}>> x) name)"
        );
        assert_eq!(dump("a < b"), "(< a b)");
        assert_eq!(dump("a < b and c > (d)"), "(and (< a b) (> c d))");
        assert_eq!(dump("if a < b { c }"), "(if (< a b) (block c))");
    }

    #[test]
    fn line_breaks_end_statements() {
        assert_eq!(dump("a\n(b)"), "a\nb");
        assert_eq!(dump("a\n-b"), "a\n(- b)");
        assert_eq!(dump("f(a\n-b)"), "(call f (- a b))");
        assert_eq!(dump("f(a\n(b))"), "(call f (call a b))");
        assert_eq!(dump("a +\nb"), "(+ a b)");
        assert_eq!(dump("a\n  |> f()\n  |> g()"), "(|> a (call f) (call g))");
        assert_eq!(dump("f({\n  a\n  (b)\n})"), "(call f (block a b))");
    }

    #[test]
    fn statements() {
        assert_eq!(dump("let x: int? = null"), "(let x: int? null)");
        assert_eq!(
            dump("type T = table<{a: int, b: list<string>?}>"),
            "(type T table<{a: int, b: list<string>?}>)"
        );
        assert_eq!(
            dump("fn add(a: int, b: int) -> int { a + b }"),
            "(fn add(a: int, b: int) -> int (block (+ a b)))"
        );
        assert_eq!(dump("fn noop() {}"), "(fn noop() (block))");
        assert_eq!(
            dump("if a { 1 } else if b { 2 }\nelse { 3 }"),
            "(if a (block 1) (if b (block 2) (block 3)))"
        );
    }

    #[test]
    fn literals() {
        assert_eq!(
            dump("[1_000, 2.5, 2e3, true, null, @2024-02-29]"),
            "(list 1000 2.5 2000.0 true null @2024-02-29)"
        );
        assert_eq!(dump(r#""a\tb\"c\\""#), r#""a\tb\"c\\""#);
        assert_eq!(dump("\"ไทย\""), "\"ไทย\"");
    }

    #[test]
    fn reports_syntax_errors() {
        assert_eq!(errors("let x = (1 + 2"), ["this `(` is never closed"]);
        // What is reported is the bracket that has no other.
        let parsed = parse(
            "fn f() {\n  g({ a: 1 })\n\nlet y = [1]\n",
            &mut Interner::new(),
        );
        let expected = Diagnostic::new(Span::new(7, 8), "this `{` is never closed");
        assert_eq!(parsed.diagnostics, [expected]);
        assert!(parsed.incomplete);
        assert_eq!(errors("f(a b)"), ["expected `,` or `)`, found `b`"]);
        assert_eq!(errors("a b"), ["expected end of line, found `b`"]);
        assert_eq!(errors("let = 1"), ["expected a variable name, found `=`"]);
        assert_eq!(
            errors("let x = 1 +"),
            ["expected an expression, found end of file"]
        );
        assert_eq!(errors("fn f(a) {}"), ["expected `:`, found `)`"]);
        assert_eq!(errors("let x: = 1"), ["expected a type, found `=`"]);
        assert_eq!(errors("}"), ["unmatched `}`"]);
        assert_eq!(
            errors("a < b < c"),
            ["comparison operators cannot be chained; use `and` to combine them"]
        );
    }

    #[test]
    fn pipe_stage_must_be_a_call() {
        assert_eq!(
            errors("x |> f"),
            ["the right side of `|>` must be a function call"]
        );
        assert_eq!(
            errors("t |> count() > 1"),
            [
                "the right side of `|>` must be a function call; put the pipeline in parentheses to \
             use its result in a larger expression"
            ]
        );
    }

    #[test]
    fn reports_invalid_literals() {
        assert_eq!(
            errors("99999999999999999999"),
            ["integer literal is too large"]
        );
        assert_eq!(errors("1e999"), ["float literal is out of range"]);
        assert_eq!(errors(r#""\q""#), ["unknown escape sequence `\\q`"]);
        for date in ["@2026-02-30", "@2026-13-01", "@2026-1-1", "@"] {
            let message = format!(
                "invalid date literal `{date}`; expected a calendar date written as `@YYYY-MM-DD`"
            );
            assert_eq!(errors(date), [message]);
        }
    }

    #[test]
    fn unfinished_line_is_reported_where_it_stops() {
        let source = "let t = (1 + 2 // note\nlet u = 3";
        let parsed = parse(source, &mut Interner::new());
        let expected = Diagnostic::new(Span::new(14, 14), "expected `)`, found end of line");
        assert_eq!(parsed.diagnostics, [expected]);
    }

    #[test]
    fn spans_include_the_parentheses_of_operands() {
        let parsed = parse("net * (1 + vat)", &mut Interner::new());
        let StmtKind::Expr(product) = &parsed.ast.stmts[0].kind else {
            panic!("expected an expression statement");
        };
        let Expr::Binary { rhs: sum, .. } = parsed.ast.expr(*product) else {
            panic!("expected a binary expression");
        };
        assert_eq!(parsed.ast.span(*product), Span::new(0, 15));
        assert_eq!(parsed.ast.span(*sum), Span::new(7, 14));
    }

    #[test]
    fn type_arguments_may_end_in_a_comparison_token() {
        assert_eq!(
            dump("let xs: list<int>= [1]"),
            "(let xs: list<int> (list 1))"
        );
        // Trying `a<b>` as type arguments must leave the `>=` whole when it is not one.
        assert_eq!(dump("a < b + 1\nb >= c"), "(< a (+ b 1))\n(>= b c)");
        assert_eq!(
            errors("a < b >= c"),
            ["comparison operators cannot be chained; use `and` to combine them"]
        );
    }

    #[test]
    fn lambdas_and_function_types() {
        assert_eq!(
            dump("let f: fn(int, int) -> int? = fn(a, b: int) -> int? { a + b }"),
            "(let f: fn(int, int) -> int? (lambda (a, b: int) -> int? (block (+ a b))))"
        );
        assert_eq!(
            dump("xs |> map(fn(x) { x * 2 })"),
            "(|> xs (call map (lambda (x) (block (* x 2)))))"
        );
        assert_eq!(dump("fn(x) { x }(1)"), "(call (lambda (x) (block x)) 1)");
        assert_eq!(dump("let g: fn() = h"), "(let g: fn() h)");
    }

    #[test]
    fn functions_with_names_for_types() {
        assert_eq!(
            dump("fn first<T>(xs: list<T>) -> T? { xs[0] }"),
            "(fn first<T>(xs: list<T>) -> T? (block (index xs 0)))"
        );
        assert_eq!(
            dump("fn pairs<A,\n  B,\n>(a: A, b: fn(A) -> B) { a }"),
            "(fn pairs<A, B>(a: A, b: fn(A) -> B) (block a))"
        );
        assert_eq!(
            dump("let a = first<int?>([]) < first<list<int>>(b)"),
            "(let a (< (call first <int?> (list)) (call first <list<int>> b)))"
        );
        for (source, error) in [
            (
                "fn first<T, 1>(x: T) { x }",
                "expected a name for a type, such as `T`, found `1`",
            ),
            (
                "fn first<\"T\">(x: T) { x }",
                "expected a name for a type, such as `T`, found `\"T\"`",
            ),
            (
                "fn first[T](x: T) { x }",
                "expected `(`, found `[`; names for types stand in `<` and `>`, as in `fn first<T>(xs: list<T>)`",
            ),
            (
                "let first = fn<T>(x: T) { x }",
                "expected `(`, found `<`; names for types follow the name of a function, as in `fn first<T>(xs: list<T>)`",
            ),
            (
                "fn first<T: int>(x: T) { x }",
                "expected `,` or `>`, found `:`; it stands for any type that the function can work with, without a condition",
            ),
            (
                "type Pair<T> = { a: T, b: T }",
                "expected `=`, found `<`; only a function has names for types, as in `fn first<T>(xs: list<T>)`",
            ),
        ] {
            assert_eq!(errors(source), [error], "{source}");
        }
    }

    #[test]
    fn match_expressions() {
        assert_eq!(
            dump("match x {\n  1 | 2 => \"low\"\n  -1 => \"neg\",\n  _ => { y }\n}"),
            "(match x (arm 1 2 \"low\") (arm (- 1) \"neg\") (arm _ (block y)))"
        );
        assert_eq!(
            dump("match f(a) { true => 1, false => 2 } + 1"),
            "(+ (match (call f a) (arm true 1) (arm false 2)) 1)"
        );
        assert_eq!(
            errors("match x { 1 => 2 3 => 4 }"),
            ["expected `,` or a new line, found `3`"]
        );
        assert_eq!(
            errors("match x { [y] => 2 }"),
            [
                "expected a pattern, such as `5`, `1 to 5`, `> 5` or `_`, found `[`; a list cannot be taken apart"
            ]
        );
    }

    #[test]
    fn patterns_of_a_match() {
        assert_eq!(
            dump(
                "match x {\n  1 to 5 | > 65 => a\n  -5 to -1 | <= -2.5 => b\n  n if n > 5 and c => n\n}"
            ),
            "(match x\n  (arm (to 1 5) (> 65) a)\n  (arm (to (- 5) (- 1)) (<= (- 2.5)) b)\n  (arm n (if (and (> n 5) c)) n))"
        );
        // Lines can break inside of a record, and before or after a `|`.
        assert_eq!(
            dump(
                "match r {\n  {\n    a: 1 |\n      2,\n    b: { c, `d e`: _ },\n  }\n    | { a: null } => 1\n  {} => 2\n}"
            ),
            "(match r\n  (arm (record (a: 1 2) (b: (record (c:) (d e: _)))) (record (a: null)) 1)\n  (arm (record) 2))"
        );
        // `to` is a name everywhere else, in a pattern too.
        // A comparison that a line begins with goes on with the line before, unless it is an arm.
        assert_eq!(
            dump(
                "match x {\n  1 => a\n    > 5\n  > 5 => b\n  < -5 | > 9 => c\n  <= 0 if d => e\n}"
            ),
            "(match x\n  (arm 1 (> a 5))\n  (arm (> 5) b)\n  (arm (< (- 5)) (> 9) c)\n  (arm (<= 0) (if d) e))"
        );
        assert_eq!(
            errors("match x {\n  1 => a\n  > y => b\n}"),
            [
                "expected a literal to compare with, found `y`; a condition stands after `if`, as in `n if n > y`"
            ]
        );
        assert_eq!(
            dump("match to { to if to > 1 => to, 1 to 5 => to }"),
            "(match to (arm to (if (> to 1)) to) (arm (to 1 5) to))"
        );
    }

    #[test]
    fn patterns_as_other_languages_write_them() {
        let range = "a range is written `1 to 5`, which takes both ends in";
        let condition = "a condition stands after `if`, as in `n if n > 5`";
        for (arm, found, advice) in [
            ("1..5 => a", ".", range),
            ("1-5 => a", "-", range),
            ("1:5 => a", ":", range),
            ("1: a", ":", "`=>` stands between a pattern and its value"),
            (
                "< 0|> 5 => a",
                "|>",
                "a space stands between `|` and `>`, as in `< 0 | > 5`",
            ),
            ("n when n > 5 => a", "when", condition),
            (
                "> 1 and < 5 => a",
                "and",
                "a condition stands after `if`, as in `n if n > 1 and n < 5`",
            ),
            (
                "1, 2 => a",
                ",",
                "the values of one arm stand between `|`, as in `1 | 2`",
            ),
        ] {
            assert_eq!(
                errors(&format!("match x {{ {arm} }}")),
                [format!("expected `=>`, found `{found}`; {advice}")]
            );
        }
        for (arm, found, advice) in [
            (
                "else => a",
                "else",
                "`_` takes what the arms above it leave",
            ),
            (
                "== 5 => a",
                "==",
                "a value to compare with stands alone, as in `5 => ...`",
            ),
            (
                "(1, 2) => a",
                "(",
                "several values are matched as a record, as in `{ a: 1, b: 2 }`",
            ),
        ] {
            assert_eq!(
                errors(&format!("match x {{ {arm} }}")),
                [format!(
                    "expected a pattern, such as `5`, `1 to 5`, `> 5` or `_`, found `{found}`; {advice}"
                )]
            );
        }
        assert_eq!(
            errors("match x { -\"a\" => 1 }"),
            ["expected a number, found `\"a\"`"]
        );
        assert_eq!(
            errors("match x { 1 to y => 1 }"),
            [
                "expected a literal at the end of the range, found `y`; a condition stands after `if`, as in `n if n <= y`"
            ]
        );
    }

    #[test]
    fn records_maps_and_indexing() {
        assert_eq!(
            dump("{ name: \"a\", qty: 1 + 2 }"),
            "(record (name: \"a\") (qty: (+ 1 2)))"
        );
        assert_eq!(
            dump("{\n  \"a\": 1,\n  \"b\": 2,\n}"),
            "(map (\"a\" 1) (\"b\" 2))"
        );
        assert_eq!(dump("r.name[0]"), "(index (. r name) 0)");
        assert_eq!(
            dump("m[\"k\"] ?? xs[i + 1]"),
            "(?? (index m \"k\") (index xs (+ i 1)))"
        );
        // A list on its own line is a new statement, not an index.
        assert_eq!(dump("x\n[1]"), "x\n(list 1)");
        // A brace that does not open with `name:` or a literal key is still a block.
        assert_eq!(dump("{ a }"), "(block a)");
        assert_eq!(dump("{}"), "(block)");
    }

    #[test]
    fn imports_decimals_and_datetimes() {
        assert_eq!(
            dump("import \"lib/util.bgo\"\nlet x = 1"),
            "(import \"lib/util.bgo\")\n(let x 1)"
        );
        assert_eq!(dump("[19.99d, 5d, -0.5d]"), "(list 19.99d 5d (- 0.5d))");
        assert_eq!(dump("@2026-01-02T03:04:05"), "@2026-01-02T03:04:05");
        assert_eq!(dump("@2026-01-02T03:04"), "@2026-01-02T03:04:00");
        assert_eq!(dump("@2026-01-02T03:04:05.25"), "@2026-01-02T03:04:05.25");
        // A colon or a dot that no digit follows is not part of the literal.
        assert_eq!(dump("{ @2026-01-02: 1 }"), "(map (@2026-01-02 1))");
        assert_eq!(dump("@2026-01-02T03:04:05.x"), "(. @2026-01-02T03:04:05 x)");
        assert_eq!(
            errors("1.2345678d"),
            ["a decimal holds at most 6 digits after the point and 32 before it"]
        );
        assert_eq!(
            errors("@2026-01-02T25:00"),
            [
                "invalid datetime literal `@2026-01-02T25:00`; expected a real date and time written as `@YYYY-MM-DDTHH:MM:SS`"
            ]
        );
        assert_eq!(
            dump(
                "import \"lib/geo.bgo\" as geo\nlet as: list<geo.Point> = geo.all(geo.Point, geo.size)"
            ),
            "(import \"lib/geo.bgo\" geo)\n\
             (let as: list<geo.Point> (call (. geo all) (. geo Point) (. geo size)))"
        );
        let as_in = "as in `import \"lib/shop.bgo\" as shop`";
        for (source, found) in [
            ("import lib", "lib"),
            ("import lib from \"lib.bgo\"", "lib"),
            ("import { a } from \"lib.bgo\"", "{"),
            ("import * as lib from \"lib.bgo\"", "*"),
        ] {
            assert_eq!(
                errors(source),
                [format!(
                    "expected the path of a file, in quotes, found `{found}`; {as_in}"
                )]
            );
        }
        assert_eq!(
            errors("import \"lib.bgo\" as \"lib\""),
            ["expected a name for the file, found `\"lib\"`; a name stands without quotes"]
        );
        assert_eq!(
            errors("import \"lib.bgo\" lib"),
            ["expected end of line, found `lib`"]
        );
        // The name stands on the line of the path.
        assert_eq!(dump("import \"lib.bgo\"\nas"), "(import \"lib.bgo\")\nas");
    }

    #[test]
    fn quoted_names() {
        assert_eq!(
            dump("t |> where(`order type` == \"a\") |> select(`if`, x = `a b`)"),
            "(|> t (call where (== order type \"a\")) (call select if (x: a b)))"
        );
    }

    #[test]
    fn named_arguments_go_anywhere() {
        // Table operations take `name = expression` among their columns in any order; the
        // type checker holds calls of ordinary functions to positional arguments first.
        assert_eq!(
            dump("t |> select(a, b = 1, c)"),
            "(|> t (call select a (b: 1) c))"
        );
    }

    #[test]
    fn limits_nesting() {
        let nested = |levels: usize| format!("{}1{}", "(".repeat(levels), ")".repeat(levels));
        assert_eq!(errors(&nested(200)), [] as [&str; 0]);
        assert_eq!(errors(&nested(300)), ["nesting is deeper than 256 levels"]);
        let generic = format!("let x: {}int{} = 1", "a<".repeat(300), ">".repeat(300));
        assert_eq!(errors(&generic), ["nesting is deeper than 256 levels"]);
    }

    #[test]
    fn limits_the_length_of_a_chain() {
        let (sum, steps) = (|terms| vec!["x"; terms].join(" + "), "\n |> f(1)");
        assert_eq!(errors(&sum(10_000)), [] as [&str; 0]);
        let too_long = |errors: Vec<String>, what: &str| {
            assert_eq!(errors.len(), 1, "{errors:?}");
            let start = format!("this expression has more than 10000 {what}; ");
            assert!(errors[0].starts_with(&start), "{errors:?}");
        };
        too_long(errors(&sum(10_002)), "parts in a row");
        too_long(
            errors(&format!("t{}", steps.repeat(10_001))),
            "parts in a row",
        );
        let arms: String = (0..10_001).map(|n| format!("{n} => 1\n")).collect();
        too_long(errors(&format!("match x {{\n{arms}_ => 0 }}")), "patterns");
        let ifs = "if x { 1 } else ".repeat(10_001);
        too_long(errors(&format!("{ifs}{{ 0 }}")), "conditions");
    }

    #[test]
    fn incomplete_input_asks_for_more() {
        let incomplete = |source: &str| parse(source, &mut Interner::new()).incomplete;
        assert!(incomplete("f(1,"));
        assert!(incomplete("fn f() {\n  1"));
        assert!(incomplete("let x = 1 +"));
        assert!(incomplete("x |>"));
        // Complete, or broken in a way that more input cannot fix.
        assert!(!incomplete("f(1)"));
        assert!(!incomplete("let = ("));
        assert!(!incomplete("let s = \"abc"));
        assert!(!incomplete("f(1))"));
    }

    #[test]
    fn lexer_errors_are_not_reported_twice() {
        assert_eq!(errors("let x = 5 $ 3"), ["unexpected character '$'"]);
        assert_eq!(errors("let x = \"abc"), ["unterminated string literal"]);
    }

    #[test]
    fn recovers_at_the_next_statement() {
        let source = "let a = (\nlet b = 2\nlet c = 3 3\nf(x >)\nlet d = 4";
        let mut interner = Interner::new();
        let parsed = parse(source, &mut interner);
        let messages: Vec<_> = parsed.diagnostics.iter().map(|d| &d.message).collect();
        assert_eq!(
            messages,
            [
                "expected an expression, found end of line",
                "expected end of line, found `3`",
                "expected an expression, found `)`",
            ]
        );
        assert_eq!(parsed.ast.dump(&interner), "(let b 2)\n(let d 4)\n");
    }
}
