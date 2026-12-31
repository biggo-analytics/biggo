//! The files that an editor works with: those it has open, and the programs in its folders.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use biggo_eval::{Session, files, normalize};
use biggo_syntax::ast::StmtKind;
use biggo_syntax::{Interner, Span, shown_path};
use biggo_types::Index;
use serde_json::Value;

use crate::document::{Document, Text, file_path, file_uri};

#[derive(Default)]
pub struct Workspace {
    /// The open files by their URIs.
    pub documents: BTreeMap<String, Document>,
    /// The folders that the editor shows.
    pub folders: Vec<PathBuf>,
    /// What `file` has said since the last `look_again`.
    known: RefCell<HashMap<PathBuf, Arc<Path>>>,
}

/// A program that may use a name of another one, or have it itself.
pub struct Program {
    /// What it is told from the others by: see `Workspace::file`.
    pub file: Arc<Path>,
    pub uri: String,
    /// `None` for a text that is not in a file yet.
    pub path: Option<PathBuf>,
    pub text: Text,
    pub index: Index,
}

impl Program {
    /// What the file is called, for a message.
    pub fn file_name(&self) -> String {
        let name = self.path.as_deref().and_then(Path::file_name);
        let name = name.map(|name| name.to_string_lossy());
        name.map_or_else(|| self.uri.clone(), String::from)
    }

    /// The line that `span` begins in, counted from 1.
    pub fn line(&self, span: Span) -> u32 {
        line_of(&self.text, span)
    }
}

/// The line of `text` that `span` begins in, counted from 1.
pub fn line_of(text: &str, span: Span) -> u32 {
    let before = &text[..span.start as usize];
    before.matches('\n').count() as u32 + 1
}

/// The text of a program, and how the editor calls it.
struct Source {
    uri: String,
    path: Option<PathBuf>,
    text: Arc<str>,
}

impl Workspace {
    /// What the file at `path` is told from others by: the same path for every way to write it.
    pub fn file(&self, path: &Path) -> Arc<Path> {
        let mut known = self.known.borrow_mut();
        if let Some(file) = known.get(path) {
            return file.clone();
        }
        let file: Arc<Path> = files::real_path(path).into();
        known.insert(path.to_path_buf(), file.clone());
        file
    }

    /// What the text that the editor calls `uri` is told from others by, in a file or not.
    pub fn file_of(&self, uri: &str) -> Arc<Path> {
        match file_path(uri) {
            Some(path) => self.file(&path),
            None => Path::new(uri).into(),
        }
    }

    /// Has `file` ask the system again: links and files come and go.
    pub fn look_again(&mut self) {
        self.known.take();
    }

    /// A session for the file at `path`. The files that it imports are read from the unsaved
    /// text of the files that the editor has open, before the disk.
    pub fn session(&self, path: Option<&Path>) -> Session<io::Sink> {
        let mut session = Session::new(io::sink());
        if let Some(dir) = path.and_then(Path::parent) {
            session.vm().set_base_dir(dir);
        }
        // Of a file that is open twice, the first text counts, here and below.
        for (uri, document) in self.documents.iter().rev() {
            if let Some(path) = file_path(uri) {
                session.provide(&self.file(&path), document.text.shared());
            }
        }
        session
    }

    /// The open file that a request is about.
    pub fn document(&self, params: &Value) -> Option<(&str, &Document)> {
        let uri = params.pointer("/textDocument/uri")?.as_str()?;
        let (uri, document) = self.documents.get_key_value(uri)?;
        Some((uri, document))
    }

