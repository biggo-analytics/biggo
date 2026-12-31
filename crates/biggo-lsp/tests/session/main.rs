mod files;
mod names;
mod writing;

use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write, pipe};
use std::path::Path;

use biggo_lsp::Entry;
use serde_json::{Value, json};

fn frame(message: Value) -> String {
    let body = message.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len())
}

/// Sends `messages` to the server and returns everything it writes back. It may pass over a text
/// that a later message replaces, unless there is a request between the two.
fn exchange(messages: Vec<Value>) -> Vec<Value> {
    let input: String = messages.into_iter().map(frame).collect();
    answers(&input)
}

/// What stands for the reference of the built-in functions here.
fn reference(name: &str) -> Vec<Entry> {
    let entry = |forms: &[&str], meaning: &str| Entry {
        forms: forms.iter().map(|form| form.to_string()).collect(),
        meaning: meaning.to_string(),
    };
    match name {
        "upper" => vec![entry(&["upper(s)"], "All letters in upper case")],
        "join" => vec![
            entry(
                &[
                    "join(a, b, on = k, how = \"inner\")",
                    "join(a, b, on = [k, x == y])",
                ],
                "Matches rows of two tables",
            ),
            entry(&["join(xs, separator)"], "One string of a list"),
        ],
        "derive" => vec![entry(&["derive(t, c = expr, ...)"], "Adds columns")],
        _ => Vec::new(),
    }
}

/// What the server writes back to `input`.
fn answers(input: &str) -> Vec<Value> {
    let mut output = Vec::new();
    biggo_lsp::serve(input.as_bytes(), &mut output, reference).unwrap();
    let mut output = &output[..];
    std::iter::from_fn(|| next_reply(&mut output)).collect()
}

/// The next message that the server has written, if there is one.
fn next_reply(output: &mut impl BufRead) -> Option<Value> {
    let mut header = String::new();
    if output.read_line(&mut header).unwrap() == 0 {
        return None;
    }
    let length = header.trim_end().strip_prefix("Content-Length: ").unwrap();
    let mut body = vec![0; "\r\n".len() + length.parse::<usize>().unwrap()];
    output.read_exact(&mut body).unwrap();
    Some(serde_json::from_slice(&body).unwrap())
}

/// A session in which something else can happen between two messages.
struct Talk {
    to_server: PipeWriter,
    from_server: BufReader<PipeReader>,
}

impl Talk {
    fn tell(&mut self, message: Value) {
        self.to_server.write_all(frame(message).as_bytes()).unwrap();
    }

    /// Sends a request, and returns all that the server says until it has answered. The answer
    /// is the last of it.
    fn ask(&mut self, request: Value) -> Vec<Value> {
        let id = request["id"].clone();
        self.tell(request);
        let mut replies = Vec::new();
        while replies.last().is_none_or(|reply: &Value| reply["id"] != id) {
            replies.push(next_reply(&mut self.from_server).unwrap());
        }
        replies
    }
}

fn talk(test: impl FnOnce(&mut Talk)) {
    let (input, to_server) = pipe().unwrap();
    let (from_server, output) = pipe().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| biggo_lsp::serve(BufReader::new(input), output, reference));
        let from_server = BufReader::new(from_server);
        test(&mut Talk {
            to_server,
            from_server,
        });
    });
}

/// How an editor calls the file at `path`: `file:///c%3A/sales/main.bgo` on Windows.
fn uri_of(path: &Path) -> String {
    let path = biggo_syntax::shown_path(path).replace(':', "%3A");
    match path.starts_with('/') {
        true => format!("file://{path}"),
        false => format!("file:///{path}"),
    }
}

fn open(text: &str) -> Value {
    open_as("file:///demo.bgo", text)
}

fn open_as(uri: &str, text: &str) -> Value {
    let document = json!({ "uri": uri, "languageId": "biggo", "version": 1, "text": text });
    json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": document } })
}

fn close(uri: &str) -> Value {
    let params = json!({ "textDocument": { "uri": uri } });
    json!({ "jsonrpc": "2.0", "method": "textDocument/didClose", "params": params })
}

/// A request that has the server look at the texts it was sent before.
fn wait() -> Value {
    request(0, "textDocument/hover", Value::Null)
}

/// The file and the messages of each report of errors among `replies`.
fn reports(replies: &[Value]) -> Vec<(&str, Vec<&str>)> {
    let reports = replies
        .iter()
        .filter(|reply| reply["method"] == "textDocument/publishDiagnostics");
    reports
        .map(|reply| {
            let errors = reply["params"]["diagnostics"].as_array().unwrap();
            let messages = errors
                .iter()
                .map(|error| error["message"].as_str().unwrap());
            (reply["params"]["uri"].as_str().unwrap(), messages.collect())
        })
        .collect()
}

