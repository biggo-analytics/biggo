//! Functions with names for types, as in `fn first<T>(xs: list<T>) -> T?`. A call decides what
//! `T` is, and the body is checked for it: each set of types that the program uses makes a
//! function of its own, an instance. So the body can do whatever its types allow. On a table it
//! can name a column that all the tables have that it is called with.
//!
//! The declaration is checked too, with a type for `T` that nothing is known of. That finds the
//! mistakes that have nothing to do with `T`, also in a function that is never called.

use std::fmt::{self, Write};
use std::sync::Arc;

use biggo_syntax::ast::{self, ExprId, Ident, Param, StmtKind, TypeExpr, TypeKind};
use biggo_syntax::{Diagnostic, Span};

use crate::check::{Call, Cx, FnHint, Input, Place, Signature, Top, is_builtin_type, unify};
use crate::hir::{Callee, Expr, ExprKind};
use crate::modules::Namespace;
use crate::ty::Type;
use crate::uses::Meaning;

/// How deep functions may be checked for the sake of one another: `f` with an int, for which it
/// calls itself with a list of ints, for which it calls itself with a list of those.
const DEEPEST: u32 = 64;

/// How deep in an expression a call may stand whose function has still to be checked. The
/// longest chain that the parser lets through is not as deep. The stack holds twice as much.
const LEVELS: u32 = 11_000;

/// How many functions a module may make of those with names for types.
const MOST: usize = 10_000;

/// How many of the calls that lead to a mistake are shown.
const SHOWN: usize = 4;

/// How long a type, and a line of a program, are shown.
const TYPE_WIDTH: usize = 80;
const LINE_WIDTH: usize = 100;

/// A function with names for types.
pub(crate) struct Generic {
    /// The source text that declares it, with which statement, and the number of the text.
    input: Arc<Input>,
    stmt: usize,
    source: u32,
    /// What its declaration says, with types that nothing is known of for its names. It is
    /// taken to check the declaration.
    declared: Option<Signature>,
    /// The names that its body can use, once the checker has come to it.
    scope: Option<Arc<Namespace>>,
    /// Whether its declaration has a mistake, whatever it is called with. It is reported there.
    broken: bool,
    instances: Vec<Instance>,
}

impl Generic {
    /// Forgets what it is for the functions from the number `first` on.
    pub(crate) fn forget(&mut self, first: u32) {
        self.instances.retain(|one| one.function < first);
    }

    /// Its type, as the declaration has it.
    pub(crate) fn written(&self) -> String {
        let declared = declaration(&self.input, self.stmt);
        let params = declared.params.iter();
        let params = params.map(|param| self.input.written(param.name.span.to(param.ty.span)));
        let params = params.collect::<Vec<_>>().join(", ");
        let ret = declared.ret.map(|ret| self.input.written(ret.span));
        let ret = ret.unwrap_or("?".to_string());
        format!("fn({params}) -> {ret}")
    }
}

/// The function that a generic one is for certain types.
struct Instance {
    types: Vec<Type>,
    function: u32,
    state: State,
}

enum State {
    /// Its body can be used, or is being checked.
    Known,
    /// It is called, at this place of the module, above the declaration of the function. Its
    /// body is checked there.
    Waits(Span),
    Failed(Failure),
}

/// What is wrong with a function for certain types, and which places lead there.
#[derive(Clone)]
struct Failure {
    message: String,
    notes: Vec<String>,
}

/// What the parts of a declaration are called here.
struct Declaration<'d> {
    name: Ident,
    names: &'d [Ident],
    params: &'d [Param],
    ret: Option<&'d TypeExpr>,
    body: ExprId,
}

impl Declaration<'_> {
    /// What the parameters are called.
    fn takes(&self) -> Vec<Ident> {
        self.params.iter().map(|param| param.name).collect()
    }
}

fn declaration(input: &Input, stmt: usize) -> Declaration<'_> {
    let StmtKind::Fn {
        name,
        type_params,
        params,
        ret,
        body,
    } = &input.ast.stmts[stmt].kind
    else {
        unreachable!("only a function has names for types");
    };
    Declaration {
        name: *name,
        names: type_params,
        params,
        ret: ret.as_ref(),
        body: *body,
    }
}

