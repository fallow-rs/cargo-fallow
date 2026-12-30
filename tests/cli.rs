//! Black-box tests of the `cargo-fallow` binary.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

/// A copy of one fixture in a temporary directory.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        copy_dir(&Path::new(FIXTURES).join(name), dir.path());
        Self { dir }
    }

    /// A single-package workspace with the given files. Each path is relative
    /// to the workspace root.
    fn package(files: &[(&str, &[u8])]) -> Self {
        let dir = tempfile::tempdir().expect("create a temporary directory");
        let manifest = "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n";
        fs::write(dir.path().join("Cargo.toml"), manifest).expect("write the manifest");
        for (path, bytes) in files {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create the file directory");
            }
            fs::write(path, bytes).expect("write a fixture file");
        }
        Self { dir }
    }

    fn manifest(&self) -> PathBuf {
        self.dir.path().join("Cargo.toml")
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the fixture directory");
    for entry in fs::read_dir(from).expect("read the fixture directory") {
        let entry = entry.expect("read a fixture entry");
        // A local `cargo` run in a fixture leaves a build directory there.
        // It is not part of the fixture.
        if entry.file_name() == "target" {
            continue;
        }
        let target = to.join(entry.file_name());
        if entry.file_type().expect("read the entry type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy a fixture file");
        }
    }
}

/// The binary, called the way Cargo calls it: with `fallow` as argv[1].
fn cargo_fallow() -> Command {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find the binary");
    command.arg("fallow");
    command
}

/// The binary, called directly.
fn direct() -> Command {
    Command::cargo_bin("cargo-fallow").expect("find the binary")
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).expect("stdout is JSON")
    }
}

fn run(mut command: Command, args: &[&str]) -> Run {
    let output = command.args(args).output().expect("run the binary");
    Run {
        code: output.status.code().expect("the process exits with a code"),
        stdout: String::from_utf8(output.stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(output.stderr).expect("stderr is UTF-8"),
    }
}

fn check(fixture: &Fixture, extra: &[&str]) -> Run {
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("the path is UTF-8");
    let mut args = vec!["--manifest-path", manifest];
    args.extend_from_slice(extra);
    run(cargo_fallow(), &args)
}

fn assert_ok_report(report: &Value) {
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["kind"], "combined");
    assert_eq!(report["language"], "rust");
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        report["checks"],
        serde_json::json!([
            "parse",
            "deps",
            "files",
            "visibility",
            "boundaries",
            "size",
            "complexity",
            "duplication"
        ])
    );
    // The fixture has one `pub` function that no code reaches.
    assert_eq!(report["total_issues"], 1);
    let finding = &report["findings"][0];
    assert_eq!(finding["check"], "visibility");
    assert_eq!(finding["rule"], "dead-public");
    assert_eq!(finding["location"]["path"], "crates/alpha-lib/src/lib.rs");
    assert_eq!(finding["id"].as_str().map(str::len), Some(16));
    assert_eq!(report["health"]["language"], "rust");
    assert_eq!(report["health"]["penalties"]["dead_public"], 15.0);
    assert_eq!(report["health"]["score"], 85.0);
    assert_eq!(report["health"]["grade"], "A");
    let sections: Vec<&String> = report["sections"]
        .as_object()
        .expect("sections is an object")
        .keys()
        .collect();
    assert_eq!(
        sections,
        [
            "deps",
            "files",
            "visibility",
            "boundaries",
            "size",
            "complexity",
            "duplication"
        ]
    );
    assert_eq!(report["sections"]["visibility"]["kind"], "visibility");

    let members = report["workspace"]["members"]
        .as_array()
        .expect("members is an array");
    let names: Vec<&str> = members
        .iter()
        .map(|member| member["name"].as_str().expect("name is a string"))
        .collect();
    assert_eq!(names, ["alpha-lib", "zeta-cli"]);
    assert_eq!(members[0]["manifest_path"], "crates/alpha-lib/Cargo.toml");
    assert_eq!(members[1]["version"], "0.2.0");

    let targets = members[1]["targets"]
        .as_array()
        .expect("targets is an array");
    let pairs: Vec<(String, String, String)> = targets
        .iter()
        .map(|target| {
            (
                target["kind"][0].as_str().expect("kind").to_owned(),
                target["name"].as_str().expect("name").to_owned(),
                target["src_path"].as_str().expect("src_path").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            (
                "bin".to_owned(),
                "zeta-cli".to_owned(),
                "crates/zeta-cli/src/main.rs".to_owned()
            ),
            (
                "test".to_owned(),
                "smoke".to_owned(),
                "crates/zeta-cli/tests/smoke.rs".to_owned()
            ),
        ]
    );
    assert_eq!(targets[0]["edition"], "2021");

    let gate = &report["gate_outcomes"]["error-severity-findings"];
    assert_eq!(gate["status"], "pass");
    assert_eq!(gate["enforced"], false);
    assert_eq!(gate["observed"], 0.0);
    assert_eq!(gate["threshold_label"], "error");
    assert_eq!(report["gate_outcomes"]["parse-error"]["status"], "pass");
    let visibility = &report["gate_outcomes"]["visibility-findings"];
    assert_eq!(visibility["status"], "fail");
    assert_eq!(visibility["enforced"], false);
}

