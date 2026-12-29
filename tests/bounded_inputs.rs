//! Input limits for files that the CLI reads before it parses their contents.
#![expect(clippy::expect_used, reason = "a test fails loudly on a fixture error")]

use std::fs;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;

const INPUTS: &[(&[&str], u64)] = &[
    (&["health", "--trend-from"], 1),
    (&["--baseline"], 64),
    (&["health", "--coverage"], 512),
    (&["tests", "select", "--map"], 256),
    (&["mutation", "--from-report"], 128),
];

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a workspace");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write the manifest");
    fs::create_dir(dir.path().join("src")).expect("create the source folder");
    fs::write(dir.path().join("src/lib.rs"), "").expect("write the library");
    dir
}

fn command(root: &Path) -> Command {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find the binary");
    command.current_dir(root).timeout(Duration::from_secs(10));
    command
}

fn assert_refused(root: &Path, args: &[&str], path: &Path, reason: &str) {
    let output = command(root)
        .args(args)
        .arg(path)
        .args(["--format", "json"])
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

/// Unix only: Windows has no FIFO in the file system.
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

/// Unix only: Windows has no `/dev/zero`.
#[cfg(unix)]
#[test]
fn a_device_is_refused() {
    let dir = workspace();
    let root = dir.path();
    let device = Path::new("/dev/zero");
    assert_refused(
        root,
        &["health", "--trend-from"],
        device,
        "not a regular file",
    );

    let snapshots = root.join(".fallow/snapshots");
    fs::create_dir_all(&snapshots).expect("create the snapshot folder");
    std::os::unix::fs::symlink(device, snapshots.join("2026-01-01T00-00-00Z.json"))
        .expect("link the device");
    let result = command(root)
        .args(["health", "--trend", "--format", "json"])
        .assert()
        .success();
    let warning = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(warning.contains("not a regular file"), "{warning}");
}

/// Unix only: the standard library binds a socket file only on Unix.
#[cfg(unix)]
#[test]
fn a_saved_baseline_or_a_link_overrides_a_configured_socket() {
    let dir = workspace();
    let root = dir.path();
    fs::write(root.join("src/unused.rs"), "").expect("write an unused file");
    let files = |extra: &[&str]| {
        command(root)
            .args(["dead-code", "--only-rules", "files", "--format", "json"])
            .args(extra)
            .assert()
    };
    files(&[]).code(1);
    let socket = root.join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind the socket");
    assert_refused(
        root,
        &["dead-code", "--only-rules", "files", "--baseline"],
        &socket,
        "not a regular file",
    );

    let manifest = root.join("Cargo.toml");
    let package = fs::read_to_string(&manifest).expect("read the manifest");
    fs::write(
        manifest,
        format!("{package}\n[workspace.metadata.fallow]\nbaseline = \"socket\"\n"),
    )
    .expect("set the baseline");
    let invalid = files(&[]).code(2);
    let error: Value = serde_json::from_slice(&invalid.get_output().stdout).expect("JSON error");
    assert_eq!(error["code"], "CARGO_FALLOW_INVALID_CONFIG");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|text| text.contains("not a regular file")),
        "{error}"
    );

    files(&["--save-baseline", "base.json"]).success();
    std::os::unix::fs::symlink("base.json", root.join("link.json")).expect("link the baseline");
    for path in ["base.json", "link.json"] {
        let result = files(&["--baseline", path]).success();
        let report: Value =
            serde_json::from_slice(&result.get_output().stdout).expect("JSON report");
        assert_eq!(report["baseline"]["matched"], 1, "{report}");
    }
}
