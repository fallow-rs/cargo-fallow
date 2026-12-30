//! Black-box tests of the `mutants` product surface: the exit codes, the formats,
//! the report contract, `--in-diff` and `--inspect`.
//!
//! The fixture has one known killed mutant and one known surviving mutant. Each
//! mutated process runs under the memory guard and a time limit. On Windows, which
//! has no probe for the guard, only the time limit applies.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::{Command as Process, Stdio};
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

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n";

/// `check` has the known killed mutant on line 3. `unseen` has the known surviving
/// mutant on line 8. `orphan` has a mutant that no test executes, on line 13.
const KNOWN: &str = r"/// Has a test.
pub fn check(a: u8) -> bool {
    a == 1
}

/// Has a test that sees no difference.
pub fn unseen(a: u8) -> bool {
    a == 2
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
        let _ = super::unseen(1);
    }
}
";

const ONLY_KILLED: &str = r"pub fn check(a: u8) -> bool {
    a == 1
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

fn fixture(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write the manifest");
    write_files(dir.path(), files);
    dir
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("a file has a parent")).expect("create the parent");
        fs::write(path, text).expect("write a file");
    }
}

/// The time limit of one run of the binary.
const RUN_TIMEOUT: Duration = Duration::from_secs(280);

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|err| {
            panic!(
                "{err}. Exit code: {:?}. No exit code means that a signal stopped the \
                     run, for example the {}-second timeout.\nstdout: {}\nstderr: {}",
                self.code,
                RUN_TIMEOUT.as_secs(),
                self.stdout,
                self.stderr
            )
        })
    }
}

/// One run at a time: each run has up to two test processes, and that is the
/// limit for this machine. `.config/nextest.toml` gives the same limit to nextest.
static ONE_RUN: Mutex<()> = Mutex::new(());

