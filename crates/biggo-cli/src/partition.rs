//! Partition a CSV by column value and read the resulting dataset. Filenames only contain
//! generated numbers. No key or metadata value is ever interpreted as a path.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use csv::{Reader, StringRecord, Writer};
use serde_json::{Value, json};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
const FORMAT: &str = "biggo-csv-1";
const OPEN_FILES: usize = 32;

pub fn command(args: &[&str]) -> Result<(), String> {
    let result = match *args {
        ["partition", source, column, out] => partition(Path::new(source), column, Path::new(out)),
        ["combine", source, out] => combine(Path::new(source), Path::new(out)),
        ["combine", ..] => return Err("usage: biggo combine <dir> <output.csv>".into()),
        _ => return Err("usage: biggo partition <csv> <column> <new-dir>".into()),
    };
    result.map_err(|err| format!("{}: {err}", args[0]))
}

fn parent(out: &Path) -> Outcome<&Path> {
    match out.symlink_metadata() {
        Ok(_) => return Err(format!("{} already exists", out.display()).into()),
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    Ok(out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new(".")))
}

fn position(header: &StringRecord, column: &str) -> Outcome<usize> {
    let mut fields = header
        .iter()
        .enumerate()
        .filter(|(_, name)| *name == column);
    match (fields.next(), fields.next()) {
        (Some((index, _)), None) => Ok(index),
        (None, _) => Err(format!("missing column `{column}`").into()),
        _ => Err(format!("ambiguous column `{column}`").into()),
    }
}

fn part(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("part-{index:08}.csv"))
}

fn check() -> Outcome<()> {
    if biggo_exec::stopped() {
        return Err("stopped".into());
    }
    Ok(())
}

fn partition(source: &Path, column: &str, out: &Path) -> Outcome<()> {
    let mut input = Reader::from_path(source)?;
    let header = input.headers()?.clone();
    let field = position(&header, column)?;
    let mut staging = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(fs::Permissions::from_mode(0o700));
    }
    let temp = staging.prefix(".biggo-").tempdir_in(parent(out)?)?;
    let mut indices: HashMap<String, usize> = HashMap::new();
    let mut parts: Vec<(String, u64)> = Vec::new();
    // A fixed set of slots bounds both open handles and buffered output. Flush before
    // eviction so a write failure can never be hidden by dropping the writer.
    let mut writers: [Option<(usize, Writer<File>)>; OPEN_FILES] = std::array::from_fn(|_| None);
    let mut row = StringRecord::new();
    while input.read_record(&mut row)? {
        check()?;
        let key = &row[field];
        let index = match indices.get(key) {
            Some(&index) => index,
            None => {
                let index = parts.len();
                indices.insert(key.into(), index);
                parts.push((key.into(), 0));
                index
            }
        };
        let slot = &mut writers[index % OPEN_FILES];
        if slot.as_ref().is_none_or(|(current, _)| *current != index) {
            if let Some((_, mut old)) = slot.take() {
                old.flush()?;
            }
            let new = parts[index].1 == 0;
            let file = OpenOptions::new()
                .create_new(new)
                .append(true)
                .open(part(temp.path(), index))?;
            let mut writer = Writer::from_writer(file);
            if new {
                writer.write_record(&header)?;
            }
            *slot = Some((index, writer));
        }
        if let Some((_, writer)) = slot {
            writer.write_record(&row)?;
        }
        parts[index].1 += 1;
    }
    for (_, mut writer) in writers.into_iter().flatten() {
        writer.flush()?;
    }
    drop(indices);
    let manifest = json!({
        "format": FORMAT,
        "column": column,
        "header": header.iter().collect::<Vec<_>>(),
        "parts": parts
    });
    let mut file = BufWriter::new(File::create_new(temp.path().join("manifest.json"))?);
    serde_json::to_writer(&mut file, &manifest)?;
    file.flush()?;
    drop(file);
    check()?;
    parent(out)?;
    fs::rename(temp.path(), out)?;
    // The former temporary name is no longer ours.
    let _ = temp.keep();
    Ok(())
}

fn regular(path: &Path) -> Outcome<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(format!("{} is not a regular file", path.display()).into());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    Ok(options.open(path)?)
}

/// Check both directions. Opening each listed part catches missing files,
/// but an incomplete manifest could otherwise silently omit a whole key.
fn check_parts(source: &Path, parts: &[(String, u64)]) -> Outcome<()> {
    let mut keys = HashSet::new();
    for (key, count) in parts {
        if !keys.insert(key) {
            return Err("duplicate partition key".into());
        }
        if *count == 0 {
            return Err("unexpected empty partition".into());
        }
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(number) = name
            .to_str()
            .and_then(|s| s.strip_prefix("part-"))
            .and_then(|s| s.strip_suffix(".csv"))
        else {
            continue;
        };
        if !number
            .parse::<usize>()
            .is_ok_and(|index| index < parts.len() && entry.path() == part(source, index))
        {
            return Err(format!("unlisted partition file {}", entry.path().display()).into());
        }
    }
    Ok(())
}

