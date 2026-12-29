//! Black-box tests of the two modes of `mutants` that compile nothing and run no
//! test: `--list` and `--inspect <id> --no-build`.
//!
//! Each test puts a `cargo` script first on the `PATH` and in `CARGO`. The script
//! passes `cargo metadata` to the real cargo, and records each other call and
//! fails. So a build, a test run or a new lockfile makes the test fail. The
//! modes can still run `rustc -vV` for the key of the map, and `git` for
//! `--in-diff`. Neither compiles the project.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

#[path = "support/memory_guard.rs"]
mod memory_guard;
use memory_guard::guard_flags;

#[path = "support/sh_program.rs"]
mod sh_program;
use sh_program::sh_program;

/// `check` has a mutant on line 3 that a test executes. `orphan` has a mutant on
/// line 8 that no test executes.
const SOURCE: &str = r"/// Has a test.
pub fn check(a: u8) -> bool {
    a == 1
}

/// Has no test.
pub fn orphan(a: u8) -> bool {
    a == 3
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_works() {
        assert!(super::check(1));
        assert!(!super::check(2));
    }
}
";

const OTHER: &str = "pub fn other(a: u8) -> bool {\n    a > 4\n}\n";

/// One run at a time: a run with a real build has up to two test processes.
static ONE_RUN: Mutex<()> = Mutex::new(());

/// The real cargo of the test run.
fn real_cargo() -> PathBuf {
    std::env::var_os("CARGO").map_or_else(|| PathBuf::from("cargo"), PathBuf::from)
}

/// A workspace with the members `a` and `b`, and a lockfile. `b` has [`SOURCE`].
fn workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
    )
    .expect("write the manifest");
    for (name, source) in [("a", OTHER), ("b", SOURCE)] {
        let folder = dir.path().join(name).join("src");
        fs::create_dir_all(&folder).expect("create the source folder");
        fs::write(
            dir.path().join(name).join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .expect("write a manifest");
        fs::write(folder.join("lib.rs"), source).expect("write a source file");
    }
    let status = Process::new(real_cargo())
        .current_dir(dir.path())
        .args(["generate-lockfile", "--offline"])
        .status()
        .expect("cargo runs");
    assert!(status.success(), "generate the lockfile");
    dir
}

/// A folder with a `cargo` script that allows only `cargo metadata`.
struct FakeCargo {
    dir: TempDir,
    program: PathBuf,
}

impl FakeCargo {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let log = dir.path().join("calls.log");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = metadata ]; then exec '{}' \"$@\"; fi\n\
             echo \"$*\" >> '{}'\nexit 97\n",
            real_cargo().display(),
            log.display()
        );
        let program = sh_program(&dir.path().join("cargo"), &script);
        Self { dir, program }
    }

    /// The calls other than `cargo metadata`.
    fn calls(&self) -> String {
        fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default()
    }
}

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|err| panic!("{err}: {}\n{}", self.stdout, self.stderr))
    }
}

/// Runs `cargo-fallow mutants`. With `fake`, only `cargo metadata` can run.
fn mutants(dir: &Path, fake: Option<&FakeCargo>, flags: &[&str]) -> Output {
    mutants_with(dir, fake, &[], flags)
}

