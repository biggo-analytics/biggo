//! The programs that the arguments of a command name: files, and folders that are searched.

use std::path::Path;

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
