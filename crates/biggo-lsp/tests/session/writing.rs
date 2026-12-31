//! What an editor shows beside a program: the arguments of a call that is being written, what
//! the stages of a pipeline give, and what the file declares.

use serde_json::{Value, json};

use super::{SALES, exchange, open, open_as, position, request};

/// The form of the call at the `$` in `text`, with the parameter that the cursor is at in `«»`,
/// and what is said of it.
fn signature(text: &str) -> Option<(String, String)> {
    let shop =
        "// With the tax.\nfn total(amount: float, tax: float = 0.07) { amount * (1 + tax) }\n";
    let cursor = text.find('$').unwrap();
    let text = text.replace('$', "");
    let params = json!({
        "textDocument": { "uri": "file:///demo.bgo" },
        "position": position(&text, cursor),
    });
    let replies = exchange(vec![
        open_as("file:///shop.bgo", shop),
        open(&text),
        request(1, "textDocument/signatureHelp", params),
    ]);
    let result = &replies.last().unwrap()["result"];
    let form = &result["signatures"][result["activeSignature"].as_u64()? as usize];
    let mut label: Vec<u16> = form["label"].as_str().unwrap().encode_utf16().collect();
    let place = &form["parameters"][result["activeParameter"].as_u64()? as usize]["label"];
    if let Some(place) = place.as_array() {
        let at = |end: usize| place[end].as_u64().unwrap() as usize;
        label.insert(at(1), '»' as u16);
        label.insert(at(0), '«' as u16);
    }
    let said = form["documentation"]["value"].as_str().unwrap_or("");
    Some((String::from_utf16(&label).unwrap(), said.to_string()))
}

#[test]
fn the_arguments_of_a_call_are_shown() {
    let program = "\
import \"shop.bgo\" as shop
// Adds up.
fn plus(ราคา: int, b: int = 1) -> int { ราคา + b }
fn first_of<T>(xs: list<T>, n: int) -> T? { xs[n] }
let twice = fn(x: int) { x * 2 }
fn twice_by(f: fn(int) -> int, x: int) { f(TWICE) }
";
    let form = |line: &str| {
        let form = match line.strip_prefix("in twice_by: ") {
            Some(inner) => signature(&program.replace("f(TWICE)", inner)),
            None => signature(&format!("{}{line}", program.replace("TWICE", "x"))),
        };
        form.map_or("none".to_string(), |(form, _)| form)
    };
    let cases = [
        ("print(plus($", "plus(«ราคา: int», b: int = 1) -> int"),
        ("print(plus(1, $", "plus(ราคา: int, «b: int = 1») -> int"),
        ("print(plus(1, 2$))", "plus(ราคา: int, «b: int = 1») -> int"),
        ("print(plus(b = $))", "plus(ราคา: int, «b: int = 1») -> int"),
        ("print(plus(1, 2, $))", "plus(ราคา: int, b: int = 1) -> int"),
        (
            "print(1 |> plus($))",
            "plus(ราคา: int, «b: int = 1») -> int",
        ),
        (
            "print(plus(\"a$b\", 2))",
            "plus(«ราคา: int», b: int = 1) -> int",
        ),
        (
            "print(first_of([1, plus(2, 3), $4, [5]], 0))",
            "first_of<T>(«xs: list<T>», n: int) -> T?",
        ),
        (
            "print(first_of([1, $2], 0))",
            "first_of<T>(«xs: list<T>», n: int) -> T?",
        ),
        (
            "print(shop.total(1.0, $",
            "total(amount: float, «tax: float = 0.07») -> float",
        ),
        ("print(twice($))", "twice(«x: int») -> int"),
        ("in twice_by: f($)", "f(«int») -> int"),
        // Those of the reference: the first form that has such an argument.
        ("print(upper($", "upper(«s»)"),
        (
            "from_rows([{ a: 1 }]) |> derive($",
            "derive(t, «c = expr», ...)",
        ),
        (
            "from_rows([{ a: 1 }]) |> derive(b = 1, c = 2, $",
            "derive(t, c = expr, «...»)",
        ),
        (
            "t |> join(u, on = a, how = $",
            "join(a, b, on = k, «how = \"inner\"»)",
        ),
        ("t |> join(u, $", "join(a, b, «on = k», how = \"inner\")"),
        ("print(nonesuch($", "none"),
        ("fn f($", "none"),
        ("let x = 1$", "none"),
    ];
    for (line, expected) in cases {
        assert_eq!(form(line), expected, "{line}");
    }
    let said = |line: &str| signature(&format!("{}{line}", program.replace("TWICE", "x")));
    assert_eq!(said("plus($").unwrap().1, "Adds up.");
    assert_eq!(said("shop.total($").unwrap().1, "With the tax.");
    assert_eq!(said("upper($").unwrap().1, "All letters in upper case");
}

