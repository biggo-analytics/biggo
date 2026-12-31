use std::process::Command;

#[test]
fn spilling_preserves_order_values_and_nulls() {
    for name in [
        "joins",
        "windows",
        "windows_more",
        "aggregates",
        "aggregates_more",
    ] {
        let run = |limit: Option<&str>| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_biggo"));
            cmd.current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
            cmd.env_remove("BIGGO_MEMORY_LIMIT");
            if let Some(value) = limit {
                cmd.env("BIGGO_MEMORY_LIMIT", value);
            }
            let out = cmd
                .args([
                    "run",
                    "--threads",
                    if limit.is_some() { "4" } else { "1" },
                    &format!("testdata/run/{name}.bgo"),
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success() == (name != "windows_more"),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!out.stdout.is_empty());
            (out.stdout, out.stderr)
        };
        let expected = run(None);
        assert_eq!(run(Some("1")), expected, "{name}");
    }
}

fn run_csv(dir: &std::path::Path, source: &str, limit: Option<&str>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_biggo"));
    command.current_dir(dir).env_remove("BIGGO_MEMORY_LIMIT");
    if let Some(limit) = limit {
        command.env("BIGGO_MEMORY_LIMIT", limit);
    }
    command
        .args([
            "run",
            "--threads",
            if limit.is_some() { "4" } else { "1" },
            "-e",
            source,
        ])
        .output()
        .unwrap()
}

#[test]
fn spill_keeps_float_sum_boundaries_and_nullable_groups() {
    use std::fmt::Write;
    let dir = tempfile::tempdir().unwrap();
    let mut data = String::from("k,n,v\n");
    // Odd keys have two partners. Four output batches from a join end
    // after 65,536 inputs, rather than after 131,072 consecutive matches.
    // Moving that boundary over -1e17 would change the sum by one.
    for n in 0..140_000 {
        let value = match n {
            0 => "1e17",
            80_000 => "-1e17",
            90_000 => "1",
            _ if n % 17 == 1 => "",
            _ => "0",
        };
        let key = if n > 100_000 && n % 37 == 0 {
            ""
        } else if n % 2 == 0 {
            "0"
        } else {
            "1"
        };
        writeln!(data, "{key},{n},{value}").unwrap();
    }
    std::fs::write(dir.path().join("a.csv"), data).unwrap();
    std::fs::write(dir.path().join("b.csv"), "k,tag\n0,x\n1,y\n1,z\n").unwrap();
    let source = r#"
let a = read_csv<{ k: int?, n: int, v: float? }>("a.csv")
let b = read_csv<{ k: int, tag: string }>("b.csv")
a |> join(b, on=k) |> agg(t=sum(v)) |> print()
a |> group(k) |> agg(first_n=first(n), last_n=last(n), total=sum(v), present=count(v)) |> print()
a |> window(by=k, order=desc(n), place=row_number(), total=cumsum(v))
  |> where(n % 13001 == 0) |> print()
"#;
    let run = |budget| {
        let result = run_csv(dir.path(), source, budget);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let expected = run(None);
    assert!(expected.contains("139999") && expected.contains("130010"));
    assert_eq!(run(Some("1")), expected);
}

#[test]
fn unused_join_input_is_not_read_to_check_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("bad.csv"), "k,n\n1,invalid\n").unwrap();
    let source = r#"
let a = from_rows([{k: 1}]) |> where(k < 0)
let b = read_csv<{ k: int, n: int }>("bad.csv")
a |> join(b, on = k) |> print()
"#;
    for limit in [None, Some("1"), Some("1000000")] {
        assert!(run_csv(dir.path(), source, limit).status.success());
        let failed = run_csv(dir.path(), &source.replace("k < 0", "k > 0"), limit);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("invalid"));
    }
}
