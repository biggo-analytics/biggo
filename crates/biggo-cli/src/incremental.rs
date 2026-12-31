//! File-granularity checkpoints. A successful input is committed independently
//! so a failed job can resume after fixing just the broken file.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

fn hex(hash: Sha256) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn digest(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hash.update(&buf[..count]);
    }
    Ok(hex(hash))
}

fn text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("expected a UTF-8 path"))
}

const CHECKPOINT: &str = "biggo-incremental-v1";

/// A stale checkpoint may be replaced, but an unrelated or damaged file must
/// never be mistaken for a checkpoint just because it starts with the version.
fn valid_marker(saved: &str) -> bool {
    let Some(row) = saved.strip_suffix('\n') else {
        return false;
    };
    let mut fields = row.split(' ');
    let digest = |field: Option<&str>| {
        field.is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    fields.next() == Some(CHECKPOINT)
        && digest(fields.next())
        && digest(fields.next())
        && fields.next().is_none()
}

fn process(
    dir: &Path,
    state: &Path,
    program: &Path,
    mut run: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<usize> {
    let dir = dir.canonicalize()?;
    let program = program.canonicalize()?;
    if !dir.is_dir() || !program.is_file() || program.parent() == Some(&dir) {
        return Err(io::Error::other(
            "use an input directory and a program outside it",
        ));
    }
    let version = digest(&program)?;
    fs::create_dir_all(state)?;
    let state = state.canonicalize()?;
    if state == dir {
        return Err(io::Error::other(
            "store checkpoints outside the input directory",
        ));
    }
    let lock_path = state.join("incremental.lock");
    if lock_path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err(io::Error::other("expected a regular checkpoint lock file"));
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()
        .map_err(|err| io::Error::other(format!("cannot lock checkpoint directory: {err}")))?;
    let mut paths = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_type()?.is_file() {
            paths.push(item.path());
        }
    }
    paths.sort();
    let mut done = 0;
    for path in paths {
        let mut key = Sha256::new();
        key.update(text(&program)?.as_bytes());
        key.update([0]);
        key.update(text(&path)?.as_bytes());
        let marker = state.join(format!("{}.sha256", hex(key)));
        let hash = digest(&path)?;
        let expected = format!("{CHECKPOINT} {version} {hash}\n");
        if marker
            .symlink_metadata()
            .is_ok_and(|m| !m.is_file() || m.len() != expected.len() as u64)
        {
            return Err(io::Error::other("invalid checkpoint file"));
        }
        match fs::read_to_string(&marker) {
            Ok(saved) if saved == expected => continue,
            Ok(saved) if valid_marker(&saved) => {}
            Ok(_) => return Err(io::Error::other("unrecognized checkpoint format")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        run(&program, &path)?;
        if digest(&path)? != hash || digest(&program)? != version {
            return Err(io::Error::other(
                "input or program changed during processing, checkpoint withheld",
            ));
        }
        let mut f = NamedTempFile::new_in(&state)?;
        f.write_all(expected.as_bytes())?;
        f.as_file().sync_all()?;
        f.persist(marker)?;
        done += 1;
    }
    Ok(done)
}

pub fn command(args: &[&str]) -> Result<(), String> {
    let [dir, state, program] = args else {
        return Err("expected <input-dir> <checkpoint-dir> <file.bgo>".into());
    };
    let done = process(
        Path::new(dir),
        Path::new(state),
        Path::new(program),
        |program, input| {
            let status = Command::new(std::env::current_exe()?)
                .arg("run")
                .arg(program)
                .arg(input)
                .status()?;
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "program failed for {}",
                    input.display()
                )))
            }
        },
    )
    .map_err(|e| e.to_string())?;
    eprintln!("processed {done} changed file(s)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_or_linked_checkpoints_are_preserved() -> io::Result<()> {
        let base = tempfile::tempdir()?;
        let dir = base.path().join("inputs");
        let state = base.path().join("state");
        let program = base.path().join("job");
        fs::create_dir(&dir)?;
        fs::write(dir.join("data"), "data")?;
        fs::write(&program, "print(1)")?;
        let run = || process(&dir, &state, &program, |_, _| Ok(()));
        assert_eq!(run()?, 1);
        let marker = fs::read_dir(&state)?
            .flatten()
            .map(|f| f.path())
            .find(|p| p.extension().is_some_and(|ext| ext == "sha256"))
            .unwrap();
        #[cfg(unix)]
        let valid = fs::read_to_string(&marker)?;
        let invalid = format!("{CHECKPOINT} {} {}\n", "z".repeat(64), "1".repeat(64));
        fs::write(&marker, &invalid)?;
        assert!(run().is_err());
        assert_eq!(fs::read_to_string(&marker)?, invalid);
        #[cfg(unix)]
        {
            let other = base.path().join("other");
            fs::write(&other, valid)?;
            fs::remove_file(&marker)?;
            std::os::unix::fs::symlink(&other, &marker)?;
            assert!(run().is_err());
            assert!(marker.is_symlink());
        }
        Ok(())
    }

    #[test]
    fn resumes_after_failure_and_rechecks_file_and_program_content() -> io::Result<()> {
        let base = tempfile::tempdir()?;
        let dir = base.path().join("inputs");
        let state = base.path().join("state");
        let program = base.path().join("program.bgo");
        fs::create_dir(&dir)?;
        fs::write(&program, "print(args())")?;
        fs::write(dir.join("a"), "1")?;
        fs::write(dir.join("b"), "2")?;
        let result = process(&dir, &state, &program, |_, path| {
            if path.ends_with("b") {
                Err(io::Error::other("failure"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        let resume = || process(&dir, &state, &program, |_, _| Ok(()));
        assert_eq!(resume()?, 1);
        assert_eq!(resume()?, 0);
        fs::write(dir.join("a"), "3")?;
        fs::write(dir.join("c"), "4")?;
        assert_eq!(resume()?, 2);
        fs::write(&program, "print(2)")?;
        assert_eq!(resume()?, 3);
        assert_eq!(resume()?, 0);
        Ok(())
    }
}
