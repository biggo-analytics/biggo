use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use biggo_syntax::shown_path;

fn biggo(args: &[&str], stdin: &str) -> (String, String, Option<i32>) {
    let repository = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    biggo_in(repository, args, stdin)
}

/// Runs the program in the folder `dir`.
fn biggo_in(dir: &Path, args: &[&str], stdin: &str) -> (String, String, Option<i32>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let Output {
        status,
        stdout,
        stderr,
    } = child.wait_with_output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (text(stdout), text(stderr), status.code())
}

#[test]
fn run_prints_program_output() {
    let (stdout, stderr, code) = biggo(&["run", "testdata/run/functions.bgo"], "");
    let expected = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/run/functions.out"
    ))
    .unwrap();
    assert_eq!((stdout, stderr.as_str(), code), (expected, "", Some(0)));
}

#[test]
fn run_reports_a_runtime_error() {
    let (stdout, stderr, code) = biggo(&["run", "testdata/run/runtime_error.bgo"], "");
    assert_eq!(stdout, "before\n");
    assert_eq!(
        stderr,
        "error: division by zero\n --> testdata/run/runtime_error.bgo:4:3\n  |\n4 |   id % buckets\n  |   ^^^^^^^^^^^^\n"
    );
    assert_eq!(code, Some(1));
}

