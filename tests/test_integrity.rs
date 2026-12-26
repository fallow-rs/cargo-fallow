//! Integration tests for the preview `test-integrity` rules.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;

fn write_file(root: &Path, rel: &str, contents: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent directory");
    }
    fs::write(full, contents).expect("write fixture file");
}

fn run_json(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("locate cargo-fallow binary")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("fallow")
        .args(args)
        .args(["--format", "json", "--quiet"])
        .output()
        .expect("run cargo-fallow");
    let code = output.status.code().unwrap_or(-1);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout is not JSON ({err}): stdout={}, stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (code, value)
}

const FIXTURE_LIB_RS: &str = r#"
pub struct Counter {
    value: usize,
}

impl Counter {
    pub fn new() -> Self {
        let _ = Some(0).unwrap();
        Self { value: 0 }
    }

    pub fn len(&self) -> usize {
        self.value
    }
}

pub fn div(a: i32, b: i32) -> i32 {
    debug_assert!(b != 0);
    a / b
}

pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

pub fn parse_positive(input: &str) -> Result<u32, String> {
    input.parse::<u32>().map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::fs;
    use super::*;

    fn helper_checks(x: i32) {
        assert_eq!(add(x, 1), x + 1);
    }

    fn helper_chain(x: i32) {
        helper_checks(x);
    }

    // Positive control 1: empty test body (does not also emit no-assertions or no-production-reach).
    #[test]
    fn empty_test() {}

    // Positive control 2: non-empty test with zero assertions, reaching production code.
    // Calls `div` (which has `debug_assert!`) and `Vec::new()` (same name as `Counter::new`
    // which has `.unwrap()`), proving production assertions do not propagate into tests.
    #[test]
    fn no_assertions_test() {
        let items: Vec<i32> = Vec::new();
        let sum = div(add(2, 3), 1);
        let _ = (items, sum);
    }

    // Positive control 3: discarded call and assignment results.
    #[test]
    fn discarded_result_test() {
        let _ = parse_positive("42");
        _ = add(1, 2);
        assert_eq!(add(1, 1), 2);
    }

    // Positive control 4: reaches zero production items even though std uses `.new()` and `.len()`
    // which match production method names on `Counter`.
    #[test]
    fn no_production_reach_test() {
        let mut items = Vec::new();
        items.push(1);
        assert_eq!(items.len(), 1);
    }

    // Negative control: assertion inside a macro call referencing `super::*` production code.
    #[test]
    fn direct_macro_assertion_reaches_production() {
        assert_eq!(add(2, 3), 5);
    }

    // Negative control: transitive same-file helper performs assertion and reaches production.
    #[test]
    fn helper_assertion_is_recognized() {
        helper_chain(4);
    }

    // Negative control: `#[should_panic]` counts as an assertion and does not flag discards.
    #[test]
    #[should_panic]
    fn should_panic_counts_as_assertion() {
        let _ = div(1, 0);
    }

    // Negative control: `let _ = expr.unwrap()` and `.expect(...)` are checked, not discarded.
    #[test]
    fn checked_unwrap_discard_is_allowed() {
        let _ = parse_positive("4").unwrap();
        let _ = parse_positive("5").expect("valid");
    }

    // Negative control: assertions nested inside macro token trees are recognized.
    macro_rules! run_block {
        ($($tt:tt)*) => { $($tt)* };
    }

    #[test]
    fn nested_macro_assertion_is_recognized() {
        run_block! {
            assert_eq!(add(2, 2), 4);
        }
    }

    // Negative control: fallible return type with `?` counts as an assertion.
    #[test]
    fn result_return_counts_as_assertion() -> Result<(), String> {
        let value = parse_positive("7")?;
        let _ = value;
        Ok(())
    }

    // Negative control: benign cleanup and infallible formatting discards do not fire.
    #[test]
    fn benign_discards_are_allowed() {
        let mut buf = String::new();
        let _ = writeln!(buf, "{}", add(1, 2));
        let _ = fs::remove_file("nonexistent-temp-file");
        assert!(!buf.is_empty());
    }

    // Negative control: suppression comment hides `test-no-assertions`.
    // fallow-ignore-next-line test-no-assertions
    #[test]
    fn suppressed_no_assertions() {
        let value = add(3, 4);
        let _ = value;
    }
}
"#;

