//! Compares pipelines with the same pipelines in which `collect` stands after every step.
//!
//! The optimizer does not look through `collect`, so the second form computes each step as
//! it is written. The pipelines are made at random, but from fixed seeds, so that a failure
//! comes back when the test runs again. `BIGGO_PIPELINES=20000` tries more of them.

use std::fmt::Write;
use std::path::Path;

use biggo_eval::{Failure, Outcome, Session};

/// Random numbers that are the same on every run (SplitMix64).
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut bits = self.0;
        bits = (bits ^ (bits >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        bits = (bits ^ (bits >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((bits ^ (bits >> 31)) % limit as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Type {
    Int,
    Float,
    Str,
    Bool,
}

/// A column of the table that a pipeline has made so far.
#[derive(Clone, Debug)]
struct Column {
    name: String,
    ty: Type,
    nullable: bool,
}

/// The tables that the pipelines start from and join. `n` is zero in some rows and `word`
/// is no number in some, for conditions that stop the program. The floats are quarters,
/// whose sums are exact in every order.
const TABLES: &str = r#"
type A = { id: int, n: int, k: string?, word: string, x: float?, ok: bool }
let a: table<A> = from_rows([
    { id: 1, n: 0, k: "p", word: "12", x: 0.25, ok: true },
    { id: 2, n: 3, k: "q", word: "n/a", x: null, ok: false },
    { id: 3, n: 0, k: null, word: "7", x: 1.5, ok: true },
    { id: 4, n: 2, k: "p", word: " ", x: -2.0, ok: true },
    { id: 5, n: 3, k: "r", word: "30", x: 0.0, ok: false },
    { id: 6, n: 1, k: null, word: "n/a", x: null, ok: false },
    { id: 7, n: 5, k: "q", word: "5", x: 8.75, ok: true },
    { id: 7, n: 9, k: "p", word: "12", x: 0.25, ok: false },
])
type B = { id: int, w: string, m: int? }
let b: table<B> = from_rows([
    { id: 7, w: "x", m: 0 },
    { id: 2, w: "y", m: null },
    { id: 3, w: "x", m: 4 },
    { id: 9, w: "z", m: 0 },
    { id: 2, w: "z", m: 1 },
])
"#;

/// The table `a` as a file. No text of it is empty, as that would be a missing value.
const FILE: &str = "\
id,n,k,word,x,ok
1,0,p,12,0.25,true
2,3,q,n/a,,false
3,0,,7,1.5,true
4,2,p, ,-2.0,true
5,3,r,30,0.0,false
6,1,,n/a,,false
7,5,q,5,8.75,true
7,9,p,12,0.25,false
";

fn column(name: &str, ty: Type, nullable: bool) -> Column {
    Column {
        name: name.to_string(),
        ty,
        nullable,
    }
}

/// The columns of the table `a`.
fn start() -> Vec<Column> {
    vec![
        column("id", Type::Int, false),
        column("n", Type::Int, false),
        column("k", Type::Str, true),
        column("word", Type::Str, false),
        column("x", Type::Float, true),
        column("ok", Type::Bool, false),
    ]
}

struct Pipeline<'a> {
    random: &'a mut Random,
    columns: Vec<Column>,
    /// The steps after the source, each of which may be more than one call.
    steps: Vec<String>,
    /// How many columns have been named, so that each new name is unused.
    named: usize,
}

impl Pipeline<'_> {
    fn of(&mut self, ty: Type) -> Option<Column> {
        let found: Vec<Column> = self
            .columns
            .iter()
            .filter(|c| c.ty == ty)
            .cloned()
            .collect();
        (!found.is_empty()).then(|| self.random.pick(&found).clone())
    }

    fn any(&mut self) -> Column {
        self.random.pick(&self.columns).clone()
    }

    fn new_name(&mut self) -> String {
        self.named += 1;
        format!("c{}", self.named)
    }

    /// An int computed from the columns, which may be null and may stop the program.
    fn int(&mut self) -> String {
        let small = self.random.below(5);
        let (int, other) = (self.of(Type::Int), self.of(Type::Int));
        let text = self.of(Type::Str);
        match (self.random.below(8), int, other, text) {
            (7, Some(int), _, _) => self.matched(&int, Self::int),
            (6, Some(int), _, Some(text)) => format!(
                "recode({}, {{ \"p\": 1, \"12\": 2 }}, {})",
                text.name, int.name
            ),
            (0, Some(int), _, _) => format!("(12 % {})", int.name),
            (1, Some(int), Some(other), _) => format!("({} + {})", int.name, other.name),
            (2, _, _, Some(text)) => format!("to_int({})", text.name),
            (3, _, _, Some(text)) => format!("length({})", text.name),
            (_, Some(int), _, _) => int.name,
            _ => small.to_string(),
        }
    }

    /// A string computed from the columns, which may be null and may stop the program.
    fn text(&mut self) -> String {
        let (int, text) = (self.of(Type::Int), self.of(Type::Str));
        match (self.random.below(5), int, text) {
            (4, Some(int), _) => self.matched(&int, Self::text),
            (0, Some(int), _) => format!("cut({}, [0, 2, 7])", int.name),
            // An edge that depends on the data may come before the one below it.
            (1, Some(int), _) => format!(
                "cut({}, [{}, scalar(b |> agg(m = max(m))) ?? 0])",
                int.name,
                self.random.below(7)
            ),
            (2, _, Some(text)) => format!("json_get({}, \"a\") ?? \"none\"", text.name),
            (_, _, Some(text)) => {
                format!("recode({}, {{ \"p\": \"q\", \"q\": \"p\" }})", text.name)
            }
            _ => "\"p\"".to_string(),
        }
    }

    /// A `match` on the column `int`, with or without another one, whose arms give what
    /// `value` makes.
    fn matched(&mut self, int: &Column, value: fn(&mut Self) -> String) -> String {
        let name = &int.name;
        let (one, two, three) = (value(self), value(self), value(self));
        let low = self.random.below(4);
        let high = low + self.random.below(3);
        let guard = format!("({}) ?? false", self.condition(0));
        // One `match` may stand in an arm of another.
        let v = self.new_name();
        match (self.random.below(3), self.of(Type::Str)) {
            (0, Some(text)) => format!(
                "(match {{ f: {name}, g: {} }} {{ {{ f: {low} to {high}, g }} if {guard} => {one}, \
                 {{ g: \"p\" | \"12\", f }} => {two}, _ => {three} }})",
                text.name
            ),
            // Below the arm of null, 12 is divided by no null, and by no zero.
            (1, _) => format!(
                "(match if {guard} {{ {name} }} else {{ null }} {{ null => {one}, \
                 {v} if {v} != 0 and 12 % {v} == 0 => {two}, _ => {three} }})"
            ),
            _ => format!(
                "(match {name} {{ < {low} => {one}, {low} | 9 if {guard} => {two}, _ => {three} }})"
            ),
        }
    }

    /// A condition, which may be null and may stop the program.
    fn condition(&mut self, depth: usize) -> String {
        if depth > 0 && self.random.chance(45) {
            let (left, right) = (self.condition(depth - 1), self.condition(depth - 1));
            let op = if self.random.chance(65) { "and" } else { "or" };
            return format!("({left} {op} {right})");
        }
        let op = *self.random.pick(&["==", "!=", "<", ">="]);
        match self.random.below(8) {
            0 => {
                let column = self.any();
                match column.nullable {
                    true => format!("is_null({})", column.name),
                    false => "true".to_string(),
                }
            }
            1 => match self.of(Type::Bool) {
                Some(flag) => format!("not {}", flag.name),
                None => "false".to_string(),
            },
            2 => match self.of(Type::Str) {
                Some(text) => {
                    let value = *self.random.pick(&["p", "q", "n/a", " ", "x", "12"]);
                    format!("{} {op} \"{value}\"", text.name)
                }
                None => "1 < 2".to_string(),
            },
            3 => match self.of(Type::Float) {
                Some(number) => format!("{} {op} 0.25", number.name),
                None => "true".to_string(),
            },
            _ => format!("{} {op} {}", self.int(), self.random.below(4)),
        }
    }

    /// One to `most` different columns.
    fn some(&mut self, most: usize) -> Vec<Column> {
        let mut left = self.columns.clone();
        let count = 1 + self.random.below(most.min(left.len()));
        (0..count)
            .map(|_| left.remove(self.random.below(left.len())))
            .collect()
    }

    fn order(&mut self) -> String {
        let keys = self
            .some(2)
            .into_iter()
            .map(|key| match self.random.chance(50) {
                true => format!("desc({})", key.name),
                false => key.name,
            });
        keys.collect::<Vec<_>>().join(", ")
    }

    /// Named aggregates of the columns, and what they add to the row.
    fn aggregates(&mut self) -> (String, Vec<Column>) {
        let (mut calls, mut made) = (Vec::new(), Vec::new());
        for _ in 0..1 + self.random.below(3) {
            let name = self.new_name();
            let int = self.of(Type::Int);
            let source = self.any();
            let (call, ty, nullable) = match (self.random.below(8), int) {
                (7, _) => (format!("mode({})", source.name), source.ty, true),
                (0, Some(int)) => (format!("sum({})", int.name), Type::Int, int.nullable),
                (1, Some(int)) => (format!("max({})", int.name), Type::Int, true),
                (2, _) => (format!("first({})", source.name), source.ty, true),
                (3, _) => (format!("last({})", source.name), source.ty, true),
                (4, Some(int)) => (format!("mean({})", int.name), Type::Float, true),
                (5, _) => (format!("count_distinct({})", source.name), Type::Int, false),
                _ => ("count()".to_string(), Type::Int, false),
            };
            calls.push(format!("{name} = {call}"));
            made.push(column(&name, ty, nullable));
        }
        (calls.join(", "), made)
    }

    fn step(&mut self) {
        let step = match self.random.below(19) {
            0..=4 => format!("where({})", self.condition(2)),
            5 | 6 => {
                let name = self.new_name();
                let made = match self.random.below(3) {
                    0 => (format!("{name} = {}", self.int()), Type::Int),
                    1 => (format!("{name} = {}", self.text()), Type::Str),
                    _ => (format!("{name} = {}", self.condition(1)), Type::Bool),
                };
                self.columns.push(column(&name, made.1, true));
                format!("derive({})", made.0)
            }
            7 | 8 => format!("sort({})", self.order()),
            9 => {
                let kept = self.some(4);
                let (mut written, mut columns) = (Vec::new(), Vec::new());
                for old in kept {
                    if self.random.chance(30) {
                        let name = self.new_name();
                        written.push(format!("{name} = {}", old.name));
                        columns.push(Column { name, ..old });
                    } else {
                        written.push(old.name.clone());
                        columns.push(old);
                    }
                }
                self.columns = columns;
                format!("select({})", written.join(", "))
            }
            10 => {
                let call = *self.random.pick(&["take", "skip"]);
                format!("{call}({})", self.random.below(6))
            }
            11 => {
                let mut keys = self.some(2);
                let (calls, made) = self.aggregates();
                // A total has null in the columns that it sums over.
                let totals = self.random.chance(40) && !keys.iter().any(|key| key.nullable);
                for key in &mut keys {
                    key.nullable |= totals;
                }
                let names: Vec<&str> = keys.iter().map(|key| key.name.as_str()).collect();
                let totals = if totals { ", totals = true" } else { "" };
                let step = format!("group({}) |> agg({calls}{totals})", names.join(", "));
                self.columns = keys;
                self.columns.extend(made);
                step
            }
            12 => {
                let (calls, made) = self.aggregates();
                self.columns = made;
                format!("agg({calls})")
            }
            13 => {
                let (by, order) = (self.any(), self.order());
                let name = self.new_name();
                let call = match (self.random.below(5), self.of(Type::Int)) {
                    (0, Some(int)) => format!("sum({})", int.name),
                    (2, Some(int)) => format!("moving_max({}, 2)", int.name),
                    (3, _) => format!("moving_count({}, 3)", by.name),
                    (1, Some(int)) => format!("lag({})", int.name),
                    _ => "row_number()".to_string(),
                };
                self.columns.push(column(&name, Type::Int, true));
                format!(
                    "window(by = {}, order = [{order}], {name} = {call})",
                    by.name
                )
            }
            14 => {
                self.columns = self.some(2);
                let names: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
                format!("distinct({})", names.join(", "))
            }
            15 => {
                // The tables of a union have the same columns.
                if !self
                    .columns
                    .iter()
                    .map(|c| &c.name)
                    .eq(start().iter().map(|c| &c.name))
                {
                    return self.step();
                }
                let condition = self.condition(1);
                self.columns = start();
                format!("union(a |> where({condition}))")
            }
            16 => {
                let ty = self.any().ty;
                let same = self.columns.iter().filter(|c| c.ty == ty).count();
                let chosen: Vec<Column> = self
                    .columns
                    .iter()
                    .filter(|c| c.ty == ty)
                    .cloned()
                    .collect();
                if same < 2 {
                    return self.step();
                }
                let (name, value) = (self.new_name(), self.new_name());
                let nullable = chosen.iter().any(|c| c.nullable);
                self.columns.retain(|c| c.ty != ty);
                self.columns.push(column(&name, Type::Str, false));
                self.columns.push(column(&value, ty, nullable));
                let names: Vec<&str> = chosen.iter().map(|c| c.name.as_str()).collect();
                format!(
                    "unpivot({}, names = \"{name}\", values = \"{value}\")",
                    names.join(", ")
                )
            }
            17 => match self.of(Type::Str) {
                Some(text) if self.random.chance(50) => format!("explode({}, \"/\")", text.name),
                // The items of JSON lists, one of which may be broken.
                Some(text) => {
                    let list = self.new_name();
                    let broken = *self.random.pick(&["[2, 1]", "[2", "12"]);
                    self.columns.push(column(&list, Type::Str, true));
                    format!(
                        "derive({list} = recode({}, {{ \"p\": \"[12, null, \\\"p\\\"]\", \
                         \"q\": \"[]\", \"12\": \"[{{\\\"a\\\": 1}}]\", \"n/a\": \"{broken}\" }}, \
                         null)) |> explode({list}, json = true)",
                        text.name
                    )
                }
                None => return self.step(),
            },
            _ => {
                let taken = |name: &str| self.columns.iter().any(|c| c.name == name);
                if !taken("id") || taken("w") || taken("m") {
                    return self.step();
                }
                let how = *self
                    .random
                    .pick(&["inner", "left", "right", "full", "semi", "anti"]);
                let number = self.of(Type::Int).expect("`id` is an int").name;
                if matches!(how, "right" | "full") {
                    for old in &mut self.columns {
                        old.nullable |= old.name != "id";
                    }
                }
                let op = *self.random.pick(&[">=", ">", "<=", "<"]);
                let (mut right, mut by) = ("b".to_string(), "on = id".to_string());
                let kind = match how {
                    "inner" | "left" => self.random.below(8),
                    _ => 8,
                };
                match kind {
                    // The nearest row of `b`.
                    0 => by = format!("asof = id {op} id"),
                    1 => by = format!("on = id, asof = {number} {op} m"),
                    // A key that has two names.
                    2 => {
                        let name = self.new_name();
                        right = format!("b |> rename({name} = id)");
                        by = format!("on = {number} == {name}");
                        self.columns.push(column(&name, Type::Int, how != "inner"));
                    }
                    // Often there is a row that has two partners, or none.
                    3 => by = "on = id, expect = \"one\"".to_string(),
                    _ => {}
                }
                if !matches!(how, "semi" | "anti") {
                    self.columns.push(column("w", Type::Str, how != "inner"));
                    self.columns.push(column("m", Type::Int, true));
                }
                format!("join({right}, {by}, how = \"{how}\")")
            }
        };
        self.steps.push(step);
    }
}

/// The rows of `table`, or the message of the error that computing them stops with. The
/// table `file` holds what `a` does, and is read from a file.
fn rows(folder: &Path, table: &str) -> Result<String, String> {
    let program = format!("{TABLES}let file = read_csv<A>(\"a.csv\")\nto_rows({table})");
    let mut session = Session::new(Vec::new());
    session.vm().set_base_dir(folder);
    match session.run("pipeline.bgo", &program, Outcome::Returned) {
        Ok(value) => Ok(value.repr().to_string()),
        Err(Failure::Runtime(error)) => Err(error.message.clone()),
        Err(failure) => panic!("{program}\n{}", failure.render()),
    }
}

#[test]
fn pipelines_mean_what_their_steps_mean() {
    let tries = std::env::var("BIGGO_PIPELINES").ok();
    let tries: u64 = tries.map_or(1500, |tries| tries.parse().unwrap());
    let folder = std::env::temp_dir().join(format!("biggo-pipelines-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.csv"), FILE).unwrap();
    let (mut wrong, mut compared) = (String::new(), 0);
    for seed in 0..tries {
        let random = &mut Random(seed);
        let steps = 2 + random.below(5);
        let mut pipeline = Pipeline {
            random,
            columns: start(),
            steps: Vec::new(),
            named: 0,
        };
        (0..steps).for_each(|_| pipeline.step());
        let steps = pipeline.steps;
        let source = if seed % 2 == 0 { "a" } else { "file" };
        let whole = format!("{source} |> {}", steps.join(" |> "));
        let collected = steps.iter().fold("a".to_string(), |input, step| {
            format!("collect({input} |> {step})")
        });
        // Where a step fails, the optimizer may leave out what failed, or fail another way.
        let Ok(right) = rows(&folder, &collected) else {
            continue;
        };
        compared += 1;
        let got = rows(&folder, &whole);
        if got.as_ref() != Ok(&right) {
            let got = got.unwrap_or_else(|message| format!("error: {message}"));
            write!(
                wrong,
                "seed {seed}: {whole}\n  gives {got}\n  not   {right}\n"
            )
            .unwrap();
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(wrong.is_empty(), "{wrong}");
    assert!(
        compared > tries / 2,
        "only {compared} of {tries} pipelines ran"
    );
}