/// Runs `cargo-fallow mutants` with extra environment variables. With `fake`, only
/// `cargo metadata` can run.
fn mutants_with(
    dir: &Path,
    fake: Option<&FakeCargo>,
    env: &[(&str, &str)],
    flags: &[&str],
) -> Output {
    let _one_run = fake
        .is_none()
        .then(|| ONE_RUN.lock().unwrap_or_else(PoisonError::into_inner));
    let mut command = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    command
        .env("MBX_DISABLE", "1")
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a map from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .args(["mutation", "--quiet", "--jobs", "2", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .args(flags)
        .args(guard_flags(flags))
        .timeout(Duration::from_secs(280));
    if let Some(fake) = fake {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut parts = vec![fake.dir.path().to_path_buf()];
        parts.extend(std::env::split_paths(&path));
        command
            .env("PATH", std::env::join_paths(parts).expect("a valid PATH"))
            .env("CARGO", &fake.program);
    }
    command.envs(env.iter().copied());
    let output = command.output().expect("the binary runs");
    Output {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The id of the mutant on `line`, from `--list`.
fn id_on_line(report: &Value, line: u64) -> String {
    report["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .find(|mutant| mutant["line"] == line)
        .and_then(|mutant| mutant["id"].as_str())
        .expect("a mutant on the line")
        .to_owned()
}

#[test]
fn list_gives_the_mutants_of_one_package_without_a_build() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let flags = ["--list", "-p", "b", "--tier", "schema", "--format", "json"];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(fake.calls(), "", "the list ran cargo");
    let report = run.json();
    assert_eq!(report["kind"], "mutation", "{report}");
    assert_eq!(report["language"], "rust", "{report}");
    assert_eq!(report["package"], "b", "{report}");
    assert_eq!(report["total_issues"], 0, "{report}");
    let gate = &report["gate_outcomes"]["surviving-mutants"];
    assert_eq!(gate["status"], "skipped", "{report}");
    assert_eq!(report["selection"]["map"], "none", "{report}");
    let rows = report["mutants"].as_array().expect("the mutants");
    let lines: Vec<&Value> = rows.iter().map(|row| &row["line"]).collect();
    assert_eq!(lines, [3, 8], "{report}");
    for row in rows {
        assert_eq!(row["status"], "pending", "{report}");
        assert_eq!(row["file"], "b/src/lib.rs", "{report}");
        assert_eq!(row["tier"], "schema", "{report}");
    }
    assert_eq!(report["summary"]["pending"], 2, "{report}");

    // The other member has its own mutants.
    let other = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "--package", "a", "--format", "json"],
    );
    assert_eq!(other.code, Some(0), "{}", other.stderr);
    let other = other.json();
    assert_eq!(other["package"], "a", "{other}");
    let other_rows = other["mutants"].as_array().expect("the mutants");
    assert!(!other_rows.is_empty(), "{other}");
    assert!(
        other_rows.iter().all(|row| row["file"] == "a/src/lib.rs"),
        "{other}"
    );
    assert_eq!(fake.calls(), "", "the list ran cargo");
}

#[test]
fn list_needs_a_package_in_a_workspace_with_more_than_one_package() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let run = mutants(dir.path(), Some(&fake), &["--list", "--format", "json"]);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    let error = run.json();
    assert_eq!(error["code"], "CARGO_FALLOW_INVALID_ARGUMENT", "{error}");
    assert_eq!(fake.calls(), "", "the list ran cargo");
}

#[test]
fn list_keeps_only_the_files_of_the_file_filter() {
    let dir = workspace();
    let lib = dir.path().join("b/src/lib.rs");
    fs::write(&lib, format!("{SOURCE}\npub mod extra;\n")).expect("add a module");
    fs::write(dir.path().join("b/src/extra.rs"), OTHER).expect("write the module");
    let fake = FakeCargo::new();
    let all = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--format", "json"],
    );
    let all = all.json();
    let files: Vec<&Value> = all["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .map(|row| &row["file"])
        .collect();
    assert!(files.contains(&&Value::from("b/src/extra.rs")), "{all}");
    assert!(files.contains(&&Value::from("b/src/lib.rs")), "{all}");

    let flags = [
        "--list",
        "-p",
        "b",
        "--file",
        "b/src/extra.rs",
        "--format",
        "json",
    ];
    let only = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(only.code, Some(0), "{}", only.stderr);
    let only = only.json();
    let rows = only["mutants"].as_array().expect("the mutants");
    assert!(!rows.is_empty(), "{only}");
    assert!(
        rows.iter().all(|row| row["file"] == "b/src/extra.rs"),
        "{only}"
    );

    // A path of another package matches no file of this package.
    let flags = [
        "--list",
        "-p",
        "b",
        "--file",
        "a/src/lib.rs",
        "--format",
        "json",
    ];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
    assert_eq!(fake.calls(), "", "the list ran cargo");
}

#[test]
fn inspect_without_a_build_reads_the_map_of_a_single_package() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write the manifest");
    fs::create_dir_all(dir.path().join("src")).expect("create the source folder");
    fs::write(dir.path().join("src/lib.rs"), SOURCE).expect("write the source");
    let status = Process::new(real_cargo())
        .current_dir(dir.path())
        .args(["generate-lockfile", "--offline"])
        .status()
        .expect("cargo runs");
    assert!(status.success(), "generate the lockfile");
    let fake = FakeCargo::new();
    let listed = mutants(dir.path(), Some(&fake), &["--list", "--format", "json"]);
    assert_eq!(listed.code, Some(0), "{}", listed.stderr);
    let id = id_on_line(&listed.json(), 3);

    let built = mutants(dir.path(), None, &["--inspect", &id, "--format", "json"]);
    assert_eq!(built.code, Some(0), "{}", built.stderr);
    assert_eq!(built.json()["coverage"]["map"], "built");

    let flags = ["--inspect", &id, "--no-build", "--format", "json"];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    assert_eq!(report["coverage"]["map"], "cached", "{report}");
    assert_eq!(report["coverage"]["state"], "covered", "{report}");
    assert_eq!(fake.calls(), "", "the inspect ran cargo");
}

