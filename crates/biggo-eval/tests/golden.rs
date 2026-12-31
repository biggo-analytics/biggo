use std::fs;
use std::path::{Path, PathBuf};

use biggo_eval::{Outcome, Queries, Session};
use biggo_syntax::ast::{StmtKind, TypeExpr, TypeKind};
use biggo_syntax::{Interner, shown_path};

fn testdata() -> PathBuf {
    // Without a `..`, as the names of imported files have none either: see `run`.
    let mut above = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
    above.nth(2).unwrap().join("testdata")
}

/// The programs in a directory of `testdata/`, in a stable order.
fn programs(dir: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(testdata().join(dir))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "bgo"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no .bgo files under testdata/{dir}");
    paths
}

/// Checks and runs `source` as if it were the file at `path`. Returns everything it printed,
/// followed by its errors if it has any. In explain mode queries print their plans instead of
/// running.
fn run(path: &Path, source: &str, explain: bool) -> String {
    let root = testdata();
    let name = shown_path(path.strip_prefix(&root).unwrap());
    let mut session = Session::new(Vec::new());
    // Paths in a program are relative to the program's own directory.
    let folder = path.parent().unwrap();
    session.vm().set_base_dir(folder);
    session.vm().set_queries(match explain {
        true => Queries::Explain,
        false => Queries::Run,
    });
    let result = session.run(&name, source, Outcome::Unused);
    let mut output = String::from_utf8(std::mem::take(session.vm().output())).unwrap();
    if let Err(failure) = result {
        output.push_str(&failure.render());
    }
    // What is said of a file that is not there names this directory, which is elsewhere on
    // every machine.
    let shown = shown_path(folder.strip_prefix(&root).unwrap());
    output.replace(&shown_path(folder), &shown)
}

/// Compares `actual` with the snapshot file, or rewrites the file when `BIGGO_BLESS` is set.
fn snapshot(path: &Path, actual: &str, failures: &mut Vec<String>) {
    let root = testdata();
    let name = shown_path(path.strip_prefix(&root).unwrap());
    let machine = shown_path(root.parent().unwrap());
    if actual.contains(&machine) {
        failures.push(format!("{name} has a path of this machine:\n{actual}"));
    } else if std::env::var_os("BIGGO_BLESS").is_some() {
        fs::write(path, actual).unwrap();
    } else if fs::read_to_string(path).ok().as_deref() != Some(actual) {
        failures.push(format!("{name} does not match; got:\n{actual}"));
    }
}

fn report(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{}\nrerun with BIGGO_BLESS=1 to accept the new output",
        failures.join("\n")
    );
}

/// The output of each program in `testdata/run/`, and of the sample `testdata/sales.bgo`.
#[test]
fn run_snapshots() {
    let mut failures = Vec::new();
    let mut paths = programs("run");
    paths.push(testdata().join("sales.bgo"));
    for path in paths {
        let source = fs::read_to_string(&path).unwrap();
        let actual = run(&path, &source, false);
        snapshot(&path.with_extension("out"), &actual, &mut failures);
    }
    report(failures);
}

/// The program with functions for any type in place of those for certain types: a parameter
/// that is an `int` becomes a `T1`, and so on. Those whose type says more than what a call
/// gives them stay as they are: that a value can be null, which columns of a table are used,
/// what a function is called with.
fn for_any_type(source: &str) -> String {
    fn says_it_all(ty: &TypeExpr) -> bool {
        match &ty.kind {
            TypeKind::Named { args, .. } => args.iter().all(says_it_all),
            TypeKind::Record(fields) => fields.iter().all(|field| says_it_all(&field.ty)),
            TypeKind::Nullable(_) | TypeKind::Fn { .. } => false,
        }
    }
    let parsed = biggo_syntax::parse(source, &mut Interner::new());
    let mut changes = Vec::new();
    for stmt in &parsed.ast.stmts {
        let StmtKind::Fn {
            name,
            type_params,
            params,
            ..
        } = &stmt.kind
        else {
            continue;
        };
        if !type_params.is_empty() {
            continue;
        }
        let mut names = Vec::new();
        let mut changed = Vec::new();
        for param in params {
            let span = param.ty.span;
            let text = &source[span.start as usize..span.end as usize];
            if param.default.is_none() && says_it_all(&param.ty) && !text.starts_with("table") {
                names.push(format!("T{}", names.len() + 1));
                changed.push((span.start, span.end, names[names.len() - 1].clone()));
            }
        }
        if !names.is_empty() {
            let at = name.span.end;
            changes.push((at, at, format!("<{}>", names.join(", "))));
            changes.append(&mut changed);
        }
    }
    let mut text = String::new();
    let mut done = 0;
    for (start, end, new) in changes {
        text.push_str(&source[done..start as usize]);
        text.push_str(&new);
        done = end as usize;
    }
    text + &source[done..]
}

/// What a function does with values of the types that it declares, it does if it is one for any
/// type.
#[test]
fn functions_for_any_type_do_the_same() {
    // Where an error ends the program, its place in the text is another one.
    let printed = |output: String| output.split("error: ").next().unwrap().to_string();
    let mut failures = Vec::new();
    let mut compared = 0;
    for path in programs("run") {
        let source = fs::read_to_string(&path).unwrap();
        let generic = for_any_type(&source);
        if generic != source {
            compared += 1;
            let expected = printed(run(&path, &source, false));
            let actual = run(&path, &generic, false);
            if printed(actual.clone()) != expected {
                failures.push(format!("{}:\n{actual}", shown_path(&path)));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        compared > 10,
        "only {compared} programs have such functions"
    );
}

/// The type errors of each program in `testdata/check/`.
#[test]
fn check_snapshots() {
    let mut failures = Vec::new();
    for path in programs("check") {
        let source = fs::read_to_string(&path).unwrap();
        let actual = run(&path, &source, false);
        snapshot(&path.with_extension("out"), &actual, &mut failures);
    }
    report(failures);
}

/// The plans of the sample program.
#[test]
fn explain_snapshot() {
    let mut failures = Vec::new();
    let path = testdata().join("sales.bgo");
    let source = fs::read_to_string(&path).unwrap();
    snapshot(
        &path.with_extension("plan"),
        &run(&path, &source, true),
        &mut failures,
    );
    report(failures);
}

/// Runs every prefix of each program, and each program with one character removed. Such a
/// program may well fail, but nothing may panic. Programs that touch files are only planned,
/// so that a mangled path cannot write anywhere.
#[test]
fn survives_mangled_programs() {
    for path in programs("run").into_iter().chain(programs("check")) {
        let source = fs::read_to_string(&path).unwrap();
        let plan_only = source.contains("read_") || source.contains("write_");
        for (at, c) in source.char_indices() {
            let rest = &source[at + c.len_utf8()..];
            run(&path, &source[..at], plan_only);
            run(&path, &format!("{}{rest}", &source[..at]), plan_only);
        }
    }
}
