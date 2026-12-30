//! Files that a program writes. Each is written under a name of its own, and takes the one
//! it is meant for only once it is whole.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use biggo_plan::shown_path;

use crate::{Error, Result};

/// A file to write: where it is, and what the program calls it.
#[derive(Clone, Debug)]
pub struct Target {
    pub path: PathBuf,
    /// Its name in messages.
    pub shown: String,
}

impl Target {
    pub fn new(path: impl Into<PathBuf>, shown: impl AsRef<Path>) -> Target {
        Target {
            path: path.into(),
            shown: shown_path(shown),
        }
    }

    pub(crate) fn refuse(&self, why: impl fmt::Display) -> Error {
        Error::new(format!("cannot write {}: {why}", self.shown))
    }
}

/// The names of the files that are being written, which are removed if the process has to
/// end before they are whole.
static UNFINISHED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn unfinished() -> MutexGuard<'static, Vec<PathBuf>> {
    UNFINISHED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes the files that are not whole. This is for a process that somebody stops, right
/// before it exits: no file is started or finished after it.
pub fn remove_unfinished() {
    let unfinished = unfinished();
    for path in unfinished.iter() {
        let _ = std::fs::remove_file(path);
    }
    // Whoever writes a file from now on waits here until the process is gone.
    std::mem::forget(unfinished);
}

/// A file that is written under another name, and takes its own only once it is whole. A
/// query that fails then leaves the file that was there as it was, and a query can replace a
/// file that it is still reading.
pub(crate) struct Draft {
    target: Target,
    /// Where it is written, unless that is the target itself, and the file to finish.
    written: Option<(PathBuf, File)>,
}

impl Draft {
    /// Opens a file to write what `target` is to hold.
    pub(crate) fn create(target: &Target) -> Result<(File, Draft)> {
        let refuse = |err: io::Error| target.refuse(err);
        let existing = std::fs::metadata(&target.path).ok();
        // Only a regular file is replaced. Anything else, such as a terminal or a pipe, is
        // written to as it is.
        if existing.as_ref().is_some_and(|found| !found.is_file()) {
            let file = OpenOptions::new().write(true).open(&target.path);
            let draft = Draft {
                target: target.clone(),
                written: None,
            };
            return Ok((file.map_err(refuse)?, draft));
        }
        // What a link points to is replaced, not the link.
        let wanted = std::fs::canonicalize(&target.path).unwrap_or_else(|_| target.path.clone());
        // Nobody can put a file, or a link to one, in the place of a name that cannot be
        // foreseen; and if one is there, it is not opened.
        let name = format!(
            ".biggo-{:016x}.partial",
            RandomState::new().build_hasher().finish()
        );
        let path = wanted.with_file_name(name);
        let mut unfinished = unfinished();
        let file = OpenOptions::new().write(true).create_new(true).open(&path);
        let file = file.map_err(refuse)?;
        unfinished.push(path.clone());
        drop(unfinished);
        let draft = Draft {
            target: Target {
                path: wanted,
                shown: target.shown.clone(),
            },
            written: Some((path.clone(), file.try_clone().map_err(refuse)?)),
        };
        if let Some(existing) = existing {
            // Failing to keep the permissions of the old file is no reason not to write.
            let _ = std::fs::set_permissions(&path, existing.permissions());
        }
        Ok((file, draft))
    }

    /// Gives the file its own name, in place of the file that had it.
    pub(crate) fn keep(mut self) -> Result<()> {
        let Some((path, file)) = &self.written else {
            return Ok(());
        };
        // The file is on the disk before its name is, so that no failure of the machine
        // leaves an empty file under the name.
        file.sync_all().map_err(|err| self.target.refuse(err))?;
        let mut unfinished = unfinished();
        std::fs::rename(path, &self.target.path).map_err(|err| self.target.refuse(err))?;
        unfinished.retain(|other| other != path);
        drop(unfinished);
        self.written = None;
        Ok(())
    }

    /// Adds what was written to the end of the file that has the name: all of it, or nothing.
    pub(crate) fn add(self) -> Result<()> {
        let Some((path, _)) = &self.written else {
            return Ok(());
        };
        let refuse = |err: io::Error| self.target.refuse(err);
        let mut written = File::open(path).map_err(refuse)?;
        let place = &self.target.path;
        let mut file = OpenOptions::new()
            .append(true)
            .open(place)
            .map_err(refuse)?;
        let before = file.metadata().map_err(refuse)?.len();
        // A row that is cut off would be worse than none. While this is held, somebody who stops
        // the process has to wait for it.
        let unfinished = unfinished();
        let added = io::copy(&mut written, &mut file).and_then(|_| file.sync_all());
        if added.is_err() {
            let file = OpenOptions::new().write(true).open(place);
            let _ = file.and_then(|file| file.set_len(before));
        }
        drop(unfinished);
        added.map_err(refuse)
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        if let Some((path, file)) = self.written.take() {
            drop(file);
            let _ = std::fs::remove_file(&path);
            unfinished().retain(|other| *other != path);
        }
    }
}

/// Writes a file whole or not at all: `write` gets it open, and with the name that it has
/// until it is finished.
pub fn write_file<E: fmt::Display>(
    target: &Target,
    write: impl FnOnce(File, &Path) -> std::result::Result<(), E>,
) -> Result<()> {
    let (file, draft) = Draft::create(target)?;
    let path = match &draft.written {
        Some((path, _)) => path,
        None => &draft.target.path,
    };
    write(file, path).map_err(|err| target.refuse(err))?;
    draft.keep()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("biggo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// The names in a folder.
    fn names(folder: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_replaced_whole_or_not_at_all() {
        let folder = folder("draft");
        let target = Target::new(folder.join("a.txt"), "out/a.txt");
        let write = |text: &'static str, fails: bool| {
            write_file(&target, move |mut file, _| {
                file.write_all(text.as_bytes())
                    .map_err(|err| err.to_string())?;
                if fails {
                    Err("the disk is full".to_string())
                } else {
                    Ok(())
                }
            })
        };
        write("one", false).unwrap();
        assert_eq!(
            write("half", true),
            Err(Error::new("cannot write out/a.txt: the disk is full"))
        );
        assert_eq!(std::fs::read_to_string(&target.path).unwrap(), "one");
        write("two", false).unwrap();
        assert_eq!(std::fs::read_to_string(&target.path).unwrap(), "two");
        assert_eq!(names(&folder), ["a.txt"]);
        assert!(unfinished().iter().all(|path| !path.starts_with(&folder)));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_keeps_its_permissions_and_a_link_its_target() {
        use std::os::unix::fs::PermissionsExt;
        let folder = folder("link");
        let real = folder.join("real.txt");
        std::fs::write(&real, "one").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = folder.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let target = Target::new(&link, "link.txt");
        write_file(&target, |mut file, _| file.write_all(b"two")).unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "two");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(real.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        // A pipe or a device is written to, and stays what it is.
        let null = Target::new("/dev/null", "/dev/null");
        write_file(&null, |mut file, _| file.write_all(b"two")).unwrap();
        assert!(!Path::new("/dev/null").metadata().unwrap().is_file());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
