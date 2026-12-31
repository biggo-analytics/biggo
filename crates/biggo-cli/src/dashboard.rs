//! A standalone report. All values from the CSV, including headers, enter the
//! document through a single JSON data block. The template renders text nodes.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;

const MAX_BYTES: u64 = 8 << 20;
const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 64;
const TEMPLATE: &str = include_str!("dashboard.html");

pub fn command(args: &[&str]) -> Result<(), String> {
    let &[source, output] = args else {
        return Err("usage: biggo dashboard <input.csv> <output.html>".into());
    };
    write_report(Path::new(source), Path::new(output)).map_err(|err| err.to_string())
}

type ResultOf<T> = Result<T, Box<dyn std::error::Error>>;

fn write_report(source: &Path, output: &Path) -> ResultOf<()> {
    if output.try_exists()? {
        return Err("dashboard destination already exists".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(source)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("dashboard expects a CSV of at most 8 MiB; summarize it first".into());
    }
    let data = dataset(&bytes)?;
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let (before, after) = TEMPLATE
        .split_once("%%DATA%%")
        .expect("dashboard data slot");
    file.write_all(before.as_bytes())?;
    file.write_all(data.as_bytes())?;
    file.write_all(after.as_bytes())?;
    file.flush()?;
    file.persist_noclobber(output)?;
    Ok(())
}

fn dataset(bytes: &[u8]) -> ResultOf<String> {
    let mut reader = csv::Reader::from_reader(bytes);
    let header = reader.headers()?.clone();
    if header.is_empty() || header.len() > MAX_COLUMNS {
        return Err("dashboard requires 1 to 64 columns".into());
    }
    let mut names = HashSet::new();
    if header
        .iter()
        .any(|name| name.trim().is_empty() || !names.insert(name))
    {
        return Err("dashboard column names must be nonempty and unique".into());
    }
    let mut digits = std::collections::BTreeMap::new();
    let mut seen = vec![false; header.len()];
    let mut numeric = vec![true; header.len()];
    let mut rows = Vec::new();
    for record in reader.records() {
        if rows.len() >= MAX_ROWS {
            return Err("dashboard accepts up to 10000 rows; summarize the data first".into());
        }
        let record = record?;
        for (i, text) in record.iter().enumerate() {
            let value = text.trim();
            if !value.is_empty() {
                seen[i] = true;
                let ascii = biggo_plan::read::ascii_digits(value);
                numeric[i] &= ascii.parse::<f64>().is_ok_and(f64::is_finite);
                if let std::borrow::Cow::Owned(text) = ascii {
                    digits.extend(value.chars().zip(text.chars()).filter(|(a, b)| a != b));
                }
            }
        }
        rows.push(record);
    }
    let metrics: Vec<_> = (0..header.len())
        .filter(|&i| seen[i] && numeric[i])
        .collect();
    if metrics.is_empty() {
        return Err("dashboard needs a column with finite numbers and optional empty cells".into());
    }
    let columns: Vec<_> = header.iter().collect();
    let rows: Vec<Vec<_>> = rows.iter().map(|row| row.iter().collect()).collect();
    // Even a non-executable script element is terminated by a closing script tag.
    Ok(serde_json::to_string(&(columns, rows, metrics, digits))?.replace('<', "\\u003c"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_labels_and_escape_embedded_tags() {
        let csv = "city,amount,empty,invalid\n\"</ScRiPt><img src=x>, กรุงเทพ\",1.5,,2\nB,,,NaN\nC,-3e2,,6";
        let data = dataset(csv.as_bytes()).unwrap();
        assert!(!data.contains('<'));
        let values: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(values[1][0][0], "</ScRiPt><img src=x>, กรุงเทพ");
        assert_eq!(values[2], serde_json::json!([1]));
    }

    #[test]
    fn localized_digits_keep_their_original_labels() {
        let data = dataset("ชื่อ,ราคา\nรถ,๑๒.٥\n茶,３\n".as_bytes()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(v[1][0][1], "๑๒.٥");
        assert_eq!(v[2], serde_json::json!([1]));
        assert_eq!(v[3]["๑"], "1");
        assert_eq!(v[3]["٥"], "5");
        assert_eq!(v[3]["３"], "3");
    }

    #[test]
    fn reject_ambiguous_missing_malformed_and_oversized_data() {
        for text in ["", "a,a\n1,2", "x\nabc", "x,y\n1", "x\ninf"] {
            assert!(dataset(text.as_bytes()).is_err());
        }
        let csv = "x\n".to_owned() + &"1\n".repeat(MAX_ROWS + 1);
        assert!(dataset(csv.as_bytes()).is_err());
    }

    #[test]
    fn standalone_report_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("in.csv");
        let to = dir.path().join("out.html");
        std::fs::write(&from, "label,value\none,3\n").unwrap();
        write_report(&from, &to).unwrap();
        let html = std::fs::read_to_string(&to).unwrap();
        assert!(html.contains(r#"[["label","value"],[["one","3"]],[1],{}]"#));
        assert!(!html.contains("%%DATA%%"));
        assert!(write_report(&from, &to).is_err());
        assert_eq!(std::fs::read_to_string(to).unwrap(), html);
    }
}
