//! Runs checked programs: a bytecode compiler, the virtual machine, and a `Session` that takes
//! source text all the way from parsing to its result.

mod bytecode;
mod compile;
pub mod files;
mod last_use;
mod lineage;
mod lists;
mod scalars;
mod value;
mod vm;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use biggo_syntax::ast::{Stmt, StmtKind};
use biggo_syntax::{Diagnostic, Interner, Parsed, SourceFile, Span, shown_path};
use biggo_types::hir::{Builtin, Expr, ExprKind, Program};
use biggo_types::{Checked, Checker, Index, Input, Mark, Modules, Names, Namespace, Type, Use};

use files::Stamp;

pub use value::{Closure, Decimal, Key, Map, Record, Repr, Value};
pub use vm::{Module, Queries, RuntimeError, Vm};

/// The syntax and type errors of one source text.
#[derive(Debug)]
pub struct StaticErrors {
    pub name: String,
    pub source: String,
    pub diagnostics: Vec<Diagnostic>,
    /// Set when the errors are in an imported file: where the source that the session was
    /// given imports it, directly or through other files.
    pub import: Option<Span>,
}

impl StaticErrors {
    /// Formats every error with its source line, a blank line between them.
    pub fn render(&self) -> String {
        let file = SourceFile::new(&self.name, &self.source);
        let rendered: Vec<String> = self.diagnostics.iter().map(|d| file.render(d)).collect();
        rendered.join("\n")
    }

    /// What an editor shows in the source that the session was given. Errors in an imported
    /// file show where it imports that.
    pub fn shown(self) -> Vec<Diagnostic> {
        let Some(import) = self.import else {
            return self.diagnostics;
        };
        let first = self.diagnostics.first();
        let first = first.map_or("", |diagnostic| &diagnostic.message);
        let message = format!("`{}` has errors: {first}", self.name);
        vec![Diagnostic::new(import, message)]
    }
}

/// Why a source text did not run to its end.
#[derive(Debug)]
pub enum Failure {
    Static(StaticErrors),
    Runtime(Box<RuntimeError>),
}

impl Failure {
    pub fn render(&self) -> String {
        match self {
            Failure::Static(errors) => errors.render(),
            Failure::Runtime(error) => error.render(),
        }
    }

    /// Set when the failure is that the program's output could not be written.
    pub fn io(&self) -> Option<io::ErrorKind> {
        match self {
            Failure::Static(_) => None,
            Failure::Runtime(error) => error.io,
        }
    }
}

/// What becomes of the value of the last statement of a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing uses it, as in a program. A statement that only gives a value is then a
    /// mistake, which the checker reports.
    Unused,
    /// The caller of `Session::run` does something with it.
    Returned,
    /// It is printed, as at a prompt.
    Shown,
}

/// A checked source that has not run yet.
struct Ready {
    module: Rc<Module>,
    program: Program,
    /// The file it was imported from.
    path: Option<PathBuf>,
}

/// A source that has passed the checker.
struct Prepared {
    checked: Checked,
    /// What the session held before it, and after the files that it imports.
    before: Mark,
    /// The files whose names it uses as if they were its own.
    joined: Vec<PathBuf>,
}

/// An imported file that has passed the checker.
struct File {
    /// The names that it declares itself.
    own: Namespace,
    /// The files whose names it uses as if they were its own, and gives to others, in the
    /// order of the imports.
    joined: Vec<PathBuf>,
}

/// The files that a session has imported.
#[derive(Clone, Default)]
struct Files {
    /// A file is loaded once, however often it is imported.
    loaded: HashMap<PathBuf, Rc<File>>,
    /// Those whose names are in the scope at hand.
    joined: HashSet<PathBuf>,
}

/// A sequence of source texts that are checked and run one after another, each seeing the
/// top-level definitions of those before it: the entries of a REPL, or a file and the files
/// it imports. A session either only checks its sources or runs every one of them.
pub struct Session<W> {
    interner: Interner,
    checker: Checker,
    vm: Vm<W>,
    files: Files,
    /// The files whose own imports are being loaded, outermost first.
    importing: Vec<PathBuf>,
    /// The files that any source asked for.
    asked_for: AskedFor,
    /// Sources that stand in for files, by path.
    provided: HashMap<PathBuf, Arc<str>>,
}

/// The files that the sources of a session import, those too that could not be imported, each
/// with what the system said of it before it was read. A source that stands in for a file has
/// no stamp.
pub type AskedFor = HashMap<PathBuf, Option<Stamp>>;

