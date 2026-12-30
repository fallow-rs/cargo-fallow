//! Black-box tests of the verdict of a mutant: real cargo, rustc and nextest.
//!
//! Each fixture has a test that a broken engine reads wrong.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

#[path = "support/memory_guard.rs"]
mod memory_guard;
use memory_guard::guard_flags;

/// The time limit of one run of the binary.
const RUN_TIMEOUT: Duration = Duration::from_secs(280);

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n";

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().expect("a file has a parent")).expect("create the parent");
        fs::write(path, text).expect("write a file");
    }
}

struct Run {
    report: Value,
    stdout: String,
    stderr: String,
    code: Option<i32>,
    _source: TempDir,
    _work: TempDir,
}

impl Run {
    /// The mutants of the report. A run with no report fails with its exit code
    /// and its stderr, so the cause of the failure shows in the test output.
    fn mutants(&self) -> &Vec<Value> {
        self.report["mutants"].as_array().unwrap_or_else(|| {
            panic!(
                "the run gave no report with mutants. Exit code: {:?}. No exit code \
                 means that a signal stopped the run, for example the {}-second timeout.\n\
                 stdout: {}\nstderr: {}",
                self.code,
                RUN_TIMEOUT.as_secs(),
                self.stdout,
                self.stderr
            )
        })
    }

    /// The status of each mutant, sorted.
    fn statuses(&self) -> Vec<String> {
        let mut statuses: Vec<String> = self
            .mutants()
            .iter()
            .map(|mutant| mutant["status"].as_str().expect("a status").to_owned())
            .collect();
        statuses.sort();
        statuses
    }

    fn assert_all(&self, status: &str) {
        assert!(!self.mutants().is_empty(), "{}", self.report);
        assert!(
            self.mutants().iter().all(|m| m["status"] == status),
            "{}\n{}",
            self.report["mutants"],
            self.stderr
        );
    }
}

/// One run at a time: each run has up to two test processes.
static ONE_RUN: Mutex<()> = Mutex::new(());

/// Runs the command in `folder` of a new tree that has `files`.
fn run_in(folder: &str, files: &[(&str, &str)], flags: &[&str]) -> Run {
    run_in_with_env(folder, files, flags, &[])
}

/// Runs the command in `folder` of a new tree that has `files`, with extra
/// environment variables.
fn run_in_with_env(
    folder: &str,
    files: &[(&str, &str)],
    flags: &[&str],
    envs: &[(&str, &str)],
) -> Run {
    let _one_run = ONE_RUN.lock().unwrap_or_else(PoisonError::into_inner);
    let source = tempfile::tempdir().expect("create a temporary directory");
    let work = tempfile::tempdir().expect("create a temporary directory");
    write_files(source.path(), files);
    let mut cmd = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    cmd.env("MBX_DISABLE", "1")
        // An outer nextest run names its own profile, and a fixture has no such profile.
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a map from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(source.path().join(folder))
        .args([
            "mutation",
            "--report-only",
            "--no-cache",
            "--format",
            "json",
            "--work-dir",
        ])
        .arg(work.path().join("run"))
        .args(flags)
        .args(guard_flags(flags))
        .timeout(RUN_TIMEOUT);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let output = cmd.output().expect("the binary runs");
    Run {
        report: serde_json::from_slice(&output.stdout).unwrap_or(Value::Null),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
        _source: source,
        _work: work,
    }
}

/// Runs the command on a crate with the manifest of one package.
fn run(files: &[(&str, &str)], flags: &[&str]) -> Run {
    run_with_env(files, flags, &[])
}

/// Runs the command on a crate with the manifest of one package and extra
/// environment variables.
fn run_with_env(files: &[(&str, &str)], flags: &[&str], envs: &[(&str, &str)]) -> Run {
    let mut all = vec![("Cargo.toml", MANIFEST)];
    all.extend_from_slice(files);
    run_in_with_env(".", &all, flags, envs)
}

/// Runs a crate whose tests need a switch that allocates nothing and reads no
/// environment variable. The switch on Windows does both, so the run there uses
/// `--no-schema`, as `docs/mutation-testing.md` says.
fn run_switched(files: &[(&str, &str)], flags: &[&str]) -> Run {
    let mut all = flags.to_vec();
    if cfg!(windows) {
        all.push("--no-schema");
    }
    run(files, &all)
}

/// A switch that allocates fails a test that counts allocations.
#[test]
fn a_test_that_counts_allocations_kills_no_schema_mutant() {
    let lib = r"
pub fn fast(a: u8) -> u8 {
    let mut n = 0;
    if a > 10 { n = 1; }
    if a != 5 { n += 1; }
    n
}
#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    struct C;
    unsafe impl GlobalAlloc for C {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            COUNT.fetch_add(1, Ordering::SeqCst);
            unsafe { System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            unsafe { System.dealloc(p, l) }
        }
    }
    #[global_allocator]
    static A: C = C;
    #[test]
    fn fast_does_not_allocate() {
        let before = COUNT.load(Ordering::SeqCst);
        let _ = super::fast(5);
        assert_eq!(COUNT.load(Ordering::SeqCst), before);
    }
}
";
    let run = run_switched(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "--no-retry",
            "-j",
            "1",
        ],
    );
    run.assert_all("survived");
}

/// A site in a global allocator runs while the switch reads its value. A switch
/// that allocates in that read hangs each test.
#[test]
fn a_site_in_a_global_allocator_does_not_hang_the_tests() {
    let lib = r"
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
pub struct Counting;
pub static BIG: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.size() > 4096 {
            BIG.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;
pub fn no_test_asserts_this(a: u8) -> bool {
    a == 1
}
#[test]
fn big_counts() {
    let _ = no_test_asserts_this(1);
    let before = BIG.load(Ordering::Relaxed);
    let _v = vec![0u8; 8192];
    assert!(BIG.load(Ordering::Relaxed) > before);
}
";
    let run = run_switched(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "--no-retry",
            "--timeout",
            "20",
            "-j",
            "1",
        ],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        !run.statuses().iter().any(|status| status == "timeout"),
        "{}",
        run.report["mutants"]
    );
    let of = |replacement: &str| {
        run.mutants()
            .iter()
            .find(|mutant| mutant["replacement"] == replacement)
            .map(|mutant| mutant["status"].clone())
    };
    assert_eq!(of("!=").expect("the mutant of `a == 1`"), "survived");
}

