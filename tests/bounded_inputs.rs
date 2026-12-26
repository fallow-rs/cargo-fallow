//! Input limits for files that the CLI reads before it parses their contents.
#![expect(clippy::expect_used, reason = "a test fails loudly on a fixture error")]

use std::fs;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;

const INPUTS: &[(&[&str], u64)] = &[
    (&["check", "--trend-from"], 1),
    (&["check", "--baseline"], 64),
    (&["complexity", "--coverage"], 512),
    (&["tests", "select", "--map"], 256),
    (&["mutants", "--from-report"], 128),
];

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a workspace");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\npath = \"lib.rs\"\n",
    )
    .expect("write the manifest");
    fs::write(dir.path().join("lib.rs"), "").expect("write the library");
    dir
}

fn assert_refused(root: &Path, args: &[&str], path: &Path, reason: &str) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .current_dir(root)
        .args(args)
        .arg(path)
        .args(["--format", "json"])
        .timeout(Duration::from_secs(10))
        .output()
        .expect("run the command");
    assert_eq!(output.status.code(), Some(2), "{args:?} {output:?}");
    let error: Value = serde_json::from_slice(&output.stdout).expect("a JSON error");
    assert_eq!(error["code"], "CARGO_FALLOW_INVALID_ARGUMENT", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|s| s.contains(reason)),
        "{args:?} {error}"
    );
}

#[test]
fn each_loader_refuses_one_byte_over_its_limit() {
    let dir = workspace();
    let path = dir.path().join("input");
    for &(args, mib) in INPUTS {
        let limit = mib * 1024 * 1024;
        fs::File::create(&path)
            .expect("create the file")
            .set_len(limit + 1)
            .expect("set the length");
        assert_refused(
            dir.path(),
            args,
            &path,
            &format!("larger than {limit} bytes"),
        );
    }
}

#[cfg(unix)]
#[test]
fn a_fifo_stops_each_loader_at_once() {
    let dir = workspace();
    let path = dir.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo")
            .success()
    );
    for &(args, _) in INPUTS {
        assert_refused(dir.path(), args, &path, "not a regular file");
    }
}
