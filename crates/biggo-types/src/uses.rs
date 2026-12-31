//! What the names in a module stand for, and where they are declared, for an editor to show. The
//! comment right above a declaration says what the thing is for.

use std::sync::Arc;

use biggo_plan::Schema;
use biggo_syntax::ast::{self, ExprId, Ident, StmtKind, UnaryOp};
use biggo_syntax::{Diagnostic, Interner, Name, Span, Symbol};

use crate::check::{Call, Checker, Cx, Input, NameKind, Top, excludes_column};
use crate::hir::ExprKind;
use crate::modules::Modules;
use crate::ty::Type;

/// Where a name is declared: the number of a source text of the session, and where in it the
/// name stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Site {
    pub(crate) source: u32,
    pub(crate) span: Span,
}

/// What a name stands for where the checker comes to it.
#[derive(Clone)]
pub(crate) enum Meaning {
    Column(Type),
    Value(Type),
    /// A function by its number. What it returns may not be known yet.
    Function(u32),
    /// One that has no number, or none any more, by its type.
    Unnumbered(Type),
    Type(Type),
    Module,
}

pub(crate) struct Noted {
    name: Ident,
    site: Option<Site>,
    meaning: Meaning,
    /// Whether it stands for nothing else, whatever columns the table at hand turns out to have.
    sure: bool,
}

/// What an editor asks of a module: the type of each expression, and what each name stands for.
pub struct Index {
    pub input: Arc<Input>,
    /// What is wrong with it, in the order of the text.
    pub errors: Vec<Diagnostic>,
    /// Indexed by `ExprId::index`; `Type::Error` where an error hides the type.
    pub types: Vec<Option<Type>>,
    /// In the order of the text.
    pub uses: Vec<Use>,
}

/// A name in a module, where it is declared or where it is used.
pub struct Use {
    pub span: Span,
    pub name: Arc<str>,
    pub kind: NameKind,
    /// Its type there, unless an error hides it.
    ty: Option<Type>,
    /// Where it is declared. A column is not declared anywhere.
    pub declared: Option<Declared>,
    /// Whether it does stand for that. If not, it may be a column: the table that it is about is
    /// not known, for it is that of a function with names for types, or a mistake hides it.
    pub sure: bool,
}

/// Where a name is declared.
#[derive(Clone)]
pub struct Declared {
    pub input: Arc<Input>,
    pub span: Span,
}

impl Declared {
    /// What the comment right above says about it.
    fn comment(&self) -> Option<String> {
        self.input.comment_above(self.span)
    }

    /// The number of the line, from one.
    pub fn line(&self) -> usize {
        self.input.line(self.span).0
    }

    /// The statements of the file, those of its blocks too.
    fn stmts(&self) -> impl Iterator<Item = &ast::Stmt> {
        let ast = &self.input.ast;
        let blocks = ast.expr_ids().filter_map(|id| match ast.expr(id) {
            ast::Expr::Block(stmts) => Some(stmts),
            _ => None,
        });
        ast.stmts.iter().chain(blocks.flatten())
    }

    /// The statement that declares the name, unless it is a parameter or a name in a pattern.
    fn stmt(&self) -> Option<&ast::Stmt> {
        let here = |name: &Ident| name.span == self.span;
        self.stmts().find(|stmt| match &stmt.kind {
            StmtKind::Fn {
                name, type_params, ..
            } => here(name) || type_params.iter().any(here),
            StmtKind::Let { name, .. } | StmtKind::Type { name, .. } => here(name),
            StmtKind::Import { alias, .. } => alias.as_ref().is_some_and(here),
            StmtKind::Expr(_) => false,
        })
    }

