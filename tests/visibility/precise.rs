use super::*;

/// A method call with two candidates for `--precise`.
pub fn method_call_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub struct A;\nimpl A {\n    pub fn helper(&self) {}\n}\npub struct B;\nimpl B {\n    \
             pub fn helper(&self) {}\n}\npub fn run() { B.helper(); }\n",
        ),
    ]
}

/// The output of a `--precise` run with extra environment variables.
pub fn precise_run(dir: &TempDir, extra: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find the binary");
    command
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--quiet",
            "--precise",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .args(extra)
        .env_remove("CARGO_TARGET_DIR");
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("run the binary");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// The environment variable that makes the worker simulate a fault. Only the
/// tests set it.
pub const FAULT: &str = "CARGO_FALLOW_PRECISE_TEST_FAULT";

/// Runs a worker with a known process id and checks that the guard reaps it.
///
/// Unix only: the memory guard has no probe on Windows.
#[cfg(unix)]
pub fn stopped_worker(fault: &str, args: &[&str], max_seconds: u64) -> (Option<i32>, Value) {
    let dir = workspace(&method_call_files());
    let pid_file = dir.path().join("worker.pid");
    let started = std::time::Instant::now();
    let (code, text) = precise_run(
        &dir,
        args,
        &[
            (FAULT, fault),
            (
                "CARGO_FALLOW_PRECISE_TEST_PID_FILE",
                &pid_file.to_string_lossy(),
            ),
            ("CARGO_FALLOW_PRECISE_TEST_STOP_GRACE_SECONDS", "2"),
        ],
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(max_seconds),
        "the worker took {elapsed:?}: {text}"
    );
    let pid = fs::read_to_string(pid_file).expect("the worker wrote its process id");
    let output = std::process::Command::new("ps")
        .args(["-o", "pid=", "-p", pid.trim()])
        .output()
        .expect("check the worker process");
    assert!(output.stdout.is_empty(), "the worker {pid} still runs");
    (
        code,
        serde_json::from_str(&text).expect("the output is JSON"),
    )
}

#[test]
fn a_name_in_a_file_over_the_limit_keeps_its_item() {
    let mut files = method_call_files();
    files.push(("app/src/main.rs", "mod big;\nfn main() { mid::run(); }\n"));
    let dir = workspace(&files);
    write(
        dir.path(),
        "app/src/big.rs",
        &format!("// helper\n// {}\n", "x".repeat(2048)),
    );
    let check = |args: &[&str], large: u64| {
        let (code, text) = precise_run(&dir, args, &[]);
        assert_eq!(code, Some(0), "{text}");
        let report: Value = serde_json::from_str(&text).expect("the output is JSON");
        let vis = vis_section(&report);
        let summary = &vis["precise"];
        assert_eq!(summary["status"], "complete", "{summary}");
        assert_eq!(summary["large_files"], large, "{summary}");
        // Both A and B have a public method named `helper`.
        assert_eq!(summary["kept_large_file"], 2 * large, "{summary}");
        findings_from_report(&report).0
    };
    let limited = check(
        &[
            "--format",
            "json",
            "--report-only",
            "--precise-file-limit",
            "1",
        ],
        1,
    );
    assert!(
        !limited.iter().any(|row| row.ends_with(" A::helper")),
        "{limited:?}"
    );
    let default = check(&["--format", "json", "--report-only"], 0);
    assert!(default.contains("dead-public A::helper"), "{default:?}");
}