/// One source text on its way through the session.
#[derive(Clone, Copy)]
struct Source<'s> {
    name: &'s str,
    text: &'s str,
    /// The directory that its relative paths start from.
    dir: &'s Path,
    /// Where the session's own source imports this one, if it is an imported file.
    import: Option<Span>,
}

impl Source<'_> {
    fn errors(&self, diagnostics: Vec<Diagnostic>) -> StaticErrors {
        StaticErrors {
            name: self.name.to_string(),
            source: self.text.to_string(),
            diagnostics,
            import: self.import,
        }
    }

    fn module(&self) -> Rc<Module> {
        Rc::new(Module {
            name: self.name.to_string(),
            source: self.text.to_string(),
            dir: self.dir.to_path_buf(),
        })
    }
}

/// A source text for the checker, which can need it again when the text has been checked: for
/// the functions with names for types that it declares.
fn input(name: &str, text: &str, parsed: Parsed) -> Arc<Input> {
    Arc::new(Input {
        name: name.into(),
        text: text.into(),
        ast: parsed.ast,
        comments: parsed.comments,
    })
}

/// Removes the `.` and `..` steps of a path without looking at the file system, so that one
/// file has one path however the imports that lead to it are written.
pub fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normal.components().next_back() {
                Some(Component::Normal(_)) => {
                    normal.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => normal.push(".."),
            },
            other => normal.push(other),
        }
    }
    normal
}

impl<W: Write> Session<W> {
    pub fn new(out: W) -> Self {
        Self {
            interner: Interner::new(),
            checker: Checker::new(),
            vm: Vm::new(out),
            files: Files::default(),
            importing: Vec::new(),
            asked_for: HashMap::new(),
            provided: HashMap::new(),
        }
    }

    pub fn vm(&mut self) -> &mut Vm<W> {
        &mut self.vm
    }

    /// Makes `source` the content of the file at `path` for imports, whatever is on disk. If
    /// `path` is the one that `files::real_path` gives, that is so however an import names the
    /// file.
    pub fn provide(&mut self, path: &Path, source: impl Into<Arc<str>>) {
        self.provided.insert(normalize(path), source.into());
    }

    fn provided(&self, path: &Path) -> Option<Arc<str>> {
        if self.provided.is_empty() {
            return None;
        }
        let provided = self.provided.get(path);
        let provided = provided.or_else(|| self.provided.get(&files::real_path(path)));
        provided.cloned()
    }

    /// The files the session has imported, in no particular order.
    pub fn imported(&self) -> impl Iterator<Item = &Path> {
        self.files.loaded.keys().map(PathBuf::as_path)
    }

    /// The files that the sources so far depend on: if one of them changes, or comes into being,
    /// a source may be right that was wrong, or the other way round.
    pub fn into_asked_for(self) -> AskedFor {
        self.asked_for
    }

    /// Whether `source` only fails to parse because it stops too early, so that an
    /// interactive prompt should read another line.
    pub fn incomplete(&mut self, source: &str) -> bool {
        biggo_syntax::parse(source, &mut self.interner).incomplete
    }

    /// Parses and type-checks `source` and the files it imports. If they pass, their
    /// definitions join the session.
    pub fn check(&mut self, name: &str, source: &str) -> Result<Checked, StaticErrors> {
        let dir = self.vm.base_dir().to_path_buf();
        let source = Source {
            name,
            text: source,
            dir: &dir,
            import: None,
        };
        let prepared = self.prepare(source, Outcome::Unused, &mut Vec::new())?;
        Ok(prepared.checked)
    }

    /// The type of `source`, written out, if it is one expression. Nothing runs, and nothing
    /// joins the session.
    pub fn type_of(&mut self, name: &str, source: &str) -> Result<Option<String>, StaticErrors> {
        let errors = |diagnostics| StaticErrors {
            name: name.to_string(),
            source: source.to_string(),
            diagnostics,
            import: None,
        };
        let parsed = biggo_syntax::parse(source, &mut self.interner);
        if !parsed.diagnostics.is_empty() {
            return Err(errors(parsed.diagnostics));
        }
        let input = input(name, source, parsed);
        let ty = self.checker.type_of(&input, &mut self.interner);
        ty.map_err(errors)
    }

    /// The names that can be written at byte `offset` of `source`, as `Checker::names_at` gives
    /// them, with the definitions of the files it imports in reach. `source` need not pass:
    /// its statements with syntax errors are left out, and so is a file that cannot be
    /// imported.
    pub fn names_at(&mut self, source: &str, offset: u32) -> Option<Names> {
        let (input, modules, _) = self.parse_leniently(source);
        self.checker
            .names_at(&input, &mut self.interner, modules, offset)
    }