#[test]
fn json_report_for_a_clean_workspace() {
    let fixture = Fixture::new("ws-ok");
    let result = check(&fixture, &["--format", "json", "--quiet", "--report-only"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_ok_report(&result.json());
    assert_eq!(result.stderr, "");
}

#[test]
fn human_summary_and_progress() {
    let fixture = Fixture::new("ws-ok");
    let loud = check(&fixture, &["--report-only"]);
    assert_eq!(loud.code, 0, "{}", loud.stderr);
    assert!(
        loud.stdout.contains("2 members, 3 targets"),
        "{}",
        loud.stdout
    );
    assert!(loud.stdout.contains("1 issue\n"), "{}", loud.stdout);
    assert!(
        loud.stdout.contains("Health (rust): 85.0 (A)"),
        "{}",
        loud.stdout
    );
    assert!(
        loud.stdout.contains("\n== duplication ==\n"),
        "{}",
        loud.stdout
    );
    // One gate block for the run, not one for each check.
    assert_eq!(loud.stdout.matches("Gates:").count(), 1, "{}", loud.stdout);
    assert!(
        loud.stdout.contains("error-severity-findings: pass"),
        "{}",
        loud.stdout
    );
    assert!(
        loud.stderr
            .contains("Resolving the workspace with cargo metadata"),
        "{}",
        loud.stderr
    );

    let quiet = check(&fixture, &["--quiet", "--report-only"]);
    assert_eq!(quiet.code, 0);
    assert_eq!(quiet.stdout, loud.stdout);
    assert_eq!(quiet.stderr, "");
}

/// The checks of `check` run in parallel threads, so a start line does not
/// show when the phase before it ended. Each phase writes its time when it
/// ends (fallow-rs/cargo-fallow#147).
#[test]
fn each_phase_of_check_writes_its_time_to_stderr() {
    let fixture = Fixture::new("ws-structure");
    let run = check(&fixture, &["--format", "json"]);
    for phase in [
        "Resolving the workspace with cargo metadata",
        "Parsing target root files",
        "Building the module graph",
        "Checking the dependencies",
        "Walking the module trees",
        "Checking the visibility",
        "Checking the boundary rules",
        "Reading the source files",
        "Measuring the files",
        "Measuring the complexity",
        "Finding clones",
    ] {
        let done = format!("{phase}: ");
        let line = run
            .stderr
            .lines()
            .find(|line| line.starts_with(&done))
            .unwrap_or_else(|| panic!("no time for `{phase}`:\n{}", run.stderr));
        let time = line
            .strip_prefix(&done)
            .and_then(|rest| rest.strip_suffix(" s"))
            .and_then(|seconds| seconds.parse::<f64>().ok());
        assert!(time.is_some(), "{line}");
    }
    // The time lines go to stderr, so the report stays the same.
    let quiet = check(&fixture, &["--format", "json", "--quiet"]);
    assert_eq!(quiet.stdout, run.stdout);
}

#[test]
fn standalone_static_command_writes_phase_times_unless_quiet() {
    let fixture = Fixture::new("ws-structure");
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("the path is UTF-8");
    let timed = run(
        cargo_fallow(),
        &[
            "dead-code",
            "--only-rules",
            "files",
            "--manifest-path",
            manifest,
            "--format",
            "json",
        ],
    );
    assert_eq!(timed.code, 0);
    assert!(
        timed.stderr.lines().any(|line| {
            line.strip_prefix("Walking the module trees: ")
                .and_then(|rest| rest.strip_suffix(" s"))
                .and_then(|seconds| seconds.parse::<f64>().ok())
                .is_some()
        }),
        "expected timed phase on stderr:\n{}",
        timed.stderr
    );
    let quiet = run(
        cargo_fallow(),
        &[
            "dead-code",
            "--only-rules",
            "files",
            "--manifest-path",
            manifest,
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(quiet.code, 0);
    assert!(quiet.stderr.is_empty(), "{}", quiet.stderr);
    assert_eq!(quiet.stdout, timed.stdout);
}

/// The `(rule, level)` pairs of the SARIF results, sorted.
fn sarif_levels(log: &Value) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = log["runs"][0]["results"]
        .as_array()
        .expect("the results")
        .iter()
        .map(|result| {
            let text = |key: &str| result[key].as_str().unwrap_or_default().to_owned();
            (text("ruleId"), text("level"))
        })
        .collect();
    pairs.sort();
    pairs
}

#[test]
fn each_sarif_level_follows_the_severity_of_its_finding() {
    let fixture = Fixture::new("ws-structure");
    let json = check(&fixture, &["--format", "json", "--quiet"]).json();
    let mut wanted: Vec<(String, String)> = json["findings"]
        .as_array()
        .expect("the findings")
        .iter()
        .map(|finding| {
            let level = match finding["severity"].as_str() {
                Some("error") => "error",
                _ => "warning",
            };
            let rule = finding["rule"].as_str().unwrap_or_default();
            (rule.to_owned(), level.to_owned())
        })
        .collect();
    wanted.sort();
    assert!(wanted.iter().any(|(_, level)| level == "error"), "{json:#}");
    // Report-only: each gate is not enforced.
    let sarif = check(&fixture, &["--format", "sarif", "--quiet", "--report-only"]).json();
    assert_eq!(sarif_levels(&sarif), wanted, "{sarif:#}");
    // Enforced gates do not change the level of a finding.
    let enforced = check(&fixture, &["--format", "sarif", "--quiet"]).json();
    assert_eq!(sarif_levels(&enforced), wanted, "{enforced:#}");
}

#[test]
fn sarif_log_for_a_clean_workspace() {
    let fixture = Fixture::new("ws-ok");
    let result = check(&fixture, &["--format", "sarif", "--quiet", "--report-only"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let log = result.json();
    assert_eq!(log["version"], "2.1.0");
    assert!(
        log["$schema"]
            .as_str()
            .is_some_and(|uri| uri.contains("sarif"))
    );
    let run = &log["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "cargo-fallow");
    assert_eq!(run["tool"]["driver"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "dead-public");
    assert_eq!(run["results"].as_array().map(Vec::len), Some(1));
    assert_eq!(run["results"][0]["level"], "error");
    assert_eq!(run["invocations"][0]["executionSuccessful"], true);
    let notes = &run["invocations"][0]["toolExecutionNotifications"];
    assert_eq!(notes[0]["descriptor"]["id"], "visibility-findings");
}

#[test]
fn default_run_enforces_the_gate_of_each_check_that_ran() {
    let fixture = Fixture::new("ws-ok");
    let result = check(&fixture, &["--format", "json", "--quiet"]);
    assert_eq!(result.code, 1, "{}", result.stderr);
    let gates = result.json()["gate_outcomes"].clone();
    for name in [
        "boundary-violations",
        "duplication-findings",
        "error-severity-findings",
        "health-findings",
        "visibility-findings",
    ] {
        assert_eq!(gates[name]["enforced"], true, "{name}");
    }
    assert_eq!(gates["parse-error"]["enforced"], false);
    // `size` has no old version to compare with in a bare run.
    assert_eq!(gates["file-growth"]["status"], "skipped");
}

#[test]
fn skip_analyses_leaves_an_analysis_and_its_gates_out() {
    let fixture = Fixture::new("ws-ok");
    let result = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--skip-analyses",
            "dead-code",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let report = result.json();
    assert!(report["gate_outcomes"]["visibility-findings"].is_null());
    assert!(report["sections"]["visibility"].is_null());
    assert_eq!(report["total_issues"], 0);
    assert!(report["health"]["penalties"]["dead_public"].is_null());
}

#[test]
fn only_analyses_runs_the_named_analyses() {
    let fixture = Fixture::new("ws-ok");
    let result = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--only-analyses",
            "duplication",
        ],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let report = result.json();
    assert_eq!(
        report["checks"],
        serde_json::json!(["parse", "duplication"])
    );
    let gates: Vec<&String> = report["gate_outcomes"]
        .as_object()
        .expect("gate_outcomes is an object")
        .keys()
        .collect();
    assert_eq!(gates, ["duplication-findings", "parse-error"]);
    assert_eq!(
        report["health"]["penalties"],
        serde_json::json!({ "duplication": 0.0 })
    );
}

#[test]
fn a_partial_run_has_no_score_and_names_the_missing_checks() {
    let fixture = Fixture::new("ws-ok");
    let report = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--offline",
            "--report-only",
            "--only-analyses",
            "dead-code",
        ],
    )
    .json();
    let health = &report["health"];
    assert!(health.get("score").is_none(), "{health}");
    assert!(health.get("grade").is_none(), "{health}");
    assert_eq!(
        health["missing_checks"],
        serde_json::json!(["boundaries", "size", "complexity", "duplication"])
    );
    assert_eq!(health["penalties"]["dead_public"], 15.0);
    let human = check(
        &fixture,
        &[
            "--quiet",
            "--offline",
            "--report-only",
            "--only-analyses",
            "dead-code",
        ],
    )
    .stdout;
    assert!(
        human.contains(
            "Health (rust): no score. The run did not include boundaries, size, complexity, duplication."
        ),
        "{human}"
    );
}

#[test]
fn a_skipped_analysis_takes_the_score_and_a_run_without_penalties_has_no_health() {
    let fixture = Fixture::new("ws-ok");
    let report = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--offline",
            "--report-only",
            "--skip-analyses",
            "duplication",
        ],
    )
    .json();
    let health = &report["health"];
    assert!(health.get("score").is_none(), "{health}");
    assert_eq!(health["missing_checks"], serde_json::json!(["duplication"]));
    let report = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--only-analyses",
            "test-integrity",
        ],
    )
    .json();
    assert!(report.get("health").is_none(), "{report}");
}