fn request(id: u32, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// The kinds of names, as the protocol numbers them.
const FUNCTION: u64 = 3;
const FIELD: u64 = 5;
const VARIABLE: u64 = 6;
const MODULE: u64 = 9;
const KEYWORD: u64 = 14;
const TYPE: u64 = 22;

/// The start of the programs that completion is tried on.
const SALES: &str = "type Sale = { region: string, units: int, price: float }\n\
                     let sales = read_csv<Sale>(\"sales.csv\")\n";

/// Asks for the names that can be written at `offset` of the file that was opened.
fn complete(id: u32, text: &str, offset: usize) -> Value {
    let params = json!({
        "textDocument": { "uri": "file:///demo.bgo" },
        "position": position(text, offset),
    });
    request(id, "textDocument/completion", params)
}

/// The place of the byte at `offset` of `text` as the protocol counts it.
fn position(text: &str, offset: usize) -> Value {
    let before = &text[..offset];
    let line = before.rsplit('\n').next().unwrap_or("");
    json!({ "line": before.matches('\n').count(), "character": line.encode_utf16().count() })
}

/// The names that the server offers where `$` stands in `text`.
fn completions(text: &str) -> Vec<Value> {
    let cursor = text.find('$').unwrap();
    let text = text.replace('$', "");
    let replies = exchange(vec![open(&text), complete(1, &text, cursor)]);
    replies[1]["result"].as_array().unwrap().clone()
}

/// The names of one kind among `items`, in the order the server gives them.
fn labels(items: &[Value], kind: u64) -> Vec<&str> {
    let of_kind = items.iter().filter(|item| item["kind"] == kind);
    of_kind
        .map(|item| item["label"].as_str().unwrap())
        .collect()
}

/// The columns or fields among `items`, each as `name: type`.
fn fields(items: &[Value]) -> Vec<String> {
    let fields = items.iter().filter(|item| item["kind"] == FIELD);
    let text = |value: &Value| value.as_str().unwrap().to_string();
    fields
        .map(|item| format!("{}: {}", text(&item["label"]), text(&item["detail"])))
        .collect()
}

#[test]
fn reports_errors_as_the_text_changes() {
    let change = json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": { "uri": "file:///demo.bgo", "version": 2 },
            "contentChanges": [{ "text": "let ยอด = 1\nlet y = ยอด + 2\n" }],
        },
    });
    let replies = exchange(vec![
        request(1, "initialize", json!({})),
        open("let ยอด = 1\nlet y = ยอด + \"a\"\n"),
        wait(),
        change,
        request(2, "shutdown", Value::Null),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    assert_eq!(replies.len(), 5);
    let capabilities = &replies[0]["result"]["capabilities"];
    assert_eq!(capabilities["hoverProvider"], true);
    assert_eq!(
        capabilities["completionProvider"],
        json!({ "triggerCharacters": ["."], "resolveProvider": true })
    );
    let diagnostics = &replies[1]["params"]["diagnostics"];
    let message = diagnostics[0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("cannot apply `+` to int and string"),
        "{message}"
    );
    // Columns count UTF-16 units: the Thai name is three of them, though nine bytes.
    let range =
        json!({ "start": { "line": 1, "character": 8 }, "end": { "line": 1, "character": 17 } });
    assert_eq!(diagnostics[0]["range"], range);
    assert_eq!(replies[3]["params"]["diagnostics"], json!([]));
    assert_eq!(
        replies[4],
        json!({ "jsonrpc": "2.0", "id": 2, "result": null })
    );
}

/// The errors of a file depend on the files it imports, also through another file.
#[test]
fn errors_follow_the_imported_files() {
    let (main, middle, rates) = (
        "file:///work/main.bgo",
        "file:///work/lib/middle.bgo",
        "file:///work/lib/x/../rates.bgo",
    );
    let replies = exchange(vec![
        open_as(rates, "let rate = 0.07\n"),
        open_as(middle, "import \"rates.bgo\"\n"),
        open_as(main, "import \"lib/middle.bgo\"\nlet tax = rate\n"),
        wait(),
        open_as(rates, "let rat = 0.07\n"),
        wait(),
        open_as(rates, "let rat = \n"),
        wait(),
        open_as(rates, "let rate = 0.1\n"),
        wait(),
        // Now it is what is on the disk that counts, and there is nothing.
        close(rates),
    ]);
    let broken = "`/work/lib/rates.bgo` has errors: expected an expression, found end of file";
    let missing = "`/work/lib/middle.bgo` has errors: there is no file `/work/lib/rates.bgo`";
    let expected: Vec<(&str, Vec<&str>)> = vec![
        (rates, vec![]),
        (middle, vec![]),
        (main, vec![]),
        // The file in between is as right as it was, so the editor hears nothing of it.
        (rates, vec![]),
        (main, vec!["undefined name `rate`; did you mean `rat`?"]),
        (rates, vec!["expected an expression, found end of file"]),
        (middle, vec![broken]),
        (main, vec![broken]),
        (rates, vec![]),
        (middle, vec![]),
        (main, vec![]),
        // The errors of a file go when it is closed.
        (rates, vec![]),
        (middle, vec!["there is no file `/work/lib/rates.bgo`"]),
        (main, vec![missing]),
    ];
    assert_eq!(reports(&replies), expected);
}

#[test]
fn the_last_of_several_texts_counts() {
    let mut messages: Vec<Value> = (0..200)
        .map(|n| open(&format!("let n = {n} + \"a\"\n")))
        .collect();
    messages.push(open("let n = m\n"));
    messages.push(request(1, "shutdown", Value::Null));
    let replies = exchange(messages);
    let reports = reports(&replies);
    assert!(reports.len() <= 201);
    assert_eq!(reports.last().unwrap().1, ["undefined name `m`"]);
    assert_eq!(replies.last().unwrap()["id"], 1);
}

#[test]
fn a_malformed_message_does_not_end_the_session() {
    let input = String::from("content-length: 7\r\nContent-Type: x\r\n\r\n{\"id\": ")
        + &frame(request(1, "shutdown", Value::Null));
    let replies = answers(&input);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[0]["id"], Value::Null);
    assert_eq!(replies[1]["id"], 1);
    // A header that promises more than there is, or nothing, ends it.
    let mut output = Vec::new();
    let claims = "Content-Length: 99999999999999\r\n\r\n{}";
    let mut fails = |input: &str| {
        let served = biggo_lsp::serve(input.as_bytes(), &mut output, reference);
        served.is_err()
    };
    assert!(fails(claims));
    assert!(fails("Content-Type: x\r\n\r\n{}"));
}

/// What is said of each place of `text` where a `$` stands, with the text it is said of. A
/// declaration comes first, then a line, and what the comment above it says. The files
/// `others` are open too.
fn hovers(text: &str, others: &[(&str, &str)]) -> Vec<(String, String)> {
    let uri = |name: &str| format!("file:///work/{name}");
    let plain = text.replace('$', "");
    let mut messages: Vec<Value> = others
        .iter()
        .map(|(name, text)| open_as(&uri(name), text))
        .collect();
    messages.push(open_as(&uri("main.bgo"), &plain));
    let first = messages.len();
    let mut before = String::new();
    for (index, part) in text.split_inclusive('$').enumerate() {
        let Some(part) = part.strip_suffix('$') else {
            break;
        };
        before.push_str(part);
        let params = json!({
            "textDocument": { "uri": uri("main.bgo") },
            "position": position(&before, before.len()),
        });
        messages.push(request(index as u32, "textDocument/hover", params));
    }
    let count = messages.len() - first;
    let replies = exchange(messages);
    let replies = replies[replies.len() - count..].iter();
    let said = replies.map(|reply| {
        let result = &reply["result"];
        let Some(value) = result["contents"]["value"].as_str() else {
            return ("".to_string(), "none".to_string());
        };
        let at = |end: &str| {
            let place = |key: &str| result["range"][end][key].as_u64().unwrap() as usize;
            let lines = plain.split_inclusive('\n').take(place("line"));
            lines.map(str::len).sum::<usize>() + place("character")
        };
        let value = value.replace("```biggo\n", "").replace("\n```", "");
        (plain[at("start")..at("end")].to_string(), value)
    });
    said.collect()
}

