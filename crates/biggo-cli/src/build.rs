//! Standalone executables. `biggo build` copies the `biggo` executable itself and stores the
//! program in a block of bytes reserved inside it; an executable that finds a program there
//! runs it instead of reading a command line.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use biggo_eval::{Session, normalize};
use biggo_exec::{Target, write_file};
use biggo_syntax::shown_path;

/// The size of the reserved block, which bounds the size of an embedded program.
const CAPACITY: usize = 256 << 10;

/// Marks the start of the block in the executable file.
const MAGIC: [u8; 16] = *b"\x00biggo-payload\x01\x00";

/// The marker, the length of what follows as eight little-endian bytes, then the files of the
/// program: the one to run, then the files it imports. Each is its name and its source, both
/// preceded by their length as four little-endian bytes. An imported file is named by its
/// path from the directory of the program. A length of zero means there is no program.
#[used]
static PAYLOAD: [u8; CAPACITY] = {
    let mut block = [0; CAPACITY];
    let mut index = 0;
    while index < MAGIC.len() {
        block[index] = MAGIC[index];
        index += 1;
    }
    block
};

const HEADER: usize = MAGIC.len() + 8;

/// The block as it is in this executable's file, which `biggo build` may have filled in. The
/// compiler only knows the empty block above, so it must not see through this read.
fn payload() -> &'static [u8] {
    std::hint::black_box(&PAYLOAD[..])
}

/// The program embedded in this executable, if there is one: the name and the source of the
/// file to run, then of the files it imports.
pub fn embedded() -> Option<Vec<(&'static str, &'static str)>> {
    embedded_files(payload())
}

fn embedded_files(payload: &[u8]) -> Option<Vec<(&str, &str)>> {
    let length = usize::try_from(u64::from_le_bytes(
        payload.get(MAGIC.len()..HEADER)?.try_into().ok()?,
    ))
    .ok()?;
    if length == 0 {
        return None;
    }
    let mut rest = payload.get(HEADER..HEADER.checked_add(length)?)?;
    fn text<'a>(rest: &mut &'a [u8]) -> Option<&'a str> {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let (text, after) = after.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        *rest = after;
        std::str::from_utf8(text).ok()
    }
    let mut files = Vec::new();
    while !rest.is_empty() {
        files.push((text(&mut rest)?, text(&mut rest)?));
    }
    (!files.is_empty()).then_some(files)
}

/// The path that leads from the directory `base` to `path`; both are normalized.
fn path_from(base: &Path, path: &Path) -> PathBuf {
    let mut base = base.components().peekable();
    let mut path = path.components().peekable();
    while base.peek().is_some() && base.peek() == path.peek() {
        base.next();
        path.next();
    }
    let up = base.map(|_| Component::ParentDir);
    up.chain(path).collect()
}

/// Where in the file of a biggo executable the block is. A file that has more than one place
/// like it, or none, is something else.
fn block_of(executable: &[u8]) -> Option<usize> {
    let marker = &payload()[..MAGIC.len()];
    let mut places = memchr::memmem::find_iter(executable, marker);
    match (places.next(), places.next()) {
        (Some(start), None) if executable.len() - start >= CAPACITY => Some(start),
        _ => None,
    }
}

/// Whether the file at `path` is an executable that `build` made: one that holds a program.
fn is_built(path: &str) -> bool {
    std::fs::read(path).is_ok_and(|file| {
        block_of(&file)
            .is_some_and(|start| embedded_files(&file[start..start + CAPACITY]).is_some())
    })
}