/// What the arguments of a call say about the names for types of a function.
struct Findings<'f> {
    names: &'f [Ident],
    /// For each of the names, its type, and which parameter was the first to say so.
    found: Vec<Option<(Type, usize)>>,
}

/// Why an argument cannot be for its parameter, whatever the names stand for.
enum Misfit {
    /// It is not a list where one is wanted, and the like.
    Kind,
    /// It has another type for the name `name` than an argument before it.
    Name {
        name: usize,
        before: Type,
        /// The parameter that said so.
        first: usize,
        now: Type,
    },
}

impl Findings<'_> {
    fn new(names: &[Ident]) -> Findings<'_> {
        Findings {
            names,
            found: vec![None; names.len()],
        }
    }

    /// Compares `written`, the type of the parameter `param`, with the type of what it is given.
    fn learn(
        &mut self,
        cx: &Cx,
        written: &TypeExpr,
        given: &Type,
        param: usize,
    ) -> Result<(), Misfit> {
        // A value that can be null where that is not wanted has an error when the call is
        // checked.
        let plain = given.split_null().0;
        match (&written.kind, plain) {
            // What gives no value stands for any, and an error has been reported.
            (_, Type::Error | Type::Never) => Ok(()),
            (
                TypeKind::Named {
                    module: None,
                    name,
                    args,
                },
                _,
            ) => {
                if let Some(index) = self.names.iter().position(|own| own.name == name.name) {
                    return self.note(index, given, param);
                }
                match (&*cx.text(name.name), &args[..], plain) {
                    // An empty list has no type of its own for its items, and `{}` can be a map.
                    ("list", [_], Type::List(given)) if **given == Type::Null => Ok(()),
                    ("map", _, Type::Unit) => Ok(()),
                    ("list", [item], Type::List(given)) => self.learn(cx, item, given, param),
                    ("map", [key, value], Type::Map(given_key, given_value)) => {
                        self.learn(cx, key, given_key, param)?;
                        self.learn(cx, value, given_value, param)
                    }
                    ("table", [row], Type::Table(schema)) => {
                        self.learn(cx, row, &Type::row_of(schema), param)
                    }
                    // What there is to say of a type without names is said later.
                    (_, args, _) if !args.iter().any(|arg| self.is_named_in(arg)) => Ok(()),
                    _ => Err(Misfit::Kind),
                }
            }
            (TypeKind::Nullable(_), Type::Null) => Ok(()),
            (TypeKind::Nullable(inner), _) => self.learn(cx, inner, plain, param),
            (TypeKind::Record(fields), Type::Record(given)) => {
                for field in fields {
                    let name = cx.text(field.name.name);
                    match given.iter().find(|(other, _)| *other == name) {
                        Some((_, given)) => self.learn(cx, &field.ty, given, param)?,
                        None if self.is_named_in(&field.ty) => return Err(Misfit::Kind),
                        None => {}
                    }
                }
                Ok(())
            }
            (TypeKind::Fn { params, ret }, Type::Fn(given)) => {
                for (written, given) in params.iter().zip(&given.params) {
                    self.learn(cx, written, &given.ty, param)?;
                }
                match ret {
                    Some(ret) => self.learn(cx, ret, &given.ret, param),
                    None => Ok(()),
                }
            }
            _ if self.is_named_in(written) => Err(Misfit::Kind),
            _ => Ok(()),
        }
    }

    /// Whether one of the names stands in a type.
    fn is_named_in(&self, written: &TypeExpr) -> bool {
        match &written.kind {
            TypeKind::Named { module, name, args } => {
                let named = module.is_none() && self.names.iter().any(|own| own.name == name.name);
                named || args.iter().any(|arg| self.is_named_in(arg))
            }
            TypeKind::Record(fields) => fields.iter().any(|field| self.is_named_in(&field.ty)),
            TypeKind::Nullable(inner) => self.is_named_in(inner),
            TypeKind::Fn { params, ret } => {
                let mut parts = params.iter().chain(ret.as_deref());
                parts.any(|part| self.is_named_in(part))
            }
        }
    }

    /// Notes that a name stands for `given`, or for a type that has room for this and for what
    /// was found before.
    fn note(&mut self, name: usize, given: &Type, param: usize) -> Result<(), Misfit> {
        let (ty, first) = match self.found[name].take() {
            None => (given.clone(), param),
            Some((before, first)) => match unify(&before, given) {
                Some(both) => (both, first),
                None => {
                    let now = given.clone();
                    return Err(Misfit::Name {
                        name,
                        before,
                        first,
                        now,
                    });
                }
            },
        };
        self.found[name] = Some((ty, first));
        Ok(())
    }

    /// The type of each name, as far as it is known. A `null` does not say whose null it is.
    fn types(&self) -> impl Iterator<Item = Option<Type>> {
        self.found.iter().map(|found| match found {
            Some((ty, _)) if *ty != Type::Null => Some(ty.clone()),
            _ => None,
        })
    }
}

