use std::path::Path;

use unicode_width::UnicodeWidthStr;

use crate::quote::visible;
use crate::span::Span;

/// A path as messages and results show it: with `/` between its parts on every system, so
/// that a program reports and prints the same wherever it runs.
pub fn shown_path(path: impl AsRef<Path>) -> String {
    let path = path.as_ref().to_string_lossy();
    match std::path::MAIN_SEPARATOR {
        '/' => path.into_owned(),
        separator => path.replace(separator, "/"),
    }
}

/// A compile error attached to a source location.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub span: Span,
    pub message: String,
    /// What else helps to find the cause, shown below the source line.
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }
}

/// A source file with the line table needed to render diagnostics.
pub struct SourceFile<'a> {
    name: &'a str,
    text: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> SourceFile<'a> {
    pub fn new(name: &'a str, text: &'a str) -> Self {
        // The first line begins after the byte order mark that some editors put there.
        let mark = match text.starts_with('\u{feff}') {
            true => '\u{feff}'.len_utf8(),
            false => 0,
        };
        let line_starts = std::iter::once(mark)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self {
            name,
            text,
            line_starts,
        }
    }

    /// The line and the column of a place in the text, both counted from 1, and columns in
    /// characters.
    pub fn position(&self, offset: u32) -> (usize, usize) {
        let offset = self.within(offset);
        let line = self.line_starts.partition_point(|&start| start <= offset);
        let before = &self.text[self.line_starts[line - 1]..offset];
        (line, before.chars().count() + 1)
    }

    /// A place in one of the lines.
    fn within(&self, offset: u32) -> usize {
        (offset as usize).clamp(self.line_starts[0], self.text.len())
    }

    /// Formats `diag` with its source line and a caret underline. A span that covers several
    /// lines is underlined on its first line only. What a message quotes from a file or a
    /// server cannot control the terminal: only its line breaks are kept.
    pub fn render(&self, diag: &Diagnostic) -> String {
        let start = self.within(diag.span.start);
        let line = self.line_starts.partition_point(|&s| s <= start) - 1;
        let line_start = self.line_starts[line];
        let line_text = self.text[line_start..].lines().next().unwrap_or("");
        let line_end = line_start + line_text.len();
        let start = start.min(line_end);
        let end = (diag.span.end as usize).clamp(start, line_end);

        let before = &self.text[line_start..start];
        // Keep tabs so the carets line up however the terminal expands them. Everything else is
        // as wide as the terminal shows it: a mark above or below a letter takes no room.
        let parts = before
            .split('\t')
            .map(|part| " ".repeat(visible(part).width()));
        let pad = parts.collect::<Vec<_>>().join("\t");
        let marked = visible(&self.text[start..end]);
        let carets = "^".repeat(marked.width().max(1));
        let line_text: Vec<_> = line_text.split('\t').map(visible).collect();
        let line_text = line_text.join("\t");
        let message: Vec<_> = diag.message.split('\n').map(visible).collect();
        let number = (line + 1).to_string();
        let gutter = " ".repeat(number.len());
        let notes = diag.notes.iter();
        let notes = notes.map(|note| format!("{gutter} = {}\n", visible(note)));
        let notes: String = notes.collect();
        format!(
            "error: {message}\n\
             {gutter}--> {name}:{number}:{column}\n\
             {gutter} |\n\
             {number} | {line_text}\n\
             {gutter} | {pad}{carets}\n{notes}",
            message = message.join("\n"),
            name = self.name,
            column = before.chars().count() + 1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_source_line_with_carets() {
        let text = "let x = 1\n\tlet total = (1 +\n";
        let file = SourceFile::new("demo.bgo", text);
        let diag = Diagnostic::new(Span::new(15, 20), "boom");
        assert_eq!(
            file.render(&diag),
            "error: boom\n --> demo.bgo:2:6\n  |\n2 | \tlet total = (1 +\n  | \t    ^^^^^\n"
        );
    }

    #[test]
    fn carets_stand_under_letters_of_any_width() {
        let render = |text: &str, at: &str| {
            let start = text.find(at).unwrap() as u32;
            let span = Span::new(start, start + at.len() as u32);
            let shown = SourceFile::new("x", text).render(&Diagnostic::new(span, "boom"));
            let mut lines = shown.lines().skip(3).map(|line| line[4..].to_string());
            (lines.next().unwrap(), lines.next().unwrap())
        };
        // The vowels and tone marks of these words stand above and below other letters.
        let (line, carets) = render("print(\"ที่นี่\", ผู้ใช้)", "ผู้ใช้");
        assert_eq!(line, "print(\"ที่นี่\", ผู้ใช้)");
        assert_eq!(carets, "            ^^^");
        let (_, carets) = render("print(\"🎉\", x)", "x");
        assert_eq!(carets, "            ^");
        // A character that would control the terminal is written out, as it is in a message.
        let (line, carets) = render("f(\u{1b}[2J, x)", "x");
        assert_eq!(line, "f(\\u{1b}[2J, x)");
        assert_eq!(carets, "             ^");
        // The byte order mark is no part of the line, but one is that stands in it.
        let (line, carets) = render("\u{feff}let a = b", "b");
        assert_eq!((&*line, &*carets), ("let a = b", "        ^"));
        let (line, _) = render("let \u{feff}a = b", "b");
        assert_eq!(line, "let \\u{feff}a = b");
        let marked = SourceFile::new("x", "\u{feff}ab");
        assert_eq!(
            [0, 3, 4, 9].map(|at| marked.position(at)),
            [(1, 1), (1, 1), (1, 2), (1, 3)]
        );
        assert!(
            marked
                .render(&Diagnostic::new(Span::new(0, 0), "boom"))
                .contains(" --> x:1:1\n")
        );
        let bad = Diagnostic::new(Span::new(0, 1), "cannot read '\u{1b}[31m'\nas asked");
        let shown = SourceFile::new("x", "f").render(&bad);
        assert!(shown.starts_with("error: cannot read '\\u{1b}[31m'\nas asked\n"));
    }

    #[test]
    fn paths_are_shown_with_slashes_on_every_system() {
        let path: std::path::PathBuf = ["data", "logs", "2026-01.csv"].iter().collect();
        assert_eq!(shown_path(&path), "data/logs/2026-01.csv");
        assert_eq!(shown_path("lib/rates.bgo"), "lib/rates.bgo");
    }

    #[test]
    fn renders_position_at_end_of_file() {
        let file = SourceFile::new("demo.bgo", "let x =");
        let diag = Diagnostic::new(Span::new(7, 7), "boom");
        assert_eq!(
            file.render(&diag),
            "error: boom\n --> demo.bgo:1:8\n  |\n1 | let x =\n  |        ^\n"
        );
    }
}
