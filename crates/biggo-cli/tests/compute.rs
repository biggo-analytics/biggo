//! An ordinary build tests the CPU path. CI also verifies actual dispatch
//! through a software Vulkan device, including a final incomplete workgroup.
use std::process::Command;

#[test]
fn mixed_compute_matches_the_cpu_including_sign_carry_and_overflow() {
    let driver = std::env::var("BIGGO_TEST_GPU").ok();
    let dir = tempfile::tempdir().unwrap();
    let mut csv = String::from("n,m\n");
    for i in 0..515_i64 {
        let n = match i % 4 {
            0 => i64::MAX - i,
            1 => i64::MIN + i,
            2 => -i * 4_294_967_297,
            _ => i * 4_294_967_297,
        };
        csv.push_str(&format!("{n},{}\n", i - 256));
    }
    std::fs::write(dir.path().join("data.csv"), csv).unwrap();
    let run = |device: &str, action: &str, query: &str| {
        Command::new(env!("CARGO_BIN_EXE_biggo"))
            .env("BIGGO_GPU", device)
            .current_dir(dir.path())
            .args([action, "--threads", "1", "-e", query])
            .output()
            .unwrap()
    };
    let common = r#"let t = read_csv<{ n:int, m:int }>("data.csv")"#;
    for body in [
        "t |> where((n < m or m >= 31) and n != 0 and m <= 33) |> write_csv(\"-\")",
        "t |> where(m in [-255, 5, 10, 11, 13, 33, 144, 80, 99, 84]) |> write_csv(\"-\")",
        "t |> where(n > 4294967296 or n == m) |> write_csv(\"-\")",
        "t |> agg(t = sum(n), a = mean(n), l = min(n), h = max(n)) |> print()",
        "t |> where(n > 0) |> agg(t = sum(n)) |> print()",
    ] {
        let code = format!("{common}\n{body}");
        let cpu = run("off", "run", &code);
        if body.contains("where(n > 0)") {
            assert_eq!(cpu.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&cpu.stderr).contains("overflow"));
        } else {
            assert!(
                cpu.status.success(),
                "{}",
                String::from_utf8_lossy(&cpu.stderr)
            );
            assert!(!cpu.stdout.is_empty());
        }
        let other = run(driver.as_deref().unwrap_or("auto"), "run", &code);
        assert_eq!(other.status.code(), cpu.status.code(), "{body}");
        assert_eq!(other.stdout, cpu.stdout, "{body}");
        assert_eq!(other.stderr, cpu.stderr, "{body}");
        if let Some(device) = &driver
            && cpu.status.success()
        {
            let profile = run(device, "profile", &code);
            let output = String::from_utf8_lossy(&profile.stdout);
            assert!(
                profile.status.success()
                    && output.contains("dispatches")
                    && !output.contains(", 0 dispatches"),
                "{body}: {output} {}",
                String::from_utf8_lossy(&profile.stderr)
            );
        }
    }
}