/// Runs `cargo-fallow mutants` on the manifest of `dir`.
fn mutants(dir: &Path, flags: &[&str]) -> Output {
    let _one_run = ONE_RUN.lock().unwrap_or_else(PoisonError::into_inner);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .env("MBX_DISABLE", "1")
        // An outer nextest run names its own profile, and a fixture has no such profile.
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a map from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .args(["mutation", "--quiet", "--jobs", "2", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .args(flags)
        .args(guard_flags(flags))
        .timeout(RUN_TIMEOUT)
        .output()
        .expect("the binary runs");
    Output {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The schema tier has exactly the mutants of the fixture comments.
const SCHEMA: [&str; 2] = ["--tier", "schema"];

fn with(flags: &[&'static str]) -> Vec<&'static str> {
    SCHEMA.iter().chain(flags).copied().collect()
}

fn by_status<'a>(report: &'a Value, status: &str) -> Vec<&'a Value> {
    report["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .filter(|mutant| mutant["status"] == status)
        .collect()
}

#[test]
fn survivors_exit_0_without_the_gate_and_1_with_the_gate_in_each_format() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let open = mutants(
        source.path(),
        &with(&["--format", "human", "--report-only"]),
    );
    assert_eq!(open.code, Some(0), "human: {}", open.stderr);
    assert_survivor_is_shown("human", &open, false);

    for format in ["human", "json", "sarif"] {
        let gated = mutants(source.path(), &with(&["--format", format]));
        assert_eq!(gated.code, Some(1), "{format}: {}", gated.stderr);
        assert_survivor_is_shown(format, &gated, true);
    }
}

#[test]
fn an_uncovered_mutant_fails_the_run_until_the_command_accepts_it() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let id = id_on_line(source.path(), 13);
    // The fixture has a survivor, so only the explicit gates can fail the run.
    let gated = mutants(
        source.path(),
        &with(&["--no-findings-gate", "--fail-on-no-coverage"]),
    );
    assert_eq!(gated.code, Some(1), "{}", gated.stderr);
    let accepted = mutants(
        source.path(),
        &[
            "--tier",
            "schema",
            "--format",
            "json",
            "--no-findings-gate",
            "--fail-on-timeout",
            "--fail-on-no-coverage",
            "--allow-no-coverage",
            &id,
        ],
    );
    assert_eq!(accepted.code, Some(0), "{}", accepted.stderr);
    let report = accepted.json();
    assert_eq!(by_status(&report, "no_coverage")[0]["accepted"], true);
    for gate in ["timed-out-mutants", "uncovered-mutants"] {
        assert_eq!(report["gate_outcomes"][gate]["status"], "pass", "{report}");
    }
}

fn assert_survivor_is_shown(format: &str, output: &Output, enforced: bool) {
    match format {
        "human" => {
            assert!(output.stdout.contains("src/lib.rs"), "{}", output.stdout);
            assert!(output.stdout.contains(":8:7"), "{}", output.stdout);
            let wanted = if enforced {
                "surviving-mutants: fail (1 file)\n"
            } else {
                "surviving-mutants: fail (1 file), not enforced\n"
            };
            assert!(output.stdout.contains(wanted), "{}", output.stdout);
        }
        "json" => {
            let gate = &output.json()["gate_outcomes"]["surviving-mutants"];
            assert_eq!(gate["status"], "fail", "{gate}");
            assert_eq!(gate["enforced"], enforced, "{gate}");
            assert_eq!(gate["observed"], 1.0, "{gate}");
            assert_eq!(gate["threshold"], 0.0, "{gate}");
            assert_eq!(gate["files"][0]["path"], "src/lib.rs", "{gate}");
            assert_eq!(gate["files"][0]["error_count"], 1, "{gate}");
        }
        _ => {
            let log = output.json();
            assert_eq!(log["version"], "2.1.0");
            let run = &log["runs"][0];
            assert_eq!(run["invocations"][0]["executionSuccessful"], true);
            let results = run["results"].as_array().expect("the results");
            assert_eq!(results.len(), 1, "{log}");
            let result = &results[0];
            assert_eq!(result["ruleId"], "surviving-mutants");
            // A survivor has the error severity, so its level does not follow the gate.
            assert_eq!(result["level"], "error");
            let location = &result["locations"][0]["physicalLocation"];
            assert_eq!(location["artifactLocation"]["uri"], "src/lib.rs");
            assert_eq!(location["region"]["startLine"], 8);
            assert_eq!(run["tool"]["driver"]["rules"][0]["id"], "surviving-mutants");
            let fingerprint = result["partialFingerprints"]["mutantId"].as_str();
            assert_eq!(fingerprint.map(str::len), Some(16), "{result}");
        }
    }
}

#[test]
fn a_killed_mutant_passes_the_gate_in_each_format() {
    let source = fixture(&[("src/lib.rs", ONLY_KILLED)]);
    for format in ["json", "sarif"] {
        let run = mutants(source.path(), &with(&["--format", format]));
        assert_eq!(run.code, Some(0), "{format}: {}", run.stderr);
        if format == "json" {
            let report = run.json();
            let gate = &report["gate_outcomes"]["surviving-mutants"];
            assert_eq!(gate["status"], "pass", "{report}");
            assert_eq!(report["summary"]["killed"], 1, "{report}");
            assert_eq!(report["total_issues"], 0, "{report}");
        } else {
            let log = run.json();
            let results = log["runs"][0]["results"].as_array().map(Vec::len);
            assert_eq!(results, Some(0), "{log}");
        }
    }
}

#[test]
fn invalid_input_exits_2_with_the_shared_error_in_each_format() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    for flags in [
        ["--package", "nope", "--format"],
        ["--inspect", "0000000000000001", "--format"],
        ["--inspect", "not-an-id", "--format"],
        ["--in-diff", "no-such-ref", "--format"],
    ] {
        for format in ["human", "sarif", "json"] {
            let mut all = flags.to_vec();
            all.push(format);
            let run = mutants(source.path(), &all);
            assert_eq!(run.code, Some(2), "{all:?}: {}", run.stderr);
            if format == "json" {
                let error = run.json();
                assert_eq!(error["error"], true, "{error}");
                assert_eq!(error["exit_code"], 2, "{error}");
                assert_eq!(error["code"], "CARGO_FALLOW_INVALID_ARGUMENT", "{error}");
                assert!(error["message"].is_string(), "{error}");
            } else {
                assert_eq!(run.stdout, "", "{all:?}");
                assert!(run.stderr.starts_with("error: "), "{}", run.stderr);
            }
        }
    }
}

#[test]
fn a_build_failure_exits_2_with_the_execution_code() {
    let source = fixture(&[("src/lib.rs", "pub fn broken( {")]);
    let run = mutants(source.path(), &with(&["--format", "json"]));
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_MUTATION_FAILED");
}

#[test]
fn inspect_conflicts_with_a_flag_of_a_run() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let run = mutants(
        source.path(),
        &[
            "--inspect",
            "0000000000000001",
            "--in-diff",
            "HEAD",
            "--format",
            "json",
        ],
    );
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
}

#[test]
fn json_has_the_report_contract_and_one_object_for_each_mutant() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let report = mutants(source.path(), &with(&["--format", "json", "--report-only"])).json();
    assert_eq!(report["schema_version"], 1, "{report}");
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"), "{report}");
    assert_eq!(report["kind"], "mutation", "{report}");
    assert_eq!(report["language"], "rust", "{report}");
    assert_eq!(report["package"], "fixture", "{report}");
    assert_eq!(report["package_version"], "0.1.0", "{report}");
    assert_eq!(report["total_issues"], 1, "{report}");
    let gate = &report["gate_outcomes"]["surviving-mutants"];
    assert_eq!(gate["status"], "fail", "{gate}");
    assert_eq!(gate["enforced"], false, "{gate}");

    let killed = by_status(&report, "killed");
    assert_eq!(killed.len(), 1, "{report}");
    let killed = killed[0];
    assert_eq!(killed["file"], "src/lib.rs");
    assert_eq!(killed["line"], 3);
    assert_eq!(killed["column"], 7);
    assert_eq!(killed["operator"], "relational-operator");
    assert_eq!(killed["replacement"], "!=");
    assert_eq!(killed["tier"], "schema");
    // The first run and the second look at the kill.
    assert_eq!(killed["tests_run"], 2);
    assert!(killed["duration_ms"].is_u64(), "{killed}");
    let id = killed["id"].as_str().expect("the id");
    assert_eq!(id.len(), 16, "{id}");
    assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()), "{id}");
    assert_eq!(killed["actions"], Value::Array(Vec::new()), "{killed}");

    let survived = by_status(&report, "survived");
    assert_eq!(survived.len(), 1, "{report}");
    let survived = survived[0];
    assert_eq!(survived["line"], 8);
    let action = &survived["actions"][0];
    assert_eq!(action["type"], "inspect-mutant", "{action}");
    assert_eq!(action["auto_fixable"], false, "{action}");
    assert!(action["description"].is_string(), "{action}");
    let command = action["command"].as_str().expect("the command");
    let id = survived["id"].as_str().expect("the id");
    let start = "cargo fallow mutation --package fixture --manifest-path ";
    assert!(command.starts_with(start), "{command}");
    assert!(command.ends_with(&format!(" --inspect {id}")), "{command}");

    let uncovered = by_status(&report, "no_coverage");
    assert_eq!(uncovered.len(), 1, "{report}");
    assert_eq!(uncovered[0]["line"], 13);
    assert_eq!(uncovered[0]["actions"][0]["type"], "inspect-mutant");
}

#[test]
fn two_runs_give_the_same_mutants_in_the_same_order() {
    let source = fixture(&[("src/lib.rs", "pub mod other;\n"), ("src/other.rs", KNOWN)]);
    let order = |report: &Value| -> Vec<(String, String)> {
        report["mutants"]
            .as_array()
            .expect("the mutants")
            .iter()
            .map(|mutant| (mutant["id"].to_string(), mutant["status"].to_string()))
            .collect()
    };
    let flags = ["--format", "json", "--no-retry"];
    let first = mutants(source.path(), &flags).json();
    let second = mutants(source.path(), &flags).json();
    assert!(!order(&first).is_empty(), "{first}");
    assert_eq!(order(&first), order(&second));
}

