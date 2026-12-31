//! The virtual machine that runs bytecode.

use std::cmp::Ordering;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use biggo_exec::{Difference, Unwritten};
use biggo_plan::dates::Every;
use biggo_plan::{
    BinaryOp, ColType, CsvOptions, DataType, Field, Notes, Plan, Scalar, ScalarFn, Schema, scalar,
    shown_path, source,
};
use biggo_syntax::{Diagnostic, SourceFile, Span};
use biggo_types::hir::{Builtin, Conversion, Program};

use crate::bytecode::{Loop, Op, Proto};
use crate::compile::compile;
use crate::value::{Closure, Decimal, Key, Map, Record, Value};

/// How many calls may be in progress at once before the program is stopped with a "stack
/// overflow" error.
const MAX_FRAMES: usize = 100_000;

/// How many rows of a table `print` shows.
const PREVIEW_ROWS: usize = 50;

/// The longest list that `range` makes.
const MAX_RANGE: i64 = 10_000_000;

/// The most bins a `histogram` can have.
const MAX_BINS: i64 = 1_000_000;

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// The name and text of a source: a file, or a single entry typed at the REPL.
#[derive(Debug)]
pub struct Module {
    pub name: String,
    pub source: String,
    /// The directory that relative file paths in the source start from.
    pub dir: PathBuf,
}

impl Module {
    /// The number of the line that `span` starts in, from one.
    fn line(&self, span: Span) -> usize {
        self.source[..span.start as usize].matches('\n').count() + 1
    }
}

/// An error that stopped the program, located in the module where it happened.
#[derive(Debug)]
pub struct RuntimeError {
    module: Rc<Module>,
    pub span: Span,
    pub message: String,
    /// What else helps to find the cause.
    pub notes: Vec<String>,
    /// Set when the error is a failure to write the program's output.
    pub io: Option<io::ErrorKind>,
}

impl RuntimeError {
    /// Formats the error together with the source line it points at.
    pub fn render(&self) -> String {
        let file = SourceFile::new(&self.module.name, &self.module.source);
        file.render(&Diagnostic {
            span: self.span,
            message: self.message.clone(),
            notes: self.notes.clone(),
        })
    }
}

type Result<T> = std::result::Result<T, Box<RuntimeError>>;

/// A call in progress.
struct Frame {
    proto: Rc<Proto>,
    closure: Option<Rc<Closure>>,
    /// The next instruction.
    pc: usize,
    /// Where the frame's values start on the stack; the arguments come first.
    base: usize,
    /// Whether the called closure sits just under the frame and goes away with it.
    callee_below: bool,
}

/// A loop over a list that is in progress: a call of `map`, `filter`, `each`, or `fold`.
struct LoopState {
    kind: Loop,
    items: Rc<[Value]>,
    function: Value,
    /// The position of the item to call the function with next.
    next: usize,
    /// The results so far of a map, or the items a filter has kept.
    out: Vec<Value>,
    /// The value so far of a fold.
    total: Value,
}

/// What becomes of the queries of a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queries {
    /// They run.
    Run,
    /// The plan of a query is printed where the program would run it to print a table or to
    /// write one. A query whose result the program goes on with still runs, since what comes
    /// next depends on it.
    Explain,
    /// Report how tables are produced and where they would be written.
    Lineage,
    /// They all run, and how long each step took is printed instead of the tables.
    Time,
}

/// Runs modules one after another, keeping their globals and functions. Program output goes
/// to `W`.
pub struct Vm<W> {
    out: W,
    /// Every source of the session. A query names the one it is written in by its number.
    modules: Vec<Rc<Module>>,
    /// Every function of the session, by id.
    protos: Vec<Rc<Proto>>,
    /// Global variables by slot; `None` until the `let` that defines one has run.
    globals: Vec<Option<Value>>,
    stack: Vec<Value>,
    frames: Vec<Frame>,
    /// The loops in progress, innermost last.
    loops: Vec<LoopState>,
    base_dir: PathBuf,
    queries: Queries,
    /// How wide the terminal is that shows the output, if there is one.
    screen: Option<fn() -> Option<usize>>,
    /// Whether scalar functions of single values are computed here where they can be.
    own_scalars: bool,
    /// What `args()` gives: the arguments the program was started with.
    args: Rc<[Value]>,
    /// What `now()` gives, in microseconds since 1970-01-01T00:00:00: the moment the program
    /// first asked. It does not move after that, so a program sees one "now" all through.
    started: Option<i64>,
    /// What the queries had to say besides their rows.
    notes: Notes,
}

impl<W: Write> Vm<W> {
    pub fn new(out: W) -> Self {
        biggo_exec::start_workers(None);
        Self {
            out,
            modules: Vec::new(),
            protos: Vec::new(),
            globals: Vec::new(),
            stack: Vec::new(),
            frames: Vec::new(),
            loops: Vec::new(),
            base_dir: PathBuf::new(),
            queries: Queries::Run,
            screen: None,
            own_scalars: true,
            args: Rc::new([]),
            started: None,
            notes: Notes::default(),
        }
    }

    /// What the queries since this was last asked had to say besides their rows, for the person
    /// who runs the program: that some values of a file could not be read, for one.
    pub fn notes(&mut self) -> Vec<String> {
        self.notes.take()
    }

    pub fn output(&mut self) -> &mut W {
        &mut self.out
    }

