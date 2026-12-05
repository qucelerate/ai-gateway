//! The `gateway` command prints a failure as its message on stderr and
//! exits 1, never as Rust's debug form of the error.

use std::process::Command;

#[test]
fn a_failed_command_prints_its_message() {
    let manifest = std::env::temp_dir().join(format!("cli-errors-{}.json", std::process::id()));
    std::fs::write(&manifest, "{}").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gateway"))
        .args(["catalog", "apply", "--organization"])
        .arg(uuid::Uuid::nil().to_string())
        .arg("--file")
        .arg(&manifest)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&manifest);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(!stderr.contains("Error: "), "{stderr}");
    assert!(!stderr.contains("Config("), "{stderr}");
}
