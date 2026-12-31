use crate::{Failure, Outcome, Queries, Session};

struct Repl(Session<Vec<u8>>);

impl Repl {
    fn new() -> Self {
        Repl(Session::new(Vec::new()))
    }

    /// Runs `source`; returns the `repr` of its value, or the message of its first error.
    fn run(&mut self, source: &str) -> Result<String, String> {
        match self.0.run("test.bgo", source, Outcome::Returned) {
            Ok(value) => Ok(value.repr().to_string()),
            Err(Failure::Static(errors)) => Err(errors.diagnostics[0].message.clone()),
            Err(Failure::Runtime(error)) => Err(error.message.clone()),
        }
    }

    fn output(&mut self) -> String {
        String::from_utf8(std::mem::take(self.0.vm().output())).unwrap()
    }
}

fn eval(source: &str) -> String {
    match Repl::new().run(source) {
        Ok(value) => value,
        Err(message) => panic!("{source:?} failed: {message}"),
    }
}

fn fails(source: &str) -> String {
    match Repl::new().run(source) {
        Ok(value) => panic!("{source:?} should fail, but gave {value}"),
        Err(message) => message,
    }
}

fn ok(value: &str) -> Result<String, String> {
    Ok(value.to_string())
}

fn err(message: &str) -> Result<String, String> {
    Err(message.to_string())
}

#[test]
fn integer_arithmetic() {
    assert_eq!(eval("1 + 2 * 3"), "7");
    assert_eq!(eval("10 - 4 - 3"), "3");
    assert_eq!(eval("-(2 + 3)"), "-5");
    assert_eq!(eval("-7 % 3"), "-1");
    assert_eq!(eval("3000000000 * 2"), "6000000000");
    assert_eq!(fails("7 % 0"), "division by zero");
    assert_eq!(fails("9223372036854775807 + 1"), "integer overflow");
    assert_eq!(fails("-9223372036854775807 - 2"), "integer overflow");
    assert_eq!(fails("9223372036854775807 * 2"), "integer overflow");
}

#[test]
fn division_is_always_float() {
    assert_eq!(eval("7 / 2"), "3.5");
    assert_eq!(eval("6 / 3"), "2.0");
    assert_eq!(eval("1 / 0"), "inf");
}

#[test]
fn ints_widen_to_floats() {
    assert_eq!(eval("1 + 2.5"), "3.5");
    assert_eq!(eval("2 * 3.0"), "6.0");
    assert_eq!(eval("7.5 % 2"), "1.5");
    assert_eq!(eval("-1.5"), "-1.5");
    assert_eq!(eval("1 == 1.0"), "true");
    assert_eq!(eval("1 < 1.5"), "true");
    assert_eq!(eval("let x: float = 1\nx"), "1.0");
    assert_eq!(eval("let xs: list<float> = [1, 2]\nxs"), "[1.0, 2.0]");
    assert_eq!(eval("let n = 3\nlet x: float? = n\nx"), "3.0");
    assert_eq!(eval("fn half(x: float) -> float { x / 2 }\nhalf(3)"), "1.5");
    assert_eq!(eval("if true { 1 } else { 2.5 }"), "1.0");
}