#[test]
fn only_and_skip_that_leave_no_analysis_exit_2() {
    let fixture = Fixture::new("ws-ok");
    let result = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--skip-analyses",
            "dead-code,duplication,health,architecture,test-integrity",
        ],
    );
    assert_json_error(&result, "CARGO_FALLOW_INVALID_ARGUMENT");
}

/// The JSON report and the SARIF results of bare `cargo fallow`, and of each
/// subcommand, on one fixture.
fn assert_combined_equals_single(fixture: &str) {
    let fixture = Fixture::new(fixture);
    let combined = check(&fixture, &["--format", "json", "--quiet", "--report-only"]).json();
    let sarif = check(&fixture, &["--format", "sarif", "--quiet", "--report-only"]).json();
    let issues = check(
        &fixture,
        &["--format", "codeclimate", "--quiet", "--report-only"],
    )
    .json();
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("the path is UTF-8");
    let sub = |cmd: &str, fmt: &str| {
        run(
            cargo_fallow(),
            &[
                cmd,
                "--manifest-path",
                manifest,
                "--format",
                fmt,
                "--quiet",
                "--report-only",
            ],
        )
        .json()
    };

    let dead_code = sub("dead-code", "json");
    for name in ["deps", "files", "visibility"] {
        assert_eq!(
            combined["sections"][name], dead_code["sections"][name],
            "{name}"
        );
    }
    assert_eq!(
        combined["sections"]["boundaries"],
        sub("architecture", "json"),
        "architecture"
    );
    let health = sub("health", "json");
    for name in ["size", "complexity"] {
        assert_eq!(
            combined["sections"][name], health["sections"][name],
            "{name}"
        );
    }
    assert_eq!(
        combined["sections"]["duplication"],
        sub("duplication", "json"),
        "duplication"
    );

    let mut single_results = Vec::new();
    for cmd in ["dead-code", "architecture", "health", "duplication"] {
        let doc = sub(cmd, "sarif");
        single_results.extend(
            doc["runs"][0]["results"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
    }

    assert_eq!(sarif["runs"][0]["results"], Value::Array(single_results));
    let total = combined["total_issues"].as_u64().map(|n| n as usize);
    assert_eq!(issues.as_array().map(Vec::len), total);
    let mut fingerprints: Vec<&str> = issues
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|issue| issue["fingerprint"].as_str())
        .collect();
    fingerprints.sort_unstable();
    fingerprints.dedup();
    assert_eq!(
        Some(fingerprints.len()),
        total,
        "each fingerprint is unique"
    );
}

#[test]
fn combined_report_equals_the_single_commands() {
    assert_combined_equals_single("ws-structure");
}

#[test]
fn codeclimate_report_has_one_issue_for_each_finding_with_a_stable_fingerprint() {
    let fixture = Fixture::new("ws-ok");
    let first = check(
        &fixture,
        &["--format", "codeclimate", "--quiet", "--report-only"],
    );
    assert_eq!(first.code, 0, "{}", first.stderr);
    let issues = first.json();
    assert_eq!(issues.as_array().map(Vec::len), Some(1));
    let issue = &issues[0];
    assert_eq!(issue["type"], "issue");
    assert_eq!(issue["check_name"], "fallow/dead-public");
    assert_eq!(issue["categories"], serde_json::json!(["Bug Risk"]));
    assert_eq!(issue["severity"], "minor");
    assert_eq!(issue["location"]["path"], "crates/alpha-lib/src/lib.rs");
    assert_eq!(issue["location"]["lines"]["begin"], 4);
    let json = check(&fixture, &["--format", "json", "--quiet", "--report-only"]).json();
    assert_eq!(issue["fingerprint"], json["findings"][0]["id"]);
    let second = check(
        &fixture,
        &["--format", "codeclimate", "--quiet", "--report-only"],
    );
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn each_single_command_writes_codeclimate() {
    let fixture = Fixture::new("ws-ok");
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("the path is UTF-8");
    for name in ["dead-code", "architecture", "health", "duplication"] {
        let result = run(
            cargo_fallow(),
            &[
                name,
                "--manifest-path",
                manifest,
                "--format",
                "codeclimate",
                "--quiet",
                "--report-only",
            ],
        );
        assert_eq!(result.code, 0, "{name}: {}", result.stderr);
        let expected = usize::from(name == "dead-code");
        assert_eq!(
            result.json().as_array().map(Vec::len),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn parse_error_is_reported_but_not_enforced_by_default() {
    let fixture = Fixture::new("ws-parse-error");
    let result = check(&fixture, &["--format", "json", "--quiet", "--report-only"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let gate = &result.json()["gate_outcomes"]["parse-error"];
    assert_eq!(gate["status"], "fail");
    assert_eq!(gate["enforced"], false);
    assert_eq!(gate["observed"], 1.0);
}

#[test]
fn enforced_parse_error_exits_1_in_json() {
    let fixture = Fixture::new("ws-parse-error");
    let result = check(
        &fixture,
        &["--format", "json", "--quiet", "--fail-on-parse-error"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    let gate = &result.json()["gate_outcomes"]["parse-error"];
    assert_eq!(gate["status"], "fail");
    assert_eq!(gate["enforced"], true);
    assert_eq!(
        gate["files"],
        serde_json::json!([{ "path": "broken/src/lib.rs", "error_count": 3, "panicked": false }])
    );
}

#[test]
fn enforced_parse_error_exits_1_in_human_and_sarif() {
    let fixture = Fixture::new("ws-parse-error");
    let human = check(&fixture, &["--quiet", "--fail-on-parse-error"]);
    assert_eq!(human.code, 1, "{}", human.stderr);
    assert!(
        human.stdout.contains("parse-error: fail (1 file)"),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains("broken/src/lib.rs"),
        "{}",
        human.stdout
    );

    let sarif = check(
        &fixture,
        &["--format", "sarif", "--quiet", "--fail-on-parse-error"],
    );
    assert_eq!(sarif.code, 1, "{}", sarif.stderr);
    assert_eq!(sarif.json()["version"], "2.1.0");
}

#[test]
fn sarif_log_shows_each_file_of_a_failed_gate() {
    let fixture = Fixture::new("ws-parse-error");
    for (flags, level) in [
        (&["--fail-on-parse-error"][..], "error"),
        (&["--report-only"][..], "warning"),
    ] {
        let mut args = vec!["--format", "sarif", "--quiet"];
        args.extend_from_slice(flags);
        let result = check(&fixture, &args);
        let run = &result.json()["runs"][0];
        assert_eq!(
            run["results"],
            serde_json::json!([{
                "ruleId": "parse-error",
                "level": level,
                "message": { "text": "The file does not parse." },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": "broken/src/lib.rs" }
                    }
                }]
            }]),
            "{flags:?}"
        );
        assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "parse-error");
        let invocation = &run["invocations"][0];
        assert_eq!(invocation["executionSuccessful"], true);
        let notification = &invocation["toolExecutionNotifications"][0];
        assert_eq!(notification["level"], level);
        assert_eq!(notification["descriptor"]["id"], "parse-error");
    }
}

#[test]
fn unreadable_root_file_is_a_warning_and_not_a_parse_error() {
    // A source file that is not UTF-8 cannot be read as Rust source. The
    // gate contract has no reason for such a file, so the gate does not
    // judge it, the same as fallow with `source-read-failure`.
    let fixture = Fixture::package(&[("src/lib.rs", &[0xff, 0xfe, 0x00])]);
    let result = check(
        &fixture,
        &["--format", "json", "--quiet", "--fail-on-parse-error"],
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    let gate = &result.json()["gate_outcomes"]["parse-error"];
    assert_eq!(gate["status"], "pass");
    assert_eq!(gate["observed"], 0.0);
    assert!(gate["files"].is_null(), "{gate}");
    assert!(
        result.stderr.contains(
            "warning: cannot read `src/lib.rs`, so the parse-error gate does not judge it:"
        ),
        "{}",
        result.stderr
    );
}

/// Repeats `open`, then `middle`, then `close`, each `depth` times.
fn nested(open: &str, middle: &str, close: &str, depth: usize) -> Vec<u8> {
    format!("{}{middle}{}\n", open.repeat(depth), close.repeat(depth)).into_bytes()
}

/// A `type` item with `depth` levels of `Box<`.
fn nested_type(depth: usize) -> Vec<u8> {
    nested("type T = ", "", "", 1)
        .into_iter()
        .chain(nested("Box<", "u8", ">", depth))
        .chain(*b";\n")
        .collect()
}

#[test]
fn nesting_over_the_limit_is_too_deep_for_valid_and_invalid_source() {
    let unclosed = nested("type T = ", "", "", 1)
        .into_iter()
        .chain(nested("&", "", "", 20_000))
        .collect::<Vec<u8>>();
    for source in [nested_type(2000), unclosed] {
        let fixture = Fixture::package(&[("src/lib.rs", &source)]);
        let result = check(
            &fixture,
            &["--format", "json", "--quiet", "--fail-on-parse-error"],
        );
        assert_eq!(result.code, 1, "{}", result.stderr);
        let gate = &result.json()["gate_outcomes"]["parse-error"];
        assert_eq!(
            gate["files"],
            serde_json::json!([{
                "path": "src/lib.rs",
                "error_count": 1,
                "panicked": true,
                "reason": "nesting-too-deep",
            }])
        );
    }
}

#[test]
fn deep_tree_from_an_operator_chain_is_too_deep_and_does_not_abort() {
    let source = format!("fn f() -> u32 {{ 1{} }}\n", " + 1".repeat(20_000));
    let fixture = Fixture::package(&[("src/lib.rs", source.as_bytes())]);
    let result = check(
        &fixture,
        &["--format", "json", "--quiet", "--fail-on-parse-error"],
    );
    assert_eq!(result.code, 1, "{}", result.stderr);
    let gate = &result.json()["gate_outcomes"]["parse-error"];
    assert_eq!(gate["files"][0]["reason"], "nesting-too-deep", "{gate}");
}

fn assert_json_error(result: &Run, code: &str) {
    assert_eq!(result.code, 2, "{}", result.stderr);
    let error = result.json();
    assert_eq!(error["error"], true);
    assert_eq!(error["exit_code"], 2);
    assert_eq!(error["code"], code);
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "{error}"
    );
}

#[test]
fn missing_manifest_exits_2_in_json() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let missing = dir.path().join("Cargo.toml");
    let missing = missing.to_str().expect("the path is UTF-8");
    let result = run(
        cargo_fallow(),
        &["--manifest-path", missing, "--format", "json", "--quiet"],
    );
    assert_json_error(&result, "CARGO_FALLOW_MANIFEST_NOT_FOUND");
}

#[test]
fn bad_manifest_exits_2_in_json() {
    let fixture = Fixture::new("bad-manifest");
    let result = check(&fixture, &["--format", "json", "--quiet"]);
    assert_json_error(&result, "CARGO_FALLOW_METADATA_FAILED");
}

#[test]
fn invalid_format_exits_2_in_json() {
    let result = run(cargo_fallow(), &["--format", "xml", "--format=json"]);
    assert_json_error(&result, "CARGO_FALLOW_INVALID_ARGUMENT");
}

#[test]
fn unknown_flag_exits_2_in_json() {
    let result = run(cargo_fallow(), &["--format", "json", "--bogus"]);
    assert_json_error(&result, "CARGO_FALLOW_INVALID_ARGUMENT");
}

#[test]
fn errors_go_to_stderr_in_human_and_sarif() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let missing = dir.path().join("Cargo.toml");
    let missing = missing.to_str().expect("the path is UTF-8");
    for format in ["human", "sarif"] {
        let result = run(
            cargo_fallow(),
            &["--manifest-path", missing, "--format", format, "--quiet"],
        );
        assert_eq!(result.code, 2, "{format}");
        assert!(
            result.stderr.contains("error:"),
            "{format}: {}",
            result.stderr
        );
        assert_eq!(result.stdout, "", "{format}");
    }
    let usage = run(cargo_fallow(), &["--format", "xml"]);
    assert_eq!(usage.code, 2);
    assert!(usage.stderr.contains("error:"), "{}", usage.stderr);
    assert_eq!(usage.stdout, "");
}

#[test]
fn help_and_version_exit_0() {
    let help = run(cargo_fallow(), &["--help"]);
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("--manifest-path"), "{}", help.stdout);
    let version = run(direct(), &["--version"]);
    assert_eq!(version.code, 0);
    assert!(
        version.stdout.contains(env!("CARGO_PKG_VERSION")),
        "{}",
        version.stdout
    );
}

#[test]
fn package_never_installs_a_binary_named_fallow() {
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .no_deps()
        .exec()
        .expect("read the metadata of this package");
    let package = metadata
        .root_package()
        .expect("the manifest has a root package");
    let bins: Vec<&str> = package
        .targets
        .iter()
        .filter(|target| target.is_bin())
        .map(|target| target.name.as_str())
        .collect();
    assert_eq!(bins, ["cargo-fallow"]);
}

const COMPLEX_MANIFEST: &str = "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[workspace.metadata.fallow.health]\nmax-cyclomatic = 1\n";
const COMPLEX_FN: &str = "pub fn f(a: u8) -> u8 { if a == 0 { 1 } else { 2 } }\n";

fn complexity_ids(source: &str) -> Vec<String> {
    let fixture = Fixture::package(&[
        ("Cargo.toml", COMPLEX_MANIFEST.as_bytes()),
        ("src/lib.rs", source.as_bytes()),
    ]);
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("the path is UTF-8");
    let report = run(
        cargo_fallow(),
        &[
            "health",
            "--only-rules",
            "complexity",
            "--report-only",
            "--manifest-path",
            manifest,
            "--format",
            "json",
            "--quiet",
        ],
    )
    .json();
    report["findings"]
        .as_array()
        .expect("findings is an array")
        .iter()
        .map(|finding| finding["id"].as_str().expect("id is a string").to_owned())
        .collect()
}

#[test]
fn a_finding_id_stays_when_a_line_above_changes() {
    let before = complexity_ids(COMPLEX_FN);
    let after = complexity_ids(&format!("// a new comment\n\n{COMPLEX_FN}"));
    assert_eq!(before.len(), 1);
    assert_eq!(before, after);
    // Two functions with one name in one file keep two ids.
    let twice = complexity_ids(&format!(
        "mod a {{ {COMPLEX_FN} }}\nmod b {{ {COMPLEX_FN} }}\n"
    ));
    assert_eq!(twice.len(), 2);
    assert_ne!(twice[0], twice[1]);
}

/// `public_items` counts an item for each crate that holds it, so `dead_public` does
/// the same. The report has one finding for the item.
#[test]
fn the_score_counts_a_dead_item_in_a_shared_file_for_each_crate() {
    let manifest = |name: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n"
        )
    };
    let (p, q) = (manifest("p"), manifest("q"));
    let lib = b"#[path = \"../../shared.rs\"]\npub mod shared;\n";
    let fixture = Fixture::package(&[
        (
            "Cargo.toml",
            b"[workspace]\nmembers = [\"p\", \"q\"]\nresolver = \"3\"\n",
        ),
        ("p/Cargo.toml", p.as_bytes()),
        ("q/Cargo.toml", q.as_bytes()),
        ("p/src/lib.rs", lib),
        ("q/src/lib.rs", lib),
        ("shared.rs", b"pub fn dead() {}\n"),
    ]);
    let args = ["--format", "json", "--quiet", "--offline", "--report-only"];
    let report = check(&fixture, &args).json();
    // The two `mod` lines, and one finding for `dead`.
    assert_eq!(report["total_issues"], 3, "{report:#}");
    assert_eq!(report["health"]["metrics"]["public_items"], 4);
    assert_eq!(report["health"]["metrics"]["dead_public"], 4);
}