#[test]
fn inspect_without_a_build_and_without_a_map_exits_2_with_its_own_code() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let listed = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--format", "json"],
    );
    let id = id_on_line(&listed.json(), 3);
    let flags = [
        "--inspect",
        &id,
        "--no-build",
        "-p",
        "b",
        "--format",
        "json",
    ];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    let error = run.json();
    assert_eq!(error["code"], "CARGO_FALLOW_NO_CACHED_MAP", "{error}");
    let help = error["help"].as_str().expect("a help text");
    assert!(
        help.contains("`cargo fallow mutation --package b "),
        "{help}"
    );
    assert!(help.contains(&format!(" --inspect {id}`")), "{help}");
    assert_eq!(fake.calls(), "", "the inspect ran cargo");

    // The human form gives the same error on stderr.
    let human = mutants(
        dir.path(),
        Some(&fake),
        &["--inspect", &id, "--no-build", "-p", "b"],
    );
    assert_eq!(human.code, Some(2), "{}", human.stderr);
    assert!(
        human.stderr.contains("the cache has no coverage map"),
        "{}",
        human.stderr
    );
}

#[test]
fn inspect_without_a_build_names_a_missing_lockfile() {
    let dir = workspace();
    fs::remove_file(dir.path().join("Cargo.lock")).expect("remove the lockfile");
    let fake = FakeCargo::new();
    let listed = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--format", "json"],
    );
    let id = id_on_line(&listed.json(), 3);
    let flags = ["--inspect", &id, "--no-build", "--format", "json"];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    let error = run.json();
    assert_eq!(error["code"], "CARGO_FALLOW_NO_CACHED_MAP", "{error}");
    let help = error["help"].as_str().expect("a help text");
    assert!(help.contains("cargo generate-lockfile"), "{help}");
    assert_eq!(fake.calls(), "", "the inspect ran cargo");
}

