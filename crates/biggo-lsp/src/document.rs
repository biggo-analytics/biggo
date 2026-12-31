//! The files that an editor has open.

use std::cell::OnceCell;
use std::io;
use std::iter;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use biggo_eval::files::Stamp;
use biggo_eval::{AskedFor, Session, normalize};
use biggo_syntax::{Diagnostic, Span};
use biggo_types::Index;
use serde_json::{Value, json};

/// A text, and where its lines begin.
pub struct Text {
    text: Arc<str>,
    lines: Vec<usize>,
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl Text {
    pub fn new(text: impl Into<Arc<str>>) -> Self {
        let text = text.into();
        let breaks = text.match_indices('\n').map(|(at, _)| at + 1);
        let lines = iter::once(0).chain(breaks).collect();
        Self { text, lines }
    }

    pub fn shared(&self) -> Arc<str> {
        self.text.clone()
    }

    /// Converts a byte offset to a line and a column counted in UTF-16 units, as the
    /// protocol counts them.
    pub fn position(&self, offset: u32) -> Value {
        let offset = (offset as usize).min(self.text.len());
        let line = self.lines.partition_point(|start| *start <= offset) - 1;
        let before = self.text[self.lines[line]..offset].chars();
        let character: usize = before.map(char::len_utf16).sum();
        json!({ "line": line, "character": character })
    }

    pub fn range(&self, span: Span) -> Value {
        json!({ "start": self.position(span.start), "end": self.position(span.end) })
    }

    /// The inverse of `position`.
    pub fn offset(&self, position: &Value) -> Option<u32> {
        let line = position.get("line")?.as_u64()? as usize;
        let character = position.get("character")?.as_u64()? as usize;
        let start = *self.lines.get(line)?;
        let mut units = 0;
        for (index, c) in self.text[start..].char_indices() {
            if units >= character || c == '\n' {
                return Some((start + index) as u32);
            }
            units += c.len_utf16();
        }
        Some(self.text.len() as u32)
    }
}

/// What is known about one open file.
pub struct Document {
    pub text: Text,
    pub diagnostics: Vec<Diagnostic>,
    /// The files that have a say in the diagnostics.
    checked: AskedFor,
    /// What there is to know about its expressions and names, once something is asked, and the
    /// files that have a say in that.
    index: OnceCell<(Index, AskedFor)>,
}

impl Document {
    /// A text that has not been analyzed yet.
    pub fn new(text: String) -> Self {
        Self {
            text: Text::new(text),
            diagnostics: Vec::new(),
            checked: AskedFor::new(),
            index: OnceCell::new(),
        }
    }

    /// Analyzes the text in `session`, which finds the files it imports.
    pub fn analyze(&mut self, mut session: Session<io::Sink>) {
        self.index = OnceCell::new();
        let checked = catch_unwind(AssertUnwindSafe(|| session.check("", &self.text)));
        self.checked = session.into_asked_for();
        self.diagnostics = match checked {
            Ok(Ok(_)) => Vec::new(),
            Ok(Err(errors)) => errors.shown(),
            Err(_) => {
                let message = "biggo made a mistake here; please report it with this file";
                vec![Diagnostic::new(Span::new(0, 0), message)]
            }
        };
    }

    /// What there is to know about the expressions and the names of the text. `session` finds
    /// the files that it imports.
    pub fn index(&self, session: impl FnOnce() -> Session<io::Sink>) -> &Index {
        let (index, _) = self.index.get_or_init(|| {
            let mut session = session();
            (session.index(&self.text), session.into_asked_for())
        });
        index
    }

    /// The files that it was analyzed with: those that it imports, directly or through others,
    /// whether they are there or not. The stamp is that of a file that was not open.
    pub fn imports(&self) -> impl Iterator<Item = (&PathBuf, &Option<Stamp>)> {
        let index = self.index.get().map(|(_, imports)| imports);
        self.checked.iter().chain(index.into_iter().flatten())
    }

    /// Whether a file that it imports has changed on the disk since.
    pub fn is_outdated(&self) -> bool {
        let mut imports = self.imports();
        imports.any(|(path, stamp)| stamp.as_ref().is_some_and(|stamp| !stamp.is_current(path)))
    }
}

/// The path of the file that a `file:` URI names, without `.` and `..` in it.
pub fn file_path(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file://")?;
    // Between the slashes can stand the name of the computer that has the file.
    let encoded = match encoded.strip_prefix("localhost/") {
        Some(_) => &encoded["localhost".len()..],
        None if encoded.starts_with('/') => encoded,
        // On Windows, `file://server/sales` is the folder `//server/sales`.
        None if cfg!(windows) => &uri["file:".len()..],
        None => return None,
    };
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

/// The inverse of `file_path`.
pub fn file_uri(path: &Path) -> String {
    // What a text without a file imports is found from the folder that biggo runs in.
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let path = biggo_syntax::shown_path(path);
    let mut uri = String::from(match &*path {
        server if server.starts_with("//") => "file:",
        below if below.starts_with('/') => "file://",
        _ => "file:///",
    });
    for byte in path.bytes() {
        match byte {
            b'/' | b'-' | b'.' | b'_' | b'~' => uri.push(byte.into()),
            _ if byte.is_ascii_alphanumeric() => uri.push(byte.into()),
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_and_its_uri_are_the_same_file() {
        let path = match cfg!(windows) {
            true => "c:/ยอดขาย/a b%20.bgo",
            false => "/ยอดขาย/a b%20.bgo",
        };
        let uri = file_uri(Path::new(path));
        assert!(uri.starts_with("file:///") && uri.is_ascii(), "{uri}");
        assert!(uri.ends_with("/a%20b%2520.bgo"), "{uri}");
        assert_eq!(file_path(&uri).as_deref(), Some(Path::new(path)));
        // The name of this computer can stand before the path.
        let named = uri.replacen("file://", "file://localhost", 1);
        assert_eq!(file_path(&named).as_deref(), Some(Path::new(path)));
        // An untitled file is not on the disk, and only Windows reaches one of a server so.
        assert_eq!(file_path("untitled:Untitled-1"), None);
        let server = file_path("file://server/sales/a%20b.bgo");
        assert_eq!(server.is_some(), cfg!(windows));
        if let Some(path) = server {
            assert_eq!(path, Path::new("//server/sales/a b.bgo"));
            assert_eq!(file_uri(&path), "file://server/sales/a%20b.bgo");
        }
    }

    #[test]
    fn a_place_is_a_line_and_a_column_in_utf16() {
        let text = Text::new("let a = 1\n🎉 ที่\n\nend");
        for (offset, line, character) in [(0, 0, 0), (9, 0, 9), (10, 1, 0), (14, 1, 2), (25, 2, 0)]
        {
            let position = json!({ "line": line, "character": character });
            assert_eq!(text.position(offset), position);
            assert_eq!(text.offset(&position), Some(offset));
        }
        // Past the end of a line is its end, and there is no line past the last.
        let past = |line: u32| text.offset(&json!({ "line": line, "character": 99 }));
        assert_eq!((past(0), past(3), past(4)), (Some(9), Some(29), None));
    }
}