    /// What there is to know about the expressions and the names of `source`, as
    /// `Checker::index` gives it. `source` need not pass, as for `names_at`.
    pub fn index(&mut self, source: &str) -> Index {
        let (input, modules, errors) = self.parse_leniently(source);
        self.checker
            .index(&input, &mut self.interner, modules, errors)
    }

    /// What `path` stands for in the session, as in `total` or `shop.total`: something that
    /// one of its sources declares.
    pub fn look_up(&mut self, path: &str) -> Option<Use> {
        self.checker.look_up(path, &mut self.interner)
    }

    /// The statements of `source` that have no syntax errors, with the definitions of the files
    /// that it imports in reach, except those of a file that has errors. Also returned are the
    /// files that have a name in `source`, and what is wrong so far.
    fn parse_leniently(&mut self, source: &str) -> (Arc<Input>, Modules, Vec<Diagnostic>) {
        let dir = self.vm.base_dir().to_path_buf();
        let from = Source {
            name: "",
            text: source,
            dir: &dir,
            import: None,
        };
        let mut parsed = biggo_syntax::parse(source, &mut self.interner);
        let mut errors = std::mem::take(&mut parsed.diagnostics);
        let (mut joined, mut modules) = (Vec::new(), Vec::new());
        for stmt in &parsed.ast.stmts {
            let imported = self.import(from, stmt, &mut joined, &mut modules, &mut Vec::new());
            errors.extend(imported.err().into_iter().flat_map(StaticErrors::shown));
        }
        (input("", source, parsed), modules, errors)
    }

    /// Checks `source` and the files it imports, then runs them, the imported files first.
    /// Nothing runs unless all of them pass. Returns the value of the last statement.
    pub fn run(&mut self, name: &str, source: &str, outcome: Outcome) -> Result<Value, Failure> {
        let dir = self.vm.base_dir().to_path_buf();
        let source = Source {
            name,
            text: source,
            dir: &dir,
            import: None,
        };
        let mut ready = Vec::new();
        let (mark, files) = (self.checker.mark(), self.files.clone());
        let prepare = AssertUnwindSafe(|| self.prepare(source, outcome, &mut ready));
        let prepared = panic::catch_unwind(prepare).unwrap_or_else(|panic| {
            // Whoever goes on after a mistake of biggo itself has the session as it was.
            self.checker.rewind(mark);
            self.files = files;
            self.importing.clear();
            panic::resume_unwind(panic)
        });
        let mut program = prepared.map_err(Failure::Static)?.checked.program;
        if outcome == Outcome::Shown {
            show_value(&mut program);
        }
        ready.push(Ready {
            module: source.module(),
            program,
            path: None,
        });
        // The definitions of every source are known to the checker by now, so the machine has
        // to have them too, even if one of the sources fails before the others have run.
        let mains: Vec<_> = ready
            .iter()
            .map(|ready| self.vm.load(&ready.program, &ready.module))
            .collect();
        let mut value = Value::Unit;
        for (index, main) in mains.into_iter().enumerate() {
            match self.vm.execute(main) {
                Ok(result) => value = result,
                Err(error) => {
                    // The files that did not run to their end are not here to be used.
                    for path in ready[index..]
                        .iter()
                        .filter_map(|ready| ready.path.as_ref())
                    {
                        self.files.loaded.remove(path);
                        self.files.joined.remove(path);
                    }
                    return Err(Failure::Runtime(error));
                }
            }
        }
        Ok(value)
    }

    /// Parses `source`, loads the files it imports, and checks it. The imported files that the
    /// session did not have yet are added to `ready`, in the order they have to run. If
    /// anything is wrong the session is left as it was.
    fn prepare(
        &mut self,
        source: Source,
        outcome: Outcome,
        ready: &mut Vec<Ready>,
    ) -> Result<Prepared, StaticErrors> {
        let parsed = biggo_syntax::parse(source.text, &mut self.interner);
        if !parsed.diagnostics.is_empty() {
            return Err(source.errors(parsed.diagnostics));
        }
        let (mark, files) = (self.checker.mark(), self.files.clone());
        let input = input(source.name, source.text, parsed);
        let mut prepare = || {
            let (mut joined, mut modules) = (Vec::new(), Vec::new());
            for stmt in &input.ast.stmts {
                self.import(source, stmt, &mut joined, &mut modules, ready)?;
            }
            let before = self.checker.mark();
            let used = outcome != Outcome::Unused;
            let checked = self
                .checker
                .check(&input, &mut self.interner, modules, used);
            Ok(Prepared {
                checked: checked.map_err(|diagnostics| source.errors(diagnostics))?,
                before,
                joined,
            })
        };
        let prepared = prepare();
        if prepared.is_err() {
            self.checker.rewind(mark);
            self.files = files;
        }
        prepared
    }