fn build_fixture(root: &Path, extra_manifest: &str) {
    write_file(
        root,
        "Cargo.toml",
        &format!(
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n{extra_manifest}\n"
        ),
    );
    write_file(root, "src/lib.rs", FIXTURE_LIB_RS);
    write_file(
        root,
        "src/main.rs",
        "fn main() { let _ = sample::add(1, 2); }\n",
    );
    write_file(
        root,
        "tests/common/mod.rs",
        r#"
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_sample");

pub fn run_binary_and_check() {
    let status = Command::new(BIN).status().expect("run sample");
    assert!(status.success());
}
"#,
    );
    write_file(
        root,
        "tests/integration.rs",
        "mod common;\n\nmacro_rules! cargo_bin_cmd {\n    ($name:expr) => { std::process::Command::new($name) };\n}\n\n#[test]\nfn cross_file_binary_helper_reaches_production_and_asserts() {\n    common::run_binary_and_check();\n}\n\n#[test]\nfn assert_cmd_macro_reaches_production() {\n    let _cmd = cargo_bin_cmd!(\"sample\");\n    assert!(true);\n}\n",
    );
}

#[test]
fn default_check_without_preview_skips_test_integrity() {
    let dir = tempfile::tempdir().expect("create tempdir");
    build_fixture(dir.path(), "");

    let (code, doc) = run_json(dir.path(), &["check", "--skip", "deps"]);
    assert_eq!(code, 0, "{doc:#}");
    let checks = doc["checks"].as_array().expect("checks array");
    assert!(
        !checks.iter().any(|c| c == "test-integrity"),
        "default check must not include test-integrity: {checks:?}"
    );
    assert!(doc["sections"].get("test-integrity").is_none());
    assert!(
        doc["gate_outcomes"]
            .get("test-integrity-findings")
            .is_none()
    );
}

#[test]
fn preview_reports_all_four_rules_as_non_gating_warnings_with_clean_negative_controls() {
    let dir = tempfile::tempdir().expect("create tempdir");
    build_fixture(dir.path(), "");

    let (code, doc) = run_json(
        dir.path(),
        &[
            "check",
            "--only",
            "test-integrity",
            "--preview",
            "--fail-on-issues",
        ],
    );
    // Preview rules default to warn, so --fail-on-issues still exits 0.
    assert_eq!(code, 0, "{doc:#}");
    assert_eq!(
        doc["gate_outcomes"]["test-integrity-findings"]["status"],
        "pass"
    );

    let findings = doc["sections"]["test-integrity"]["findings"]
        .as_array()
        .expect("findings array");

    let pairs: Vec<(&str, &str)> = findings
        .iter()
        .map(|f| {
            (
                f["rule"].as_str().expect("rule"),
                f["test"].as_str().expect("test"),
            )
        })
        .collect();

    assert!(
        pairs.contains(&("test-empty-body", "tests::empty_test")),
        "missing empty body finding: {pairs:?}"
    );
    // Empty test must not also report no-assertions or no-production-reach.
    assert!(
        !pairs.contains(&("test-no-assertions", "tests::empty_test"))
            && !pairs.contains(&("test-no-production-reach", "tests::empty_test")),
        "empty test should not emit duplicate rules: {pairs:?}"
    );
    assert!(
        pairs.contains(&("test-no-assertions", "tests::no_assertions_test")),
        "missing no-assertions finding: {pairs:?}"
    );
    assert!(
        pairs.contains(&("test-discarded-result", "tests::discarded_result_test")),
        "missing discarded-result finding: {pairs:?}"
    );
    assert!(
        pairs.contains(&(
            "test-no-production-reach",
            "tests::no_production_reach_test"
        )),
        "missing no-production-reach finding: {pairs:?}"
    );

    // Negative controls must not be flagged by any rule.
    for clean in [
        "tests::direct_macro_assertion_reaches_production",
        "tests::helper_assertion_is_recognized",
        "tests::should_panic_counts_as_assertion",
        "tests::checked_unwrap_discard_is_allowed",
        "tests::nested_macro_assertion_is_recognized",
        "tests::result_return_counts_as_assertion",
        "tests::benign_discards_are_allowed",
        "tests::suppressed_no_assertions",
        "cross_file_binary_helper_reaches_production_and_asserts",
        "assert_cmd_macro_reaches_production",
    ] {
        assert!(
            !pairs.iter().any(|(_, test)| *test == clean),
            "unexpected finding on negative control `{clean}`: {pairs:?}"
        );
    }
}

