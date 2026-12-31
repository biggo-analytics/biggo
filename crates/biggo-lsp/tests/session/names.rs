//! Where names are declared and used, and other names for them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

use super::{exchange, open_as, position, request, uri_of};

/// What the server answers to `method` about the `$` in one of `files`, which are all open.
fn answer(files: &[(&str, &str)], method: &str, more: Value) -> Value {
    let uri = |name: &str| format!("file:///work/{name}");
    let mut messages = Vec::new();
    let mut params = Value::Null;
    for (name, text) in files {
        if let Some(cursor) = text.find('$') {
            let document = json!({ "uri": uri(name) });
            params = json!({ "textDocument": document, "position": position(text, cursor) });
        }
        messages.push(open_as(&uri(name), &text.replace('$', "")));
    }
    for (key, value) in more.as_object().into_iter().flatten() {
        params[key] = value.clone();
    }
    messages.push(request(1, method, params));
    exchange(messages).pop().unwrap()
}

/// The place that a location of the protocol names, as in `main.bgo:3:5`, counted from 1.
pub fn place(location: &Value) -> String {
    let uri = location["uri"].as_str().unwrap_or("");
    let start = &location["range"]["start"];
    let at = |key: &str| start[key].as_u64().unwrap() + 1;
    let name = uri.strip_prefix("file:///work/").unwrap_or(uri);
    format!("{name}:{}:{}", at("line"), at("character"))
}

fn places(answer: &Value) -> Vec<String> {
    let places = answer["result"].as_array().into_iter().flatten();
    places.map(place).collect()
}

/// The byte of `text` that a position of the protocol means.
fn byte(text: &str, position: &Value) -> usize {
    let line = position["line"].as_u64().unwrap() as usize;
    let character = position["character"].as_u64().unwrap() as usize;
    let start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
    let units = text[start..].char_indices().scan(0, |units, (at, c)| {
        let before = *units;
        *units += c.len_utf16();
        Some((before, start + at))
    });
    let mut units = units.chain([(usize::MAX, text.len())]);
    units.find(|(before, _)| *before >= character).unwrap().1
}