#[test]
fn an_unused_workspace_dependency_does_not_count_against_member_dependencies() {
    let manifest = "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[workspace.dependencies]\nnothing-uses-this = \"1\"\n";
    let fixture = Fixture::package(&[
        ("Cargo.toml", manifest.as_bytes()),
        ("src/lib.rs", b"pub fn f() {}\n"),
    ]);
    let report = check(
        &fixture,
        &[
            "--format",
            "json",
            "--quiet",
            "--offline",
            "--report-only",
            "--only-analyses",
            "dead-code",
        ],
    )
    .json();
    let finding = &report["sections"]["deps"]["findings"][0];
    assert_eq!(finding["rule"], "unused-workspace-dependency");
    let health = &report["health"];
    assert_eq!(health["metrics"]["unused_deps"], 0);
    assert_eq!(health["metrics"]["declared_dependencies"], 0);
    assert_eq!(health["penalties"]["unused_deps"], 0.0);
}

#[test]
fn v4_global_short_flags_and_no_baseline_override() {
    for flag in ["-v", "-V", "--version"] {
        let out = run(direct(), &[flag]);
        assert_eq!(out.code, 0, "{flag}: {}", out.stderr);
        assert!(
            out.stdout.contains(env!("CARGO_PKG_VERSION")),
            "{flag}: {}",
            out.stdout
        );
    }

    let fixture = Fixture::new("ws-ok");
    let short = check(&fixture, &["-f", "json", "-q", "--report-only"]);
    assert_eq!(short.code, 0, "{}", short.stderr);
    assert_eq!(short.stderr, "");
    assert_eq!(short.json()["kind"], "combined");

    // Configure a baseline in Cargo.toml, then bypass it with `--no-baseline`.
    let base = fixture.dir.path().join("base.json");
    let base_str = base.to_str().expect("UTF-8");
    let saved = check(&fixture, &["-f", "json", "-q", "--save-baseline", base_str]);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    let manifest_path = fixture.manifest();
    let manifest = fs::read_to_string(&manifest_path).expect("read manifest");
    fs::write(
        &manifest_path,
        format!("{manifest}\n[workspace.metadata.fallow]\nbaseline = \"base.json\"\n"),
    )
    .expect("write manifest");

    let with_cfg = check(&fixture, &["-f", "json", "-q"]);
    assert_eq!(with_cfg.code, 0, "{}", with_cfg.stderr);
    assert_eq!(with_cfg.json()["total_issues"], 0);

    let bypassed = check(&fixture, &["-f", "json", "-q", "--no-baseline"]);
    assert_eq!(bypassed.code, 1, "{}", bypassed.stderr);
    assert_eq!(bypassed.json()["total_issues"], 1);
    assert!(bypassed.json().get("baseline").is_none());
}

