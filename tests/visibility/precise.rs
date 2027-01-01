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

/// Runs `--precise` on a single-package library with `publish = false` and
/// returns `(item, kind, auto_fixable, description)` for each finding.
fn single_package_precise(files: &[(&str, &str)]) -> Vec<(String, String, bool, String)> {
    let dir = TempDir::new().expect("create a temporary directory");
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    let (code, text) = precise_run(&dir, &["--format", "json", "--report-only"], &[]);
    assert_eq!(code, Some(0), "{text}");
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let vis = vis_section(&report);
    assert!(
        matches!(
            vis["precise"]["status"].as_str(),
            Some("complete" | "nothing_to_decide")
        ),
        "{vis}"
    );
    vis["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .map(|row| {
            let action = &row["actions"][0];
            (
                row["item"].as_str().expect("an item").to_owned(),
                row["kind"].as_str().expect("a kind").to_owned(),
                action["auto_fixable"].as_bool().expect("auto_fixable"),
                action["description"]
                    .as_str()
                    .expect("a description")
                    .to_owned(),
            )
        })
        .collect()
}

/// In `--precise` mode, a method in a shared file that an example calls on its
/// own copy gets `pub(crate)` first with `#[cfg(test)]` as a manual second
/// choice.
#[test]
fn precise_mode_keeps_shared_file_example_method_out_of_cfg_test_only() {
    let found = single_package_precise(&[
        (
            "src/lib.rs",
            "pub mod util;\n\
             #[cfg(test)]\n\
             mod t { #[test] fn u() { crate::util::A::helper(&crate::util::A) } }\n",
        ),
        (
            "src/util.rs",
            "pub struct A;\nimpl A { pub fn helper(&self) {} }\n",
        ),
        (
            "examples/e.rs",
            "#[path = \"../src/util.rs\"]\nmod util;\nfn main() { util::A.helper() }\n",
        ),
    ]);
    let helper = found
        .iter()
        .find(|(item, _, _, _)| item == "util::A::helper")
        .expect("finding for util::A::helper");
    assert_eq!(helper.1, "unnecessary-public", "{helper:?}");
    assert!(!helper.2, "{helper:?}");
    assert!(
        helper.3.contains("Make the item `pub(crate)`"),
        "{helper:?}"
    );
    assert!(
        helper.3.contains("you can also put `#[cfg(test)]`"),
        "{helper:?}"
    );
}

/// In `--precise` mode, items used outside tests through macro tokens or a
/// shared file keep `pub(crate)` as the primary manual step instead of
/// `#[cfg(test)]` alone.
#[test]
fn precise_mode_preserves_macro_and_shared_file_non_test_uses() {
    let found = single_package_precise(&[
        (
            "src/lib.rs",
            "pub mod p;\n\
             pub struct S;\n\
             struct R;\n\
             trait P<T> { fn m(&self) {} }\n\
             macro_rules! ty { () => { S }; }\n\
             impl P<ty!()> for R {}\n\
             pub fn g() { R.m(); }\n\
             #[test] fn t() { let _ = S; assert!(p::ok()); }\n",
        ),
        ("src/p.rs", "pub fn ok() -> bool { true }\n"),
        (
            "examples/e.rs",
            "#[path = \"../src/p.rs\"] mod p;\n\
             use p::*;\n\
             fn main() { tool::g(); assert!(ok()); let _ = stringify!(S); }\n",
        ),
    ]);
    for name in ["S", "p::ok"] {
        let entry = found
            .iter()
            .find(|(item, _, _, _)| item == name)
            .unwrap_or_else(|| panic!("finding for {name}: {found:?}"));
        assert_eq!(entry.1, "unnecessary-public", "{entry:?}");
        assert!(!entry.2, "{entry:?}");
        assert!(entry.3.contains("Make the item `pub(crate)`"), "{entry:?}");
        assert!(
            entry.3.contains("you can also put `#[cfg(test)]`"),
            "{entry:?}"
        );
    }
}

/// In `--precise` mode, an enum passed to a macro whose body writes `pub use`
/// stays `pub` instead of becoming an automatic `pub(crate)` finding.
#[test]
fn precise_mode_keeps_pub_use_macro_argument_public() {
    let found = single_package_precise(&[
        (
            "src/lib.rs",
            "pub enum E { A }\n\
             macro_rules! x { ($t:ident) => { pub use $t::A; } }\n\
             x!(E);\n\
             pub fn g() { let _ = E::A; }\n",
        ),
        ("examples/e.rs", "fn main() { tool::g(); }\n"),
    ]);
    assert!(
        !found.iter().any(|(item, _, _, _)| item == "E"),
        "{found:?}"
    );
}

/// In `--precise` mode, an unrelated same-name method call in an unshared file
/// does not stop a test-only method from getting `#[cfg(test)]`.
#[test]
fn precise_mode_keeps_cfg_test_for_unshared_same_name_method() {
    let found = single_package_precise(&[
        (
            "src/lib.rs",
            "#![deny(dead_code)]\n\
             pub struct A;\n\
             impl A { pub fn helper(&self) {} }\n\
             pub struct B;\n\
             impl B { pub fn helper(&self) {} }\n\
             #[test] fn t() { A::helper(&A); }\n",
        ),
        ("examples/e.rs", "fn main() { tool::B.helper(); }\n"),
    ]);
    let helper = found
        .iter()
        .find(|(item, _, _, _)| item == "A::helper")
        .expect("finding for A::helper");
    assert_eq!(helper.1, "unnecessary-public", "{helper:?}");
    assert!(!helper.2, "{helper:?}");
    assert!(
        helper.3.contains("Only test code uses the item."),
        "{helper:?}"
    );
}