/// The files that change when what stands at the `$` is called `name`, with their new texts,
/// or the reason why it cannot be.
fn rename(files: &[(&str, &str)], name: &str) -> Result<BTreeMap<String, String>, String> {
    let answer = answer(files, "textDocument/rename", json!({ "newName": name }));
    if let Some(message) = answer["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let changes = answer["result"]["changes"].as_object().unwrap().iter();
    let changed = changes.map(|(uri, edits)| {
        let file = uri.strip_prefix("file:///work/").unwrap();
        let text = files.iter().find(|(name, _)| *name == file).unwrap().1;
        let text = edited(&text.replace('$', ""), edits.as_array().unwrap());
        (file.to_string(), text)
    });
    Ok(changed.collect())
}

/// `text` with the edits of the protocol made in it.
fn edited(text: &str, edits: &[Value]) -> String {
    let mut text = text.to_string();
    // From the last on, so that the places of the others stay.
    for edit in edits.iter().rev() {
        let at = |end: &str| byte(&text, &edit["range"][end]);
        let place = at("start")..at("end");
        text.replace_range(place, edit["newText"].as_str().unwrap());
    }
    text
}

/// The new text of the only file.
fn renamed(text: &str, name: &str) -> Result<String, String> {
    let mut changed = rename(&[("main.bgo", text)], name)?;
    assert_eq!(changed.len(), 1);
    Ok(changed.pop_first().unwrap().1)
}

pub const SHOP: &str = "// With the tax.\n\
                    fn total(amount: float, tax: float = 0.07) { amount * (1 + tax) }\n\
                    let rate = 0.07\n\
                    type Sale = { qty: int }\n";

#[test]
fn a_name_leads_to_its_declaration() {
    let definition = |text: &str| {
        let files = [("lib/my shop.bgo", SHOP), ("main.bgo", text)];
        let answer = answer(&files, "textDocument/definition", Value::Null);
        match &answer["result"] {
            Value::Null => "nowhere".to_string(),
            location => place(location),
        }
    };
    let import = "import \"lib/my shop.bgo\" as shop\n";
    let cases = [
        ("let one = 1\nprint(o$ne)", "main.bgo:1:5"),
        ("let ยอด = 1\nprint(f\"{ยอ$ด}\")", "main.bgo:1:5"),
        ("fn f(x: int) { let y = x\n  $y }", "main.bgo:1:20"),
        ("fn f(x: int) { fn(y: int) { x$ + y } }", "main.bgo:1:6"),
        ("fn f(x: int) { x }\nprint(f(x$ = 1))", "main.bgo:1:6"),
        ("type T = { a: int }\nlet t: list<T$> = []", "main.bgo:1:6"),
        // The cursor can be on the declaration, and at either end of a name.
        ("let $one = 1", "main.bgo:1:5"),
        ("let one$ = 1", "main.bgo:1:5"),
        ("print(upp$er(\"a\"))", "nowhere"),
        ("print(from_rows([{ a: 1 }]) |> where(a$ > 0))", "nowhere"),
        ("print(1$)", "nowhere"),
    ];
    for (text, expected) in cases {
        assert_eq!(definition(text), expected, "{text}");
    }
    // In another file, whose URI is the one that the editor has given it.
    let cases = [
        ("print(sh$op.rate)", "main.bgo:1:29"),
        ("print(shop.ra$te)", "lib/my shop.bgo:3:5"),
        ("let s: shop.Sa$le = { qty: 1 }", "lib/my shop.bgo:4:6"),
        ("print(shop.total(1.0, ta$x = 0.1))", "lib/my shop.bgo:2:25"),
    ];
    for (text, expected) in cases {
        assert_eq!(definition(&format!("{import}{text}")), expected, "{text}");
    }
}

#[test]
fn every_use_of_a_name_is_found() {
    let files = [
        ("shop.bgo", SHOP),
        (
            "main.bgo",
            "import \"shop.bgo\" as shop\nprint(shop.total(shop.rate), shop.rat$e)",
        ),
        // One that has the names of the file through another.
        ("near.bgo", "import \"shop.bgo\"\nlet twice = rate * 2\n"),
        (
            "far.bgo",
            "import \"near.bgo\"\nfn f(rate: int) { rate }\nprint(rate)",
        ),
        // Another thing of the same name, and a file with a mistake.
        ("alone.bgo", "let rate = 1\nprint(rate)"),
        (
            "wrong.bgo",
            "import \"shop.bgo\"\nprint(rate + \"a\", rate, nope)",
        ),
    ];
    let expected = [
        "far.bgo:3:7",
        "main.bgo:2:23",
        "main.bgo:2:35",
        "near.bgo:2:13",
        "shop.bgo:3:5",
        "wrong.bgo:2:7",
        "wrong.bgo:2:19",
    ];
    let found = answer(&files, "textDocument/references", Value::Null);
    assert_eq!(places(&found), expected);
    let without = json!({ "context": { "includeDeclaration": false } });
    let found = answer(&files, "textDocument/references", without);
    let uses = expected.iter().filter(|place| **place != "shop.bgo:3:5");
    assert_eq!(places(&found), uses.copied().collect::<Vec<_>>());
    // In the file at hand alone.
    let found = answer(&files, "textDocument/documentHighlight", Value::Null);
    assert_eq!(places(&found), [":2:23", ":2:35"]);
    let nothing = answer(
        &[("a.bgo", "print($1)")],
        "textDocument/references",
        Value::Null,
    );
    assert_eq!(nothing["result"], Value::Null);
}

#[test]
fn a_name_changes_wherever_it_is_used() {
    let cases = [
        (
            "let a$ = 1\nprint(a + 1, f\"{a}\")",
            "b",
            "let b = 1\nprint(b + 1, f\"{b}\")",
        ),
        // The inner one is another.
        (
            "let x$ = 1\nfn f(x: int) { x }\nprint(x, f(x))",
            "long_name",
            "let long_name = 1\nfn f(x: int) { x }\nprint(long_name, f(long_name))",
        ),
        (
            "fn f(first: int, x$: int = 1) { first - x }\nprint(f(1, x = 2), 1 |> f(x = 2))",
            "y",
            "fn f(first: int, y: int = 1) { first - y }\nprint(f(1, y = 2), 1 |> f(y = 2))",
        ),
        // A field keeps its name when that of its value changes.
        (
            "let r = { qty: 1, at: { day: 2 } }\n\
             print(match r { { qty, at: { day } } if qt$y > 0 => qty + day, _ => 0 })",
            "n",
            "let r = { qty: 1, at: { day: 2 } }\n\
             print(match r { { qty: n, at: { day } } if n > 0 => n + day, _ => 0 })",
        ),
        (
            "print(match 3 { n if n$ > 2 => n, _ => 0 })",
            "found",
            "print(match 3 { found if found > 2 => found, _ => 0 })",
        ),
        (
            "type Sa$le = { a: int }\nfn f(s: Sale, t: table<Sale>) { s.a }\nprint(f)",
            "Row",
            "type Row = { a: int }\nfn f(s: Row, t: table<Row>) { s.a }\nprint(f)",
        ),
        (
            "fn first<T$>(xs: list<T>) -> T? { let x: T? = xs[0]; x }",
            "Item",
            "fn first<Item>(xs: list<Item>) -> Item? { let x: Item? = xs[0]; x }",
        ),
        // One that calls itself, in a function whose body is checked for no type first.
        (
            "fn f<T>(xs: list<T>) {\n\
             fn down$(n: int) -> int { if n < 1 { 0 } else { down(n - 1) } }\n\
             down(len(xs))\n}",
            "low",
            "fn f<T>(xs: list<T>) {\n\
             fn low(n: int) -> int { if n < 1 { 0 } else { low(n - 1) } }\n\
             low(len(xs))\n}",
        ),
        // A name that is no plain word is written in backquotes.
        (
            "let `a b$` = 1\nprint(`a b`)",
            "ยอด รวม",
            "let `ยอด รวม` = 1\nprint(`ยอด รวม`)",
        ),
        // Values that a query takes from the program.
        (
            "let le$ast = 5\nlet t = from_rows([{ qty: 1 }])\nprint(t |> where(qty > least))",
            "low",
            "let low = 5\nlet t = from_rows([{ qty: 1 }])\nprint(t |> where(qty > low))",
        ),
        // A column can have the name of a function, which is meant where it is called.
        (
            "fn double(x: int) { x * 2 }\nlet t = from_rows([{ double: 1 }])\n\
             print(t |> derive(b = dou$ble(double)))",
            "twice",
            "fn twice(x: int) { x * 2 }\nlet t = from_rows([{ double: 1 }])\n\
             print(t |> derive(b = twice(double)))",
        ),
        // The other arguments of a call that nothing is known of without the type `T`.
        (
            "fn ends<T>(xs: list<T>) { let la$st = len(xs) - 1; map([xs], fn(x) { x[last] }) }",
            "end",
            "fn ends<T>(xs: list<T>) { let end = len(xs) - 1; map([xs], fn(x) { x[end] }) }",
        ),
        // What the message about these two says to do.
        (
            "let qty$ = 5\nprint(from_rows([{ qty: 1 }]) |> where(qty > 1))",
            "least",
            "let least = 5\nprint(from_rows([{ qty: 1 }]) |> where(qty > 1))",
        ),
        // The parameters of functions in a block, in a variable, and for values of any type.
        (
            "fn f() -> int {\n  fn g(x$: int) -> int { x }\n  g(x = 1) + (2 |> g()) + g(x = 3)\n}",
            "y",
            "fn f() -> int {\n  fn g(y: int) -> int { y }\n  g(y = 1) + (2 |> g()) + g(y = 3)\n}",
        ),
        (
            "let half = fn(x: int) { x / 2 }\nprint(half(x$ = 4), from_rows([{ x: 1 }]) |> derive(y = half(x = x)))",
            "whole",
            "let half = fn(whole: int) { whole / 2 }\nprint(half(whole = 4), from_rows([{ x: 1 }]) |> derive(y = half(whole = x)))",
        ),
        (
            "fn f<T>(xs: list<T>, n$: int) -> T? { xs[n] }\nprint(f([1], n = 0))",
            "at",
            "fn f<T>(xs: list<T>, at: int) -> T? { xs[at] }\nprint(f([1], at = 0))",
        ),
        // A mistake elsewhere does not keep a name.
        (
            "let a$ = 1\nprint(a, nope)",
            "b",
            "let b = 1\nprint(b, nope)",
        ),
        // One can go with the new name.
        ("let a$ = 1\nprint(b)", "b", "let b = 1\nprint(b)"),
    ];
    for (text, name, expected) in cases {
        assert_eq!(renamed(text, name).as_deref(), Ok(expected), "{text}");
    }
}

#[test]
fn a_name_changes_in_every_file() {
    let files = [
        ("shop.bgo", SHOP),
        (
            "main.bgo",
            "import \"shop.bgo\" as shop\nprint(shop.to$tal(1.0, tax = 0.1))",
        ),
        ("near.bgo", "import \"shop.bgo\"\nprint(total(2.0))"),
        ("alone.bgo", "fn total(x: int) { x }"),
    ];
    let changed = rename(&files, "with_tax").unwrap();
    let names: Vec<&str> = changed.keys().map(String::as_str).collect();
    assert_eq!(names, ["main.bgo", "near.bgo", "shop.bgo"]);
    assert!(changed["shop.bgo"].contains("fn with_tax(amount: float, tax"));
    assert!(changed["main.bgo"].ends_with("print(shop.with_tax(1.0, tax = 0.1))"));
    assert!(changed["near.bgo"].ends_with("print(with_tax(2.0))"));

    // A parameter is named by the calls in other files.
    let mut files = files;
    let shop = SHOP.replace("tax: float", "t$ax: float");
    files[0].1 = &shop;
    files[1].1 = "import \"shop.bgo\" as shop\nprint(shop.total(1.0, tax = 0.1))";
    let changed = rename(&files, "share").unwrap();
    assert_eq!(changed.len(), 2);
    assert!(changed["shop.bgo"].contains("share: float = 0.07) { amount * (1 + share) }"));
    assert!(changed["main.bgo"].ends_with("print(shop.total(1.0, share = 0.1))"));

    // So is that of a function that is the value of a variable.
    let with_half = [
        ("shop.bgo", "let half = fn(x$: int) { x / 2 }"),
        (
            "main.bgo",
            "import \"shop.bgo\" as shop\nprint(shop.half(x = 4))",
        ),
        (
            "near.bgo",
            "import \"shop.bgo\"\nprint(4 |> half(), half(x = 4))",
        ),
    ];
    let changed = rename(&with_half, "whole").unwrap();
    assert_eq!(
        changed["shop.bgo"],
        "let half = fn(whole: int) { whole / 2 }"
    );
    assert!(changed["main.bgo"].ends_with("print(shop.half(whole = 4))"));
    assert!(changed["near.bgo"].ends_with("print(4 |> half(), half(whole = 4))"));

    // The name of a file is that of the program that gives it. A column can have it too.
    files[0].1 = SHOP;
    files[1].1 = "import \"shop.bgo\" as sh$op\nlet s: shop.Sale = { qty: 1 }\nprint(from_rows([{ shop: 1 }]) |> where(shop > shop.rate), s)";
    let changed = rename(&files, "store").unwrap();
    let main = "import \"shop.bgo\" as store\nlet s: store.Sale = { qty: 1 }\nprint(from_rows([{ shop: 1 }]) |> where(shop > store.rate), s)";
    assert_eq!(changed.into_values().collect::<Vec<_>>(), [main]);
}

#[test]
fn a_name_that_would_change_the_program_is_refused() {
    let taken = |name: &str, line: u32| {
        format!("it is taken, and `{name}` in line {line} of main.bgo would mean something else")
    };
    let cases = [
        // In `f`, the parameter would come before the variable, and in the query the column.
        ("let a$ = 1\nfn f(b: int) {\n  a + b\n}", "b", taken("a", 3)),
        (
            "let a$ = 1\nlet t = from_rows([{ b: 1 }])\nprint(t |> where(b > a))",
            "b",
            "both a column of this table and a variable".to_string(),
        ),
        ("fn f(a$: int) { fn(b: int) { a + b } }", "b", taken("a", 1)),
        ("let a$ = 1\nlet b = 2\nprint(a)", "b", taken("a", 3)),
        // The variable would be called, and not the built-in function.
        (
            "let a$ = fn(s: string) { s }\nprint(a(\"b\"),\n  upper(\"b\"))",
            "upper",
            taken("upper", 3),
        ),
        ("let a$ = 1\nfn b() { 2 }", "b", "is already".to_string()),
        (
            "fn a$() { 1 }\nprint(a())",
            "count",
            "is a built-in function".to_string(),
        ),
        // The mistake of another line hides none of the new ones.
        (
            "fn a$() { 1 }\nprint(a(), 1 + \"a\")",
            "count",
            "is a built-in function".to_string(),
        ),
        ("let a$ = 1", "", "`` cannot be a name".to_string()),
        (
            "let t = from_rows([{ a: 1 }])\nprint(t |> where(a$ > 0))",
            "b",
            "`a` is a column".to_string(),
        ),
        (
            "print(upp$er(\"a\"))",
            "b",
            "there is no name here".to_string(),
        ),
        (
            "print({ a: 1 }.a$)",
            "b",
            "there is no name here".to_string(),
        ),
    ];
    for (text, name, expected) in cases {
        let message = renamed(text, name).unwrap_err();
        assert!(message.contains(&expected), "{text}: {message}");
    }
    // Where a mistake hides whether something is this name, it stays.
    let hidden = |line: u32| {
        format!("`main.bgo` has mistakes, and `a` in line {line} may be this name too; mend them")
    };
    let cases = [
        ("let a$ = 1\nprint(a\nprint(a)", Some(hidden(2))),
        ("let a$ = 1\nprint(nope(b = 1, a = 2))", Some(hidden(2))),
        ("let a$ = 1\nlet r = { a: 1 }\nprint(r.a +)\nprint(a)", None),
        (
            "let a$ = 1\nlet r = { b: { a: 1 } }\nprint(r.b.a +)\nprint(a)",
            None,
        ),
        (
            "let a$ = 1\nfn r() { { a: 1 } }\nprint(r().a +)\nprint(a)",
            None,
        ),
        ("let a$ = 1\nprint(1 + .a)", Some(hidden(2))),
        ("let a$ = 1\nprint(shop.a +)", Some(hidden(2))),
        // What the characters before it take with them.
        ("let a$ = 1\nprint(@a)\nprint(a)", Some(hidden(2))),
        ("let a$ = 1\nprint(1)\nprint(\"x, a)\n", Some(hidden(3))),
        ("let a$ = 1\nprint(\"\"\"\n, a)\n", Some(hidden(3))),
        ("let a$ = 1\nprint(f\"{a\")", Some(hidden(2))),
        ("let a$ = 1\nprint(f\"{1} a}\")", Some(hidden(2))),
        ("let a$ = 1\nprint(@ab, \"a\")\nprint(\"ba, a_, 1a)\n", None),
        // A field, but only in braces.
        ("let a$ = 1\nlet r = { b: 1, a: 2 + }\nprint(a)", None),
        ("let a$ = 1\nlet a: 2\nprint(2)", Some(hidden(2))),
        (
            "fn f(a$: int) { a }\nprint({ b: f(a: 1) })",
            Some(hidden(2)),
        ),
        // An argument that has this name, or a `=` that has to be a `==`.
        ("let a$ = 1\nprint(a = a)", Some(hidden(2))),
        (
            "let a$ = 1\nlet t = from_rows([{ b: 1 }])\nprint(t |> derive(a = c), a)",
            None,
        ),
        (
            "import \"no.bgo\" as shop\nlet a$ = 1\nprint({ a: 1 }.a, shop.a)",
            Some(hidden(3)),
        ),
    ];
    for (text, expected) in cases {
        let refused = renamed(text, "b").err();
        let as_expected = match (&refused, &expected) {
            (Some(message), Some(expected)) => message.starts_with(expected),
            (message, expected) => message.is_none() && expected.is_none(),
        };
        assert!(as_expected, "{text}: {refused:?}");
    }
    // Another file that uses the name has the new one already.
    let files = [
        ("shop.bgo", "let ra$te = 1"),
        (
            "main.bgo",
            "import \"shop.bgo\"\nlet share = 2\nprint(share + rate)",
        ),
    ];
    let message = rename(&files, "share").unwrap_err();
    let taken = "it is taken, and `rate` in line 3 of main.bgo would mean something else";
    assert!(message.ends_with(taken), "{message}");
}

/// A column can have the name of a variable. Where a mistake hides the table, the place of a name
/// can still say which of the two it is.
#[test]
fn a_column_is_told_from_a_variable() {
    // What becomes of a line when the variable `qty` is called `least`. `slaes` is `sales`.
    let cases = [
        // Only the names of columns stand here,
        (
            "slaes |> select(region, qty)",
            "slaes |> select(region, qty)",
        ),
        (
            "slaes |> drop(qty) |> take(1)",
            "slaes |> drop(qty) |> take(1)",
        ),
        (
            "slaes |> group(qty) |> pivot(qty, [1], count())",
            "slaes |> group(qty) |> pivot(qty, [1], count())",
        ),
        (
            "sales |> join(sales, on = region == qty, how = \"lfet\")",
            "sales |> join(sales, on = region == qty, how = \"lfet\")",
        ),
        (
            "slaes |> join(sales, left_on = [qty], right_on = qty)",
            "slaes |> join(sales, left_on = [qty], right_on = qty)",
        ),
        // and only values of the program here,
        ("slaes |> take(qty)", "slaes |> take(least)"),
        (
            "slaes |> sample(5, seed = qty)",
            "slaes |> sample(5, seed = least)",
        ),
        (
            "slaes |> fill_nulls(qty = qty)",
            "slaes |> fill_nulls(qty = least)",
        ),
        (
            "write_csv(slaes, f\"{qty}.csv\")",
            "write_csv(slaes, f\"{least}.csv\")",
        ),
        ("nope([1], qty)", "nope([1], least)"),
        (
            "slaes |> derive(n = map([1], fn(x) { x + qty })[0])",
            "slaes |> derive(n = map([1], fn(x) { x + least })[0])",
        ),
        // The table is known, and has such a column or has none.
        (
            "sales |> where(nope, qty > 1)",
            "sales |> where(nope, qty > 1)",
        ),
        (
            "sales |> drop(qty) |> where(nope, price > qty)",
            "sales |> drop(qty) |> where(nope, price > least)",
        ),
        (
            "sales |> drop(qty) |> derive(qty = nope, n = qty + 1)",
            "sales |> drop(qty) |> derive(qty = nope, n = qty + 1)",
        ),
        (
            "sales |> group(qty) |> agg(n = nope, m = qty)",
            "sales |> group(qty) |> agg(n = nope, m = qty)",
        ),
    ];
    let program = |line: &str| {
        format!(
            "let qty = 5\nlet sales = from_rows([{{ region: \"n\", qty: 3, price: 1.5 }}])\n{line}\n"
        )
    };
    let rename = |line: &str| renamed(&program(line).replacen("qty", "qty$", 1), "least");
    for (line, expected) in cases {
        let expected = program(expected).replacen("qty", "least", 1);
        assert_eq!(rename(line), Ok(expected), "{line}");
    }
    let unclear = [
        "slaes |> where(qty > 1)",
        "slaes |> derive(n = qty + 1)",
        "slaes |> select(n = round(qty))",
        "slaes |> sort(desc(qty))",
        "slaes |> agg(n = sum(qty))",
        "slaes |> window(by = region, order = qty, n = row_number())",
        "slaes |> wher(qty > 1)",
        "sales |> wher(qty > 1)",
        "derive(n = qty + 1)",
        "sales |> group(region) |> where(qty > 1)",
    ];
    for line in unclear {
        let message = "`main.bgo` has mistakes, and `qty` in line 3 may be this name too; mend \
                       them first";
        assert_eq!(rename(line), Err(message.to_string()), "{line}");
    }
}

/// The table of a function with names for types can have any columns.
#[test]
fn a_column_of_any_table_is_told_from_a_variable() {
    let cases = [
        // There is no column with the name of such a variable, or a call would be a mistake.
        (
            "fn top<T>(t: table<T>, least$: int) { t |> where(qty > least) }",
            "fn top<T>(t: table<T>, n: int) { t |> where(qty > n) }",
        ),
        (
            "fn top<T>(t: table<T>, rows$: int) { t |> sort(desc(qty)) |> take(rows) }",
            "fn top<T>(t: table<T>, n: int) { t |> sort(desc(qty)) |> take(n) }",
        ),
        (
            "let region$ = \"n\"\nfn f<T>(t: table<T>) { t |> group(region) |> agg(rows = count()) }",
            "let n = \"n\"\nfn f<T>(t: table<T>) { t |> group(region) |> agg(rows = count()) }",
        ),
        (
            "let id$ = 9\nfn f<T>(t: table<T>) { t |> join(t, on = customer == id) |> where(x > id) }",
            "let n = 9\nfn f<T>(t: table<T>) { t |> join(t, on = customer == id) |> where(x > n) }",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(renamed(text, "n").as_deref(), Ok(expected), "{text}");
    }
    // A function can have the name of a column, which it gives way to.
    let text = "fn total$(xs: list<float>) { sum(xs) }\n\
                fn f<T>(t: table<T>) {\n\
                  t |> window(total = sum(qty)) |> derive(share = qty / total)\n\
                }";
    let message = renamed(text, "sum_of").unwrap_err();
    let expected = "`total` in line 3 of `main.bgo` can stand for a column instead";
    assert!(message.starts_with(expected), "{message}");
}

/// An editor asks what would change before it asks for the new name.
#[test]
fn what_can_have_another_name_is_told() {
    let asked = |text: &str| {
        answer(
            &[("main.bgo", text)],
            "textDocument/prepareRename",
            Value::Null,
        )
    };
    let answer = asked("let `a b$` = 1");
    assert_eq!(answer["result"]["placeholder"], "a b");
    assert_eq!(place(&answer["result"]), ":1:5");
    let answer = asked("print(from_rows([{ a: 1 }]) |> select(a$))");
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("`a` is a column: "), "{message}");
    assert_eq!(answer["error"]["code"], -32803);
}

/// Each thing that an example program declares can have another name, and gets the old one back.
#[test]
fn every_name_of_a_program_changes_there_and_back() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/run");
    let mut tried = 0;
    for file in [
        "functions.bgo",
        "functions_on_columns.bgo",
        "generics.bgo",
        "imports_with_names.bgo",
        "patterns.bgo",
        "strings.bgo",
    ] {
        let uri = uri_of(&folder.join(file));
        // What is answered about places in texts of the file, each with a name.
        let ask = |method: &str, places: &[(&str, usize, &str)]| {
            let mut messages = Vec::new();
            let mut open = "";
            for (text, at, name) in places {
                if *text != open {
                    messages.push(open_as(&uri, text));
                    open = text;
                }
                let params = json!({
                    "textDocument": { "uri": uri },
                    "position": position(text, *at),
                    "newName": name,
                });
                messages.push(request(1, method, params));
            }
            let mut answers = exchange(messages);
            answers.retain(|answer| answer["id"] == 1);
            answers
        };

        let program = std::fs::read_to_string(folder.join(file)).unwrap();
        let tokens = biggo_syntax::lex(&program).tokens.into_iter();
        let names = tokens.filter(|token| token.kind == biggo_syntax::TokenKind::Ident);
        let names: Vec<_> = names
            .map(|name| (&*program, name.span.start as usize, ""))
            .collect();
        let declared = ask("textDocument/definition", &names).into_iter();
        let declared = declared.filter(|answer| answer["result"]["uri"] == uri);
        let range = |answer: Value| {
            let range = &answer["result"]["range"];
            byte(&program, &range["start"])..byte(&program, &range["end"])
        };
        // The path of an import leads to the beginning of a file, which has no name.
        let declared: BTreeSet<_> = declared.map(|answer| range(answer).start).collect();
        tried += declared.len();

        let rename = "textDocument/rename";
        let there = declared.iter().map(|at| (&*program, *at, "another_name"));
        let there = ask(rename, &there.collect::<Vec<_>>());
        let changed = there.iter().map(|answer| {
            let edits = answer["result"]["changes"][&uri].as_array();
            let edits = edits.unwrap_or_else(|| panic!("{file}: {answer}"));
            edited(&program, edits)
        });
        let changed: Vec<String> = changed.collect();
        let words = declared.iter().map(|at| {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            program[*at..].split(|c| !word(c)).next().unwrap()
        });
        let back = changed.iter().zip(words);
        let back = back.map(|(text, word)| (&**text, text.find("another_name").unwrap(), word));
        let back = ask(rename, &back.collect::<Vec<_>>());
        for (answer, text) in back.iter().zip(&changed) {
            let edits = answer["result"]["changes"][&uri].as_array();
            let edits = edits.unwrap_or_else(|| panic!("{file}: {answer}"));
            assert_eq!(short(&edited(text, edits)), short(&program), "{file}");
        }
    }
    assert!(tried > 100, "{tried}");
}

/// `text` with `name` for `name: name`: a pattern that was short is written out when its value
/// gets another name.
fn short(text: &str) -> String {
    let twice = regex::Regex::new(r"(\b\w+): (\w+)\b").unwrap();
    let short = twice.replace_all(text, |found: &regex::Captures| {
        let same = found[1] == found[2];
        found[if same { 1 } else { 0 }].to_string()
    });
    short.into_owned()
}
