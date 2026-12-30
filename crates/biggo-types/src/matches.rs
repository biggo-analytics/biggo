//! `match`, which becomes a chain of `if`s that try the arms in order.

use std::borrow::Cow;
use std::sync::Arc;

use biggo_plan::{Date, Name, ScalarFn};
use biggo_syntax::ast::{
    self, Ast, BinaryOp, ExprId, FieldPattern, MatchArm, Pattern, PatternKind,
};
use biggo_syntax::{Span, Symbol};

use crate::check::{Cx, FnHint, NameKind, Named, Place, Variable, unify};
use crate::cover::{Left, Numbers, Region};
use crate::hir::{Expr, ExprKind, Held};
use crate::names::instead;
use crate::ty::Type;

/// What the patterns of an arm have shown so far.
struct Arm<'m> {
    numbers: &'m Numbers,
    names: Vec<Bound>,
    /// The positions of the fields that lead to the part at hand.
    path: Vec<u32>,
}

/// A name in a pattern.
struct Bound {
    name: Symbol,
    span: Span,
    /// The part of the value that it stands for, and where that is.
    part: Expr,
    path: Vec<u32>,
    /// Whether it is the name of a field that stands alone.
    field: bool,
}

/// What a pattern asks for.
struct Tested {
    /// Is true for a value that matches, and never null. `None` if every value matches.
    test: Option<Expr>,
    /// The values that match.
    takes: Vec<Region>,
}