#[test]
fn inactive_preview_rule_does_not_mark_suppressions_or_baselines_stale() {
    let dir = tempfile::tempdir().expect("create tempdir");
    build_fixture(
        dir.path(),
        "[workspace.metadata.fallow.rules]\ntest-empty-body = \"error\"\n",
    );

    // `suppressed_no_assertions` has `// fallow-ignore-next-line test-no-assertions`,
    // which is NOT active when only `test-empty-body` is configured.
    let (_, doc) = run_json(dir.path(), &["check", "--skip", "deps"]);
    let stale = doc["sections"]["test-integrity"].get("stale_suppressions");
    assert!(
        stale.is_none() || stale.and_then(Value::as_array).is_some_and(Vec::is_empty),
        "inactive rule suppression must not be stale: {doc:#}"
    );

    // Save a baseline with all preview rules active, then disable `test-empty-body`.
    let baseline = dir.path().join("baseline.json");
    let baseline_str = baseline.to_str().expect("UTF-8 path");
    build_fixture(dir.path(), "");
    let (save_code, _) = run_json(
        dir.path(),
        &[
            "check",
            "--only",
            "test-integrity",
            "--save-baseline",
            baseline_str,
        ],
    );
    assert_eq!(save_code, 0);

    build_fixture(
        dir.path(),
        "[workspace.metadata.fallow.rules]\ntest-empty-body = \"off\"\n",
    );
    let (check_code, check_doc) = run_json(
        dir.path(),
        &[
            "check",
            "--only",
            "test-integrity",
            "--preview",
            "--baseline",
            baseline_str,
            "--fail-on-stale-baseline",
        ],
    );
    assert_eq!(
        check_code, 0,
        "disabling a preview rule must not make its baseline entry stale: {check_doc:#}"
    );
}

#[test]
fn explicit_rule_config_enables_only_configured_rule_and_gates_errors() {
    let dir = tempfile::tempdir().expect("create tempdir");
    build_fixture(
        dir.path(),
        "[workspace.metadata.fallow.rules]\ntest-empty-body = \"error\"\n",
    );

    // Without --preview, explicit rule config still activates test-integrity for that rule only.
    let (code, doc) = run_json(dir.path(), &["check", "--skip", "deps", "--fail-on-issues"]);
    assert_eq!(code, 1, "{doc:#}");
    assert_eq!(
        doc["gate_outcomes"]["test-integrity-findings"]["status"],
        "fail"
    );
    let findings = doc["sections"]["test-integrity"]["findings"]
        .as_array()
        .expect("findings array");
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0]["rule"], "test-empty-body");
}

#[test]
fn rule_off_in_config_overrides_preview_flag() {
    let dir = tempfile::tempdir().expect("create tempdir");
    build_fixture(
        dir.path(),
        "[workspace.metadata.fallow.rules]\ntest-empty-body = \"off\"\n",
    );

    let (code, doc) = run_json(
        dir.path(),
        &["check", "--only", "test-integrity", "--preview"],
    );
    assert_eq!(code, 0, "{doc:#}");
    let findings = doc["sections"]["test-integrity"]["findings"]
        .as_array()
        .expect("findings array");
    assert!(
        !findings.iter().any(|f| f["rule"] == "test-empty-body"),
        "off override must suppress test-empty-body under --preview: {findings:#?}"
    );
    assert!(
        findings.iter().any(|f| f["rule"] == "test-no-assertions"),
        "other preview rules must remain active: {findings:#?}"
    );
}

#[test]
fn explain_documents_all_four_test_integrity_rules() {
    let dir = tempfile::tempdir().expect("create tempdir");
    for rule in [
        "test-empty-body",
        "test-no-assertions",
        "test-discarded-result",
        "test-no-production-reach",
    ] {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("locate cargo-fallow binary")
            .current_dir(dir.path())
            .args(["fallow", "explain", rule, "--format", "json"])
            .output()
            .expect("run explain");
        assert!(output.status.success(), "{rule}: {output:?}");
        let doc: Value = serde_json::from_slice(&output.stdout).expect("valid JSON");
        assert_eq!(doc["rule"], rule);
        assert_eq!(doc["check"], "test-integrity");
        assert_eq!(doc["severity"], "warn");
    }
}