#[test]
fn inspect_without_a_build_reads_the_map_of_an_earlier_inspect() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let listed = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--format", "json"],
    );
    let listed = listed.json();
    let covered = id_on_line(&listed, 3);
    let uncovered = id_on_line(&listed, 8);

    // A plain inspect builds the map with the real cargo and keeps it.
    let built = mutants(
        dir.path(),
        None,
        &["--inspect", &covered, "-p", "b", "--format", "json"],
    );
    assert_eq!(built.code, Some(0), "{}", built.stderr);
    assert_eq!(built.json()["coverage"]["map"], "built");

    let flags = [
        "--inspect",
        &covered,
        "--no-build",
        "-p",
        "b",
        "--format",
        "json",
    ];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    assert_eq!(report["kind"], "mutation-inspect", "{report}");
    assert_eq!(report["package"], "b", "{report}");
    assert_eq!(report["mutant"]["file"], "b/src/lib.rs", "{report}");
    assert_eq!(report["coverage"]["map"], "cached", "{report}");
    assert_eq!(report["coverage"]["state"], "covered", "{report}");
    let tests = report["coverage"]["tests"].as_array().expect("the tests");
    assert!(
        tests.iter().any(|test| test
            .as_str()
            .is_some_and(|name| name.ends_with("check_works"))),
        "{report}"
    );

    // A mutant that no test executes, without the package flag.
    let flags = ["--inspect", &uncovered, "--no-build", "--format", "json"];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.json()["coverage"]["state"], "not_covered");

    // The list now says that the cache has a map.
    let listed = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--format", "json"],
    );
    let listed = listed.json();
    assert_eq!(listed["selection"]["map"], "cached", "{listed}");
    assert!(
        listed["selection"]["tests_mapped"].as_u64() >= Some(1),
        "{listed}"
    );
    assert_eq!(fake.calls(), "", "a mode without a build ran cargo");

    assert_settings_change_the_key(dir.path(), &fake);

    // A change of the source makes the map stale, so the mode stops.
    let path = dir.path().join("b/src/lib.rs");
    fs::write(&path, SOURCE.replace("a == 3", "a == 4")).expect("change the source");
    let flags = [
        "--inspect",
        &covered,
        "--no-build",
        "-p",
        "b",
        "--format",
        "json",
    ];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_NO_CACHED_MAP");
}

/// A build setting is a part of the key, so the map of another setting does not count.
/// The run replaces the job count, so that variable changes nothing.
fn assert_settings_change_the_key(dir: &Path, fake: &FakeCargo) {
    let home = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        home.path().join("config.toml"),
        "[profile.test]\noverflow-checks = false\n",
    )
    .expect("write the config of the Cargo home");
    let home = home.path().to_str().expect("a UTF-8 path");
    for (name, value, map) in [
        ("CARGO_BUILD_JOBS", "3", "cached"),
        ("CARGO_PROFILE_TEST_OPT_LEVEL", "1", "none"),
        ("CARGO_HOME", home, "none"),
    ] {
        let list = ["--list", "-p", "b", "--format", "json"];
        let run = mutants_with(dir, Some(fake), &[(name, value)], &list);
        assert_eq!(run.code, Some(0), "{name}: {}", run.stderr);
        assert_eq!(run.json()["selection"]["map"], map, "{name}");
    }
}

/// The planned tier is the tier of a run, so `--no-schema` leaves no schema mutant.
#[test]
fn list_with_no_schema_gives_each_mutant_the_rebuild_tier() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let list = |flags: &[&str]| {
        let base = ["--list", "-p", "b", "--no-cache", "--format", "json"];
        let run = mutants(dir.path(), Some(&fake), &[&base, flags].concat());
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        run.json()
    };
    for (tier, planned) in [
        ("all", "schema"),
        ("schema", "schema"),
        ("rebuild", "rebuild"),
    ] {
        let with_schema = list(&["--tier", tier]);
        let no_schema = list(&["--tier", tier, "--no-schema"]);
        let mut ids = Vec::new();
        for (report, expected) in [(&with_schema, planned), (&no_schema, "rebuild")] {
            let rows = report["mutants"].as_array().expect("the mutants");
            assert!(!rows.is_empty(), "{tier}: {report}");
            assert!(
                rows.iter().all(|row| row["tier"] == expected),
                "{tier}: {report}"
            );
            for name in ["schema", "rebuild"] {
                let count = if name == expected { rows.len() } else { 0 };
                assert_eq!(report[name]["candidates"], count, "{tier}: {report}");
            }
            let mut found: Vec<String> = rows.iter().map(|row| row["id"].to_string()).collect();
            found.sort_unstable();
            ids.push(found);
        }
        assert_eq!(ids[0], ids[1], "{tier}: `--no-schema` changed the mutants");
    }
}