    /// Loads the file that `stmt` of the source `from` imports, if it is an import. The names of
    /// the file join the scope, and the file is added to `joined`, or it is added to `modules`
    /// with the name that the import gives it.
    fn import(
        &mut self,
        from: Source,
        stmt: &Stmt,
        joined: &mut Vec<PathBuf>,
        modules: &mut Modules,
        ready: &mut Vec<Ready>,
    ) -> Result<(), StaticErrors> {
        let StmtKind::Import { path, alias, .. } = &stmt.kind else {
            return Ok(());
        };
        let path = self.load(from, path, stmt.span, alias.is_some(), ready)?;
        match alias {
            None => {
                self.join(&path);
                joined.push(path);
            }
            Some(name) => {
                let outside = self.enter();
                self.join(&path);
                modules.push((*name, Arc::new(self.leave(outside))));
            }
        }
        Ok(())
    }

    /// Opens an empty scope. Returns the files whose names are in the one before.
    fn enter(&mut self) -> HashSet<PathBuf> {
        self.checker.enter();
        std::mem::take(&mut self.files.joined)
    }

    /// Goes back to the scope from before `enter`, which returned `joined`. Returns the names
    /// in the one that ends.
    fn leave(&mut self, joined: HashSet<PathBuf>) -> Namespace {
        self.files.joined = joined;
        self.checker.leave()
    }

    /// Puts the names of a loaded file into the scope at hand, after those of the files whose
    /// names it uses as if they were its own.
    fn join(&mut self, path: &Path) {
        if !self.files.joined.insert(path.to_path_buf()) {
            return;
        }
        let file = self.files.loaded[path].clone();
        for path in &file.joined {
            self.join(path);
        }
        self.checker.join(&file.own);
    }

    /// Loads the file that `from` imports as `target`, unless the session has it already, and
    /// adds it to `ready`, after the files that it imports itself. With `alone` it is checked
    /// in a scope of its own, otherwise in that of `from`, which has its names afterwards.
    fn load(
        &mut self,
        from: Source,
        target: &str,
        span: Span,
        alone: bool,
        ready: &mut Vec<Ready>,
    ) -> Result<PathBuf, StaticErrors> {
        let path = normalize(&from.dir.join(target));
        if self.files.loaded.contains_key(&path) {
            return Ok(path);
        }
        let provided = self.provided(&path);
        let stamp = || provided.is_none().then(|| Stamp::of(&path));
        self.asked_for.entry(path.clone()).or_insert_with(stamp);
        let fail = |message: String| Err(from.errors(vec![Diagnostic::new(span, message)]));
        if self.importing.contains(&path) {
            return fail(format!(
                "`{target}` is in the middle of being imported; \
                 files cannot import each other in a circle"
            ));
        }
        let text = match provided {
            Some(text) => text,
            None => match files::read(&path) {
                Ok(text) => text.into(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return fail(format!("there is no file `{}`", shown_path(&path)));
                }
                Err(err) => return fail(format!("cannot read `{}`: {err}", shown_path(&path))),
            },
        };
        let name = shown_path(&path);
        let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let source = Source {
            name: &name,
            text: &text,
            dir: &dir,
            import: from.import.or(Some(span)),
        };
        self.importing.push(path.clone());
        let outside = alone.then(|| self.enter());
        let prepared = self.prepare(source, Outcome::Unused, ready);
        let own = prepared.as_ref().ok();
        let own = own.map(|prepared| self.checker.declared(prepared.before));
        if let Some(outside) = outside {
            self.leave(outside);
        } else if own.is_some() {
            self.files.joined.insert(path.clone());
        }
        self.importing.pop();
        let prepared = prepared?;
        ready.push(Ready {
            module: source.module(),
            program: prepared.checked.program,
            path: Some(path.clone()),
        });
        let file = File {
            own: own.unwrap_or_default(),
            joined: prepared.joined,
        };
        self.files.loaded.insert(path.clone(), Rc::new(file));
        Ok(path)
    }
}

/// Makes a program print the value of its last statement, the way a prompt shows a result.
fn show_value(program: &mut Program) {
    if program.result != Type::Unit
        && let ExprKind::Block(_, value) = &mut program.main.body.kind
        && let Some(result) = value.take()
    {
        let span = result.span;
        let kind = ExprKind::Builtin(Builtin::Echo, vec![*result]);
        *value = Some(Box::new(Expr::new(kind, Type::Unit, span)));
    }
}