#[test]
fn human_output_has_the_summary_first_and_groups_survivors_by_file() {
    let source = fixture(&[
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/a.rs", KNOWN),
        ("src/b.rs", KNOWN),
    ]);
    let run = mutants(source.path(), &with(&["--report-only"]));
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let text = &run.stdout;
    assert!(!text.contains('\u{1b}'), "no color in a pipe: {text}");
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("cargo fallow mutation: fixture 0.1.0"),
        "{text}"
    );
    assert_eq!(
        lines.next(),
        Some("6 mutants, score 50.0%: 2 killed, 2 survived, 2 no coverage"),
        "{text}"
    );
    assert!(
        text.contains("test selection: 2 tests in the map"),
        "{text}"
    );
    let header = text.find("\nSurvived (2)\n").expect("the survivor header");
    let first = text.find("\n  src/a.rs\n    :8:7 relational-operator `a == 2` -> `!=` [");
    let second = text.find("\n  src/b.rs\n    :8:7 relational-operator `a == 2` -> `!=` [");
    let (first, second) = (first.expect("file a"), second.expect("file b"));
    assert!(header < first && first < second, "{text}");
    assert!(
        text.contains("Inspect a mutant: cargo fallow mutation --inspect <id>"),
        "{text}"
    );
}

#[test]
fn human_output_sorts_a_file_by_position_over_both_tiers() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let run = mutants(source.path(), &["--report-only"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let section = run
        .stdout
        .split("\nSurvived (")
        .nth(1)
        .and_then(|rest| rest.split("\n\n").next())
        .expect("the survivor section");
    let positions: Vec<&str> = section
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix(':'))
        .filter_map(|line| line.split(' ').next())
        .collect();
    // The rebuild mutants of the body start on line 7, before the schema mutant.
    assert_eq!(positions.last(), Some(&"8:7"), "{section}");
    assert!(positions.len() > 1, "{section}");
    assert!(positions[0].starts_with("7:"), "{section}");
}

#[test]
fn a_run_with_pending_mutants_warns_and_does_not_pass_the_gate() {
    let source = fixture(&[("src/lib.rs", ONLY_KILLED)]);
    let flags = with(&["--format", "json", "--max-mutants", "0"]);
    let run = mutants(source.path(), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    assert_eq!(report["summary"]["pending"], 1, "{report}");
    let gate = &report["gate_outcomes"]["surviving-mutants"];
    assert_eq!(gate["status"], "warn", "{report}");
}

#[test]
fn no_run_skips_the_gate() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let flags = with(&["--format", "json", "--no-run"]);
    let run = mutants(source.path(), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    let gate = &report["gate_outcomes"]["surviving-mutants"];
    assert_eq!(gate["status"], "skipped", "{report}");
}

/// The id of the mutant on `line`.
fn id_on_line(source: &Path, line: u64) -> String {
    let report = mutants(source, &with(&["--format", "json", "--no-run"])).json();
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
fn inspect_shows_the_mutation_and_the_tests_that_cover_it() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let before = fs::read_to_string(source.path().join("src/lib.rs")).expect("read the source");
    let id = id_on_line(source.path(), 8);

    // No run came first, so the command builds the map and keeps it.
    let report = mutants(source.path(), &["--inspect", &id, "--format", "json"]).json();
    assert_eq!(report["schema_version"], 1, "{report}");
    assert_eq!(report["kind"], "mutation-inspect", "{report}");
    assert_eq!(report["language"], "rust", "{report}");
    assert_eq!(report["package"], "fixture", "{report}");
    let mutant = &report["mutant"];
    assert_eq!(mutant["id"], id.as_str(), "{report}");
    assert_eq!(mutant["file"], "src/lib.rs");
    assert_eq!(mutant["line"], 8);
    assert_eq!(mutant["column"], 7);
    assert_eq!(mutant["tier"], "schema");
    assert_eq!(mutant["operator"], "relational-operator");
    assert_eq!(mutant["replacement"], "!=");
    assert_eq!(mutant["before"], "    a == 2", "{report}");
    assert_eq!(mutant["after"], "    a != 2", "{report}");
    let coverage = &report["coverage"];
    assert_eq!(coverage["map"], "built", "{report}");
    assert_eq!(coverage["state"], "covered", "{report}");
    let tests = coverage["tests"].as_array().expect("the tests");
    assert_eq!(tests.len(), 1, "{report}");
    let name = tests[0].as_str().expect("a name");
    assert!(name.ends_with("tests::check_works"), "{report}");

    // The second call reads the map. The human form shows the same facts.
    let again = mutants(source.path(), &["--inspect", &id, "--format", "json"]).json();
    assert_eq!(again["coverage"]["map"], "cached", "{again}");
    let human = mutants(source.path(), &["--inspect", &id]);
    let text = &human.stdout;
    assert_eq!(human.code, Some(0), "{}", human.stderr);
    assert!(text.contains(&format!("mutant {id}")), "{text}");
    assert!(text.contains("src/lib.rs:8:7"), "{text}");
    assert!(text.contains("-     a == 2\n"), "{text}");
    assert!(text.contains("+     a != 2\n"), "{text}");
    assert!(text.contains("tests::check_works"), "{text}");

    let after = fs::read_to_string(source.path().join("src/lib.rs")).expect("read the source");
    assert_eq!(before, after);
}

#[test]
fn inspect_reads_the_map_of_an_earlier_run() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let report = mutants(source.path(), &with(&["--format", "json"])).json();
    let action = &by_status(&report, "survived")[0]["actions"][0];
    let id = action["command"]
        .as_str()
        .and_then(|command| command.rsplit(' ').next())
        .expect("the id of the command");
    let inspected = mutants(source.path(), &["--inspect", id, "--format", "json"]).json();
    assert_eq!(inspected["coverage"]["map"], "cached", "{inspected}");
    assert_eq!(inspected["mutant"]["line"], 8, "{inspected}");
}

#[test]
fn inspect_says_when_no_test_executes_the_mutant() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let id = id_on_line(source.path(), 13);
    let report = mutants(source.path(), &["--inspect", &id, "--format", "json"]).json();
    assert_eq!(report["coverage"]["state"], "not_covered", "{report}");
    let tests = &report["coverage"]["tests"];
    assert_eq!(tests, &Value::Array(Vec::new()), "{report}");
    let human = mutants(source.path(), &["--inspect", &id]);
    assert!(
        human.stdout.contains("No test executes"),
        "{}",
        human.stdout
    );
}

