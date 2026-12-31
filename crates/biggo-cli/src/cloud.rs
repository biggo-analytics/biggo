//! Single-object transfers via explicitly configured rclone remotes. Never pass an
//! arbitrary user-supplied rclone backend, connection string or flag to the child.

use std::path::{Component, Path};
use std::process::{Command, Stdio};

const USAGE: &str = "usage: biggo cloud <source> <destination> (one local file and one s3://, gs:// or az:// object)";
const INVALID: &str = "expected a bucket or container and an object key without credentials, query parameters or relative components";
const FAILURE: &str = "rclone transfer failed; check the configured remote, access and object name";

/// Only a fixed remote name may appear before rclone's colon.
fn remote(path: &str) -> Result<Option<String>, String> {
    let Some((scheme, object)) = path.split_once("://") else {
        return Ok(None);
    };
    let name = match scheme {
        "s3" => "biggo-s3",
        "gs" => "biggo-gcs",
        "az" => "biggo-azure",
        _ => return Err(USAGE.into()),
    };
    let (bucket, key) = object.split_once('/').ok_or(INVALID)?;
    if bucket.is_empty()
        || !bucket.as_bytes()[0].is_ascii_alphanumeric()
        || !bucket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        || key.contains([':', '@', '?', '#', '\\', '%', '*', '[', ']'])
        || key.chars().any(char::is_control)
        || key.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(INVALID.into());
    }
    Ok(Some(format!("{name}:{object}")))
}

fn copy(mut process: Command, uploading: bool, local: &Path, object: &str) -> Result<(), String> {
    process.args([
        "copyto",
        "--ask-password=false",
        "--quiet",
        "--error-on-no-transfer",
    ]);
    if uploading {
        process
            .args([
                "--ignore-existing",
                "--immutable",
                "--no-update-modtime",
                "--",
            ])
            .arg(local)
            .arg(object);
    } else {
        process.arg("--").arg(object).arg(local);
    }
    // Provider diagnostics can include signed URLs and credentials.
    let status = process
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "cannot run rclone; install it on PATH")?;
    match status.code() {
        Some(0) => Ok(()),
        Some(9) if uploading => Err("nothing uploaded; choose a new destination object".into()),
        _ => Err(FAILURE.into()),
    }
}

fn transfer(args: &[&str], rclone: impl Fn() -> Command) -> Result<(), String> {
    let &[source, destination] = args else {
        return Err(USAGE.into());
    };
    let (uploading, local, object) = match (remote(source)?, remote(destination)?) {
        (None, Some(object)) => (true, source, object),
        (Some(object), None) => (false, destination, object),
        _ => return Err(USAGE.into()),
    };
    let path = Path::new(local);
    if local.starts_with('-')
        || local.chars().any(char::is_control)
        || path.file_name().is_none()
        || local.ends_with('/')
        || path.components().any(|part| match part {
            Component::ParentDir => true,
            Component::Normal(name) => name.to_string_lossy().contains(':'),
            _ => false,
        })
    {
        return Err("expected a local file path without flags, remote syntax or '..'".into());
    }
    if uploading {
        if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err("upload source must be a regular local file".into());
        }
        let file = path
            .canonicalize()
            .map_err(|_| "cannot open the upload source")?;
        return copy(rclone(), true, &file, &object);
    }
    if path.try_exists().map_err(|_| "cannot check destination")? {
        return Err("destination already exists; choose a new file".into());
    }
    // `copyto` also copies directories. Reject prefixes before starting a transfer.
    let info = rclone()
        .args([
            "lsjson",
            "--stat",
            "--no-mimetype",
            "--ask-password=false",
            "--",
            &object,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "cannot run rclone; install it on PATH")?;
    if !info.status.success() {
        return Err(FAILURE.into());
    }
    let info: serde_json::Value = serde_json::from_slice(&info.stdout).map_err(|_| FAILURE)?;
    if info["IsDir"] != false {
        return Err("download source must be a single object".into());
    }
    let size = info["Size"]
        .as_u64()
        .ok_or("cannot determine object size")?;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|_| "destination directory must exist")?;
    let mut staging = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = staging
        .prefix(".biggo-")
        .tempdir_in(&parent)
        .map_err(|_| "cannot create staging directory")?;
    let file = temp.path().join("object");
    copy(rclone(), false, &file, &object)?;
    let metadata = file.symlink_metadata().map_err(|_| FAILURE)?;
    if !metadata.is_file() || metadata.len() != size {
        return Err("incomplete download or object size changed".into());
    }
    // Publish only a complete file. A racing creator wins without being overwritten.
    std::fs::hard_link(file, path).map_err(|_| {
        "cannot publish download; choose a new file on a filesystem supporting hard links".into()
    })
}

pub fn command(args: &[&str]) -> Result<(), String> {
    transfer(args, || Command::new("rclone"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_only_named_remotes_and_single_objects() {
        for (scheme, name) in [
            ("az", "biggo-azure"),
            ("gs", "biggo-gcs"),
            ("s3", "biggo-s3"),
        ] {
            assert_eq!(
                remote(&format!("{scheme}://reports/a b/x"))
                    .unwrap()
                    .unwrap(),
                format!("{name}:reports/a b/x")
            );
        }
        for bad in [
            "ftp://files/a",
            "s3://../x",
            "gs://a/f/../x",
            "az://a/f//x",
            "s3://user:pass@host/key",
            "az://a/key?sig=secret",
            "s3://a/",
            "gs://bucket",
        ] {
            let err = remote(bad).unwrap_err();
            assert!(!err.contains("secret"));
        }
        for args in [
            ["--config", "s3://a/b"],
            ["s3://a/b", ":local:x"],
            ["s3://a/b", "gs://x/y"],
            ["x", "y"],
        ] {
            assert!(transfer(&args, || panic!("unexpected invocation")).is_err());
        }
    }

    #[test]
    #[ignore = "requires rclone on PATH"]
    fn roundtrip_through_local_alias() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let config = dir.join("rclone.conf");
        let store = dir.join("store");
        std::fs::write(
            &config,
            format!("[biggo-gcs]\ntype = alias\nremote = {}\n", store.display()),
        )
        .unwrap();
        let child = || {
            let mut child = Command::new("rclone");
            child
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("RCLONE_CONFIG", &config);
            child
        };
        let upload = dir.join("input");
        let download = dir.join("output");
        let remote = "gs://reports/subdir/blob";
        let up = [upload.to_str().unwrap(), remote];
        let down = [remote, download.to_str().unwrap()];
        std::fs::write(&upload, b"one\x00two").unwrap();
        transfer(&up, child).unwrap();
        std::fs::write(&upload, b"other").unwrap();
        assert!(transfer(&up, child).is_err());
        transfer(&down, child).unwrap();
        assert_eq!(std::fs::read(&download).unwrap(), b"one\x00two");
        assert!(transfer(&down, child).is_err());
        for bad in ["gs://reports/subdir", "gs://reports/missing"] {
            let target = dir.join("not-created");
            assert!(transfer(&[bad, target.to_str().unwrap()], child).is_err());
            assert!(!target.exists());
        }
    }
}
