//! Streaming checks for a CSV delivery and additive changes to its schema.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use biggo_plan::{DataType, read};
use csv::{Reader, StringRecord};
use rayon::prelude::*;
use regex::Regex;
use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::{Value, json};
use tempfile::NamedTempFile;

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

pub fn command(args: &[&str]) -> Result<(), String> {
    let result = match args {
        ["evolve", old, new, output] => evolve(old, new, output),
        ["validate", rules, file] => validate(rules, file, io::stdout().lock()),
        ["evolve", ..] => return Err("usage: biggo evolve <old.csv> <new.csv> <output.csv>".into()),
        _ => return Err("usage: biggo validate <rules.json> <data.csv>".into()),
    };
    result.map_err(|err| err.to_string())
}

/// The CSV reader alone finds record boundaries (including quoted newlines).
/// Parallel chunks never commit output themselves. The caller consumes them in
/// order, including all complete rows preceding a CSV or conversion error.
pub(super) fn batches<T: Send>(
    input: &mut Reader<impl Read>,
    extra_bytes_per_row: usize,
    map: impl Fn(usize, &[StringRecord]) -> T + Sync,
    mut consume: impl FnMut(usize, &[StringRecord], T) -> Result<()>,
) -> Result<()> {
    const CHUNK: usize = 512;
    const MAX_ROWS: usize = 65_536;
    const MAX_BYTES: usize = 8 << 20;
    let mut buffer = Vec::new();
    let mut first = 1;
    loop {
        let mut bytes = 0;
        let mut len = 0;
        let end = loop {
            if len == MAX_ROWS || bytes >= MAX_BYTES {
                break None;
            }
            if len == buffer.len() {
                buffer.push(StringRecord::new());
            }
            let row = &mut buffer[len];
            match input.read_record(row) {
                Ok(true) => {
                    bytes +=
                        row.as_slice().len() + row.len() * size_of::<usize>() + extra_bytes_per_row;
                    len += 1;
                }
                other => break Some(other),
            }
        };
        let rows = &buffer[..len];
        if biggo_exec::stopped() {
            return Err("stopped".into());
        }
        if rows.len() > CHUNK && rayon::current_num_threads() > 1 {
            let results = rows
                .par_chunks(CHUNK)
                .enumerate()
                .map(|(i, chunk)| map(first + i * CHUNK, chunk))
                .collect::<Vec<_>>();
            for (chunk, value) in rows.chunks(CHUNK).zip(results) {
                consume(first, chunk, value)?;
                first += chunk.len();
            }
        } else {
            for chunk in rows.chunks(CHUNK) {
                consume(first, chunk, map(first, chunk))?;
                first += chunk.len();
            }
        }
        if let Some(end) = end {
            end?;
            return Ok(());
        }
        if biggo_exec::stopped() {
            return Err("stopped".into());
        }
        // Reuse storage for ordinary records without retaining wide outliers.
        if bytes >= MAX_BYTES {
            buffer.clear();
        }
    }
}

pub(super) fn open(path: &str) -> Result<(Reader<File>, StringRecord)> {
    let mut input = Reader::from_path(path).map_err(|err| format!("{path}: {err}"))?;
    let header = input.headers()?.clone();
    if header.is_empty() {
        return Err(format!("{path} has no header").into());
    }
    let mut seen = HashSet::new();
    for name in &header {
        if name.trim().is_empty() || !seen.insert(name) {
            return Err(format!("{path} has an empty or repeated column name {name:?}").into());
        }
    }
    Ok((input, header))
}

/// Keep the possible types over the entire baseline, in order of preference.
/// No nonblank evidence means the column is unconstrained.
#[derive(Default)]
struct Column {
    types: Vec<DataType>,
    nullable: bool,
    seen: bool,
}

impl Column {
    fn observe(&mut self, text: &str) {
        if text.trim().is_empty() {
            self.nullable = true;
            return;
        }
        if !self.seen {
            use DataType::*;
            self.types = vec![Int, Float, Bool, Date, DateTime];
            self.seen = true;
        }
        self.types.retain(|&ty| read::value(text, ty, None).is_ok());
    }

    fn merge(&mut self, other: Self) {
        self.nullable |= other.nullable;
        if other.seen {
            if self.seen {
                self.types.retain(|ty| other.types.contains(ty));
            } else {
                self.types = other.types;
                self.seen = true;
            }
        }
    }