impl Cx<'_> {
    /// Checks a `match`. The functions among its values get their types from `hint`.
    pub(crate) fn match_expr(
        &mut self,
        span: Span,
        scrutinee: ExprId,
        arms: &[MatchArm],
        hint: Option<FnHint>,
    ) -> Expr {
        let ast = self.ast;
        let subject = self.expr(scrutinee);
        let mut failed = subject.ty.is_error();
        if !failed && !has_patterns(&subject.ty) {
            let message = format!("cannot match on a value of type {}", subject.ty);
            self.error(subject.span, message);
            failed = true;
        }
        let mut held = Vec::new();
        let subject = match failed {
            true => Expr::error(subject.span),
            false => self.parts_held(subject, &mut held),
        };

        let mut strings = Vec::new();
        for arm in arms {
            strings_in(ast, &arm.patterns, &mut strings);
        }
        let numbers = Numbers::new(strings);
        let mut left = Left::all(numbers.all(&subject.ty));
        // What the arm is called that takes everything, once there was one.
        let mut catch_all: Option<Arc<str>> = None;
        // The arms and their conditions, which the last one that a value can reach needs not.
        let mut checked: Vec<(Option<Expr>, Expr)> = Vec::with_capacity(arms.len());
        let mut unreached = Vec::new();
        for arm in arms {
            if let Some(name) = &catch_all {
                self.never_reached(arm.patterns[0].span, name, &subject.ty);
                failed = true;
            }
            let mut found = Arm {
                numbers: &numbers,
                names: Vec::new(),
                path: Vec::new(),
            };
            let all;
            let before = match catch_all {
                Some(_) => {
                    all = Left::all(numbers.all(&subject.ty));
                    &all
                }
                None => &left,
            };
            let mut tested = self.alternatives(&arm.patterns, &subject, before, &mut found);
            let errors = self.error_count();
            let scope = self.names_of(found.names, tested.as_ref(), before);
            if self.error_count() > errors {
                tested = None;
            }
            self.frame().scopes.push(scope);
            let guard = arm.guard.map(|guard| self.condition(guard));
            let body = self.expr_hinted(arm.body, hint.clone());
            self.frame().scopes.pop();
            failed |= body.ty.is_error();
            failed |= guard.as_ref().is_some_and(|guard| guard.ty.is_error());
            let Some(Tested { test, takes }) = tested else {
                failed = true;
                unreached.push(body);
                continue;
            };
            let done = left.is_empty();
            if guard.is_none() {
                left.remove(&takes);
                if test.is_none() {
                    left.clear();
                    catch_all = catch_all.or_else(|| self.catch_all(&arm.patterns));
                }
            }
            match done {
                true => unreached.push(body),
                false => {
                    let conds = [test, guard].into_iter().flatten().collect();
                    let cond = all_of(conds).filter(|_| !left.is_empty());
                    checked.push((cond, body));
                }
            }
        }
        if !failed && !left.is_empty() {
            let such = left.example(&numbers, &subject.ty);
            let such = such.map_or(String::new(), |value| format!(", such as `{value}`"));
            let message =
                format!("this `match` does not cover every value{such}; add a `_ => ...` arm");
            self.error(ast.span(scrutinee), message);
            failed = true;
        }
        if failed {
            return Expr::error(span);
        }

        let mut ty = checked[0].1.ty.clone();
        let bodies = checked.iter().map(|(_, body)| body).chain(&unreached);
        for body in bodies.skip(1) {
            let Some(unified) = unify(&ty, &body.ty) else {
                let message = format!(
                    "the arms of a `match` must have one type, found {ty} and {}",
                    body.ty
                );
                return self.error(body.span, message);
            };
            ty = unified;
        }
        let (_, last) = checked
            .pop()
            .expect("a match that covers every value has an arm");
        let mut value = self.converted(last, &ty);
        for (cond, body) in checked.into_iter().rev() {
            let cond = cond.expect("only the last arm takes all that is left");
            let body = self.converted(body, &ty);
            let kind = ExprKind::If(Box::new(cond), Box::new(body), Some(Box::new(value)));
            value = Expr::new(kind, ty.clone(), span);
        }
        let held = held.into_iter().rev();
        held.fold(value, |value, held| value.holding(Some(held)))
    }

    /// For the value of a `match`: an expression that reads it, as often as needed, and in
    /// `held` what has to be computed before. A record that is written out is not made. Its
    /// fields are read instead, so that they can be columns.
    fn parts_held(&mut self, value: Expr, held: &mut Vec<Held>) -> Expr {
        let Expr { kind, ty, span } = value;
        if let ExprKind::Record(names, values) = kind {
            let parts = values.into_iter().map(|value| self.parts_held(value, held));
            let kind = ExprKind::Record(names, parts.collect());
            return Expr::new(kind, ty, span);
        }
        let (computed, read) = self.held(Expr::new(kind, ty, span));
        held.extend(computed);
        read
    }

    /// Reports an arm below the one that takes everything, which is called `name`.
    fn never_reached(&mut self, span: Span, name: &str, ty: &Type) {
        let mut message = format!("this arm is never reached; the `{name}` arm above takes ");
        message.push_str(match (name, ty.split_null().0) {
            ("_", _) => "everything",
            (_, Type::Str) => {
                "everything, as a name in a pattern stands for any value; a string is in quotes"
            }
            _ => "everything, as a name in a pattern stands for any value",
        });
        self.error(span, message);
    }

    /// The `_` or the name among the patterns of an arm.
    fn catch_all(&self, patterns: &[Pattern]) -> Option<Arc<str>> {
        patterns.iter().find_map(|pattern| match pattern.kind {
            PatternKind::Wildcard => Some("_".into()),
            PatternKind::Name(name) => Some(Name(&self.text(name)).to_string().into()),
            _ => None,
        })
    }

    /// Checks the patterns of an arm or of a field, of which one has to match. `left` are the
    /// values of `part` that come to them. `None` if there is a mistake in one.
    fn alternatives(
        &mut self,
        patterns: &[Pattern],
        part: &Expr,
        left: &Left,
        arm: &mut Arm,
    ) -> Option<Tested> {
        let mut left = Cow::Borrowed(left);
        let (mut failed, mut every) = (false, false);
        let mut tests = Vec::with_capacity(patterns.len());
        let mut takes = Vec::with_capacity(1);
        for (index, pattern) in patterns.iter().enumerate() {
            let names = arm.names.len();
            let tested = self.pattern(pattern, part, arm);
            if patterns.len() > 1 && arm.names.len() > names {
                let message = "a name cannot stand beside a `|`, as the other patterns do not \
                               say what it stands for";
                self.error(arm.names[names].span, message);
                failed = true;
            }
            let Some(tested) = tested else {
                failed = true;
                continue;
            };
            // `_` can stand at the end even if nothing is left for it.
            let named = !matches!(pattern.kind, PatternKind::Wildcard | PatternKind::Name(_));
            if named && !failed && !left.has(&tested.takes) {
                let message = "this is never reached; the patterns before it take every value \
                               that it matches";
                self.error(pattern.span, message);
                failed = true;
            }
            if index + 1 < patterns.len() {
                left.to_mut().remove(&tested.takes);
            }
            match tested.test {
                Some(test) => tests.push(test),
                None => every = true,
            }
            for region in tested.takes {
                Region::add(&mut takes, region);
            }
        }
        let test = match every {
            true => None,
            false => any_of(tests),
        };
        (!failed).then_some(Tested { test, takes })
    }

    /// Checks one pattern against `part`, the value or a field of it.
    fn pattern(&mut self, pattern: &Pattern, part: &Expr, arm: &mut Arm) -> Option<Tested> {
        let span = pattern.span;
        let everything = || Tested {
            test: None,
            takes: vec![arm.numbers.all(&part.ty)],
        };
        match &pattern.kind {
            PatternKind::Wildcard => Some(everything()),
            PatternKind::Name(name) => {
                let everything = everything();
                arm.names.push(Bound {
                    name: *name,
                    span,
                    part: part.clone(),
                    path: arm.path.clone(),
                    field: false,
                });
                Some(everything)
            }
            PatternKind::Value(value) => {
                let value = self.literal(*value)?;
                if part.ty.is_error() {
                    return None;
                }
                if !matches!(value.kind, ExprKind::Null) {
                    return self.passing(span, part, &[(BinaryOp::Eq, value)], arm);
                }
                if !part.ty.split_null().1 {
                    let message = format!("a value of type {} is never null", part.ty);
                    self.error(span, message);
                    return None;
                }
                Some(Tested {
                    test: Some(is_null(part, span)),
                    takes: vec![arm.numbers.all(&part.ty).only_null()],
                })
            }
            PatternKind::Compare(op, value) => {
                let value = self.literal(*value)?;
                self.passing(span, part, &[(*op, value)], arm)
            }
            PatternKind::Range(low, high) => {
                let (low, high) = (self.literal(*low), self.literal(*high));
                let ends = [(BinaryOp::Ge, low?), (BinaryOp::Le, high?)];
                if *part.ty.split_null().0 == Type::DateTime
                    && let ExprKind::Date(days) = ends[1].1.kind
                {
                    let day = Date::from_days(days).map_or(String::new(), |day| day.to_string());
                    let message = format!(
                        "`@{day}` is the midnight at the start of the day, so that the range \
                         leaves the day out; match on `to_date(...)` of the value, or write the \
                         time as well"
                    );
                    self.error(ends[1].1.span, message);
                    return None;
                }
                self.passing(span, part, &ends, arm)
            }
            PatternKind::Record(fields) => self.record_pattern(span, fields, part, arm),
        }
    }

    /// Checks a literal of a pattern.
    fn literal(&mut self, id: ExprId) -> Option<Expr> {
        let mut value = self.expr(id);
        // `-5` is the negative of a literal.
        let span = value.span;
        if let ExprKind::Neg(positive) = value.kind {
            let kind = match positive.kind {
                ExprKind::Int(number) => ExprKind::Int(-number),
                ExprKind::Float(number) => ExprKind::Float(0.0 - number),
                ExprKind::Decimal(number) => ExprKind::Decimal(-number),
                kind => ExprKind::Neg(Box::new(Expr::new(kind, positive.ty, positive.span))),
            };
            value = Expr::new(kind, value.ty, span);
        }
        (!value.ty.is_error()).then_some(value)
    }

    /// The test that every one of `tests` holds, each an operator and the literal on its
    /// right.
    fn passing(
        &mut self,
        span: Span,
        part: &Expr,
        tests: &[(BinaryOp, Expr)],
        arm: &Arm,
    ) -> Option<Tested> {
        if part.ty.is_error() {
            return None;
        }
        let mut conds = Vec::with_capacity(tests.len());
        let mut takes = arm.numbers.all(&part.ty);
        for (op, literal) in tests {
            let test = self.binary(span, *op, part.clone(), literal.clone());
            conds.push(self.null_is_false(test)?);
            takes = takes.and(&arm.numbers.passing(&part.ty, *op, &literal.kind));
        }
        if takes.is_empty() {
            let ty = part.ty.split_null().0;
            let message = match tests.len() {
                1 => format!("no value of type {ty} matches this"),
                _ => format!(
                    "no value of type {ty} is in this range; the lower end comes first, as in \
                     `1 to 5`"
                ),
            };
            self.error(span, message);
            return None;
        }
        Some(Tested {
            test: all_of(conds),
            takes: vec![takes],
        })
    }

    fn record_pattern(
        &mut self,
        span: Span,
        fields: &[FieldPattern],
        part: &Expr,
        arm: &mut Arm,
    ) -> Option<Tested> {
        let (inner, nullable) = part.ty.split_null();
        let have = match inner {
            Type::Record(have) => Some(have.clone()),
            _ => None,
        };
        let mut failed = have.is_none();
        if have.is_none() && !inner.is_error() {
            let message = format!("a value of type {} has no fields", part.ty);
            self.error(span, message);
        }
        let mut tests = Vec::new();
        if nullable && !failed {
            let null = is_null(part, span);
            tests.push(Expr::new(ExprKind::Not(Box::new(null)), Type::Bool, span));
        }
        // Each combination of what the fields can be is a region.
        let every = have.iter().flat_map(|have| have.iter());
        let every: Vec<Region> = every.map(|(_, ty)| arm.numbers.all(ty)).collect();
        let mut takes = vec![every];
        for (index, FieldPattern { name, patterns }) in fields.iter().enumerate() {
            let text = self.text(name.name);
            let known = have.iter().flat_map(|have| have.iter());
            if self.asked_at(name.span) && self.names.is_none() {
                let fields = known.clone().map(|(field, ty)| Named {
                    name: field.clone(),
                    kind: NameKind::Field,
                    ty: ty.clone(),
                });
                let fields = fields.collect();
                self.offer(Place::Member, fields);
            }
            let place = known.clone().position(|(field, _)| *field == text);
            let twice = fields[..index]
                .iter()
                .any(|other| other.name.name == name.name);
            if twice {
                let message = format!("`{text}` stands in this pattern twice");
                self.error(name.span, message);
                failed = true;
            } else if have.is_some() && place.is_none() {
                let names = known.map(|(field, _)| &**field).collect::<Vec<_>>();
                let instead = instead(&text, "its fields are", names.into_iter());
                let message = format!("this record has no field `{text}`{instead}");
                self.error(name.span, message);
                failed = true;
            }
            let place = place.filter(|_| !twice);
            // The rest of the pattern is looked at all the same.
            let field = match (place, &have) {
                (Some(place), Some(have)) => part_of(part, place, &have[place].1, name.span),
                _ => Expr::error(name.span),
            };
            let place = place.unwrap_or(0) as u32;
            arm.path.push(place);
            let tested = if patterns.is_empty() {
                let takes = vec![arm.numbers.all(&field.ty)];
                arm.names.push(Bound {
                    name: name.name,
                    span: name.span,
                    part: field,
                    path: arm.path.clone(),
                    field: true,
                });
                Some(Tested { test: None, takes })
            } else {
                let left = Left::all(arm.numbers.all(&field.ty));
                self.alternatives(patterns, &field, &left, arm)
            };
            arm.path.pop();
            let Some(tested) = tested else {
                failed = true;
                continue;
            };
            if failed {
                continue;
            }
            tests.extend(tested.test);
            takes = takes
                .iter()
                .flat_map(|fields| {
                    tested.takes.iter().map(|region| {
                        let mut fields = fields.clone();
                        fields[place as usize] = region.clone();
                        fields
                    })
                })
                .collect();
        }
        if failed {
            return None;
        }
        let takes = takes.into_iter().map(|fields| Region::Record {
            null: false,
            fields: Some(fields),
        });
        Some(Tested {
            test: all_of(tests),
            takes: takes.collect(),
        })
    }

    /// The names of a pattern as the guard and the body of its arm read them.
    fn names_of(
        &mut self,
        names: Vec<Bound>,
        tested: Option<&Tested>,
        left: &Left,
    ) -> Vec<Variable> {
        let mut scope: Vec<Variable> = Vec::with_capacity(names.len());
        for bound in names {
            if scope.iter().any(|other| other.name == bound.name) {
                let message = format!(
                    "`{}` would stand for two values here",
                    self.text(bound.name)
                );
                self.error(bound.span, message);
            }
            let ty = if bound.field {
                bound.part.ty.clone()
            } else {
                self.new_name(&bound)
            };
            // Without the arms above that took it, null can be what the name stands for.
            let null = tested.is_none_or(|tested| left.null_at(&tested.takes, &bound.path));
            let ty = match null {
                true => ty,
                false => ty.split_null().0.clone(),
            };
            scope.push(Variable {
                name: bound.name,
                read: bound.part.kind,
                ty,
            });
        }
        scope
    }

    /// The type of a name that stands alone in a pattern. One that has a value already looks
    /// as if the pattern compared with that value, which it does not.
    fn new_name(&mut self, bound: &Bound) -> Type {
        let ty = bound.part.ty.clone();
        let value = |ty: &Type| {
            !matches!(
                ty,
                Type::Fn(_) | Type::Table(_) | Type::Grouped(_) | Type::Unit | Type::Never
            )
        };
        let (known, what) = match self.column(bound.name) {
            Some(column) => (ExprKind::Column(column.name), "column"),
            None => match self.resolve(bound.name, None) {
                Some((kind, ty)) if value(&ty) => (kind, "variable"),
                _ => return ty,
            },
        };
        // Unless it is that value which the name stands for.
        let same = match (&known, &bound.part.kind) {
            (ExprKind::Column(known), ExprKind::Column(part)) => known == part,
            (ExprKind::Local(known), ExprKind::Local(part)) => known == part,
            (ExprKind::Capture(known), ExprKind::Capture(part)) => known == part,
            (ExprKind::Global(known, _), ExprKind::Global(part, _)) => known == part,
            _ => false,
        };
        if same || ty.is_error() {
            return ty;
        }
        let name = self.text(bound.name);
        let name = Name(&name);
        let other = if name.to_string() == "x" { "y" } else { "x" };
        let message = format!(
            "a name in a pattern stands for any value, and `{name}` is a {what} already; to \
             compare with it write `{other} if {other} == {name}`"
        );
        self.error(bound.span, message);
        Type::Error
    }
}

