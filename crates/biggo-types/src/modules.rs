//! The names of a file, in the scope that it shares with the files that import it without a
//! name for it, or under the name that `import "lib/geo.bgo" as geo` gives to the file.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use biggo_syntax::ast::{self, ExprId, Ident};
use biggo_syntax::{Name, Span, Symbol};

use crate::check::{Checker, Cx, Mark, Place, Top};
use crate::hir::{Expr, ExprKind};
use crate::names::instead;
use crate::ty::Type;
use crate::uses::{Meaning, Site};

/// Names that are declared at the top of files.
#[derive(Clone, Default)]
pub struct Namespace {
    pub(crate) values: Entries<Top>,
    /// What is declared with `type`, which can have the name of a value.
    pub(crate) types: Entries<Type>,
}

/// A name, where it is declared, and what it stands for.
#[derive(Clone)]
pub(crate) struct Entry<T> {
    pub(crate) name: Symbol,
    pub(crate) site: Site,
    pub(crate) is: T,
}

/// Declarations in their order. A later one shadows an earlier one of its name.
#[derive(Clone)]
pub(crate) struct Entries<T> {
    list: Vec<Entry<T>>,
    /// Where the last one of each name is in the list.
    last: HashMap<Symbol, u32, BuildHasherDefault<SymbolHasher>>,
    /// For each of the list, where the one is that it shadows.
    shadowed: Vec<Option<u32>>,
}

/// Symbols are numbers without gaps, which only have to be spread out.
#[derive(Default)]
pub(crate) struct SymbolHasher(u64);

impl Hasher for SymbolHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u32(u32::from(*byte));
        }
    }

    fn write_u32(&mut self, number: u32) {
        const SPREAD: u64 = 0x9e37_79b9_7f4a_7c15;
        self.0 = (self.0.rotate_left(32) ^ u64::from(number)).wrapping_mul(SPREAD);
    }
}

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Entries {
            list: Vec::new(),
            last: HashMap::default(),
            shadowed: Vec::new(),
        }
    }
}

impl<T> Deref for Entries<T> {
    type Target = [Entry<T>];

    fn deref(&self) -> &[Entry<T>] {
        &self.list
    }
}

impl<T> Entries<T> {
    pub(crate) fn get(&self, name: Symbol) -> Option<&Entry<T>> {
        let at = *self.last.get(&name)?;
        Some(&self.list[at as usize])
    }

    pub(crate) fn push(&mut self, entry: Entry<T>) {
        let at = self.list.len() as u32;
        self.shadowed.push(self.last.insert(entry.name, at));
        self.list.push(entry);
    }

    /// Takes back the declarations from the one at `from` on.
    pub(crate) fn split_off(&mut self, from: usize) -> Vec<Entry<T>> {
        let taken = self.list.split_off(from.min(self.list.len()));
        for entry in taken.iter().rev() {
            match self.shadowed.pop().flatten() {
                Some(before) => self.last.insert(entry.name, before),
                None => self.last.remove(&entry.name),
            };
        }
        taken
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.split_off(len);
    }
}

impl<T> Extend<Entry<T>> for Entries<T> {
    fn extend<I: IntoIterator<Item = Entry<T>>>(&mut self, entries: I) {
        for entry in entries {
            self.push(entry);
        }
    }
}

impl<T> FromIterator<Entry<T>> for Entries<T> {
    fn from_iter<I: IntoIterator<Item = Entry<T>>>(entries: I) -> Self {
        let mut all = Entries::default();
        all.extend(entries);
        all
    }
}

impl Namespace {
    pub(crate) fn value(&self, name: Symbol) -> Option<&Top> {
        self.values.get(name).map(|entry| &entry.is)
    }

    /// The imported file that is called `name`, and where it gets this name. At a prompt a
    /// value can have taken the name since.
    pub(crate) fn module(&self, name: Symbol) -> Option<(Site, &Arc<Namespace>)> {
        let mut at = self.values.last.get(&name).copied();
        while let Some(place) = at {
            let entry = &self.values.list[place as usize];
            if let Top::Module(names) = &entry.is {
                return Some((entry.site, names));
            }
            at = self.values.shadowed[place as usize];
        }
        None
    }
}

/// The files that a file imports with a name of its own for each.
pub type Modules = Vec<(Ident, Arc<Namespace>)>;

