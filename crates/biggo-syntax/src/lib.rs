//! Source spans, tokens, lexer, parser, and AST.

pub mod ast;
mod diag;
mod dump;
pub mod foreign;
mod intern;
mod lexer;
mod parser;
mod quote;
pub mod scalar;
mod span;
mod token;

pub use diag::{Diagnostic, SourceFile, shown_path};
pub use intern::{Interner, Symbol};
pub use lexer::{Lexed, lex};
pub use parser::{Parsed, parse};
pub use quote::{Name, Quoted, visible};
pub use span::Span;
pub use token::{Token, TokenKind};