    /// Sets the directory that relative file paths start from in a source that is not a
    /// file of its own, and in the file a session starts with.
    pub fn set_base_dir(&mut self, dir: impl Into<PathBuf>) {
        self.base_dir = dir.into();
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// The moment the program takes for "now": the time on the clock of this machine, in its
    /// own time zone, when the program first asks. The variable `BIGGO_NOW` gives another,
    /// for a report that is to come out the same on a later day.
    fn clock(&mut self) -> std::result::Result<i64, String> {
        if let Some(started) = self.started {
            return Ok(started);
        }
        let started = match std::env::var("BIGGO_NOW") {
            Ok(text) => {
                let day = biggo_plan::Date::parse(&text)
                    .map(|date| i64::from(date.to_days()) * biggo_plan::dates::DAY);
                scalar::parse_datetime(&text).or(day).ok_or_else(|| {
                    format!(
                        "BIGGO_NOW is {text:?}; it has to be a datetime such as 2026-01-31T18:30:00"
                    )
                })?
            }
            Err(_) => chrono::Local::now()
                .naive_local()
                .and_utc()
                .timestamp_micros(),
        };
        self.started = Some(started);
        Ok(started)
    }

    /// Sets the arguments that the program sees as `args()`.
    pub fn set_args(&mut self, args: impl IntoIterator<Item = String>) {
        self.args = args.into_iter().map(|arg| Value::Str(arg.into())).collect();
    }

    /// Whether scalar functions of single values are computed by the virtual machine itself
    /// where it knows how, as they are unless this is turned off, or always by the engine.
    /// The answers are the same; the tests turn it off to check that they are.
    pub fn set_own_scalars(&mut self, own: bool) {
        self.own_scalars = own;
    }

    /// Makes the output fit a terminal, of which `width` gives the number of characters in a
    /// line. What is printed then shows at once.
    pub fn set_screen(&mut self, width: fn() -> Option<usize>) {
        self.screen = Some(width);
    }

    /// Sets what becomes of the queries of the program.
    pub fn set_queries(&mut self, queries: Queries) {
        self.queries = queries;
    }

    /// Compiles a checked module, whose functions and globals join the session, and returns
    /// what `execute` takes to run it. The globals have no values until it has run.
    pub(crate) fn load(&mut self, program: &Program, module: &Rc<Module>) -> Rc<Proto> {
        // The checker counts the modules as they pass, and each of them is loaded in turn.
        assert_eq!(self.modules.len(), program.source as usize);
        self.modules.push(module.clone());
        self.protos.truncate(program.first_function as usize);
        for function in &program.functions {
            let module = &self.modules[function.source as usize];
            self.protos.push(Rc::new(compile(function, module)));
        }
        self.globals.resize(program.globals as usize, None);
        Rc::new(compile(&program.main, module))
    }

    fn fail<T>(&self, frame: &Frame, message: impl Into<String>) -> Result<T> {
        Err(Box::new(RuntimeError {
            module: frame.proto.module.clone(),
            span: frame.proto.spans[frame.pc - 1],
            message: message.into(),
            notes: Vec::new(),
            io: None,
        }))
    }

    /// The error of a query that runs at the present instruction. It points at the expression
    /// that is to blame, which can stand far from here: a query runs where its result is
    /// wanted.
    fn refuse<T>(&self, frame: &Frame, error: biggo_exec::Error) -> Result<T> {
        let here = &frame.proto.module;
        let runs = frame.proto.spans[frame.pc - 1];
        let (module, span) = match error.origin.span {
            Some(span) => (&self.modules[error.origin.source as usize], span),
            None => (here, runs),
        };
        let mut notes = error.notes;
        let line = here.line(runs);
        if !Rc::ptr_eq(here, module) && here.name != module.name {
            notes.push(format!("the query runs at {}:{line}", here.name));
        } else if Rc::ptr_eq(here, module) && line != module.line(span) {
            notes.push(format!("the query runs at line {line}"));
        }
        Err(Box::new(RuntimeError {
            module: module.clone(),
            span,
            message: error.message,
            notes,
            io: None,
        }))
    }

    /// The error of a call of `func`, with what could be written instead.
    fn refuse_call<T>(
        &self,
        frame: &Frame,
        mut error: biggo_exec::Error,
        func: ScalarFn,
        args: &[Value],
    ) -> Result<T> {
        let argument = args.first().and_then(Value::to_scalar);
        let alternative = argument.and_then(|argument| func.alternative(&argument));
        error.notes.extend(alternative);
        self.refuse(frame, error)
    }

    fn pop(&mut self) -> Value {
        self.stack
            .pop()
            .expect("the compiler keeps the stack balanced")
    }

    /// Removes the top `count` values, in the order they were pushed.
    fn pop_many(&mut self, count: u32) -> Vec<Value> {
        self.stack.split_off(self.stack.len() - count as usize)
    }

    /// Runs the statements of a loaded module and returns the value of the last one. The
    /// globals it defines stay available to later modules, even if it fails midway.
    pub(crate) fn execute(&mut self, main: Rc<Proto>) -> Result<Value> {
        // An earlier run that ended in an error leaves its frames behind.
        self.stack.clear();
        self.frames.clear();
        self.loops.clear();
        let mut frame = Frame {
            proto: main,
            closure: None,
            pc: 0,
            base: 0,
            callee_below: false,
        };
        // Applies an operator to the two ints on top of the stack, leaving the result in the
        // place of the left one.
        macro_rules! ints {
            (|$a:ident, $b:ident| $result:expr) => {{
                let right = self.stack.pop();
                let (Some(Value::Int($b)), Some(left)) = (right, self.stack.last_mut()) else {
                    return self.fail(&frame, "internal error: expected ints");
                };
                let Value::Int($a) = *left else {
                    return self.fail(&frame, "internal error: expected ints");
                };
                *left = $result;
            }};
        }
        macro_rules! checked {
            ($method:ident) => {
                ints!(|a, b| match a.$method(b) {
                    Some(value) => Value::Int(value),
                    None => return self.fail(&frame, "integer overflow"),
                })
            };
        }
        loop {
            let op = frame.proto.code[frame.pc];
            frame.pc += 1;
            match op {
                Op::Const(index) => self.stack.push(frame.proto.consts[index as usize].clone()),
                Op::Unit => self.stack.push(Value::Unit),
                Op::Null => self.stack.push(Value::Null),
                Op::Bool(value) => self.stack.push(Value::Bool(value)),
                Op::Int(value) => self.stack.push(Value::Int(i64::from(value))),
                Op::Local(slot) => {
                    let value = self.stack[frame.base + slot as usize].clone();
                    self.stack.push(value);
                }
                Op::Take(slot) => {
                    let variable = &mut self.stack[frame.base + slot as usize];
                    let value = std::mem::replace(variable, Value::Unit);
                    self.stack.push(value);
                }
                Op::Capture(index) => {
                    let closure = frame.closure.as_ref().expect("only closures capture");
                    self.stack.push(closure.captures[index as usize].clone());
                }
                Op::This => {
                    let closure = frame
                        .closure
                        .clone()
                        .expect("only closures refer to themselves");
                    self.stack.push(Value::Fn(closure));
                }
                Op::Global(slot, name) => match &self.globals[slot as usize] {
                    Some(value) => self.stack.push(value.clone()),
                    None => {
                        let name = &frame.proto.consts[name as usize];
                        let message = format!("`{name}` is used before it has a value");
                        return self.fail(&frame, message);
                    }
                },
                Op::SetGlobal(slot) => self.globals[slot as usize] = Some(self.pop()),
                Op::Pop => drop(self.pop()),
                Op::Slide(count) => {
                    let top = self.stack.len() - 1;
                    self.stack.swap_remove(top - count as usize);
                    self.stack.truncate(top - count as usize + 1);
                }
                Op::Permute(index) => {
                    let permutation = &frame.proto.permutations[index as usize];
                    let start = self.stack.len() - permutation.len();
                    let mut ordered = vec![Value::Unit; permutation.len()];
                    for (value, position) in self.stack.drain(start..).zip(permutation) {
                        ordered[*position as usize] = value;
                    }
                    self.stack.extend(ordered);
                }

                Op::Neg => {
                    let negated = match self.pop() {
                        Value::Null => Value::Null,
                        Value::Float(value) => Value::Float(-value),
                        Value::Int(value) => match value.checked_neg() {
                            Some(value) => Value::Int(value),
                            None => return self.fail(&frame, "integer overflow"),
                        },
                        Value::Decimal(value) => Value::Decimal(Decimal::new(-value.scaled())),
                        other => {
                            return self
                                .fail(&frame, format!("internal error: cannot negate {other}"));
                        }
                    };
                    self.stack.push(negated);
                }
                Op::Not => {
                    let inverted = match self.pop() {
                        Value::Null => Value::Null,
                        Value::Bool(value) => Value::Bool(!value),
                        other => {
                            return self.fail(&frame, format!("internal error: `not` of {other}"));
                        }
                    };
                    self.stack.push(inverted);
                }
                Op::ToFloat => {
                    let float = match self.pop() {
                        Value::Int(value) => Value::Float(value as f64),
                        other => other,
                    };
                    self.stack.push(float);
                }
                Op::Convert(conversion) => {
                    let converted = match (conversion, self.pop()) {
                        (Conversion::IntToDecimal, Value::Int(value)) => {
                            Value::Decimal(Decimal::new(scalar::decimal_from_int(value)))
                        }
                        (Conversion::DecimalToFloat, Value::Decimal(value)) => {
                            Value::Float(scalar::decimal_to_float(value.scaled()))
                        }
                        (Conversion::DateToDateTime, Value::Date(days)) => {
                            Value::DateTime(i64::from(days) * MICROS_PER_DAY)
                        }
                        (_, other) => other,
                    };
                    self.stack.push(converted);
                }
                Op::Binary(op) => {
                    let right = self.pop();
                    let left = self.pop();
                    match apply(op, &left, &right) {
                        Ok(value) => self.stack.push(value),
                        Err(message) => return self.fail(&frame, message),
                    }
                }
                Op::AddInt => checked!(checked_add),
                Op::SubInt => checked!(checked_sub),
                Op::MulInt => checked!(checked_mul),
                Op::LtInt => ints!(|a, b| Value::Bool(a < b)),
                Op::LeInt => ints!(|a, b| Value::Bool(a <= b)),
                Op::GtInt => ints!(|a, b| Value::Bool(a > b)),
                Op::GeInt => ints!(|a, b| Value::Bool(a >= b)),
                Op::EqInt => ints!(|a, b| Value::Bool(a == b)),
                Op::NeInt => ints!(|a, b| Value::Bool(a != b)),

                Op::Jump(target) => frame.pc = target as usize,
                Op::JumpIfFalse(target) => {
                    if matches!(self.pop(), Value::Bool(false)) {
                        frame.pc = target as usize;
                    }
                }
                Op::JumpIfBool(value, target) => {
                    if matches!(self.stack.last(), Some(Value::Bool(top)) if *top == value) {
                        frame.pc = target as usize;
                    }
                }
                Op::JumpIfNotNull(target) => {
                    if matches!(self.stack.last(), Some(Value::Null)) {
                        self.pop();
                    } else {
                        frame.pc = target as usize;
                    }
                }

                Op::List(count) => {
                    let items = self.pop_many(count);
                    self.stack.push(Value::List(items.into()));
                }
                Op::Record(index) => {
                    let names = frame.proto.records[index as usize].clone();
                    let values = self.pop_many(names.len() as u32);
                    self.stack
                        .push(Value::Record(Rc::new(Record { names, values })));
                }
                Op::Field(index) => {
                    let field = match self.pop() {
                        Value::Record(record) => record.values[index as usize].clone(),
                        // A field of a record that is null is null.
                        Value::Null => Value::Null,
                        other => {
                            return self
                                .fail(&frame, format!("internal error: {other} has no fields"));
                        }
                    };
                    self.stack.push(field);
                }
                Op::Map(count) => {
                    let mut map = Map::default();
                    let mut entries = self.pop_many(2 * count).into_iter();
                    while let (Some(key), Some(value)) = (entries.next(), entries.next()) {
                        let Some(key) = Key::from_value(&key) else {
                            return self.fail(&frame, format!("internal error: {key} as a key"));
                        };
                        map.insert(key, value);
                    }
                    self.stack.push(Value::Map(Rc::new(map)));
                }
                Op::Index => {
                    let index = self.pop();
                    let found = match (self.pop(), &index) {
                        (Value::Null, _) => Value::Null,
                        (Value::List(items), Value::Int(position)) => {
                            // A negative position counts from the end.
                            let len = items.len() as i64;
                            let at = if *position < 0 {
                                position + len
                            } else {
                                *position
                            };
                            match usize::try_from(at).ok().and_then(|at| items.get(at)) {
                                Some(item) => item.clone(),
                                None => {
                                    let message = format!(
                                        "index {position} is out of range for a list of {len} \
                                         items"
                                    );
                                    return self.fail(&frame, message);
                                }
                            }
                        }
                        (Value::Map(map), key) => {
                            let found = Key::from_value(key).and_then(|key| map.get(&key).cloned());
                            found.unwrap_or(Value::Null)
                        }
                        (other, _) => {
                            return self
                                .fail(&frame, format!("internal error: cannot index {other}"));
                        }
                    };
                    self.stack.push(found);
                }
                Op::FromRows(index) => {
                    let schema = &frame.proto.schemas[index as usize];
                    let Value::List(records) = self.pop() else {
                        return self.fail(&frame, "internal error: rows that are not a list");
                    };
                    let mut rows = Vec::with_capacity(records.len());
                    for record in records.iter() {
                        let row: Option<Vec<Scalar>> = match record {
                            Value::Record(record) => {
                                record.values.iter().map(Value::to_scalar).collect()
                            }
                            // The value of the only column.
                            value => value.to_scalar().map(|value| vec![value]),
                        };
                        let Some(row) = row else {
                            return self
                                .fail(&frame, "internal error: a row of other than scalars");
                        };
                        rows.push(row);
                    }
                    match biggo_exec::from_rows(schema, &rows) {
                        Ok(plan) => self.stack.push(Value::Table(Arc::new(plan))),
                        Err(err) => return self.refuse(&frame, err),
                    }
                }

                Op::LoopStart(kind) => {
                    let function = self.pop();
                    let total = match kind {
                        Loop::Fold => self.pop(),
                        _ => Value::Unit,
                    };
                    let Value::List(items) = self.pop() else {
                        return self.fail(&frame, "internal error: a loop over other than a list");
                    };
                    self.loops.push(LoopState {
                        kind,
                        items,
                        function,
                        next: 0,
                        out: Vec::new(),
                        total,
                    });
                }
                Op::LoopNext(end) => {
                    if biggo_exec::stopped() {
                        return self.fail(&frame, "stopped");
                    }
                    let state = self.loops.last_mut().expect("emitted inside a loop");
                    match state.items.get(state.next) {
                        Some(item) => {
                            state.next += 1;
                            self.stack.push(state.function.clone());
                            if state.kind == Loop::Fold {
                                let total = std::mem::replace(&mut state.total, Value::Unit);
                                self.stack.push(total);
                            }
                            self.stack.push(item.clone());
                        }
                        None => frame.pc = end as usize,
                    }
                }
                Op::LoopStep(start) => {
                    let result = self
                        .stack
                        .pop()
                        .expect("the compiler keeps the stack balanced");
                    let state = self.loops.last_mut().expect("emitted inside a loop");
                    match state.kind {
                        Loop::Map => state.out.push(result),
                        Loop::Filter => {
                            if matches!(result, Value::Bool(true)) {
                                state.out.push(state.items[state.next - 1].clone());
                            }
                        }
                        Loop::Each => {}
                        Loop::Fold => state.total = result,
                    }
                    frame.pc = start as usize;
                }
                Op::LoopEnd => {
                    let state = self.loops.pop().expect("emitted inside a loop");
                    self.stack.push(match state.kind {
                        Loop::Map | Loop::Filter => Value::List(state.out.into()),
                        Loop::Each => Value::Unit,
                        Loop::Fold => state.total,
                    });
                }
                Op::Call(id) => {
                    if self.frames.len() == MAX_FRAMES {
                        return self
                            .fail(&frame, "stack overflow: the program recurses too deeply");
                    }
                    if biggo_exec::stopped() {
                        return self.fail(&frame, "stopped");
                    }
                    let proto = self.protos[id as usize].clone();
                    let callee = Frame {
                        base: self.stack.len() - proto.params as usize,
                        proto,
                        closure: None,
                        pc: 0,
                        callee_below: false,
                    };
                    self.frames.push(std::mem::replace(&mut frame, callee));
                }
                Op::CallValue(args) => {
                    if self.frames.len() == MAX_FRAMES {
                        return self
                            .fail(&frame, "stack overflow: the program recurses too deeply");
                    }
                    if biggo_exec::stopped() {
                        return self.fail(&frame, "stopped");
                    }
                    let base = self.stack.len() - args as usize;
                    let Value::Fn(closure) = &self.stack[base - 1] else {
                        return self.fail(
                            &frame,
                            "internal error: calling something that is not a function",
                        );
                    };
                    let closure = closure.clone();
                    let callee = Frame {
                        proto: self.protos[closure.function as usize].clone(),
                        closure: Some(closure),
                        pc: 0,
                        base,
                        callee_below: true,
                    };
                    self.frames.push(std::mem::replace(&mut frame, callee));
                }
                Op::Closure(function, captures) => {
                    let captures = self.pop_many(captures);
                    let closure = Closure {
                        function,
                        name: self.protos[function as usize].name.clone(),
                        captures,
                    };
                    self.stack.push(Value::Fn(Rc::new(closure)));
                }
                Op::Return => {
                    let result = self.pop();
                    self.stack
                        .truncate(frame.base - usize::from(frame.callee_below));
                    match self.frames.pop() {
                        Some(caller) => {
                            frame = caller;
                            self.stack.push(result);
                        }
                        None => return Ok(result),
                    }
                }

                Op::Builtin(Builtin::Put, _) => {
                    let (value, key, map) = (self.pop(), self.pop(), self.pop());
                    let (Value::Map(mut map), Some(key)) = (map, Key::from_value(&key)) else {
                        unreachable!("the checker passes a map and a key here");
                    };
                    // This copies the map only if somebody else still holds it.
                    Rc::make_mut(&mut map).insert(key, value);
                    self.stack.push(Value::Map(map));
                }
                Op::Builtin(builtin, args) => {
                    let args = self.pop_many(args);
                    let result = match self.queries {
                        Queries::Time => self.timed_builtin(&frame, builtin, args)?,
                        _ => self.builtin(&frame, builtin, args)?,
                    };
                    self.stack.push(result);
                }
                Op::Scalar(index) => {
                    let site = &frame.proto.scalars[index as usize];
                    let args = self.pop_many(site.args.len() as u32);
                    // The common cases need no trip through the engine.
                    let own = match self.own_scalars {
                        true => crate::scalars::call(site.func, &args),
                        false => None,
                    };
                    match own {
                        Some(Ok(value)) => {
                            self.stack.push(value);
                            continue;
                        }
                        Some(Err(message)) => {
                            let error = biggo_exec::Error::new(message);
                            return self.refuse_call(&frame, error, site.func, &args);
                        }
                        None => {}
                    }
                    let mut scalars = Vec::with_capacity(args.len());
                    for (value, ty) in args.iter().zip(&site.args) {
                        let Some(scalar) = value.to_scalar() else {
                            return self
                                .fail(&frame, format!("internal error: {value} is not a scalar"));
                        };
                        scalars.push((scalar, *ty));
                    }
                    match biggo_exec::call_scalar(site.func, &scalars, site.ty) {
                        Ok(value) => self.stack.push(Value::from_scalar(value)),
                        Err(err) => return self.refuse_call(&frame, err, site.func, &args),
                    }
                }
                Op::Table(index) => {
                    let site = &frame.proto.tables[index as usize];
                    let params = self.pop_many(site.params);
                    let inputs = self.pop_many(site.inputs);
                    let mut scalars = Vec::with_capacity(params.len());
                    for value in &params {
                        let Some(scalar) = value.to_scalar() else {
                            return self
                                .fail(&frame, format!("internal error: {value} is not a scalar"));
                        };
                        scalars.push(scalar);
                    }
                    let mut tables = Vec::with_capacity(inputs.len());
                    for value in inputs {
                        let Value::Table(plan) = value else {
                            return self
                                .fail(&frame, format!("internal error: {value} is not a table"));
                        };
                        tables.push(plan);
                    }
                    let proto = &frame.proto;
                    let (dir, source) = (&proto.module.dir, proto.source);
                    match site.op.build(tables, &scalars, dir, source, &self.notes) {
                        Ok(plan) => self.stack.push(Value::Table(Arc::new(plan))),
                        Err(message) => return self.fail(&frame, message),
                    }
                }
            }
        }
    }

    fn write(&mut self, frame: &Frame, text: &str) -> Result<()> {
        let written = self.out.write_all(text.as_bytes());
        self.written(frame, written)
    }

    fn flush(&mut self, frame: &Frame) -> Result<()> {
        let written = self.out.flush();
        self.written(frame, written)
    }

    /// Hands on what has been printed so far, so that nobody waits for it while a query runs.
    /// In explain mode this is a query whose result the program goes on with, which has to run
    /// then too. Its plan is printed first.
    fn before_query(&mut self, frame: &Frame, plan: &Arc<Plan>) -> Result<()> {
        if self.queries == Queries::Lineage {
            self.write(frame, &crate::lineage::report(plan, "evaluate", None))?;
        } else if self.queries == Queries::Explain {
            let text = explanation(plan);
            self.write(frame, &text)?;
        }
        self.flush(frame)
    }

    fn written(&self, frame: &Frame, written: io::Result<()>) -> Result<()> {
        written.map_err(|err| {
            Box::new(RuntimeError {
                module: frame.proto.module.clone(),
                span: frame.proto.spans[frame.pc - 1],
                message: format!("cannot write output: {err}"),
                notes: Vec::new(),
                io: Some(err.kind()),
            })
        })
    }

    /// The text that shows a table: its first rows, or in explain mode its plan.
    fn show_table(
        &mut self,
        frame: &Frame,
        plan: &Arc<Plan>,
        rows: usize,
        decimals: Option<i64>,
    ) -> Result<String> {
        if let Plan::Group { .. } = &**plan {
            return Ok("<grouped table; call agg(...) on it to get rows>\n".to_string());
        }
        if self.queries == Queries::Explain {
            return Ok(explanation(plan));
        }
        self.before_query(frame, plan)?;
        let width = self.screen.and_then(|width| width());
        let format = || biggo_exec::format_table(plan, rows, decimals, width);
        let shown = match self.queries {
            Queries::Time => {
                let (shown, timings) = biggo_exec::timed(format);
                shown.map(|_| timings_text(&timings))
            }
            _ => format(),
        };
        match shown {
            Ok(text) => Ok(text),
            Err(err) => self.refuse(frame, err),
        }
    }

    /// Calls a built-in function, and prints how long the queries took that it ran.
    fn timed_builtin(
        &mut self,
        frame: &Frame,
        builtin: Builtin,
        args: Vec<Value>,
    ) -> Result<Value> {
        let (result, timings) = biggo_exec::timed(|| self.builtin(frame, builtin, args));
        let result = result?;
        self.write(frame, &timings_text(&timings))?;
        Ok(result)
    }

    /// How many decimals a call wants numbers to be shown with, if it says so.
    fn decimals(&self, frame: &Frame, wanted: &Value) -> Result<Option<i64>> {
        match wanted {
            Value::Int(count) => match biggo_plan::text::decimals(*count) {
                Ok(count) => Ok(Some(count)),
                Err(message) => self.fail(frame, message),
            },
            _ => Ok(None),
        }
    }

    /// The rows of a table as records.
    fn rows(&mut self, frame: &Frame, plan: &Arc<Plan>) -> Result<Vec<Value>> {
        self.before_query(frame, plan)?;
        let names = names(plan);
        match biggo_exec::to_rows(plan) {
            Ok(rows) => Ok(rows.into_iter().map(|row| record(&names, row)).collect()),
            Err(err) => self.refuse(frame, err),
        }
    }

    /// Checks that two tables hold the same rows in the same order.
    fn same_tables(&mut self, frame: &Frame, left: &Arc<Plan>, right: &Arc<Plan>) -> Result<()> {
        self.before_query(frame, left)?;
        let message = match biggo_exec::difference(left, right) {
            Ok(None) => return Ok(()),
            Ok(Some(Difference::Row(row, one, other))) => format!(
                "assertion failed: row {} differs\n  left:  {}\n  right: {}",
                row + 1,
                record(&names(left), one).repr(),
                record(&names(right), other).repr()
            ),
            Ok(Some(Difference::Length(left, right))) => format!(
                "assertion failed: the left table has {left} rows but the right one has {right}"
            ),
            Err(err) => return self.refuse(frame, err),
        };
        self.fail(frame, message)
    }

    /// Writes a table to the output of the program, as the function `builtin` does to a file.
    fn write_out(
        &mut self,
        frame: &Frame,
        builtin: Builtin,
        plan: &Arc<Plan>,
        args: &[Value],
    ) -> Result<Value> {
        let text = |index: usize| match &args[index] {
            Value::Str(text) => text.clone(),
            other => unreachable!("the checker passes a string here, not {other}"),
        };
        self.flush(frame)?;
        let written = match builtin {
            Builtin::WriteCsv => match csv_options(&text(2), &text(3)) {
                Ok(options) => {
                    // Rows that are added to others do not need the names of the columns.
                    let header = !matches!(args[4], Value::Bool(true));
                    biggo_exec::csv_to(plan, &mut self.out, options, header)
                }
                Err(message) => return self.fail(frame, message),
            },
            Builtin::WriteJson => biggo_exec::json_to(plan, &mut self.out),
            Builtin::WriteMarkdown | Builtin::WriteHtml => {
                let digits = self.decimals(frame, &args[2])?;
                let text = match builtin {
                    Builtin::WriteMarkdown => biggo_exec::to_markdown(plan, digits),
                    _ => biggo_exec::to_html(plan, digits),
                };
                match text {
                    Ok(text) => {
                        let written = self.out.write_all(text.as_bytes());
                        written.map_err(Unwritten::Output)
                    }
                    Err(err) => Err(Unwritten::Query(err)),
                }
            }
            _ => {
                let name = match builtin {
                    Builtin::WriteParquet => "write_parquet",
                    Builtin::WriteExcel => "write_excel",
                    _ => "write_sql",
                };
                return self.fail(frame, source::not_to_stdout(name));
            }
        };
        self.was_written(frame, written)
    }

    /// What a function gives that has written to the output of the program.
    fn was_written(
        &mut self,
        frame: &Frame,
        written: std::result::Result<(), Unwritten>,
    ) -> Result<Value> {
        match written {
            Ok(()) => {}
            Err(Unwritten::Query(err)) => return self.refuse(frame, err),
            Err(Unwritten::Output(err)) => self.written(frame, Err(err))?,
        }
        Ok(Value::Unit)
    }

    fn builtin(&mut self, frame: &Frame, builtin: Builtin, args: Vec<Value>) -> Result<Value> {
        let table = |index: usize| match &args[index] {
            Value::Table(plan) => plan.clone(),
            other => unreachable!("the checker passes a table here, not {other}"),
        };
        let text = |index: usize| match &args[index] {
            Value::Str(text) => text.clone(),
            other => unreachable!("the checker passes a string here, not {other}"),
        };
        let int = |index: usize| match &args[index] {
            Value::Int(value) => *value,
            other => unreachable!("the checker passes an int here, not {other}"),
        };
        let truth = |index: usize| match &args[index] {
            Value::Bool(value) => *value,
            other => unreachable!("the checker passes a bool here, not {other}"),
        };
        let path = |index: usize| frame.proto.module.dir.join(&*text(index));
        match builtin {
            Builtin::Print | Builtin::Echo | Builtin::PrintWith => {
                if self.queries == Queries::Lineage {
                    for value in &args {
                        if let Value::Table(plan) = value {
                            self.write(frame, &crate::lineage::report(plan, "print", None))?;
                        }
                    }
                    return Ok(Value::Unit);
                }
                // How many rows and how many decimals to show comes first, when the call says it.
                let (shown, digits, args) = match (builtin, &args[..]) {
                    (Builtin::PrintWith, [rows, digits, values @ ..]) => {
                        let rows = match rows {
                            Value::Int(rows) => match usize::try_from(*rows) {
                                Ok(rows) => rows,
                                Err(_) => {
                                    let message =
                                        format!("`rows` cannot be negative, found {rows}");
                                    return self.fail(frame, message);
                                }
                            },
                            _ => PREVIEW_ROWS,
                        };
                        (rows, self.decimals(frame, digits)?, values)
                    }
                    _ => (PREVIEW_ROWS, None, &args[..]),
                };
                let mut text = String::new();
                for (index, arg) in args.iter().enumerate() {
                    match arg {
                        // A table takes lines of its own.
                        Value::Table(plan) => {
                            if !text.is_empty() && !text.ends_with('\n') {
                                text.push('\n');
                            }
                            text.push_str(&self.show_table(frame, plan, shown, digits)?);
                        }
                        _ => {
                            if index > 0 && !text.ends_with('\n') {
                                text.push(' ');
                            }
                            match builtin {
                                Builtin::Echo => text.push_str(&arg.repr().to_string()),
                                _ => text.push_str(&arg.shown(digits).to_string()),
                            }
                        }
                    }
                }
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                self.write(frame, &text)?;
                if self.screen.is_some() {
                    self.flush(frame)?;
                }
                Ok(Value::Unit)
            }
            Builtin::Explain => {
                let text = if self.queries == Queries::Lineage {
                    crate::lineage::report(&table(0), "explain", None)
                } else {
                    explanation(&table(0))
                };
                self.write(frame, &text)?;
                Ok(Value::Unit)
            }
            Builtin::WriteCsv
            | Builtin::WriteParquet
            | Builtin::WriteJson
            | Builtin::WriteExcel
            | Builtin::WriteMarkdown
            | Builtin::WriteHtml
            | Builtin::WriteSqlite => {
                let (plan, path) = (table(0), path(1));
                if self.queries == Queries::Lineage {
                    let sink = match builtin {
                        Builtin::WriteCsv => "write_csv",
                        Builtin::WriteParquet => "write_parquet",
                        Builtin::WriteJson => "write_json",
                        Builtin::WriteExcel => "write_excel",
                        Builtin::WriteMarkdown => "write_markdown",
                        Builtin::WriteHtml => "write_html",
                        _ => "write_sql",
                    };
                    self.write(frame, &crate::lineage::report(&plan, sink, Some(&text(1))))?;
                    return Ok(Value::Unit);
                }
                if self.queries == Queries::Explain {
                    let text = explanation(&plan);
                    self.write(frame, &text)?;
                    return Ok(Value::Unit);
                }
                if *text(1) == *source::STANDARD {
                    return self.write_out(frame, builtin, &plan, &args);
                }
                // `write_sql` writes to a server when it is given the address of one.
                let server = match builtin {
                    Builtin::WriteSqlite => source::server(&text(1)),
                    _ => source::not_a_file(&text(1)).map_or(Ok(None), Err),
                };
                let server = match server {
                    Ok(server) => server,
                    Err(message) => return self.fail(frame, message),
                };
                if server.is_none() {
                    make_folder_of(&path);
                }
                self.flush(frame)?;
                let target = biggo_exec::Target::new(path, &*text(1));
                let written = match builtin {
                    Builtin::WriteCsv => {
                        let options = match csv_options(&text(2), &text(3)) {
                            Ok(options) => options,
                            Err(message) => return self.fail(frame, message),
                        };
                        match truth(4) {
                            true => biggo_exec::add_csv(&plan, &target, options),
                            false => biggo_exec::write_csv(&plan, &target, options),
                        }
                    }
                    Builtin::WriteParquet => biggo_exec::write_parquet(&plan, &target),
                    Builtin::WriteJson => match truth(2) {
                        true => biggo_exec::add_json(&plan, &target),
                        false => biggo_exec::write_json(&plan, &target),
                    },
                    Builtin::WriteExcel => {
                        let sheet = match &args[2] {
                            Value::Null => None,
                            _ => Some(text(2)),
                        };
                        biggo_exec::write_excel(&plan, &target, sheet.as_deref())
                    }
                    Builtin::WriteMarkdown => {
                        let digits = self.decimals(frame, &args[2])?;
                        biggo_exec::write_markdown(&plan, &target, digits)
                    }
                    Builtin::WriteHtml => {
                        let digits = self.decimals(frame, &args[2])?;
                        biggo_exec::write_html(&plan, &target, digits)
                    }
                    _ => match server {
                        Some(server) => {
                            biggo_exec::write_server(&plan, &server, &text(2), truth(3))
                        }
                        None => biggo_exec::write_sqlite(&plan, &target, &text(2), truth(3)),
                    },
                };
                match written {
                    Ok(()) => Ok(Value::Unit),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::WriteText => {
                if matches!(self.queries, Queries::Explain | Queries::Lineage) {
                    return Ok(Value::Unit);
                }
                let (written, shown) = (text(0), text(1));
                if let Some(message) = source::not_a_file(&shown) {
                    return self.fail(frame, message);
                }
                let encoding = match CsvOptions::output_encoding(&text(2)) {
                    Ok(encoding) => encoding,
                    Err(message) => return self.fail(frame, message),
                };
                if *shown == *source::STANDARD {
                    self.flush(frame)?;
                    let written = biggo_exec::text_to(&written, &mut self.out, encoding);
                    return self.was_written(frame, written);
                }
                let path = path(1);
                make_folder_of(&path);
                let target = biggo_exec::Target::new(path, &*shown);
                match biggo_exec::write_text(&written, &target, encoding, truth(3)) {
                    Ok(()) => Ok(Value::Unit),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::ReadText => {
                let shown = text(0);
                if let Some(message) = source::not_a_file(&shown) {
                    return self.fail(frame, message);
                }
                let encoding = match CsvOptions::encoding(&text(1)) {
                    Ok(encoding) => encoding,
                    Err(message) => return self.fail(frame, message),
                };
                match biggo_exec::read_text(&path(0), &shown_path(&*shown), encoding) {
                    Ok(text) => Ok(Value::Str(text.into())),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::Exists => Ok(Value::Bool(path(0).exists())),
            Builtin::ListFiles => match biggo_exec::list_files(&path(0), &shown_path(&*text(0))) {
                Ok(names) => Ok(Value::List(
                    names
                        .into_iter()
                        .map(|name| Value::Str(name.into()))
                        .collect(),
                )),
                Err(err) => self.refuse(frame, err),
            },
            Builtin::Collect => {
                let plan = table(0);
                self.before_query(frame, &plan)?;
                match biggo_exec::materialize(&plan) {
                    Ok(memory) => Ok(Value::Table(Arc::new(memory))),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::ToMarkdown | Builtin::ToHtml => {
                let plan = table(0);
                self.before_query(frame, &plan)?;
                let digits = self.decimals(frame, &args[1])?;
                let text = match builtin {
                    Builtin::ToMarkdown => biggo_exec::to_markdown(&plan, digits),
                    _ => biggo_exec::to_html(&plan, digits),
                };
                match text {
                    Ok(text) => Ok(Value::Str(text.into())),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::Count => {
                let plan = table(0);
                self.before_query(frame, &biggo_exec::count_plan(&plan))?;
                match biggo_exec::count(&plan) {
                    Ok(rows) => Ok(Value::Int(rows)),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::ToRows => Ok(Value::List(self.rows(frame, &table(0))?.into())),
            Builtin::OnlyRow => {
                let mut rows = self.rows(frame, &table(0))?;
                match (rows.pop(), rows.is_empty()) {
                    (Some(row), true) => Ok(row),
                    _ => self.fail(frame, "internal error: expected a table of one row"),
                }
            }
            Builtin::Scalar => {
                let plan = table(0);
                self.before_query(frame, &plan)?;
                // A second row is one too many, however many there are.
                let first = Arc::new(Plan::Limit {
                    input: plan,
                    skip: 0,
                    fetch: Some(2),
                });
                let mut rows = match biggo_exec::to_rows(&first) {
                    Ok(rows) => rows,
                    Err(err) => return self.refuse(frame, err),
                };
                let value = rows.pop().and_then(|mut row| row.pop());
                match (value, rows.is_empty()) {
                    (Some(value), true) => Ok(Value::from_scalar(value)),
                    (None, _) => self.fail(
                        frame,
                        "`scalar` takes a table of one row, and this one has none",
                    ),
                    (Some(_), false) => self.fail(
                        frame,
                        "`scalar` takes a table of one row, and this one has more",
                    ),
                }
            }
            Builtin::AssertUnique | Builtin::AssertNoNulls => {
                let found = table(1);
                if self.queries == Queries::Lineage {
                    self.write(frame, &crate::lineage::report(&found, "validate", None))?;
                    return Ok(args[0].clone());
                }
                if self.queries == Queries::Explain {
                    let text = explanation(&found);
                    self.write(frame, &text)?;
                    return Ok(args[0].clone());
                }
                self.flush(frame)?;
                let checked = match builtin {
                    Builtin::AssertUnique => biggo_exec::check_unique(&found),
                    _ => biggo_exec::check_no_nulls(&found, &table(2)),
                };
                match checked {
                    Ok(()) => Ok(args[0].clone()),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::DateRange => {
                let (first, last, whole_days) = match (&args[0], &args[1]) {
                    (Value::Date(first), Value::Date(last)) => {
                        let start = |day: &i32| i64::from(*day) * MICROS_PER_DAY;
                        (start(first), start(last), true)
                    }
                    (Value::DateTime(first), Value::DateTime(last)) => (*first, *last, false),
                    _ => unreachable!("the checker passes two dates or two datetimes here"),
                };
                let every = match &args[2] {
                    Value::Str(unit) => Every::named(unit),
                    Value::Duration(micros) => Ok(Every::Micros(*micros)),
                    other => unreachable!("the checker passes a unit here, not {other}"),
                };
                let moments = match every.and_then(|every| every.range(first, last, whole_days)) {
                    Ok(moments) => moments,
                    Err(message) => return self.fail(frame, message),
                };
                let value = |moment: i64| match whole_days {
                    true => Scalar::Date(moment.div_euclid(MICROS_PER_DAY) as i32),
                    false => Scalar::DateTime(moment),
                };
                let dtype = match whole_days {
                    true => DataType::Date,
                    false => DataType::DateTime,
                };
                let schema = Schema::new(vec![Field::new("date", ColType::required(dtype))]);
                let values = moments.into_iter().map(value).collect();
                match biggo_exec::from_column(&Arc::new(schema), values) {
                    Ok(table) => Ok(Value::Table(Arc::new(table))),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::Describe | Builtin::Histogram => {
                let plan = table(0);
                let bins = match builtin {
                    Builtin::Histogram => match int(2) {
                        bins @ 1..=MAX_BINS => bins as usize,
                        bins => {
                            let message = format!(
                                "`histogram` needs between 1 and {MAX_BINS} bins, but got {bins}"
                            );
                            return self.fail(frame, message);
                        }
                    },
                    _ => 0,
                };
                self.before_query(frame, &plan)?;
                let result = match builtin {
                    Builtin::Describe => biggo_exec::describe(&plan),
                    _ => biggo_exec::histogram(&plan, &text(1), bins),
                };
                match result {
                    Ok(summary) => Ok(Value::Table(Arc::new(summary))),
                    Err(err) => self.refuse(frame, err),
                }
            }
            Builtin::Len => Ok(Value::Int(match &args[0] {
                Value::List(items) => items.len() as i64,
                Value::Map(map) => map.len() as i64,
                other => unreachable!("the checker passes a list or a map here, not {other}"),
            })),
            Builtin::Range => {
                let (start, end) = (int(0), int(1));
                let count = end.saturating_sub(start).max(0);
                if count > MAX_RANGE {
                    let message = format!(
                        "`range` would make a list of {count} numbers; the most is {MAX_RANGE}"
                    );
                    return self.fail(frame, message);
                }
                Ok(Value::List((start..end).map(Value::Int).collect()))
            }
            Builtin::Keys | Builtin::Values => {
                let Value::Map(map) = &args[0] else {
                    unreachable!("the checker passes a map here");
                };
                let entries = map.entries().iter();
                Ok(Value::List(match builtin {
                    Builtin::Keys => entries.map(|(key, _)| key.to_value()).collect(),
                    _ => entries.map(|(_, value)| value.clone()).collect(),
                }))
            }
            Builtin::HasKey => {
                let (Value::Map(map), Some(key)) = (&args[0], Key::from_value(&args[1])) else {
                    unreachable!("the checker passes a map and a key here");
                };
                Ok(Value::Bool(map.get(&key).is_some()))
            }
            Builtin::List(op) => match crate::lists::list_op(op, args) {
                Ok(value) => Ok(value),
                Err(message) => self.fail(frame, message),
            },
            Builtin::Args => Ok(Value::List(self.args.clone())),
            Builtin::Env => match std::env::var(&*text(0)) {
                Ok(value) => Ok(Value::Str(value.into())),
                Err(std::env::VarError::NotPresent) => Ok(Value::Null),
                Err(std::env::VarError::NotUnicode(_)) => {
                    let message = format!("the environment variable {} is not text", text(0));
                    self.fail(frame, message)
                }
            },
            Builtin::Today | Builtin::Now => match self.clock() {
                Ok(now) if builtin == Builtin::Now => Ok(Value::DateTime(now)),
                Ok(now) => Ok(Value::Date(now.div_euclid(biggo_plan::dates::DAY) as i32)),
                Err(message) => self.fail(frame, message),
            },
            Builtin::Split => {
                let (whole, separator) = (text(0), text(1));
                let pieces = biggo_plan::text::split(&whole, &separator).into_iter();
                Ok(Value::List(
                    pieces.map(|piece| Value::Str(piece.into())).collect(),
                ))
            }
            Builtin::Fail => self.fail(frame, text(0).to_string()),
            Builtin::Assert => match (&args[0], args.get(1)) {
                (Value::Bool(true), _) => Ok(Value::Unit),
                (_, Some(message)) => self.fail(frame, format!("assertion failed: {message}")),
                (_, None) => self.fail(frame, "assertion failed"),
            },
            Builtin::AssertEq => {
                if let (Value::Table(left), Value::Table(right)) = (&args[0], &args[1]) {
                    // In explain mode, a query runs only for what the program does next.
                    if !matches!(self.queries, Queries::Explain | Queries::Lineage) {
                        self.same_tables(frame, left, right)?;
                    }
                    return Ok(Value::Unit);
                }
                if args[0].same(&args[1]) {
                    return Ok(Value::Unit);
                }
                let message = format!(
                    "assertion failed: the values differ\n  left:  {}\n  right: {}",
                    args[0].repr(),
                    args[1].repr()
                );
                self.fail(frame, message)
            }
            Builtin::MapList
            | Builtin::Filter
            | Builtin::Each
            | Builtin::Fold
            | Builtin::Put
            | Builtin::FromRows => {
                unreachable!("{builtin:?} is compiled to instructions of its own")
            }
        }
    }
}

/// The options of a CSV file to write. The checker has looked at those that are written out; one
/// that the program computed is looked at here.
fn csv_options(delimiter: &str, encoding: &str) -> std::result::Result<CsvOptions, String> {
    Ok(CsvOptions {
        delimiter: CsvOptions::delimiter(delimiter)?,
        encoding: CsvOptions::output_encoding(encoding)?,
    })
}

/// Makes the folder that a file is to be in. That this fails shows as failing to write the file.
fn make_folder_of(path: &Path) {
    if let Some(folder) = path.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
}

fn names(plan: &Plan) -> Arc<[Arc<str>]> {
    plan.schema().names().cloned().collect()
}

/// A row of a table as a record.
fn record(names: &Arc<[Arc<str>]>, row: Vec<Scalar>) -> Value {
    Value::Record(Rc::new(Record {
        names: names.clone(),
        values: row.into_iter().map(Value::from_scalar).collect(),
    }))
}

/// Describes a query: the plan as the program built it, and the plan that would run.
fn explanation(plan: &Arc<Plan>) -> String {
    let optimized = biggo_exec::optimize(plan);
    format!(
        "plan:\n{}optimized plan:\n{}\n",
        indent(plan),
        indent(&optimized)
    )
}

/// Queries as they ran, each with the time and the rows of its steps.
fn timings_text(timings: &[biggo_exec::Timings]) -> String {
    timings.iter().map(|query| format!("{query}\n")).collect()
}

fn indent(plan: &Plan) -> String {
    let text = plan.to_string();
    text.lines().map(|line| format!("  {line}\n")).collect()
}

/// Applies an arithmetic or comparison operator, or the last step of `and`/`or`. A null
/// operand makes the result null, except where one operand of `and`/`or` settles it.
fn apply(op: BinaryOp, left: &Value, right: &Value) -> std::result::Result<Value, String> {
    use BinaryOp::*;
    use Value::{Bool, Date, DateTime, Duration, Float, Int, List, Null, Str};
    let overflow = |what: &str| format!("{what} overflow");
    Ok(match (op, left, right) {
        (And, Bool(false), _) | (And, _, Bool(false)) => Bool(false),
        (Or, Bool(true), _) | (Or, _, Bool(true)) => Bool(true),
        (And | Or, Bool(_), Bool(right)) => Bool(*right),
        (_, Null, _) | (_, _, Null) => Null,
        (Add, Int(a), Int(b)) => Int(a.checked_add(*b).ok_or("integer overflow")?),
        (Sub, Int(a), Int(b)) => Int(a.checked_sub(*b).ok_or("integer overflow")?),
        (Mul, Int(a), Int(b)) => Int(a.checked_mul(*b).ok_or("integer overflow")?),
        (Rem, Int(_), Int(0)) => return Err("division by zero".into()),
        // Wrapping only matters for `i64::MIN % -1`, whose true result is 0.
        (Rem, Int(a), Int(b)) => Int(a.wrapping_rem(*b)),
        (Add, Str(a), Str(b)) => Str(format!("{a}{b}").into()),
        (Eq | Ne, Bool(a), Bool(b)) => Bool(compare(op, a.cmp(b))),
        (Eq | Ne | Lt | Le | Gt | Ge, Int(a), Int(b)) => Bool(compare(op, a.cmp(b))),
        (Eq | Ne | Lt | Le | Gt | Ge, Str(a), Str(b)) => Bool(compare(op, a.cmp(b))),
        (Eq | Ne | Lt | Le | Gt | Ge, Date(a), Date(b)) => Bool(compare(op, a.cmp(b))),
        (Eq | Ne | Lt | Le | Gt | Ge, DateTime(a), DateTime(b)) => Bool(compare(op, a.cmp(b))),
        (Eq | Ne | Lt | Le | Gt | Ge, Duration(a), Duration(b)) => Bool(compare(op, a.cmp(b))),
        (_, Value::Decimal(a), Value::Decimal(b)) => decimal_op(op, a.scaled(), b.scaled())?,
        // The time between two moments, and a moment a length of time away.
        (Sub, DateTime(a), DateTime(b)) => {
            Duration(a.checked_sub(*b).ok_or_else(|| overflow("duration"))?)
        }
        (Add, DateTime(a), Duration(b)) | (Add, Duration(b), DateTime(a)) => {
            DateTime(a.checked_add(*b).ok_or_else(|| overflow("datetime"))?)
        }
        (Sub, DateTime(a), Duration(b)) => {
            DateTime(a.checked_sub(*b).ok_or_else(|| overflow("datetime"))?)
        }
        (Add, Duration(a), Duration(b)) => {
            Duration(a.checked_add(*b).ok_or_else(|| overflow("duration"))?)
        }
        (Sub, Duration(a), Duration(b)) => {
            Duration(a.checked_sub(*b).ok_or_else(|| overflow("duration"))?)
        }
        (Add, List(a), List(b)) => List(a.iter().chain(b.iter()).cloned().collect()),
        // True if an item equals the value. Failing that, a null among the items leaves the
        // answer unknown, as it does for a chain of `==` joined by `or`.
        (In, value, List(items)) => {
            let mut unknown = false;
            for item in items.iter() {
                match apply(Eq, value, item)? {
                    Bool(true) => return Ok(Bool(true)),
                    Null => unknown = true,
                    _ => {}
                }
            }
            if unknown { Null } else { Bool(false) }
        }
        (_, Float(a), Float(b)) => float_op(op, *a, *b)?,
        // The checker converts ints that meet floats, except under `/`, which it leaves
        // to do the conversion itself.
        (_, Int(a), Int(b)) => float_op(op, *a as f64, *b as f64)?,
        (_, Int(a), Float(b)) => float_op(op, *a as f64, *b)?,
        (_, Float(a), Int(b)) => float_op(op, *a, *b as f64)?,
        _ => {
            return Err(format!(
                "internal error: cannot apply `{}` to {left} and {right}",
                op.symbol()
            ));
        }
    })
}

fn decimal_op(op: BinaryOp, a: i128, b: i128) -> std::result::Result<Value, String> {
    use BinaryOp::*;
    // A decimal holds 38 digits, six of them after the point.
    let exact = |value: Option<i128>| {
        let fits = value.filter(|value| value.unsigned_abs() < 10u128.pow(38));
        let decimal = fits.map(|value| Value::Decimal(Decimal::new(value)));
        decimal.ok_or_else(|| "decimal overflow".to_string())
    };
    Ok(match op {
        Add => exact(a.checked_add(b))?,
        Sub => exact(a.checked_sub(b))?,
        Mul => exact(scalar::decimal_mul(a, b))?,
        Div | Rem if b == 0 => return Err("division by zero".into()),
        Div => exact(scalar::decimal_div(a, b))?,
        Rem => exact(Some(a % b))?,
        Eq | Ne | Lt | Le | Gt | Ge => Value::Bool(compare(op, a.cmp(&b))),
        And | Or | Coalesce | In | NotIn => {
            return Err("internal error: logic on numbers".into());
        }
    })
}

fn float_op(op: BinaryOp, a: f64, b: f64) -> std::result::Result<Value, String> {
    use BinaryOp::*;
    Ok(match op {
        Add => Value::Float(a + b),
        Sub => Value::Float(a - b),
        Mul => Value::Float(a * b),
        Div => Value::Float(a / b),
        Rem => Value::Float(a % b),
        Eq | Ne | Lt | Le | Gt | Ge => Value::Bool(compare(op, scalar::float_cmp(a, b))),
        And | Or | Coalesce | In | NotIn => {
            return Err("internal error: logic on numbers".into());
        }
    })
}

fn compare(op: BinaryOp, ordering: Ordering) -> bool {
    match op {
        BinaryOp::Eq => ordering.is_eq(),
        BinaryOp::Ne => ordering.is_ne(),
        BinaryOp::Lt => ordering.is_lt(),
        BinaryOp::Le => ordering.is_le(),
        BinaryOp::Gt => ordering.is_gt(),
        BinaryOp::Ge => ordering.is_ge(),
        _ => unreachable!("not a comparison operator"),
    }
}