#[test]
fn inspect_finds_a_mutant_in_any_member_without_a_package_flag() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
    )
    .expect("write the manifest");
    for (name, source) in [("a", ONLY_KILLED), ("b", KNOWN)] {
        let manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        write_files(
            dir.path(),
            &[
                (&format!("{name}/Cargo.toml"), &manifest),
                (&format!("{name}/src/lib.rs"), source),
            ],
        );
    }
    let flags = with(&["--package", "b", "--format", "json", "--no-run"]);
    let listed = mutants(dir.path(), &flags).json();
    let id = listed["mutants"][0]["id"].as_str().expect("an id");
    let report = mutants(dir.path(), &["--inspect", id, "--format", "json"]).json();
    assert_eq!(report["package"], "b", "{report}");
    assert_eq!(report["mutant"]["file"], "b/src/lib.rs", "{report}");
}

#[test]
fn sarif_is_not_a_format_of_inspect() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let id = id_on_line(source.path(), 3);
    let run = mutants(source.path(), &["--inspect", &id, "--format", "sarif"]);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(run.stderr.contains("SARIF"), "{}", run.stderr);
}

/// Runs git in `dir` with no state from the environment of the test.
fn git(dir: &Path, args: &[&str]) {
    let status = Process::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

fn repository(root: &Path) {
    fs::write(root.join(".gitignore"), "target\nCargo.lock\n").expect("write the ignore file");
    git(root, &["init", "-q"]);
    git(root, &["checkout", "-q", "-b", "main"]);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "first"]);
}

fn lines(report: &Value) -> Vec<u64> {
    report["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .filter_map(|mutant| mutant["line"].as_u64())
        .collect()
}

#[test]
fn in_diff_keeps_only_the_mutants_on_changed_lines() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    repository(source.path());
    let edited = KNOWN.replace("a == 2", "a == 9");
    fs::write(source.path().join("src/lib.rs"), edited).expect("edit the source");
    let flags = with(&["--format", "json", "--in-diff", "HEAD"]);
    let run = mutants(source.path(), &flags);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    let report = run.json();
    assert_eq!(lines(&report), [8], "{report}");
    assert_eq!(report["mutants"][0]["status"], "survived", "{report}");
    let scope = &report["in_diff"];
    assert_eq!(scope["ref"], "HEAD", "{report}");
    assert_eq!(scope["changed_files"], 1, "{report}");
    assert_eq!(scope["mutants_outside"], 2, "{report}");
    assert_eq!(scope["base"].as_str().map(str::len), Some(40), "{report}");
}

#[test]
fn in_diff_also_limits_the_rebuild_mutants() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    repository(source.path());
    let edited = KNOWN.replace("a == 2", "a == 9");
    fs::write(source.path().join("src/lib.rs"), edited).expect("edit the source");
    let flags = ["--format", "json", "--in-diff", "HEAD", "--no-run"];
    let report = mutants(source.path(), &flags).json();
    let all = mutants(source.path(), &["--format", "json", "--no-run"]).json();
    let total = all["mutants"].as_array().map_or(0, Vec::len);
    let kept = report["mutants"].as_array().map_or(0, Vec::len);
    assert!(kept > 1, "{report}");
    for mutant in report["mutants"].as_array().expect("the mutants") {
        let line = mutant["line"].as_u64().expect("a line");
        assert!((7..=9).contains(&line), "{mutant}");
        assert_eq!(mutant["item"], "fn unseen", "{mutant}");
    }
    // An operator that is not type-safe by construction also stays in the diff. In
    // a run of both tiers it is in the schema.
    let rebuild_operators = report["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .filter(|mutant| mutant["operator"] == "return-value")
        .count();
    assert!(rebuild_operators > 0, "{report}");
    assert_eq!(
        report["in_diff"]["mutants_outside"],
        total - kept,
        "{report}"
    );
}

#[test]
fn in_diff_with_no_changed_mutant_reports_nothing_and_builds_nothing() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    repository(source.path());
    let flags = with(&["--format", "json", "--in-diff", "HEAD"]);
    let run = mutants(source.path(), &flags);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let report = run.json();
    assert_eq!(lines(&report), Vec::<u64>::new(), "{report}");
    assert_eq!(report["in_diff"]["mutants_outside"], 3, "{report}");
    assert_eq!(report["baseline"]["clean"], Value::Null, "{report}");
    let gate = &report["gate_outcomes"]["surviving-mutants"];
    assert_eq!(gate["status"], "pass", "{report}");
    let human = mutants(source.path(), &with(&["--in-diff", "HEAD"]));
    let text = &human.stdout;
    assert!(text.contains("no mutant on a changed line"), "{text}");
}

#[test]
fn in_diff_uses_the_fork_point_and_sees_new_files() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    repository(source.path());
    git(source.path(), &["checkout", "-q", "-b", "feature"]);
    git(source.path(), &["checkout", "-q", "main"]);
    // A change on main after the fork is not a change of the branch.
    let on_main = KNOWN.replace("a == 3", "a == 7");
    fs::write(source.path().join("src/lib.rs"), on_main).expect("edit the source");
    git(source.path(), &["commit", "-q", "-a", "-m", "on main"]);
    git(source.path(), &["checkout", "-q", "feature"]);
    let on_branch = format!("pub mod fresh;\n{}", KNOWN.replace("a == 1", "a == 6"));
    fs::write(source.path().join("src/lib.rs"), on_branch).expect("edit the source");
    // No `git add`: an untracked file counts as changed.
    let fresh = "pub fn fresh(a: u8) -> bool {\n    a == 5\n}\n";
    write_files(source.path(), &[("src/fresh.rs", fresh)]);
    let flags = with(&["--format", "json", "--in-diff", "main", "--no-run"]);
    let report = mutants(source.path(), &flags).json();
    let found: Vec<(&str, u64)> = report["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .map(|mutant| {
            (
                mutant["file"].as_str().expect("a file"),
                mutant["line"].as_u64().expect("a line"),
            )
        })
        .collect();
    assert_eq!(found, [("src/fresh.rs", 2), ("src/lib.rs", 4)], "{report}");
    assert_eq!(report["in_diff"]["changed_files"], 2, "{report}");
}