/// A child process with an empty environment still selects the mutant.
#[test]
fn a_child_with_an_empty_environment_runs_the_mutant() {
    let main = r#"
fn main() {
    let a: u8 = std::env::args().nth(1).unwrap().parse().unwrap();
    if a == 1 { println!("one"); } else { println!("other"); }
}
"#;
    let test = r#"
use std::process::Command;
#[test]
fn prints() {
    let o = Command::new(env!("CARGO_BIN_EXE_fixture")).arg("1").env_clear().output().unwrap();
    assert_eq!(o.stdout, b"one\n");
}
"#;
    let files = [("src/main.rs", main), ("tests/cli.rs", test)];
    run_switched(&files, &["--tier", "schema", "--no-selection", "-j", "1"]).assert_all("killed");
}

/// A parallel test that steals a default-name profile does not hide the binary test.
#[test]
fn a_parallel_child_with_an_empty_environment_runs_the_mutant() {
    let main = r#"
fn main() {
    let a: u8 = std::env::args().nth(1).unwrap().parse().unwrap();
    if a == 1 { println!("one"); } else { println!("other"); }
}
"#;
    let test = r#"
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

fn has_default_profile() -> bool {
    fs::read_dir(".")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("default") && name.ends_with(".profraw")
        })
}

#[test]
fn prints() {
    let o = Command::new(env!("CARGO_BIN_EXE_fixture"))
        .arg("1")
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(o.stdout, b"one\n");
    if std::env::var_os("LLVM_PROFILE_FILE").is_some() && !Path::new("parallel_done").exists() {
        fs::write("wrote_profile", b"").unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if Path::new("parallel_done").exists() && !has_default_profile() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn other() {
    if std::env::var_os("LLVM_PROFILE_FILE").is_some() && !Path::new("parallel_done").exists() {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) && !Path::new("wrote_profile").exists() {
            thread::sleep(Duration::from_millis(20));
        }
        fs::write("parallel_done", b"").unwrap();
    }
    assert_eq!(1 + 1, 2);
}
"#;
    let files = [("src/main.rs", main), ("tests/cli.rs", test)];
    let got = run_switched(&files, &["--tier", "schema", "-j", "2"]);
    got.assert_all("killed");
    assert_eq!(got.report["selection"]["tests_mapped"], 1, "{}", got.report);
    assert_eq!(
        got.report["selection"]["tests_unmapped"],
        serde_json::json!(["fixture::cli$prints"]),
        "{}",
        got.report
    );
}

/// A test that removes each environment variable still runs the mutant.
#[test]
fn a_test_that_clears_the_environment_runs_the_mutant() {
    let lib = r"
pub fn f(a: u8) -> bool {
    a == 1
}
#[test]
fn isolated_env() {
    #[allow(unused_unsafe)]
    for (k, _) in std::env::vars() { unsafe { std::env::remove_var(k) } }
    assert!(f(1));
    assert!(!f(2));
}
";
    let run = run_switched(
        &[("src/lib.rs", lib)],
        &["--tier", "schema", "--no-selection", "-j", "1"],
    );
    run.assert_all("killed");
}

/// `forbid` of a lint must not stop the doctests of the schema build.
#[test]
fn a_forbidden_lint_does_not_stop_the_doctests_of_the_schema() {
    let lib = r"#![forbid(unused_parens)]
/// ```
/// assert!(fixture::f(1));
/// assert!(!fixture::f(2));
/// ```
pub fn f(a: u8) -> bool {
    a == 1
}
#[test]
fn other() {}
";
    let run = run(
        &[("src/lib.rs", lib)],
        &["--tier", "schema", "--no-selection", "-j", "1"],
    );
    run.assert_all("killed");
}

/// A shebang line stays the first line of the schema build.
#[test]
fn a_root_file_with_a_shebang_compiles_as_a_schema() {
    let main = r"#!/usr/bin/env run-cargo-script
fn f(a: u8) -> bool {
    a == 1
}
fn main() { println!(); }
#[test]
fn t() { assert!(f(1)); assert!(!f(2)); }
";
    let run = run(
        &[("src/main.rs", main)],
        &["--tier", "schema", "--no-selection", "-j", "1"],
    );
    assert_eq!(run.report["schema"]["status"], "compiled", "{}", run.report);
    run.assert_all("killed");
}

/// rustc accepts a file with a byte order mark, so the file has mutants.
#[test]
fn a_file_with_a_byte_order_mark_has_mutants() {
    let lib = "\u{feff}pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn t() { assert!(f(1)); assert!(!f(2)); }\n";
    let run = run(
        &[("src/lib.rs", lib)],
        &["--tier", "schema", "--no-selection", "-j", "1"],
    );
    assert_eq!(
        run.report["gaps"]["files_skipped"],
        Value::Array(Vec::new())
    );
    run.assert_all("killed");
}

const DENY_WARNINGS: &str = r"#![deny(warnings)]
pub fn f(a: u8) -> u8 {
    let b = a;
    b.wrapping_add(1)
}
#[test]
fn t() { assert_eq!(f(1), 2); }
";

/// A `rustflags` key under `[target]` takes the place of `build.rustflags`, so
/// the lint cap must reach the compiler in another way.
#[test]
fn the_lint_cap_reaches_the_compiler_with_target_rustflags() {
    let config = "[target.'cfg(all())']\nrustflags = [\"--cfg\", \"myflag\"]\n";
    let run = run(
        &[
            ("src/lib.rs", DENY_WARNINGS),
            (".cargo/config.toml", config),
        ],
        &["--tier", "rebuild", "--no-selection", "-j", "1"],
    );
    let returns: Vec<&Value> = run
        .mutants()
        .iter()
        .filter(|mutant| mutant["operator"] == "return-value")
        .collect();
    assert!(!returns.is_empty(), "{}", run.report);
    assert!(
        returns.iter().all(|mutant| mutant["status"] == "killed"),
        "{}",
        run.report["mutants"]
    );
}