/// What is said of each place alone.
fn said(text: &str) -> Vec<String> {
    let said = hovers(text, &[]).into_iter();
    said.map(|(_, said)| said).collect()
}

#[test]
fn hover_shows_the_type_under_the_cursor() {
    let text = "\
ty$pe T = { region: string, qty: int? }
let t = read_csv<T>(\"t.csv\")
let big = t$ |> where(qt$y > 1)
let n = 1$ +$ 2.5
let who = { name: \"Ann\" }.na$me
";
    let of = |text: &str, said: &str| (text.to_string(), said.to_string());
    let expected = [
        of("", "none"),
        of("t", "t: table<{region: string, qty: int?}>"),
        of("qty", "qty: int?"),
        of("1", "int"),
        of("1 + 2.5", "float"),
        of("{ name: \"Ann\" }.name", "string"),
    ];
    assert_eq!(hovers(text, &[]), expected);
}

/// An error hides the type of what is wrong, and of nothing else.
#[test]
fn hover_works_in_a_file_with_errors() {
    let text = "\
let t = from_rows([{ region: \"n\", qty: 5$ }])
let big = t |> where(qy$t > 1) |> sort(qt$y)
let more = big |> derive(half = qty / 2)
let late = la$ter(1)
fn later(n: int) { n * nope }
let n$ = 1$ +
print(mor$e, n)
";
    let expected = [
        "int",
        "none",
        "qty: int",
        "fn later(n: int)",
        "none",
        "int",
        "more: table<{region: string, qty: int, half: float}>",
    ];
    assert_eq!(said(text), expected);
}

/// Wherever a name is used, its declaration is shown.
#[test]
fn hover_shows_how_a_name_is_declared() {
    let text = "\
type Sale = {
  region: string,  // where
  qty: int,
}
let rat$e = -0.07d
let last = [ra$te, 1d][0]

fn total(
  price: decimal,
  qt$y: int = 1,
) {
  let sum = price * q$ty
  fn taxed(x: decimal) { x * ra$te }
  tax$ed(su$m)
}
fn first_of<$T>(xs: list<$T>, n: int) -> T$? { let y: T = x$s[n]; $y }

let sales: table<Sa$le> = from_rows([{ region: \"north\", qty: 1 }])
print(sales |> derive(du$e = to$tal(las$t, qt$y = 1)) |> drop(re$gion))
print(firs$t_of([1], n$ = 0), map([1], fn(x$) { $x + 1 }))
print(match rate { hi$gh if hi$gh > 1 => hig$h, _ => 0d })
print(sales |> group(m$ = qty) |> agg(t = sum(q$ty)))
";
    let sale = "type Sale = {\n  region: string,  // where\n  qty: int,\n}";
    let total = "fn total(\n  price: decimal,\n  qty: int = 1,\n) -> decimal";
    let first_of = "fn first_of<T>(xs: list<T>, n: int) -> T?";
    let expected = [
        "rate: decimal = -0.07d",
        "rate: decimal = -0.07d",
        "qty: int",
        "qty: int",
        "rate: decimal = -0.07d",
        "fn taxed(x: decimal) -> decimal",
        "sum: decimal",
        first_of,
        first_of,
        first_of,
        "xs: list<T>",
        "y: T",
        sale,
        "due: decimal",
        total,
        "last: decimal",
        "qty: int",
        "region: string",
        first_of,
        "n: int",
        "x: int",
        "x: int",
        "high: decimal",
        "high: decimal",
        "high: decimal",
        "m: int",
        "qty: int",
    ];
    assert_eq!(said(&text.replace("; ", "\n")), expected);
    // A function that calls itself, in one whose body is checked for no type first.
    let text = "fn f<T>(xs: list<T>) {\n  fn down(n: int) { dow$n(n) }\n  dow$n(len(xs))\n}";
    assert_eq!(said(text), ["fn down(n: int)"; 2]);
}

/// The lines right above a declaration say what it is for.
#[test]
fn hover_shows_the_comment_above_a_declaration() {
    let text = "\
// This is about the file.

// What is due for a sale,
//   with the tax.
//
// - `x`: before tax
fn d$ue(x: float) -> float {
  // The rate of today.
  let ra$te = 0.07
  /// Its result.
  fn times(
    // As it is.
    y$: float,
    z: float,  // not this
  ) { y * z }
  tim$es(x, 1 + r$ate)
}
let a = \"\"\"
  // no comment
  \"\"\"
let b$ = 1  // nor this
let c$ = 1

// too far

let e$ = 1
print(du$e(1.0), a)
";
    let due = "fn due(x: float) -> float\n\n---\n\n\
               What is due for a sale,\n  with the tax.\n\n- `x`: before tax";
    let rate = "rate: float = 0.07\n\n---\n\nThe rate of today.";
    let expected = [
        due,
        rate,
        "y: float\n\n---\n\nAs it is.",
        "fn times(\n  // As it is.\n  y: float,\n  z: float,  // not this\n) -> float\n\n---\n\nIts result.",
        rate,
        "b: int = 1",
        "c: int = 1",
        "e: int = 1",
        due,
    ];
    assert_eq!(said(text), expected);
}

/// What an imported file declares is shown as it stands there.
#[test]
fn hover_looks_into_imported_files() {
    let shop = "// Of all sales.\nlet rate = 0.07\n// A sale.\ntype Sale = { qty: int }\n\
                // With tax.\nfn total<T>(x: T) { x }\nfn id(x: int) -> int { x }\n";
    let text = "\
import \"shop.bgo\" as shop
import \"near.bgo\"
let s: sh$op.Sa$le = { qty: ne$ar(1) }
print(sh$op.ra$te, shop.tot$al(s.qty), map([1], shop.i$d), s)
";
    let said = hovers(
        text,
        &[
            ("shop.bgo", shop),
            ("near.bgo", "// Close.\nfn near(n: int) { n }\n"),
        ],
    );
    let of = |text: &str, said: &str| (text.to_string(), said.to_string());
    let expected = [
        of("shop", "import \"shop.bgo\" as shop"),
        of("Sale", "type Sale = { qty: int }\n\n---\n\nA sale."),
        of("near", "fn near(n: int) -> int\n\n---\n\nClose."),
        of("shop", "import \"shop.bgo\" as shop"),
        of("rate", "rate: float = 0.07\n\n---\n\nOf all sales."),
        of("total", "fn total<T>(x: T)\n\n---\n\nWith tax."),
        of("id", "fn id(x: int) -> int"),
    ];
    assert_eq!(said, expected);
}

/// A name that the program gives to something else is not the built-in function.
#[test]
fn hover_shows_what_the_reference_says() {
    let text = "\
let lower = \"a\"
print(upp$er(\"a\"), \"a\" |> upper$(), lowe$r, low$er(\"A\"))
print(from_rows([{ upper: 1 }]) |> where(upp$er > 0))
";
    let upper = "upper(s)\n\nAll letters in upper case";
    let expected = [
        upper,
        upper,
        "lower: string = \"a\"",
        "string",
        "upper: int",
    ];
    assert_eq!(said(text), expected);
}

#[test]
fn formats_a_document() {
    let params = json!({ "textDocument": { "uri": "file:///demo.bgo" }, "options": {} });
    let replies = exchange(vec![
        open("let   x=1\nlet y = [ 1,2 ]"),
        request(1, "textDocument/formatting", params.clone()),
        open("let x = 1\n"),
        request(2, "textDocument/formatting", params.clone()),
        open("let x = (\n"),
        request(3, "textDocument/formatting", params),
        request(4, "workspace/unknown", Value::Null),
    ]);
    let edit = &replies[1]["result"][0];
    assert_eq!(edit["newText"], "let x = 1\nlet y = [1, 2]\n");
    let whole =
        json!({ "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 15 } });
    assert_eq!(edit["range"], whole);
    // Already formatted: nothing to change. Syntax errors: nothing to offer.
    assert_eq!(replies[3]["result"], json!([]));
    assert_eq!(replies[5]["result"], Value::Null);
    assert_eq!(replies[6]["error"]["code"], -32601);
}

#[test]
fn imports_use_the_open_text_of_a_file() {
    let (rates, main) = ("file:///work/my%20lib/rates.bgo", "file:///work/main.bgo");
    let replies = exchange(vec![
        // The imported file exists only in the editor, not on disk.
        open_as(rates, "let rate = 0.07\n"),
        open_as(main, "let before = 1\nimport \"my lib/rates.bgo\"\n"),
        wait(),
        open_as(main, "import \"my lib/rates.bgo\"\nlet tax = 100 * rate\n"),
        wait(),
        open_as(rates, "let rate: int = 0.07\n"),
        open_as(main, "let x = 1\n\nimport \"my lib/rates.bgo\"\n"),
        open_as("file:///work/other.bgo", "import \"nowhere.bgo\"\n"),
        wait(),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    // An error in an imported file shows at the import, with the name of the file.
    let imported = "`/work/my lib/rates.bgo` has errors: expected int, found float";
    let expected: Vec<(&str, Vec<&str>)> = vec![
        (rates, vec![]),
        (main, vec!["imports come before everything else in a file"]),
        (main, vec![]),
        (rates, vec!["expected int, found float"]),
        (main, vec![imported]),
        (
            "file:///work/other.bgo",
            vec!["there is no file `/work/nowhere.bgo`"],
        ),
    ];
    // The errors of `main` are told twice if they are found before its next text comes.
    let mut reports = reports(&replies);
    reports.dedup();
    assert_eq!(reports, expected);
    let in_main = replies.iter().rfind(|reply| reply["params"]["uri"] == main);
    let error = &in_main.unwrap()["params"]["diagnostics"][0];
    assert_eq!(error["range"]["start"]["line"], 2);
}

#[test]
fn completion_offers_the_columns_of_the_table_in_the_pipeline() {
    let columns = ["region: string", "units: int", "price: float"];
    // Right after the bracket, closed or not, inside a name, and with the table as an argument.
    for stage in [
        "sales |> where($",
        "sales |> where($)\nprint(sales)\n",
        "let big = sales |> where(pr$",
        "let big = sales |> where(units > 10 and pr$ice < 2.5)\n",
        "where(sales, $",
    ] {
        let items = completions(&format!("{SALES}{stage}"));
        assert_eq!(fields(&items), columns, "{stage}");
        // A condition can use more than columns.
        assert_eq!(labels(&items, VARIABLE), ["sales"], "{stage}");
        assert!(labels(&items, FUNCTION).contains(&"is_null"), "{stage}");
    }
}

#[test]
fn completion_offers_columns_in_later_and_nested_arguments() {
    let columns = ["region: string", "units: int", "price: float"];
    for stage in [
        "sales |> sort(desc($))",
        "sales |> sort(region, desc($",
        "sales |> group(region) |> agg(total = sum($))",
        "sales |> group(region) |> agg(total = sum(units), top = max($",
    ] {
        let items = completions(&format!("{SALES}{stage}"));
        assert_eq!(fields(&items), columns, "{stage}");
    }
    // Where only the name of a column can stand, nothing else is offered.
    for stage in ["sales |> select(region, $)", "sales |> select(region, un$"] {
        let items = completions(&format!("{SALES}{stage}"));
        assert_eq!(fields(&items), columns, "{stage}");
        assert_eq!(items.len(), 3, "{stage}");
    }
}

#[test]
fn completion_offers_a_column_that_an_earlier_stage_added() {
    let derived = "let big = sales |> where(units > 10) |> derive(amount = units * price)\n\
                   print(big |> group(region) |> agg(total = sum($)) |> sort(desc(total)))\n";
    let items = completions(&format!("{SALES}{derived}"));
    let columns = [
        "region: string",
        "units: int",
        "price: float",
        "amount: float",
    ];
    assert_eq!(fields(&items), columns);
    // In the same pipeline, and in the same `derive`.
    for stage in [
        "sales |> derive(amount = units * price) |> where(am$",
        "sales |> derive(amount = units * price, tax = am$",
    ] {
        let items = completions(&format!("{SALES}{stage}"));
        assert_eq!(fields(&items), columns, "{stage}");
    }
    // After `agg`, the columns are those of the group and the aggregates.
    let aggregated = "sales\n  |> group(region)\n  \
                      |> agg(total = sum(units), mean = mean(price))\n  |> sort(desc($";
    let items = completions(&format!("{SALES}{aggregated}"));
    assert_eq!(
        fields(&items),
        ["region: string", "total: int", "mean: float"]
    );
    // A name that needs backticks is offered with them, and found by what is typed of it.
    let renamed = "sales |> select(`unit price` = price) |> where($";
    let items = completions(&format!("{SALES}{renamed}"));
    assert_eq!(fields(&items), ["`unit price`: float"]);
    assert_eq!(items[0]["filterText"], "unit price");
}

#[test]
fn completion_offers_the_columns_of_a_join() {
    let tables = "type Manager = { region: string, manager: string }\n\
                  let managers = read_csv<Manager>(\"managers.csv\")\n";
    let joined = "sales |> join(managers, on = region, how = \"left\") |> where($";
    let items = completions(&format!("{SALES}{tables}{joined}"));
    // The right side of a left join can be missing.
    let columns = [
        "region: string",
        "units: int",
        "price: float",
        "manager: string?",
    ];
    assert_eq!(fields(&items), columns);
    // A key is a column of both tables, or one of the left table that is compared with one of
    // the right.
    let of_left = ["region: string", "units: int", "price: float"];
    for on in ["on = $", "on = re$", "on = [region, $", "asof = $"] {
        let items = completions(&format!("{SALES}{tables}sales |> join(managers, {on}"));
        assert_eq!(fields(&items), of_left, "{on}");
    }
    let other = tables.replace("{ region", "{ units: int, area");
    let items = completions(&format!("{SALES}{other}sales |> join(managers, on = $"));
    assert_eq!(
        fields(&items),
        ["units: int", "region: string", "price: float"]
    );
    for on in [
        "on = region == $",
        "on = units and region == ar$",
        "asof = units >= $",
    ] {
        let items = completions(&format!("{SALES}{other}sales |> join(managers, {on}"));
        let of_right = ["units: int", "area: string", "manager: string"];
        assert_eq!(fields(&items), of_right, "{on}");
    }
    let key = "sales |> join(managers, left_on = region, right_on = $";
    let items = completions(&format!("{SALES}{tables}{key}"));
    assert_eq!(fields(&items), ["region: string", "manager: string"]);
}

#[test]
fn completion_works_on_a_half_typed_last_line() {
    let lines = "let big = sales |> where(units > 10)\n\
                 let rich = big |> derive(amount = units * price)\n";
    let items = completions(&format!("{SALES}{lines}print(rich |> select(region, am$"));
    let columns = [
        "region: string",
        "units: int",
        "price: float",
        "amount: float",
    ];
    assert_eq!(fields(&items), columns);
    // A line further up that does not parse takes only its own names away.
    let broken = "let big = sales |> where(units >\nlet small = sales |> where(units < 3)\n";
    let items = completions(&format!("{SALES}{broken}print(small |> sort(desc($"));
    assert_eq!(fields(&items), columns[..3]);
    assert_eq!(labels(&items, VARIABLE), ["small", "sales"]);
}

#[test]
fn completion_works_in_the_values_of_a_string() {
    let columns = ["region: string", "units: int", "price: float"];
    for label in [
        "f\"{$",
        "f\"{re$}\")\n",
        "f\"{region}: {un$}\")\nlet x = 1\n",
        "f\"{region}: {upper($",
        "f\"{units} {un$} of {{{price}}}\") |> print()\n",
        // The `}` is still to be written, or the quotes.
        "f\"{re$}\nlet x = 1\n",
        "f\"{re$} \\\nlet x = 1\n",
        "f\"{re$ § \nlet x = 1\n",
        "f\"{re$\")\nlet x = 1\n",
        "f\"{upper(re$\", other = f\"{units}\")\n",
        "f\"{units}: {re$ is {upper(region)}\", other = \"x\")\n",
        "f\"{units} {concat(upper(region), un$ + 1\")\n",
        "f\"\"\"\n  {region}\n  {re$}\n  \"\"\")\n",
        "f\"\"\"\n  {units} {re$\n  \"\"\")\n",
        "f\"\"\"\n  {region} {$",
        "f\"\"\"\n  {region} {upper(re$)} of\nlet x = 1\n",
        "f\"{upper(f\"{re$",
        "f\"\"\"\n{f\"{re$\"}\n\"\"\")\n",
    ] {
        let items = completions(&format!("{SALES}sales |> derive(label = {label}"));
        assert_eq!(fields(&items), columns, "{label}");
    }
    // Behind the quotes, the string has ended.
    for label in [
        "f\"{region\", other = un$)\n",
        "f\"{upper(region\", other = $",
    ] {
        let items = completions(&format!("{SALES}sales |> derive(label = {label}"));
        assert_eq!(fields(&items)[3..], ["label: string"], "{label}");
    }
    let program = "let total = 3\nlet first = { id: 7 }\n".to_string();
    let items = completions(&(program.clone() + "print(f\"{first.$}\")\n"));
    assert_eq!(fields(&items), ["id: int"]);
    let items = completions(&(program + "print(f\"{first.id} {to$}\")\n"));
    assert_eq!(labels(&items, VARIABLE), ["first", "total"]);
}

#[test]
fn completion_offers_the_fields_of_a_record() {
    let columns = ["region: string", "units: int", "price: float"];
    for access in [
        "let rows = to_rows(sales)\nprint(rows[0].$",
        "let first = to_rows(sales)[0]\nprint(first.re$gion)\n",
        // The parameter of a function gets its type from the list it is called with.
        "each(to_rows(sales), fn(row) {\n  print(row.$",
        "print(map(to_rows(sales), fn(row) { row.$ }))\n",
        "to_rows(sales) |> filter(fn(row) { row.units > 1 and row.$",
    ] {
        let items = completions(&format!("{SALES}{access}"));
        assert_eq!(fields(&items), columns, "{access}");
        assert_eq!(items.len(), 3, "{access}");
    }
    let nested = "let order = { id: 7, buyer: { name: \"Ann\", city: \"Bangkok\" } }\n";
    let items = completions(&format!("{nested}print(order.buyer.$"));
    assert_eq!(fields(&items), ["name: string", "city: string"]);
    // Only a record has fields.
    assert!(completions(&format!("{SALES}print(sales.$")).is_empty());
}

#[test]
fn completion_works_in_the_arms_of_a_match() {
    let order = "let order = { id: 7, buyer: { name: \"Ann\", city: \"Bangkok\" } }\n";
    // The fields of the record that the pattern takes apart.
    for (pattern, expected) in [
        (
            "{ $",
            &["id: int", "buyer: {name: string, city: string}"][..],
        ),
        (
            "{ i$ } => 1, _ => 2 }",
            &["id: int", "buyer: {name: string, city: string}"],
        ),
        (
            "{ id: 1 } => 1\n  { buyer: { ci$",
            &["name: string", "city: string"],
        ),
    ] {
        let items = completions(&format!("{order}print(match order {{ {pattern}"));
        assert_eq!(fields(&items), expected, "{pattern}");
        assert_eq!(items.len(), expected.len(), "{pattern}");
    }
    // The names that the pattern gives are known in its arm, and nowhere else.
    for arms in [
        "{ id, buyer: { name: who } } => $, _ => 2 }",
        "{ id, buyer: { name: who } } if $",
        "{ id, buyer: { name: who } } if id > 5 => who + $",
        "{ id: 1 } => 1, { id, buyer: { name: who } } => id + $",
    ] {
        let items = completions(&format!("{order}print(match order {{ {arms}"));
        assert_eq!(labels(&items, VARIABLE), ["who", "id", "order"], "{arms}");
    }
    let items = completions(&format!(
        "{order}print(match order {{ {{ id }} => id, _ => $"
    ));
    assert_eq!(labels(&items, VARIABLE), ["order"]);
    // They come before the columns, whose table the arm still reads.
    let items = completions(&format!(
        "{SALES}print(sales |> derive(c = match units {{ n if n > 5 => $"
    ));
    assert_eq!(labels(&items, VARIABLE), ["n", "sales"]);
    assert_eq!(
        fields(&items),
        ["region: string", "units: int", "price: float"]
    );
    // A pattern that is no record names what is new.
    for pattern in ["$", "o$", "o$ => 1 }", "1 | o$ => 1 }"] {
        let items = completions(&format!("{order}print(match order.id {{ {pattern}"));
        assert!(items.is_empty(), "{pattern}");
    }
}

#[test]
fn completion_outside_a_table_operation_offers_what_is_in_scope() {
    let program = "let limit = 3\n\
                   fn double(x: int) -> int { x * 2 }\n\
                   fn twice(n: int) -> int {\n  let extra = 1\n  if extra > $";
    let items = completions(&format!("{SALES}{program}"));
    assert!(fields(&items).is_empty());
    // The nearest first: the variables of the block, the parameter, then those of the file.
    assert_eq!(labels(&items, VARIABLE), ["extra", "n", "limit", "sales"]);
    let functions = labels(&items, FUNCTION);
    assert_eq!(functions[..2], ["twice", "double"]);
    assert!(functions.contains(&"print") && functions.contains(&"where"));
    let double = items.iter().find(|item| item["label"] == "double");
    assert_eq!(double.unwrap()["detail"], "fn(x: int) -> int");
    let keywords = [
        "let", "fn", "type", "import", "if", "else", "match", "and", "or", "not", "in", "true",
        "false", "null",
    ];
    assert_eq!(labels(&items, KEYWORD), keywords);
    assert_eq!(labels(&items, TYPE)[..2], ["Sale", "int"]);
    // The editor is told to keep this order.
    let order: Vec<&str> = items
        .iter()
        .filter_map(|item| item["sortText"].as_str())
        .collect();
    assert!(order.len() == items.len() && order.is_sorted());
    // A variable is not in scope before its `let`, nor in its own value.
    let items = completions(&format!("{SALES}let first = $\nlet second = 2\n"));
    assert_eq!(labels(&items, VARIABLE), ["sales"]);
    // A function sees the parameters of the function it is written in.
    let nested = "fn scale(factor: int) -> list<int> {\n  map([1, 2], fn(item) { item * $ })\n}\n";
    let items = completions(nested);
    assert_eq!(labels(&items, VARIABLE), ["item", "factor"]);
}

#[test]
fn completion_offers_functions_where_one_is_called() {
    let program = "fn top(t: table<Sale>) -> table<Sale> { t |> take(3) }\n";
    for call in ["sales |> $", "sales |> to$", "print(to$(sales))\n"] {
        let items = completions(&format!("{SALES}{program}{call}"));
        let functions = labels(&items, FUNCTION);
        assert_eq!(functions.len(), items.len(), "{call}");
        assert_eq!(functions[0], "top", "{call}");
        assert!(functions.contains(&"to_rows"), "{call}");
    }
}

#[test]
fn completion_offers_types_where_a_type_is_written() {
    for place in [
        "let total: $",
        "fn area(shape: Sa$",
        "fn first(t: table<Sale>) -> $",
        "fn top(t: table<Sa$",
        "type Pair = { left: Sale, right: $",
        "let other = read_csv<$>(\"other.csv\")\n",
    ] {
        let items = completions(&format!("{SALES}{place}"));
        let types = labels(&items, TYPE);
        assert_eq!(types.len(), items.len(), "{place}");
        assert_eq!(types[..3], ["Sale", "int", "float"], "{place}");
        let sale = "{region: string, units: int, price: float}";
        assert_eq!(items[0]["detail"], sale, "{place}");
    }
    // Before its `(`, the row type of a file reads as the right side of a comparison.
    let items = completions(&format!("{SALES}let other = read_csv<Sa$"));
    assert!(labels(&items, TYPE).contains(&"Sale"));
}

/// The keywords and the built-in types are lists of the server's own.
#[test]
fn completion_offers_the_keywords_and_types_of_the_language() {
    let items = completions("$");
    let mut messages = Vec::new();
    for keyword in labels(&items, KEYWORD) {
        messages.extend([open(&format!("let {keyword} = 1\n")), wait()]);
    }
    for name in labels(&items, TYPE) {
        messages.extend([open(&format!("type {name} = bool\n")), wait()]);
    }
    let replies = exchange(messages);
    let reports = reports(&replies);
    assert_eq!(reports.len(), 14 + 11);
    for (_, errors) in &reports[..14] {
        assert!(errors[0].contains("is a word of the language"));
    }
    for (_, errors) in &reports[14..] {
        assert!(errors[0].ends_with("is a built-in type"));
    }
}

#[test]
fn completion_offers_the_names_of_an_imported_file() {
    let params = json!({
        "textDocument": { "uri": "file:///work/main.bgo" },
        "position": { "line": 1, "character": 10 },
    });
    let replies = exchange(vec![
        // The imported file exists only in the editor, not on disk.
        open_as("file:///work/rates.bgo", "let rate = 0.07\n"),
        open_as("file:///work/main.bgo", "import \"rates.bgo\"\nlet tax = "),
        request(1, "textDocument/completion", params),
    ]);
    let items = replies[2]["result"].as_array().unwrap();
    assert_eq!(labels(items, VARIABLE), ["rate"]);
}

/// The names for types of a function are types in it, and nowhere else.
#[test]
fn completion_works_in_functions_for_any_type() {
    let top = "type Sale = { region: string, units: int }\nlet limit = 5\n";
    let last = "\nlet last = first_of([{ a: 1 }])\n";
    let offered = |line: &str| completions(&format!("{top}{line}{last}"));
    let in_body = |body: &str| offered(&format!("fn first_of<T>(xs: list<T>) -> T {{ {body} }}"));

    let types = offered("fn first_of<T>(xs: list<$>) -> T { xs[0] }");
    assert_eq!(labels(&types, TYPE)[..2], ["T", "Sale"]);
    let types = in_body("let y: $ = xs[0]\ny");
    assert_eq!(labels(&types, TYPE)[..2], ["T", "Sale"]);
    let names = in_body("let n = 1\n$\nxs[n]");
    assert_eq!(labels(&names, VARIABLE), ["n", "xs", "limit"]);
    let sale = in_body("let s: Sale = { region: \"a\", units: 1 }\nprint(s.$)\nxs[0]");
    assert_eq!(fields(&sale), ["region: string", "units: int"]);

    let declared = "fn first_of<T>(xs: list<T>, n: int = 0) -> T? { xs[n] }\n";
    let types = offered(&format!("{declared}let x: $"));
    assert_eq!(labels(&types, TYPE)[..1], ["Sale"]);
    // What a call gives has the type that it has there.
    let given = offered(&format!("{declared}first_of([{{ a: 1 }}]).$"));
    assert_eq!(fields(&given), ["a: int?"]);
    for line in ["print($", "[1] |> $"] {
        let items = offered(&format!("{declared}{line}"));
        let item = items.iter().find(|item| item["label"] == "first_of");
        let detail = &item.unwrap()["detail"];
        assert_eq!(detail, "fn(xs: list<T>, n: int) -> T?", "{line}");
    }
}

/// After the name of an imported file comes what that file declares.
#[test]
fn completion_offers_the_names_behind_the_name_of_a_file() {
    let shop = "import \"units.bgo\"\ntype Sale = { qty: int }\ntype Rate = { rate: float }\n\
                let rate = 0.07\nfn total(qty: int) -> int { qty }\n";
    let offered = |line: &str| {
        let text = format!("import \"shop.bgo\" as shop\nlet n = 1\n{line}");
        let (before, after) = text.split_once('$').unwrap();
        let at = json!({ "line": 2, "character": before.lines().last().unwrap().len() });
        let place = json!({
            "textDocument": { "uri": "file:///work/main.bgo" },
            "position": at,
        });
        let mut replies = exchange(vec![
            open_as("file:///work/units.bgo", "let unit = 1\n"),
            open_as("file:///work/shop.bgo", shop),
            open_as("file:///work/main.bgo", &format!("{before}{after}")),
            request(1, "textDocument/completion", place),
        ]);
        match replies.pop().unwrap()["result"].take() {
            Value::Array(items) => items,
            other => panic!("{other}"),
        }
    };
    let names = |items: &[Value]| -> Vec<String> {
        let label = |item: &Value| item["label"].as_str().unwrap().to_string();
        items.iter().map(label).collect()
    };
    for line in [
        "print(shop.$",
        "shop.$",
        "let m = n + shop.ra$te\n",
        "print(shop.t$(1))\n",
    ] {
        assert_eq!(names(&offered(line)), ["rate", "total", "unit"], "{line}");
    }
    for line in [
        "let s: shop.$",
        "fn f(s: list<shop.S$>) {}\n",
        "from_rows<shop.S$>([])\n",
    ] {
        assert_eq!(names(&offered(line)), ["Rate", "Sale"], "{line}");
    }
    // The name of the file stands among the values, the functions and the types.
    for line in ["print($", "n |> $", "let s: $"] {
        assert_eq!(labels(&offered(line), MODULE), ["shop"], "{line}");
    }
}

/// What the comment above a declaration says comes with the name, and what a built-in function
/// does when the editor asks for it.
#[test]
fn completion_tells_what_a_name_is_for() {
    let declared = "// With tax.\nfn total(x: int) { x }\n// Of today.\nlet rate = 1\n\
                    // One\n// sale.\ntype Sale = { n: int }\n";
    let items = completions(&format!("{declared}print($"));
    let named = |name: &str| items.iter().find(|item| item["label"] == name).unwrap();
    let comment = |name: &str| &named(name)["documentation"]["value"];
    assert_eq!(comment("total"), "With tax.");
    assert_eq!(comment("rate"), "Of today.");
    assert_eq!(comment("Sale"), "One\nsale.");
    assert_eq!(comment("upper"), &Value::Null);

    let resolve = |id, name| request(id, "completionItem/resolve", named(name).clone());
    let nothing = request(3, "completionItem/resolve", Value::Null);
    let replies = exchange(vec![resolve(1, "upper"), resolve(2, "total"), nothing]);
    let resolved = &replies[0]["result"];
    assert_eq!(resolved["label"], "upper");
    let said = "```biggo\nupper(s)\n```\n\nAll letters in upper case";
    assert_eq!(resolved["documentation"]["value"], said);
    assert_eq!(&replies[1]["result"], named("total"));
    assert_eq!(replies[2]["result"], Value::Null);
}

#[test]
fn completion_offers_nothing_where_no_name_fits() {
    for place in [
        "print(sales |> where(region == \"no$\"))\n",
        "print(f\"a $\")\n",
        "print(f\"to$ {1} of {2}\")\n",
        "print(f\"{1} to$ {2}\")\n",
        "print(f\"{1} of {2} to$\")\n",
        "print(\"\"\"\n  to$\n  \"\"\")\n",
        "print(sales) // the sa$\n",
        "print(sales |> take(1$))\n",
        "let to$",
        "fn total(am$",
        "print(sales) $",
    ] {
        let items = completions(&format!("{SALES}{place}"));
        assert!(items.is_empty(), "{place}");
    }
    // A file that is not open, and a position past the end of the text.
    let elsewhere = json!({
        "textDocument": { "uri": "file:///other.bgo" },
        "position": { "line": 0, "character": 0 },
    });
    let past = json!({
        "textDocument": { "uri": "file:///demo.bgo" },
        "position": { "line": 9, "character": 9 },
    });
    let replies = exchange(vec![
        open("let x = 1\nprint(x)"),
        request(1, "textDocument/completion", elsewhere),
        request(2, "textDocument/completion", past),
    ]);
    assert_eq!(replies[1]["result"], json!([]));
    assert_eq!(replies[2]["result"], json!([]));
}

/// The quotes that close a string are taken to begin one in its value if the `}` before them is
/// missing. The cursor can be anywhere then, behind them too.
#[test]
fn completion_answers_around_a_string_that_does_not_end() {
    let texts = [
        "print(f\"{n\", n)\n",
        "print(f\"{upper(\"a, n)\nprint(n)\n",
        "print(f\"{n // \"one\", n)\n",
        "print(f\"{f\"{n\"}\", n)\n",
        "print(f\"\"\"\n  {n\n\"\"\")\nprint(n)\n",
        "print(f\"\"\"\n  {n // one\n  {f\"{n\"}\n\"\"\", n)\n",
        "print(f\"\"\"{upper(\"\"\"a\nprint(n)\n",
    ];
    for text in texts {
        let text = format!("let n = 3\n{text}");
        let mut messages = vec![open(&text)];
        messages.extend((0..=text.len()).map(|cut| complete(1, &text, cut)));
        let replies = exchange(messages);
        let answers = replies.iter().filter(|reply| reply["result"].is_array());
        assert_eq!(answers.count(), text.len() + 1, "{text}");
    }
}

/// Whatever the text and wherever the cursor, the server answers with a list.
#[test]
fn completion_answers_at_every_position() {
    let files = [
        "sales.bgo",
        "core.bgo",
        "errors/syntax.bgo",
        "errors/patterns.bgo",
    ];
    in_programs(&files, |file, program| {
        let mut messages = Vec::new();
        let cuts = (0..=program.len()).filter(|cut| program.is_char_boundary(*cut));
        for (id, cut) in cuts.enumerate() {
            // The whole file with the cursor here, then only the text typed up to here.
            messages.push(open(program));
            messages.push(complete(id as u32, program, cut));
            messages.push(open(&program[..cut]));
            messages.push(complete(id as u32, &program[..cut], cut));
        }
        let asked = messages.len() / 2;
        let replies = exchange(messages);
        let answers = replies.iter().filter(|reply| reply.get("id").is_some());
        assert_eq!(answers.clone().count(), asked, "{file}");
        assert!(answers.clone().all(|reply| reply["result"].is_array()));
    });
}

/// Runs `test` with the name and the text of each of these example programs, all at once.
fn in_programs(files: &[&str], test: impl Fn(&str, &str) + Sync) {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/");
    let test = &test;
    std::thread::scope(|scope| {
        for file in files {
            scope.spawn(move || {
                let program = std::fs::read_to_string(format!("{root}{file}")).unwrap();
                test(file, &program);
            });
        }
    });
}

/// The same for everything else that an editor asks about a place or a file, though less
/// closely: with a cursor at every few characters.
#[test]
fn every_request_is_answered_at_every_position() {
    let end = json!({ "line": 9999, "character": 0 });
    let whole = json!({ "start": { "line": 0, "character": 0 }, "end": end });
    let methods = [
        "hover",
        "definition",
        "references",
        "documentHighlight",
        "prepareRename",
        "rename",
        "signatureHelp",
        "documentSymbol",
        "inlayHint",
    ];
    let files = ["core.bgo", "errors/patterns.bgo", "run/generics.bgo"];
    in_programs(&files, |file, program| {
        let mut messages = Vec::new();
        let cuts = (0..=program.len()).step_by(17);
        for cut in cuts.filter(|cut| program.is_char_boundary(*cut)) {
            for text in [program, &program[..cut]] {
                messages.push(open(text));
                let params = json!({
                    "textDocument": { "uri": "file:///demo.bgo" },
                    "position": position(text, cut),
                    "newName": "another",
                    "range": whole,
                });
                let methods = methods.map(|method| format!("textDocument/{method}"));
                messages.extend(methods.map(|method| request(1, &method, params.clone())));
            }
        }
        let asked = messages.len() / (methods.len() + 1) * methods.len();
        let replies = exchange(messages);
        let answers = replies.iter().filter(|reply| reply["id"] == 1);
        let fine = answers.filter(|answer| {
            let refused = answer["error"]["code"] == -32803;
            answer.get("result").is_some() || refused
        });
        assert_eq!(fine.count(), asked, "{file}");
    });
}