#[test]
fn in_diff_paths_are_relative_to_the_workspace_in_a_larger_repository() {
    let outer = tempfile::tempdir().expect("create a temporary directory");
    let inner = outer.path().join("vendor/inner");
    fs::create_dir_all(inner.join("src")).expect("create the folders");
    fs::write(inner.join("Cargo.toml"), MANIFEST).expect("write the manifest");
    fs::write(inner.join("src/lib.rs"), KNOWN).expect("write the source");
    repository(outer.path());
    let edited = KNOWN.replace("a == 2", "a == 9");
    fs::write(inner.join("src/lib.rs"), edited).expect("edit the source");
    let flags = with(&["--format", "json", "--in-diff", "HEAD", "--no-run"]);
    let report = mutants(&inner, &flags).json();
    assert_eq!(lines(&report), [8], "{report}");
    assert_eq!(report["mutants"][0]["file"], "src/lib.rs", "{report}");
}

#[test]
fn in_diff_outside_a_repository_exits_2() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let run = mutants(source.path(), &["--in-diff", "main", "--format", "json"]);
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert_eq!(run.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
}

#[test]
fn a_ref_that_looks_like_a_flag_is_not_an_option_of_git() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    repository(source.path());
    let run = mutants(
        source.path(),
        &["--in-diff=--output=written", "--format", "json"],
    );
    assert_eq!(run.code, Some(2), "{}", run.stderr);
    assert!(!source.path().join("written").exists());
}

#[test]
fn a_list_has_compact_and_markdown_output_and_inspect_has_neither() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let compact = mutants(source.path(), &["--list", "--format", "compact"]);
    assert_eq!(compact.code, Some(0), "{}", compact.stderr);
    let markdown = mutants(source.path(), &["--list", "--format", "markdown"]);
    assert_eq!(markdown.code, Some(0), "{}", markdown.stderr);
    assert!(
        markdown.stdout.starts_with("## cargo fallow mutation: "),
        "{}",
        markdown.stdout
    );
    let id = id_on_line(source.path(), 3);
    for format in ["compact", "markdown"] {
        let run = mutants(source.path(), &["--inspect", &id, "--format", format]);
        assert_eq!(run.code, Some(2), "{format}: {}", run.stderr);
    }
}

/// A `cargo` on the `PATH` that writes its arguments and `CARGO_NET_OFFLINE` to
/// `cargo.log` and then runs the real `cargo`. Returns the path of that `cargo`.
fn logging_cargo(dir: &Path) -> std::path::PathBuf {
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("create the folder");
    sh_program(
        &bin.join("cargo"),
        &format!(
            "#!/bin/sh\necho \"$* net=$CARGO_NET_OFFLINE\" >> \"{}\"\nexec \"{real}\" \"$@\"\n",
            dir.join("cargo.log").display()
        ),
    )
}

/// Writes the lock file of the fixture, or removes it.
fn set_lock_file(root: &Path, present: bool) {
    let lock = root.join("Cargo.lock");
    if present {
        let text = "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n";
        fs::write(&lock, text).expect("write the lock file");
    } else {
        let _ = fs::remove_file(&lock);
    }
}

