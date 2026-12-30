//! Makes the small tables of `bench/tpch` and answers its 22 queries, joins of up to eight tables.
//! The recorded answers are those of DuckDB as well: `bench/tpch/check.py` compares the two.
//! After reading `git diff`, accept new ones with `BIGGO_BLESS=1`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

/// Runs a program of `folder` on a number of threads, and returns what it prints.
fn run(folder: &Path, args: &[&str], threads: &str) -> Result<String, String> {
    let output = Command::new(env!("CARGO_BIN_EXE_biggo"))
        .arg("run")
        .args(args)
        .current_dir(folder)
        .env("RAYON_NUM_THREADS", threads)
        .output()
        .unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

#[test]
fn queries_over_many_tables_give_the_recorded_answers() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/tpch");
    let folder = env::temp_dir().join(format!("biggo-test-{}-tpch", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let mut queries: Vec<String> = Vec::new();
    for entry in fs::read_dir(&source).unwrap() {
        let path: PathBuf = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "bgo") {
            let name = path.file_name().unwrap().to_str().unwrap();
            fs::copy(&path, folder.join(name)).unwrap();
            if name.starts_with('q') {
                queries.push(name.to_string());
            }
        }
    }
    queries.sort();
    assert_eq!(queries.len(), 22);
    run(&folder, &["gen.bgo", "0.01"], "4").unwrap();

    let mut failures = Vec::new();
    for query in &queries {
        let answer = run(&folder, &[query], "1");
        if answer != run(&folder, &[query], "7") {
            failures.push(format!("{query} depends on the number of threads"));
        }
        let recorded = source.join("answers").join(query.replace(".bgo", ".out"));
        match answer {
            Err(error) => failures.push(format!("{query} failed:\n{error}")),
            Ok(answer) if env::var_os("BIGGO_BLESS").is_some() => {
                fs::write(recorded, answer).unwrap();
            }
            Ok(answer) => {
                if fs::read_to_string(recorded).ok().as_deref() != Some(&answer) {
                    failures.push(format!("{query} has another answer:\n{answer}"));
                }
            }
        }
    }
    fs::remove_dir_all(&folder).unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