#[test]
fn v4_gate_flags_cover_report_only_no_findings_gate_fail_on_findings_and_ci() {
    let manifest = "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[workspace.metadata.fallow.rules]\ndead-public = \"warn\"\n";
    let fixture = Fixture::package(&[
        ("Cargo.toml", manifest.as_bytes()),
        ("src/lib.rs", b"pub fn unused() {}\n"),
    ]);

    // Default enforces only errors, so a warn-only finding exits 0.
    let default = check(&fixture, &["-f", "json", "-q"]);
    assert_eq!(default.code, 0, "{}", default.stderr);
    assert_eq!(default.json()["total_issues"], 1);

    // `--fail-on-findings` promotes warnings to enforced failures (exit 1).
    let promoted = check(&fixture, &["-f", "json", "-q", "--fail-on-findings"]);
    assert_eq!(promoted.code, 1, "{}", promoted.stderr);

    // `--ci` implies `--format sarif --fail-on-findings --quiet`.
    let ci = check(&fixture, &["--ci"]);
    assert_eq!(ci.code, 1, "{}", ci.stderr);
    assert_eq!(ci.stderr, "");
    assert_eq!(ci.json()["version"], "2.1.0");

    // `--no-findings-gate` disables findings gates even for errors.
    let err_fixture = Fixture::new("ws-ok");
    let no_gate = check(&err_fixture, &["-f", "json", "-q", "--no-findings-gate"]);
    assert_eq!(no_gate.code, 0, "{}", no_gate.stderr);
    assert_eq!(no_gate.json()["total_issues"], 1);
}

#[test]
fn v4_duplication_modes_and_v3_mode_rejection() {
    let fixture = Fixture::new("ws-ok");
    let manifest = fixture.manifest();
    let manifest = manifest.to_str().expect("UTF-8");
    for mode in ["exact", "structural", "loose"] {
        let out = run(
            cargo_fallow(),
            &[
                "duplication",
                "--mode",
                mode,
                "--manifest-path",
                manifest,
                "-f",
                "json",
                "-q",
            ],
        );
        assert_eq!(out.code, 0, "{mode}: {}", out.stderr);
    }
    for (legacy, replacement) in [
        ("strict", "exact"),
        ("mild", "exact"),
        ("weak", "ignore-string-values"),
        ("semantic", "loose"),
    ] {
        let out = run(
            cargo_fallow(),
            &[
                "duplication",
                "--mode",
                legacy,
                "--manifest-path",
                manifest,
                "-f",
                "json",
                "-q",
            ],
        );
        assert_json_error(&out, "CARGO_FALLOW_INVALID_ARGUMENT");
        let help = out.json()["help"].as_str().unwrap_or_default().to_owned();
        assert!(help.contains(replacement), "{legacy}: {help}");
    }
}

