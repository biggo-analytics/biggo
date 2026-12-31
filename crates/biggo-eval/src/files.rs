//! The files that programs are in: which of them a folder has, what one says, and whether it still
//! says so.

use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use biggo_syntax::shown_path;

/// Folders that hold no programs of the project itself.
const SKIPPED: [&str; 2] = ["target", "node_modules"];

/// The files that `paths` name, in that order. A folder stands for the files in it and in the
/// folders below it whose names end in `suffix`. Anything else is given as it is: a file, one
/// that there is not, or `-`.
pub fn named(paths: &[&str], suffix: &str) -> Vec<String> {
    let mut files = Vec::new();
    for path in paths {
        match Path::new(path) {
            folder if folder.is_dir() => find(folder, suffix, &mut files),
            _ => files.push(path.to_string()),
        }
    }
    files
}

/// Collects the files in `folder` and in the folders below it, in the order of their names.
fn find(folder: &Path, suffix: &str, files: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let (name, path) = (entry.file_name(), entry.path());
        let name = name.to_string_lossy();
        // A link to a folder is not followed: it can lead back to where it stands.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if !name.starts_with('.') && !SKIPPED.contains(&&*name) {
                find(&path, suffix, files);
            }
        } else if name.ends_with(suffix) && path.is_file() {
            // `./a.bgo` reads better as `a.bgo`.
            let path = path.strip_prefix(".").unwrap_or(&path);
            files.push(shown_path(path));
        }
    }
}

/// The largest file that can be imported: far larger than any that somebody writes. An editor
/// reads the imports of each file that is opened in it, whatever it names.
const MAX_IMPORT: u64 = 16 << 20;

/// The text of a file that a program imports, without the byte order mark that some editors
/// begin a file with: none of them counts it as a part of the first line.
pub fn read(path: &Path) -> io::Result<String> {
    // To open something else, such as a pipe, can take forever.
    if !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::other("it is not a file"));
    }
    let mut text = String::new();
    let file = File::open(path)?;
    file.take(MAX_IMPORT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_IMPORT {
        return Err(io::Error::other("it is larger than 16 MB"));
    }
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(text)
}

/// The one path of a file that can be reached by several: through a link, or with other capital
/// letters on a system that takes them for the same. For a file that is not there, it is the
/// folder that has one. It is there to compare files by: nobody has written it, and not every
/// program understands it.
pub fn real_path(path: &Path) -> PathBuf {
    let known = path.ancestors().find_map(|above| {
        let real = std::fs::canonicalize(above).ok()?;
        let below = path.strip_prefix(above).ok()?;
        Some(match below.as_os_str().is_empty() {
            true => real,
            false => real.join(below),
        })
    });
    known.unwrap_or_else(|| path.to_path_buf())
}

/// What the system says of a file at some time. It says something else once the file was written
/// to, or was replaced, or came into being.
#[derive(Clone, Debug)]
pub struct Stamp {
    facts: Option<Facts>,
    /// Whether it had just been written to. If that happens again in the same moment, the system
    /// says nothing else.
    fresh: bool,
}

/// How long a moment can be: some systems count the time of a file in steps of two seconds.
const MOMENT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Facts {
    length: u64,
    written: Option<SystemTime>,
    /// Which file it is, and when anything about it changed. A program that writes a file can
    /// give it the time of another one.
    #[cfg(unix)]
    more: (u64, u64, i64, i64),
}

impl Facts {
    fn new(file: &Metadata) -> Facts {
        Facts {
            length: file.len(),
            written: file.modified().ok(),
            #[cfg(unix)]
            more: {
                use std::os::unix::fs::MetadataExt;
                (file.dev(), file.ino(), file.ctime(), file.ctime_nsec())
            },
        }
    }
}

impl Stamp {
    /// To know whether a text is still that of the file, ask for this before the file is read.
    pub fn of(path: &Path) -> Stamp {
        let facts = std::fs::metadata(path).ok().as_ref().map(Facts::new);
        let written = facts.as_ref().and_then(|facts| facts.written);
        // The clock of another computer can be ahead.
        let fresh = |written| match SystemTime::now().duration_since(written) {
            Ok(age) => age < MOMENT,
            Err(ahead) => ahead.duration() < MOMENT,
        };
        Stamp {
            facts,
            fresh: written.is_some_and(fresh),
        }
    }

    /// Whether the file at `path` is the same as then. If that is not certain, it is not.
    pub fn is_current(&self, path: &Path) -> bool {
        !self.fresh && self.facts == Stamp::of(path).facts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("biggo-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_file_has_one_real_path() {
        let folder = folder("real-path");
        let shop = folder.join("shop.bgo");
        std::fs::write(&shop, "let rate = 1").unwrap();
        let real = real_path(&shop);
        assert_eq!(real.file_name(), shop.file_name());
        assert_eq!(real_path(&real), real);
        // Some systems find the file by this name too, and then it is the same one.
        let other = folder.join("SHOP.bgo");
        assert_eq!(real_path(&other) == real, other.exists());
        #[cfg(unix)]
        {
            let (link, below) = (folder.join("link.bgo"), folder.join("folder"));
            std::os::unix::fs::symlink(&shop, &link).unwrap();
            std::os::unix::fs::symlink(&folder, &below).unwrap();
            assert_eq!(real_path(&link), real);
            assert_eq!(real_path(&below.join("shop.bgo")), real);
            let new = real_path(&folder.join("lib/new.bgo"));
            assert_eq!(real_path(&below.join("lib/new.bgo")), new);
        }
        // What is not there yet is in the same folder as what is.
        let new = real_path(&folder.join("new.bgo"));
        assert_eq!(new.parent(), real.parent());
        assert_eq!(new.file_name(), Some("new.bgo".as_ref()));
        assert_eq!(
            real_path(Path::new("nowhere/x.bgo")).file_name(),
            Some("x.bgo".as_ref())
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_stamp_tells_whether_a_file_changed() {
        let folder = folder("stamp");
        let (path, other) = (folder.join("shop.bgo"), folder.join("other.bgo"));
        let write = |path: &Path, text: &str, written: SystemTime| {
            std::fs::write(path, text).unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(written).unwrap();
        };
        let now = SystemTime::now();
        let (hour, minute) = (Duration::from_secs(3600), Duration::from_secs(60));
        let missing = Stamp::of(&path);
        assert!(missing.is_current(&path));
        write(&path, "let a = 1", now - hour);
        assert!(!missing.is_current(&path));
        let first = Stamp::of(&path);
        assert!(first.is_current(&path));
        write(&path, "let a = 2", now - minute);
        assert!(!first.is_current(&path));
        let second = Stamp::of(&path);
        write(&path, "let a = 10", now - minute);
        assert!(!second.is_current(&path));
        // Another file in its place, as long and as old as this one.
        let third = Stamp::of(&path);
        assert!(third.is_current(&path));
        write(&other, "let b = 20", now - minute);
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(third.is_current(&path), cfg!(not(unix)));
        // Nobody knows whether this was the last time in the same moment.
        write(&path, "let b = 30", now);
        assert!(!Stamp::of(&path).is_current(&path));
        write(&path, "let b = 30", now + hour);
        assert!(Stamp::of(&path).is_current(&path));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_mark_at_the_beginning_is_no_part_of_a_text() {
        let folder = folder("mark");
        let path = folder.join("shop.bgo");
        std::fs::write(&path, "\u{feff}let a = 1").unwrap();
        assert_eq!(read(&path).unwrap(), "let a = 1");
        assert!(read(&folder).is_err());
        assert!(read(&folder.join("nothing.bgo")).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