#[test]
fn run_reports_syntax_errors_without_running() {
    let (stdout, stderr, code) = biggo(&["run", "testdata/errors/syntax.bgo"], "");
    assert_eq!(stdout, "");
    assert!(
        stderr.ends_with("13 errors in testdata/errors/syntax.bgo\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
}

#[test]
fn repl_evaluates_entries_and_keeps_definitions() {
    let session = "\
let x = 2
x * 21
\"hi\"
print(\"hi\")
fn add_one(n: int) -> int {
  n + 1
}
add_one(x)
[1, 2] |>
  print()
";
    let (stdout, stderr, code) = biggo(&["repl"], session);
    assert_eq!(stdout, "42\n\"hi\"\nhi\n3\n[1, 2]\n");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
}

#[test]
fn repl_reads_strings_of_several_lines() {
    let session = "\
let query = \"\"\"
  select 1

    from t
  \"\"\"
print(query)
f\"\"\"
{
  1 +

  2}
\"\"\"
\"abc
print(f\"{1\")
f\"{1 + 1}\"
\"\"\"
never closed
";
    let (stdout, stderr, code) = biggo(&["repl"], session);
    assert_eq!(stdout, "select 1\n\n  from t\n\"3\"\n\"2\"\n");
    let errors: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("error"))
        .collect();
    assert_eq!(
        errors,
        [
            "error: unterminated string literal",
            "error: this `{` has no `}`; a value stands in braces, and a brace of the text is \
             written twice, as in `{{`",
            "error: this string is never closed; it ends with `\"\"\"`",
        ]
    );
    assert_eq!(code, Some(0));
}

#[test]
fn repl_continues_after_errors() {
    let session = "\
let x = 1
x +

missing
x % 0
x + 1";
    let (stdout, stderr, code) = biggo(&["repl"], session);
    assert_eq!(stdout, "2\n");
    assert_eq!(
        stderr,
        "\
error: expected an expression, found end of file
 --> <repl>:1:4
  |
1 | x +
  |    ^
error: undefined name `missing`
 --> <repl>:1:1
  |
1 | missing
  | ^^^^^^^
error: division by zero
 --> <repl>:1:1
  |
1 | x % 0
  | ^^^^^
"
    );
    assert_eq!(code, Some(0));
}

#[test]
fn rejects_bad_usage() {
    let (_, stderr, code) = biggo(&["run"], "");
    assert!(stderr.starts_with("biggo run: expected a file"), "{stderr}");
    assert_eq!(code, Some(2));
    let (_, stderr, code) = biggo(&["check"], "");
    assert!(
        stderr.starts_with("biggo check: expected at least one file"),
        "{stderr}"
    );
    assert_eq!(code, Some(2));
    let (_, stderr, code) = biggo(&["frobnicate"], "");
    assert!(
        stderr
            .starts_with("biggo: unknown command `frobnicate`\n\nusage: biggo <command> [args]\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(2));
    let options: [(&[&str], &str); 5] = [
        (
            &["run", "--thread", "2", "a.bgo"],
            "run: unknown option `--thread`; there is --threads",
        ),
        (
            &["explain", "--threads", "none", "a.bgo"],
            "explain: `--threads` needs a number of threads from 1 to 1024 after it",
        ),
        (
            &["run", "--timings", "a.bgo"],
            "run: unknown option `--timings`; there is --threads",
        ),
        (
            &["check", "--format", "xml", "a.bgo"],
            "check: `--format` can only be `json`, not `xml`",
        ),
        (
            &["test", "--jobs"],
            "test: `--jobs` needs a number after it",
        ),
    ];
    for (args, message) in options {
        let (_, stderr, code) = biggo(args, "");
        let expected = format!("biggo {message}\n\nusage: ");
        assert!(stderr.starts_with(&expected), "{stderr}");
        assert_eq!(code, Some(2));
    }
    let known = [
        ("chek", "did you mean `check`?"),
        (
            "testdata/sales.bgo",
            "a program is run with `biggo run testdata/sales.bgo`",
        ),
    ];
    for (command, advice) in known {
        let (_, stderr, code) = biggo(&[command], "");
        let expected = format!("biggo: unknown command `{command}`; {advice}\n");
        assert_eq!((stderr, code), (expected, Some(2)));
    }
}

#[test]
fn the_usage_is_the_one_in_the_documentation() {
    let (usage, stderr, code) = biggo(&["help"], "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    assert!(snapshot("docs/07-tools.md").contains(&usage), "{usage}");
    for asked in [&["run", "--help"][..], &["fmt", "-h"], &["help", "check"]] {
        let answer = biggo(asked, "");
        assert_eq!(answer, (usage.clone(), String::new(), Some(0)), "{asked:?}");
    }
}

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn snapshot(path: &str) -> String {
    std::fs::read_to_string(format!("{ROOT}/{path}")).unwrap()
}

/// A directory for the files of one test, which goes when the test has passed.
struct Scratch(std::path::PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// A fresh directory for the files of one test.
fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!("biggo-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

#[test]
fn run_executes_table_pipelines() {
    let (stdout, stderr, code) = biggo(&["run", "testdata/sales.bgo"], "");
    assert_eq!(
        (stdout, stderr.as_str(), code),
        (snapshot("testdata/sales.out"), "", Some(0))
    );
}

#[test]
fn explain_prints_plans_without_running() {
    let (stdout, stderr, code) = biggo(&["explain", "testdata/sales.bgo"], "");
    assert_eq!(
        (stdout, stderr.as_str(), code),
        (snapshot("testdata/sales.plan"), "", Some(0))
    );
}

/// `text` with the word `time` for each time in it, such as `1.4 ms`.
fn without_times(text: &str) -> String {
    let time = regex::Regex::new(r"[\d,]+(\.\d)? m?s\b").unwrap();
    time.replace_all(text, "time").into_owned()
}

#[test]
fn explain_shows_how_long_each_step_took() {
    let dir = scratch("timings");
    let mut data = String::from("region,qty\n");
    for row in 0..1500 {
        data.push_str(&format!("{},{row}\n", ["north", "south"][row % 2]));
    }
    std::fs::write(dir.join("sales.csv"), data).unwrap();
    let program = r#"
type Sale = { region: string, qty: int }
let sales = read_csv<Sale>("sales.csv")
print("by region:", sales |> where(qty > 9) |> group(region) |> agg(units = sum(qty)))
print(count(sales))
let halves = union(sales |> where(qty < 750), sales |> where(qty >= 750))
write_csv(halves |> join(sales |> select(qty), on = [qty]) |> take(3), "first.csv")
"#;
    std::fs::write(dir.join("report.bgo"), program).unwrap();
    let args = ["explain", "--timings", "--threads", "3", "report.bgo"];
    let (stdout, stderr, code) = biggo_in(&dir, &args, "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    // The times take as much room as the longest of them.
    let blanks = regex::Regex::new(" +time").unwrap();
    let stdout = without_times(&stdout);
    assert_eq!(
        blanks.replace_all(&stdout, " time"),
        "\
by region:
ran in time on 3 threads:
   rows time
 time  Output
      2 time    Limit: take 51
      2 time      Aggregate: by region; units = sum(qty)
  1,490 time        Scan csv \"sales.csv\": region, qty where qty > 9

ran in time on 3 threads:
   rows time
 time  Output
      1 time    Aggregate: count = count()
  1,500 time      Scan csv \"sales.csv\": no columns

1500
ran in time on 3 threads:
   rows time
 time  Output
      3 time    Limit: take 3
    750 time      Join inner: qty == qty
  1,500 time        Union
    750 time          Scan csv \"sales.csv\": region, qty where qty < 750
    750 time          Scan csv \"sales.csv\": region, qty where qty >= 750
  1,500 time        Scan csv \"sales.csv\": qty

"
    );
    // The program really runs.
    let first = std::fs::read_to_string(dir.join("first.csv")).unwrap();
    assert_eq!(first.lines().count(), 4, "{first}");
}

#[test]
fn explain_runs_what_the_program_goes_on_with() {
    let folder = scratch("explain-needed");
    let program = folder.join("p.bgo");
    let source = "\
let t = from_rows([{ id: 1, qty: 5 }, { id: 2, qty: 12 }])
let top = to_rows(t |> agg(most = max(qty)))[0].most ?? 0
assert(100 / count(t) == 50.0)
print(t |> where(qty == top) |> select(id))
write_csv(t, \"out.csv\")
";
    std::fs::write(&program, source).unwrap();
    let (stdout, stderr, code) = biggo(&["explain", program.to_str().unwrap()], "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    // The last plans know what the query before them gave.
    assert_eq!(stdout.matches("optimized plan:").count(), 4, "{stdout}");
    assert!(stdout.contains("Filter: qty == 12"), "{stdout}");
    assert!(!folder.join("out.csv").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A program that is stopped takes the file with it that it has not finished.
#[test]
#[cfg(unix)]
fn a_stopped_program_leaves_no_file() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let folder = scratch("stopped");
    let program = folder.join("p.bgo");
    let source = "\
let few = from_rows(map(range(0, 3000), fn(i) { { k: 1, i: i } }))
write_csv(join(few, few |> select(k, j = i), on = k), \"out.csv\")
";
    std::fs::write(&program, source).unwrap();
    let partial = || {
        let mut entries = std::fs::read_dir(&folder).unwrap();
        entries.any(|entry| entry.unwrap().path().extension() == Some("partial".as_ref()))
    };
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_biggo"));
        command.args(["run", program.to_str().unwrap()]);
        // Whoever runs the tests in the background may have them ignore Ctrl-C.
        let heed = move || {
            // SAFETY: the call takes a signal and one of its two standard answers.
            unsafe { libc::signal(signal, libc::SIG_DFL) };
            Ok(())
        };
        // SAFETY: a process that has just been split off may call `signal`.
        let mut child = unsafe { command.pre_exec(heed) }.spawn().unwrap();
        while !partial() {
            let ended = child.try_wait().unwrap();
            assert!(ended.is_none(), "it ended on its own: {ended:?}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // SAFETY: the process is a child of this one that has not been waited for.
        unsafe { libc::kill(child.id() as i32, signal) };
        assert_eq!(child.wait().unwrap().signal(), Some(signal));
        assert!(!partial() && !folder.join("out.csv").exists());
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// An editor reads the imports of every file that is opened in it.
#[test]
#[cfg(unix)]
fn only_a_file_of_some_size_is_imported() {
    let folder = scratch("imports");
    let program = folder.join("p.bgo");
    let check = |target: &str| {
        std::fs::write(&program, format!("import \"{target}\"\n")).unwrap();
        biggo(&["check", program.to_str().unwrap()], "").1
    };
    let refused = check("/dev/zero");
    assert!(
        refused.contains("cannot read `/dev/zero`: it is not a file"),
        "{refused}"
    );
    assert!(check(".").contains("it is not a file"));
    let large = std::fs::File::create(folder.join("large.bgo")).unwrap();
    large.set_len(17 << 20).unwrap();
    assert!(check("large.bgo").contains("it is larger than 16 MB"));
    std::fs::remove_dir_all(&folder).unwrap();
}

/// As in `biggo parse x.bgo | head`, where the reader has seen enough.
#[test]
fn an_output_that_nobody_reads_is_no_mistake() {
    let folder = scratch("unread");
    let long = |line: fn(usize) -> String| (0..5000).map(line).collect::<String>();
    let right = folder.join("right.bgo");
    std::fs::write(&right, long(|n| format!("let value_{n} = {n}\n"))).unwrap();
    let wrong = folder.join("wrong.bgo");
    std::fs::write(&wrong, long(|n| format!("let value_{n} = \"a\" + {n}\n"))).unwrap();
    let prints = folder.join("prints.bgo");
    let program = "each(range(0, 100000), fn(n) { print(n) })\n";
    std::fs::write(&prints, program).unwrap();
    for (command, file) in [
        ("parse", &right),
        ("check", &wrong),
        ("run", &wrong),
        ("run", &prints),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .args([command, file.to_str().unwrap()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut rest = String::new();
        if file == &wrong {
            drop(child.stderr.take());
            child.stdout.take().unwrap().read_to_string(&mut rest)
        } else {
            drop(child.stdout.take());
            child.stderr.take().unwrap().read_to_string(&mut rest)
        }
        .unwrap();
        let code = child.wait().unwrap().code();
        assert_eq!((rest.as_str(), code), ("", Some(1)), "{command}");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The threads that share the rows of a query have less room for deep expressions than the one
/// that the program runs on. A test of a library would have neither.
#[test]
fn a_long_sum_fits_on_every_thread() {
    let folder = scratch("long-sum");
    for file in 0..8 {
        let rows = "1\n2\n".repeat(20);
        std::fs::write(folder.join(format!("{file}.csv")), format!("x\n{rows}")).unwrap();
    }
    let sum = vec!["x"; 9000].join(" + ");
    let program =
        format!("print(to_rows(read_csv<{{ x: int }}>(\"*.csv\") |> agg(s = sum({sum}))))\n");
    std::fs::write(folder.join("p.bgo"), program).unwrap();
    let (stdout, stderr, code) = biggo(&["run", folder.join("p.bgo").to_str().unwrap()], "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    assert_eq!(stdout, format!("[{{s: {}}}]\n", 9000 * 60 * 8));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn check_reports_type_errors() {
    let (stdout, stderr, code) = biggo(&["check", "testdata/check/core.bgo"], "");
    assert_eq!(stdout, "");
    assert!(
        stderr.starts_with("error: expected int, found string\n"),
        "{stderr}"
    );
    assert!(
        stderr.ends_with("20 errors in testdata/check/core.bgo\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
    assert_eq!(
        biggo(&["check", "testdata/sales.bgo"], ""),
        (String::new(), String::new(), Some(0))
    );
}

#[test]
fn check_prints_errors_for_other_programs() {
    let dir = scratch("check-json");
    let main = "import \"lib.bgo\"\nlet น = [\n  1 + \"a\"]\nprint(น, lib.on)\n";
    std::fs::write(dir.join("main.bgo"), main).unwrap();
    std::fs::write(dir.join("lib.bgo"), "let one = 1\n").unwrap();
    std::fs::write(dir.join("open.bgo"), "print(1").unwrap();
    std::fs::write(dir.join("text.bgo"), [0xff, 0xfe]).unwrap();
    let args = ["check", "--format", "json"];
    let files = ["main.bgo", "lib.bgo", "open.bgo", "text.bgo"];
    let (stdout, stderr, code) = biggo_in(&dir, &[&args[..], &files[..]].concat(), "");
    assert_eq!((stderr.as_str(), code), ("", Some(1)));
    let advice = r#"`f\"{a} {b}\"` puts values of any type into one string, and `to_int(s)` and `to_float(s)` make a number of a string"#;
    let expected = [
        format!(
            r#"{{"file":"main.bgo","line":3,"column":3,"end_line":3,"end_column":10,"message":"cannot apply `+` to int and string; {advice}","notes":[]}}"#
        ),
        r#"{"file":"main.bgo","line":4,"column":10,"end_line":4,"end_column":13,"message":"undefined name `lib`","notes":[]}"#.to_string(),
        r#"{"file":"open.bgo","line":1,"column":6,"end_line":1,"end_column":7,"message":"this `(` is never closed","notes":[]}"#.to_string(),
        r#"{"file":"text.bgo","message":"cannot read text.bgo: stream did not contain valid UTF-8"}"#.to_string(),
    ];
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected);
}

#[test]
fn check_and_fmt_take_files_and_folders() {
    let dir = scratch("folders");
    let files = [
        ("good.bgo", "print(1)\n"),
        ("notes.txt", "not a program"),
        ("lib/bad.bgo", "print(nope)\n"),
        ("lib/.old/bad.bgo", "print(nope)\n"),
        ("target/bad.bgo", "print(nope)\n"),
        ("untidy.bgo", "print( 2 )\n"),
    ];
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let folder = shown_path(&dir);
    let errors = |stderr: &str| {
        let errors = stderr.lines().filter(|line| line.contains(" error in "));
        errors.map(String::from).collect::<Vec<_>>()
    };

    let (_, stderr, code) = biggo(&["check", &folder], "");
    let bad = format!("1 error in {folder}/lib/bad.bgo");
    assert_eq!((errors(&stderr), code), (vec![bad.clone()], Some(1)));
    // The files after a bad one are checked too.
    let (bad_file, good) = (
        format!("{folder}/lib/bad.bgo"),
        format!("{folder}/good.bgo"),
    );
    let (_, stderr, code) = biggo(&["check", &bad_file, &good, &bad_file], "");
    assert_eq!((errors(&stderr), code), (vec![bad.clone(), bad], Some(1)));

    let untidy = format!("{folder}/untidy.bgo");
    let (stdout, _, code) = biggo(&["fmt", "--check", &folder], "");
    assert_eq!((stdout, code), (format!("{untidy}\n"), Some(1)));
    let (stdout, stderr, code) = biggo(&["fmt", &folder], "");
    assert_eq!((&*stdout, &*stderr, code), ("", "", Some(0)));
    assert_eq!(std::fs::read_to_string(&untidy).unwrap(), "print(2)\n");

    let empty = format!("{folder}/empty");
    std::fs::create_dir(&empty).unwrap();
    let (_, stderr, code) = biggo(&["check", &empty], "");
    let nothing = format!("biggo check: no `.bgo` file in {empty}\n");
    assert_eq!((stderr, code), (nothing, Some(0)));
}

#[test]
fn repl_shows_tables_and_types_stay_checked() {
    let session = "\
type Sale = { region: string, qty: int }
let sales = read_csv<Sale>(\"testdata/run/data/sales.csv\")
sales |> group(region) |> agg(units = sum(qty)) |> sort(region)
sales |> where(qty > \"many\")
sales |> count()
";
    let (stdout, stderr, code) = biggo(&["repl"], session);
    assert_eq!(
        stdout,
        "\
+--------+-------+
| region | units |
+--------+-------+
| east   |     7 |
| north  |    21 |
| south  |    17 |
+--------+-------+
10
"
    );
    assert!(
        stderr.starts_with("error: cannot apply `>` to int and string; "),
        "{stderr}"
    );
    assert_eq!(code, Some(0));
}

#[test]
fn fmt_rewrites_files_and_check_lists_them() {
    let dir = scratch("fmt");
    let (messy, tidy, broken) = (
        dir.join("messy.bgo"),
        dir.join("tidy.bgo"),
        dir.join("broken.bgo"),
    );
    std::fs::write(&messy, "let   x=1\n// note\nlet y = [ 1,2 ]").unwrap();
    std::fs::write(&tidy, "let x = 1\n").unwrap();
    std::fs::write(&broken, "let x = (\n").unwrap();
    let (messy, tidy, broken) = (
        messy.to_str().unwrap(),
        tidy.to_str().unwrap(),
        broken.to_str().unwrap(),
    );

    let (stdout, _, code) = biggo(&["fmt", "--check", messy, tidy], "");
    assert_eq!(
        (stdout, code),
        (format!("{}\n", shown_path(messy)), Some(1))
    );
    assert_eq!(
        std::fs::read_to_string(messy).unwrap(),
        "let   x=1\n// note\nlet y = [ 1,2 ]"
    );

    let (stdout, stderr, code) = biggo(&["fmt", messy, tidy], "");
    assert_eq!((stdout.as_str(), stderr.as_str(), code), ("", "", Some(0)));
    assert_eq!(
        std::fs::read_to_string(messy).unwrap(),
        "let x = 1\n// note\nlet y = [1, 2]\n"
    );
    assert_eq!(biggo(&["fmt", "--check", messy, tidy], "").2, Some(0));

    // A file with syntax errors is reported and left alone.
    let (_, stderr, code) = biggo(&["fmt", broken], "");
    assert!(
        stderr.starts_with("error: this `(` is never closed"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
    assert_eq!(std::fs::read_to_string(broken).unwrap(), "let x = (\n");
}

#[test]
fn build_makes_a_standalone_executable() {
    let dir = scratch("build");
    let app = dir.join("functions");
    let (stdout, stderr, code) = biggo(
        &[
            "build",
            "testdata/run/functions.bgo",
            "-o",
            app.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!((stdout.as_str(), stderr.as_str(), code), ("", "", Some(0)));
    // The executable needs neither the source file nor a command.
    let output = Command::new(&app)
        .current_dir(&dir)
        .arg("ignored")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        snapshot("testdata/run/functions.out")
    );
    assert_eq!(output.status.code(), Some(0));

    // A program with errors is not built.
    let (_, stderr, code) = biggo(
        &[
            "build",
            "testdata/check/core.bgo",
            "-o",
            app.to_str().unwrap(),
        ],
        "",
    );
    assert!(
        stderr.ends_with("20 errors in testdata/check/core.bgo\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
}

#[test]
fn build_replaces_only_what_it_made() {
    let dir = scratch("build-over");
    let build = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .current_dir(&dir)
            .arg("build")
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        (stderr, output.status.code())
    };
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
    // The executable would have the name of the program.
    std::fs::write(dir.join("report"), "print(1)\n").unwrap();
    let message = "biggo: report is part of the program; name another file for the executable \
                   with `-o`\n";
    assert_eq!(build(&["report"]), (message.to_string(), Some(1)));
    assert_eq!(
        build(&["report", "-o", "report"]),
        (message.to_string(), Some(1))
    );
    assert_eq!(read("report"), b"print(1)\n");
    // Or that of another file.
    std::fs::write(dir.join("sales.bgo"), "print(1)\n").unwrap();
    std::fs::write(dir.join("sales"), "keep me\n").unwrap();
    let message = "biggo: sales is there already, and `biggo build` did not make it; name the \
                   file for the executable with `-o`\n";
    assert_eq!(build(&["sales.bgo"]), (message.to_string(), Some(1)));
    assert_eq!(read("sales"), b"keep me\n");
    // A name that is given is meant, and an executable of an earlier time makes room.
    assert_eq!(
        build(&["sales.bgo", "-o", "sales"]),
        (String::new(), Some(0))
    );
    std::fs::write(dir.join("sales.bgo"), "print(2)\n").unwrap();
    assert_eq!(build(&["sales.bgo"]), (String::new(), Some(0)));
    let output = Command::new(dir.join("sales")).output().unwrap();
    assert_eq!(output.stdout, b"2\n");
}

#[test]
fn lsp_answers_an_editor() {
    let frame = |body: &str| format!("Content-Length: {}\r\n\r\n{body}", body.len());
    let input = frame(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
        + &frame(r#"{"jsonrpc":"2.0","method":"exit"}"#);
    // This is how the client library of VS Code starts it.
    let (stdout, stderr, code) = biggo(&["lsp", "--stdio"], &input);
    assert!(
        stdout.contains(r#""documentFormattingProvider":true"#),
        "{stdout}"
    );
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
}

#[test]
fn test_runs_test_functions_and_reports_failures() {
    let (stdout, stderr, code) = biggo(&["test", "testdata/tests"], "");
    assert_eq!(
        without_times(&stdout),
        "\
ok    testdata/tests/math_test.bgo::test_square (time)
ok    testdata/tests/math_test.bgo::test_units (time)
ok    testdata/tests/math_test.bgo::test_tables (time)
ok    testdata/tests/script_test.bgo (time)

4 passed, 0 failed in time
"
    );
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    // A failure shows the error and what the test printed; the other tests still run.
    let (stdout, _, code) = biggo(&["test", "testdata/tests_failing"], "");
    assert_eq!(
        without_times(&stdout),
        "\
ok    testdata/tests_failing/broken_test.bgo::test_passes (time)
FAIL  testdata/tests_failing/broken_test.bgo::test_fails (time)
      error: assertion failed: the values differ
        left:  2
        right: 3
       --> testdata/tests_failing/broken_test.bgo:7:3
        |
      7 |   assert_eq(1 + 1, 3)
        |   ^^^^^^^^^^^^^^^^^^^
      output:
      checking the sum
FAIL  testdata/tests_failing/broken_test.bgo::test_needs_argument
      a test function takes no parameters
FAIL  testdata/tests_failing/script_test.bgo (time)
      error: assertion failed: checked at the top level
       --> testdata/tests_failing/script_test.bgo:3:1
        |
      3 | assert(1 > 2, \"checked at the top level\")
        | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
      output:
      loading

1 passed, 3 failed in time
"
    );
    assert_eq!(code, Some(1));

    // One file can be named, and a path that does not exist is a mistake in the command.
    let (stdout, _, code) = biggo(&["test", "testdata/tests/script_test.bgo"], "");
    let stdout = without_times(&stdout);
    assert!(stdout.ends_with("1 passed, 0 failed in time\n"), "{stdout}");
    assert_eq!(code, Some(0));
    let (_, stderr, code) = biggo(&["test", "testdata/nowhere"], "");
    assert_eq!(
        stderr,
        "biggo test: there is no file or directory `testdata/nowhere`\n"
    );
    assert_eq!(code, Some(2));
}

#[test]
fn test_runs_the_tests_that_are_asked_for() {
    let filtered = |text: &str| biggo(&["test", "testdata/tests", "--filter", text], "");
    let (stdout, stderr, code) = filtered("_units");
    assert_eq!(
        without_times(&stdout),
        "\
ok    testdata/tests/math_test.bgo::test_units (time)

1 passed, 0 failed, 3 left out in time
"
    );
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    let (stdout, _, _) = filtered("script_test");
    assert!(stdout.starts_with("ok    testdata/tests/script_test.bgo ("));
    assert!(stdout.contains("\n1 passed, 0 failed, 3 left out in "));
    // Nothing to run is no success: the name may have been changed since.
    let (stdout, _, code) = filtered("test_nothing");
    assert_eq!(
        stdout,
        "no test has `test_nothing` in its name or that of its file\n"
    );
    assert_eq!(code, Some(1));
}

#[test]
fn test_reports_files_in_order_however_many_run() {
    let dir = scratch("test-jobs");
    for file in 0..12 {
        // The first files take longest.
        let source = format!(
            "fn test_sum() {{\n  print(\"in file {file}\")\n  \
             assert(fold(range(0, {}), 0, fn(sum, i) {{ sum + i }}) != 10)\n}}\n\
             fn test_quick() {{ assert(true) }}\n",
            if file == 7 { 5 } else { 20_000 * (12 - file) }
        );
        std::fs::write(dir.join(format!("f{file:02}_test.bgo")), source).unwrap();
    }
    let run = |args: &[&str]| {
        let (stdout, stderr, code) = biggo_in(&dir, &[&["test"], args].concat(), "");
        assert_eq!((stderr.as_str(), code), ("", Some(1)));
        without_times(&stdout)
    };
    let one = run(&[]);
    assert!(one.contains("FAIL  f07_test.bgo::test_sum (time)"), "{one}");
    assert!(one.contains("      output:\n      in file 7\n"), "{one}");
    assert!(one.ends_with("\n23 passed, 1 failed in time\n"), "{one}");
    assert_eq!(run(&["--jobs", "4"]), one);
    assert_eq!(run(&["--jobs", "100", "--threads", "2"]), one);
}

#[test]
fn imports_are_found_from_the_importing_file() {
    let (stdout, stderr, code) = biggo(&["run", "testdata/run/imports.bgo"], "");
    assert_eq!(
        (stdout, stderr.as_str(), code),
        (snapshot("testdata/run/imports.out"), "", Some(0))
    );

    // The errors of an imported file are shown in that file.
    let dir = scratch("imports");
    std::fs::create_dir(dir.join("lib")).unwrap();
    std::fs::write(
        dir.join("main.bgo"),
        "import \"lib/half.bgo\"\nprint(half)\n",
    )
    .unwrap();
    std::fs::write(dir.join("lib/half.bgo"), "let half: int = 0.5\n").unwrap();
    let main = dir.join("main.bgo");
    let lib = dir.join("lib/half.bgo");
    for command in ["check", "run"] {
        let (stdout, stderr, code) = biggo(&[command, main.to_str().unwrap()], "");
        assert_eq!(stdout, "");
        assert_eq!(
            stderr,
            format!(
                "error: expected int, found float\n --> {0}:1:17\n  |\n1 | let half: int = 0.5\n  \
                 |                 ^^^\n\n1 error in {0}\n",
                shown_path(&lib)
            )
        );
        assert_eq!(code, Some(1));
    }

    std::fs::write(dir.join("main.bgo"), "import \"missing.bgo\"\n").unwrap();
    let (_, stderr, code) = biggo(&["run", main.to_str().unwrap()], "");
    assert!(
        stderr.starts_with(&format!(
            "error: there is no file `{}`\n",
            shown_path(dir.join("missing.bgo"))
        )),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
}

#[test]
fn build_takes_imported_files_along() {
    let dir = scratch("build-imports");
    for name in ["imports", "imports_with_names"] {
        let app = dir.join(name);
        let program = format!("testdata/run/{name}.bgo");
        let (stdout, stderr, code) = biggo(&["build", &program, "-o", app.to_str().unwrap()], "");
        assert_eq!((stdout.as_str(), stderr.as_str(), code), ("", "", Some(0)));
        // Where the executable runs there is no `lib/shapes.bgo` to read.
        let output = Command::new(&app).current_dir(&dir).output().unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            snapshot(&format!("testdata/run/{name}.out"))
        );
        assert_eq!(output.status.code(), Some(0));
    }
}

#[test]
fn run_executes_the_newer_features() {
    for name in ["lambdas", "match", "records", "reshape", "stats", "strings"] {
        let (stdout, stderr, _) = biggo(&["run", &format!("testdata/run/{name}.bgo")], "");
        // The snapshot holds the output followed by the error, if the program ends in one.
        let expected = snapshot(&format!("testdata/run/{name}.out"));
        let both = format!("{stdout}{stderr}");
        assert_eq!(both.replace("testdata/run/", "run/"), expected, "{name}");
    }
}

#[test]
fn a_program_sees_its_arguments() {
    let dir = scratch("args");
    let program = dir.join("report.bgo");
    std::fs::write(&program, "print(args())\nprint(len(args()))\n").unwrap();
    let path = program.to_str().unwrap();

    // Everything after the file is the program's, whatever it looks like.
    let given = ["2026-01", "two words", "--check", "-o"];
    let shown = "[\"2026-01\", \"two words\", \"--check\", \"-o\"]\n4\n";
    for command in ["run", "explain"] {
        let mut line = vec![command, path];
        line.extend(given);
        let (stdout, stderr, code) = biggo(&line, "");
        assert_eq!(
            (stdout.as_str(), stderr.as_str(), code),
            (shown, "", Some(0)),
            "{command}"
        );
    }
    let (stdout, stderr, code) = biggo(&["run", path], "");
    assert_eq!(
        (stdout.as_str(), stderr.as_str(), code),
        ("[]\n0\n", "", Some(0))
    );

    // A built program takes its whole command line.
    let app = dir.join("report");
    let (_, stderr, code) = biggo(&["build", path, "-o", app.to_str().unwrap()], "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    let output = Command::new(&app).args(given).output().unwrap();
    assert_eq!(String::from_utf8(output.stdout).unwrap(), shown);
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn the_clock_can_be_set_for_a_run() {
    let dir = scratch("clock");
    let program = dir.join("clock.bgo");
    std::fs::write(&program, "print(today(), now(), weekday(today()))\n").unwrap();
    let run = |now: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .args(["run", program.to_str().unwrap()])
            .env("BIGGO_NOW", now)
            .output()
            .unwrap();
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    assert_eq!(
        run("2026-01-31T18:30:00").0,
        "2026-01-31 2026-01-31T18:30:00 6\n"
    );
    assert_eq!(run("2026-02-02").0, "2026-02-02 2026-02-02T00:00:00 1\n");
    let (stdout, stderr) = run("tomorrow");
    assert_eq!(stdout, "");
    assert!(
        stderr.starts_with("error: BIGGO_NOW is \"tomorrow\"; it has to be a datetime"),
        "{stderr}"
    );
}

/// Runs `biggo run` on a program with the engine held to a number of threads.
fn run_with_threads(program: &Path, threads: &str) -> (String, String, Option<i32>) {
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["run", program.to_str().unwrap()])
        .env("RAYON_NUM_THREADS", threads)
        .output()
        .unwrap();
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
        output.status.code(),
    )
}

#[test]
fn a_failure_does_not_depend_on_the_number_of_threads() {
    let dir = scratch("threads");
    // A file of several pieces, with a value that is no number far into it and another
    // further on.
    let mut data = String::from("id,amount\n");
    for id in 0..400_000 {
        let amount = match id {
            300_000 => "first".to_string(),
            390_000 => "second".to_string(),
            id => (id % 97).to_string(),
        };
        data.push_str(&format!("{id},{amount}\n"));
    }
    std::fs::write(dir.join("amounts.csv"), data).unwrap();
    let source = "type Row = { id: int, amount: int }\nlet rows = read_csv<Row>(\"amounts.csv\")\n";

    // The first rows can be had without reading as far as the bad value.
    let early = dir.join("early.bgo");
    let query = "print(rows |> derive(twice = amount * 2) |> where(twice >= 0) |> take(5))\n";
    std::fs::write(&early, format!("{source}{query}")).unwrap();
    let one = run_with_threads(&early, "1");
    assert_eq!((one.1.as_str(), one.2), ("", Some(0)), "{}", one.1);
    assert_eq!(run_with_threads(&early, "8"), one);
    assert_eq!(run_with_threads(&early, "3"), one);

    // Reading all of it fails at the first of the two, whichever was decoded first.
    let all = dir.join("all.bgo");
    std::fs::write(
        &all,
        format!("{source}print(rows |> agg(total = sum(amount)))\n"),
    )
    .unwrap();
    let one = run_with_threads(&all, "1");
    assert!(
        one.1
            .contains("amounts.csv, line 300002: cannot read 'first' as an int"),
        "{}",
        one.1
    );
    assert_eq!(run_with_threads(&all, "8"), one);
    assert_eq!(run_with_threads(&all, "3"), one);
}

#[test]
fn a_file_is_replaced_only_by_a_whole_result() {
    let dir = scratch("replace");
    let data = dir.join("stock.csv");
    let original = "item,count\nbolt,5\nnut,many\nscrew,7\n";
    std::fs::write(&data, original).unwrap();
    let files = || {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };

    // A query that fails partway leaves the file it was to replace as it was.
    let failing = dir.join("failing.bgo");
    let source = "type Row = { item: string, count: string }\n\
                  let stock = read_csv<Row>(\"stock.csv\")\n\
                  write_csv(stock |> derive(n = to_int(count)), \"stock.csv\")\n";
    std::fs::write(&failing, source).unwrap();
    let (stdout, stderr, code) = run_with_threads(&failing, "2");
    assert_eq!((stdout.as_str(), code), ("", Some(1)));
    assert!(
        stderr.contains("cannot convert 'many' to an int"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(&data).unwrap(), original);
    assert_eq!(files(), ["failing.bgo", "stock.csv"]);

    // A query can replace the file that it reads.
    let trimming = dir.join("trimming.bgo");
    let source = "type Row = { item: string, count: string }\n\
                  let stock = read_csv<Row>(\"stock.csv\")\n\
                  write_csv(stock |> where(count != \"many\"), \"stock.csv\")\n\
                  write_json(read_csv<Row>(\"stock.csv\"), \"stock.json\")\n\
                  write_parquet(read_csv<Row>(\"stock.csv\"), \"stock.parquet\")\n\
                  print(count(read_parquet<Row>(\"stock.parquet\")), count(read_json<Row>(\"stock.json\")))\n";
    std::fs::write(&trimming, source).unwrap();
    let (stdout, stderr, code) = run_with_threads(&trimming, "2");
    assert_eq!(
        (stdout.as_str(), stderr.as_str(), code),
        ("2 2\n", "", Some(0))
    );
    assert_eq!(
        std::fs::read_to_string(&data).unwrap(),
        "item,count\nbolt,5\nscrew,7\n"
    );
    assert_eq!(
        files(),
        [
            "failing.bgo",
            "stock.csv",
            "stock.json",
            "stock.parquet",
            "trimming.bgo"
        ]
    );
}

#[test]
fn a_program_can_come_from_the_command_line_or_standard_input() {
    let (stdout, stderr, code) = biggo(&["run", "-e", "print(1 + 1, args())", "a", "b"], "");
    assert_eq!(stdout, "2 [\"a\", \"b\"]\n");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    let (stdout, stderr, code) = biggo(&["run", "-", "x"], "print(args(), 6 * 7)\n");
    assert_eq!(stdout, "[\"x\"] 42\n");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    // Errors name where the program came from.
    let (stdout, stderr, code) = biggo(&["run", "-e", "print(nope)"], "");
    assert!(stderr.contains(" --> <command line>:1:7"), "{stderr}");
    assert_eq!((stdout.as_str(), code), ("", Some(1)));
    let (_, stderr, code) = biggo(&["check", "-"], "let x: int = \"a\"\n");
    assert!(stderr.contains(" --> <stdin>:1:14"), "{stderr}");
    assert!(stderr.ends_with("1 error in <stdin>\n"), "{stderr}");
    assert_eq!(code, Some(1));

    // Paths in such a program start from the directory biggo runs in.
    let program = "print(read_csv<{ qty: int }>(\"testdata/run/data/sales.csv\") |> count())";
    let (stdout, stderr, code) = biggo(&["run", "-e", program], "");
    assert_eq!(
        (stdout.as_str(), stderr.as_str(), code),
        ("10\n", "", Some(0))
    );

    let (_, stderr, code) = biggo(&["run", "-e"], "");
    assert!(
        stderr.starts_with("biggo run: expected a program after `-e`\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(2));
}

/// Runs a program with these bytes on its standard input, in a folder of its own.
fn run_on(folder: &Scratch, program: &str, stdin: &[u8]) -> (String, String, Option<i32>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["run", "-e", program])
        .current_dir(&folder.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A program that reads nothing may end before all of it is written.
    let _ = child.stdin.take().unwrap().write_all(stdin);
    let output = child.wait_with_output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (
        text(output.stdout),
        text(output.stderr),
        output.status.code(),
    )
}

#[test]
fn a_table_comes_in_through_standard_input_and_goes_out_through_standard_output() {
    let folder = scratch("standard");
    let run = |program: &str, stdin: &str| run_on(&folder, program, stdin.as_bytes());
    let csv = "id,name\n1,Ann\n2,\"Bo, B\"\n3,Cy\n";
    let rows = "read_csv<{ id: int, name: string }>(\"-\")";

    // What is printed before a table comes before it, and what is printed after it, after.
    let program = format!(
        "let rows = {rows}\nprint(\"first\")\nwrite_csv(rows |> where(id > 1), \"-\")\n\
         print(\"last\", count(rows))\n"
    );
    let done = run(&program, csv);
    let expected = "first\nid,name\n2,\"Bo, B\"\n3,Cy\nlast 3\n";
    assert_eq!(done, (expected.into(), String::new(), Some(0)));
    let done = run(&format!("write_json({rows}, \"-\")"), csv);
    let expected = "{\"id\":1,\"name\":\"Ann\"}\n{\"id\":2,\"name\":\"Bo, B\"}\n\
                    {\"id\":3,\"name\":\"Cy\"}\n";
    assert_eq!(done, (expected.into(), String::new(), Some(0)));
    let program = "write_csv(read_json<{ id: int }>(\"-\"), \"-\", delimiter = \";\")\n\
                   write_markdown(read_json<{ id: int }>(\"-\"), \"-\")\n\
                   write_text(read_text(\"-\"), \"-\")\n";
    let done = run(program, "{\"id\": 7}\n");
    let expected = "id\n7\n| id |\n| ---: |\n| 7 |\n{\"id\": 7}\n";
    assert_eq!(done, (expected.into(), String::new(), Some(0)));

    // What is added to rows has no header, and a text is in the encoding that is named.
    let program = format!(
        "let rows = {rows}\nwrite_csv(rows |> take(1), \"-\")\n\
         write_csv(rows |> where(id > 2), \"-\", append = true)\n\
         write_csv(rows |> where(id > 9), \"-\", append = true)\n"
    );
    let done = run(&program, csv);
    assert_eq!(
        done,
        ("id,name\n1,Ann\n3,Cy\n".into(), String::new(), Some(0))
    );
    let program = "write_text(\"\u{e01}\\n\", \"-\", encoding = \"tis-620\")";
    let path = folder.join("text.bgo");
    std::fs::write(&path, program).unwrap();
    let done = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .arg("run")
        .arg(&path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(done.stdout, b"\xa1\n");
    let (_, stderr, code) = run(&program.replace("tis-620", "windows-1252"), "");
    assert!(
        stderr.starts_with("error: 'ก' cannot be written as windows-1252\n"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));

    // It may be packed, and in another encoding.
    let sales = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/run/data/sales.csv.gz"
    );
    let program = "print(read_csv<{ qty: int }>(\"-\") |> count())";
    let done = run_on(&folder, program, &std::fs::read(sales).unwrap());
    assert_eq!(done, ("10\n".into(), String::new(), Some(0)));
    let program = "print(read_csv<{ a: string }>(\"-\", encoding = \"tis-620\"))";
    let (stdout, _, code) = run_on(&folder, program, b"a\n\xa1\n");
    assert!(stdout.contains("| ก |"), "{stdout}");
    assert_eq!(code, Some(0));

    // Nothing at all is a table without columns.
    let (_, stderr, code) = run(&format!("print({rows})"), "");
    assert!(
        stderr.starts_with("error: standard input is empty"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
    let (_, stderr, _) = run(&format!("print({rows})"), "id,name\n1,Ann\nx,Bo\n");
    assert!(
        stderr.starts_with("error: standard input, line 3: cannot read 'x' as an int"),
        "{stderr}"
    );

    // A program that comes in there itself has no table there, and neither has the prompt.
    let (_, stderr, code) = biggo(&["run", "-"], &format!("print({rows})\n"));
    assert!(
        stderr.starts_with(
            "error: cannot read standard input: the program itself comes from there\n"
        ),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
    let (_, stderr, _) = biggo(&["repl"], &format!("{rows}\n"));
    assert!(
        stderr.starts_with(
            "error: cannot read standard input: what is typed here comes from there\n"
        ),
        "{stderr}"
    );
}

/// Whoever reads a table from a program may have enough before its end, as `head` has.
#[test]
fn a_table_that_nobody_reads_to_its_end_is_no_mistake() {
    let program = "write_csv(from_rows(map(range(0, 200000), fn(n) { { n: n } })), \"-\")\n\
                   print(\"not reached\")\n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["run", "-e", program])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut start = [0; 6];
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut start).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    assert_eq!(&start, b"n\n0\n1\n");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(output.status.code(), Some(1));
}

/// Values that are null because they cannot be read are counted, where the output of the program
/// does not show it.
#[test]
fn a_note_says_how_many_values_could_not_be_read() {
    let folder = scratch("notes");
    let mut rows = String::from("id,n\n");
    for id in 0..100_000 {
        let n = match id {
            70_000 | 90_000 => "none".to_string(),
            _ => id.to_string(),
        };
        rows += &format!("{id},{n}\n");
    }
    std::fs::write(folder.0.join("t.csv"), rows).unwrap();
    let source = "type Row = { id: int, n: int? }\n\
                  let rows = read_csv<Row>(\"t.csv\", on_error = \"null\")\n";
    let program = folder.0.join("all.bgo");
    std::fs::write(
        &program,
        format!("{source}print(rows |> agg(n = count(n)))\n"),
    )
    .unwrap();
    let one = run_with_threads(&program, "1");
    assert_eq!(
        one.0,
        "+-------+\n|     n |\n+-------+\n| 99998 |\n+-------+\n"
    );
    assert_eq!(
        one.1,
        "note: null stands for 2 values that could not be read; the first: t.csv, line 70002: \
         cannot read 'none' as an int for column `n`\n"
    );
    assert_eq!(one.2, Some(0));
    assert_eq!(run_with_threads(&program, "8"), one);

    // Two queries of the same file say it once, and a column that nobody asks for says nothing.
    std::fs::write(
        &program,
        format!("{source}print(count(rows |> where(n > 5)), count(rows |> where(n > 6)))\n"),
    )
    .unwrap();
    let (_, stderr, _) = run_with_threads(&program, "8");
    assert_eq!(stderr.matches("note: ").count(), 1, "{stderr}");
    std::fs::write(
        &program,
        format!("{source}print(rows |> agg(id = max(id)))\n"),
    )
    .unwrap();
    let (_, stderr, _) = run_with_threads(&program, "8");
    assert_eq!(stderr, "");
}

#[test]
fn rows_are_added_to_a_file_all_or_none() {
    let folder = scratch("adding");
    let run = |program: &str| run_on(&folder, program, b"");
    let log = folder.0.join("log.csv");
    let original = "id,text\n1,one\n";
    std::fs::write(&log, original).unwrap();
    let names = || std::fs::read_dir(&folder.0).unwrap().count();

    // A query that fails partway adds nothing, and leaves nothing behind.
    let program = "let rows = from_rows(map(range(0, 100000), fn(n) { { n: n } }))\n\
                   write_csv(rows |> select(id = n, text = to_string(1000 % (99999 - n))), \
                   \"log.csv\", append = true)\n";
    let (_, stderr, code) = run(program);
    assert!(stderr.starts_with("error: division by zero"), "{stderr}");
    assert_eq!(code, Some(1));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), original);
    assert_eq!(names(), 1);

    // Neither do rows of another kind.
    let add = |rows: &str, to: &str| {
        let (_, stderr, code) = run(&format!(
            "write_{to}(from_rows([{rows}]), {})",
            match to {
                "csv" => "\"log.csv\", append = true",
                "json" => "\"log.json\", append = true",
                _ => "\"log.db\", \"log\", append = true",
            }
        ));
        let first = stderr.lines().next().unwrap_or_default().to_string();
        (first, code)
    };
    assert_eq!(
        add("{ text: \"two\", id: 2 }", "csv").0,
        "error: cannot add to log.csv: its columns are id, text, and those of the table are text, \
         id; `select` puts them in that order"
    );
    assert_eq!(
        add("{ id: 2 }", "csv").0,
        "error: cannot add to log.csv: its columns are id, text, and those of the table are id"
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), original);
    assert_eq!(add("{ id: 2, text: \"two\" }", "csv").1, Some(0));
    let expected = format!("{original}2,two\n");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), expected);

    std::fs::write(folder.0.join("log.json"), "[{\"id\": 1}]").unwrap();
    assert_eq!(
        add("{ id: 2 }", "json").0,
        "error: cannot add to log.json: it holds one array, and not an object on each line"
    );
    assert_eq!(add("{ id: 1, text: \"one\" }", "sql").1, Some(0));
    assert_eq!(
        add("{ id: 2, name: \"two\" }", "sql").0,
        "error: cannot write log.db: the table `log` has no column `name`; its columns are id, text"
    );

    // Rows cannot be put behind what is packed.
    let (_, stderr, _) = run("write_csv(from_rows([{ id: 1 }]), \"a.csv.gz\")\n\
         write_csv(from_rows([{ id: 2 }]), \"a.csv.gz\", append = true)\n");
    assert!(
        stderr.starts_with(
            "error: cannot add to a.csv.gz: it is a packed file, which can only be written whole\n"
        ),
        "{stderr}"
    );
}

#[test]
fn fmt_formats_standard_input_to_standard_output() {
    let (stdout, stderr, code) = biggo(&["fmt", "-"], "let  xs=[1,2 ,3]\nprint( xs )\n");
    assert_eq!(stdout, "let xs = [1, 2, 3]\nprint(xs)\n");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    // Text that does not parse is reported, and nothing is written.
    let (stdout, stderr, code) = biggo(&["fmt", "-"], "let x = \n");
    assert!(stderr.contains(" --> <stdin>:1:"), "{stderr}");
    assert_eq!((stdout.as_str(), code), ("", Some(1)));
}

#[test]
fn help_describes_a_builtin_function() {
    let (stdout, stderr, code) = biggo(&["help", "starts_with"], "");
    assert!(
        stdout.starts_with("string:\n  starts_with(s, part)\n"),
        "{stdout}"
    );
    assert!(stdout.contains("    Returns: bool\n"), "{stdout}");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    let (stdout, stderr, code) = biggo(&["help", "start"], "");
    assert!(
        stderr.starts_with("biggo help: there is no built-in function `start`;"),
        "{stderr}"
    );
    assert!(
        stderr.contains("starts_with") && stderr.contains("start_of_month"),
        "{stderr}"
    );
    assert_eq!((stdout.as_str(), code), ("", Some(1)));

    let (stdout, _, code) = biggo(&["help", "??"], "");
    let entry = "Keywords and operators:\n  a ?? b\n    a if it is not null, otherwise b\n";
    assert!(stdout.starts_with(entry) && code == Some(0), "{stdout}");
    let (stdout, _, code) = biggo(&["help", "--list", "window"], "");
    let entry = "Window function:\n  row_number()\n";
    assert!(stdout.starts_with(entry) && code == Some(0), "{stdout}");
    let (_, stderr, code) = biggo(&["help", "--list", "colours"], "");
    let answer = "biggo help: there is no group `colours`; the groups are ";
    assert!(stderr.starts_with(answer) && code == Some(1), "{stderr}");
}

/// `biggo help` knows every function that the checker does.
#[test]
fn help_has_an_entry_for_every_builtin_function() {
    for name in biggo_types::builtin_names() {
        let (stdout, stderr, code) = biggo(&["help", name], "");
        assert!(code == Some(0) && stdout.contains(name), "{name}: {stderr}");
    }
}

/// `:help` tells how a name is declared too, with the comment above it.
#[test]
fn repl_describes_what_the_program_declares() {
    let dir = scratch("repl_describes");
    let shop = "// With tax,\n//\n// in all.\nfn total<T>(x: T,\n  qty: int = 1) {\n  x\n}\n\n\
                // A sale.\ntype Sale = { qty: int }\nfn plain(n: int) { [n] }\n";
    std::fs::write(dir.join("shop.bgo"), shop).unwrap();
    let session = "\
import \"shop.bgo\" as shop
let rate = 0.07
let xs = [rate]
:help shop.total
:help shop.Sale
:help shop.plain
:help rate
:help xs
:help shop
:help shop.nope
let count = 5
:help count
";
    let (stdout, stderr, code) = biggo_in(&dir, &["repl"], session);
    let shown = "\
fn total<T>(x: T,
  qty: int = 1)
  With tax,

  in all.
  (shop.bgo:4)
type Sale = { qty: int }
  A sale.
  (shop.bgo:10)
fn plain(n: int) -> list<int>
  (shop.bgo:11)
rate: float = 0.07
xs: list<float>
import \"shop.bgo\" as shop
count: int = 5
";
    assert!(stdout.starts_with(shown), "{stdout}");
    assert!(stdout.contains("  count()\n"), "{stdout}");
    let complaint = "there is no built-in function `shop.nope`\n";
    assert_eq!((stderr.as_str(), code), (complaint, Some(0)));
}

#[test]
fn repl_has_commands_of_its_own() {
    let session = "\
let t = from_rows([{ a: 1, b: \"x\" }])
:type t |> where(a > 0) |> select(b)
:type 1 + 2.5
:type fn(n: int) { [n] }
fn first_of<T>(xs: list<T>, n: int = 0) -> T? { xs[n] }
:type first_of
:type first_of([1.5])
:help ends_with
:type let y = 1
:type
:type nope
:wat
:help nonesuch
y
let qty = 5
:reset
from_rows([{ qty: 7 }]) |> where(qty > 6) |> count()
:quit
print(\"not reached\")
";
    let (stdout, stderr, code) = biggo(&["repl"], session);
    let shown = "\
table<{b: string}>
float
fn(n: int) -> list<int>
fn(xs: list<T>, n: int) -> T?
float?
string:
  ends_with(s, part)
";
    assert!(stdout.starts_with(shown), "{stdout}");
    // Without `:reset`, `qty` would be a column and a variable.
    assert!(stdout.ends_with("\n1\n"), "{stdout}");
    let complaints = "\
`:type` takes one expression
`:type` takes an expression, as in `:type 1 + 2`
error: undefined name `nope`
 --> <repl>:1:1
  |
1 | nope
  | ^^^^

unknown command `:wat`; `:help` lists the commands
there is no built-in function `nonesuch`
error: undefined name `y`
";
    // Asking for a type defines nothing: `y` is still unknown afterwards.
    assert!(stderr.starts_with(complaints), "{stderr}");
    assert_eq!(code, Some(0));

    // The words of other languages work too, until the session gives them a meaning.
    let (stdout, stderr, code) = biggo(&["repl"], "help\nexit()\nprint(\"not reached\")\n");
    assert!(stdout.starts_with(":help ") && !stdout.contains("not reached"));
    assert_eq!((stderr.as_str(), code), ("", Some(0)));
    let (stdout, stderr, code) = biggo(&["repl"], "let quit = 5\nquit\nquit + 1\n");
    assert_eq!((&*stdout, &*stderr, code), ("5\n6\n", "", Some(0)));
}

/// Runs a one-line program from the root of the project and gives what it wrote as an error.
fn failure_of(program: &str) -> String {
    let (stdout, stderr, code) = biggo(&["run", "-e", program], "");
    assert_eq!(
        (stdout.as_str(), code),
        ("", Some(1)),
        "{program}: {stderr}"
    );
    stderr.lines().next().unwrap_or("").to_string()
}

#[test]
fn files_that_do_not_fit_their_options_are_explained() {
    let data = "testdata/run/data";
    let cases = [
        (
            format!("print(read_csv<{{ id: int }}>(\"{data}/no_header.csv\", skip = 9))"),
            format!(
                "error: {data}/no_header.csv has nothing after the 9 lines that `skip` passes over"
            ),
        ),
        (
            format!(
                "let lines = 0 - 1\nprint(read_csv<{{ id: int }}>(\"{data}/sales.csv\", skip = lines))"
            ),
            "error: `skip` cannot be negative, found -1".to_string(),
        ),
        (
            format!(
                "print(read_csv<{{ a: int, b: string, c: int, d: float?, e: string, f: int }}>\
                 (\"{data}/no_header.csv\", header = false))"
            ),
            format!("error: {data}/no_header.csv has 5 columns, but its row type has 6"),
        ),
        (
            format!(
                "print(read_csv<{{ a: string }}>(\"{data}/report_title.csv\", header = false))"
            ),
            format!(
                "error: {data}/report_title.csv, line 4: the row has 5 fields, but the first row has 1"
            ),
        ),
        (
            format!("print(read_json<{{ id: int }}>(\"{data}/bad_array.json\"))"),
            format!(
                "error: {data}/bad_array.json, item 2: every item must be one JSON object, but this \
                 one is 5"
            ),
        ),
        (
            format!("print(read_json<{{ id: int }}>(\"{data}/open_array.json\"))"),
            format!(
                "error: {data}/open_array.json starts a JSON array with `[`, but does not end with `]`"
            ),
        ),
        (
            format!("print(read_parquet<{{ id: int }}>(\"{data}/*.parquet\"))"),
            format!("error: no file matches {data}/*.parquet"),
        ),
        (
            format!("print(read_excel<{{ id: int }}>(\"{data}/book.xlsx\", sheet = \"Nope\"))"),
            format!("error: {data}/book.xlsx has no sheet \"Nope\"; its sheets are Sales, Plain, สาขา, Block"),
        ),
        (
            format!("print(read_excel<{{ id: int }}>(\"{data}/book.xlsx\", range = \"F:B\"))"),
            "error: `range` names the first and the last cell of a block, as in \"B3:F200\", or its \
             first and last column, as in \"B:F\"; found \"F:B\""
                .to_string(),
        ),
        (
            format!("print(read_excel<{{ id: int }}>(\"{data}/missing.xlsx\"))"),
            format!("error: cannot open {data}/missing.xlsx: there is no such file"),
        ),
        (
            format!("print(read_excel<{{ id: int }}>(\"{data}/sales.csv\"))"),
            format!(
                "error: {data}/sales.csv is not a workbook by its name; those that can be read are \
                 .xlsx, .xlsm, .xlsb, .xls and .ods"
            ),
        ),
        (
            format!("print(read_excel<{{ id: int, branch: int }}>(\"{data}/book.xlsx\", skip = 3))"),
            format!(
                "error: {data}/book.xlsx, sheet \"Sales\", cell B5: cannot read 'north' as an int \
                 for column `branch`"
            ),
        ),
        (
            format!("print(read_excel<{{ id: int, units: int }}>(\"{data}/book.xlsx\", skip = 3))"),
            format!(
                "error: {data}/book.xlsx, sheet \"Sales\", cell C6: column `units` has no value, \
                 but is declared `int`; declare it `int?`"
            ),
        ),
        (
            format!(
                "print(read_excel<{{ a: int, b: string, c: int, d: int }}>\
                 (\"{data}/book.xlsx\", sheet = \"Plain\", header = false))"
            ),
            format!("error: sheet \"Plain\" of {data}/book.xlsx has 3 columns, but its row type has 4"),
        ),
        (
            format!("print(read_excel<{{ id: int }}>(\"{data}/book.xlsx\", skip = 99))"),
            format!("error: sheet \"Sales\" of {data}/book.xlsx has no rows to read"),
        ),
        (
            "write_excel(from_rows([{ a: 1 }]), \"target/never.xlsx\", sheet = \"a/b\")".to_string(),
            "error: a sheet cannot be named \"a/b\": a name has 1 to 31 characters, none of them [ ] : * ? / \\, and no ' at either end"
                .to_string(),
        ),
    ];
    for (program, expected) in cases {
        assert_eq!(failure_of(&program), expected, "{program}");
    }
}

#[test]
fn a_program_reads_the_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args([
            "run",
            "-e",
            "print(env(\"BIGGO_TEST_REGION\"), env(\"BIGGO_TEST_UNSET\"))",
        ])
        .env("BIGGO_TEST_REGION", "north east")
        .env_remove("BIGGO_TEST_UNSET")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "north east null\n");
    assert!(output.status.success());
}

#[test]
fn infer_writes_the_row_type_of_a_file() {
    let data = "testdata/run/data";
    let (stdout, stderr, code) = biggo(
        &["infer", &format!("{data}/report_title.csv"), "--skip", "3"],
        "",
    );
    let expected = "\
// \"NA\" and \"-\" seem to stand for missing values, and `nulls` names them; \
that makes null of them in `region`, `note` too
type ReportTitle = {
  id: int,
  region: string?,
  units: int?,
  price: float?,
  note: string?,
}

let report_title = read_csv<ReportTitle>(\"testdata/run/data/report_title.csv\", skip = 3, \
nulls = [\"NA\", \"-\"])
";
    assert_eq!(
        (stdout.as_str(), stderr.as_str(), code),
        (expected, "", Some(0))
    );

    // The delimiter is found out, and so is an encoding that the file itself gives away.
    let (stdout, _, code) = biggo(&["infer", &format!("{data}/people.tsv")], "");
    assert!(
        stdout
            .ends_with("read_csv<People>(\"testdata/run/data/people.tsv\", delimiter = \"\\t\")\n"),
        "{stdout}"
    );
    assert_eq!(code, Some(0));
    let (stdout, _, _) = biggo(&["infer", &format!("{data}/amounts.csv")], "");
    assert!(stdout.contains("delimiter = \";\""), "{stdout}");
    let (stdout, _, _) = biggo(&["infer", &format!("{data}/utf16.csv")], "");
    assert!(stdout.contains("encoding = \"utf-16le\""), "{stdout}");

    // Any other encoding has to be named.
    let (stdout, stderr, code) = biggo(&["infer", &format!("{data}/thai_tis620.csv")], "");
    assert!(
        stderr.contains("is not UTF-8 text; if it is in another encoding, name it"),
        "{stderr}"
    );
    assert_eq!((stdout.as_str(), code), ("", Some(1)));
    let (stdout, _, code) = biggo(
        &[
            "infer",
            &format!("{data}/thai_tis620.csv"),
            "--encoding",
            "tis-620",
        ],
        "",
    );
    assert!(
        stdout.contains("  ชื่อ: string,\n") && stdout.contains("encoding = \"windows-874\""),
        "{stdout}"
    );
    assert_eq!(code, Some(0));

    let (stdout, _, code) = biggo(
        &["infer", &format!("{data}/no_header.csv"), "--no-header"],
        "",
    );
    assert!(
        stdout.contains("  column_1: int,\n  column_2: string,\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  column_4: float?,\n") && stdout.contains(", header = false)"),
        "{stdout}"
    );
    assert_eq!(code, Some(0));

    // JSON, as lines and as one array; a list is read as its text.
    let (stdout, _, code) = biggo(&["infer", &format!("{data}/items.json")], "");
    let expected = "\
// `tags` holds lists, read as their JSON text: explode(tags, json = true) makes a row of each item
type Items = {
  id: int,
  name: string,
  tags: string?,
  score: float?,
  joined: date?,
}

let items = read_json<Items>(\"testdata/run/data/items.json\")
";
    assert_eq!((stdout.as_str(), code), (expected, Some(0)));

    let (_, stderr, code) = biggo(&["infer", "README.md"], "");
    assert!(
        stderr.starts_with("biggo infer: cannot tell what kind of file README.md is"),
        "{stderr}"
    );
    assert_eq!(code, Some(1));
    let (_, stderr, code) = biggo(&["infer"], "");
    assert!(
        stderr.starts_with("biggo infer: expected a file\n\nusage: biggo infer"),
        "{stderr}"
    );
    assert_eq!(code, Some(2));
}

/// The fields of objects inside others are columns of their own, named by the way to them, and
/// the rows can be in a list.
#[test]
fn infer_looks_into_the_objects_of_a_json_file() {
    let data = "testdata/run/data";
    let inferred = |args: &[&str]| biggo(&[&["infer"], args].concat(), "");
    let (stdout, _, code) = inferred(&[&format!("{data}/nested.jsonl"), "items"]);
    let expected = "\
type Items = {
  sku: string,
  qty: int,
  `price.each`: float?,
}

let items = read_json<Items>(\"testdata/run/data/nested.jsonl\", rows = \"items\")
";
    assert_eq!((stdout.as_str(), code), (expected, Some(0)));

    // A file that is one object has its rows in a list.
    let expected = "\
// The rows are the objects in the list `result.rows`; columns can have what is around it too: \
`$.page`, `$.next`, `$.result.total`
type Answer = {
  id: int,
  `user.login`: string?,
  at: datetime?,
}

let answer = read_json<Answer>(\"testdata/run/data/answer.json.gz\", rows = \"result.rows\")
";
    let (stdout, _, code) = inferred(&[&format!("{data}/answer.json.gz")]);
    assert_eq!((stdout.as_str(), code), (expected, Some(0)));
    let (stdout, _, _) = inferred(&[&format!("{data}/answer.json"), "result.rows"]);
    assert!(stdout.contains("let rows = read_json<Rows>("), "{stdout}");

    let dir = scratch("infer-nested");
    let infer = |text: &str, more: &[&str]| {
        let path = dir.join("x.json");
        std::fs::write(&path, text).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .args([&["infer", "x.json"], more].concat())
            .current_dir(&dir)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (text(&output.stdout), text(&output.stderr))
    };
    // What is an object at times and something else at others is text, and so are objects whose
    // names are values.
    let days: Vec<String> = (0..101).map(|day| format!("\"d{day}\": {day}")).collect();
    let (program, _) = infer(
        &format!(
            "{{\"a\": {{\"b\": 1}}, \"c\": {{\"d.e\": 2}}, \"days\": {{{}}}}}\n\
             {{\"a\": 5, \"c\": {{}}, \"days\": {{}}}}",
            days.join(", ")
        ),
        &[],
    );
    let expected = "\
// `a` holds objects or lists among other values, read as their JSON text
// `days` holds objects with more than 100 different fields, read as their JSON text: \
json_get(days, \"...\") takes one out
type X = {
  a: string,
  `c[\"d.e\"]`: int?,
  days: string,
}
";
    assert!(program.starts_with(expected), "{program}");
    // Mistakes in the name of the list.
    let object = "{\"a\": {\"list\": [{\"n\": 1}]}, \"b\": 5, \"c\": [1]}";
    let cases = [
        (
            "list",
            "no object of x.json has a list `list`; the first one has `a.list`",
        ),
        (
            "a..b",
            "`a..b` is no path into a JSON value: a name is missing",
        ),
        (
            "c",
            "x.json, item 1: every row must be one JSON object, but this one is 1",
        ),
    ];
    for (list, message) in cases {
        for text in [object.to_string(), format!("{object}\n{object}")] {
            let (_, stderr) = infer(&text, &[list]);
            let told = stderr.strip_prefix("biggo infer: ").unwrap_or(&stderr);
            let told = told.replace("object 1, item 1 of `c`", "item 1");
            assert!(told.starts_with(message), "{stderr}");
        }
    }
}

/// What `infer` prints is a program: the type it writes reads the file it was made from.
#[test]
fn what_infer_writes_runs() {
    let dir = scratch("infer");
    let table = "from_rows([{ id: 1, at: @2026-01-05, price: 2.5d, ok: true, note: \"a\" }, \
                 { id: 2, at: @2026-01-06, price: 0.75d, ok: false, note: \"b\" }])";
    let write = format!(
        "let t = {table}\nwrite_parquet(t, \"t.parquet\")\nwrite_sql(t, \"shop.db\", \"orders\")\n\
         write_csv(t, \"plain.csv\")\nwrite_json(t, \"lines.json\")\nwrite_excel(t, \"book.xlsx\")\n"
    );
    std::fs::write(dir.join("write.bgo"), write).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let (_, stderr, code) = biggo(&["run", &path("write.bgo")], "");
    assert_eq!((stderr.as_str(), code), ("", Some(0)));

    let rows = "[{\"id\": 1, \"at\": \"2026-01-05\", \"ok\": true, \"by\": {\"a.b\": []}}, \
                {\"id\": 2, \"at\": \"2026-01-06\", \"ok\": false, \"by\": {\"a.b\": null}}]";
    let object = format!("{{\"n\": 1, \"in it\": {{\"rows\": {rows}}}, \"few\": [{{}}]}}");
    std::fs::write(dir.join("object.json"), &object).unwrap();
    std::fs::write(dir.join("objects.json"), format!("{object}{{\"n\": 2}}")).unwrap();

    let sources: [&[&str]; 7] = [
        &["t.parquet"],
        &["shop.db", "orders"],
        &["plain.csv"],
        &["lines.json"],
        &["book.xlsx"],
        &["object.json"],
        &["objects.json", "in it.rows"],
    ];
    for source in sources {
        let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .arg("infer")
            .args(source)
            .current_dir(&dir)
            .output()
            .unwrap();
        let program = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{source:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // A database keeps a truth value as a number, and says that any column may be null.
        let (id, ok) = match source[0] {
            "shop.db" => ("  id: int?,\n", "  ok: int?,\n"),
            _ => ("  id: int,\n", "  ok: bool,\n"),
        };
        assert!(program.contains(id) && program.contains(ok), "{program}");
        assert!(program.contains("  at: date"), "{program}");
        // The last line names the table; print how many of its rows are of the fifth.
        let name = program.lines().last().unwrap().split(' ').nth(1).unwrap();
        let program = format!("{program}print({name} |> where(day(at) == 5) |> count())\n");
        let ran = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .args(["run", "-"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                child.stdin.take().unwrap().write_all(program.as_bytes())?;
                child.wait_with_output()
            })
            .unwrap();
        let shown = (
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr),
        );
        assert_eq!(
            (shown.0.as_ref(), shown.1.as_ref()),
            ("1\n", ""),
            "{source:?}:\n{program}"
        );
    }

    // A database is described a table at a time.
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["infer", "shop.db"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "a database needs the name of a table after it; in shop.db, its tables are orders"
        ),
        "{stderr}"
    );
}

/// What `infer` says of columns that no type reads as they are is what a program can call.
#[test]
fn what_infer_says_of_a_column_reads_it() {
    let dir = scratch("infer-calls");
    let run = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_biggo"));
        let output = command.args(args).current_dir(&dir).output().unwrap();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (text(output.stdout), text(output.stderr))
    };
    std::fs::create_dir(dir.join("orders")).unwrap();
    let january = "id,paid,share,open,qty\n1,13/01/2026,12.5%,Yes,5\n2,N/A,3%,No,TBD\n";
    let february = "qty,id,paid,share,open,note\n7,3,05/02/2026,100%,No,x\n8,4,14/02/2026,0%,No,\n";
    std::fs::write(dir.join("orders/2026-01.csv"), january).unwrap();
    std::fs::write(dir.join("orders/2026-02.csv"), february).unwrap();
    let (program, stderr) = run(&["infer", "orders/*.csv"]);
    let expected = "\
// 2 files match, and the types are those that fit all of them
// `note` is not in orders/2026-01.csv, and is left out
// `paid` holds dates written like 13/01/2026: `date_format` says how they are read, that one \
as 2026-01-13
// `share` holds numbers written like 12.5%: `decimal` says how they are read, that one as 0.125
// `open` holds truth values written like Yes: to_bool(open) reads them
// `qty` is an int but for \"TBD\" in orders/2026-01.csv, line 3: \
try_to_int(qty) makes null of that
// \"N/A\" seems to stand for a missing value, and `nulls` names it
type Orders = {
  id: int,
  paid: date?,
  share: float,
  open: string,
  qty: string,
}

let orders = read_csv<Orders>(\"orders/*.csv\", nulls = [\"N/A\"], decimal = \".\", \
date_format = \"%d/%m/%Y\")
";
    assert_eq!((program.as_str(), stderr.as_str()), (expected, ""));
    let calls = "\
orders
  |> derive(open = to_bool(open), qty = try_to_int(qty))
  |> agg(last = max(paid), share = sum(share), open = count_if(open), qty = sum(qty))
  |> print()
";
    let (stdout, stderr) = run(&["run", "-e", &format!("{program}{calls}")]);
    assert_eq!(stderr, "");
    assert!(
        stdout.contains("| 2026-02-14 | 1.155 |    1 |  20 |"),
        "{stdout}"
    );

    // The call names one form of dates, and one of numbers. The function that reads a column with
    // another form is named, and so is that for one with a word in it.
    let mixed = "a;b;c;d;e\n31/12/2569;1.234,50;12-31-2026;1.200;07/2026\n01/02/2569;(3);\
                 11-30-2026;7;soon\n";
    std::fs::write(dir.join("mixed.csv"), mixed).unwrap();
    let (program, _) = run(&["infer", "mixed.csv"]);
    let expected = "\
// `a` holds dates written like 31/12/2569: `date_format` says how they are read, that one \
as 2026-12-31
// `b` holds numbers written like 1.234,50: `decimal` says how they are read, that one as 1234.5
// `c` holds dates written like 12-31-2026: parse_date(c, \"%m-%d-%Y\") reads them
// `d` holds numbers written like 1.200: `decimal` says how they are read, that one as 1200
type Mixed = {
  a: date,
  b: float,
  c: string,
  d: int,
  e: string,
}

let mixed = read_csv<Mixed>(\"mixed.csv\", delimiter = \";\", decimal = \",\", \
date_format = \"%d/%m/%Y\", era = \"buddhist\")
";
    assert_eq!(program, expected);
    let calls = "print(mixed |> derive(c = parse_date(c, \"%m-%d-%Y\")) |> agg(a = max(a), b = sum(b), c = max(c), d = sum(d)))";
    let (stdout, stderr) = run(&["run", "-e", &format!("{program}{calls}")]);
    assert_eq!(stderr, "");
    assert!(
        stdout.contains("| 2026-12-31 | 1231.5 | 2026-12-31 | 1207 |"),
        "{stdout}"
    );

    // What stands for a missing value can be named, and hides no type then.
    let (program, _) = run(&["infer", "orders/2026-01.csv", "--nulls", "TBD,x"]);
    assert!(
        program.contains("  qty: int?,\n") && program.contains("nulls = [\"TBD\", \"x\", \"N/A\"]"),
        "{program}"
    );

    // One call reads files of one kind only.
    std::fs::write(dir.join("orders/2026-03.csv"), "id;paid\n5;1\n").unwrap();
    let (stdout, stderr) = run(&["infer", "orders/*.csv"]);
    assert!(
        stdout.is_empty()
            && stderr.contains(
                "orders/2026-01.csv has \",\" between its columns, and orders/2026-03.csv has \";\""
            ),
        "{stderr}"
    );
    let (_, stderr) = run(&["infer", "orders/2027*.csv"]);
    assert_eq!(stderr, "biggo infer: no file matches orders/2027*.csv\n");
}

/// The names in a data file are written by whoever made the file. However odd they are, the
/// program that `infer` prints reads the file, and holds nothing that the file wrote as code.
#[test]
fn what_infer_writes_holds_no_code_of_the_file() {
    let dir = scratch("infer-names");
    let names = [
        "x`: int }\nprint(\"code from the header\")\ntype Z = { `y",
        "in",
        "type",
        "2nd half",
        "ยอดขายที่ปิด",
        "a\\b",
        "say \"hi\"",
        "tab\there",
        "// not a comment",
        "\u{202e}reversed",
    ];
    let quoted = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let header: Vec<String> = names.iter().map(|name| quoted(name)).collect();
    let values: Vec<String> = (1..=names.len()).map(|value| value.to_string()).collect();
    let csv = format!("{}\n{}\n", header.join(","), values.join(","));
    std::fs::write(dir.join("ที่ มา.csv"), csv).unwrap();
    let json = |text: &str| {
        let text = text.replace('\\', "\\\\").replace('"', "\\\"");
        text.replace('\n', "\\n").replace('\t', "\\t")
    };
    let entries = names.iter().zip(&values);
    let entries: Vec<String> = entries
        .map(|(name, value)| format!("\"{}\": {value}", json(name)))
        .collect();
    // A value that has no type in the language is told of in a comment, by its name.
    let list = "x\nprint(\"from a comment\")\n//";
    let object = format!("[{{{}, \"{}\": [1]}}]", entries.join(", "), json(list));
    std::fs::write(dir.join("in.json"), object).unwrap();

    let run = |args: &[&str], stdin: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_biggo"))
            .args(args)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.as_bytes()).unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    // The same table in the other kinds of file, under names that need care too.
    let (program, complaint) = run(&["infer", "ที่ มา.csv"], "");
    assert_eq!(complaint, "");
    let table = program.lines().last().unwrap().split(' ').nth(1).unwrap();
    let write = format!(
        "{program}write_parquet({table}, \"ที่ มา.parquet\")\n\
         write_excel({table}, \"let.xlsx\", sheet = \"ที่ 'หนึ่ง' ก\")\n\
         write_sql({table}, \"order.db\", \"order\")\n\
         write_sql({table}, \"order.db\", \"my \\\"orders\\\"\")\n"
    );
    assert_eq!(run(&["run", "-"], &write), (String::new(), String::new()));

    let sources: [&[&str]; 6] = [
        &["ที่ มา.csv"],
        &["in.json"],
        &["ที่ มา.parquet"],
        &["let.xlsx"],
        &["order.db", "order"],
        &["order.db", "my \"orders\""],
    ];
    for source in sources {
        let (program, complaint) = run(&[&["infer"], source].concat(), "");
        assert_eq!(complaint, "", "{source:?}");
        let table = program.lines().last().unwrap().split(' ').nth(1).unwrap();
        let program = format!(
            "{program}let row = to_rows({table})[0]\n\
             print(row.`2nd half`, row.`ยอดขายที่ปิด`, row.`in`, row.`type`)\n"
        );
        let shown = run(&["run", "-"], &program);
        assert_eq!(
            shown,
            ("4 5 2 3\n".to_string(), String::new()),
            "{source:?}:\n{program}"
        );
        // Formatting leaves the names as they are.
        let (formatted, complaint) = run(&["fmt", "-"], &program);
        assert_eq!(complaint, "", "{source:?}");
        assert_eq!(run(&["run", "-"], &formatted), shown, "{formatted}");
    }
}

/// Needs a PostgreSQL server: set `BIGGO_TEST_POSTGRES` to the address of a database that
/// can be written to, such as `postgres://app:password@localhost:5432/shop`. Without it the
/// test passes without having tried anything.
#[test]
fn a_postgres_server_is_read_and_written() {
    let Ok(address) = std::env::var("BIGGO_TEST_POSTGRES") else {
        return;
    };
    let program = r#"
let db = env("BIGGO_TEST_POSTGRES") ?? ""
let people = from_rows([
  { id: 1, name: "Ann, \"A\"", score: 9.5, joined: @2026-01-05, at: @2026-01-05T09:30:00, ok: true, paid: 12.50d, took: minutes(2), note: "" },
  { id: 2, name: "สมหญิง", score: 0.0 / 0.0, joined: @2026-02-28, at: @2026-02-28T23:59:59, ok: false, paid: 0.000001d, took: seconds(1), note: "two\nlines" },
]) |> derive(maybe = if id > 1 { id * 10 } else { null })
write_sql(people, db, "biggo_test_people")

type Person = { id: int, name: string, score: float, joined: date, at: datetime, ok: bool, paid: decimal, took: duration, note: string?, maybe: int? }
let back = read_sql<Person>(db, "select * from biggo_test_people order by id")
assert_eq(back, people)
print(back |> where(ok) |> select(id, name, paid, note, maybe))

// A query that ends in a semicolon, one that ends in a comment, and the server stopping
// after a row.
print(read_sql<Person>(db, "select * from biggo_test_people order by id desc;") |> select(id, at) |> take(1))
print(read_sql<Person>(db, "select * from biggo_test_people where id = 1 -- the first") |> select(id) |> count())
type Made = { n: int, label: string, big: decimal, moment: datetime, flag: bool? }
print(read_sql<Made>(db, "select count(*) as n, 'x' || 'y' as label, 12345678901234567890.123456::numeric as big, timestamptz '2026-01-05 09:30:00+07' as moment, null::boolean as flag from biggo_test_people", zone = "Asia/Bangkok"))

// A table is replaced whole, and one that is read can be the one that is written.
write_sql(back |> where(id > 1), db, "public.biggo_test_people")
print(read_sql<{ id: int }>(db, "select id from biggo_test_people") |> count())

// Rows are added to a table that is there, whatever the order of its columns, and to one that is
// not there yet.
write_sql(back |> derive(id = id + 10) |> select(name, id, paid), db, "biggo_test_people", append = true)
write_sql(from_rows([{ a: 1 }]), db, "biggo_test_added", append = true)
type Short = { id: int, name: string, paid: decimal, ok: bool? }
print(read_sql<Short>(db, "select * from biggo_test_people order by id"))
print(read_sql<{ a: int }>(db, "select a from biggo_test_added") |> distinct(a))
print(read_sql<{ nope: int }>(db, "select id from biggo_test_people"))
"#;
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["run", "-e", program])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = "\
+----+----------+------+------+-------+
| id | name     | paid | note | maybe |
+----+----------+------+------+-------+
|  1 | Ann, \"A\" | 12.5 |      |  null |
+----+----------+------+------+-------+
+----+---------------------+
| id | at                  |
+----+---------------------+
|  2 | 2026-02-28T23:59:59 |
+----+---------------------+
1
+---+-------+-----------------------------+---------------------+------+
| n | label |                         big | moment              | flag |
+---+-------+-----------------------------+---------------------+------+
| 2 | xy    | 12345678901234567890.123456 | 2026-01-05T09:30:00 | null |
+---+-------+-----------------------------+---------------------+------+
1
+----+-------+----------+-------+
| id | name  |     paid | ok    |
+----+-------+----------+-------+
|  2 | สมหญิง | 0.000001 | false |
| 12 | สมหญิง | 0.000001 | null  |
+----+-------+----------+-------+
+---+
| a |
+---+
| 1 |
+---+
";
    assert_eq!(stdout, expected, "{stderr}");
    // The address is named without its password.
    let shown = biggo_plan::source::server(&address).unwrap().unwrap().shown;
    let complaint = format!("error: {shown} has no column `nope`; its columns are id\n");
    assert!(stderr.starts_with(&complaint), "{stderr}");
    if let Some((_, rest)) = address.split_once("://")
        && let Some((login, _)) = rest.split_once('@')
        && let Some((_, password)) = login.split_once(':')
    {
        assert!(!stderr.contains(password), "the password is in a message");
    }
}

#[test]
fn the_address_of_a_server_is_shown_without_its_password() {
    let program = "\
let shop = \"postgres://report:hunter2@localhost:1/shop?sslmode=disable\"
let orders = read_sql<{ id: int, total: decimal }>(shop, \"select id, total, placed from orders\")
explain(orders |> where(id > 5) |> select(total) |> take(3))
print(orders)
";
    let (stdout, stderr, code) = biggo(&["run", "-e", program], "");
    let plan = "\
plan:
  Limit: take 3
    Project: total
      Filter: id > 5
        Scan postgres \"postgres://report:***@localhost:1/shop?sslmode=disable\" \
\"select id, total, placed from orders\": id, total
";
    assert!(stdout.starts_with(plan), "{stdout}");
    // Nothing listens there, and the message says where without saying the password.
    let complaint = "error: cannot connect to postgres://report:***@localhost:1/shop?sslmode=disable: \
                     error connecting to server: ";
    assert!(stderr.starts_with(complaint), "{stderr}");
    assert!(!stdout.contains("hunter2") && !stderr.contains("hunter2"));
    assert_eq!(code, Some(1));

    let (_, stderr, _) = biggo(
        &[
            "run",
            "-e",
            "let db = \"postgres://u:hunter2@local host/db\"\nwrite_sql(from_rows([{ a: 1 }]), db, \"t\")",
        ],
        "",
    );
    // The same for a MySQL server.
    let program = "let db = \"mysql://u:hunter2@127.0.0.1:1/db?ssl-mode=DISABLED\"\n\
                   print(read_sql<{ a: int }>(db, \"select 1 as a\"))";
    let (_, mysql, _) = biggo(&["run", "-e", program], "");
    let complaint = "error: cannot connect to mysql://u:***@127.0.0.1:1/db?ssl-mode=DISABLED: ";
    assert!(mysql.starts_with(complaint), "{mysql}");
    assert!(!stderr.contains("hunter2"), "{stderr}");
    assert!(
        stderr.starts_with("error: cannot connect to postgres://u:***@local host/db"),
        "{stderr}"
    );
}

/// Needs a MySQL or MariaDB server: set `BIGGO_TEST_MYSQL` to the address of a database
/// that can be written to, such as `mysql://app:password@127.0.0.1:3306/shop`. Without it
/// the test passes without having tried anything.
#[test]
fn a_mysql_server_is_read_and_written() {
    let Ok(address) = std::env::var("BIGGO_TEST_MYSQL") else {
        return;
    };
    let program = r#"
let db = env("BIGGO_TEST_MYSQL") ?? ""
let people = from_rows([
  { id: 1, name: "Ann, \"A\" 'q'", score: 9.5, joined: @2026-01-05, at: @2026-01-05T09:30:00, ok: true, paid: 12.50d, took: minutes(2), note: "" },
  { id: 2, name: "สมหญิง", score: -0.25, joined: @2026-02-28, at: @2026-02-28T23:59:59, ok: false, paid: 0.000001d, took: seconds(1), note: "two\nlines\\ and a backslash" },
]) |> derive(maybe = if id > 1 { id * 10 } else { null })
write_sql(people, db, "biggo_test_people")

type Person = { id: int, name: string, score: float, joined: date, at: datetime, ok: bool, paid: decimal, took: duration, note: string?, maybe: int? }
let back = read_sql<Person>(db, "select * from biggo_test_people order by id")
assert_eq(back, people)
print(back |> where(ok) |> select(id, name, paid, note, maybe))

// A query that ends in a semicolon, and the server stopping after a row.
print(read_sql<Person>(db, "select * from biggo_test_people order by id desc;") |> select(id, at) |> take(1))
type Made = { n: int, label: string, big: decimal, flag: bool? }
print(read_sql<Made>(db, "select count(*) as n, concat('x', 'y') as label, cast(1234567890123.123456 as decimal(38, 6)) as big, null as flag from biggo_test_people"))

// A table is replaced whole, and one that is read can be the one that is written.
write_sql(back |> where(id > 1), db, "biggo_test_people")
print(read_sql<{ id: int }>(db, "select id from biggo_test_people") |> count())

// Rows are added to a table that is there, whatever the order of its columns, and to one that is
// not there yet.
write_sql(back |> derive(id = id + 10) |> select(name, id, paid), db, "biggo_test_people", append = true)
write_sql(from_rows([{ a: 1 }]), db, "biggo_test_added", append = true)
type Short = { id: int, name: string, paid: decimal, ok: bool? }
print(read_sql<Short>(db, "select * from biggo_test_people order by id"))
print(read_sql<{ a: int }>(db, "select a from biggo_test_added") |> distinct(a))
print(read_sql<{ nope: int }>(db, "select id from biggo_test_people"))
"#;
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .args(["run", "-e", program])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = "\
+----+--------------+------+------+-------+
| id | name         | paid | note | maybe |
+----+--------------+------+------+-------+
|  1 | Ann, \"A\" 'q' | 12.5 |      |  null |
+----+--------------+------+------+-------+
+----+---------------------+
| id | at                  |
+----+---------------------+
|  2 | 2026-02-28T23:59:59 |
+----+---------------------+
+---+-------+----------------------+------+
| n | label |                  big | flag |
+---+-------+----------------------+------+
| 2 | xy    | 1234567890123.123456 | null |
+---+-------+----------------------+------+
1
+----+-------+----------+-------+
| id | name  |     paid | ok    |
+----+-------+----------+-------+
|  2 | สมหญิง | 0.000001 | false |
| 12 | สมหญิง | 0.000001 | null  |
+----+-------+----------+-------+
+---+
| a |
+---+
| 1 |
+---+
";
    assert_eq!(stdout, expected, "{stderr}");
    let shown = biggo_plan::source::server(&address).unwrap().unwrap().shown;
    let complaint = format!("error: {shown} has no column `nope`; its columns are id\n");
    assert!(stderr.starts_with(&complaint), "{stderr}");
}
