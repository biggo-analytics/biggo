//! A text, or a number, is the same value whichever file it stands in. Tables of them are
//! written in every format, and each column is then read as each type.

use std::path::Path;

use biggo_eval::{Failure, Outcome, Session};

/// Texts as files hold them. None is empty: that is a missing value in a CSV file, and an
/// empty text elsewhere.
const TEXTS: &[&str] = &[
    "5",
    "-7",
    "+5",
    "007",
    " 17 ",
    "9223372036854775807",
    "9223372036854775808",
    "2.5",
    "5.0",
    ".5",
    "5.",
    "1e3",
    "1e999",
    "1,200",
    "12 kg",
    "0.1234567",
    "0.1230000",
    "123456789012.345678",
    "inf",
    "NaN",
    "true",
    "T",
    "YES",
    "off",
    "1",
    "2",
    "maybe",
    "2026-01-05",
    "2026-1-5",
    "20260105",
    "2026-02-30",
    "05/01/2026",
    "9999-12-31",
    "2026-01-05T09:30",
    "2026-01-05 09:30:15",
    "2026-01-05T09:30:15.1234567",
    "2026-01-05T24:00",
    "2026-01-05T23:59:60",
    "2026-01-05T20:30:00Z",
    "2026-01-05T09:30:00+07:00",
    "01:30:00",
    " ",
    "ก \"x\", y",
];

/// Numbers, all of which a float holds: in a sheet there are no others.
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "1.0",
    "2",
    "-3",
    "2.5",
    "-0.25",
    "0.1",
    "0.30000000000000004",
    "123456.789",
    "1000000.0",
    "0.0000001",
    "123456789.1234567",
    "1e15",
    "2e20",
];

const FILES: [(&str, &str, &str); 7] = [
    ("write_csv(t, \"t.csv\")", "read_csv", "\"t.csv\""),
    ("write_csv(t, \"t.csv.gz\")", "read_csv", "\"t.csv.gz\""),
    ("write_json(t, \"t.json\")", "read_json", "\"t.json\""),
    (
        "write_json(t, \"t.json.zst\")",
        "read_json",
        "\"t.json.zst\"",
    ),
    ("write_excel(t, \"t.xlsx\")", "read_excel", "\"t.xlsx\""),
    (
        "write_parquet(t, \"t.parquet\")",
        "read_parquet",
        "\"t.parquet\"",
    ),
    (
        "write_sql(t, \"t.db\", \"t\")",
        "read_sql",
        "\"t.db\", \"select * from t\"",
    ),
];

fn run(session: &mut Session<Vec<u8>>, program: &str) -> Result<String, String> {
    match session.run("sources.bgo", program, Outcome::Returned) {
        Ok(value) => Ok(value.repr().to_string()),
        Err(Failure::Runtime(error)) => Err(error.message.clone()),
        Err(failure) => panic!("{program}\n{}", failure.render()),
    }
}

/// Writes a table with a column `c0`, `c1`, ... for each of `values`, written as they are in
/// a program, in every format, and returns what reading column `c{index}` as `ty` gives. Of
/// an error only the reason is kept: each format says in its own way where the value stands.
fn written(folder: &Path, values: &[String]) -> impl Fn(usize, &str, &str) -> Vec<String> {
    std::fs::create_dir_all(folder).unwrap();
    let columns = values.iter().enumerate();
    let columns: Vec<String> = columns.map(|(i, value)| format!("c{i}: {value}")).collect();
    let writes: Vec<&str> = FILES.iter().map(|(write, _, _)| *write).collect();
    let mut session = Session::new(Vec::new());
    session.vm().set_base_dir(folder);
    let table = format!("let t = from_rows([{{ {} }}])\n", columns.join(", "));
    run(&mut session, &(table + &writes.join("\n"))).unwrap();
    let folder = folder.to_path_buf();
    move |index, ty, options| {
        let mut session = Session::new(Vec::new());
        session.vm().set_base_dir(&folder);
        let read = |(_, read, file): &(&str, &str, &str)| {
            let program = format!("to_rows({read}<{{ c{index}: {ty}? }}>({file}{options}))");
            run(&mut session, &program).unwrap_or_else(|message| {
                let name = format!("`c{index}`");
                let (_, why) = message.split_once(&name).unwrap_or(("", &message));
                // A file of texts may write them in another way, which an option can say.
                let why = why.split("; if the file writes them like this").next();
                let why = why.unwrap_or_default();
                // A typed file says it of the whole column.
                match why.contains("which cannot be read as") {
                    true => "error".into(),
                    false => format!("error{why}"),
                }
            })
        };
        FILES.iter().map(read).collect()
    }
}

fn check(compared: Vec<(String, Vec<String>)>) {
    let mut wrong = String::new();
    for (what, found) in compared {
        if found.iter().any(|value| *value != found[0]) {
            wrong += &format!("{what}: {found:#?}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_text_is_the_same_value_in_every_file() {
    let folder = std::env::temp_dir().join(format!("biggo-texts-{}", std::process::id()));
    let texts: Vec<String> = TEXTS.iter().map(|text| format!("{text:?}")).collect();
    let read = written(&folder, &texts);
    let mut compared = Vec::new();
    for (index, text) in texts.iter().enumerate() {
        for ty in [
            "string", "int", "float", "decimal", "bool", "date", "datetime", "duration",
        ] {
            compared.push((format!("{text} as {ty}"), read(index, ty, "")));
        }
        for ty in ["date", "datetime"] {
            let zone = ", zone = \"Asia/Bangkok\"";
            compared.push((format!("{text} as {ty} in Bangkok"), read(index, ty, zone)));
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    // The comparison compares something: texts of both kinds, and errors.
    let all: Vec<&String> = compared.iter().map(|(_, found)| &found[0]).collect();
    assert!(
        all.iter()
            .filter(|found| found.starts_with("error"))
            .count()
            > 100
    );
    assert!(
        all.iter()
            .filter(|found| !found.starts_with("error"))
            .count()
            > 100
    );
    check(compared);
}

#[test]
fn a_number_is_the_same_value_in_every_file() {
    let folder = std::env::temp_dir().join(format!("biggo-numbers-{}", std::process::id()));
    let numbers: Vec<String> = NUMBERS.iter().map(|number| number.to_string()).collect();
    let read = written(&folder, &numbers);
    let mut compared = Vec::new();
    for (index, number) in numbers.iter().enumerate() {
        for ty in ["int", "float", "decimal", "bool", "duration"] {
            let mut found = read(index, ty, "");
            let digits = number.trim_start_matches(['-', '0', '.']).len();
            match ty {
                // `2.0` in a CSV file is a text with a point in it, which no int has.
                "int" if number.contains(['.', 'e']) => drop(found.drain(..2)),
                // A text says all of its digits. A float is sure of 15, which are those of
                // the decimal.
                "decimal" if digits > 16 => {
                    let mut texts = found.drain(..4);
                    assert!(texts.all(|text| text.contains("6 digits after the point")));
                }
                // Neither is it a truth value there, or in JSON, as the text `1` is.
                "bool" if number.contains('.') => drop(found.drain(..4)),
                _ => {}
            }
            compared.push((format!("{number} as {ty}"), found));
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    check(compared);
}