/// Runs `mutation` with `flag` and the logging `cargo`, and returns the logged
/// cargo calls.
fn cargo_calls(source: &Path, cargo: &Path, flag: &str) -> String {
    let bin = cargo.parent().expect("the folder of cargo");
    let log = bin.parent().expect("the tools folder").join("cargo.log");
    let _ = fs::remove_file(&log);
    let mut paths = vec![bin.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let _one_run = ONE_RUN.lock().unwrap_or_else(PoisonError::into_inner);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .env("MBX_DISABLE", "1")
        .env_remove("NEXTEST_PROFILE")
        // The cache of a fixture goes to the target folder. A shared folder of the
        // outer run gives a map from an earlier run.
        .env_remove("CARGO_TARGET_DIR")
        .env("PATH", std::env::join_paths(paths).expect("a valid PATH"))
        .env_remove("CARGO_NET_OFFLINE")
        .env("CARGO", cargo)
        .args([
            "mutation",
            "--quiet",
            "--jobs",
            "2",
            "--no-cache",
            "--format",
            "json",
        ])
        .arg(flag)
        .args(guard_flags(&[]))
        .arg("--manifest-path")
        .arg(source.join("Cargo.toml"))
        .timeout(RUN_TIMEOUT)
        .output()
        .expect("the binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{flag}: {stdout}{stderr}");
    fs::read_to_string(&log).expect("read the log")
}

/// Checks that each expected kind of cargo call ran.
fn assert_each_call_ran(flag: &str, lock_file: bool, calls: &str) {
    let mut starts = vec![
        "metadata",
        "test --no-run",
        "nextest list",
        "nextest run",
        "test --doc",
    ];
    if !lock_file {
        starts.push("generate-lockfile");
    }
    for start in starts {
        assert!(
            calls.lines().any(|line| line.starts_with(start)),
            "{flag}: no `{start}` call:\n{calls}"
        );
    }
}

/// Checks the flag and the offline setting of one logged cargo call.
fn assert_call_has_the_flag(flag: &str, line: &str) {
    let offline = flag != "--locked";
    let args: Vec<&str> = line.split(' ').collect();
    // Each call, also a test process that starts cargo, gets the offline
    // setting from the environment. The read of the workspace takes the flag
    // itself.
    let net = if offline { "net=true" } else { "net=" };
    assert!(
        args.contains(&net) || args.contains(&"--manifest-path"),
        "{flag}: `{line}`"
    );
    // A nextest run on the prepared binaries calls no cargo command, and
    // nextest refuses a cargo flag next to `--binaries-metadata`.
    if line.starts_with("nextest run") {
        return;
    }
    if line.starts_with("generate-lockfile") {
        // `--locked` refuses a new lock file, so only `--offline` goes there.
        assert_eq!(args.contains(&"--offline"), offline, "{flag}: `{line}`");
        assert!(
            !args.contains(&"--locked") && !args.contains(&"--frozen"),
            "{line}"
        );
        return;
    }
    assert!(args.contains(&flag), "{flag}: `{line}` has no `{flag}`");
}

#[test]
fn a_cargo_flag_reaches_each_cargo_call_in_the_copies() {
    let source = fixture(&[("src/lib.rs", ONLY_KILLED)]);
    let tools = tempfile::tempdir().expect("create a temporary directory");
    let cargo = logging_cargo(tools.path());
    for (flag, lock_file) in [("--frozen", false), ("--locked", true), ("--locked", false)] {
        set_lock_file(source.path(), lock_file);
        let calls = cargo_calls(source.path(), &cargo, flag);
        assert_each_call_ran(flag, lock_file, &calls);
        for line in calls.lines() {
            assert_call_has_the_flag(flag, line);
        }
    }
}

#[test]
fn excluding_each_survivor_passes_the_gate() {
    let source = fixture(&[("src/lib.rs", KNOWN)]);
    let survivor = id_on_line(source.path(), 8);

    let json_run = mutants(
        source.path(),
        &[
            "--tier",
            "schema",
            "--exclude",
            &survivor,
            "--format",
            "json",
        ],
    );
    assert_eq!(json_run.code, Some(0), "{}", json_run.stderr);
    let report = json_run.json();
    assert_eq!(report["total_issues"], 0, "{report}");
    assert_eq!(report["summary"]["killed"], 1, "{report}");
    assert_eq!(report["summary"]["survived"], 0, "{report}");
    assert_eq!(report["summary"]["excluded"], 1, "{report}");
    assert_eq!(report["summary"]["score"], 100.0, "{report}");
    assert_eq!(
        report["gate_outcomes"]["surviving-mutants"]["status"], "pass",
        "{report}"
    );
    let excluded = by_status(&report, "excluded");
    assert_eq!(excluded.len(), 1, "{report}");
    assert_eq!(excluded[0]["id"], survivor, "{report}");
    assert_eq!(excluded[0]["tests_run"], 0, "{report}");
    assert_eq!(excluded[0]["actions"], Value::Array(Vec::new()), "{report}");

    let human = mutants(
        source.path(),
        &[
            "--tier",
            "schema",
            "--exclude",
            &survivor,
            "--format",
            "human",
        ],
    );
    assert_eq!(human.code, Some(0), "{}", human.stderr);
    assert!(
        human
            .stdout
            .contains("3 mutants, score 100.0%: 1 killed, 1 no coverage, 1 excluded"),
        "{}",
        human.stdout
    );
    assert!(
        human.stdout.contains("surviving-mutants: pass"),
        "{}",
        human.stdout
    );
    assert!(!human.stdout.contains("Survived ("), "{}", human.stdout);
}

/// The exclusion of a later mutant at one site keeps the planned order.
#[test]
fn no_schema_gives_the_same_order_tiers_and_counts_in_a_list_and_a_run() {
    let colocated = fixture(&[(
        "src/lib.rs",
        "pub fn less(a: u8) -> bool {\n    a < 2\n}\n#[cfg(test)]\nmod t {\n    #[test]\n    fn ok() { assert!(super::less(1)); }\n}\n",
    )]);
    let listed = mutants(
        colocated.path(),
        &[
            "--list",
            "--tier",
            "schema",
            "--no-schema",
            "--format",
            "json",
        ],
    )
    .json();
    let list_ids: Vec<&str> = listed["mutants"]
        .as_array()
        .expect("the mutants")
        .iter()
        .map(|row| row["id"].as_str().expect("id"))
        .collect();
    assert!(list_ids.len() >= 2, "{listed}");
    let second = list_ids[1];
    let no_schema = mutants(
        colocated.path(),
        &[
            "--tier",
            "schema",
            "--no-schema",
            "--no-run",
            "--exclude",
            second,
            "--format",
            "json",
        ],
    );
    assert_eq!(no_schema.code, Some(0), "{}", no_schema.stderr);
    let no_schema = no_schema.json();
    let rows = no_schema["mutants"].as_array().expect("the mutants");
    let run_ids: Vec<&str> = rows
        .iter()
        .map(|row| row["id"].as_str().expect("id"))
        .collect();
    assert_eq!(run_ids, list_ids, "{no_schema}");
    assert_eq!(rows[1]["status"], "excluded", "{no_schema}");
    assert_eq!(rows[1]["tier"], "rebuild", "{no_schema}");
    for (row, planned) in rows
        .iter()
        .zip(listed["mutants"].as_array().expect("the mutants"))
    {
        assert_eq!(row["tier"], planned["tier"], "{listed} {no_schema}");
    }
    for tier in ["schema", "rebuild"] {
        assert_eq!(
            no_schema[tier]["candidates"], listed[tier]["candidates"],
            "{tier}: {listed} {no_schema}"
        );
    }
}

const KILL_MATRIX_LIB: &str = "\
pub fn flag(x: bool) -> bool {
    !x
}

pub fn other(x: bool) -> bool {
    !x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_both() {
        assert!(!flag(true));
        assert!(!other(true));
    }

    #[test]
    fn covers_flag_only() {
        assert!(!flag(true));
    }
}
";

