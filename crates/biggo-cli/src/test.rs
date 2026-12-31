//! `biggo test`: runs test files and reports which of their tests pass. A test file is one
//! whose name ends in `_test.bgo`; its tests are its top-level functions named `test_...`.

use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use biggo_eval::{Outcome, Session};
use biggo_syntax::Interner;
use biggo_syntax::ast::StmtKind;
use biggo_syntax::shown_path;

use crate::files;

const SUFFIX: &str = "_test.bgo";

/// What a test file has to say, in the order in which its tests run.
enum News {
    Passed(String),
    Failed(String),
    /// So many tests of the file are not among those that were asked for.
    LeftOut(usize),
}

/// Runs the tests under `paths`, which are test files or directories to search for them; the
/// current directory if there are none. With `filter`, only those run that have this text in
/// their name or that of their file. `jobs` files run at the same time. Returns the exit code.
pub fn test(paths: &[&str], filter: Option<&str>, jobs: usize) -> u8 {
    let began = Instant::now();
    let paths = if paths.is_empty() { &["."][..] } else { paths };
    if let Some(path) = paths.iter().find(|path| !Path::new(path).exists()) {
        eprintln!(
            "biggo test: there is no file or directory `{}`",
            shown_path(path)
        );
        return 2;
    }
    let files = files::named(paths, SUFFIX);
    if files.is_empty() {
        println!("no test files found; they are the files named `*{SUFFIX}`");
        return 0;
    }
    let (mut passed, mut failed, mut left_out) = (0, 0, 0);
    let mut tell = |news| match news {
        News::Passed(text) => {
            println!("{text}");
            passed += 1;
        }
        News::Failed(text) => {
            println!("{text}");
            failed += 1;
        }
        News::LeftOut(tests) => left_out += tests,
    };
    // Whatever runs first, the files are reported in their order: each has a channel of its own,
    // which holds what it says until it is its turn.
    let (senders, news): (Vec<_>, Vec<_>) = files.iter().map(|_| channel()).unzip();
    let waiting = Arc::new(Mutex::new(files.iter().zip(senders)));
    thread::scope(|scope| {
        for _ in 0..jobs.min(files.len()) {
            let waiting = waiting.clone();
            let work = move || {
                loop {
                    let next = waiting.lock().unwrap().next();
                    let Some((file, news)) = next else {
                        return;
                    };
                    run_file(Path::new(file), filter, &news);
                }
            };
            thread::Builder::new()
                .stack_size(crate::STACK_SIZE)
                .spawn_scoped(scope, work)
                .expect("cannot start a thread for the tests");
        }
        // Only the threads hold the files that wait, or their channels would stay open after a
        // mistake of biggo has ended the threads.
        drop(waiting);
        news.into_iter().flatten().for_each(&mut tell);
    });
    if let (Some(filter), 0) = (filter, passed + failed) {
        println!("no test has `{filter}` in its name or that of its file");
        return 1;
    }
    let left_out = match left_out {
        0 => String::new(),
        tests => format!(", {tests} left out"),
    };
    let time = time_since(began);
    println!("\n{passed} passed, {failed} failed{left_out} in {time}");
    u8::from(failed > 0)
}

fn time_since(began: Instant) -> String {
    let time = began.elapsed();
    match time.as_millis() {
        millis @ ..1000 => format!("{millis} ms"),
        _ => format!("{:.1} s", time.as_secs_f64()),
    }
}

/// The names of the test functions of a file, in the order they are declared, each with
/// whether it can be called without arguments.
fn tests_of(source: &str) -> Vec<(String, bool)> {
    let mut interner = Interner::new();
    let parsed = biggo_syntax::parse(source, &mut interner);
    let mut tests = Vec::new();
    for stmt in &parsed.ast.stmts {
        if let StmtKind::Fn { name, params, .. } = &stmt.kind {
            let name = interner.resolve(name.name);
            if name.starts_with("test_") {
                tests.push((name.to_string(), params.is_empty()));
            }
        }
    }
    tests
}

fn indented(text: &str) -> String {
    let lines = text.lines().map(|line| format!("      {line}\n"));
    lines.collect::<String>().trim_end().to_string()
}

/// A failure: what went wrong, then what the test printed before it did.
fn failure(label: &str, error: &str, output: &[u8]) -> News {
    let mut text = format!("FAIL  {label}\n{}", indented(error));
    if !output.is_empty() {
        let output = indented(&String::from_utf8_lossy(output));
        text.push_str(&format!("\n      output:\n{output}"));
    }
    News::Failed(text)
}

fn run_file(path: &Path, filter: Option<&str>, news: &Sender<News>) {
    let tell = |what| drop(news.send(what));
    let timed = |label: &str, began| format!("{label} ({})", time_since(began));
    let passed = |label: &str, began| tell(News::Passed(format!("ok    {}", timed(label, began))));
    let name = shown_path(path);
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            return tell(failure(&name, &format!("cannot read the file: {err}"), &[]));
        }
    };
    let tests = tests_of(&source);
    let labels: Vec<String> = match tests.is_empty() {
        // A file without tests is one itself.
        true => vec![name.clone()],
        false => {
            let labels = tests.iter().map(|(test, _)| format!("{name}::{test}"));
            labels.collect()
        }
    };
    let wanted = |label: &String| filter.is_none_or(|text| label.contains(text));
    let left_out = labels.iter().filter(|label| !wanted(label)).count();
    tell(News::LeftOut(left_out));
    if left_out == labels.len() {
        return;
    }
    // The output of a test is shown only if the test fails.
    let mut session = Session::new(Vec::new());
    let folder = path.parent().unwrap_or(Path::new(""));
    session.vm().set_base_dir(folder);
    // The file itself runs first: it defines the tests, and may check things on its own.
    let began = Instant::now();
    if let Err(err) = session.run(&name, &source, Outcome::Unused) {
        let output = session.vm().output();
        return tell(failure(&timed(&name, began), &err.render(), output));
    }
    if tests.is_empty() {
        passed(&name, began);
    }
    for ((test, callable), label) in tests.iter().zip(&labels) {
        if !wanted(label) {
            continue;
        }
        if !callable {
            tell(failure(label, "a test function takes no parameters", &[]));
            continue;
        }
        session.vm().output().clear();
        let began = Instant::now();
        match session.run("<test>", &format!("{test}()"), Outcome::Unused) {
            Ok(_) => passed(label, began),
            Err(err) => {
                let output = session.vm().output();
                tell(failure(&timed(label, began), &err.render(), output));
            }
        }
    }
}
