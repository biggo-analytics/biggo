//! Local checks only. Do not print credentials or read remote configuration files.
use std::process::{Command, Stdio};

pub fn run() -> u8 {
    let mut failed = false;
    println!(
        "biggo {} ({} {})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if let Ok(threads) = std::thread::available_parallelism() {
        println!("available threads: {threads}");
    }
    for (key, minimum) in [("BIGGO_MEMORY_LIMIT", 1), ("RAYON_NUM_THREADS", 0)] {
        match std::env::var_os(key) {
            None => println!("{key}: default"),
            Some(value) => match value.to_str().and_then(|s| s.parse::<usize>().ok()) {
                Some(n) if n >= minimum => println!("{key}: {n}"),
                _ => {
                    eprintln!(
                        "BG1001 invalid {key}. Set an integer of at least {minimum} or unset it."
                    );
                    failed = true;
                }
            },
        }
    }
    for flag in ["BIGGO_SQLITE_PUSHDOWN", "BIGGO_POSTGRES_PUSHDOWN"] {
        let enabled = std::env::var_os(flag).is_some_and(|v| v == "1");
        println!("{flag}: {enabled}");
    }
    match tempfile::tempfile() {
        Ok(_) => println!("temporary file: writable"),
        Err(err) => {
            eprintln!(
                "BG1002 cannot create a temporary file ({err}). Select a writable temporary directory."
            );
            failed = true;
        }
    }
    if std::env::var_os("BIGGO_GPU")
        .is_some_and(|mode| !matches!(mode.to_str(), Some("off" | "auto" | "on" | "software")))
    {
        eprintln!("BG1001 invalid BIGGO_GPU. Use off, auto, on, or software.");
        failed = true;
    }
    println!("GPU: {}", biggo_exec::gpu::description(true));
    let cloud = Command::new("rclone")
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    println!(
        "rclone (optional): {}",
        if cloud {
            "available"
        } else {
            "unavailable, install for cloud transfers"
        }
    );
    u8::from(failed)
}