#[test]
fn v4_removed_subcommands_flags_and_config_tables_emit_migration_hints() {
    for (args, expected_hint) in [
        (&["check"][..], "cargo fallow"),
        (&["deps"], "dead-code"),
        (&["files"], "dead-code"),
        (&["visibility"], "dead-code"),
        (&["boundaries"], "architecture"),
        (&["size"], "health"),
        (&["complexity"], "health"),
        (&["dupes"], "duplication"),
        (&["mutants"], "mutation"),
        (&["agent", "status"], "setup agent"),
        (&["hooks", "status"], "setup hooks"),
        (&["--only", "deps"], "--only-analyses"),
        (&["--skip", "deps"], "--skip-analyses"),
        (&["--fail-on-issues"], "--fail-on-findings"),
        (&["mutation", "--fail-on-survivors"], "default"),
        (&["duplication", "--fail-on-clones"], "default"),
        (&["architecture", "--fail-on-violations"], "default"),
        (&["health", "--fail-on-complexity"], "default"),
        (&["health", "--fail-on-growth"], "default"),
        (&["dead-code", "--kind", "dead-public"], "--only-rules"),
        (&["dead-code", "--production", "a:b"], "--production-bin"),
        (&["init", "--ci", "github"], "setup ci-template"),
    ] {
        let mut full = args.to_vec();
        full.extend(["-f", "json"]);
        let out = run(cargo_fallow(), &full);
        assert_json_error(&out, "CARGO_FALLOW_INVALID_ARGUMENT");
        let err = out.json();
        let combined = format!(
            "{} {}",
            err["message"].as_str().unwrap_or_default(),
            err["help"].as_str().unwrap_or_default()
        );
        assert!(
            combined.contains(expected_hint),
            "{args:?}: expected `{expected_hint}` in `{combined}`"
        );
    }

    for (legacy_table, body, expected_hint) in [
        ("dupes", "min-tokens = 30\n", "duplication"),
        ("size", "max-file-lines = 500\n", "health"),
        ("complexity", "max-cyclomatic = 10\n", "health"),
    ] {
        let manifest = format!(
            "[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[workspace.metadata.fallow.{legacy_table}]\n{body}"
        );
        let fixture = Fixture::package(&[
            ("Cargo.toml", manifest.as_bytes()),
            ("src/lib.rs", b"pub fn f() {}\n"),
        ]);
        let out = check(&fixture, &["-f", "json", "-q"]);
        assert_json_error(&out, "CARGO_FALLOW_INVALID_CONFIG");
        let err = out.json();
        let combined = format!(
            "{} {}",
            err["message"].as_str().unwrap_or_default(),
            err["help"].as_str().unwrap_or_default()
        );
        assert!(
            combined.contains(expected_hint),
            "{legacy_table}: expected `{expected_hint}` in `{combined}`"
        );
    }
}