/// Writes an executable that runs the program at `path`: to `output`, or else to a file in the
/// current directory that has the name of the program.
pub fn build(path: &str, output: Option<&str>) -> Result<(), String> {
    let shown = shown_path(path);
    let own_name = || match Path::new(path).file_stem() {
        Some(stem) => stem.to_string_lossy().into_owned(),
        None => "program".into(),
    };
    let named = output.is_some();
    let output = &*output.map_or_else(own_name, String::from);
    let source =
        std::fs::read_to_string(path).map_err(|err| format!("cannot read {shown}: {err}"))?;
    // An executable that cannot run is of no use: check the program first.
    let dir = normalize(Path::new(path).parent().unwrap_or(Path::new("")));
    let mut session = Session::new(std::io::sink());
    session.vm().set_base_dir(&dir);
    if let Err(errors) = session.check(&shown, &source) {
        let count = errors.diagnostics.len();
        let plural = if count == 1 { "" } else { "s" };
        return Err(format!(
            "{}\n{count} error{plural} in {}",
            errors.render(),
            errors.name
        ));
    }
    let name = Path::new(path)
        .file_name()
        .map_or(path.into(), |name| name.to_string_lossy());
    // The program is worth more than the executable that would take its place.
    let same = |other: &Path| match (std::fs::canonicalize(output), std::fs::canonicalize(other)) {
        (Ok(output), Ok(other)) => output == other,
        _ => false,
    };
    if same(Path::new(path)) || session.imported().any(same) {
        return Err(format!(
            "{} is part of the program; name another file for the executable with `-o`",
            shown_path(output)
        ));
    }
    if !named && std::fs::symlink_metadata(output).is_ok() && !is_built(output) {
        return Err(format!(
            "{} is there already, and `biggo build` did not make it; name the file for the \
             executable with `-o`",
            shown_path(output)
        ));
    }
    // The files the program imports go into the executable with it.
    let mut files = vec![(name.to_string(), source)];
    let mut imported: Vec<&Path> = session.imported().collect();
    imported.sort();
    for import in imported {
        let source = std::fs::read_to_string(import)
            .map_err(|err| format!("cannot read {}: {err}", shown_path(import)))?;
        files.push((
            path_from(&dir, import).to_string_lossy().into_owned(),
            source,
        ));
    }
    let mut program = Vec::new();
    for (name, source) in &files {
        for text in [name, source] {
            program.extend((text.len() as u32).to_le_bytes());
            program.extend(text.as_bytes());
        }
    }
    if program.len() > CAPACITY - HEADER {
        let limit = (CAPACITY - HEADER) >> 10;
        return Err(format!(
            "{shown} is too large to embed; the limit is {limit} KiB"
        ));
    }

    let tool = std::env::current_exe()
        .map_err(|err| format!("cannot find the biggo executable: {err}"))?;
    let mut executable =
        std::fs::read(&tool).map_err(|err| format!("cannot read {}: {err}", shown_path(&tool)))?;
    let Some(start) = block_of(&executable) else {
        return Err("this biggo executable has no room for a program; reinstall biggo".into());
    };
    let length = (program.len() as u64).to_le_bytes();
    executable[start + MAGIC.len()..start + HEADER].copy_from_slice(&length);
    executable[start + HEADER..start + HEADER + program.len()].copy_from_slice(&program);

    let target = Target::new(output, output);
    // The name goes into the signature.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    let program = Path::new(output).file_name().unwrap_or_default();
    write_file(&target, |mut file, path| -> Result<(), String> {
        #[cfg(not(unix))]
        let _ = path;
        file.write_all(&executable).map_err(|err| err.to_string())?;
        // macOS refuses to run an executable whose contents no longer match its signature.
        #[cfg(target_os = "macos")]
        {
            let signed = std::process::Command::new("codesign")
                .args(["--force", "--sign", "-", "--identifier"])
                .args([program, path.as_os_str()])
                .output()
                .map_err(|err| format!("codesign, which signs it, does not run: {err}"))?;
            if !signed.status.success() {
                let reason = String::from_utf8_lossy(&signed.stderr);
                return Err(format!("codesign cannot sign it: {}", reason.trim()));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let executable = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(path, executable).map_err(|err| err.to_string())?;
        }
        Ok(())
    })
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_complete_file_pairs_and_bounded_length() {
        let mut bytes = vec![0; HEADER];
        bytes[MAGIC.len()..HEADER].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(embedded_files(&bytes).is_none());
        let name = b"main.bgo";
        bytes.extend((name.len() as u32).to_le_bytes());
        bytes.extend(name);
        bytes.extend(0u32.to_le_bytes());
        let length = (bytes.len() - HEADER) as u64;
        bytes[MAGIC.len()..HEADER].copy_from_slice(&length.to_le_bytes());
        assert_eq!(embedded_files(&bytes).unwrap(), vec![("main.bgo", "")]);
        bytes.push(0);
        bytes[MAGIC.len()..HEADER].copy_from_slice(&(length + 1).to_le_bytes());
        assert!(embedded_files(&bytes).is_none());
    }
}