impl Checker {
    /// Opens an empty scope, for a file that does not see the names of the one that imports it.
    pub fn enter(&mut self) {
        self.enclosing.push(std::mem::take(&mut self.scope));
    }

    /// Goes back to the scope from before `enter`. Returns the names in the one that ends.
    pub fn leave(&mut self) -> Namespace {
        let before = self.enclosing.pop().expect("the scope before `enter`");
        std::mem::replace(&mut self.scope, before)
    }

    /// Puts names that another scope has into the one at hand.
    pub fn join(&mut self, names: &Namespace) {
        self.scope.values.extend(names.values.iter().cloned());
        self.scope.types.extend(names.types.iter().cloned());
    }

    /// The names that the file checked since `mark` declares. Those that it has for other
    /// files are its own business, and leave the scope.
    pub fn declared(&mut self, mark: Mark) -> Namespace {
        let mut values = self.scope.values.split_off(mark.values);
        values.retain(|entry| !matches!(entry.is, Top::Module(_)));
        self.scope.values.extend(values.iter().cloned());
        Namespace {
            values: values.into_iter().collect(),
            types: self.scope.types[mark.types..].iter().cloned().collect(),
        }
    }
}

impl Cx<'_> {
    /// Puts the names that the file has for others into its scope.
    pub(crate) fn declare_modules(&mut self) {
        let mut declared = Vec::new();
        for (name, names) in std::mem::take(&mut self.modules) {
            if declared.contains(&name.name) {
                self.taken_by_module(name);
                continue;
            }
            declared.push(name.name);
            self.declare_value(name, Top::Module(names));
        }
    }

    /// Reports that a name at the top of the file is that of an imported file.
    pub(crate) fn taken_by_module(&mut self, name: Ident) {
        let text = self.text(name.name);
        let message = format!("`{text}` is already the name of an imported file");
        self.error(name.span, message);
    }

    /// What `name` stands for at the top of the file, unless a variable of a function has the
    /// name, which comes first.
    pub(crate) fn top_named(&self, name: Symbol) -> Option<&Top> {
        let local = self.frames.iter().any(|frame| {
            let mut locals = frame.scopes.iter().flatten();
            locals.any(|local| local.name == name)
                || frame.this.is_some_and(|(this, _)| this.name == name)
        });
        self.checker.scope.value(name).filter(|_| !local)
    }

    /// The names of the imported file that `name` stands for where a value can stand.
    pub(crate) fn module_named(&self, name: Symbol) -> Option<Arc<Namespace>> {
        match self.top_named(name)? {
            Top::Module(names) => Some(names.clone()),
            _ => None,
        }
    }

    /// The name of the function that `id` calls, if it is one of an imported file.
    pub(crate) fn called_member(&self, id: ExprId) -> Option<Arc<str>> {
        let ast::Expr::Field { base, name } = self.ast.expr(id) else {
            return None;
        };
        let ast::Expr::Name(module) = self.ast.expr(*base) else {
            return None;
        };
        self.module_named(*module)?;
        Some(self.member_text(*module, name.name))
    }

    /// `geo.area`
    pub(crate) fn member_text(&self, module: Symbol, name: Symbol) -> Arc<str> {
        let (module, name) = (self.text(module), self.text(name));
        format!("{}.{}", Name(&module), Name(&name)).into()
    }

    /// Notes that `names`, those of a file, can be written in place of `name`, if that is the
    /// place an editor asks for, and which of them stands there.
    pub(crate) fn offer_member(&mut self, names: &Namespace, name: Ident) {
        if self.asked_at(name.span) && self.names.is_none() {
            let values = names.values.iter().rev();
            let values = values.filter_map(|entry| self.named_value(entry));
            let values = values.collect();
            self.offer(Place::Member, values);
        }
        if let Some(entry) = names.values.get(name.name) {
            self.note(name, Some(entry.site), entry.is.meaning());
        }
    }

    /// Checks `module.name`, where `names` are those of the file.
    pub(crate) fn member(
        &mut self,
        span: Span,
        module: Symbol,
        names: &Namespace,
        name: Ident,
    ) -> Expr {
        match names.value(name.name) {
            Some(Top::Global(id, ty)) => {
                let text = self.member_text(module, name.name);
                return Expr::new(ExprKind::Global(*id, text), ty.clone(), span);
            }
            Some(Top::Function(id)) => {
                let ty = self.signature_type(*id, Some(name.span));
                return Expr::new(ExprKind::Function(*id), ty, span);
            }
            Some(Top::Generic(_)) => {
                let text = self.member_text(module, name.name);
                return self.generic_as_value(span, &text);
            }
            Some(Top::Module(_)) | None => {}
        }
        let (file, text) = (self.text(module), self.text(name.name));
        let message = match names.types.get(name.name) {
            Some(_) => format!("`{text}` is a type of `{file}`, not a value"),
            None => {
                let known = self.member_names(names.values.iter().map(|entry| entry.name));
                let instead = instead(&text, "it has", known.iter().map(|name| &**name));
                format!("`{file}` has no `{text}`{instead}")
            }
        };
        self.error(name.span, message)
    }

    /// The type that `module.name` stands for.
    pub(crate) fn member_type(&mut self, module: Ident, name: Ident) -> Type {
        if self.asked_at(module.span) && self.names.is_none() {
            self.offer_types();
        }
        let file = self.text(module.name);
        let found = self.checker.scope.module(module.name);
        let Some((site, names)) = found.map(|(site, names)| (site, names.clone())) else {
            let message = format!(
                "there is no imported file `{file}`; `import \"...\" as {file}` gives a file \
                 this name"
            );
            self.error(module.span, message);
            return Type::Error;
        };
        self.note(module, Some(site), Meaning::Module);
        if self.asked_at(name.span) && self.names.is_none() {
            let types = names.types.iter().rev();
            let types = types.map(|entry| self.named_type(entry)).collect();
            self.offer(Place::Member, types);
        }
        if let Some(entry) = names.types.get(name.name) {
            self.note(name, Some(entry.site), Meaning::Type(entry.is.clone()));
            return entry.is.clone();
        }
        let text = self.text(name.name);
        let known = self.member_names(names.types.iter().map(|entry| entry.name));
        let instead = instead(&text, "its types are", known.iter().map(|name| &**name));
        self.error(name.span, format!("`{file}` has no type `{text}`{instead}"));
        Type::Error
    }

    /// Names of a file, each once and in their order.
    fn member_names(&self, names: impl Iterator<Item = Symbol>) -> Vec<Arc<str>> {
        let mut seen = Vec::new();
        for name in names {
            let name = self.text(name);
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
        seen
    }

    /// Where a name that means nothing by itself is found among the imported files, as it is
    /// written there.
    pub(crate) fn in_modules(&self, name: Symbol, function: bool) -> Option<Arc<str>> {
        let mut files = self.checker.scope.values.iter().rev();
        files.find_map(|entry| {
            let Top::Module(names) = &entry.is else {
                return None;
            };
            let fits = match names.value(name)? {
                Top::Function(_) | Top::Generic(_) => true,
                Top::Global(_, ty) => !function || matches!(ty, Type::Fn(_)),
                Top::Module(_) => false,
            };
            fits.then(|| self.member_text(entry.name, name))
        })
    }

    /// What to add to the message that there is no type `name`.
    pub(crate) fn type_instead(&self, name: Symbol) -> String {
        let mut files = self.checker.scope.values.iter().rev();
        let found = files.find_map(|entry| match &entry.is {
            Top::Module(names) if entry.name == name => {
                let example = names.types.last();
                let example = example.map_or(String::new(), |example| {
                    format!(
                        ", whose types are written `{}`",
                        self.member_text(name, example.name)
                    )
                });
                Some(format!("; this is an imported file{example}"))
            }
            Top::Module(names) => {
                names.types.get(name)?;
                let member = self.member_text(entry.name, name);
                Some(format!("; did you mean `{member}`?"))
            }
            _ => None,
        });
        found.unwrap_or_else(|| {
            let text = self.text(name);
            let letter = text.len() == 1 && text.starts_with(|c: char| c.is_ascii_uppercase());
            match letter {
                true => format!(
                    "; a function that has a name for a type says so first, as in \
                     `fn f<{text}>(x: {text})`"
                ),
                false => String::new(),
            }
        })
    }

    /// What to say of the name of an imported file where a value has to stand.
    pub(crate) fn module_as_value(&self, name: Symbol, names: &Namespace) -> String {
        let text = self.text(name);
        let example = names.values.last().map(|entry| self.text(entry.name));
        let example = example.map_or(String::new(), |example| {
            format!("; what it declares is written `{text}.{}`", Name(&example))
        });
        format!("`{text}` is an imported file, not a value{example}")
    }
}
