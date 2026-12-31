//! Files of every format with a part of them changed, cut out or doubled. A program that reads
//! one gets rows or an error, and goes on either way: none of them ends the process.

use std::path::{Path, PathBuf};

use biggo_eval::{Outcome, Session};

const ROW: &str =
    "{ id: int?, name: string?, price: decimal?, share: float?, day: date?, ok: bool? }";

const FILES: [(&str, &str, &str); 7] = [
    ("t.csv", "write_csv(t, \"t.csv\")", "read_csv"),
    ("t.csv.gz", "write_csv(t, \"t.csv.gz\")", "read_csv"),
    ("t.json", "write_json(t, \"t.json\")", "read_json"),
    ("t.json.zst", "write_json(t, \"t.json.zst\")", "read_json"),
    ("t.xlsx", "write_excel(t, \"t.xlsx\")", "read_excel"),
    (
        "t.parquet",
        "write_parquet(t, \"t.parquet\")",
        "read_parquet",
    ),
    ("t.db", "write_sql(t, \"t.db\", \"t\")", "read_sql"),
];

/// JSON files whose rows are in lists inside objects: the name of each, its text, and the call
/// that reads it.
fn nested() -> [(&'static str, String, String); 2] {
    let item = |i: usize| {
        let day = i % 28 + 1;
        format!("{{\"n\": {i}, \"at\": {{\"day\": \"2026-01-{day:02}\", \"of\": [\"x\", {i}]}}}}")
    };
    let items = |range: std::ops::Range<usize>| range.map(item).collect::<Vec<_>>().join(", ");
    let line = |i: usize| {
        let items = items(i..i + i % 4);
        format!("{{\"id\": {i}, \"by\": {{\"name\": \"{i}\"}}, \"items\": [{items}]}}\n")
    };
    let row = "{ n: int?, `at.day`: date?, `at.of[1]`: string?, `$.by.name`: string? }";
    let read = |call: &str| format!("read_json<{row}>({call})");
    [
        (
            "nested.jsonl",
            (0..100).map(line).collect(),
            read("\"nested.jsonl\", rows = \"items\""),
        ),
        (
            "one.json",
            format!(
                "{{\"page\": 1, \"data\": {{\"rows\": [{}]}}, \"by\": {{\"name\": null}}}}",
                items(0..100)
            ),
            read("\"one.json\", rows = \"data.rows\""),
        ),
    ]
}

/// Numbers that look like chance, the same in every run.
fn chance(mut seed: u64) -> impl FnMut(usize) -> usize {
    move |limit| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % limit
    }
}

fn damaged(whole: &[u8], below: &mut impl FnMut(usize) -> usize) -> Vec<u8> {
    let mut data = whole.to_vec();
    for _ in 0..=below(3) {
        let at = below(data.len());
        let length = below(24.min(data.len() - at)) + 1;
        match below(6) {
            0 => data[at] ^= 1 << below(8),
            1 => data[at] = [0, 0x7f, 0x80, 0xff][below(4)],
            2 => data[at..at + length].fill([0, 0xff][below(2)]),
            3 => drop(data.drain(at..at + length)),
            4 => {
                let part = data[at..at + length].to_vec();
                let to = below(data.len());
                data.splice(to..to, part);
            }
            // The end of a file says where its parts are, so it is worth another try.
            _ => {
                let last = data.len() - 1 - below(data.len().min(64));
                data[last] = below(256) as u8;
            }
        }
        if data.is_empty() {
            break;
        }
    }
    data
}