/// Whether a value can be taken apart, or compared with a literal.
fn has_patterns(ty: &Type) -> bool {
    let inner = ty.split_null().0;
    matches!(inner, Type::Record(_)) || (inner.to_col().is_some() && *inner != Type::Null)
}

/// Puts the strings that `patterns` name into `strings`.
fn strings_in(ast: &Ast, patterns: &[Pattern], strings: &mut Vec<Arc<str>>) {
    for pattern in patterns {
        let literals = match &pattern.kind {
            PatternKind::Wildcard | PatternKind::Name(_) => [None, None],
            PatternKind::Value(value) | PatternKind::Compare(_, value) => [Some(*value), None],
            PatternKind::Range(low, high) => [Some(*low), Some(*high)],
            PatternKind::Record(fields) => {
                for field in fields {
                    strings_in(ast, &field.patterns, strings);
                }
                [None, None]
            }
        };
        for literal in literals.into_iter().flatten() {
            if let ast::Expr::Str(text) = ast.expr(literal) {
                strings.push(text.clone());
            }
        }
    }
}

/// An expression that reads the field at `place` of a record.
fn part_of(record: &Expr, place: usize, ty: &Type, span: Span) -> Expr {
    if let ExprKind::Record(_, values) = &record.kind {
        return values[place].clone();
    }
    let kind = ExprKind::Field(Box::new(record.clone()), place as u32);
    Expr::new(kind, ty.clone(), span)
}

fn is_null(part: &Expr, span: Span) -> Expr {
    let kind = ExprKind::Scalar(ScalarFn::IsNull, vec![part.clone()]);
    Expr::new(kind, Type::Bool, span)
}

/// Joins conditions with `and`, each of which is only computed where those before it hold.
fn all_of(conds: Vec<Expr>) -> Option<Expr> {
    conds
        .into_iter()
        .reduce(|left, right| joined(BinaryOp::And, left, right))
}

/// Joins conditions with `or`, in pairs, so that a long row of them does not become a deep
/// tree.
fn any_of(mut conds: Vec<Expr>) -> Option<Expr> {
    while conds.len() > 1 {
        let mut pairs = Vec::with_capacity(conds.len().div_ceil(2));
        let mut conds_left = conds.into_iter();
        while let Some(left) = conds_left.next() {
            pairs.push(match conds_left.next() {
                Some(right) => joined(BinaryOp::Or, left, right),
                None => left,
            });
        }
        conds = pairs;
    }
    conds.pop()
}

fn joined(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    let span = left.span.to(right.span);
    let kind = ExprKind::Binary(op, Box::new(left), Box::new(right));
    Expr::new(kind, Type::Bool, span)
}