#[test]
fn kill_matrix_records_each_killer_finds_candidates_and_respects_exclude() {
    let source = fixture(&[("src/lib.rs", KILL_MATRIX_LIB)]);
    let json_run = mutants(
        source.path(),
        &["--kill-matrix", "--report-only", "--format", "json"],
    );
    assert_eq!(
        json_run.code,
        Some(0),
        "{}\n{}",
        json_run.stdout,
        json_run.stderr
    );
    let report = json_run.json();
    assert_eq!(report["kill_matrix"]["status"], "complete", "{report}");
    assert_eq!(report["kill_matrix"]["reasons"], Value::Array(Vec::new()));
    assert_eq!(
        report["kill_matrix"]["candidates"],
        serde_json::json!(["fixture::fixture tests::covers_flag_only"])
    );
    let rows = report["mutants"].as_array().expect("the mutants");
    let flag_row = rows
        .iter()
        .find(|row| row["line"] == 2)
        .expect("flag mutant");
    let mut killers: Vec<&str> = flag_row["killers"]
        .as_array()
        .expect("killers")
        .iter()
        .map(|k| k.as_str().expect("killer name"))
        .collect();
    killers.sort_unstable();
    assert_eq!(
        killers,
        [
            "fixture::fixture tests::covers_both",
            "fixture::fixture tests::covers_flag_only",
        ]
    );

    let human = mutants(
        source.path(),
        &["--kill-matrix", "--report-only", "--format", "human"],
    );
    assert_eq!(human.code, Some(0), "{}\n{}", human.stdout, human.stderr);
    for needle in [
        "Kill matrix (complete): 2 tests with kills, 1 with a unique kill",
        "Redundant test candidates (1):",
        "  fixture::fixture tests::covers_flag_only (no own line)\n",
    ] {
        assert!(
            human.stdout.contains(needle),
            "missing `{needle}`:\n{}",
            human.stdout
        );
    }

    let other_id = rows
        .iter()
        .find(|row| row["line"] == 6)
        .and_then(|row| row["id"].as_str())
        .expect("other mutant");
    let excluded = mutants(
        source.path(),
        &[
            "--kill-matrix",
            "--report-only",
            "--exclude",
            other_id,
            "--format",
            "json",
        ],
    );
    assert_eq!(
        excluded.code,
        Some(0),
        "{}\n{}",
        excluded.stdout,
        excluded.stderr
    );
    // The map gives the tests that would run with the excluded mutant: only
    // those are in doubt, and the matrix stays complete for the rest.
    let excluded_matrix = &excluded.json()["kill_matrix"];
    assert_eq!(excluded_matrix["status"], "complete", "{excluded_matrix}");
    assert_eq!(excluded_matrix["reasons"], Value::Array(Vec::new()));
    assert_eq!(
        excluded_matrix["undecided"],
        serde_json::json!(["1 mutant was excluded"])
    );
    assert_eq!(
        excluded_matrix["inconclusive"],
        serde_json::json!(["fixture::fixture tests::covers_both"])
    );
    assert_eq!(
        excluded_matrix["candidates"],
        serde_json::json!(["fixture::fixture tests::covers_flag_only"])
    );
}