/// `text` with each hint in `«»` where it is shown, if they are asked for up to `lines`.
fn hinted(text: &str, lines: usize) -> String {
    let range = json!({
        "start": { "line": 0, "character": 0 }, "end": { "line": lines, "character": 0 },
    });
    let params = json!({ "textDocument": { "uri": "file:///demo.bgo" }, "range": range });
    let replies = exchange(vec![
        open(text),
        request(1, "textDocument/inlayHint", params),
    ]);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for hint in replies.last().unwrap()["result"].as_array().unwrap() {
        let at = |key: &str| hint["position"][key].as_u64().unwrap() as usize;
        let label = hint["label"].as_str().unwrap();
        lines[at("line")].insert_str(at("character"), &format!(" «{label}»"));
    }
    lines.join("\n")
}

#[test]
fn the_stages_of_a_pipeline_show_what_they_give() {
    let program = "
let best = sales
  |> where(units > 1) «»
  |> derive(total = units * price, units = to_float(units)) «{..., units: float, total: float}»  // more
  |> group(region)
  |> agg(total = sum(total), n = count()) «{region: string, total: float, n: int}»
  |> sort(desc(total))
  |> to_rows() «list<{region: string, total: float, n: int}>»
  |> map(fn(row) {
    row.n
  }) «list<int>»
let few = sales |> select(region, units) |> where(units > 2) «{region: string, units: int}»
print(sales |> select(region))
print(
  sales
    |> join(from_rows([{ region: \"north\", `sales tax`: 0.07d }]), on = [region]) «{..., `sales tax`: decimal}»
    |> select(units, region) «{units: int, region: string}»
)
sales
  |> write_csv(\"out.csv\")
";
    let expected = format!("{SALES}{}", program.replace(" «»", ""));
    let expected = expected.trim_end();
    let mut plain = String::new();
    for part in expected.split(" «") {
        let shown = part.split_once('»').map_or(part, |(_, shown)| shown);
        plain.push_str(shown);
    }
    assert_eq!(hinted(&plain, 99), expected);
    // Only those of the lines that the editor shows.
    let first = hinted(&plain, 6);
    assert_eq!(first.matches('«').count(), 1, "{first}");
}

#[test]
fn a_long_hint_is_cut() {
    let columns: Vec<String> = (0..30).map(|n| format!("column_{n}: {n}")).collect();
    let program = format!(
        "let t = [1]\n  |> map(fn(n) {{ {{ {} }} }})",
        columns.join(", ")
    );
    let shown = hinted(&program, 9);
    let shown = shown.split_once('«').unwrap().1;
    assert!(
        shown.ends_with("…»") && shown.chars().count() < 90,
        "{shown}"
    );
    let program = format!("let t = [{{ {} }}]\n  |> from_rows()", columns.join(", "));
    let shown = hinted(&program, 9);
    let expected = "«{column_0: int, column_1: int, column_2: int, column_3: int, column_4: int, \
                    … 25 more}»";
    assert!(shown.ends_with(expected), "{shown}");
}

#[test]
fn an_editor_can_list_what_a_file_declares() {
    let text = "\
import \"shop.bgo\" as shop
import \"near.bgo\"
type Sale = {
  region: string,
  qty: int?,
}
type Id = int
let sales: table<Sale> = read_csv<Sale>(\"s.csv\")
let `net total` = 1
fn first_of<T>(
  xs: list<T>,
  n: int = 0,
) -> T? { xs[n] }
print(sales)
fn show() { print(1) }
let broken = )
fn later(x: int) { x }
";
    let params = json!({ "textDocument": { "uri": "file:///demo.bgo" } });
    let replies = exchange(vec![
        open(text),
        request(1, "textDocument/documentSymbol", params),
    ]);
    let mut found = Vec::new();
    let mut list = |symbol: &Value, depth: usize| {
        let of = |key: &str| symbol[key].as_str().unwrap().to_string();
        let line = |range: &str, end: &str| symbol[range][end]["line"].as_u64().unwrap() + 1;
        let lines = (line("range", "start"), line("range", "end"));
        assert!((lines.0..=lines.1).contains(&line("selectionRange", "start")));
        let kind = symbol["kind"].as_u64().unwrap();
        let blank = "  ".repeat(depth);
        found.push(format!(
            "{blank}{kind} {}: {} {lines:?}",
            of("name"),
            of("detail")
        ));
    };
    for symbol in replies.last().unwrap()["result"].as_array().unwrap() {
        list(symbol, 0);
        for child in symbol["children"].as_array().into_iter().flatten() {
            list(child, 1);
        }
    }
    let expected = [
        "2 shop: shop.bgo (1, 1)",
        "23 Sale:  (3, 6)",
        "  8 region: string (4, 4)",
        "  8 qty: int? (5, 5)",
        "23 Id:  (7, 7)",
        "13 sales: table<Sale> (8, 8)",
        "13 net total:  (9, 9)",
        "12 first_of: ( xs: list<T>, n: int = 0, ) -> T? (10, 13)",
        "12 show: () (15, 15)",
        "12 later: (x: int) (17, 17)",
    ];
    assert_eq!(found, expected);
}