fn combine(source: &Path, out: &Path) -> Outcome<()> {
    let manifest = regular(&source.join("manifest.json"))?;
    let mut metadata: Value = serde_json::from_reader(BufReader::new(manifest))?;
    if metadata["format"] != FORMAT {
        return Err("unknown partition format".into());
    }
    let header: Vec<String> = serde_json::from_value(metadata["header"].take())?;
    let header = StringRecord::from(header);
    let parts: Vec<(String, u64)> = serde_json::from_value(metadata["parts"].take())?;
    let column = metadata["column"]
        .as_str()
        .ok_or("missing partition column")?;
    let field = position(&header, column)?;
    check_parts(source, &parts)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent(out)?)?;
    let mut writer = Writer::from_writer(&mut temp);
    writer.write_record(&header)?;
    let mut row = StringRecord::new();
    for (index, (key, count)) in parts.iter().enumerate() {
        let path = part(source, index);
        let mut reader = Reader::from_reader(regular(&path)?);
        if reader.headers()? != &header {
            return Err(format!("unexpected header in {}", path.display()).into());
        }
        let mut rows = 0;
        while reader.read_record(&mut row)? {
            check()?;
            if &row[field] != key {
                return Err(format!("unexpected key in {}", path.display()).into());
            }
            writer.write_record(&row)?;
            rows += 1;
        }
        if rows != *count {
            return Err(format!("unexpected row count in {}", path.display()).into());
        }
    }
    writer.flush()?;
    drop(writer);
    check()?;
    temp.persist_noclobber(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_keep_their_order_across_evictions_and_keys_never_become_paths() {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name);
        let mut input = String::from("key,n\n");
        let mut keys = vec![
            "../outside".to_string(),
            "\"a,\nb\"".into(),
            "".into(),
            "ไทย".into(),
        ];
        keys.extend((0..OPEN_FILES).map(|n| n.to_string()));
        for n in [1, 2] {
            for key in &keys {
                input.push_str(&format!("{key},{n}\n"));
            }
        }
        fs::write(path("input"), input).unwrap();
        partition(&path("input"), "key", &path("dataset")).unwrap();
        assert!(!path("outside").exists());
        assert!(partition(&path("input"), "key", &path("dataset")).is_err());
        combine(&path("dataset"), &path("combined")).unwrap();
        assert!(combine(&path("dataset"), &path("combined")).is_err());
        let mut expected = String::from("key,n\n");
        for key in &keys {
            expected.push_str(&format!("{key},1\n{key},2\n"));
        }
        assert_eq!(fs::read_to_string(path("combined")).unwrap(), expected);
    }

    #[test]
    fn incomplete_and_duplicate_manifests_cannot_drop_a_group() -> Outcome<()> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("input");
        let dataset = temp.path().join("dataset");
        let out = temp.path().join("out");
        fs::write(&input, "key,n\na,1\nb,2\n")?;
        partition(&input, "key", &dataset)?;
        let manifest = dataset.join("manifest.json");
        let mut metadata: Value = serde_json::from_slice(&fs::read(&manifest)?)?;
        metadata["parts"] = json!([["a", 1]]);
        fs::write(&manifest, metadata.to_string())?;
        assert!(
            combine(&dataset, &out)
                .unwrap_err()
                .to_string()
                .contains("unlisted partition")
        );
        assert!(!out.exists());
        metadata["parts"] = json!([["a", 1], ["a", 1]]);
        fs::write(&manifest, metadata.to_string())?;
        fs::write(part(&dataset, 1), "key,n\na,2\n")?;
        assert!(
            combine(&dataset, &out)
                .unwrap_err()
                .to_string()
                .contains("duplicate partition")
        );
        assert!(!out.exists());
        Ok(())
    }

    #[test]
    fn errors_leave_no_partial_output_and_empty_inputs_keep_headers() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let dir = temp.path().join("dataset");
        let output = temp.path().join("combined");
        for invalid in ["k,k\n", "a,b\n", "k,n\na,1\nb\n"] {
            fs::write(&input, invalid).unwrap();
            assert!(partition(&input, "k", &dir).is_err());
            assert!(!dir.exists());
        }
        fs::write(&input, "k,n\n").unwrap();
        let empty = temp.path().join("empty");
        partition(&input, "k", &empty).unwrap();
        combine(&empty, &output).unwrap();
        assert_eq!(fs::read_to_string(&output).unwrap(), "k,n\n");
        fs::write(&input, "k,n\na,1\n").unwrap();
        partition(&input, "k", &dir).unwrap();
        let failed = temp.path().join("failed");
        for invalid in ["other,n\na,1\n", "k,n\nb,1\n", "k,n\n"] {
            fs::write(part(&dir, 0), invalid).unwrap();
            assert!(combine(&dir, &failed).is_err());
            assert!(!failed.exists());
        }
        #[cfg(unix)]
        {
            fs::remove_file(part(&dir, 0)).unwrap();
            std::os::unix::fs::symlink(&input, part(&dir, 0)).unwrap();
            assert!(combine(&dir, &failed).is_err());
            assert!(!failed.exists());
        }
    }
}