    /// The names of the parameters, if `stmt` of the file declares a function or a variable that
    /// is one.
    fn parameters(&self, stmt: &ast::Stmt) -> Vec<Ident> {
        match &stmt.kind {
            StmtKind::Fn { params, .. } => params.iter().map(|param| param.name).collect(),
            StmtKind::Let { value, .. } => match self.input.ast.expr(*value) {
                ast::Expr::Lambda { params, .. } => params.iter().map(|param| param.name).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Where the function that is declared here has the parameter `name`.
    fn parameter(&self, name: Symbol) -> Option<Declared> {
        let mut parameters = self.parameters(self.stmt()?).into_iter();
        let parameter = parameters.find(|parameter| parameter.name == name)?;
        Some(Declared {
            input: self.input.clone(),
            span: parameter.span,
        })
    }

    /// Whether other files can use it: it does not stand in a block, or in a function, unless it
    /// is one of the parameters, which a call can name.
    pub fn is_shared(&self) -> bool {
        self.input.ast.stmts.iter().any(|stmt| {
            let mut parameters = self.parameters(stmt).into_iter();
            let own = match &stmt.kind {
                StmtKind::Let { name, .. }
                | StmtKind::Type { name, .. }
                | StmtKind::Fn { name, .. } => name.span == self.span,
                StmtKind::Import { .. } | StmtKind::Expr(_) => false,
            };
            own || parameters.any(|parameter| parameter.span == self.span)
        })
    }

    /// The type that is written after the name, as in `xs: list<T>`.
    fn written_type(&self) -> Option<String> {
        let ast = &self.input.ast;
        let mut stmts = self.stmts();
        let of_stmt = stmts.find_map(|stmt| match &stmt.kind {
            StmtKind::Let { name, ty, .. } if name.span == self.span => ty.as_ref(),
            StmtKind::Fn { params, .. } => {
                let mut params = params.iter();
                let param = params.find(|param| param.name.span == self.span);
                param.map(|param| &param.ty)
            }
            _ => None,
        });
        let of_lambda = || {
            ast.expr_ids().find_map(|id| {
                let ast::Expr::Lambda { params, .. } = ast.expr(id) else {
                    return None;
                };
                let mut params = params.iter();
                let param = params.find(|param| param.name.span == self.span);
                param.and_then(|param| param.ty.as_ref())
            })
        };
        let written = of_stmt.or_else(of_lambda);
        written.map(|ty| self.input.written(ty.span))
    }
}

impl Use {
    /// The name as its declaration has it: a function without its body, a type with its fields,
    /// and anything else with its type, and its value if that is written out. `None` if an
    /// error hides the type.
    pub fn head(&self) -> Option<String> {
        let ty = self.ty.as_ref();
        let declared = self.declared.as_ref();
        let mut literal = String::new();
        if let Some(stmt) = declared.and_then(Declared::stmt) {
            let input = &declared.expect("it has a statement").input;
            match &stmt.kind {
                StmtKind::Fn { ret, body, .. } => {
                    let end = input.ast.span(*body).start;
                    let mut head = input.set_out(Span::new(stmt.span.start, end));
                    if let (None, Some(Type::Fn(function))) = (ret, ty)
                        && function.ret != Type::Unit
                        && !function.ret.is_error()
                    {
                        head.push_str(&format!(" -> {}", function.ret));
                    }
                    return Some(head);
                }
                StmtKind::Type { .. } | StmtKind::Import { .. } => {
                    return Some(input.set_out(stmt.span));
                }
                StmtKind::Let { value, .. } if input.is_literal(*value) => {
                    literal = format!(" = {}", input.written(input.ast.span(*value)));
                }
                StmtKind::Let { .. } | StmtKind::Expr(_) => {}
            }
        }
        let written = || declared.and_then(Declared::written_type);
        let ty = ty.map(Type::to_string).or_else(written)?;
        Some(format!("{}: {ty}{literal}", Name(&self.name)))
    }

    /// What the comment right above its declaration says.
    pub fn comment(&self) -> Option<String> {
        self.declared.as_ref().and_then(Declared::comment)
    }

    /// How it is called, if it is a function or a variable that holds one: the text before the
    /// parameters, each parameter, and the text after them.
    pub fn call(&self) -> Option<(String, Vec<String>, String)> {
        let returns = |ty: &Type| match ty {
            Type::Unit | Type::Error => ")".to_string(),
            ty => format!(") -> {ty}"),
        };
        let name = Name(&self.name);
        let function = match &self.ty {
            Some(Type::Fn(function)) => Some(function),
            _ => None,
        };
        if let Some(declared) = &self.declared
            && let Some(stmt) = declared.stmt()
            && let StmtKind::Fn {
                type_params,
                params,
                ret,
                ..
            } = &stmt.kind
        {
            let input = &declared.input;
            let ast = &input.ast;
            let params = params.iter().map(|param| {
                let end = param.default.map_or(param.ty.span, |value| ast.span(value));
                input.written(param.name.span.to(end))
            });
            let types = type_params.iter().map(|name| input.written(name.span));
            let types = types.collect::<Vec<_>>().join(", ");
            let types = match types.is_empty() {
                true => String::new(),
                false => format!("<{types}>"),
            };
            let after = match (ret, function) {
                (Some(ret), _) => format!(") -> {}", input.written(ret.span)),
                (None, Some(function)) => returns(&function.ret),
                (None, None) => ")".to_string(),
            };
            return Some((format!("{name}{types}("), params.collect(), after));
        }
        let function = function?;
        let params = function.params.iter().map(|param| match &*param.text {
            "" => param.ty.to_string(),
            text => format!("{}: {}", Name(text), param.ty),
        });
        Some((format!("{name}("), params.collect(), returns(&function.ret)))
    }
}

impl Input {
    /// The text at `span`, its lines set in from the first one as they are.
    fn set_out(&self, span: Span) -> String {
        let text = self.text[span.start as usize..span.end as usize].trim_end();
        let (_, line) = self.line(span);
        let indent = line.len() - line.trim_start().len();
        let lines = text.lines().map(|line| {
            let blank = line.len() - line.trim_start().len();
            line[blank.min(indent)..].trim_end()
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    /// Whether `value` is a number, a short string, or the like.
    fn is_literal(&self, value: ExprId) -> bool {
        const SHORT: u32 = 60;
        let span = self.ast.span(value);
        let value = match self.ast.expr(value) {
            ast::Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => self.ast.expr(*operand),
            value => value,
        };
        let literal = matches!(
            value,
            ast::Expr::Int(_)
                | ast::Expr::Float(_)
                | ast::Expr::Decimal(_)
                | ast::Expr::Str(_)
                | ast::Expr::Bool(_)
                | ast::Expr::Date(_)
                | ast::Expr::DateTime(_)
        );
        literal && span.end - span.start <= SHORT
    }

    /// The comment on the lines right above the one on which the declaration of the name at
    /// `span` begins, without its slashes.
    fn comment_above(&self, span: Span) -> Option<String> {
        let start_of_line = |at: usize| self.text[..at].rfind('\n').map_or(0, |end| end + 1);
        let mut line = start_of_line(span.start as usize);
        let before = self.text[line..span.start as usize].trim();
        if !matches!(before, "" | "fn" | "let" | "type") {
            return None;
        }
        let mut said = Vec::new();
        while line > 0 {
            let above = start_of_line(line - 1);
            let written = &self.text[above..line - 1];
            let text = written.trim_start();
            // In a string of several lines, one can look like a comment.
            let at = (above + written.len() - text.len()) as u32;
            let comments = &self.comments;
            if comments
                .binary_search_by_key(&at, |comment| comment.start)
                .is_err()
            {
                break;
            }
            let text = text.trim_start_matches('/');
            said.push(text.strip_prefix(' ').unwrap_or(text).trim_end());
            line = above;
        }
        said.reverse();
        let said = said.join("\n");
        (!said.trim().is_empty()).then_some(said)
    }
}

impl Checker {
    /// What there is to know about each expression and each name of `input`, a program that has
    /// the `errors` already. The checker is left exactly as it was.
    pub fn index(
        &mut self,
        input: &Arc<Input>,
        interner: &mut Interner,
        modules: Modules,
        mut errors: Vec<Diagnostic>,
    ) -> Index {
        let saved = self.mark();
        let mut cx = Cx::new(self, input, interner);
        cx.modules = modules;
        cx.value_used = false;
        cx.uses = Some(Vec::new());
        cx.module();
        errors.append(&mut cx.diags);
        errors.sort_by_key(|error| error.span.start);
        let mut noted = cx.uses.take().unwrap_or_default();
        let types = std::mem::take(&mut cx.types);
        // What is checked twice is noted twice.
        noted.sort_by_key(|noted| noted.name.span.start);
        noted.dedup_by_key(|noted| noted.name.span);
        let passes = errors.is_empty();
        let uses = noted.into_iter().map(|noted| cx.known(noted, passes));
        let mut uses: Vec<Use> = uses.collect();
        let arguments = cx.named_arguments(&uses);
        uses.extend(arguments);
        uses.sort_by_key(|name| name.span.start);
        self.rewind(saved);
        Index {
            input: input.clone(),
            errors,
            types,
            uses,
        }
    }

    /// What `path` stands for at the top of the session, as in `total` or `shop.total`.
    pub fn look_up(&self, path: &str, interner: &mut Interner) -> Option<Use> {
        let (module, name) = match path.split_once('.') {
            Some((module, name)) => (Some(interner.intern(module)), name),
            None => (None, path),
        };
        let symbol = interner.intern(name);
        let scope = match module {
            Some(module) => self.scope.module(module)?.1,
            None => &self.scope,
        };
        let value = scope.values.get(symbol);
        let value = value.map(|entry| (entry.site, entry.is.meaning()));
        let ty = || {
            let entry = scope.types.get(symbol)?;
            Some((entry.site, Meaning::Type(entry.is.clone())))
        };
        let (site, meaning) = value.or_else(ty)?;
        let input = self.sources.get(site.source as usize)?.clone();
        let (kind, ty) = self.kind_and_type(meaning);
        Some(Use {
            span: site.span,
            name: name.into(),
            kind,
            ty,
            declared: Some(Declared {
                input,
                span: site.span,
            }),
            sure: true,
        })
    }

    fn kind_and_type(&self, meaning: Meaning) -> (NameKind, Option<Type>) {
        let (kind, ty) = match meaning {
            Meaning::Column(ty) => (NameKind::Column, ty),
            Meaning::Value(ty) => (NameKind::Variable, ty),
            Meaning::Function(id) => (NameKind::Function, self.function_type(id)),
            Meaning::Unnumbered(ty) => (NameKind::Function, ty),
            Meaning::Type(ty) => (NameKind::Type, ty),
            Meaning::Module => (NameKind::Module, Type::Error),
        };
        (kind, Some(ty).filter(|ty| !ty.is_error()))
    }
}

impl Top {
    pub(crate) fn meaning(&self) -> Meaning {
        match self {
            Top::Global(_, ty) => Meaning::Value(ty.clone()),
            Top::Function(id) => Meaning::Function(*id),
            // It has a type for each call.
            Top::Generic(_) => Meaning::Unnumbered(Type::Error),
            Top::Module(_) => Meaning::Module,
        }
    }
}

impl Cx<'_> {
    /// What a name that was noted stands for, now that everything is known about the module,
    /// and also whether it `passes`.
    fn known(&self, noted: Noted, passes: bool) -> Use {
        // If it does, no table there has a column with the name of such a variable.
        let alone = match &noted.meaning {
            Meaning::Value(ty) => passes && !ty.is_error() && excludes_column(ty),
            _ => false,
        };
        let (kind, ty) = self.checker.kind_and_type(noted.meaning);
        let declared = noted.site.map(|site| Declared {
            input: self.input_of(site).clone(),
            span: site.span,
        });
        Use {
            span: noted.name.span,
            name: self.text(noted.name.name),
            kind,
            ty,
            declared,
            sure: noted.sure || alone,
        }
    }

    /// What the comment above a declaration says.
    pub(crate) fn comment_at(&self, site: Site) -> Option<String> {
        self.input_of(site).comment_above(site.span)
    }

    fn input_of(&self, site: Site) -> &Arc<Input> {
        match site.source == self.source {
            // The module at hand has not joined the session.
            true => self.input,
            false => &self.checker.sources[site.source as usize],
        }
    }

    /// Where something is declared that stands at `span` of the module at hand.
    pub(crate) fn here(&self, span: Span) -> Site {
        Site {
            source: self.source,
            span,
        }
    }

    /// Notes what `name` stands for where it is written, if that is asked for.
    pub(crate) fn note(&mut self, name: Ident, site: Option<Site>, meaning: Meaning) {
        self.note_as(name, site, meaning, true);
    }

    fn note_as(&mut self, name: Ident, site: Option<Site>, meaning: Meaning, sure: bool) {
        if let Some(uses) = &mut self.uses {
            uses.push(Noted {
                name,
                site,
                meaning,
                sure,
            });
        }
    }

    /// Has the notes from the number `first` on do without the functions from the number
    /// `function` on, which are about to be forgotten.
    pub(crate) fn note_types(&mut self, first: usize, function: u32) {
        for noted in self.uses.iter_mut().flat_map(|uses| &mut uses[first..]) {
            if let Meaning::Function(id) = noted.meaning
                && id >= function
            {
                noted.meaning = Meaning::Unnumbered(self.checker.function_type(id));
            }
        }
    }

    /// Notes that `name` is declared where it stands.
    pub(crate) fn note_declared(&mut self, name: Ident, meaning: impl FnOnce() -> Meaning) {
        if self.uses.is_some() {
            self.note(name, Some(self.here(name.span)), meaning());
        }
    }

    /// Notes what `name`, which is written at `span` as an expression, stands for.
    pub(crate) fn note_name(&mut self, span: Span, name: Symbol) {
        if self.uses.is_some() {
            let column = match self.is_lost(name) {
                true => Some(Type::Error),
                false => self.column(name).map(|column| Type::from_col(column.ty)),
            };
            let guessed = self.columns.last().and_then(|scope| scope.guessed);
            self.note_in_reach(span, name, column, guessed);
        }
    }

    /// The same for a function where it is called. No column is meant there, whatever its name.
    pub(crate) fn note_function(&mut self, span: Span, name: Symbol) {
        if self.uses.is_some() {
            self.note_in_reach(span, name, None, None);
        }
    }

    /// `column` is the type of the column that has the name here. In the expression `guessed`
    /// there can be one that is not known.
    fn note_in_reach(
        &mut self,
        span: Span,
        name: Symbol,
        column: Option<Type>,
        guessed: Option<Span>,
    ) {
        let mut found = None;
        let mut sure = guessed.is_none();
        for frame in self.frames.iter().rev() {
            let mut locals = frame
                .scopes
                .iter()
                .rev()
                .flat_map(|scope| scope.iter().rev());
            if let Some(local) = locals.find(|local| local.name == name) {
                // The name that a pattern gives to a column can be its own.
                let given =
                    matches!(&local.read, ExprKind::Column(read) if *read == self.text(name));
                if column.is_none() || given || local.ty.is_error() {
                    let site = Some(self.here(local.span));
                    found = Some((site, Meaning::Value(local.ty.clone())));
                    sure |= guessed.is_some_and(|within| within.start <= local.span.start);
                }
                break;
            }
            if let Some((this, id)) = frame.this.filter(|(this, _)| this.name == name) {
                found = Some((Some(self.here(this.span)), Meaning::Function(id)));
                break;
            }
        }
        if let (None, Some(column)) = (&found, column) {
            found = Some((None, Meaning::Column(column)));
        }
        let found = found.or_else(|| {
            let entry = self.checker.scope.values.get(name)?;
            Some((Some(entry.site), entry.is.meaning()))
        });
        if let Some((site, meaning)) = found {
            self.note_as(Ident { name, span }, site, meaning, sure);
        }
    }

    /// Notes that `name`, which is written at `span` before a `.`, stands for an imported file.
    /// A column can have that name too.
    pub(crate) fn note_module(&mut self, span: Span, name: Symbol) {
        let entry = self.checker.scope.values.get(name);
        let site = entry.map(|entry| entry.site);
        self.note(Ident { name, span }, site, Meaning::Module);
    }

    /// The names before the arguments of calls that `uses` do not have yet: those of the
    /// parameters of a function that is declared in a block, or is the value of a variable. All
    /// that a call knows of it is the type.
    fn named_arguments(&self, uses: &[Use]) -> Vec<Use> {
        let at = |span: Span| {
            let at = uses.binary_search_by_key(&span.start, |name| name.span.start);
            at.ok().map(|at| &uses[at])
        };
        let ast = &self.input.ast;
        let mut found = Vec::new();
        for id in ast.expr_ids() {
            let ast::Expr::Call { callee, args, .. } = ast.expr(id) else {
                continue;
            };
            let names = args.iter().filter_map(|arg| arg.name);
            for name in names.filter(|name| at(name.span).is_none()) {
                let callee = match ast.expr(*callee) {
                    // `shop.total(...)`, a function of a file.
                    ast::Expr::Field { name, .. } => at(name.span),
                    _ => at(ast.span(*callee)),
                };
                let function = callee.and_then(|callee| callee.declared.as_ref());
                if let Some(parameter) = function.and_then(|it| it.parameter(name.name)) {
                    let own = Arc::ptr_eq(&parameter.input, self.input);
                    let known = at(parameter.span).filter(|_| own);
                    found.push(Use {
                        span: name.span,
                        name: self.text(name.name),
                        kind: NameKind::Variable,
                        ty: known.and_then(|known| known.ty.clone()),
                        declared: Some(parameter),
                        sure: true,
                    });
                }
            }
        }
        found
    }

    /// Notes which parameter of the function `id` the name before an argument is that of.
    pub(crate) fn note_parameter(&mut self, name: Ident, id: u32, index: usize) {
        if self.uses.is_some() {
            let (site, ty) = self.checker.parameter(id, index);
            self.note(name, Some(site), Meaning::Value(ty));
        }
    }

    /// Notes the columns that a call names, as in `derive(total = price * qty)`, where `ty` is
    /// the type of what it gives.
    pub(crate) fn note_new_columns(&mut self, call: &Call, ty: &Type) {
        let (schema, keys): (&Schema, _) = match ty {
            Type::Table(schema) => (schema, &[][..]),
            Type::Grouped(grouped) => (&grouped.input, &grouped.keys[..]),
            _ => return,
        };
        if self.uses.is_none() {
            return;
        }
        let names = call.args.iter().filter_map(|arg| arg.name);
        let mut found = Vec::new();
        for name in names {
            let text = self.text(name.name);
            let key = keys.iter().find(|key| key.name == text);
            if let Some(field) = key.or(schema.field(&text)) {
                found.push((name, Type::from_col(field.ty)));
            }
        }
        for (name, ty) in found {
            self.note(name, None, Meaning::Column(ty));
        }
    }
}
