use serde_json::Value;
use std::process::Command;

fn biggo() -> Command {
    Command::new(env!("CARGO_BIN_EXE_biggo"))
}

#[test]
fn lineage_tracks_branches_without_writing_or_echoing_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let program = r#"
print("hidden")
let a = read_csv<{ id: int }>("a.csv")
let b = read_csv<{ id: int }>("b.csv")
write_csv(a |> join(b, on = id), "report.csv")
write_text("hidden", "notes.txt")
"#;
    let out = biggo()
        .current_dir(dir.path())
        .args(["lineage", "-e", program])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let flow: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(flow["sink"], "write_csv");
    assert_eq!(flow["path"], "report.csv");
    assert_eq!(flow["nodes"][0]["path"], "a.csv");
    assert_eq!(flow["nodes"][1]["path"], "b.csv");
    assert_eq!(flow["nodes"][2]["operation"], "join");
    assert_eq!(flow["nodes"][2]["inputs"], serde_json::json!([0, 1]));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn doctor_rejects_bad_limits_without_echoing_them() {
    let out = biggo()
        .env("BIGGO_MEMORY_LIMIT", "bad-input")
        .arg("doctor")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("BG1001") && !err.contains("bad-input"));
}

#[test]
fn profile_reports_each_step() {
    let out = biggo()
        .args([
            "profile",
            "-e",
            "from_rows([{n:2},{n:1}]) |> sort(n) |> print()",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("Sort: n") && text.contains("CPU") && text.contains("RSS"),
        "{text}"
    );
}

#[test]
fn diagnostic_codes_extend_the_original_json_without_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bad.bgo");
    std::fs::write(&file, "print(missing_name)").unwrap();
    let run = |args: &[&str]| {
        let output = biggo().args(args).arg(&file).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let mut coded = run(&["diagnose"]);
    let old = run(&["check", "--format", "json"]);
    let fields = coded.as_object_mut().unwrap();
    assert_eq!(fields.remove("code").unwrap(), "BG0201");
    let help = biggo().args(["help", "BG0201"]).output().unwrap();
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains(fields.remove("hint").unwrap().as_str().unwrap())
    );
    assert_eq!(coded, old);
}

#[cfg(unix)]
#[test]
fn invalid_os_arguments_are_usage_errors() {
    use std::os::unix::ffi::OsStrExt;
    let out = biggo()
        .arg(std::ffi::OsStr::from_bytes(b"bad\xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unicode"));
}

#[test]
fn a_delivery_can_be_validated_partitioned_and_analyzed() {
    use std::fs::{read_to_string, write};
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let run = |args: &[&str]| {
        let out = biggo().current_dir(dir.path()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    write(file("a.csv"), "region,time,qty\nไทย,0,2\nwest,70,4\n").unwrap();
    write(file("b.csv"), "time,qty,region,tag\n30,6,ไทย,online\n").unwrap();
    write(
        file("rules.json"),
        r#"{"region":{"required":true},"qty":{"min":1}}"#,
    )
    .unwrap();
    run(&["evolve", "a.csv", "b.csv", "all.csv"]);
    run(&["validate", "rules.json", "all.csv"]);
    run(&["partition", "all.csv", "region", "dataset"]);
    run(&["combine", "dataset", "report.csv"]);
    let summary: Value = serde_json::from_str(&run(&["stats", "report.csv", "qty"])).unwrap();
    assert_eq!(summary["count"], 3);
    assert_eq!(summary["mean"], 4.0);
    let samples = run(&["resample", "report.csv", "time", "qty", "60"]);
    let records = csv::Reader::from_reader(samples.as_bytes())
        .records()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(&records[0][1], "2");
    assert_eq!(&records[1][0], "60");
    run(&["dashboard", "report.csv", "report.html"]);
    let html = read_to_string(file("report.html")).unwrap();
    assert!(html.contains("ไทย") && !html.contains("%%DATA%%"));
}

#[test]
fn version_matches_the_release_notes_and_getting_started_guide() {
    let version = env!("CARGO_PKG_VERSION");
    for flag in ["version", "--version", "-V"] {
        let out = biggo().arg(flag).output().unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            format!("biggo {version}")
        );
    }
    let changes = include_str!("../../../CHANGELOG.md");
    assert_eq!(
        changes.lines().find_map(|line| line.strip_prefix("## ")),
        Some(version)
    );
    let guide = include_str!("../../../docs/01-getting-started.md");
    assert!(guide.contains(&format!("BIGGO_VERSION=v{version} ")));
}

#[test]
fn shipped_reports_resolve_their_inputs_and_agree_across_thread_counts() {
    let elsewhere = tempfile::tempdir().unwrap();
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/workflows");
    for (name, expected) in [
        ("sales.bgo", vec!["north 21 4", "south 17 2", "east 7 3"]),
        (
            "sales-th.bgo",
            vec![
                "กรุงเทพฯ 16 3 มีนาคม 2567",
                "東京 13 4 มีนาคม 2567",
                "القاهرة 11 7 มีนาคม 2567",
                "मुंबई 10 8 มีนาคม 2567",
                "เชียงใหม่ 9 1 มีนาคม 2567",
                "上海 8 6 มีนาคม 2567",
                "서울 6 5 มีนาคม 2567",
                "São Paulo 5 9 มีนาคม 2567",
            ],
        ),
    ] {
        let run = |threads: &str| {
            let out = biggo()
                .current_dir(elsewhere.path())
                .args(["run", "--threads", threads])
                .arg(examples.join(name))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap()
        };
        let single = run("1");
        assert_eq!(single, run("4"));
        let rows: Vec<_> = single
            .lines()
            .filter(|line| line.starts_with('|'))
            .skip(1)
            .map(|line| {
                line.trim_matches('|')
                    .split('|')
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(rows, expected, "{name}");
    }
}