    /// What there is to know about the open file `uri`.
    pub fn index<'d>(&self, uri: &str, document: &'d Document) -> &'d Index {
        document.index(|| self.session(file_path(uri).as_deref()))
    }

    /// How the editor calls the file at `path`.
    pub fn uri_of(&self, path: &Path) -> String {
        let file = self.file(path);
        let mut open = self.documents.keys();
        let open = open.find(|uri| self.file_of(uri) == file);
        open.cloned().unwrap_or_else(|| file_uri(path))
    }

    /// The program that the open file `uri` is.
    pub fn program(&self, uri: &str, document: &Document) -> Program {
        let path = file_path(uri);
        Program {
            file: self.file_of(uri),
            uri: uri.to_string(),
            text: Text::new(document.text.shared()),
            index: self.session(path.as_deref()).index(&document.text),
            path,
        }
    }

    /// The program in `file`, and those that can use what it declares: they import it, directly
    /// or through others. They are looked for among the open files, the programs in the folders
    /// of the editor, and what these import. One with a mistake that may hide an import is among
    /// them too.
    pub fn users_of(&self, file: &Arc<Path>) -> Vec<Program> {
        let mut sources = self.sources();
        // For each file, those that import it.
        let mut importers: HashMap<Arc<Path>, Vec<Arc<Path>>> = HashMap::new();
        let mut reached = vec![file.clone()];
        let mut waiting: Vec<Arc<Path>> = sources.keys().cloned().collect();
        while let Some(importer) = waiting.pop() {
            let Source { path, text, .. } = &sources[&importer];
            let folder = path.as_deref().and_then(Path::parent);
            let (imports, all) = imports(text, folder.unwrap_or(Path::new("")));
            if !all {
                reached.push(importer.clone());
            }
            for path in imports {
                let imported = self.file(&path);
                if !sources.contains_key(&imported)
                    && let Ok(text) = files::read(&path)
                {
                    let source = Source {
                        uri: file_uri(&path),
                        path: Some(path),
                        text: text.into(),
                    };
                    sources.insert(imported.clone(), source);
                    waiting.push(imported.clone());
                }
                importers
                    .entry(imported)
                    .or_default()
                    .push(importer.clone());
            }
        }
        let mut found = BTreeSet::new();
        while let Some(file) = reached.pop() {
            if found.insert(file.clone()) {
                let importers = importers.remove(&file);
                reached.extend(importers.into_iter().flatten());
            }
        }
        let programs = found.into_iter().filter_map(|file| {
            let Source { uri, path, text } = sources.remove(&file)?;
            Some(Program {
                file,
                uri,
                index: self.session(path.as_deref()).index(&text),
                path,
                text: Text::new(text),
            })
        });
        programs.collect()
    }

    /// The programs that are open or in the folders of the editor, with their texts as they are
    /// in the editor.
    fn sources(&self) -> BTreeMap<Arc<Path>, Source> {
        let folders: Vec<String> = self.folders.iter().map(shown_path).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
        let mut sources = BTreeMap::new();
        for path in files::named(&folders, ".bgo") {
            let path = normalize(Path::new(&path));
            let file = self.file(&path);
            // The file itself is better known than a link to it.
            let link = path.file_name() != file.file_name();
            if link && sources.contains_key(&file) {
                continue;
            }
            if let Ok(text) = files::read(&path) {
                let source = Source {
                    uri: file_uri(&path),
                    path: Some(path),
                    text: text.into(),
                };
                sources.insert(file, source);
            }
        }
        for (uri, document) in self.documents.iter().rev() {
            let source = Source {
                uri: uri.clone(),
                path: file_path(uri),
                text: document.text.shared(),
            };
            sources.insert(self.file_of(uri), source);
        }
        sources
    }
}

/// The files that a program in the folder `dir` imports, and whether these are all of them: a
/// statement with a mistake in it may be an import too.
fn imports(text: &str, dir: &Path) -> (Vec<PathBuf>, bool) {
    let parsed = biggo_syntax::parse(text, &mut Interner::new());
    let mut found = Vec::new();
    let mut rest = String::new();
    let mut end = 0;
    for stmt in &parsed.ast.stmts {
        if let StmtKind::Import { path, .. } = &stmt.kind {
            found.push(normalize(&dir.join(&**path)));
            rest.push_str(&text[end..stmt.span.start as usize]);
            end = stmt.span.end as usize;
        }
    }
    rest.push_str(&text[end..]);
    let hidden = rest.contains("import") || rest.contains(".bgo");
    (found, parsed.diagnostics.is_empty() || !hidden)
}