    fn check(&self, text: &str) -> Option<&'static str> {
        if text.trim().is_empty() {
            return (self.seen && !self.nullable).then_some("a nonblank value");
        }
        let ty = self.types.first()?;
        read::value(text, *ty, None).is_err().then_some(ty.name())
    }
}

fn evolve(old: &str, new: &str, output: &str) -> Result<()> {
    let (mut before, original) = open(old)?;
    let (mut after, incoming) = open(new)?;
    let mut order = Vec::new();
    for name in &original {
        let index = incoming
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| format!("{new} is missing column {name:?}"))?;
        order.push(index);
    }
    let mut names = original.clone();
    for (index, name) in incoming.iter().enumerate() {
        if !original.iter().any(|n| n == name) {
            names.push_field(name);
            order.push(index);
        }
    }
    let path = Path::new(output);
    let mut temp = NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    let mut file = temp.as_file_mut();
    {
        let mut writer = csv::Writer::from_writer(&mut file);
        writer.write_record(&names)?;
        writer.flush()?;
    }
    let empty_columns = || {
        original
            .iter()
            .map(|_| Column::default())
            .collect::<Vec<_>>()
    };
    let mut columns = empty_columns();
    let baseline = |_: usize, rows: &[StringRecord]| -> Result<_, String> {
        let mut inferred = empty_columns();
        let mut writer = csv::Writer::from_writer(Vec::new());
        for row in rows {
            for (column, value) in inferred.iter_mut().zip(row) {
                column.observe(value);
            }
            writer
                .write_record(
                    row.iter()
                        .chain(std::iter::repeat_n("", names.len() - original.len())),
                )
                .map_err(|e| e.to_string())?;
        }
        let bytes = writer.into_inner().map_err(|e| e.to_string())?;
        Ok((inferred, bytes))
    };
    batches(
        &mut before,
        names.len() - original.len(),
        baseline,
        |_, _, result| {
            let (inferred, bytes) = result?;
            for (column, partial) in columns.iter_mut().zip(inferred) {
                column.merge(partial);
            }
            file.write_all(&bytes)?;
            Ok(())
        },
    )?;
    let delivery = |first: usize, rows: &[StringRecord]| -> Result<_, String> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        for (i, row) in rows.iter().enumerate() {
            for (column, &index) in columns.iter().zip(&order) {
                if let Some(expected) = column.check(&row[index]) {
                    return Err(format!(
                        "{new} row {}, column {:?} needs {expected}",
                        first + i,
                        &incoming[index]
                    ));
                }
            }
            writer
                .write_record(order.iter().map(|&index| &row[index]))
                .map_err(|e| e.to_string())?;
        }
        writer.into_inner().map_err(|e| e.to_string())
    };
    batches(&mut after, 0, delivery, |_, _, bytes| {
        file.write_all(&bytes?)?;
        Ok(())
    })?;
    file.flush()?;
    temp.persist_noclobber(path)
        .map_err(|e| format!("cannot create {output}: {}", e.error))?;
    Ok(())
}

/// Preserve the order of checks but never let a repeated column or rule
/// silently replace an earlier constraint. MapAccess decodes JSON escapes
/// before comparing keys.
struct Unique<V>(Vec<(String, V)>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Unique<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object<V>(std::marker::PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for Object<V> {
            type Value = Unique<V>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a nonempty object with unique keys")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut seen = HashSet::new();
                let mut fields = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(de::Error::custom(format!("duplicate key {key:?}")));
                    }
                    fields.push((key, map.next_value()?));
                }
                if fields.is_empty() {
                    return Err(de::Error::custom("expected a nonempty object"));
                }
                Ok(Unique(fields))
            }
        }
        deserializer.deserialize_map(Object(std::marker::PhantomData))
    }
}

#[derive(Default)]
struct Rule {
    required: bool,
    unique: bool,
    min: Option<f64>,
    max: Option<f64>,
    regex: Option<Regex>,
}

impl Rule {
    fn parse(fields: &Unique<Value>) -> Result<Self> {
        let mut rule = Rule::default();
        for (key, val) in &fields.0 {
            match key.as_str() {
                "required" => rule.required = val.as_bool().ok_or("required must be boolean")?,
                "unique" => rule.unique = val.as_bool().ok_or("unique must be boolean")?,
                "min" => rule.min = Some(val.as_f64().ok_or("min must be a number")?),
                "max" => rule.max = Some(val.as_f64().ok_or("max must be a number")?),
                "regex" => {
                    rule.regex = Some(Regex::new(val.as_str().ok_or("regex must be a string")?)?)
                }
                _ => return Err(format!("unknown rule {key:?}").into()),
            }
        }
        if rule.min.zip(rule.max).is_some_and(|(min, max)| min > max) {
            return Err("min exceeds max".into());
        }
        Ok(rule)
    }