/// Text that is given up where it gets too long, so that a type as large as a page, or larger
/// than the memory, is not written out before it is cut.
struct Cut {
    text: String,
    left: usize,
}

impl Write for Cut {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        for c in part.chars() {
            self.left = self.left.checked_sub(1).ok_or(fmt::Error)?;
            self.text.push(c);
        }
        Ok(())
    }
}

fn cut(value: impl fmt::Display, width: usize) -> String {
    let mut cut = Cut {
        text: String::new(),
        left: width,
    };
    match write!(cut, "{value}") {
        Ok(()) => cut.text,
        Err(_) => format!("{}...", cut.text.trim_end()),
    }
}

impl Cx<'_> {
    /// Declares the function with names for types that is the statement `stmt` of the module.
    /// What stands before its body is checked now.
    pub(crate) fn declare_generic(&mut self, stmt: usize) -> u32 {
        let input = self.input.clone();
        let declared = declaration(&input, stmt);
        let errors = self.error_count();
        self.check_function_name(declared.name);
        self.check_type_names(declared.names);
        let signature = self.with_unknown(declared.names, |cx| {
            cx.signature(declared.name, declared.params, declared.ret)
        });
        let broken = self.error_count() > errors;
        let generics = &mut self.checker.generics;
        generics.push(Generic {
            input: input.clone(),
            stmt,
            source: self.source,
            declared: Some(signature),
            scope: None,
            broken,
            instances: Vec::new(),
        });
        generics.len() as u32 - 1
    }

    fn check_type_names(&mut self, names: &[Ident]) {
        for (index, name) in names.iter().enumerate() {
            let text = self.text(name.name);
            let twice = names[..index].iter().any(|other| other.name == name.name);
            let known = is_builtin_type(&text) || self.checker.scope.types.get(name.name).is_some();
            let message = match (twice, known) {
                (true, _) => format!("`{text}` is declared twice"),
                (false, true) => format!(
                    "`{text}` is a type already; between `<` and `>` stand new names, such as \
                     `T`, for types that a call decides on"
                ),
                (false, false) => continue,
            };
            self.error(name.span, message);
        }
    }

    /// Runs `check` where `names` stand for types that nothing is known of.
    pub(crate) fn with_unknown<R>(
        &mut self,
        names: &[Ident],
        check: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let before = self.checker.scope.types.len();
        for name in names {
            self.note_declared(*name, || Meaning::Type(Type::Error));
            self.declare_type(*name, Type::Error);
        }
        let result = check(self);
        self.checker.scope.types.truncate(before);
        result
    }

    /// Checks the body of a function that `declare_generic` has declared, when the checker
    /// comes to it, and then the instances that calls above it wait for.
    pub(crate) fn generic_body(&mut self, id: u32) {
        let generic = &mut self.checker.generics[id as usize];
        let signature = generic.declared.take();
        let signature = signature.expect("the checker comes to a statement once");
        let (input, stmt) = (generic.input.clone(), generic.stmt);
        let declared = declaration(&input, stmt);
        let errors = self.error_count();
        let mark = self.checker.mark();
        let function = self.checker.function_count() as u32;
        let noted = self.uses.as_ref().map_or(0, Vec::len);
        self.with_unknown(declared.names, |cx| {
            let function = cx.add_function(signature);
            cx.function_body(function, &declared.takes(), declared.body, None);
        });
        // This one is no function that the program has: its types are not known.
        self.note_types(noted, function);
        self.checker.rewind(mark);
        self.functions
            .truncate(self.checker.function_count() - self.first_function as usize);

        let broken = self.error_count() > errors;
        let scope = self.scope_so_far();
        let generic = &mut self.checker.generics[id as usize];
        generic.scope = Some(scope);
        generic.broken |= broken;
        if generic.broken {
            return;
        }
        for index in 0..generic.instances.len() {
            let instance = &self.checker.generics[id as usize].instances[index];
            if let State::Waits(at) = instance.state {
                self.check_instance(id, index, at);
            }
        }
    }

    /// The names that are in reach at the top of the module, for what is checked later.
    fn scope_so_far(&mut self) -> Arc<Namespace> {
        let scope = &self.checker.scope;
        // While a module is checked, names are only added.
        let same = |known: &Arc<Namespace>| {
            known.values.len() == scope.values.len() && known.types.len() == scope.types.len()
        };
        if let Some(known) = self.scope_known.clone().filter(same) {
            return known;
        }
        let known = Arc::new(scope.clone());
        self.scope_known = Some(known.clone());
        known
    }

    /// The function with names for types that the expression `id` names, as in `first` or
    /// `lists.first`, and what it is called there.
    pub(crate) fn generic_at(&self, id: ExprId) -> Option<(u32, Arc<str>)> {
        match self.ast.expr(id) {
            ast::Expr::Name(name) => match self.top_named(*name)? {
                Top::Generic(id) => Some((*id, self.text(*name))),
                _ => None,
            },
            ast::Expr::Field { base, name } => {
                let ast::Expr::Name(module) = self.ast.expr(*base) else {
                    return None;
                };
                match self.module_named(*module)?.value(name.name)? {
                    Top::Generic(id) => Some((*id, self.member_text(*module, name.name))),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Notes what an editor can offer in place of a name of such a function, which `id` is.
    pub(crate) fn note_generic(&mut self, id: ExprId, place: Place) {
        match self.ast.expr(id) {
            ast::Expr::Field { base, name } => {
                let at = self.ast.span(*base);
                self.note_reach(at, Place::Expr);
                if let ast::Expr::Name(module) = self.ast.expr(*base)
                    && let Some(names) = self.module_named(*module)
                {
                    self.note_module(at, *module);
                    self.offer_member(&names, *name);
                }
            }
            ast::Expr::Name(name) => {
                self.note_reach(self.ast.span(id), place);
                self.note_function(self.ast.span(id), *name);
            }
            _ => {}
        }
    }

    /// Reports that `name`, a function with names for types, stands where a value has to.
    pub(crate) fn generic_as_value(&mut self, span: Span, name: &str) -> Expr {
        let message = format!(
            "`{name}` is a function for values of many types, and nothing here says which; to \
             pass it along, wrap it in one that does, as in `fn(x: int) {{ {name}(x) }}`"
        );
        self.error(span, message)
    }

    /// Checks the name, at `span`, of the function `id`, which has names for types, where a
    /// function is wanted of which `hint` tells the types.
    pub(crate) fn generic_value(&mut self, span: Span, id: u32, name: &str, hint: &FnHint) -> Expr {
        let generic = &self.checker.generics[id as usize];
        let (input, stmt) = (generic.input.clone(), generic.stmt);
        let declared = declaration(&input, stmt);
        if !self.takes_as_many(span, declared.params.len(), hint) {
            return Expr::error(span);
        }
        let mut findings = Findings::new(declared.names);
        let mut wanted = Vec::new();
        for (param, ty) in declared.params.iter().zip(&hint.params) {
            wanted.extend(ty.as_ref().map(|ty| (&param.ty, ty)));
        }
        wanted.extend(declared.ret.zip(hint.ret.as_ref()));
        if wanted.iter().any(|(_, ty)| ty.is_error()) {
            return Expr::error(span);
        }
        let mut wanted = wanted.into_iter().enumerate();
        if wanted.any(|(index, (written, ty))| findings.learn(self, written, ty, index).is_err()) {
            let known = hint.params.iter().map(|ty| match ty {
                Some(ty) => cut(ty, TYPE_WIDTH),
                None => "...".to_string(),
            });
            let known = known.collect::<Vec<_>>().join(", ");
            let ret = hint.ret.as_ref().map_or(String::new(), |ret| {
                format!(" and returns {}", cut(ret, TYPE_WIDTH))
            });
            let message = format!(
                "a function that takes ({known}){ret} is needed here, and `{name}` is {}",
                self.checker.generics[id as usize].written()
            );
            return self.error(span, message);
        }
        let types: Option<Vec<Type>> = findings.types().collect();
        let Some(types) = types else {
            return self.generic_as_value(span, name);
        };
        let Some(function) = self.instance(id, types, span) else {
            return Expr::error(span);
        };
        let ty = self.signature_type(function, Some(span));
        Expr::new(ExprKind::Function(function), ty, span)
    }

    /// Checks a call of the function `id`, which has names for types. `at` is where the
    /// function is named.
    pub(crate) fn generic_call(&mut self, id: u32, at: Span, call: &Call) -> Expr {
        let generic = &self.checker.generics[id as usize];
        let (input, stmt) = (generic.input.clone(), generic.stmt);
        let declared = declaration(&input, stmt);
        let mut checked: Vec<Option<Expr>> = call.args.iter().map(|_| None).collect();
        let function = if generic.scope.is_none() && declared.ret.is_none() {
            // The checker has not come to the end of its body yet.
            self.unknown_return(call.name, at);
            None
        } else {
            let types = self.types_for(id, &input, &declared, at, call, &mut checked);
            types.and_then(|types| self.instance(id, types, at))
        };
        let ty = function.map(|function| self.signature_type(function, Some(at)));
        let (Some(function), Some(Type::Fn(ty))) = (function, ty) else {
            // The other arguments can have errors of their own.
            for (arg, _) in call
                .args
                .iter()
                .zip(checked)
                .filter(|(_, done)| done.is_none())
            {
                self.by_itself(arg.value);
            }
            return Expr::error(call.span);
        };
        let call = Call {
            type_args: &[],
            ..*call
        };
        self.call_function(Callee::Function(function), &ty, &call, checked)
    }

    /// The types that a call has for the names of the function `id`: those that it writes, or
    /// else those that its arguments have, which are `checked` on the way. `None` after an
    /// error.
    fn types_for(
        &mut self,
        id: u32,
        input: &Input,
        declared: &Declaration,
        at: Span,
        call: &Call,
        checked: &mut [Option<Expr>],
    ) -> Option<Vec<Type>> {
        let (names, params) = (declared.names, declared.params);
        if let Some(first) = call.type_args.first() {
            let types = call.type_args.iter().map(|ty| self.resolve_type(ty));
            let types: Vec<Type> = types.collect();
            if types.len() != names.len() {
                let written = names.iter().map(|name| self.text(name.name).to_string());
                let written = written.collect::<Vec<_>>().join(", ");
                let message = match names.len() {
                    1 => format!("`{}<{written}>` takes one type", call.name),
                    count => format!("`{}<{written}>` takes {count} types", call.name),
                };
                self.error(first.span, message);
                return None;
            }
            return (!types.iter().any(Type::is_error)).then_some(types);
        }

        let takes = params.iter().map(|param| param.name.name);
        let takes: Vec<_> = takes.map(|name| (name, self.text(name))).collect();
        let targets = self.targets(&takes, call);
        let targets: Vec<usize> = targets.into_iter().collect::<Option<_>>()?;
        let mut left_out = (0..params.len()).filter(|index| !targets.contains(index));
        if let Some(index) = left_out.find(|index| params[*index].default.is_none()) {
            self.missing_argument(&format!("`{}`", takes[index].1), call);
            return None;
        }

        let mut findings = Findings::new(names);
        let mut failed = false;
        // The other arguments say what the parameters of a function are that is written here.
        for functions in [false, true] {
            for (index, arg) in call.args.iter().enumerate() {
                let target = targets[index];
                let written = &params[target].ty;
                if matches!(written.kind, TypeKind::Fn { .. }) != functions {
                    continue;
                }
                let hint = functions.then(|| self.hint_of(id, written, &findings, failed));
                let errors = self.error_count();
                let value = self.expr_hinted(arg.value, hint);
                // A function that is written here has a type though its body has an error.
                failed |= value.ty.is_error() || self.error_count() > errors;
                let misfit = findings.learn(self, written, &value.ty, target).err();
                if let Some(misfit) = misfit.filter(|_| !failed) {
                    let message = match misfit {
                        Misfit::Kind => format!(
                            "`{}` expects {} for `{}`, found {}",
                            call.name,
                            input.written(written.span),
                            takes[target].1,
                            value.ty,
                        ),
                        Misfit::Name {
                            name,
                            before,
                            first,
                            now,
                        } => format!(
                            "`{}` is one type in a call of `{}`, but `{}` makes it {}, and `{}` \
                             {}",
                            self.text(names[name].name),
                            call.name,
                            takes[first].1,
                            cut(before, TYPE_WIDTH),
                            takes[target].1,
                            cut(now, TYPE_WIDTH),
                        ),
                    };
                    self.error(value.span, message);
                    failed = true;
                }
                checked[index] = Some(value);
            }
        }
        if failed {
            return None;
        }
        let types: Option<Vec<Type>> = findings.types().collect();
        if types.is_none() {
            let unknown = findings.types().position(|ty| ty.is_none());
            let unknown = self.text(names[unknown.unwrap_or(0)].name);
            // What is known already, and an example for the rest.
            let example = findings
                .types()
                .map(|ty| cut(ty.unwrap_or(Type::Int), TYPE_WIDTH));
            let example = example.collect::<Vec<_>>().join(", ");
            let message = format!(
                "cannot tell what `{unknown}` is here; write it, as in `{}<{example}>(...)`",
                call.name
            );
            self.error(at, message);
        }
        types
    }

    /// What `written`, the type of a parameter of the function `id` that is a function itself,
    /// says about it. After an error, what is still unknown is not reported again.
    fn hint_of(
        &mut self,
        id: u32,
        written: &TypeExpr,
        findings: &Findings,
        failed: bool,
    ) -> FnHint {
        let types: Vec<Type> = findings
            .types()
            .map(|ty| ty.unwrap_or(Type::Error))
            .collect();
        let TypeKind::Fn { params, ret } = &written.kind else {
            unreachable!("asked of functions only");
        };
        // What is wrong with these types is said of the function that is made for them.
        let mut resolved = (vec![Type::Error; params.len()], Type::Error);
        self.within(id, &types, |cx, _| {
            resolved = cx.resolve_parts(params, ret.as_deref());
        })
        .ok();
        let (params, ret) = resolved;
        let known = |ty: &Type| failed || !ty.is_error();
        FnHint {
            params: params
                .into_iter()
                .map(|ty| Some(ty).filter(known))
                .collect(),
            ret: Some(ret).filter(|ty| !ty.is_error()),
        }
    }

    /// The function that `id` is for `types`, which something at `at` needs. `None` after an
    /// error.
    fn instance(&mut self, id: u32, types: Vec<Type>, at: Span) -> Option<u32> {
        let generic = &self.checker.generics[id as usize];
        if generic.broken {
            return None;
        }
        let known = generic.instances.iter().position(|one| one.types == types);
        if let Some(index) = known {
            return self.usable(id, index, at);
        }
        let waits = generic.scope.is_none();
        if self.depth == DEEPEST {
            let message = format!(
                "more than {DEEPEST} functions need one another here, each for new types, which \
                 may never end"
            );
            self.error(at, message);
            return None;
        }
        if self.levels > LEVELS {
            let message = "this call stands too deep in an expression; `let` gives its value a \
                           name of its own";
            self.error(at, message);
            return None;
        }
        if self.made == MOST {
            let message = format!(
                "the functions with names for types are used here with more than {MOST} types"
            );
            self.error(at, message);
            return None;
        }
        self.made += 1;
        let index = generic.instances.len();
        let made = self.within(id, &types, |cx, declared| {
            let signature = cx.signature(declared.name, declared.params, declared.ret);
            let function = cx.add_function(signature);
            // It is known before its body is checked, which can call it.
            let state = match waits {
                true => State::Waits(at),
                false => State::Known,
            };
            cx.checker.generics[id as usize].instances.push(Instance {
                types: types.clone(),
                function,
                state,
            });
            if !waits && cx.error_count() == 0 {
                cx.function_body(function, &declared.takes(), declared.body, None);
            }
        });
        self.settle(id, index, at, made)
    }

    /// Checks the body of an instance that something at `at` waits for.
    fn check_instance(&mut self, id: u32, index: usize, at: Span) {
        let instance = &mut self.checker.generics[id as usize].instances[index];
        instance.state = State::Known;
        let (types, function) = (instance.types.clone(), instance.function);
        let made = self.within(id, &types, |cx, declared| {
            cx.function_body(function, &declared.takes(), declared.body, None);
        });
        self.settle(id, index, at, made);
    }

    /// Notes what came of checking an instance.
    fn settle(
        &mut self,
        id: u32,
        index: usize,
        at: Span,
        made: Result<(), Failure>,
    ) -> Option<u32> {
        if let Err(failure) = made {
            let instance = &mut self.checker.generics[id as usize].instances[index];
            instance.state = State::Failed(failure);
        }
        self.usable(id, index, at)
    }

    /// The function of an instance, unless it has a mistake, which is then reported at `at`.
    fn usable(&mut self, id: u32, index: usize, at: Span) -> Option<u32> {
        let generic = &self.checker.generics[id as usize];
        let instance = &generic.instances[index];
        let State::Failed(failure) = &instance.state else {
            return Some(instance.function);
        };
        let Failure { mut message, notes } = failure.clone();
        // Of functions that call one another, the one is named that the module calls itself.
        if self.depth == 0 {
            let declared = declaration(&generic.input, generic.stmt);
            let types = declared.names.iter().zip(&instance.types);
            let types = types
                .map(|(name, ty)| format!("`{}` = {}", self.text(name.name), cut(ty, TYPE_WIDTH)));
            message = format!(
                "`{}` cannot be used with {}: {message}",
                self.text(declared.name.name),
                types.collect::<Vec<_>>().join(", "),
            );
        }
        self.report(Diagnostic {
            span: at,
            message,
            notes,
        });
        None
    }

    /// Runs `check` where the function `id` is declared, with `types` for its names. An error is
    /// the first mistake that is found there.
    fn within<R>(
        &mut self,
        id: u32,
        types: &[Type],
        check: impl FnOnce(&mut Cx, &Declaration) -> R,
    ) -> Result<R, Failure> {
        let generic = &self.checker.generics[id as usize];
        let (input, stmt, source) = (generic.input.clone(), generic.stmt, generic.source);
        let scope = generic.scope.clone();
        let scope = scope.unwrap_or_else(|| self.scope_so_far());
        let declared = declaration(&input, stmt);
        self.checker.enter();
        self.checker.join(&scope);
        let mut cx = Cx::new(self.checker, &input, self.interner);
        cx.source = source;
        for (name, ty) in declared.names.iter().zip(types) {
            cx.declare_type(*name, ty.clone());
        }
        cx.first_function = self.first_function;
        cx.functions = std::mem::take(&mut self.functions);
        cx.made = self.made;
        cx.depth = self.depth + 1;
        cx.levels = self.levels;
        let result = check(&mut cx, &declared);
        let Cx {
            diags,
            functions,
            made,
            ..
        } = cx;
        self.functions = functions;
        self.made = made;
        self.checker.leave();
        let first = diags.into_iter().min_by_key(|diag| diag.span.start);
        let Some(Diagnostic {
            span,
            message,
            mut notes,
        }) = first
        else {
            return Ok(result);
        };
        if notes.len() < SHOWN {
            let name = self.text(declared.name.name);
            let (line, text) = input.line(span);
            let text = cut(text.trim(), LINE_WIDTH);
            let note = format!("in `{name}`, at {}:{line}: {text}", input.name);
            // A function that calls itself is led to by one place many times.
            if notes.last() != Some(&note) {
                notes.push(note);
            }
        }
        Err(Failure { message, notes })
    }
}