#[test]
fn from_report_runs_outside_workspace_and_enforces_format_and_json_errors() {
    let outside = tempfile::tempdir().expect("create a temporary directory");
    let report_path = outside.path().join("report.json");
    let saved = serde_json::json!({
        "kind": "mutants",
        "package": "demo",
        "package_version": "0.1.0",
        "extra_field": "kept",
        "kill_matrix": {
            "status": "complete",
            "reasons": [],
            "tests": [
                { "test": "demo::lib slow", "kills": ["m1", "m2"], "unique_kills": [], "time_ms": 500 },
                { "test": "demo::lib fast_a", "kills": ["m1"], "unique_kills": [], "time_ms": 2 },
                { "test": "demo::lib fast_b", "kills": ["m2"], "unique_kills": [], "time_ms": 3 }
            ],
            "coverage_without_kills": [],
            "candidates": ["demo::lib fast_a", "demo::lib fast_b", "demo::lib slow"],
            "own_lines": { "demo::lib slow": 0 }
        }
    });
    fs::write(&report_path, saved.to_string()).expect("write the saved report");

    let run_outside = |args: &[&str]| {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("the binary exists")
            .current_dir(outside.path())
            .arg("fallow")
            .arg("mutation")
            .args(args)
            .output()
            .expect("run cargo-fallow");
        Output {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    };

    let path_str = report_path.to_str().expect("UTF-8 path");
    let by_time = run_outside(&[
        "--from-report",
        path_str,
        "--weight",
        "time",
        "--format",
        "json",
    ]);
    assert_eq!(
        by_time.code,
        Some(0),
        "{}\n{}",
        by_time.stdout,
        by_time.stderr
    );
    let doc = by_time.json();
    assert_eq!(doc["extra_field"], "kept");
    // The saved report has no header, as a report of an older version.
    assert_eq!(doc["protocol_version"], 1);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(
        doc["type_aware"],
        serde_json::json!({ "enabled": false, "version": null })
    );
    assert_eq!(
        doc["kill_matrix"]["proposal"]["keep"],
        serde_json::json!(["demo::lib fast_a", "demo::lib fast_b"])
    );
    assert_eq!(doc["kill_matrix"]["proposal"]["weight"], "time");

    for format in [
        "sarif",
        "codeclimate",
        "compact",
        "markdown",
        "github-annotations",
        "github-summary",
        "badge",
    ] {
        let bad_fmt = run_outside(&["--from-report", path_str, "--format", format]);
        assert_eq!(bad_fmt.code, Some(2), "{format}: {}", bad_fmt.stderr);
    }

    let missing = outside.path().join("missing.json");
    let missing_err = run_outside(&[
        "--from-report",
        missing.to_str().expect("UTF-8 path"),
        "--format",
        "json",
    ]);
    assert_eq!(missing_err.code, Some(2));
    let err_doc = missing_err.json();
    assert_eq!(err_doc["exit_code"], 2);
    assert_eq!(err_doc["code"], "CARGO_FALLOW_INVALID_ARGUMENT");

    let empty_keep = run_outside(&["--from-report", path_str, "--keep", "", "--format", "json"]);
    assert_eq!(empty_keep.code, Some(2));
    let empty_keep_doc = empty_keep.json();
    assert_eq!(empty_keep_doc["exit_code"], 2);
    assert_eq!(empty_keep_doc["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
}

fn target_cache_workspace() -> TempDir {
    let ws = tempfile::tempdir().expect("create workspace tempdir");
    write_files(
        ws.path(),
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"shared\", \"crate_a\", \"crate_b\"]\nresolver = \"2\"\n",
            ),
            (
                "shared/Cargo.toml",
                "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
            ),
            (
                "shared/src/lib.rs",
                "pub fn offset(x: u8) -> u8 { x.wrapping_add(1) }\n",
            ),
            (
                "crate_a/Cargo.toml",
                "[package]\nname = \"crate_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\
                 [dependencies]\nshared = { path = \"../shared\" }\n",
            ),
            (
                "crate_a/src/lib.rs",
                "pub fn check_a(x: u8) -> bool { shared::offset(x) == 2 }\n\
                 #[cfg(test)]\nmod tests {\n\
                     #[test]\n    fn a_works() { assert!(super::check_a(1)); assert!(!super::check_a(2)); }\n\
                 }\n",
            ),
            (
                "crate_b/Cargo.toml",
                "[package]\nname = \"crate_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\
                 [dependencies]\nshared = { path = \"../shared\" }\ncrate_a = { path = \"../crate_a\" }\n",
            ),
            (
                "crate_b/src/lib.rs",
                "pub fn check_b(x: u8) -> bool { crate_a::check_a(1) && shared::offset(x) == 3 }\n\
                 #[cfg(test)]\nmod tests {\n\
                     #[test]\n    fn b_works() { assert!(super::check_b(2)); assert!(!super::check_b(1)); }\n\
                 }\n",
            ),
        ],
    );
    ws
}

fn find_rlib(cache: &Path, prefix: &str) -> (std::path::PathBuf, std::time::SystemTime) {
    let mut stack = vec![cache.join("debug")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read target cache dir") {
            let entry = entry.expect("read dir entry");
            let path = entry.path();
            if entry.file_type().expect("read file type").is_dir() {
                stack.push(path);
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(prefix) && name.ends_with(".rlib") {
                let mtime = entry
                    .metadata()
                    .expect("read rlib metadata")
                    .modified()
                    .expect("read rlib mtime");
                return (path, mtime);
            }
        }
    }
    panic!("{prefix} rlib must exist in target cache");
}

#[test]
fn target_cache_reuses_dependencies_and_enforces_safety_contracts() {
    let ws = target_cache_workspace();
    let cache_root = tempfile::tempdir().expect("create cache parent tempdir");
    let cache = cache_root.path().join("shared-target");
    let cache_arg = cache.to_str().expect("UTF-8 cache path");

    // Run 1: crate_a populates the shared target cache.
    let first = mutants(
        ws.path(),
        &[
            "--package",
            "crate_a",
            "--target-cache",
            cache_arg,
            "--format",
            "json",
        ],
    );
    assert_eq!(first.code, Some(0), "{}\n{}", first.stdout, first.stderr);
    let first_doc = first.json();
    assert_eq!(first_doc["package"], "crate_a");
    assert_eq!(first_doc["summary"]["killed"], 3);
    assert_eq!(first_doc["summary"]["survived"], 0);

    let (rlib_before, mtime_before) = find_rlib(&cache, "libshared-");

    // Run 2: crate_b depends on both `shared` and `crate_a`. `shared` is reused
    // untouched, while `crate_a` is cleanly rebuilt without mutated artifacts.
    let second = mutants(
        ws.path(),
        &[
            "--package",
            "crate_b",
            "--target-cache",
            cache_arg,
            "--format",
            "json",
        ],
    );
    assert_eq!(second.code, Some(0), "{}\n{}", second.stdout, second.stderr);
    let second_doc = second.json();
    assert_eq!(second_doc["package"], "crate_b");
    assert_eq!(second_doc["summary"]["killed"], 4);
    assert_eq!(second_doc["summary"]["survived"], 0);

    let (rlib_after, mtime_after) = find_rlib(&cache, "libshared-");
    assert_eq!(rlib_before, rlib_after);
    assert_eq!(
        mtime_before, mtime_after,
        "shared dependency must not be recompiled across runs"
    );

    assert_target_cache_rejections(ws.path(), &cache);
    #[cfg(unix)]
    assert_linked_target_cache_is_refused(ws.path(), &cache_root.path().join("link"), &cache);
}

fn assert_target_cache_rejections(ws: &Path, cache: &Path) {
    let cache_arg = cache.to_str().expect("UTF-8 cache path");

    // Concurrent lock contention fails fast with exit 2 and a clear error.
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache.join(".cargo-fallow-lock"))
        .expect("open cache lock file");
    lock_file.try_lock().expect("acquire exclusive lock");
    let busy = mutants(
        ws,
        &[
            "--package",
            "crate_a",
            "--target-cache",
            cache_arg,
            "--format",
            "json",
        ],
    );
    drop(lock_file);
    assert_eq!(busy.code, Some(2), "{}\n{}", busy.stdout, busy.stderr);
    assert!(
        busy.json()["message"]
            .as_str()
            .is_some_and(|msg| msg.contains("in use"))
    );

    // An overlap with the workspace `target/` is refused with InvalidArgument.
    let ws_target = ws.join("target");
    let overlap = mutants(
        ws,
        &[
            "--package",
            "crate_a",
            "--target-cache",
            ws_target.to_str().expect("UTF-8 workspace target path"),
            "--format",
            "json",
        ],
    );
    assert_eq!(
        overlap.code,
        Some(2),
        "{}\n{}",
        overlap.stdout,
        overlap.stderr
    );
    assert_eq!(overlap.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");

    // `--target-cache` conflicts with `--list` and `--from-report`.
    let with_list = mutants(
        ws,
        &[
            "--package",
            "crate_a",
            "--list",
            "--target-cache",
            cache_arg,
        ],
    );
    assert_eq!(with_list.code, Some(2));
    let with_report = mutants(
        ws,
        &["--from-report", "report.json", "--target-cache", cache_arg],
    );
    assert_eq!(with_report.code, Some(2));
}

/// A symlink as target cache is refused with InvalidArgument.
///
/// Unix only: a symlink on Windows needs a privilege.
#[cfg(unix)]
fn assert_linked_target_cache_is_refused(ws: &Path, link: &Path, cache: &Path) {
    std::os::unix::fs::symlink(cache, link).expect("create symlink");
    let sym = mutants(
        ws,
        &[
            "--package",
            "crate_a",
            "--target-cache",
            link.to_str().expect("UTF-8 symlink path"),
            "--format",
            "json",
        ],
    );
    assert_eq!(sym.code, Some(2), "{}\n{}", sym.stdout, sym.stderr);
    assert_eq!(sym.json()["code"], "CARGO_FALLOW_INVALID_ARGUMENT");
}