#[test]
fn v4_review_regressions_parse_gate_stale_gate_badge_and_passthrough() {
    // 1. `architecture --fail-on-parse-error` and `duplication --fail-on-parse-error` enforce parse-error.
    let broken = Fixture::package(&[
        (
            "Cargo.toml",
            b"[package]\nname = \"broken\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        ),
        ("src/lib.rs", b"pub fn broken( {\n"),
    ]);
    let broken_manifest = broken.manifest();
    let broken_manifest = broken_manifest.to_str().expect("UTF-8 path");
    for sub in ["architecture", "duplication"] {
        let out = run(
            cargo_fallow(),
            &[
                sub,
                "--fail-on-parse-error",
                "--manifest-path",
                broken_manifest,
                "-f",
                "json",
                "-q",
            ],
        );
        assert_eq!(out.code, 1, "{sub}: {}", out.stdout);
        assert_eq!(
            out.json()["gate_outcomes"]["parse-error"]["status"],
            "fail",
            "{sub}: {}",
            out.stdout
        );
        assert_eq!(
            out.json()["gate_outcomes"]["parse-error"]["enforced"],
            true,
            "{sub}: {}",
            out.stdout
        );
    }

    // 2. `--fail-on-findings` promotes `stale-suppression` warnings to exit 1.
    let stale_ws = Fixture::package(&[
        (
            "Cargo.toml",
            b"[package]\nname = \"stale\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        ),
        (
            "src/lib.rs",
            b"// fallow-ignore-next-line dead-public\nfn private() {}\n",
        ),
    ]);
    let stale_manifest = stale_ws.manifest();
    let stale_manifest = stale_manifest.to_str().expect("UTF-8 path");
    let default_run = run(
        cargo_fallow(),
        &[
            "dead-code",
            "--only-rules",
            "visibility",
            "--manifest-path",
            stale_manifest,
            "-f",
            "json",
            "-q",
        ],
    );
    assert_eq!(default_run.code, 0, "warn stays 0: {}", default_run.stdout);
    let promoted = run(
        cargo_fallow(),
        &[
            "dead-code",
            "--only-rules",
            "visibility",
            "--fail-on-findings",
            "--manifest-path",
            stale_manifest,
            "-f",
            "json",
            "-q",
        ],
    );
    assert_eq!(
        promoted.code, 1,
        "promoted warn exits 1: {}",
        promoted.stdout
    );
}

#[test]
fn v4_badge_snapshot_and_passthrough_contracts() {
    let ok = Fixture::new("ws-ok");
    let ok_manifest = ok.manifest();
    let ok_manifest = ok_manifest.to_str().expect("UTF-8 path");
    let health_badge = run(
        cargo_fallow(),
        &[
            "health",
            "--manifest-path",
            ok_manifest,
            "-f",
            "badge",
            "-q",
        ],
    );
    assert_eq!(health_badge.code, 2, "{}", health_badge.stderr);
    let snap_path = ok.dir.path().join("snap.json");
    let snap_str = snap_path.to_str().expect("UTF-8 path");
    let snap_run = check(
        &ok,
        &[
            "--report-only",
            "--offline",
            "--save-snapshot",
            snap_str,
            "-f",
            "json",
            "-q",
        ],
    );
    assert_eq!(snap_run.code, 0, "{}", snap_run.stdout);
    let snap_doc: Value =
        serde_json::from_str(&fs::read_to_string(&snap_path).expect("read snapshot"))
            .expect("snapshot JSON");
    assert!(snap_doc["score"].is_number(), "{snap_doc:#}");

    // 4. `tests profile-runner` does not reject `--skip` as a removed flag.
    let passthrough = run(
        cargo_fallow(),
        &["tests", "profile-runner", "/bin/echo", "--skip", "x"],
    );
    assert!(
        !passthrough.stderr.contains("`--skip` was removed"),
        "passthrough intercepted: {}",
        passthrough.stderr
    );
}

fn saved_report(folder: &Path, args: &[&str]) -> Run {
    let mut command = cargo_fallow();
    command
        .current_dir(folder)
        .env("CARGO", "no-cargo-for-replay");
    command.args(["report", "--from", "saved.json"]);
    run(command, args)
}

#[test]
fn saved_formats_match_direct_output_without_a_workspace() {
    let fixture = Fixture::new("golden-findings");
    let folder = tempfile::tempdir().expect("create the report folder");
    let saved = check(&fixture, &["-f", "json"]);
    assert_eq!(saved.code, 1, "{}", saved.stderr);
    fs::write(folder.path().join("saved.json"), saved.stdout).expect("save the report");
    for format in [
        "sarif",
        "markdown",
        "codeclimate",
        "github-annotations",
        "github-summary",
        "pr-comment-github",
        "pr-comment-gitlab",
        "review-github",
        "review-gitlab",
    ] {
        let direct = check(&fixture, &["-f", format]);
        assert_eq!(direct.code, 1, "{format}: {}", direct.stderr);
        let replay = saved_report(folder.path(), &["-f", format]);
        assert_eq!(replay.code, 0, "{format}: {}", replay.stderr);
        assert_eq!(replay.stdout, direct.stdout, "{format}");
        if let Some(provider) = format.strip_prefix("review-") {
            let envelope = replay.json();
            assert_eq!(envelope["meta"]["provider"], provider);
            assert_eq!(envelope["meta"]["schema"], "fallow-review-envelope/v3");
            let first = &envelope["comments"][0];
            assert!(
                first["body"]
                    .as_str()
                    .expect("a comment")
                    .contains("fallow-fingerprint:v4:")
            );
            if provider == "github" {
                assert_eq!(envelope["event"], "COMMENT");
                assert_eq!(envelope["meta"]["check_conclusion"], "failure");
                assert_eq!(first["side"], "RIGHT");
            } else {
                assert_eq!(first["position"]["position_type"], "text");
                assert!(first["position"]["new_line"].is_number());
            }
        } else if format.starts_with("pr-comment-") {
            assert!(replay.stdout.starts_with("<!-- fallow-id: "));
        }
    }
    let human = saved_report(folder.path(), &[]);
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert!(human.stdout.contains("process-stays-a-leaf"));
    assert!(human.stdout.contains("Gates:"));
}

#[test]
fn saved_artifacts_preserve_the_full_report_and_redirect_only_primary_output() {
    let fixture = Fixture::new("golden-findings");
    let root = fixture.dir.path();
    let mut command = cargo_fallow();
    command.current_dir(root);
    let primary = run(
        command,
        &[
            "architecture",
            "-f",
            "markdown",
            "--json-file",
            "saved.json",
            "--sarif-file",
            "log.sarif",
        ],
    );
    assert_eq!(primary.code, 1, "{}", primary.stderr);
    assert_eq!(
        primary.stdout,
        check(&fixture, &["architecture", "-f", "markdown"]).stdout
    );
    let read = |file: &str| fs::read_to_string(root.join(file)).expect("read artifact");
    assert_eq!(
        read("log.sarif"),
        check(&fixture, &["architecture", "-f", "sarif"]).stdout
    );
    let replay = saved_report(
        root,
        &[
            "-f",
            "sarif",
            "-o",
            "copy.sarif",
            "--json-file",
            "full.json",
        ],
    );
    assert_eq!(replay.code, 0, "{}", replay.stderr);
    assert!(replay.stdout.is_empty());
    assert_eq!(read("copy.sarif"), read("log.sarif"));
    assert_eq!(read("full.json"), read("saved.json"));
    let lean = saved_report(
        root,
        &[
            "-f",
            "json",
            "--lean",
            "--pretty",
            "--output-file",
            "brief.json",
            "--sarif-file",
            "again.sarif",
        ],
    );
    assert_eq!(lean.code, 0, "{}", lean.stderr);
    assert!(lean.stdout.is_empty());
    assert_eq!(read("again.sarif"), read("log.sarif"));
    assert!(read("brief.json").contains("\n  \""));
    let brief: Value = serde_json::from_str(&read("brief.json")).expect("lean JSON");
    assert_eq!(brief["profile"], "lean");
    assert!(brief["findings"][0]["id"].is_string());
    assert!(brief.get("sections").is_none());
    assert!(brief.get("render").is_none());
}

#[test]
fn saved_lean_output_keeps_the_json_artifact_reusable() {
    let fixture = Fixture::new("ws-ok");
    let folder = tempfile::tempdir().expect("create the report folder");
    let mut command = cargo_fallow();
    command
        .current_dir(folder.path())
        .arg("--manifest-path")
        .arg(fixture.manifest());
    let brief = run(
        command,
        &["-f", "json", "--lean", "--json-file", "saved.json"],
    );
    assert_eq!(brief.code, 1, "{}", brief.stderr);
    assert_eq!(brief.stdout.lines().count(), 1);
    assert!(brief.json().get("sections").is_none());
    let full = saved_report(folder.path(), &["-f", "json", "--pretty"]);
    assert!(full.json()["sections"].is_object());
    assert_eq!(brief.json()["total_issues"], full.json()["total_issues"]);
    fs::write(folder.path().join("saved.json"), brief.stdout).expect("save lean output");
    let refused = saved_report(folder.path(), &["-f", "json"]);
    assert_eq!(refused.code, 2);
    assert_eq!(refused.json()["error"], true);
}

#[test]
fn saved_summaries_include_mutation_results_and_reject_other_input() {
    let fixture = Fixture::new("ws-ok");
    let folder = tempfile::tempdir().expect("create the report folder");
    let saved = check(&fixture, &["-f", "json", "--report-only"]);
    fs::write(folder.path().join("saved.json"), saved.stdout).expect("save the report");
    let mut mutation = serde_json::json!({
        "kind":"mutation", "language":"rust", "protocol_version":1, "schema_version":1,
        "total_issues":1, "summary":{"score":75.0,"killed":3,"survived":1,"no_coverage":0,"timeout":0,"pending":0},
        "gate_outcomes":{"surviving-mutants":{"status":"fail","enforced":true,"observed":1}},
    });
    fs::write(folder.path().join("mutants.json"), mutation.to_string())
        .expect("save mutation results");
    for format in [
        "pr-comment-github",
        "pr-comment-gitlab",
        "github-summary",
        "review-github",
    ] {
        let result = saved_report(
            folder.path(),
            &["-f", format, "--mutation-report", "mutants.json"],
        );
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(result.stdout.contains("75%"), "{format}: {}", result.stdout);
        assert!(result.stdout.contains("1 survived"));
        if format == "review-github" {
            assert_eq!(result.json()["meta"]["check_conclusion"], "failure");
        }
    }
    mutation["gate_outcomes"] = serde_json::json!({
        "surviving-mutants":{"status":"pass","enforced":true,"observed":0},
        "uncovered-mutants":{"status":"fail","enforced":true,"observed":1},
    });
    fs::write(folder.path().join("mutants.json"), mutation.to_string())
        .expect("save mutation results with an uncovered mutant");
    let uncovered = saved_report(
        folder.path(),
        &["-f", "review-github", "--mutation-report", "mutants.json"],
    );
    assert_eq!(uncovered.json()["meta"]["check_conclusion"], "failure");
    fs::copy(
        folder.path().join("saved.json"),
        folder.path().join("other.json"),
    )
    .expect("copy the static report");
    let invalid = saved_report(
        folder.path(),
        &["-f", "github-summary", "--mutation-report", "other.json"],
    );
    assert_eq!(invalid.code, 2);
    assert!(invalid.stderr.contains("other.json:"));
    assert!(!invalid.stderr.contains("saved.json:"));
}

#[test]
fn saved_artifacts_do_not_replace_other_inputs_or_outputs() {
    let dir = tempfile::tempdir().expect("create an empty folder");
    for flag in [
        "--save-baseline",
        "--baseline",
        "--save-snapshot",
        "--trend-from",
        "--coverage",
        "--sarif-file",
    ] {
        let mut command = cargo_fallow();
        command.current_dir(dir.path());
        let result = run(command, &[flag, "./data.json", "--json-file", "data.json"]);
        assert_eq!(result.code, 2, "{flag}");
        assert!(
            result.stderr.contains("distinct paths"),
            "{flag}: {}",
            result.stderr
        );
        assert!(!dir.path().join("data.json").exists());
    }
}

#[test]
fn an_output_does_not_replace_an_input_of_the_workspace() {
    let manifest = b"[package]\nname = \"single\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace.metadata.fallow]\nbaseline = \"known.json\"\n";
    let fixture = Fixture::package(&[("Cargo.toml", manifest), ("src/lib.rs", b"")]);
    let root = fixture.dir.path();
    let fallow = |args: &[&str]| {
        let mut command = cargo_fallow();
        command.current_dir(root);
        run(command, args)
    };
    let saved = fallow(&["--save-baseline", "known.json"]);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    let baseline = fs::read(root.join("known.json")).expect("read the baseline");
    let refuse = |args: &[&str]| {
        let result = fallow(args);
        assert_eq!(result.code, 2, "{args:?}: {}", result.stderr);
        assert_eq!(
            fs::read(root.join("known.json")).expect("read the baseline"),
            baseline,
            "{args:?}"
        );
    };
    refuse(&["--json-file", "src/../known.json"]);
    refuse(&["dead-code", "-o", "known.json"]);
    refuse(&["viz", "-o", "known.json"]);
    refuse(&["--save-snapshot", "missing/../known.json"]);
    refuse(&["--save-baseline", "new.json", "--json-file", "known.json"]);
    assert!(!root.join("new.json").exists());
    refuse(&["--save-baseline", "Cargo.toml"]);
    // `report` reads no workspace, so it looks for one near its outputs.
    let saved = fallow(&["--json-file", "saved.json"]);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    let report = ["report", "--from", "saved.json"];
    refuse(&[&report[..], &["--json-file", "known.json"]].concat());
    let outside = tempfile::tempdir().expect("create a folder with no workspace");
    fs::copy(root.join("saved.json"), outside.path().join("saved.json")).expect("copy the report");
    let known = root.join("known.json");
    let known = known.to_str().expect("UTF-8");
    let result = saved_report(outside.path(), &["-o", "ok.md", "-f", "markdown"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let mut command = cargo_fallow();
    command.current_dir(outside.path());
    let result = run(command, &[&report[..], &["--json-file", known]].concat());
    assert_eq!(result.code, 2, "{}", result.stderr);
    assert_eq!(fs::read(known).expect("read the baseline"), baseline);
    // Only the snapshot can replace the file of `--trend-from`.
    let trend = ["--save-snapshot", "trend.json", "--trend-from"];
    assert_eq!(fallow(&trend[..2]).code, 0);
    let snapshot = fs::read(root.join("trend.json")).expect("read the snapshot");
    refuse(&[
        "--save-baseline",
        "trend.json",
        "--trend-from",
        "trend.json",
    ]);
    assert_eq!(
        fs::read(root.join("trend.json")).expect("read the snapshot"),
        snapshot
    );
    let result = fallow(&[&trend[..], &["./trend.json"]].concat());
    assert_eq!(result.code, 0, "{}", result.stderr);
    #[cfg(unix)]
    {
        let null = "/dev/null";
        let result = fallow(&["--save-baseline", null, "--save-snapshot", null]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        fs::rename(root.join("Cargo.toml"), root.join("real.toml")).expect("move the manifest");
        std::os::unix::fs::symlink("real.toml", root.join("Cargo.toml")).expect("a link");
        refuse(&["--json-file", "real.toml"]);
        refuse(&[&report[..], &["-o", "real.toml", "-f", "markdown"]].concat());
        let kept = fs::read(root.join("real.toml")).expect("read the manifest");
        assert_eq!(kept, manifest);
    }
    // A workspace that Cargo cannot read does not stop `report`.
    fs::write(outside.path().join("Cargo.toml"), "[broken").expect("write a broken manifest");
    let mut command = cargo_fallow();
    command.current_dir(outside.path());
    let result = run(
        command,
        &[&report[..], &["--json-file", "new.json"]].concat(),
    );
    assert_eq!(result.code, 0, "{}", result.stderr);
    // The save replaces the configured baseline, and a free path is accepted.
    let saved = fallow(&["--save-baseline", "known.json", "--json-file", "ok.json"]);
    assert_eq!(saved.code, 0, "{}", saved.stderr);
    assert!(root.join("ok.json").exists());
}

#[test]
fn saved_viz_includes_resolved_imports_and_escapes_paths() {
    let fixture = Fixture::package(&[
        (
            "src/lib.rs",
            b"mod engine; pub fn run() { engine::work(); }",
        ),
        ("src/engine.rs", b"pub fn work() {}"),
    ]);
    let mut command = cargo_fallow();
    command.current_dir(fixture.dir.path());
    let result = run(command, &["viz", "-o", "map.html"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert!(result.stdout.is_empty());
    let html = fs::read_to_string(fixture.dir.path().join("map.html")).expect("read map");
    let (_, start) = html.split_once(r#"id="data">"#).expect("map data");
    let (encoded, _) = start.split_once("</script>").expect("end of map data");
    let data: Value = serde_json::from_str(encoded).expect("map JSON");
    let modules = data["modules"].as_array().expect("module list");
    let root = modules
        .iter()
        .find(|m| m["name"] == "single")
        .expect("root module");
    let import = root["imports"][0].as_u64().expect("an import");
    let engine = &modules[usize::try_from(import).expect("module index")];
    assert_eq!(engine["name"], "single::engine");
    assert_eq!(engine["paths"][0], "src/engine.rs");
    assert!(html.contains("addEventListener"));
    assert!(!html.contains("<script src="));
    assert!(!html.contains("innerHTML"));
    #[cfg(unix)]
    {
        let paths = Fixture::package(&[
            ("src/lib.rs", b"#[path = \"<img>&.rs\"] mod engine;"),
            ("src/<img>&.rs", b"pub fn work() {}"),
        ]);
        let escaped = check(&paths, &["viz"]);
        assert_eq!(escaped.code, 0, "{}", escaped.stderr);
        assert!(!escaped.stdout.contains("<img>"));
        assert!(escaped.stdout.contains(r"\u003cimg\u003e\u0026.rs"));
    }
}
