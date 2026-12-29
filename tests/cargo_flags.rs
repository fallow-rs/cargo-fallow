//! Black-box tests of `--locked`, `--offline` and `--frozen`. Each command
//! that calls `cargo metadata` accepts the three flags.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;

use assert_cmd::Command;

#[path = "support/sh_program.rs"]
mod sh_program;
use sh_program::sh_program;

/// The commands that read the workspace with `cargo metadata`, with the
/// extra arguments that each command needs.
const COMMANDS: &[&[&str]] = &[
    &[],
    &["dead-code"],
    &["architecture"],
    &["health"],
    &["duplication"],
    &["fix", "--dry-run"],
    &["init"],
    &["mutation", "--list"],
];

#[test]
fn each_command_that_reads_the_workspace_accepts_the_cargo_flags() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write the manifest");
    fs::create_dir_all(dir.path().join("src")).expect("create a folder");
    fs::write(dir.path().join("src/lib.rs"), "pub fn f() {}\n").expect("write a file");
    fs::write(
        dir.path().join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write the lock file");
    let run_with = |command: &[&str], flags: &[&str]| {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("the binary exists")
            .current_dir(dir.path())
            .args(command)
            .args(flags)
            .args(["--format", "json", "--quiet"])
            .output()
            .expect("run the binary");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{command:?} {flags:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    // Every command shares the global cargo flags; test each flag once
    // on the default combined run and verify every command accepts the group.
    for flag in ["--locked", "--offline", "--frozen"] {
        run_with(&[], &[flag]);
    }
    for command in &COMMANDS[1..] {
        run_with(command, &["--locked", "--offline", "--frozen"]);
    }
}

/// A `cargo` that writes its arguments to a log file and then runs the real
/// `cargo`.
fn logging_cargo(dir: &std::path::Path) -> std::path::PathBuf {
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    sh_program(
        &dir.join("logging-cargo"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\nexec \"{real}\" \"$@\"\n",
            dir.join("cargo.log").display()
        ),
    )
}

#[test]
fn the_flag_reaches_the_cargo_metadata_call_of_each_command() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write the manifest");
    fs::create_dir_all(dir.path().join("src")).expect("create a folder");
    fs::write(dir.path().join("src/lib.rs"), "pub fn f() {}\n").expect("write a file");
    let tools = tempfile::tempdir().expect("create a temporary directory");
    let cargo = logging_cargo(tools.path());
    for command in [
        &["dead-code"][..],
        &["architecture"],
        &["duplication"],
        &["mutation", "--list"],
    ] {
        let _ = fs::remove_file(tools.path().join("cargo.log"));
        let output = Command::cargo_bin("cargo-fallow")
            .expect("the binary exists")
            .current_dir(dir.path())
            .env("CARGO", &cargo)
            .args(command)
            .args(["--offline", "--format", "json", "--quiet"])
            .output()
            .expect("run the binary");
        assert_eq!(output.status.code(), Some(0), "{command:?}");
        let log = fs::read_to_string(tools.path().join("cargo.log")).expect("read the log");
        assert!(
            log.lines()
                .any(|line| line.starts_with("metadata") && line.contains("--offline")),
            "{command:?}: {log}"
        );
    }
}

/// A long session such as `watch` can run at the same time as `cargo update`.
#[test]
fn a_lock_file_that_another_program_writes_during_the_run_stays() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let lock = dir.path().join("Cargo.lock");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write the manifest");
    fs::create_dir_all(dir.path().join("src")).expect("create a folder");
    fs::write(dir.path().join("src/lib.rs"), "pub fn f() {}\n").expect("write a file");
    fs::write(
        &lock,
        "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("write the lock file");
    let tools = tempfile::tempdir().expect("create a temporary directory");
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let cargo = sh_program(
        &tools.path().join("updating-cargo"),
        &format!(
            "#!/bin/sh\n\"{real}\" \"$@\" || exit\n\
             case \" $* \" in *\" --all-features \"*) echo '# updated' >> \"{}\" ;; esac\n",
            lock.display()
        ),
    );
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .env("CARGO", &cargo)
        .args(["dead-code", "--offline", "--quiet"])
        .output()
        .expect("run the binary");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = fs::read_to_string(&lock).expect("read the lock file");
    assert!(text.ends_with("# updated\n"), "{text}");
}