    /// Checks independent of the other records. Duplicate detection happens
    /// in order so it always reports the later occurrence.
    fn inspect(&self, text: &str) -> Cell {
        if text.trim().is_empty() {
            return Cell::Blank;
        }
        let regex = self.regex.as_ref().is_some_and(|re| !re.is_match(text));
        let number = if self.min.is_some() || self.max.is_some() {
            match read::ascii_digits(text.trim()).parse::<f64>() {
                Ok(n) if n.is_finite() => {
                    if self.min.is_some_and(|v| n < v) {
                        Some("min")
                    } else if self.max.is_some_and(|v| n > v) {
                        Some("max")
                    } else {
                        None
                    }
                }
                _ => Some("number"),
            }
        } else {
            None
        };
        Cell::Value { regex, number }
    }
}

enum Cell {
    Blank,
    Value {
        regex: bool,
        number: Option<&'static str>,
    },
}

fn validate(rules: &str, file: &str, mut out: impl Write) -> Result<()> {
    let text = fs::read_to_string(rules).map_err(|err| format!("{rules}: {err}"))?;
    let spec: Unique<Unique<Value>> = serde_json::from_str(&text)?;
    let (mut input, names) = open(file)?;
    let mut checks = Vec::new();
    for (name, value) in &spec.0 {
        let index = names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| format!("{file} has no column {name:?}"))?;
        let rule = Rule::parse(value).map_err(|e| format!("column {name:?}: {e}"))?;
        checks.push((index, rule));
    }
    let mut errors = 0usize;
    let mut unique = checks
        .iter()
        .map(|(_, rule)| rule.unique.then(HashSet::<String>::new))
        .collect::<Vec<_>>();
    let inspect = |_: usize, rows: &[StringRecord]| {
        let mut cells = Vec::with_capacity(rows.len() * checks.len());
        for row in rows {
            for (index, check) in &checks {
                cells.push(check.inspect(&row[*index]));
            }
        }
        cells
    };
    batches(
        &mut input,
        checks.len() * size_of::<Cell>(),
        inspect,
        |first, rows, cells| {
            for (i, (row, verdicts)) in rows
                .iter()
                .zip(cells.chunks_exact(checks.len()))
                .enumerate()
            {
                for (((index, check), seen), verdict) in
                    checks.iter().zip(&mut unique).zip(verdicts)
                {
                    let mut report = |rule: &str| -> Result<()> {
                        errors += 1;
                        writeln!(
                            out,
                            "{}",
                            json!({"row": first+i,"column": &names[*index], "rule": rule})
                        )?;
                        Ok(())
                    };
                    match verdict {
                        Cell::Blank if check.required => report("required")?,
                        Cell::Blank => {}
                        Cell::Value { regex, number } => {
                            if let Some(known) = seen
                                && !known.insert(row[*index].to_owned())
                            {
                                report("unique")?;
                            }
                            if *regex {
                                report("regex")?;
                            }
                            if let Some(rule) = number {
                                report(rule)?;
                            }
                        }
                    }
                }
            }
            Ok(())
        },
    )?;
    if errors != 0 {
        let noun = if errors == 1 { "error" } else { "errors" };
        return Err(format!("{errors} validation {noun}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_additions_do_not_change_existing_values() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old.csv");
        let new = dir.path().join("new.csv");
        let out = dir.path().join("out.csv");
        let run = || {
            evolve(
                old.to_str().unwrap(),
                new.to_str().unwrap(),
                out.to_str().unwrap(),
            )
        };
        fs::write(&old, "id,city\n001,\"a,b\"\n")?;
        for invalid in [
            "city\nA\n",
            "id,id,city\n2,2,A\n",
            "id,city\n2,A\noops,B\n",
            "id,city\n,B\n",
        ] {
            fs::write(&new, invalid)?;
            assert!(run().is_err());
            assert!(!out.exists());
        }
        fs::write(&new, "extra,city,id\nก,Y,002\n")?;
        run()?;
        assert!(run().is_err());
        assert_eq!(
            fs::read_to_string(out)?,
            "id,city,extra\n001,\"a,b\",\n002,Y,ก\n"
        );
        Ok(())
    }

    #[test]
    fn ordered_violations_include_duplicates_across_windows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data.csv");
        let rules = dir.path().join("rules.json");
        fs::write(
            &rules,
            r#"{"id":{"unique":true,"regex":"^[A-Z]+$"},"n":{"min":1,"max":2}}"#,
        )?;
        let mut csv = String::from("id,n\nx,๒\n");
        // Keep blank ids optional and create a duplicate only in the last chunk.
        csv.push_str(&",١\n".repeat(65536));
        csv.push_str("x,๓\nmalformed\n");
        fs::write(&data, csv)?;
        let run = |threads| {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            pool.install(|| {
                let mut out = Vec::new();
                let err = validate(rules.to_str().unwrap(), data.to_str().unwrap(), &mut out)
                    .unwrap_err();
                let violations = std::str::from_utf8(&out)
                    .unwrap()
                    .lines()
                    .map(|s| serde_json::from_str::<Value>(s).unwrap())
                    .collect::<Vec<_>>();
                (violations, err.to_string())
            })
        };
        let actual = run(4);
        assert_eq!(actual, run(1));
        assert_eq!(actual.0.len(), 4);
        assert_eq!(
            actual.0[1],
            json!({"row":65538,"column":"id","rule":"unique"})
        );
        assert_eq!(actual.0[2]["rule"], "regex");
        assert_eq!(actual.0[3]["rule"], "max");
        assert!(actual.1.contains("CSV error"));
        Ok(())
    }

    #[test]
    fn parallel_evolution_merges_types_and_reports_the_first_bad_row() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let old = dir.path().join("old.csv");
        let new = dir.path().join("new.csv");
        let out = dir.path().join("out.csv");
        let repeated = "1,x\n".repeat(1100);
        fs::write(&old, format!("n,word\n{repeated}2.5,\n"))?;
        let run = || {
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .build()
                .unwrap()
                .install(|| {
                    evolve(
                        old.to_str().unwrap(),
                        new.to_str().unwrap(),
                        out.to_str().unwrap(),
                    )
                    .map_err(|e| e.to_string())
                })
        };
        let good = "3.5,\n".repeat(620);
        fs::write(&new, format!("n,word\n{good}bad,x\n{good}bad2,x\n"))?;
        assert!(run().unwrap_err().contains("row 621,"));
        assert!(!out.exists());
        fs::write(&new, format!("n,word\n{good}4,y\n"))?;
        run()?;
        assert_eq!(
            fs::read_to_string(out)?,
            format!("n,word\n{repeated}2.5,\n{good}4,y\n")
        );
        Ok(())
    }

    #[test]
    fn repeated_columns_and_rules_cannot_discard_checks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("test.csv");
        let rules = dir.path().join("rules.json");
        fs::write(&data, "id,n\n,1\n")?;
        for invalid in [
            r#"{"id":{"required":true},"id":{"unique":true}}"#,
            r#"{"id":{"required":true,"required":false}}"#,
            r#"{"id":{"required":true},"\u0069d":{"unique":true}}"#,
        ] {
            fs::write(&rules, invalid)?;
            let err =
                validate(rules.to_str().unwrap(), data.to_str().unwrap(), Vec::new()).unwrap_err();
            assert!(err.to_string().contains("duplicate key"), "{err}");
        }
        Ok(())
    }

    #[test]
    fn bad_cells_are_reported_without_their_contents() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("test.csv");
        let rules = dir.path().join("rules.json");
        fs::write(
            &rules,
            r#"{"id":{"unique":true,"required":true,"regex":"^[a-z]+$"},"n":{"min":1,"max":2}}"#,
        )?;
        fs::write(&data, "id,n\nx,1\nx,0\n,2\nA,NaN\ny,3\n")?;
        let mut out = Vec::new();
        let run =
            |out: &mut Vec<u8>| validate(rules.to_str().unwrap(), data.to_str().unwrap(), out);
        assert!(run(&mut out).is_err());
        let report: Vec<Value> = std::str::from_utf8(&out)?
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?;
        assert_eq!(report.len(), 6);
        assert_eq!(report[0], json!({"row":2,"column":"id","rule":"unique"}));
        assert_eq!(report[5], json!({"row":5,"column":"n","rule":"max"}));
        fs::write(&data, "id,n\nx,1\ny,2\n")?;
        run(&mut Vec::new())?;
        for invalid in [
            r#"{"id":{"typo":true}}"#,
            r#"{"id":{"min":2,"max":1}}"#,
            r#"{"id":{"regex":"["}}"#,
            r#"{"missing":{"required":true}}"#,
        ] {
            fs::write(&rules, invalid)?;
            assert!(run(&mut Vec::new()).is_err());
        }
        Ok(())
    }
}
