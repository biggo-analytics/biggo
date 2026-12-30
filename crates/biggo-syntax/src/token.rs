use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Ident,
    Int,
    Float,
    /// A string literal of any form, unless values stand in it.
    Str,
    /// `f"text {`: a string up to its first value.
    FStrStart,
    /// `} text {`, between two values of a string.
    FStrMiddle,
    /// `} text"`, after the last value of a string.
    FStrEnd,
    /// `19.99d`
    Decimal,
    /// `@2026-01-01` or `@2026-01-01T10:30:00`
    Date,

    Let,
    Type,
    Fn,
    Match,
    Import,
    If,
    Else,
    And,
    Or,
    Not,
    In,
    True,
    False,
    Null,

    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    /// `...`, before the record whose fields a new record starts from.
    Ellipsis,
    Eq,
    Arrow,
    FatArrow,
    Bar,
    Question,

    Pipe,
    Coalesce,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,

    Eof,
    /// Malformed input that the lexer has already reported.
    Error,
}

impl TokenKind {
    /// The words of the language. A name that is spelled like one is written in backticks.
    pub const KEYWORDS: [(&'static str, TokenKind); 14] = [
        ("let", TokenKind::Let),
        ("fn", TokenKind::Fn),
        ("type", TokenKind::Type),
        ("import", TokenKind::Import),
        ("if", TokenKind::If),
        ("else", TokenKind::Else),
        ("match", TokenKind::Match),
        ("and", TokenKind::And),
        ("or", TokenKind::Or),
        ("not", TokenKind::Not),
        ("in", TokenKind::In),
        ("true", TokenKind::True),
        ("false", TokenKind::False),
        ("null", TokenKind::Null),
    ];

    /// What a word is: one of the language, or a name.
    pub fn of_word(word: &str) -> TokenKind {
        let known = Self::KEYWORDS.iter().find(|(known, _)| *known == word);
        known.map_or(TokenKind::Ident, |(_, kind)| *kind)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: TokenKind,
    /// Whether a line break separates this token from the previous one.
    pub newline_before: bool,
    pub span: Span,
}