#[test]
fn list_excludes_the_named_mutant_and_rejects_a_bad_id() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let base = mutants(
        dir.path(),
        Some(&fake),
        &["--list", "-p", "b", "--tier", "schema", "--format", "json"],
    );
    assert_eq!(base.code, Some(0), "{}", base.stderr);
    let base = base.json();
    let target = id_on_line(&base, 8);
    let upper = target.to_ascii_uppercase();

    let flags = [
        "--list",
        "-p",
        "b",
        "--tier",
        "schema",
        "--exclude",
        &upper,
        "--exclude",
        "ffffffffffffffff",
        "--format",
        "json",
    ];
    let run = mutants(dir.path(), Some(&fake), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    assert_eq!(report["summary"]["pending"], 1, "{report}");
    assert_eq!(report["summary"]["excluded"], 1, "{report}");
    let rows = report["mutants"].as_array().expect("the mutants");
    assert_eq!(rows[0]["status"], "pending", "{report}");
    assert_eq!(rows[1]["id"], target, "{report}");
    assert_eq!(rows[1]["status"], "excluded", "{report}");
    assert!(rows[1]["reason"].is_string(), "{report}");
    assert_eq!(rows[1]["actions"], Value::Array(Vec::new()), "{report}");

    let bad = mutants(
        dir.path(),
        Some(&fake),
        &[
            "--list",
            "-p",
            "b",
            "--exclude",
            "not-an-id",
            "--format",
            "json",
        ],
    );
    assert_eq!(bad.code, Some(2), "{}", bad.stderr);
    assert_eq!(bad.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");

    let conflict = mutants(
        dir.path(),
        Some(&fake),
        &[
            "--inspect",
            &target,
            "--exclude",
            &target,
            "--format",
            "json",
        ],
    );
    assert_eq!(conflict.code, Some(2), "{}", conflict.stderr);
    assert_eq!(conflict.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
    assert_eq!(fake.calls(), "", "list or argument check ran cargo");
}

/// The variable that sets the temporary folder of the system.
const TEMP_VARIABLE: &str = if cfg!(windows) { "TMP" } else { "TMPDIR" };

/// The copy of the workspace holds each folder of it, so also a work folder.
#[test]
fn a_work_folder_in_the_workspace_is_refused() {
    let dir = workspace();
    let fake = FakeCargo::new();
    let list = ["--list", "-p", "b", "--format", "json"];
    let id = id_on_line(&mutants(dir.path(), Some(&fake), &list).json(), 3);
    let inspect = ["--inspect", &id, "--no-build", "--format", "json"];
    let work = dir.path().join("work");
    let work_dir = ["--work-dir", work.to_str().expect("a UTF-8 path")];
    for flags in [&list[..], &inspect[..]] {
        let run = mutants(dir.path(), Some(&fake), &[flags, &work_dir].concat());
        assert_eq!(run.code, Some(2), "{}", run.stderr);
        assert_eq!(run.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
        assert!(!work.exists(), "the refused run made the folder");
    }

    // The temporary folder of the system gets the same check.
    let root = dir.path().to_str().expect("a UTF-8 path");
    let run = mutants_with(dir.path(), Some(&fake), &[(TEMP_VARIABLE, root)], &list);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");

    // An empty TMPDIR resolves to the current folder. Windows ignores an empty
    // variable.
    #[cfg(unix)]
    {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("the binary exists")
            .current_dir(dir.path())
            .env("MBX_DISABLE", "1")
            .env("TMPDIR", "")
            .env("CARGO", &fake.program)
            .args(["mutation", "--quiet", "--jobs", "2"])
            .args(list)
            .output()
            .expect("the binary runs");
        assert_eq!(output.status.code(), Some(2));
        let json: Value = serde_json::from_slice(&output.stdout).expect("JSON error");
        assert_eq!(json["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
    }

    // The copy leaves out the target folder, so a folder below it is valid.
    let below = dir.path().join("target/work");
    let work_dir = ["--work-dir", below.to_str().expect("a UTF-8 path")];
    let run = mutants(dir.path(), Some(&fake), &[&list[..], &work_dir].concat());
    assert_eq!(run.code, Some(0), "{}", run.stderr);
}