/// How many of `rounds` damaged files of each format were read, and how many refused.
fn read_damaged(folder: &Path, rounds: usize) -> Vec<(usize, usize)> {
    let mut session = Session::new(Vec::new());
    session.vm().set_base_dir(folder);
    let rows = "let t = from_rows(map(range(0, 300), fn(i) { {
      id: i, name: \"name \" + to_string(i % 40), price: to_decimal(i) / 8d, share: i / 7,
      day: add_days(@2026-01-05, i), ok: i % 3 == 0
    } }))";
    session.run("t", rows, Outcome::Unused).unwrap();
    let mut files = Vec::new();
    for (name, write, read) in FILES {
        session.run("t", write, Outcome::Unused).unwrap();
        let query = if read == "read_sql" {
            ", \"select * from t\""
        } else {
            ""
        };
        files.push((name, format!("{read}<{ROW}>(\"{name}\"{query})")));
    }
    for (name, text, read) in nested() {
        std::fs::write(folder.join(name), text).unwrap();
        files.push((name, read));
    }
    let mut counts = Vec::new();
    for (name, read) in files {
        let path = folder.join(name);
        let whole = std::fs::read(&path).unwrap();
        let program = format!("len(to_rows({read}))");
        let mut below = chance(name.len() as u64);
        let mut count = (0, 0);
        for round in 0..rounds {
            let data = match round {
                0 => whole.clone(),
                _ => damaged(&whole, &mut below),
            };
            std::fs::write(&path, &data).unwrap();
            match session.run("t", &program, Outcome::Returned) {
                Ok(_) => count.0 += 1,
                Err(failure) => {
                    let message = failure.render();
                    assert!(round > 0, "{message}");
                    assert!(message.contains(name), "{message}");
                    count.1 += 1;
                }
            }
        }
        counts.push(count);
    }
    counts
}

/// How many files are tried of each kind. `BIGGO_DAMAGED=20000` tries more of them than there
/// is time for every day.
fn rounds() -> usize {
    let rounds = std::env::var("BIGGO_DAMAGED").ok();
    rounds.map_or(300, |rounds| rounds.parse().expect("a number of files"))
}

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("biggo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// A sheet is written into a workbook that is damaged, or the file stays as it was.
#[test]
fn a_damaged_workbook_is_written_into_or_left_alone() {
    let folder = folder("damaged-book");
    let mut session = Session::new(Vec::new());
    session.vm().set_base_dir(&folder);
    let mut run = |program: &str| session.run("t", program, Outcome::Returned);
    let of = |sheet: &str| format!("write_excel(t, \"b.xlsx\", sheet = \"{sheet}\")");
    run("let t = from_rows(map(range(0, 20), fn(i) { { id: i, name: \"n\" + to_string(i) } }))")
        .unwrap();
    for sheet in ["A", "B", "C"] {
        run(&of(sheet)).unwrap();
    }
    let path = folder.join("b.xlsx");
    let whole = std::fs::read(&path).unwrap();
    let mut below = chance(5);
    let mut count = (0, 0);
    for round in 0..rounds() {
        let data = match round {
            0 => whole.clone(),
            _ => damaged(&whole, &mut below),
        };
        std::fs::write(&path, &data).unwrap();
        let sheet = ["B", "D"][round % 2];
        match run(&of(sheet)) {
            Ok(_) => {
                let read = format!(
                    "len(to_rows(read_excel<{{ id: int, name: string }}>(\"b.xlsx\", sheet = \
                     \"{sheet}\")))"
                );
                let rows = run(&read).map_err(|failure| failure.render());
                assert_eq!(
                    rows.map(|rows| rows.to_string()),
                    Ok("20".into()),
                    "{round}"
                );
                count.0 += 1;
            }
            Err(failure) => {
                let message = failure.render();
                assert!(round > 0, "{message}");
                assert!(message.contains("cannot write b.xlsx"), "{message}");
                assert_eq!(std::fs::read(&path).unwrap(), data);
                count.1 += 1;
            }
        }
    }
    assert!(count.0 > 0 && count.1 > 0, "{count:?}");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_damaged_file_does_not_end_the_program() {
    let folder = folder("damaged");
    for (read, refused) in read_damaged(&folder, rounds()) {
        // Both happen, or the damage is none, or is all there is.
        assert!(read > 0 && refused > 0, "{read} read, {refused} refused");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}