/// A test that fails with no mutant says nothing about a test with the same name
/// in another binary.
#[test]
fn a_known_failure_does_not_hide_a_test_with_the_same_name() {
    let run = run(
        &[
            ("src/lib.rs", "pub fn f(a: u8) -> bool {\n    a == 1\n}\n"),
            (
                "tests/a.rs",
                "#[test]\nfn check() { panic!(\"fails with no mutant\"); }\n",
            ),
            (
                "tests/b.rs",
                "#[test]\nfn check() { assert!(fixture::f(1)); assert!(!fixture::f(2)); }\n",
            ),
        ],
        &["--tier", "schema", "-j", "1"],
    );
    run.assert_all("killed");
    assert_eq!(run.mutants()[0]["killed_by"], "fixture::b check");
}

#[test]
fn a_survivor_retries_only_nextest_but_a_doctest_kill_gets_confirmation() {
    let lib = r"
/// ```
/// assert!(fixture::checked(1));
/// ```
pub fn checked(x: u8) -> bool { x == 1 }
pub fn unchecked(x: u8) -> bool { x == 2 }
#[test]
fn exercise_both() {
    let _ = checked(1);
    let _ = unchecked(2);
}
";
    for jobs in ["1", "2"] {
        let run = run(&[("src/lib.rs", lib)], &["--tier", "schema", "-j", jobs]);
        let [killed, survivor] = run.mutants().as_slice() else {
            panic!("expected both mutants: {}", run.report);
        };
        assert_eq!(killed["status"], "killed", "{killed}");
        assert_eq!(killed["doctests_run"], 2, "{killed}");
        assert_eq!(survivor["status"], "survived", "{survivor}");
        assert!(survivor["reason"].is_null(), "{survivor}");
        assert_eq!(survivor["retried"], true, "{survivor}");
        assert_eq!(survivor["tests_run"], 2, "{survivor}");
        assert_eq!(survivor["doctests_run"], 1, "{survivor}");
        assert_eq!(run.report["selection"]["doctests_run"], 3, "{}", run.report);
    }
}

/// A doctest name has no line number, so the count of failures tells two doctests
/// of one item apart.
#[test]
fn a_known_doctest_failure_does_not_hide_a_new_failure_of_the_same_item() {
    let lib = r#"
/// ```
/// panic!("fails with no mutant");
/// ```
///
/// ```
/// assert!(fixture::f(1));
/// assert!(!fixture::f(2));
/// ```
pub fn f(a: u8) -> bool {
    a == 1
}
#[test]
fn other() {}
"#;
    let run = run(
        &[("src/lib.rs", lib)],
        &["--tier", "schema", "--no-selection", "-j", "1"],
    );
    run.assert_all("killed");
}