#[test]
fn comparisons() {
    assert_eq!(eval("1 < 2"), "true");
    assert_eq!(eval("2 <= 1"), "false");
    assert_eq!(eval("3 != 3"), "false");
    assert_eq!(eval(r#""a" < "b""#), "true");
    assert_eq!(eval(r#""ab" == "ab""#), "true");
    assert_eq!(eval("@2026-01-31 < @2026-02-01"), "true");
    assert_eq!(eval("@2026-01-01 >= @2026-01-01"), "true");
    assert_eq!(eval("true != false"), "true");
}

#[test]
fn strings_concatenate() {
    assert_eq!(eval(r#""data" + "lake""#), r#""datalake""#);
}

#[test]
fn operators_reject_mismatched_types() {
    assert_eq!(
        fails(r#"1 + "a""#),
        "cannot apply `+` to int and string; `f\"{a} {b}\"` puts values of any type into one \
         string, and `to_int(s)` and `to_float(s)` make a number of a string"
    );
    assert!(fails(r#"1 < "a""#).starts_with("cannot apply `<` to int and string; `to_int(s)`"));
    assert_eq!(fails("true < false"), "cannot apply `<` to bool and bool");
    assert_eq!(
        fails("[1] == [1]"),
        "cannot apply `==` to list<int> and list<int>"
    );
    assert_eq!(fails("@2026-01-01 - 1"), "cannot apply `-` to date and int");
    assert_eq!(fails("1 and true"), "cannot apply `and` to int and bool");
    assert_eq!(fails(r#"-"a""#), "cannot negate string");
    assert_eq!(fails("not 1"), "`not` expects a bool, found int");
}

#[test]
fn null_propagates_through_operators() {
    let maybe = "let x: int? = null\n";
    assert_eq!(eval("null + 1"), "null");
    assert_eq!(eval("1 / null"), "null");
    assert_eq!(eval(&format!("{maybe}x < 1")), "null");
    assert_eq!(eval(&format!("{maybe}x == x")), "null");
    assert_eq!(eval(&format!("{maybe}-x")), "null");
    assert_eq!(eval("not null"), "null");
    assert_eq!(
        fails(&format!("{maybe}x == null")),
        "comparing with `null` always gives null; use `is_null(...)` to test for null"
    );
    assert_eq!(eval(&format!("{maybe}is_null(x)")), "true");
    assert_eq!(eval("is_null(1)"), "false");
}

#[test]
fn coalesce_replaces_null() {
    assert_eq!(eval("null ?? 3"), "3");
    assert_eq!(eval("2 ?? 3"), "2");
    assert_eq!(eval("null ?? null ?? 4"), "4");
    assert_eq!(eval("null ?? null"), "null");
    assert_eq!(eval("let x: int? = null\nx ?? 2.5"), "2.5");
    assert_eq!(
        fails(r#"1 ?? "a""#),
        "`??` needs a value and a fallback of one type, found int and string"
    );
}

#[test]
fn logic_is_three_valued() {
    let cases = [
        ("true and true", "true"),
        ("true and false", "false"),
        ("false and true", "false"),
        ("true and null", "null"),
        ("null and true", "null"),
        ("null and false", "false"),
        ("false and null", "false"),
        ("null and null", "null"),
        ("false or false", "false"),
        ("false or true", "true"),
        ("true or false", "true"),
        ("false or null", "null"),
        ("null or false", "null"),
        ("null or true", "true"),
        ("true or null", "true"),
        ("null or null", "null"),
        ("not true", "false"),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn right_operand_is_skipped_when_it_cannot_matter() {
    assert_eq!(eval("false and 1 % 0 == 0"), "false");
    assert_eq!(eval("true or 1 % 0 == 0"), "true");
    assert_eq!(eval("1 ?? 1 % 0"), "1");
    assert_eq!(fails("null and 1 % 0 == 0"), "division by zero");
    assert_eq!(fails("true and 1 % 0 == 0"), "division by zero");
}

#[test]
fn if_chooses_a_branch() {
    assert_eq!(eval(r#"if 1 < 2 { "yes" } else { "no" }"#), r#""yes""#);
    assert_eq!(eval("if false { 1 } else if false { 2 } else { 3 }"), "3");
    assert_eq!(eval("if true { print(1) }"), "()");
    assert_eq!(
        fails("if true { 1 }"),
        "this value is not used, as an `if` without `else` gives none"
    );
    assert_eq!(fails("if 1 { 2 }"), "a condition must be a bool, found int");
    assert_eq!(
        fails("let c: bool? = null\nif c { 2 }"),
        "this condition can be null; say what null means, for example with `?? false`"
    );
    assert_eq!(
        fails(r#"if true { 1 } else { "a" }"#),
        "the branches of an `if` must have one type, found int and string"
    );
}

#[test]
fn a_value_that_nothing_uses_is_reported() {
    let program = |source: &str| {
        let mut session = Session::new(Vec::new());
        match session.run("test.bgo", source, Outcome::Unused) {
            Ok(_) => Vec::new(),
            Err(Failure::Static(errors)) => {
                let texts = errors.diagnostics.iter().map(|diagnostic| {
                    let written = &source[diagnostic.span.range()];
                    format!("{written}: {}", diagnostic.message)
                });
                texts.collect()
            }
            Err(Failure::Runtime(error)) => vec![format!("at run time: {}", error.message)],
        }
    };
    // What a line does counts: a call of the program's own functions may do something.
    for fine in [
        "print(1)",
        "fn f() -> int { 1 }\nf()",
        "fn save(x: int) -> bool { x > 0 }\nlet ok = true\nok and save(1)",
        "let x: int? = 1\nx ?? fail(\"no\")",
        "each([1], fn(x) { x + 1 })",
        "if 1 > 2 { print(1) } else { print(2) }",
        "match 1 {\n  1 => print(1)\n  _ => print(2)\n}",
        "assert_eq(1, 1)",
    ] {
        assert_eq!(program(fine), [""; 0], "{fine}");
    }
    let shown = "this value is not used; to show it, give it to `print`";
    let block = "this value is not used; the value of a block is that of its last statement";
    let table = "this table is not used; to show it, add `|> print()`";
    for (source, said) in [
        ("1 + 2", vec![format!("1 + 2: {shown}")]),
        ("let x = 1\nx\nprint(x)", vec![format!("x: {shown}")]),
        (
            "let x = 1\nx == 2",
            vec![
                "x == 2: this comparison is not used; `==` compares, and `let name = value` \
                 gives a name a value"
                    .to_string(),
            ],
        ),
        (
            "let t = from_rows([{ a: 1 }])\nt |> where(a > 0)",
            vec![format!("t |> where(a > 0): {table}")],
        ),
        (
            "fn f(x: int) -> int {\n  x + 1\n  x * 2\n}",
            vec![format!("x + 1: {block}")],
        ),
        (
            "fn f() { print(1) }\nf",
            vec!["f: this function is not called; a call has parentheses, as in `f()`".into()],
        ),
        (
            "let a = 1\nif a > 1 { a } else { a + 1 }",
            vec![format!("a: {shown}")],
        ),
        // Lines that were meant to be one expression are reported once.
        (
            "let a = 1\nlet b = a\n  + 2\n  - 3\n  - 4\nprint(b)",
            vec![
                "- 3: this value is not used, as a line that begins with `-` starts a new \
                 statement; to go on from the line above, put the whole expression in \
                 parentheses, or move the `-` to the end of the line above"
                    .to_string(),
            ],
        ),
        (
            "fn net(gross: int, tax: int) -> int {\n  gross\n  - tax\n}",
            vec![
                "gross: this value is not used, as the next line begins with `-`, which starts a \
                 new statement; put the whole expression in parentheses, or move the `-` to the \
                 end of this line"
                    .to_string(),
            ],
        ),
    ] {
        assert_eq!(program(source), said, "{source}");
    }
}

#[test]
fn let_and_block_scopes() {
    assert_eq!(eval("let x = 1"), "()");
    assert_eq!(eval("let x = 1\nlet x = x + 1\nx"), "2");
    assert_eq!(
        eval("let x = 1\nlet y = {\n  let x = 10\n  x + 1\n}\nx + y"),
        "12"
    );
    assert_eq!(
        eval("let a = {\n  let b = 2\n  let c = b * 3\n  [b, c]\n}\na"),
        "[2, 6]"
    );
    assert_eq!(fails("y"), "undefined name `y`");
    assert_eq!(fails("{ let inner = 1 }\ninner"), "undefined name `inner`");
    assert_eq!(fails(r#"let x: int = "a""#), "expected int, found string");
    assert_eq!(
        fails("let x = null"),
        "cannot tell which type this `null` has; annotate the variable, as in `let x: int? = null`"
    );
}

#[test]
fn lists_and_strings_print_as_literals() {
    assert_eq!(eval("[1, 2.5, null]"), "[1.0, 2.5, null]");
    assert_eq!(eval("[[true], []]"), "[[true], []]");
    assert_eq!(eval(r#"["a", "b"]"#), r#"["a", "b"]"#);
    assert_eq!(eval("[@2026-01-01]"), "[@2026-01-01]");
    assert_eq!(
        fails(r#"[1, "a"]"#),
        "the elements of a list must have one type, found int and string"
    );
    let thai = r#""ร้าน \"A\"\n""#;
    assert_eq!(eval(thai), thai);
}

#[test]
fn calls_user_functions() {
    let sub = "fn sub(a: int, b: int) -> int { a - b }\n";
    assert_eq!(eval(&format!("{sub}sub(10, 1)")), "9");
    assert_eq!(eval(&format!("{sub}sub(b = 1, a = 10)")), "9");
    assert_eq!(eval(&format!("{sub}sub(10, b = 1)")), "9");
    assert_eq!(eval(&format!("{sub}10 |> sub(1) |> sub(b = 2)")), "7");
    assert_eq!(eval("fn nothing() {}\nnothing()"), "()");
    // Arguments are evaluated as written, even when named ones go to other parameters.
    let mut repl = Repl::new();
    let source = "fn show(n: int) -> int {\n  print(n)\n  n\n}\n\
                  fn sub(a: int, b: int) -> int { a - b }\n\
                  sub(b = show(1), a = show(10))";
    assert_eq!(repl.run(source), ok("9"));
    assert_eq!(repl.output(), "1\n10\n");
}

#[test]
fn functions_recurse_and_are_hoisted() {
    let fib = "fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }";
    assert_eq!(eval(&format!("{fib}\nfib(15)")), "610");
    assert_eq!(
        eval("let r = twice(4)\nfn twice(n: int) -> int { n * 2 }\nr"),
        "8"
    );
    let parity = "fn is_even(n: int) -> bool { if n == 0 { true } else { is_odd(n - 1) } }\n\
                  fn is_odd(n: int) -> bool { if n == 0 { false } else { is_even(n - 1) } }";
    assert_eq!(eval(&format!("{parity}\nis_even(10)")), "true");
}

#[test]
fn return_types_are_inferred_when_possible() {
    assert_eq!(eval("fn double(n: int) { n * 2 }\ndouble(4)"), "8");
    let unknown = "the return type of `f` is not known here; declare it with `-> type`";
    assert_eq!(fails("fn f(n: int) { f(n) }"), unknown);
    assert_eq!(fails("let x = f(1)\nfn f(n: int) { n }"), unknown);
    assert_eq!(
        fails(r#"fn g() -> int { "a" }"#),
        "`g` is declared to return int, but its body has type string"
    );
}

#[test]
fn functions_are_values() {
    let inc = "fn inc(n: int) -> int { n + 1 }\n";
    assert_eq!(eval(&format!("{inc}let f = inc\nf(1)")), "2");
    assert_eq!(eval(&format!("{inc}let f = inc\nf(n = 4)")), "5");
    assert_eq!(eval(&format!("{inc}inc")), "<fn inc>");
    // A built-in function is not a value, but a function that calls it is.
    assert_eq!(
        fails("let show = print"),
        "`print` is a built-in function, which can only be called; \
         to pass it along, wrap it in a function: `fn(x) { print(x) }`"
    );
    assert_eq!(eval("map([\"a\"], fn(s) { upper(s) })"), "[\"A\"]");
    assert_eq!(fails("nowhere"), "undefined name `nowhere`");
}

#[test]
fn reports_bad_calls() {
    let f = "fn f(a: int, b: int) -> int { a + b }\n";
    let fails_with_f = |call: &str| fails(&format!("{f}{call}"));
    assert_eq!(fails_with_f("f(1)"), "missing argument `b` in call to `f`");
    assert_eq!(
        fails_with_f("f(1, 2, 3)"),
        "too many arguments: `f` takes 2"
    );
    assert_eq!(
        fails_with_f("1 |> f(2, 3)"),
        "too many arguments: `f` takes 2"
    );
    assert_eq!(
        fails_with_f("f(1, c = 2)"),
        "`f` has no parameter named `c`; it takes a, b"
    );
    assert_eq!(
        fails_with_f("f(1, a = 2)"),
        "argument `a` is given more than once"
    );
    assert_eq!(
        fails_with_f("f(1, b = 2, b = 3)"),
        "argument `b` is given more than once"
    );
    assert_eq!(
        fails_with_f("f<int>(1, 2)"),
        "`f` does not take type arguments"
    );
    assert_eq!(
        fails_with_f(r#"f("x", 2)"#),
        "`f` expects int for `a`, found string"
    );
    assert_eq!(
        fails("let n = 5\nn(1)"),
        "`n` is not a function; it has type int"
    );
    assert_eq!(fails("nope(1)"), "undefined function `nope`");
    assert_eq!(
        fails("print(x = 1)"),
        "`print` has no argument `x`; it takes rows, decimals"
    );
    assert_eq!(
        fails("fn none() {}\n1 |> none()"),
        "too many arguments: `none` takes 0"
    );
    assert_eq!(
        fails("let x = 1\nx.y"),
        "a value of type int has no field `y`"
    );
    assert_eq!(
        fails("fn where(x: int) -> int { x }"),
        "`where` is a built-in function; choose another name"
    );
}

#[test]
fn scoping_is_lexical() {
    let caller_locals_are_invisible = "let x = 1\n\
        fn get() -> int { x }\n\
        fn shadow() -> int {\n  let x = 2\n  get()\n}\n\
        shadow()";
    assert_eq!(eval(caller_locals_are_invisible), "1");
    assert_eq!(
        eval("let x = 1\nfn id(x: int) -> int { x }\nid(5) + x"),
        "6"
    );
    assert_eq!(
        fails("fn outer() { fn inner() {} }\ninner()"),
        "undefined function `inner`"
    );
    // A function sees the variables defined above it, not those that come later.
    assert_eq!(
        fails("fn f() -> int { later }\nlet later = 1\nf()"),
        "undefined name `later`"
    );
    assert_eq!(
        fails("let a = f()\nlet b = 1\nfn f() -> int { b }"),
        "`b` is used before it has a value"
    );
}

#[test]
fn nested_functions_capture_their_scope() {
    let captures = "fn make(n: int) -> int {\n\
        \x20 let base = n * 10\n\
        \x20 fn add(m: int) -> int { base + m + n }\n\
        \x20 add(1)\n\
        }\n\
        make(2)";
    assert_eq!(eval(captures), "23");

    // A capture is the value at the declaration; a later `let` does not change it.
    let by_value = "fn outer() -> int {\n\
        \x20 let a = 1\n\
        \x20 fn get() -> int { a }\n\
        \x20 let a = 2\n\
        \x20 get() + a\n\
        }\n\
        outer()";
    assert_eq!(eval(by_value), "3");

    let recursion = "fn sum_to(n: int) -> int {\n\
        \x20 fn go(i: int, acc: int) -> int {\n\
        \x20   if i > n { acc } else { go(i + 1, acc + i) }\n\
        \x20 }\n\
        \x20 go(1, 0)\n\
        }\n\
        sum_to(10)";
    assert_eq!(eval(recursion), "55");

    let two_levels = "fn a(x: int) -> int {\n\
        \x20 fn b(y: int) -> int {\n\
        \x20   fn c(z: int) -> int { x + y + z }\n\
        \x20   c(3)\n\
        \x20 }\n\
        \x20 b(2)\n\
        }\n\
        a(1)";
    assert_eq!(eval(two_levels), "6");
}

#[test]
fn scalar_functions_work_on_single_values() {
    assert_eq!(eval(r#"lower("ABC") + upper("def")"#), r#""abcDEF""#);
    assert_eq!(eval(r#"length("ร้าน")"#), "4");
    assert_eq!(eval(r#"contains("data lake", "lake")"#), "true");
    assert_eq!(eval(r#"starts_with("data", "lake")"#), "false");
    assert_eq!(eval(r#"trim("  x ")"#), r#""x""#);
    assert_eq!(
        eval("year(@2026-10-08) * 10000 + month(@2026-10-08) * 100 + day(@2026-10-08)"),
        "20261008"
    );
    assert_eq!(eval("round(2.567, 2)"), "2.57");
    assert_eq!(eval("round(2.5)"), "3.0");
    assert_eq!(eval("floor(2.5) + ceil(2.5) + sqrt(16)"), "9.0");
    assert_eq!(eval("abs(-3)"), "3");
    assert_eq!(eval("abs(-3.5)"), "3.5");
    assert_eq!(eval("to_int(3.9)"), "3");
    assert_eq!(eval("to_int(-3.9)"), "-3");
    assert_eq!(eval(r#"to_int("42") + 1"#), "43");
    assert_eq!(eval(r#"to_float("1.5")"#), "1.5");
    assert_eq!(
        eval("to_string(42) + to_string(1.5) + to_string(@2026-01-01)"),
        r#""421.52026-01-01""#
    );
    assert_eq!(eval("let x: string? = null\nlower(x)"), "null");
    assert!(Repl::new().run(r#"to_int("x")"#).is_err());
    assert_eq!(fails("lower(1)"), "`lower` expects a string, found int");
    assert_eq!(
        fails("sum(1)"),
        "`sum` can only be used inside `agg` or `window`"
    );
}

#[test]
fn print_writes_a_line() {
    let mut repl = Repl::new();
    let source = "print(\"a\", 1, 2.0, [1.5, 2.5], null, @2026-01-01)\nprint()\nprint(\"ร้าน\")";
    assert_eq!(repl.run(source), ok("()"));
    assert_eq!(repl.output(), "a 1 2.0 [1.5, 2.5] null 2026-01-01\n\nร้าน\n");
}

#[test]
fn definitions_persist_and_later_ones_shadow() {
    let mut repl = Repl::new();
    assert_eq!(
        repl.run("let x = 2\nfn double(n: int) -> int { n * x }"),
        ok("()")
    );
    assert_eq!(repl.run("double(21)"), ok("42"));
    // A new `x` is a new variable; `double` keeps the one it was checked against.
    assert_eq!(repl.run("let x = \"three\""), ok("()"));
    assert_eq!(repl.run("double(21)"), ok("42"));
    assert_eq!(repl.run("x"), ok("\"three\""));
    assert_eq!(repl.run("fn double(n: int) -> int { n * 2 + 1 }"), ok("()"));
    assert_eq!(repl.run("double(1)"), ok("3"));
}

#[test]
fn an_error_leaves_the_session_usable() {
    let mut repl = Repl::new();
    let failing = "let kept = 1\n\
        fn f(n: int) -> int {\n  if true {\n    let y = n\n    y % 0\n  } else { 0 }\n}\n\
        f(1)";
    assert_eq!(repl.run(failing), Err("division by zero".to_string()));
    assert_eq!(
        repl.run("kept + f(0 - 1) * 0"),
        Err("division by zero".to_string())
    );
    assert_eq!(repl.run("kept + 1"), ok("2"));
    // An entry that does not check defines nothing.
    assert_eq!(
        repl.run("let fresh = 1\nlet bad: string = fresh"),
        Err("expected string, found int".to_string())
    );
    assert_eq!(repl.run("fresh"), Err("undefined name `fresh`".to_string()));
}

#[test]
fn errors_point_into_the_module_that_failed() {
    let mut repl = Repl::new();
    repl.run("fn bad(n: int) -> int {\n  n % 0\n}").unwrap();
    let Err(failure) = repl.0.run("later.bgo", "bad(7)", Outcome::Returned) else {
        panic!("expected a runtime error");
    };
    assert_eq!(
        failure.render(),
        "error: division by zero\n --> test.bgo:2:3\n  |\n2 |   n % 0\n  |   ^^^^^\n"
    );
}

/// What biggo shows of the error that stops `source`.
fn shown(repl: &mut Repl, source: &str) -> String {
    match repl.0.run("test.bgo", source, Outcome::Unused) {
        Ok(_) => panic!("{source:?} should fail"),
        Err(failure) => failure.render(),
    }
}

#[test]
fn an_error_in_a_query_shows_the_expression_and_the_row() {
    let shown = |source: &str| shown(&mut Repl::new(), source);
    let rows = "let t = from_rows([{ id: 1, text: \"12\" }, { id: 2, text: \"1,200\" }])\n";
    assert_eq!(
        shown(&format!(
            "{rows}let read = t |> derive(n = 1 + to_int(text))\nprint(read)"
        )),
        "\
error: cannot convert '1,200' to an int
 --> test.bgo:2:32
  |
2 | let read = t |> derive(n = 1 + to_int(text))
  |                                ^^^^^^^^^^^^
  = in the row with text = \"1,200\"
  = `try_to_int` gives null instead, and `parse_number` reads it as 1200.0
  = the query runs at line 3
"
    );
    // A function that is used on columns stands in the query itself, where it is called.
    let rows = "let t = from_rows([{ a: 1, b: 2 }, { a: 3, b: 0 }])\n";
    let shares = "fn share(part: int, whole: int) -> int { part % whole }\n";
    assert_eq!(
        shown(&format!(
            "{rows}{shares}print(t |> where(share(a, b) >= 0))"
        )),
        "\
error: division by zero
 --> test.bgo:3:18
  |
3 | print(t |> where(share(a, b) >= 0))
  |                  ^^^^^^^^^^^
  = in the row with a = 3, b = 0
"
    );
    // An aggregate is about all the rows of a group.
    assert_eq!(
        shown("print(from_rows([{ n: 9223372036854775807 }, { n: 1 }]) |> agg(total = sum(n)))"),
        "\
error: integer overflow
 --> test.bgo:1:72
  |
1 | print(from_rows([{ n: 9223372036854775807 }, { n: 1 }]) |> agg(total = sum(n)))
  |                                                                        ^^^^^^
"
    );
    // Of many columns, those that a division divides by are shown first.
    let row = "from_rows([{ a: 1, b: 2, c: 3, d: 4, e: 0 }])";
    assert_eq!(
        shown(&format!(
            "let sum = {row} |> select(n = (a + b + c + d) % e)\nprint(sum)"
        ))
        .lines()
        .nth(5),
        Some("  = in the row with a = 1, b = 2, c = 3, e = 0")
    );
    let long = "x".repeat(100);
    let row = format!("from_rows([{{ text: \"{long}\" }}])");
    let cut = format!("  = in the row with text = \"{}...\"", long.split_at(60).0);
    let shown = shown(&format!("print({row} |> select(n = to_int(text)))"));
    assert_eq!(shown.lines().nth(5), Some(&*cut));
}

#[test]
fn an_error_in_a_query_of_another_file_shows_both() {
    let mut repl = Repl::new();
    let source = "fn read(rows: table<{ text: string }>) -> table<{ n: int }> {\n  \
                  rows |> select(n = to_int(text))\n}\n";
    provide(&mut repl, "lib/read.bgo", source);
    let program = "import \"lib/read.bgo\"\nprint(read(from_rows([{ text: \"x\" }])))";
    let expected = "\
error: cannot convert 'x' to an int
 --> lib/read.bgo:2:22
  |
2 |   rows |> select(n = to_int(text))
  |                      ^^^^^^^^^^^^
  = in the row with text = \"x\"
  = `try_to_int` gives null instead
  = the query runs at test.bgo:2
";
    assert_eq!(shown(&mut repl, program), expected);
}

#[test]
fn an_error_of_one_value_says_what_to_write_instead() {
    let expected = "\
error: cannot convert 'x' to an int
 --> test.bgo:1:7
  |
1 | print(to_int(\"x\"))
  |       ^^^^^^^^^^^
  = `try_to_int` gives null instead
";
    assert_eq!(shown(&mut Repl::new(), "print(to_int(\"x\"))"), expected);
}

#[test]
fn deep_recursion_works_up_to_a_limit() {
    let count = "fn depth(n: int) -> int { if n == 0 { 0 } else { 1 + depth(n - 1) } }";
    assert_eq!(eval(&format!("{count}\ndepth(50000)")), "50000");
    assert_eq!(
        fails("fn forever(n: int) -> int { forever(n + 1) }\nforever(0)"),
        "stack overflow: the program recurses too deeply"
    );
}

#[test]
fn echo_prints_the_last_value() {
    let mut repl = Repl(Session::new(Vec::new()));
    for entry in [
        "let x = 2",
        "x * 21",
        "\"hi\"",
        "print(\"hi\")",
        "[1.5, 2.5]",
    ] {
        repl.0.run("<repl>", entry, Outcome::Shown).unwrap();
    }
    assert_eq!(repl.output(), "42\n\"hi\"\nhi\n[1.5, 2.5]\n");
}

#[test]
fn lambdas_and_the_loops_that_call_them() {
    assert_eq!(eval("let f = fn(x: int) { x + 1 }\nf(2)"), "3");
    assert_eq!(eval("map([1, 2, 3], fn(x) { x * 2 })"), "[2, 4, 6]");
    assert_eq!(
        eval("filter(range(10), fn(x) { x % 3 == 0 })"),
        "[0, 3, 6, 9]"
    );
    assert_eq!(eval("fold([1, 2, 3], 10, fn(sum, x) { sum + x })"), "16");
    assert_eq!(eval("let k = 5\nmap([1], fn(x) { x + k })"), "[6]");
    assert_eq!(eval("map(range(0), fn(x) { x })"), "[]");
    assert_eq!(eval("range(5, 2)"), "[]");
    assert_eq!(eval("range(-2, 1)"), "[-2, -1, 0]");
    let compose = "fn compose(f: fn(int) -> int, g: fn(int) -> int) -> fn(int) -> int {\n  \
                   fn(x) { g(f(x)) }\n}\n";
    assert_eq!(
        eval(&format!(
            "{compose}compose(fn(x) {{ x + 1 }}, fn(x) {{ x * 10 }})(2)"
        )),
        "30"
    );
    assert_eq!(
        fails("range(100000000)"),
        "`range` would make a list of 100000000 numbers; the most is 10000000"
    );
    assert_eq!(eval("each([1, 2], fn(x) { x })"), "()");
}

#[test]
fn an_error_inside_a_loop_leaves_the_session_usable() {
    let mut repl = Repl::new();
    assert_eq!(
        repl.run("map([1, 0], fn(x) { map([x], fn(y) { 1 % y }) })"),
        Err("division by zero".to_string())
    );
    assert_eq!(repl.run("map([1, 2], fn(x) { x + 1 })"), ok("[2, 3]"));
}

#[test]
fn match_tests_its_arms_in_order() {
    assert_eq!(
        eval("match 2 { 1 => \"a\", 2 | 3 => \"b\", _ => \"c\" }"),
        "\"b\""
    );
    assert_eq!(
        eval("match 9 { 1 => \"a\", 2 | 3 => \"b\", _ => \"c\" }"),
        "\"c\""
    );
    assert_eq!(
        eval("let x: int? = null\nmatch x { 1 => 1, null => 0, _ => 2 }"),
        "0"
    );
    // A null matches no value: it falls through to `_`.
    assert_eq!(eval("let x: int? = null\nmatch x { 1 => 1, _ => 2 }"), "2");
    assert_eq!(eval("match 1 + 1 { 2 => 1.5, _ => 2 }"), "1.5");
    assert_eq!(eval("match false { true => 1, false => 2 }"), "2");
}

#[test]
fn records_and_maps() {
    assert_eq!(eval("{ a: 1, b: \"x\" }"), "{a: 1, b: \"x\"}");
    assert_eq!(eval("let r = { a: 1, b: { c: [1, 2] } }\nr.b.c[1]"), "2");
    assert_eq!(eval("{ \"k\": 1 }[\"k\"]"), "1");
    assert_eq!(eval("{ \"k\": 1 }[\"other\"]"), "null");
    assert_eq!(eval("{ 1: \"a\", 2: \"b\" }[2]"), "\"b\"");
    assert_eq!(eval("keys(put({ true: 1 }, false, 2))"), "[true, false]");
    assert_eq!(
        eval("let m: map<string, float> = {}\nput(m, \"a\", 1)"),
        "{\"a\": 1.0}"
    );
    assert_eq!(
        eval("let m: map<date, int> = { @2026-01-01: 1 }\nm[@2026-01-01]"),
        "1"
    );
    assert_eq!(eval("[10, 20, 30][-1]"), "30");
    assert_eq!(eval("[1] + [2.5]"), "[1.0, 2.5]");
    assert_eq!(
        fails("[10, 20][2]"),
        "index 2 is out of range for a list of 2 items"
    );
    assert_eq!(
        fails("[10, 20][-3]"),
        "index -3 is out of range for a list of 2 items"
    );
    // A variable keeps its type; only what is written out converts part by part.
    assert_eq!(
        fails("let r = { a: 1 }\nlet s: { a: float } = r"),
        "expected {a: float}, found {a: int}"
    );
    // A value fits a type that only allows null in more places.
    assert_eq!(
        eval("let xs = [1, 2]\nlet ys: list<int?> = xs\nys"),
        "[1, 2]"
    );
    assert_eq!(
        eval("let r = { a: 1, b: [\"x\"] }\nlet s: { a: int?, b: list<string?> }? = r\ns"),
        "{a: 1, b: [\"x\"]}"
    );
    assert_eq!(
        eval("fn head(xs: list<int?>) -> int? { xs[0] }\nhead(range(2, 4))"),
        "2"
    );
    assert_eq!(
        fails("let xs: list<int?> = [1]\nlet ys: list<int> = xs"),
        "expected list<int>, found list<int?>"
    );
}

/// `put` and `merge` change a map in place where nobody else can see it, and only there.
#[test]
fn a_changed_map_leaves_the_others_as_they_are() {
    // Each body follows `let m = { "a": 1 }` in a function, whose variables can be moved out of.
    let maps = [
        (r#"let n = put(m, "a", 2)"#, r#"[{"a": 1}, {"a": 2}]"#),
        (r#"let n = merge(m, { "a": 2 })"#, r#"[{"a": 1}, {"a": 2}]"#),
        (
            r#"let o = m
            let n = put(o, "a", 2)"#,
            r#"[{"a": 1}, {"a": 2}]"#,
        ),
        (r#"let n = put([m][0], "a", 2)"#, r#"[{"a": 1}, {"a": 2}]"#),
        (
            r#"let r = { m: m }
            let n = put(r.m, "a", len(r.m) + 1)"#,
            r#"[{"a": 1}, {"a": 2}]"#,
        ),
        // A variable that only one of two branches reads for the last time.
        (
            r#"let n = if len(m) == 1 { put(m, "a", 2) } else { m }"#,
            r#"[{"a": 1}, {"a": 2}]"#,
        ),
        // Functions that capture it, that get it, and that give it back.
        (
            r#"let n = map([2, 3], fn(x) { put(m, "a", x) })[1]"#,
            r#"[{"a": 1}, {"a": 3}]"#,
        ),
        (
            r#"let same = fn(o: map<string, int>) { o }
            let n = put(same(m), "a", 2)"#,
            r#"[{"a": 1}, {"a": 2}]"#,
        ),
        (
            r#"let n = fold([1, 2], m, fn(o, x) { put(o, "a", (o["a"] ?? 0) + x) })"#,
            r#"[{"a": 1}, {"a": 4}]"#,
        ),
    ];
    for (body, value) in maps {
        let whole = "list<map<string, int>>";
        let source =
            format!("fn f() -> {whole} {{\nlet m = {{ \"a\": 1 }}\n{body}\n[m, n]\n}}\nf()");
        assert_eq!(eval(&source), value, "{body}");
        // The same with variables of the module.
        let source = format!("let m = {{ \"a\": 1 }}\n{body}\n[m, n]");
        assert_eq!(eval(&source), value, "{body}");
    }
    // An argument that is given twice.
    let source = r#"
        fn two(m: map<string, int>, n: map<string, int>) -> list<int> {
          let o = put(m, "b", 2)
          [len(n), len(o)]
        }
        fn f() -> list<int> {
          let m = { "a": 1 }
          two(m, m)
        }
        f()"#;
    assert_eq!(eval(source), "[1, 2]");
    // The right side of `and` may not run, and `m` is read after it.
    let source = r#"
        fn f(c: bool) -> int {
          let m = { "a": 1 }
          if c and len(put(m, "b", 2)) == 3 { 0 } else { len(m) }
        }
        [f(true), f(false)]"#;
    assert_eq!(eval(source), "[1, 1]");
}

/// To copy the map for each entry would take minutes.
#[test]
fn a_map_grows_in_time_that_grows_with_it() {
    let source = "len(fold(range(0, 300000), { 0: 0 }, fn(m, x) { put(m, x, x) }))";
    assert_eq!(eval(source), "300000");
    let source =
        "len(fold(range(0, 100000), { 0: 0 }, fn(m, x) { merge(m, put({ 0: 0 }, x, x)) }))";
    assert_eq!(eval(source), "100000");
}

#[test]
fn decimals_are_exact() {
    assert_eq!(eval("0.1d + 0.2d"), "0.3d");
    assert_eq!(eval("1.10d * 3"), "3.3d");
    assert_eq!(eval("1d / 3"), "0.333333d");
    assert_eq!(eval("2d / 3"), "0.666667d");
    assert_eq!(eval("7.5d % 2"), "1.5d");
    assert_eq!(eval("1.5d + 1.5"), "3.0");
    assert_eq!(eval("1.5d < 2"), "true");
    assert_eq!(eval("-(1.5d)"), "-1.5d");
    assert_eq!(eval("let x: decimal? = null\nx + 1"), "null");
    assert_eq!(fails("1d % 0"), "division by zero");
    assert_eq!(
        fails("99999999999999999999999999999999d * 10"),
        "decimal overflow"
    );
}

#[test]
fn datetimes_and_durations() {
    assert_eq!(
        eval("@2026-01-01T10:00:00 + hours(26)"),
        "@2026-01-02T12:00:00"
    );
    assert_eq!(
        eval("@2026-01-02T00:00:00 - @2026-01-01T12:00:00"),
        "12:00:00"
    );
    assert_eq!(eval("@2026-01-02 - @2026-01-01"), "1d 00:00:00");
    assert_eq!(eval("@2026-01-01 + minutes(1.5)"), "@2026-01-01T00:01:30");
    assert_eq!(eval("days(2) - hours(1) > days(1)"), "true");
    assert_eq!(eval("@2026-01-01T00:00:00 == @2026-01-01"), "true");
    assert_eq!(eval("total_seconds(minutes(2))"), "120.0");
    assert_eq!(eval("hour(@2026-01-01T23:59:00)"), "23");
    assert_eq!(eval("to_date(@2026-01-01T23:59:00)"), "@2026-01-01");
}

fn provide(repl: &mut Repl, path: &str, source: &str) {
    repl.0
        .provide(std::path::Path::new(path), source.to_string());
}

#[test]
fn an_imported_file_is_loaded_once() {
    let mut repl = Repl::new();
    provide(
        &mut repl,
        "lib/a.bgo",
        "import \"b.bgo\"\nlet a = b + 1\nprint(\"a\")",
    );
    provide(
        &mut repl,
        "lib/b.bgo",
        "let b = 1\nfn twice(x: int) -> int { x * 2 }\nprint(\"b\")",
    );
    let main = "import \"lib/a.bgo\"\nimport \"lib/../lib/b.bgo\"\ntwice(a + b)";
    assert_eq!(repl.run(main), ok("6"));
    assert_eq!(repl.output(), "b\na\n");
    assert_eq!(repl.run("import \"lib/a.bgo\"\na"), ok("2"));
    assert_eq!(repl.output(), "");
}

/// A file that is imported with a name has a scope of its own, and is loaded once all the same.
#[test]
fn an_imported_file_with_a_name_keeps_its_names() {
    let mut repl = Repl::new();
    provide(&mut repl, "base.bgo", "let n = 1\nprint(\"base\")");
    let geo = "import \"base.bgo\"\nimport \"unit.bgo\" as unit\nlet size = n + unit.n\n\
               type Size = { n: int }\nfn more(n: int) -> int { n + size }\nprint(\"geo\")";
    provide(&mut repl, "geo.bgo", geo);
    provide(&mut repl, "unit.bgo", "let n = 10\nprint(\"unit\")");

    // The names of the files that it imports without a name are its own.
    let main = "import \"geo.bgo\" as geo\nlet n = 5\n[n, geo.n, geo.size, geo.more(n)]";
    assert_eq!(repl.run(main), ok("[5, 1, 11, 16]"));
    assert_eq!(repl.output(), "base\nunit\ngeo\n");
    // Those of the files that have a name there are not.
    assert_eq!(
        repl.run("geo.unit"),
        err("`geo` has no `unit`; it has n, more, size")
    );
    assert_eq!(repl.run("unit.n"), err("undefined name `unit`"));
    assert_eq!(
        repl.run("size"),
        err("undefined name `size`; did you mean `geo.size`?")
    );

    // Without a name, the files that are loaded already join the scope.
    assert_eq!(repl.run("import \"geo.bgo\"\n[n, size]"), ok("[1, 11]"));
    assert_eq!(repl.run("let s: Size = { n: 2 }\ns.n"), ok("2"));
    assert_eq!(
        repl.run("import \"base.bgo\" as again\nlet n = 7\n[n, again.n]"),
        ok("[7, 1]")
    );
    assert_eq!(repl.run("import \"base.bgo\"\nn"), ok("7"));
    // A name can be given to something else later.
    assert_eq!(repl.run("let again = { n: 3 }\nagain.n"), ok("3"));
    assert_eq!(repl.run("import \"unit.bgo\" as again\nagain.n"), ok("10"));
    assert_eq!(repl.output(), "");
}

/// A file sees the names of the one that imports it only where it shares their scope.
#[test]
fn an_imported_file_with_a_name_sees_its_own_imports() {
    let mut repl = Repl::new();
    provide(&mut repl, "a.bgo", "let n = 1");
    provide(&mut repl, "b.bgo", "let m = n + 1");
    assert_eq!(
        repl.run("import \"a.bgo\"\nimport \"b.bgo\" as b"),
        err("undefined name `n`")
    );
    assert_eq!(repl.run("import \"a.bgo\"\nimport \"b.bgo\"\nm"), ok("2"));
    // The failure left nothing behind.
    provide(&mut repl, "c.bgo", "import \"a.bgo\" as one\nlet c = one.n");
    assert_eq!(repl.run("import \"c.bgo\"\nc"), ok("1"));
    assert_eq!(repl.run("one.n"), err("undefined name `one`"));

    // A file whose statements failed has not been loaded, whatever it is called.
    provide(&mut repl, "late.bgo", "let x = [1][5]\nlet y = 2");
    let late = "import \"late.bgo\" as late\nlate.y";
    assert!(repl.run(late).is_err());
    provide(&mut repl, "late.bgo", "let y = 3");
    assert_eq!(repl.run(late), ok("3"));
}

/// What a function for any type is for certain types stays in the session, unless the source
/// that needs it fails.
#[test]
fn a_function_for_any_type_is_made_for_those_it_is_called_with() {
    let mut repl = Repl::new();
    let declared = "let n = 1\nfn plus<T>(x: T) { x + n }\nlet n = 100\nplus(1)";
    // It sees what is declared above it, whatever the names mean later.
    assert_eq!(repl.run(declared), ok("2"));
    assert_eq!(repl.run("let n = 5\nplus(1) + plus(1.5)"), ok("4.5"));
    assert_eq!(repl.run("plus(2d) + oops"), err("undefined name `oops`"));
    assert!(repl.run("plus(2d) + [1][5]").is_err());
    assert_eq!(repl.run("plus(2d)"), ok("3d"));
    let text = "`plus` cannot be used with `T` = string: cannot apply `+` to string and int; \
                `f\"{a} {b}\"` puts values of any type into one string, and `to_int(s)` and \
                `to_float(s)` make a number of a string";
    assert_eq!(repl.run("plus(\"a\")"), err(text));
    assert_eq!(repl.run("plus(\"a\")"), err(text));
    assert_eq!(
        repl.run("fn plus<T>(x: T) { x + x }\nplus(\"a\")"),
        ok("\"aa\"")
    );
    assert_eq!(repl.run("plus(1)"), ok("2"));

    // One that is declared below waits for its declaration, with all that it needs.
    let below = "let x = [one(1), one(2)]\nfn one<T>(x: T) -> T { two(x) }\nlet y = one(3)\n\
                 fn two<T>(x: T) -> T { three(x) }\nfn three<T>(x: T) -> T { x }\n\
                 [y, x[0]]";
    assert_eq!(repl.run(below), ok("[3, 1]"));
    assert_eq!(
        repl.run("let x = four(\"a\")\nfn four<T>(x: T) -> T { -x }"),
        err("`four` cannot be used with `T` = string: cannot negate string")
    );
    assert!(repl.run("four(1)").is_err());
    // A global that has no value yet when it is called is found out when it runs.
    let early = "let x = five(1)\nlet n = 1\nfn five<T>(x: T) -> T { x + n }";
    assert_eq!(repl.run(early), err("`n` is used before it has a value"));
}

/// The files that declare functions for any type, and those that call them.
#[test]
fn a_function_for_any_type_belongs_to_its_file() {
    let mut repl = Repl::new();
    let lib = "let n = 10\ntype Pair = { a: int }\nfn add<T>(x: T) { x + n }\n\
               fn pair<T>(x: T) -> { a: T, b: Pair } { { a: x, b: { a: 1 } } }";
    provide(&mut repl, "lib.bgo", lib);
    provide(
        &mut repl,
        "user.bgo",
        "import \"lib.bgo\" as l\nlet a = l.add(1)",
    );
    let main = "import \"user.bgo\"\nimport \"lib.bgo\" as lib\nlet n = 0\n\
                [a, lib.add(1), lib.add(2)]";
    assert_eq!(repl.run(main), ok("[11, 11, 12]"));
    assert_eq!(repl.run("lib.pair(1).b.a + map([1], lib.add)[0]"), ok("12"));
    assert_eq!(
        repl.run("add(1)"),
        err("undefined function `add`; did you mean `lib.add`?")
    );
    // In a scope that files share, it sees the names of those before it.
    provide(&mut repl, "shared.bgo", "fn shared<T>(x: T) { [x, x + n] }");
    assert_eq!(
        repl.run("import \"lib.bgo\"\nimport \"shared.bgo\"\nshared(1)"),
        ok("[1, 11]")
    );
}

#[test]
fn import_errors() {
    assert_eq!(
        fails("import \"nowhere.bgo\""),
        "there is no file `nowhere.bgo`"
    );
    assert_eq!(
        fails("let x = 1\nimport \"nowhere.bgo\""),
        "there is no file `nowhere.bgo`"
    );

    let mut repl = Repl::new();
    provide(&mut repl, "a.bgo", "import \"b.bgo\"");
    provide(&mut repl, "b.bgo", "import \"a.bgo\"");
    assert_eq!(
        repl.run("import \"a.bgo\""),
        Err(
            "`a.bgo` is in the middle of being imported; files cannot import each other in a \
             circle"
                .to_string()
        )
    );

    provide(&mut repl, "late.bgo", "let x = 1");
    assert_eq!(
        repl.run("let y = 2\nimport \"late.bgo\""),
        Err("imports come before everything else in a file".to_string())
    );

    // The errors of an imported file are its own, and say where it was imported.
    provide(&mut repl, "lib/bad.bgo", "let x: int = \"text\"");
    provide(&mut repl, "via.bgo", "import \"lib/bad.bgo\"");
    let Err(Failure::Static(errors)) = repl.0.run(
        "main.bgo",
        "let z = 0\n\nimport \"via.bgo\"",
        Outcome::Unused,
    ) else {
        panic!("the import should fail");
    };
    assert_eq!(errors.name, "lib/bad.bgo");
    assert_eq!(errors.diagnostics[0].message, "expected int, found string");
    assert_eq!(errors.import.map(|span| span.start), Some(11));
    // A file that failed is not remembered as loaded.
    provide(&mut repl, "lib/bad.bgo", "let fixed = 7");
    assert_eq!(repl.run("import \"via.bgo\"\nfixed"), ok("7"));
}

#[test]
fn assertions() {
    assert_eq!(eval("assert(true)"), "()");
    assert_eq!(fails("assert(1 > 2)"), "assertion failed");
    assert_eq!(fails("assert(1 > 2, \"no\")"), "assertion failed: no");
    assert_eq!(eval("assert_eq([1.0, 2.0], [1, 2])"), "()");
    assert_eq!(
        fails("assert_eq({ a: 1 }, { a: 2 })"),
        "assertion failed: the values differ\n  left:  {a: 1}\n  right: {a: 2}"
    );
    assert_eq!(
        fails("assert_eq(from_rows([{ a: 1 }, { a: 2 }]), from_rows([{ a: 1 }]))"),
        "assertion failed: the left table has 2 rows but the right one has 1"
    );
}

#[test]
fn named_arguments_follow_positional_ones_in_function_calls() {
    let f = "fn f(a: int, b: int) -> int { a - b }\n";
    assert_eq!(eval(&format!("{f}f(5, b = 1)")), "4");
    assert_eq!(
        fails(&format!("{f}f(b = 1, 5)")),
        "positional arguments must come before named arguments"
    );
    // The columns of a table operation come in the order they are written.
    assert_eq!(
        eval("to_rows(from_rows([{ a: 1, c: 3 }]) |> select(a, b = a + 1, c))"),
        "[{a: 1, b: 2, c: 3}]"
    );
}

/// Values are copied all the time, so they must stay small: a decimal is kept as bytes for
/// that reason, where an `i128` would widen every value.
#[test]
fn values_are_three_words_wide() {
    assert_eq!(std::mem::size_of::<crate::Value>(), 24);
}

/// The virtual machine computes the common scalar functions itself; the engine computes all
/// of them. Both must give the same value, or the same error, for the same call.
#[test]
fn scalar_functions_agree_with_the_engine() {
    let prelude = "let n: int? = null\nlet s: string? = null\nlet x: float? = null\n";
    let calls = [
        "recode(\"a\", { \"a\": 1, \"b\": 2 })",
        "recode(\"c\", { \"a\": 1, \"b\": 2 })",
        "recode(\"c\", { \"a\": 1, \"b\": 2 }, 3)",
        "recode(\"c\", { \"a\": 1, \"b\": 2 }, 0.5)",
        "recode(\"a\", { \"a\": 1 }, n)",
        "recode(\"b\", { \"a\": 1 }, n)",
        "recode(\"a\", { \"a\": n }, 3)",
        "recode(s, { \"a\": 1 }, 3)",
        "recode(2, { 1: @2026-01-01, 2: @2026-02-01 })",
        "recode(1 == 1, { true: 1.5d, false: 0d })",
        "recode(@2026-01-01, { @2026-01-01: \"new year\" }, \"another day\")",
        "is_null(1)",
        "is_null(n)",
        "is_null(s)",
        "to_string(42)",
        "to_string(-7)",
        "to_string(\"x\")",
        "to_string(true)",
        "to_string(@2026-01-02)",
        "to_string(@2026-01-02T03:04:05.5)",
        "to_string(hours(1.5))",
        "to_string(1.50d)",
        "to_string(1.5)",
        "to_string(1e21)",
        "to_string(0.00001)",
        "to_string(0.000099)",
        "to_string(0.0001)",
        "to_string(0.0000099)",
        "to_string(1e15)",
        "to_string(1e16)",
        "to_string(-0.0)",
        "to_string(0.0 / 0.0)",
        "to_string(-1.0 / 0.0)",
        "concat(1, \"a\", 2.5, true, @2026-01-02, n, s)",
        "concat(n)",
        "concat(@2026-01-02T03:04:05, hours(1.5), 1.50d)",
        "to_string(n)",
        "to_int(3.9)",
        "to_int(-3.9)",
        "to_int(true)",
        "to_int(19.99d)",
        "to_int(-19.99d)",
        "to_int(7)",
        "to_int(1e30)",
        "to_int(-1e30)",
        "to_int(0.0 / 0.0)",
        "to_int(\"42\")",
        "to_int(\"4x\")",
        "to_int(x)",
        "to_float(2)",
        "to_float(2.5d)",
        "to_float(1.5)",
        "to_float(\"1e3\")",
        "to_decimal(3)",
        "to_decimal(1.5d)",
        "to_decimal(0.1)",
        "abs(-3)",
        "abs(-2.5)",
        "abs(-9223372036854775807 - 1)",
        "abs(-1.5d)",
        "abs(n)",
        "floor(2.7)",
        "floor(-2.7)",
        "floor(3)",
        "ceil(2.1)",
        "sqrt(2)",
        "sqrt(-1)",
        "sqrt(2.25d)",
        "round(2.5)",
        "round(-2.5)",
        "round(0.5)",
        "round(3.14159, 2)",
        "round(1234.5, -2)",
        "round(2, 1)",
        "round(2.345d, 2)",
        "round(1e300, 400)",
        "round(0.5, -400)",
        "round(x, 2)",
        "length(\"ภาษาไทย\")",
        "length(\"\")",
        "length(s)",
        "lower(\"AbC ÄÖ\")",
        "upper(\"abc ß\")",
        "trim(\"  a b \\t\")",
        "upper(s)",
        "contains(\"biggo\", \"gg\")",
        "contains(\"biggo\", \"\")",
        "contains(\"biggo\", \"x\")",
        "contains(s, \"a\")",
        "starts_with(\"biggo\", \"big\")",
        "starts_with(\"biggo\", \"go\")",
        "ends_with(\"biggo\", \"go\")",
        "ends_with(\"a\", \"ab\")",
        "substring(\"hello\", 1)",
        "substring(\"hello\", 1, 3)",
        "substring(\"hello\", -3)",
        "substring(\"hello\", -9, 2)",
        "substring(\"hello\", 9)",
        "substring(\"hello\", 2, -1)",
        "substring(\"ภาษาไทย\", 2, 3)",
        "substring(\"hello\", -9223372036854775807 - 1, 9223372036854775807)",
        "substring(s, 1)",
        "substring(\"hello\", n)",
        "substring(\"hello\", 1, n)",
        "replace(\"a-b-c\", \"-\", \"+\")",
        "replace(\"abc\", \"\", \"x\")",
        "replace(\"aaa\", \"a\", \"\")",
        "replace(s, \"a\", \"b\")",
        "replace(\"abc\", \"a\", s)",
        "split_part(\"a,b,c\", \",\", 0)",
        "split_part(\"a,b,c\", \",\", -1)",
        "split_part(\"a,b,c\", \",\", 3)",
        "split_part(\"a,b,c\", \",\", -4)",
        "split_part(\"abc\", \"\", 0)",
        "split_part(\"abc\", \"\", 1)",
        "split_part(\"a,b\", \",\", n)",
        "pad_left(\"7\", 3, \"0\")",
        "pad_left(\"7\", 3)",
        "pad_right(\"ab\", 5, \"xyz\")",
        "pad_right(\"hello\", 3)",
        "pad_left(\"a\", 4, \"\")",
        "pad_left(\"é\", 3, \"ü\")",
        "pad_left(\"a\", 2000000)",
        "pad_right(\"a\", n)",
        "pad_left(\"a\", 3, s)",
        "index_of(\"hello\", \"l\")",
        "index_of(\"hello\", \"z\")",
        "index_of(\"größe\", \"ß\")",
        "index_of(\"abc\", \"\")",
        "index_of(s, \"a\")",
        "regex_match(\"order-123\", \"[0-9]+\")",
        "regex_match(\"order\", \"^[0-9]+$\")",
        "regex_match(s, \"a\")",
        "regex_match(\"a\", s)",
        "regex_extract(\"order-123\", \"([a-z]+)-([0-9]+)\", 2)",
        "regex_extract(\"order-123\", \"[0-9]+\")",
        "regex_extract(\"order\", \"[0-9]+\")",
        "regex_extract(\"ab\", \"(a)|(b)\", 2)",
        "regex_replace(\"a1b22\", \"[0-9]+\", \"#\")",
        "regex_replace(\"2026-01\", \"(\\\\d+)-(\\\\d+)\", \"$2/$1\")",
        "regex_replace(\"abc\", \"b\", s)",
        "pow(2, 10)",
        "pow(2.5, -1.5)",
        "pow(-8, 1.0 / 3)",
        "pow(0, 0)",
        "pow(n, 2)",
        "exp(1)",
        "exp(710)",
        "ln(0)",
        "ln(-1)",
        "ln(2.718281828)",
        "log10(1000)",
        "log10(0.001)",
        "log2(1024)",
        "log(81, 3)",
        "log(8, 0.5)",
        "log(x, 2)",
        "sin(1)",
        "cos(1)",
        "tan(1)",
        "asin(0.5)",
        "asin(2)",
        "acos(0.5)",
        "atan(1)",
        "atan2(1, -1)",
        "atan2(0, 0)",
        "degrees(3.14159)",
        "radians(180)",
        "is_nan(0.0 / 0.0)",
        "is_nan(1)",
        "is_nan(x)",
        "is_finite(1.0 / 0.0)",
        "is_finite(2)",
        "sign(-5)",
        "sign(0)",
        "sign(2.5)",
        "sign(0.0)",
        "sign(-0.0)",
        "sign(0.0 / 0.0)",
        "sign(-1.5d)",
        "sign(0d)",
        "sign(n)",
        "div(7, 2)",
        "div(-7, 2)",
        "div(7, -2)",
        "div(1, 0)",
        "div(-9223372036854775807 - 1, -1)",
        "div(n, 2)",
        "div(2, n)",
        "trunc(2.789)",
        "trunc(-2.789)",
        "trunc(-2.789, 1)",
        "trunc(1234.5, -2)",
        "trunc(2.789d, 2)",
        "trunc(-2.789d)",
        "trunc(5, 1)",
        "trunc(1e300, 400)",
        "trunc(x, 1)",
        "greatest(1, 5, 3)",
        "least(1, 5, 3)",
        "greatest(1, 2.5)",
        "least(\"b\", \"a\")",
        "greatest(@2026-01-01, @2026-03-01)",
        "greatest(@2026-01-01, @2026-01-01T10:00:00)",
        "greatest(1.5d, 2)",
        "least(0.0 / 0.0, 1.0)",
        "greatest(0.0 / 0.0, 1.0)",
        "greatest(1, n)",
        "least(n, 1, 2)",
        "greatest(hours(1), minutes(90))",
        "null_if(5, 5)",
        "null_if(5, 6)",
        "null_if(\"N/A\", \"N/A\")",
        "null_if(5, n)",
        "null_if(n, 5)",
        "null_if(-999.0, -999)",
        "null_if(1.50d, 1.5d)",
        "null_if(@2026-01-01, @2026-01-01)",
        "try_to_int(\"42\")",
        "try_to_int(\"4x\")",
        "try_to_int(\" 42\")",
        "try_to_int(3.9)",
        "try_to_int(-3.9)",
        "try_to_int(1e30)",
        "try_to_int(0.0 / 0.0)",
        "try_to_int(19.99d)",
        "try_to_int(true)",
        "try_to_int(s)",
        "try_to_float(\"1e3\")",
        "try_to_float(\"abc\")",
        "try_to_float(2)",
        "try_to_float(2.5d)",
        "try_to_decimal(\"1.25\")",
        "try_to_decimal(\"x\")",
        "try_to_decimal(0.1)",
        "try_to_decimal(1e40)",
        "try_to_date(\"2026-01-05\")",
        "try_to_date(\"2026-02-30\")",
        "try_to_date(\"05/01/2026\")",
        "try_to_date(@2026-01-05T10:00:00)",
        "try_to_datetime(\"2026-01-05 10:00:00\")",
        "try_to_datetime(\"nope\")",
        "try_to_datetime(@2026-01-05)",
        "to_bool(\"Yes\")",
        "to_bool(\"no\")",
        "to_bool(0)",
        "to_bool(1)",
        "to_bool(true)",
        "to_bool(\"maybe\")",
        "to_bool(2)",
        "to_bool(s)",
        "try_to_bool(\"maybe\")",
        "try_to_bool(2)",
        "try_to_bool(\" T \")",
        "try_to_bool(false)",
        "parse_number(\"1,234.50\")",
        "parse_number(\"45%\")",
        "parse_number(\"(120)\")",
        "parse_number(\"abc\")",
        "parse_number(\"\")",
        "parse_number(s)",
        "parse_number(\"1.234,50 €\", decimal = \",\")",
        "parse_number(\"1,234.50\", decimal = \",\")",
        "parse_number(\"฿12,34,567.5-\")",
        "between(5, 1, 10)",
        "between(1, 1, 10)",
        "between(11, 1, 10)",
        "between(2.5, 1, 3)",
        "between(n, 1, 2)",
        "clamp(15, 0, 10)",
        "clamp(-3.5, 0, 10)",
        "clamp(n, 0, 1)",
        "pi()",
        "3 in [1, 2, 3]",
        "3 not in [1, 2, 3]",
        "1.5 in [1, 2]",
        "n in [1, 2]",
        "\"a\" in [\"a\", \"b\"]",
        "@2026-01-02 in [@2026-01-01]",
        "2 in [1.0, 2.0]",
        "1 in []",
        "year(@2026-12-25)",
        "month(@2026-12-25)",
        "day(@2026-12-25)",
        "year(@0001-01-01)",
        "year(@2026-12-25T10:00:00)",
        "hour(@2026-12-25T10:11:12)",
        "hour(@2026-12-25)",
        "days(2)",
        "hours(3)",
        "minutes(-90)",
        "seconds(1)",
        "days(1.5)",
        "days(9223372036854775807)",
        "days(n)",
        "total_seconds(minutes(2))",
        "total_seconds(seconds(0.25))",
        "to_date(\"2026-03-04\")",
        "to_datetime(@2026-03-04)",
        "to_datetime(\"2026-03-04T18:30:00Z\", \"Asia/Bangkok\")",
        "to_date(\"2026-03-04T18:30:00Z\", \"Asia/Bangkok\")",
        "try_to_datetime(\"2026-03-04T18:30:00Z\", \"Asia/Bangkok\")",
        "try_to_datetime(\"2026-03-04T18:30:00Z\")",
        "try_to_date(\"2026-03-04T18:30:00+07:00\", \"America/New_York\")",
        "try_to_date(s, \"UTC\")",
        "to_zone(@2026-07-01T12:00:00, \"America/New_York\")",
        "to_utc(@2026-07-01T12:00:00, \"America/New_York\")",
        "to_utc(@2026-03-08T02:30:00, \"America/New_York\")",
        "try_to_decimal(\"0.1234560\")",
        "try_to_decimal(\"0.1234567\")",
    ];
    for call in calls {
        let run = |own: bool| {
            let mut repl = Repl::new();
            repl.0.vm().set_own_scalars(own);
            repl.run(&format!("{prelude}{call}"))
        };
        assert_eq!(run(true), run(false), "{call}");
    }
}

/// The plan that the engine runs for the one query of `program`, a line for each step.
fn optimized(program: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut session = Session::new(&mut output);
    session.vm().set_queries(Queries::Explain);
    let tables = r#"
        type Order = { id: int, product: int, qty: int, price: float }
        type Product = { product: int, name: string, tags: string }
        let orders: table<Order> = from_rows([{ id: 1, product: 1, qty: 3, price: 0.5 }])
        let products: table<Product> = from_rows([{ product: 1, name: "pen", tags: "a,b" }])
    "#;
    let program = format!("{tables}\nprint({program})");
    if let Err(failure) = session.run("test.bgo", &program, Outcome::Returned) {
        panic!("{program}\n{}", failure.render());
    }
    drop(session);
    let output = String::from_utf8(output).unwrap();
    let (_, plan) = output.split_once("optimized plan:\n").expect(&output);
    plan.lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

#[test]
fn what_is_asked_of_a_join_key_is_asked_on_both_sides() {
    let both = |query: &str, condition: &str| {
        let plan = optimized(query);
        let filter = format!("Filter: {condition}");
        let found = plan.iter().filter(|line| **line == filter).count();
        assert_eq!(found, 2, "{query}\n{plan:#?}");
        assert!(plan[0].starts_with("Join"), "{query}\n{plan:#?}");
    };
    both(
        "orders |> join(products, on = product) |> where(product == 1)",
        "product == 1",
    );
    both(
        "orders |> join(products, on = product, how = \"left\") |> where(product > 1)",
        "product > 1",
    );
    both(
        "orders |> join(products, on = product, how = \"full\") |> where(product > 1)",
        "product > 1",
    );
    both(
        "orders |> where(product != 2) |> join(products, on = product, how = \"anti\")",
        "product != 2",
    );
    both(
        "orders |> join(products |> where(product < 9) |> sort(name), on = product)",
        "product < 9",
    );
    both(
        "orders |> join(products |> where(product < 9), on = product, how = \"semi\")",
        "product < 9",
    );
    // One that is written on both sides is not asked twice.
    both(
        "orders |> where(product > 1) |> join(products |> where(product > 1), on = product)",
        "product > 1",
    );

    let one = |query: &str| {
        let plan = optimized(query);
        let found = plan
            .iter()
            .filter(|line| line.starts_with("Filter"))
            .count();
        assert_eq!(found, 1, "{query}\n{plan:#?}");
    };
    // The left rows without a partner stay.
    one("orders |> join(products |> where(product < 9), on = product, how = \"left\")");
    one("orders |> join(products |> where(product < 9), on = product, how = \"anti\")");
    // It says nothing about the key, or can stop the program.
    one("orders |> where(qty > 1) |> join(products, on = product)");
    one("orders |> where(10 % product == 1) |> join(products, on = product)");
}

#[test]
fn conditions_go_below_steps_that_make_more_rows() {
    let last_but_one = |query: &str, step: &str| {
        let plan = optimized(query);
        assert!(plan[plan.len() - 2].starts_with(step), "{query}\n{plan:#?}");
    };
    last_but_one("products |> explode(tags) |> where(product == 1)", "Filter");
    last_but_one(
        "products |> explode(tags) |> where(tags == \"a\")",
        "Explode",
    );
    last_but_one(
        "orders |> unpivot(product, qty) |> where(id == 1)",
        "Filter",
    );
    last_but_one(
        "orders |> unpivot(product, qty) |> where(value == 1)",
        "Unpivot",
    );
}

#[test]
fn a_sort_that_nobody_sees_is_left_out() {
    let sorts = |query: &str| {
        let plan = optimized(query);
        plan.iter().filter(|line| line.starts_with("Sort")).count()
    };
    assert_eq!(
        sorts("orders |> sort(qty) |> agg(n = count(), units = sum(qty), most = max(price))"),
        0
    );
    assert_eq!(
        sorts("orders |> sort(qty) |> group(product) |> agg(n = count()) |> sort(product)"),
        1
    );
    assert_eq!(
        sorts("orders |> join(products |> sort(name), on = product, how = \"semi\")"),
        0
    );
    // The order shows: in the last digits of a sum of floats, in the order of the groups, and
    // in which rows are taken.
    assert_eq!(sorts("orders |> sort(qty) |> agg(total = sum(price))"), 1);
    assert_eq!(sorts("orders |> sort(qty) |> agg(last = last(price))"), 1);
    assert_eq!(
        sorts("orders |> sort(qty) |> group(product) |> agg(n = count())"),
        1
    );
    assert_eq!(
        sorts("orders |> sort(qty) |> group(product) |> agg(n = count()) |> sort(n)"),
        2
    );
    assert_eq!(
        sorts("orders |> sort(qty) |> take(1) |> agg(n = count())"),
        1
    );
    assert_eq!(
        sorts("orders |> join(products |> sort(name), on = product)"),
        1
    );
}

#[test]
fn conditions_stay_above_what_they_would_change() {
    let steps = |query: &str| -> Vec<String> {
        let first = |line: &String| line.split([':', ' ']).next().unwrap().to_string();
        optimized(query).iter().map(first).collect()
    };
    // A total is one of all groups.
    let grouped = "orders |> group(product) |> agg(n = count(), totals = true)";
    let filtered = steps(&format!("{grouped} |> where(product == 1)"));
    assert_eq!(filtered, ["Filter", "Aggregate", "Project", "Table"]);
    // Which right row is the nearest is settled among all of them, and how many partners a left
    // row has as well. A condition on the left rows goes below either.
    let prices = "products |> rename(at = product)";
    for join in [
        format!("orders |> join({prices}, asof = qty >= at)"),
        format!("orders |> join({prices}, on = product == at, expect = \"one\")"),
    ] {
        let of_right = steps(&format!("{join} |> where(name == \"pen\")"));
        assert_eq!(of_right[..2], ["Filter", "Join"], "{join}");
        let of_left = steps(&format!("{join} |> where(id == 1)"));
        assert_eq!(of_left[..2], ["Join", "Filter"], "{join}");
        let of_input = join.replace("(at = product)", "(at = product) |> where(at < 9)");
        assert_eq!(steps(&of_input)[..2], ["Join", "Table"], "{join}");
    }
    // Among equal values the order of the right rows decides, and only there.
    let sorted = "orders |> join(products |> sort(name), on = product, asof = qty >= product)";
    let sorted = sorted.replace("products |> ", "products |> rename(p = product) |> ");
    let sorted = sorted.replace("on = product, asof = qty >= product", "asof = qty >= p");
    let summed = format!("{sorted} |> agg(n = count())");
    assert!(steps(&summed).contains(&"Sort".to_string()), "{summed}");
}

/// Ten tables one after the other, which reach an aggregate in as many batches. That is more
/// than one core takes at once, so that partial results are merged.
const PARTS: &str = r#"
    type Row = { a: string, b: int, n: int, x: float?, y: float, d: decimal, s: string?, t: date }
    let few = from_rows<Row>([
        { a: "p", b: 1, n: 3, x: 0.1, y: 1.5, d: 0.10d, s: "u", t: @2026-01-01 },
        { a: "q", b: 1, n: 7, x: 0.7, y: 0.5, d: 1.25d, s: null, t: @2026-01-02 },
        { a: "p", b: 2, n: 1, x: null, y: 2.5, d: 2.00d, s: "v", t: @2025-01-01 },
        { a: "p", b: 1, n: 2, x: 0.2, y: 0.1, d: 0.33d, s: "u", t: @2026-03-01 },
        { a: "r", b: 3, n: 2, x: 1e16, y: 3.5, d: 5.00d, s: "w", t: @2026-02-01 },
        { a: "q", b: 1, n: 9, x: 0.3, y: 9.0, d: 7.77d, s: "x", t: @2024-01-01 },
        { a: "q", b: 2, n: 4, x: -1e16, y: 0.3, d: 0.01d, s: null, t: @2026-01-05 },
    ])
    let parts = union(
        few, few |> where(n > 2), few |> derive(x = x * 3, y = y + 1), few |> sort(desc(n)),
        few |> derive(b = b + n), few |> where(b == 1), few |> take(5), few |> derive(a = "z"),
        few |> derive(n = n * 100), few |> skip(3)
    )
"#;

/// Every aggregate, as the columns of an `agg` over `PARTS`.
const AGGREGATES: &[&str] = &[
    "count()",
    "count(x)",
    "sum(n)",
    "sum(x)",
    "sum(d)",
    "mean(x)",
    "mean(n)",
    "mean(d)",
    "min(s)",
    "min(d)",
    "max(y)",
    "max(t)",
    "first(s)",
    "last(t)",
    "median(y)",
    "quantile(y, 0.9)",
    "stddev(x)",
    "stddev_pop(y)",
    "variance(y)",
    "variance_pop(d)",
    "product(y)",
    "string_agg(s, \"\")",
    "arg_max(s, y)",
    "arg_min(n, y)",
    "count_distinct(s)",
    "count_distinct(t)",
    "mode(s)",
    "mode(n)",
    "mode(x)",
    "mode(d)",
    "mode(t)",
    "corr(y, n)",
    "cov(y, n)",
    "slope(y, n)",
    "intercept(y, n)",
    "any(n > 700)",
    "all(n > 0)",
];

#[test]
fn no_aggregate_is_forgotten() {
    for func in biggo_plan::AggFn::ALL {
        let call = format!("{}(", func.name());
        let listed = AGGREGATES.iter().any(|agg| agg.starts_with(&call));
        assert!(listed, "`{}` is not in AGGREGATES", func.name());
    }
}

#[test]
fn a_plan_shows_the_first_of_a_long_list() {
    let mut repl = Repl::new();
    repl.run(
        "let none: map<int, string> = {}\n\
         let names = fold(range(1000), none, fn(all, i) { put(all, i, \"n\" + to_string(i)) })\n\
         explain(from_rows([{ id: 1 }]) |> where(id in range(20)) |> where(id in range(21)) \
         |> derive(name = names[id]))",
    )
    .unwrap();
    let plan = repl.output();
    assert!(plan.contains("17, 18, 19]"), "{plan}");
    assert!(
        plan.contains("[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, ... 11 more]"),
        "{plan}"
    );
    assert!(
        plan.contains("8: \"n8\", 9: \"n9\", ... 990 more})"),
        "{plan}"
    );
}

/// What a query over `PARTS` gives.
fn of_parts(query: &str) -> String {
    match Repl::new().run(&format!("{PARTS}\nto_rows({query})")) {
        Ok(rows) => rows,
        Err(message) => panic!("{query}: {message}"),
    }
}

/// The columns of an `agg`, each made of one of `AGGREGATES`.
fn all_aggregates(column: impl Fn(&str) -> String) -> String {
    let columns = AGGREGATES.iter().enumerate();
    let columns = columns.map(|(index, agg)| format!("c{index} = {}", column(agg)));
    columns.collect::<Vec<_>>().join(", ")
}

#[test]
fn partial_results_are_merged() {
    // The order in which floats are added up shows in the last digits of what comes of it.
    let summed = [
        "sum(x",
        "mean",
        "stddev",
        "variance",
        "product",
        "corr",
        "cov",
        "slope",
        "intercept",
    ];
    let aggs = all_aggregates(
        |agg| match summed.iter().any(|name| agg.starts_with(name)) {
            true => format!("round({agg}, 9)"),
            false => agg.to_string(),
        },
    );
    let parts = "parts |> derive(x = clamp(x, -9.5, 9.5))";
    for keys in ["", "group(a) |> ", "group(a, b) |> "] {
        // A sort gives its rows in one batch, whose aggregates are ready at once.
        let whole = format!("collect({parts} |> window(i = row_number()) |> sort(i))");
        assert_eq!(
            of_parts(&format!("{parts} |> {keys}agg({aggs})")),
            of_parts(&format!("{whole} |> {keys}agg({aggs})")),
            "{keys}"
        );
    }
}

#[test]
fn totals_are_those_of_the_rows() {
    let aggs = all_aggregates(str::to_string);
    let totals = format!("parts |> group(a, b, big = n > 100) |> agg({aggs}, totals = true)");
    for (level, left_out, keys) in [
        ("not is_null(big)", "", "group(a, b, big = n > 100) |> "),
        (
            "is_null(big) and not is_null(b)",
            "|> drop(big)",
            "group(a, b) |> ",
        ),
        (
            "is_null(b) and not is_null(a)",
            "|> drop(b, big)",
            "group(a) |> ",
        ),
        ("is_null(a)", "|> drop(a, b, big)", ""),
    ] {
        // Collected, so that what is compared is what the engine makes of the totals.
        let part = of_parts(&format!("collect({totals}) |> where({level}) {left_out}"));
        assert_eq!(
            part,
            of_parts(&format!("parts |> {keys}agg({aggs})")),
            "{level}"
        );
    }
}

#[test]
fn a_table_that_is_not_as_expected_stops_the_program() {
    let shown = |source: &str| {
        let tables = "let t = from_rows<{ id: int, at: int?, name: string? }>([{ id: 1, at: 5, name: \"a\" }, { id: 2, at: null, name: null }, { id: 2, at: 5, name: \"a\" }, { id: 1, at: null, name: \"b\" }, { id: 2, at: 5, name: \"c\" }])\n\
                      let u = from_rows([{ key: 1, x: 1.5 }, { key: 1, x: 2.5 }, { key: 3, x: 3.5 }])\n";
        let shown = shown(&mut Repl::new(), &format!("{tables}{source}"));
        // The message, what is underlined, and the notes.
        let mut lines = shown.lines();
        let message = lines.next().unwrap().trim_start_matches("error: ");
        let program = lines.nth(2).unwrap().split_once("| ").unwrap().1;
        let marks = lines.next().unwrap().split_once("| ").unwrap().1;
        let start = marks.find('^').unwrap();
        let mut found = vec![message.to_string(), program[start..marks.len()].to_string()];
        found.extend(lines.map(|note| note.trim_start_matches([' ', '=']).to_string()));
        found
    };
    assert_eq!(
        shown("t |> where(id > 0) |> assert_unique(id)"),
        [
            "2 rows have the same `id`",
            "assert_unique(id)",
            "the rows with id = 1",
            "there is one more such value",
        ]
    );
    // Null is a value like any other here, as in `distinct`.
    assert_eq!(
        shown("t |> assert_unique(at)"),
        [
            "3 rows have the same `at`",
            "assert_unique(at)",
            "the rows with at = 5",
            "there is one more such value",
        ]
    );
    assert_eq!(
        shown("assert_unique(t |> drop(id))"),
        [
            "2 rows have the same `at` and `name`",
            "assert_unique(t |> drop(id))",
            "the rows with at = 5, name = \"a\"",
        ]
    );
    assert_eq!(
        shown("t |> assert_no_nulls(id, name) |> print()"),
        [
            "`name` is null in 1 of 5 rows",
            "assert_no_nulls(id, name)",
            "first in the row with id = 2, at = null, name = null",
        ]
    );
    assert_eq!(
        shown("t |> assert_no_nulls() |> print()"),
        [
            "`at` is null in 2 of 5 rows, `name` in 1",
            "assert_no_nulls()",
            "first in the row with id = 2, at = null, name = null",
        ]
    );
    assert_eq!(
        shown("t |> select(id) |> scalar() |> print()"),
        [
            "`scalar` takes a table of one row, and this one has more",
            "scalar()"
        ]
    );
    assert_eq!(
        shown("t |> where(id > 9) |> select(id) |> scalar() |> print()"),
        [
            "`scalar` takes a table of one row, and this one has none",
            "scalar()"
        ]
    );
    assert_eq!(
        shown("t |> join(u, on = id == key, expect = \"one\") |> print()"),
        [
            "a row of the left table has 2 partners in the right one, and gives as many rows; \
             `assert_unique` finds the keys that a table has more than once",
            "\"one\"",
            "in the row with id = 1",
            "the query runs at line 3",
        ][..3]
    );
    assert_eq!(
        shown("t |> where(id > 1) |> join(u, on = id == key, expect = \"one\") |> print()"),
        [
            "a row of the left table has no partner in the right one, and gives no row; \
             `how = \"left\"` keeps it, with nulls",
            "\"one\"",
            "in the row with id = 2",
        ]
    );
}

#[test]
fn a_range_that_makes_no_sense_stops_the_program() {
    assert_eq!(
        fails("date_range(@2026-01-01, @2026-02-01, every = days(0))"),
        "`every` must be more than zero"
    );
    assert_eq!(
        fails("date_range(@2026-01-01, @2026-02-01, every = hours(36))"),
        "a range of dates goes by whole days, not by 1d 12:00:00; between datetimes, as in \
         `to_datetime(first)`, it goes by any time"
    );
    assert_eq!(
        fails("let unit = \"fortnight\"\ndate_range(@2026-01-01, @2026-02-01, every = unit)"),
        "`every` is \"day\", \"week\", \"month\", \"quarter\", \"year\", \"hour\", \"minute\", \
         \"second\", or a duration such as `days(10)`, not \"fortnight\""
    );
    assert_eq!(
        fails("date_range(@0001-01-01T00:00, @9999-01-01T00:00, every = \"second\")"),
        "the range would have 315506361601 rows; the most is 10000000"
    );
}

/// A function whose variables each read the one before in several places. Written out in all
/// of them, the last would be made of more parts than fit in memory.
fn long_chain(steps: usize, step: impl Fn(usize) -> String) -> String {
    let steps: Vec<String> = (1..=steps)
        .map(|n| format!("let s{n} = {}", step(n)))
        .collect();
    steps.join("\n")
}

#[test]
fn a_variable_of_a_function_is_computed_once_for_each_row() {
    let rules = long_chain(60, |n| {
        let before = n - 1;
        format!("if starts_with(s{before}, \"{n}\") {{ s{before} + \"!\" }} else {{ s{before} }}")
    });
    let program = format!(
        r#"
        fn tidy(name: string) -> string {{
            let s0 = trim(name)
            {rules}
            s60
        }}
        let names = ["7 a", " 12", "x"]
        let t: table<{{ name: string }}> = from_rows(map(names, fn(name) {{ {{ name: name }} }}))
        let of_columns = map(to_rows(t |> select(tidy = tidy(name))), fn(row) {{ row.tidy }})
        [of_columns, map(names, tidy)]
        "#
    );
    let tidied = r#"["7 a!", "12!!", "x"]"#;
    assert_eq!(eval(&program), format!("[{tidied}, {tidied}]"));

    let plan =
        optimized("orders |> select(size = match qty * 2 { 2 => \"a\", 4 => \"b\", _ => \"c\" })");
    assert_eq!(plan[0].matches("qty * 2").count(), 1, "{plan:#?}");
    assert_eq!(plan[0].matches("let value =").count(), 1, "{plan:#?}");
    // What is read once, or is there already, needs no variable.
    let plan =
        optimized("orders |> select(size = match qty { 2 => \"a\", 4 => \"b\", _ => \"c\" })");
    assert!(!plan[0].contains("let"), "{plan:#?}");
}

#[test]
fn a_variable_that_can_stop_the_program_is_computed_where_it_is_read() {
    let table = "let t: table<{ n: int }> = from_rows([{ n: 0 }, { n: 1 }, { n: 3 }])";
    let rows = |function: &str| {
        eval(&format!(
            "{function}\n{table}\nto_rows(t |> select(f = f(n)))"
        ))
    };
    // No row asks for the rest of a division by zero.
    assert_eq!(
        rows("fn f(n: int) -> int { let r = 10 % n\n if n != 0 { r + r } else { -1 } }"),
        "[{f: -1}, {f: 0}, {f: 2}]"
    );
    assert_eq!(
        rows(
            "fn f(n: int) -> int { let r = 10 % n\n \
             if n == 1 { r + 1 } else if n > 1 { r + r } else { -1 } }"
        ),
        "[{f: -1}, {f: 1}, {f: 2}]"
    );
    let error = fails(&format!(
        "fn f(n: int) -> int {{ let r = 10 % n\n if r > 5 {{ r + r }} else {{ -1 }} }}\n\
         {table}\nto_rows(t |> select(f = f(n)))"
    ));
    assert!(error.contains("division by zero"), "{error}");
}

#[test]
fn a_function_that_grows_out_of_hand_is_refused() {
    // Each step may stop the program, and is asked for in two branches that not every row
    // takes, so that each of the two has its own copy of the steps before.
    let rules = long_chain(40, |n| {
        let before = n - 1;
        format!("if n == {n} {{ s{before} }} else if n == 50 {{ s{before} + 1 }} else {{ 0 }}")
    });
    let error = fails(&format!(
        "fn f(n: int) -> int {{\nlet s0 = 10 % n\n{rules}\ns40\n}}\n\
         let t: table<{{ n: int }}> = from_rows([{{ n: 1 }}])\nto_rows(t |> select(f = f(n)))"
    ));
    assert!(error.contains("`f` is too long for a query"), "{error}");
}