/// The nextest config of the project can end a test. No assert failed, so the
/// status says that the test did not end.
#[test]
fn a_test_that_the_nextest_config_ends_is_a_timeout() {
    let lib = r"
pub fn wait(a: u8) {
    while a != 1 {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
#[test]
fn hangs_under_mutant() { wait(1); }
";
    let config = "[profile.default]\nslow-timeout = { period = \"1s\", terminate-after = 2 }\n";
    let run = run(
        &[("src/lib.rs", lib), (".config/nextest.toml", config)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "--no-retry",
            "-j",
            "1",
        ],
    );
    run.assert_all("timeout");
    assert_eq!(run.mutants()[0]["killed_by"], Value::Null);
    assert_eq!(run.mutants()[0]["tests_run"], 1, "{}", run.report);
}

/// A run over the limit of the tool has run a test.
#[test]
fn a_mutant_over_the_time_limit_reports_the_test_that_ran() {
    let lib = r"
pub fn wait(a: u8) {
    while a != 1 {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
#[test]
fn hangs_under_mutant() { wait(1); }
";
    let run = run(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "--no-retry",
            "--timeout",
            "2",
            "-j",
            "1",
        ],
    );
    run.assert_all("timeout");
    assert_eq!(run.mutants()[0]["tests_run"], 1, "{}", run.report);
}

const PORT: &str = r#"
pub fn sum(a: u8) -> u8 {
    let mut n = 0;
    if a == 7 { n = 3; }
    if a != 8 { n = 4; }
    n
}
#[test]
fn uses_fixed_port() {
    let _l = std::net::TcpListener::bind("127.0.0.1:47123").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let _ = sum(6);
}
"#;

/// Two workers can run one port test at the same time. The failure comes from the
/// overlap, so the mutant is no kill.
#[test]
fn a_failure_from_two_workers_is_no_kill() {
    let run = run(
        &[("src/lib.rs", PORT)],
        &["--tier", "schema", "-j", "2", "--no-selection"],
    );
    run.assert_all("survived");
    assert!(
        run.mutants().iter().any(|mutant| {
            mutant["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("next to another test"))
        }),
        "expected port contention between the two workers:\n{}",
        run.report
    );
}

/// The jobs flag of a run overrides `test-threads = 1` of the project.
#[test]
fn a_failure_from_parallel_tests_in_a_rebuild_is_no_kill() {
    let lib = r#"
pub fn add(a: u8) -> u8 {
    a + 1
}
fn port_user() {
    let _l = std::net::TcpListener::bind("127.0.0.1:47124").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let _ = add(1);
}
#[test]
fn t1() { port_user(); }
#[test]
fn t2() { port_user(); }
"#;
    let config = "[profile.default]\ntest-threads = 1\n";
    let run = run(
        &[("src/lib.rs", lib), (".config/nextest.toml", config)],
        &["--tier", "rebuild", "-j", "2", "--max-mutants", "1"],
    );
    let mutant = &run.mutants()[0];
    assert_eq!(mutant["status"], "survived", "{}", run.report);
    assert!(
        mutant["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("next to another test")),
        "expected port contention between parallel tests:\n{}",
        run.report
    );
}

/// One failure with no link to the mutant is no kill.
#[test]
fn one_failure_that_does_not_repeat_is_flaky() {
    let lib = r#"
pub fn f(a: u8) -> u8 {
    if a > 10 { 1 } else { 0 }
}
#[test]
fn fails_once() {
    let _ = f(6);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/runs");
    let runs: u32 = std::fs::read_to_string(path).ok().and_then(|t| t.parse().ok()).unwrap_or(0) + 1;
    std::fs::write(path, runs.to_string()).unwrap();
    // Each copy has its own count. In the schema copy, run 1 is the baseline and run
    // 2 is the first mutant. The test cannot see if a run is a second look, so this
    // count follows the order of the runs in the engine: a new run before the
    // first mutant run moves the failure.
    assert!(runs != 2);
}
"#;
    let run = run(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "-j",
            "1",
            "--max-mutants",
            "1",
        ],
    );
    let first = &run.mutants()[0];
    assert_eq!(first["status"], "flaky", "{}", run.report);
    assert_eq!(first["retried"], true, "{}", run.report);
}

/// A library whose test fails only in the second run with the mutant. That run is
/// the retry of a survivor, and its failure does not repeat, as a failure from
/// overlap with another test process.
///
/// The test cannot see if a run is a second look with no other test process: the
/// engine gives it no marker. So the count follows the order of the mutant runs in
/// the engine: the first run, the retry, then the second look. A change of that
/// order moves the failure.
const FAILS_IN_THE_RETRY: &str = r#"
pub fn f(a: u8) -> u8 {
    if a > 10 { 1 } else { 0 }
}
#[test]
fn fails_in_the_second_mutant_run() {
    if (f(6), f(10), f(11)) == (0, 0, 1) {
        return;
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/mutant-runs");
    let runs: u32 = std::fs::read_to_string(path).ok().and_then(|t| t.parse().ok()).unwrap_or(0) + 1;
    std::fs::write(path, runs.to_string()).unwrap();
    assert!(runs != 2);
}
"#;

/// A failed retry of a survivor gets the same second look as a kill. The failure
/// does not repeat with no other test process, so the mutant survives.
#[test]
fn a_retry_failure_that_does_not_repeat_alone_keeps_a_survivor() {
    for tier in ["schema", "rebuild"] {
        let run = run(
            &[("src/lib.rs", FAILS_IN_THE_RETRY)],
            &[
                "--tier",
                tier,
                "--no-selection",
                "-j",
                "2",
                "--max-mutants",
                "1",
            ],
        );
        let mutant = &run.mutants()[0];
        assert_eq!(mutant["status"], "survived", "{tier}: {}", run.report);
        assert_eq!(mutant["retried"], true, "{tier}: {}", run.report);
        assert_eq!(
            mutant["reason"], RETRY_PASSED_ALONE,
            "{tier}: {}",
            run.report
        );
        assert_eq!(
            mutant["actions"][0]["description"],
            "A test failed with this change, and each test passed one at a time. \
             Inspect the change and the tests that execute it.",
            "{tier}: {}",
            run.report
        );
    }
}

/// The reason of a survivor whose retry failed a test that passed one at a time.
const RETRY_PASSED_ALONE: &str = "the retry failed a test, and each test passed one at a time: \
     the cause is an overlap with another test or a flaky test";

/// With one job no other test process runs next to the retry. A failure that does
/// not repeat comes from a flaky test.
#[test]
fn a_retry_failure_that_does_not_repeat_with_one_job_is_flaky() {
    let run = run(
        &[("src/lib.rs", FAILS_IN_THE_RETRY)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "-j",
            "1",
            "--max-mutants",
            "1",
        ],
    );
    let mutant = &run.mutants()[0];
    assert_eq!(mutant["status"], "flaky", "{}", run.report);
    assert_eq!(mutant["retried"], true, "{}", run.report);
    assert_eq!(
        mutant["reason"],
        "the first run passed each test, the retry failed a test, and a third run passed",
        "{}",
        run.report
    );
}

/// A failed retry of a survivor that repeats with no other test process makes the
/// two runs disagree.
#[test]
fn a_retry_failure_that_repeats_alone_is_flaky() {
    let lib = r#"
pub fn f(a: u8) -> u8 {
    if a > 10 { 1 } else { 0 }
}
#[test]
fn fails_after_the_first_mutant_run() {
    if (f(6), f(10), f(11)) == (0, 0, 1) {
        return;
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/mutant-runs");
    let runs: u32 = std::fs::read_to_string(path).ok().and_then(|t| t.parse().ok()).unwrap_or(0) + 1;
    std::fs::write(path, runs.to_string()).unwrap();
    assert!(runs < 2);
}
"#;
    for jobs in ["1", "2"] {
        let run = run(
            &[("src/lib.rs", lib)],
            &[
                "--tier",
                "schema",
                "--no-selection",
                "-j",
                jobs,
                "--max-mutants",
                "1",
            ],
        );
        let mutant = &run.mutants()[0];
        assert_eq!(mutant["status"], "flaky", "-j {jobs}: {}", run.report);
        assert_eq!(
            mutant["reason"], "the first run passed each test, and the retry failed a test",
            "-j {jobs}: {}",
            run.report
        );
        assert_eq!(
            mutant["killed_by"], "fixture::fixture fails_after_the_first_mutant_run",
            "-j {jobs}: {}",
            run.report
        );
    }
}

/// A failed retry of a timeout gets the same second look as a kill. The failure
/// does not repeat, so it says nothing about the mutant. The first run timed out,
/// so the mutant is a timeout.
#[test]
fn a_retry_failure_of_a_timeout_that_does_not_repeat_keeps_the_timeout() {
    let lib = r#"
pub fn f(a: u8) -> u8 {
    if a > 10 { 1 } else { 0 }
}
#[test]
fn slow_then_fails() {
    std::thread::sleep(std::time::Duration::from_millis(250));
    if (f(6), f(10), f(11)) == (0, 0, 1) {
        return;
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/mutant-runs");
    let runs: u32 = std::fs::read_to_string(path).ok().and_then(|t| t.parse().ok()).unwrap_or(0) + 1;
    std::fs::write(path, runs.to_string()).unwrap();
    if runs == 1 {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    assert!(runs != 2);
}
"#;
    let run = run(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "-j",
            "2",
            "--max-mutants",
            "1",
            "--timeout",
            "2",
        ],
    );
    let mutant = &run.mutants()[0];
    assert_eq!(mutant["retried"], true, "{}", run.report);
    assert_eq!(mutant["status"], "timeout", "{}", run.report);
}

/// A real kill stays a kill, also with a second run.
#[test]
fn a_kill_that_repeats_stays_a_kill_with_the_same_test() {
    let lib = "pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn fast() { let _ = f(1); }\n#[test]\nfn t() { assert!(f(1)); assert!(!f(2)); }\n";
    let run = run(
        &[("src/lib.rs", lib)],
        &["--tier", "schema", "-j", "2", "--no-selection"],
    );
    run.assert_all("killed");
    assert_eq!(run.mutants()[0]["killed_by"], "fixture::fixture t");
}

/// `--no-retry` keeps the first result of a kill.
#[test]
fn no_retry_gives_a_kill_no_second_run() {
    let lib = "pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn t() { assert!(!f(2)); }\n";
    let run = run(&[("src/lib.rs", lib)], &["--tier", "schema", "--no-retry"]);
    run.assert_all("killed");
    assert_eq!(run.mutants()[0]["retried"], false);
}

/// A test that needs an earlier test fails in the coverage map, where it runs
/// alone. Such a test says nothing about a mutant in a run of selected tests.
#[test]
fn a_test_that_needs_another_test_kills_no_mutant() {
    let lib = r#"
pub fn sum(a: u8) -> u8 {
    if a > 10 { 1 } else { 0 }
}
#[test]
fn a_setup() {
    let _ = sum(6);
    std::thread::sleep(std::time::Duration::from_millis(150));
    std::fs::write("state.tmp", "x").unwrap();
}
#[test]
fn b_use() {
    let _ = sum(6);
    std::fs::read_to_string("state.tmp").unwrap();
    std::fs::remove_file("state.tmp").unwrap();
}
"#;
    let config = "[profile.default]\ntest-threads = 1\n";
    let files = [("src/lib.rs", lib), (".config/nextest.toml", config)];
    for flags in [
        &["--tier", "schema", "-j", "1", "--max-mutants", "1"][..],
        &[
            "--tier",
            "schema",
            "-j",
            "1",
            "--no-selection",
            "--max-mutants",
            "1",
        ][..],
    ] {
        let run = run(&files, flags);
        assert_eq!(run.mutants()[0]["status"], "survived", "{}", run.report);
    }
}

const DROP_ORDER: &str = r#"
use std::cell::RefCell;
pub struct G<'a>(pub &'a RefCell<Vec<&'static str>>);
impl Drop for G<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().push("drop");
    }
}
impl G<'_> {
    pub fn v(&self) -> u8 {
        1
    }
}
pub fn order(log: &RefCell<Vec<&'static str>>, x: u8) -> bool {
    let r = (G(log).v() == x, log.borrow_mut().push("after")).0;
    r
}
#[test]
fn order_kept() {
    let l = RefCell::new(vec![]);
    assert!(order(&l, 1));
    assert_eq!(*l.borrow(), ["after", "drop"]);
}
"#;

/// The switch keeps the end of a temporary value and the type of each result, so a
/// schema run gives the same results as a rebuild.
#[test]
fn a_switch_does_not_change_the_code_around_an_operator() {
    let lib = format!("{DROP_ORDER}{AROUND_AN_OPERATOR}");
    let run = run(&[("src/lib.rs", lib.as_str())], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(
        run.report["baseline"]["regressions"],
        Value::Array(Vec::new())
    );
    let status = |item: &str, column: u64, replacement: &str| {
        run.mutants()
            .iter()
            .find(|m| m["item"] == item && m["column"] == column && m["replacement"] == replacement)
            .map(|m| (m["tier"].clone(), m["status"].clone()))
    };
    let expected = |tier: &str, status: &str| Some((tier.into(), status.into()));
    // The drop of the operand comes after the next element of the tuple.
    assert_eq!(status("fn order", 25, "!="), expected("schema", "killed"));
    // Another result type selects another `&` for the outer operator.
    assert_eq!(status("fn types", 7, "|"), expected("rebuild", "killed"));
    // The borrow lives until the outer `&` has read its right operand.
    assert_eq!(
        status("fn borrow", 18, "|"),
        expected("rebuild", "survived")
    );
}

const AROUND_AN_OPERATOR: &str = r"
use std::ops::{BitAnd, BitOr};
pub struct A;
pub struct B;
pub struct C;
static X: [u8; 1] = [0];
impl BitAnd<B> for A { type Output = &'static [u8]; fn bitand(self, _: B) -> &'static [u8] { &X } }
impl BitOr<B> for A { type Output = &'static [u8; 1]; fn bitor(self, _: B) -> &'static [u8; 1] { &X } }
impl BitAnd<C> for &'static [u8] { type Output = u8; fn bitand(self, _: C) -> u8 { 1 } }
impl BitAnd<C> for &'static [u8; 1] { type Output = u8; fn bitand(self, _: C) -> u8 { 2 } }
pub fn types(a: A, b: B, c: C) -> u8 {
    a & b & c
}
pub fn borrow(x: &RefCell<bool>) -> bool {
    (*x.borrow() & false) & x.try_borrow_mut().is_ok()
}
#[test]
fn types_kept() { assert_eq!(types(A, B, C), 1); }
#[test]
fn borrow_kept() { assert!(!borrow(&RefCell::new(true))); }
";

const COLUMN: &str = r"
pub fn order(x: u8) -> (bool, u32) {
    let r = (x == 1, column!()); r
}
#[test]
fn order_kept() {
    assert_eq!(order(1), (true, 22));
}
";

/// The switch moves `column!()`, so the test fails in the schema build.
/// The mutant then needs a rebuild, and the report says so.
#[test]
fn a_test_that_the_schema_breaks_still_judges_its_mutants() {
    for flags in [
        &["--tier", "schema"][..],
        &["--tier", "schema", "--no-selection"][..],
    ] {
        let run = run(&[("src/lib.rs", COLUMN)], flags);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        run.assert_all("killed");
        assert_eq!(run.mutants()[0]["tier"], "rebuild");
        assert_eq!(
            run.report["schema"]["moved_to_rebuild"], 1,
            "{}",
            run.report
        );
    }
}

/// The schema build breaks `order_kept`, so an excluded mutant it reaches would
/// run in the rebuild tier. That test stays inconclusive, and the matrix stays
/// complete because `other_kept` does not reach the mutant.
#[test]
fn an_excluded_mutant_keeps_the_test_that_the_schema_breaks_in_doubt() {
    let lib = format!(
        "{COLUMN}pub fn other() -> bool {{ true }}\n#[test]\nfn other_kept() {{ assert!(other()); }}\n"
    );
    let files = [("src/lib.rs", lib.as_str())];
    let listed = run(&files, &["--list"]);
    let id = listed.mutants()[0]["id"]
        .as_str()
        .expect("an id")
        .to_owned();
    let run = run(&files, &["--kill-matrix", "--exclude", &id]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let matrix = &run.report["kill_matrix"];
    assert_eq!(matrix["status"], "complete", "{matrix}");
    let inconclusive = matrix["inconclusive"].as_array().expect("inconclusive");
    assert!(
        inconclusive
            .iter()
            .any(|t| t.as_str().is_some_and(|t| t.ends_with("order_kept"))),
        "{matrix}"
    );
}

/// `column!()` on the line of a site gives another value in the schema build.
#[test]
fn a_test_that_reads_a_column_still_judges_its_mutants() {
    let lib = "pub fn at(a: u8) -> (bool, u32) { (a == 1, column!()) }\n#[test]\nfn column_kept() { assert_eq!(at(1), (true, 44)); assert_eq!(at(2), (false, 44)); }\n";
    let run = run(&[("src/lib.rs", lib)], &["--tier", "schema"]);
    run.assert_all("killed");
}

/// A mutant in a `const fn` can loop in the compiler, because the lint cap turns
/// off the lint that stops a long evaluation.
#[test]
fn a_mutant_that_hangs_the_compiler_is_a_compile_error() {
    let lib = r"
pub const fn up(mut i: i64) -> i64 {
    while i < 10 {
        i += 1;
    }
    i
}
pub const X: i64 = up(0);
#[test]
fn t() { assert_eq!(X, 10); }
";
    let run = run_with_env(
        &[("src/lib.rs", lib)],
        &["--tier", "rebuild", "--no-selection"],
        &[("CARGO_FALLOW_MUTATION_TEST_MIN_REBUILD_LIMIT_SECONDS", "3")],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let hang = run
        .mutants()
        .iter()
        .find(|mutant| mutant["replacement"] == "-=")
        .expect("the mutant of `+=`");
    assert_eq!(hang["status"], "compile_error", "{}", run.report);
    assert!(
        hang["reason"]
            .as_str()
            .is_some_and(|text| text.contains("time limit")),
        "{}",
        run.report
    );
}

/// A root package with `default-members` is not in the default set of cargo.
#[test]
fn a_root_package_outside_the_default_members_runs_its_tests() {
    let root = "[package]\nname = \"rootp\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\nmembers = [\"a\"]\ndefault-members = [\"a\"]\n";
    let member = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lib = "pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn t() { assert!(f(1)); assert!(!f(2)); }\n";
    let files = [
        ("Cargo.toml", root),
        ("a/Cargo.toml", member),
        ("a/src/lib.rs", "#[test]\nfn other() {}\n"),
        ("src/lib.rs", lib),
    ];
    for flags in [
        &["-p", "rootp", "--tier", "schema"][..],
        &["-p", "rootp", "--tier", "schema", "--no-selection"][..],
    ] {
        let run = run_in(".", &files, flags);
        run.assert_all("killed");
    }
}

const WORKSPACE: [(&str, &str); 6] = [
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"2\"\n",
    ),
    (
        "core/Cargo.toml",
        "[package]\nname = \"core-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore-x = { path = \"../core\" }\n",
    ),
    (
        "core/src/lib.rs",
        "pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn unrelated() {}\n",
    ),
    (
        "app/src/lib.rs",
        "pub fn g(a: u8) -> bool { core_x::f(a) }\n",
    ),
    (
        "app/tests/it.rs",
        "#[test]\nfn t() { assert!(app_x::g(1)); assert!(!app_x::g(2)); }\n",
    ),
];

/// The run says which members depend on the package and do not run their tests.
#[test]
fn the_report_names_the_members_whose_tests_do_not_run() {
    let flags = ["-p", "core-x", "--tier", "schema", "--no-selection"];
    let run = run_in(".", &WORKSPACE, &flags);
    run.assert_all("survived");
    assert_eq!(
        run.report["gaps"]["untested_dependents"],
        serde_json::json!(["app-x"]),
        "{}",
        run.report
    );
}

/// `--test-workspace` runs the tests of each member against a survivor, also against
/// a rebuild mutant, and a mutant that a test of the package kills needs no such run.
#[test]
fn test_workspace_runs_the_tests_of_the_other_members() {
    for flags in [
        &["-p", "core-x", "--test-workspace", "--tier", "schema"][..],
        &[
            "-p",
            "core-x",
            "--test-workspace",
            "--tier",
            "schema",
            "--no-selection",
        ][..],
    ] {
        let run = run_in(".", &WORKSPACE, flags);
        run.assert_all("killed");
        assert_eq!(run.mutants()[0]["killed_by"], "app-x::it t");
        assert_eq!(
            run.report["gaps"]["untested_dependents"],
            Value::Array(Vec::new())
        );
        assert_eq!(run.report["workspace_tests"]["mutants_run"], 1);
        assert_eq!(run.report["workspace_tests"]["detected"], 1);
    }
    // A rebuild mutant runs against the tests of the workspace too.
    let run = run_in(
        ".",
        &WORKSPACE,
        &["-p", "core-x", "--test-workspace", "--tier", "rebuild"],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.mutants().iter().any(|m| m["tier"] == "rebuild"),
        "{}",
        run.report
    );
    run.assert_all("killed");
}

/// The [`WORKSPACE`] where only the dependent enables the feature `extra` of the
/// package. `lib` is the source of the package.
fn feature_workspace(lib: &'static str) -> [(&'static str, &'static str); 6] {
    let mut files = WORKSPACE;
    files[1].1 = "[package]\nname = \"core-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nextra = []\n";
    files[2].1 = "[package]\nname = \"app-x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore-x = { path = \"../core\", features = [\"extra\"] }\n";
    files[3].1 = lib;
    files
}

/// A dependent can enable a feature of the package. The package build does not read
/// that code, but a test of the dependent can detect its mutant.
#[test]
fn test_workspace_runs_a_mutant_under_a_feature_of_a_dependent() {
    let files = feature_workspace(
        "#[cfg(feature = \"extra\")]\npub fn f(a: u8) -> bool {\n    a == 1\n}\n#[cfg(any())]\npub fn off(a: u8) -> bool {\n    a == 2\n}\n#[test]\nfn unrelated() {}\n",
    );
    for mode in [&["--no-schema"][..], &[], &["--no-selection"]] {
        let flags = [
            &["-p", "core-x", "--test-workspace", "--tier", "schema"],
            mode,
        ]
        .concat();
        let run = run_in(".", &files, &flags);
        let rows = run.mutants();
        assert_eq!(rows.len(), 2, "{}", run.report);
        assert_eq!(rows[0]["status"], "killed", "{}", run.report);
        assert_eq!(rows[0]["killed_by"], "app-x::it t", "{}", run.report);
        assert_eq!(rows[1]["status"], "no_coverage", "{}", run.report);
    }
}

/// The package build does not read the code of the feature, so only the build of the
/// workspace finds the mutant that breaks the schema. The other mutants stay in it.
#[test]
fn test_workspace_removes_a_schema_mutant_that_breaks_only_the_workspace() {
    let files = feature_workspace(
        "#[cfg(feature = \"extra\")]\npub fn f(a: u8) -> bool {\n    a == 1\n}\n#[cfg(feature = \"extra\")]\npub fn join(a: String, b: &str) -> String {\n    a + b\n}\n#[test]\nfn unrelated() {}\n",
    );
    let run = run_in(
        ".",
        &files,
        &["-p", "core-x", "--test-workspace", "--no-doctests"],
    );
    let row = |replacement: &str| {
        run.mutants()
            .iter()
            .find(|mutant| mutant["replacement"] == replacement)
            .unwrap_or_else(|| panic!("no mutant {replacement}: {}\n{}", run.report, run.stderr))
    };
    assert_eq!(row("!=")["status"], "killed", "{}", run.report);
    assert_eq!(row("!=")["tier"], "schema", "{}", run.report);
    assert_eq!(row("-")["status"], "compile_error", "{}", run.report);
    assert_eq!(row("-")["tier"], "rebuild", "{}", run.report);
    assert_eq!(row("-")["removed_from_schema"], true, "{}", run.report);
    let schema = &run.report["schema"];
    assert_eq!(schema["removed"][0]["id"], row("-")["id"], "{schema}");
    let count = |field: &str| schema[field].as_u64().expect("a count");
    // `String` has neither `-` nor `*`.
    assert_eq!(count("kept") + 2, count("candidates"), "{schema}");
    assert_eq!(count("kept_compile_checked"), count("kept"), "{schema}");
}

/// The tests of the workspace also decide a mutant when the package has no test, or
/// when only a doctest of the package passes with it.
#[test]
fn test_workspace_runs_a_mutant_with_no_nextest_test_in_the_package() {
    for lib in [
        "pub fn f(a: u8) -> bool {\n    a == 1\n}\n",
        "/// ```\n/// let _ = core_x::f(1);\n/// ```\npub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn unrelated() {}\n",
    ] {
        let mut files = WORKSPACE;
        files[3].1 = lib;
        let run = run_in(
            ".",
            &files,
            &["-p", "core-x", "--test-workspace", "--tier", "schema"],
        );
        run.assert_all("killed");
        assert_eq!(run.mutants()[0]["killed_by"], "app-x::it t");
    }
    // With no test in the workspace, no run can show a survivor.
    let mut files = WORKSPACE;
    files[3].1 = "pub fn f(a: u8) -> bool {\n    a == 1\n}\n";
    files[5] = ("app/tests/it.rs", "");
    let run = run_in(
        ".",
        &files,
        &["-p", "core-x", "--test-workspace", "--tier", "schema"],
    );
    run.assert_all("no_coverage");
}

/// A mutant that no test in the workspace detects is a survivor, also when no test of
/// the package executes it.
#[test]
fn test_workspace_leaves_a_real_survivor() {
    let mut files = WORKSPACE;
    files[5] = (
        "app/tests/it.rs",
        "#[test]\nfn t() { let _ = app_x::g(1); }\n",
    );
    let run = run_in(
        ".",
        &files,
        &["-p", "core-x", "--test-workspace", "--tier", "schema"],
    );
    run.assert_all("survived");
    assert_eq!(run.report["workspace_tests"]["mutants_run"], 1);
    assert_eq!(run.report["workspace_tests"]["detected"], 0);
    // A pass of the whole workspace gets no second run.
    assert_eq!(run.mutants()[0]["retried"], false);
}

/// A test of the package kills the mutant, so the workspace tests do not run.
#[test]
fn test_workspace_skips_a_detected_mutant() {
    let mut files = WORKSPACE;
    files[3] = (
        "core/src/lib.rs",
        "pub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn t() { assert!(f(1)); assert!(!f(2)); }\n",
    );
    let run = run_in(
        ".",
        &files,
        &["-p", "core-x", "--test-workspace", "--tier", "schema"],
    );
    run.assert_all("killed");
    assert_eq!(run.report["workspace_tests"]["mutants_run"], 0);
}

/// A Cargo config above the workspace root changes the build, so the copy needs it.
#[test]
fn a_cargo_config_above_the_workspace_reaches_the_copy() {
    let manifest = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[lints.rust]\nunexpected_cfgs = { level = \"allow\" }\n";
    let lib = r#"
pub fn f(a: u8) -> bool {
    a == 1
}
#[cfg(extra)]
pub fn only_with_extra(a: u8) -> bool {
    a == 2
}
#[test]
fn env_guarded() {
    if option_env!("FEATURE_OFF").is_some() || std::env::var("FEATURE_ON").is_err() {
        return;
    }
    assert!(f(1));
    assert!(!f(2));
}
#[cfg(extra)]
#[test]
fn extra_test() {
    assert!(only_with_extra(2));
    assert!(!only_with_extra(3));
}
"#;
    let upper = "[env]\nFEATURE_ON = \"upper\"\n[build]\nrustflags = [\"--cfg\", \"from_upper\"]\n";
    let middle = "[build]\nrustflags = [\"--cfg\", \"extra\"]\n";
    let run = run_in(
        "repo/rust",
        &[
            (".cargo/config.toml", upper),
            ("repo/.cargo/config.toml", middle),
            ("repo/rust/Cargo.toml", manifest),
            ("repo/rust/src/lib.rs", lib),
        ],
        &["--tier", "schema"],
    );
    run.assert_all("killed");
}

/// A test can leave a child that runs on. No tree holds that child after the end of
/// the test, so the runner must stop it.
///
/// Unix only: the search for such a process uses `pgrep` and `ps`.
#[cfg(unix)]
#[test]
fn a_child_that_outlives_its_test_does_not_outlive_the_run() {
    let lib = r#"
pub fn f(a: u8) -> bool {
    a == 1
}
#[test]
fn leaves_a_child() {
    let _ = f(1);
    if std::env::var("ORPHAN").is_ok() {
        std::thread::sleep(std::time::Duration::from_secs(300));
        return;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["leaves_a_child", "orphan-marker-48213"])
        .env("ORPHAN", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::mem::forget(child);
}
"#;
    let run = run(
        &[("src/lib.rs", lib)],
        &[
            "--tier",
            "schema",
            "--no-selection",
            "--no-retry",
            "-j",
            "1",
        ],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let found = std::process::Command::new("pgrep")
        .args(["-f", "orphan-marker-48213"])
        .output()
        .expect("pgrep runs");
    assert!(
        found.stdout.is_empty(),
        "an orphan runs: {}",
        String::from_utf8_lossy(&found.stdout)
    );
}

/// A signal ends the command with no cleanup code, so the watchdog removes the
/// temporary folder.
///
/// Unix only: Windows has no `SIGTERM` and no watchdog process.
#[cfg(unix)]
#[test]
fn a_signal_leaves_no_temporary_folder() {
    let _one_run = ONE_RUN.lock().unwrap_or_else(PoisonError::into_inner);
    let source = tempfile::tempdir().expect("create a temporary directory");
    let temp = tempfile::tempdir().expect("create a temporary directory");
    let mut files = vec![("Cargo.toml", MANIFEST)];
    let marker = temp.path().join("baseline-started");
    let lib = format!(
        "pub fn f(a: u8) -> bool {{\n    a == 1\n}}\n#[test]\nfn t() {{ let _ = std::fs::write({:?}, \"\"); std::thread::sleep(std::time::Duration::from_secs(60)); assert!(f(1)); }}\n",
        marker.display().to_string()
    );
    files.push(("src/lib.rs", &lib));
    write_files(source.path(), &files);
    let mut parent = std::process::Command::new(assert_cmd::cargo::cargo_bin("cargo-fallow"))
        .args(["mutation", "--no-cache", "--quiet", "--tier", "schema"])
        .current_dir(source.path())
        .env("MBX_DISABLE", "1")
        // An outer nextest run names its own profile, and a fixture has no such profile.
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a map from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .env("TMPDIR", temp.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the binary runs");
    let folders = || {
        fs::read_dir(temp.path())
            .expect("read the folder")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("cargo-fallow-mutation-")
            })
            .count()
    };
    let start = std::time::Instant::now();
    while folders() == 0 {
        assert!(start.elapsed() < Duration::from_secs(60), "no work folder");
        std::thread::sleep(Duration::from_millis(25));
    }
    let name = fs::read_dir(temp.path())
        .expect("read the folder")
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("cargo-fallow-mutation-")
        })
        .expect("an entry")
        .file_name();
    assert!(
        name.to_string_lossy().len() > "cargo-fallow-mutation-".len() + 4,
        "the name is not random: {name:?}"
    );
    // Wait until the baseline test starts before sending SIGTERM.
    let start = std::time::Instant::now();
    while !marker.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "baseline test did not start"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let status = std::process::Command::new("kill")
        .args(["-TERM", &parent.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(status.success());
    parent.wait().expect("wait for the parent");
    let start = std::time::Instant::now();
    while folders() > 0 {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the temporary folder stays"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A limit of 0 marks each mutant as a timeout, so it counts as detected.
#[test]
fn a_time_limit_of_zero_is_a_usage_error() {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .args([
            "mutation",
            "--timeout",
            "0",
            "--manifest-path",
            "/no/such/file",
        ])
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--timeout"), "{stderr}");
}

const TWO_FILES: [(&str, &str); 3] = [
    (
        "src/lib.rs",
        "pub mod other;\npub fn f(a: u8) -> bool {\n    a == 1\n}\n#[test]\nfn t() { assert!(f(1)); }\n",
    ),
    (
        "src/other.rs",
        "pub fn g(a: u8) -> bool {\n    a == 2\n}\n#[test]\nfn u() { assert!(g(2)); }\n",
    ),
    ("Cargo.toml", MANIFEST),
];

/// `--file` keeps the mutants of one file. The root file still holds the helper.
#[test]
fn the_file_flag_limits_the_mutants() {
    let run = run_in(
        ".",
        &TWO_FILES,
        &["--file", "src/other.rs", "--tier", "all"],
    );
    assert!(!run.mutants().is_empty(), "{}", run.report);
    assert!(
        run.mutants().iter().all(|m| m["file"] == "src/other.rs"),
        "{}",
        run.report["mutants"]
    );
    assert!(run.mutants().iter().all(|m| m["status"] != "pending"));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
}

/// A value with no file gives an error, and no clean result.
#[test]
fn a_file_flag_that_matches_nothing_is_an_error() {
    let run = run_in(".", &TWO_FILES, &["--file", "src/none.rs"]);
    assert_eq!(run.code, Some(2), "{}", run.report);
    assert!(
        run.report.to_string().contains("src/none.rs"),
        "{}",
        run.report
    );
}
