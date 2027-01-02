//! End-to-end tests for `--verdicts`, `mutation tasks`, `mutation recheck`,
//! `mutation compare`, and read-only MCP `mutation` (`tasks`, `compare`).
#![expect(
    clippy::expect_used,
    reason = "tests fail loudly when fixture setup fails"
)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command as Process, Output, Stdio};
use std::time::Duration;

use assert_cmd::Command;
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "support/memory_guard.rs"]
mod memory_guard;
use memory_guard::guard_flags;

const MANIFEST: &str = "[package]\nname = \"workflow-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n";

const INITIAL_LIB: &str = r"pub fn check(a: u8) -> bool {
    a == 1
}

pub fn unseen(a: u8) -> bool {
    a == 2
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_works() {
        assert!(super::check(1));
        assert!(!super::check(2));
        let _ = super::unseen(2);
    }
}
";

const IMPROVED_LIB: &str = r"pub fn check(a: u8) -> bool {
    a == 1
}

pub fn unseen(a: u8) -> bool {
    a == 2
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_works() {
        assert!(super::check(1));
        assert!(!super::check(2));
        assert!(super::unseen(2));
        assert!(!super::unseen(3));
    }
}
";

fn sample_mutant(
    id: &str,
    file: &str,
    item: &str,
    line: usize,
    status: &str,
    covering: &[&str],
) -> Value {
    json!({
        "id": id,
        "tier": "schema",
        "operator": "relational-operator",
        "file": file,
        "item": item,
        "line": line,
        "column": 5,
        "original": "a == 1",
        "replacement": "!=",
        "status": status,
        "covering_tests": covering
    })
}

fn sample_report(mutants: &Value) -> Value {
    json!({
        "protocol_version": 1,
        "schema_version": 1,
        "version": "0.10.0",
        "kind": "mutation",
        "language": "rust",
        "type_aware": { "enabled": false, "version": null },
        "package": "demo",
        "package_version": "0.1.0",
        "total_issues": 1,
        "summary": {
            "total": 2,
            "killed": 1,
            "survived": 1,
            "timeout": 0,
            "flaky": 0,
            "no_coverage": 0,
            "compile_error": 0,
            "runtime_error": 0,
            "pending": 0,
            "excluded": 0,
            "score": 50.0
        },
        "gate_outcomes": {},
        "mutants": mutants
    })
}

fn write_json(path: &Path, value: &Value) {
    fs::write(
        path,
        serde_json::to_string_pretty(value).expect("serialize"),
    )
    .expect("write json");
}

fn run_cli(args: &[&str]) -> Output {
    Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .args(args)
        .output()
        .expect("run command")
}

#[test]
fn mutation_tasks_json_and_human_support_filters_limit_and_verdicts() {
    let dir = TempDir::new().expect("tempdir");
    let report_path = dir.path().join("report.json");
    let mutants = json!([
        sample_mutant(
            "bbbbbbbbbbbbbbbb",
            "src/b.rs",
            "fn second",
            12,
            "no_coverage",
            &[]
        ),
        sample_mutant(
            "aaaaaaaaaaaaaaaa",
            "src/a.rs",
            "fn first",
            4,
            "survived",
            &["demo::demo tests::smoke"],
        ),
    ]);
    write_json(&report_path, &sample_report(&mutants));

    let verdicts_path = dir.path().join("verdicts.json");
    write_json(
        &verdicts_path,
        &json!({
            "schema_version": 1,
            "verdicts": [{
                "id": "bbbbbbbbbbbbbbbb",
                "verdict": "ignore",
                "reason": "platform-specific fallback"
            }]
        }),
    );

    let r_str = report_path.to_str().expect("utf8");
    let v_str = verdicts_path.to_str().expect("utf8");

    let json_out = run_cli(&[
        "mutation",
        "tasks",
        "--from-report",
        r_str,
        "--format",
        "json",
        "--quiet",
    ]);
    assert_eq!(json_out.status.code(), Some(0));
    let doc: Value = serde_json::from_slice(&json_out.stdout).expect("valid json");
    assert_eq!(doc["kind"], "mutation-tasks");
    assert_eq!(doc["language"], "rust");
    assert_eq!(doc["summary"]["total_tasks"], 2);
    assert_eq!(doc["tasks"][0]["id"], "aaaaaaaaaaaaaaaa");
    assert_eq!(doc["tasks"][1]["id"], "bbbbbbbbbbbbbbbb");
    assert_eq!(
        doc["tasks"][0]["covering_tests"],
        json!(["demo::demo tests::smoke"])
    );
    assert!(
        doc["tasks"][0]["recheck_command"]
            .as_str()
            .expect("recheck cmd")
            .contains("cargo fallow mutation recheck --from-report")
    );

    let human_out = run_cli(&[
        "mutation",
        "tasks",
        "--from-report",
        r_str,
        "--verdicts",
        v_str,
        "--limit",
        "1",
        "--file",
        "src/a.rs",
        "--format",
        "human",
    ]);
    assert_eq!(human_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        stdout.contains("1. src/a.rs:4:5, fn first (survived) [aaaaaaaaaaaaaaaa]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("tests: demo::demo tests::smoke"),
        "{stdout}"
    );
    assert!(stdout.contains("dismissed by verdict"), "{stdout}");
}

#[test]
fn verdicts_reject_invalid_json_duplicates_blank_reasons_unknown_fields_and_symlink_escape() {
    let dir = TempDir::new().expect("tempdir");
    let report_path = dir.path().join("report.json");
    write_json(&report_path, &sample_report(&json!([])));
    let r_str = report_path.to_str().expect("utf8");

    let invalid_cases = [
        ("bad_json.json", "not-json"),
        (
            "unknown_field.json",
            r#"{"schema_version": 1, "verdicts": [], "extra": 1}"#,
        ),
        (
            "blank_reason.json",
            r#"{"schema_version": 1, "verdicts": [{"id": "aaaaaaaaaaaaaaaa", "verdict": "equivalent", "reason": "   "}]}"#,
        ),
        (
            "dup.json",
            r#"{"schema_version": 1, "verdicts": [{"id": "aaaaaaaaaaaaaaaa", "verdict": "equivalent", "reason": "a"}, {"id": "AAAAAAAAAAAAAAAA", "verdict": "ignore", "reason": "b"}]}"#,
        ),
    ];

    for (name, body) in invalid_cases {
        let vpath = dir.path().join(name);
        fs::write(&vpath, body).expect("write bad verdict");
        let out = run_cli(&[
            "mutation",
            "tasks",
            "--from-report",
            r_str,
            "--verdicts",
            vpath.to_str().expect("utf8"),
            "--format",
            "json",
        ]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{name}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    #[cfg(unix)]
    {
        let outside = TempDir::new().expect("outside tempdir");
        let target = outside.path().join("outside-verdicts.json");
        fs::write(&target, r#"{"schema_version": 1, "verdicts": []}"#).expect("write outside");
        let link = dir.path().join("escape-verdicts.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let out = Command::cargo_bin("cargo-fallow")
            .expect("binary")
            .current_dir(dir.path())
            .args([
                "mutation",
                "tasks",
                "--from-report",
                r_str,
                "--verdicts",
                "escape-verdicts.json",
                "--format",
                "json",
            ])
            .output()
            .expect("run symlink verdict");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn mutation_compare_gates_regressions_and_respects_verdicts_and_report_only() {
    let dir = TempDir::new().expect("tempdir");
    let base_path = dir.path().join("base.json");
    let head_path = dir.path().join("head.json");
    write_json(
        &base_path,
        &sample_report(&json!([
            sample_mutant("1111111111111111", "src/lib.rs", "fn a", 2, "killed", &[]),
            sample_mutant("2222222222222222", "src/lib.rs", "fn b", 6, "survived", &[]),
        ])),
    );
    write_json(
        &head_path,
        &sample_report(&json!([
            sample_mutant("1111111111111111", "src/lib.rs", "fn a", 2, "survived", &[]),
            sample_mutant("2222222222222222", "src/lib.rs", "fn b", 6, "killed", &[]),
        ])),
    );
    let b_str = base_path.to_str().expect("utf8");
    let h_str = head_path.to_str().expect("utf8");

    let regressed = run_cli(&[
        "mutation", "compare", "--base", b_str, "--head", h_str, "--format", "json", "--quiet",
    ]);
    assert_eq!(regressed.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&regressed.stdout).expect("valid json");
    assert_eq!(doc["kind"], "mutation-compare");
    assert_eq!(doc["summary"]["new_survivors"], 1);
    assert_eq!(doc["summary"]["killed_survivors"], 1);
    assert_eq!(
        doc["gate_outcomes"]["mutation-regression"]["status"],
        "fail"
    );

    let advisory = run_cli(&[
        "mutation",
        "compare",
        "--base",
        b_str,
        "--head",
        h_str,
        "--report-only",
        "--format",
        "json",
        "--quiet",
    ]);
    assert_eq!(advisory.status.code(), Some(0));

    let verdicts_path = dir.path().join("verdicts.json");
    write_json(
        &verdicts_path,
        &json!({
            "schema_version": 1,
            "verdicts": [{
                "id": "1111111111111111",
                "verdict": "equivalent",
                "reason": "redundant check"
            }]
        }),
    );
    let passed = run_cli(&[
        "mutation",
        "compare",
        "--base",
        b_str,
        "--head",
        h_str,
        "--verdicts",
        verdicts_path.to_str().expect("utf8"),
        "--format",
        "json",
        "--quiet",
    ]);
    assert_eq!(passed.status.code(), Some(0));
    let passed_doc: Value = serde_json::from_slice(&passed.stdout).expect("valid json");
    assert_eq!(passed_doc["summary"]["new_survivors"], 0);
    assert_eq!(
        passed_doc["gate_outcomes"]["mutation-regression"]["status"],
        "pass"
    );
}

fn run_mutation_in(cwd: &Path, work_dir: &Path, args: &[&str]) -> Output {
    Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .env("MBX_DISABLE", "1")
        .env_remove("NEXTEST_PROFILE")
        .env_remove("CARGO_TARGET_DIR")
        .current_dir(cwd)
        .args(args)
        .arg("--work-dir")
        .arg(work_dir)
        .args(guard_flags(&[]))
        .timeout(Duration::from_secs(240))
        .output()
        .expect("run mutation")
}

fn find_id_by_status(mutants: &[Value], status: &str) -> String {
    mutants
        .iter()
        .find(|m| m["status"] == status)
        .expect("mutant with expected status")["id"]
        .as_str()
        .expect("id")
        .to_owned()
}

#[test]
fn mutation_recheck_rejects_unknown_id_and_merges_targeted_kill_end_to_end() {
    let dir = TempDir::new().expect("tempdir");
    let work = TempDir::new().expect("work tempdir");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write manifest");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), INITIAL_LIB).expect("write initial lib");

    let base_flags = [
        "--no-cache",
        "--no-selection",
        "--no-retry",
        "--no-doctests",
        "-j",
        "1",
        "--format",
        "json",
        "--quiet",
    ];
    let mut init_args = vec!["mutation", "--tier", "schema", "--report-only"];
    init_args.extend(base_flags);
    let initial = run_mutation_in(dir.path(), &work.path().join("initial"), &init_args);
    assert_eq!(
        initial.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&initial.stderr)
    );
    let report_path = work.path().join("report.json");
    fs::write(&report_path, &initial.stdout).expect("save report");

    let initial_doc: Value = serde_json::from_slice(&initial.stdout).expect("initial json");
    let mutants = initial_doc["mutants"].as_array().expect("mutants array");
    let survivor_id = find_id_by_status(mutants, "survived");
    let killed_id = find_id_by_status(mutants, "killed");

    let report_str = report_path.to_str().expect("utf8");
    let unknown = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(dir.path())
        .args([
            "mutation",
            "recheck",
            "--from-report",
            report_str,
            "--id",
            "deadbeefdeadbeef",
            "--format",
            "json",
        ])
        .output()
        .expect("run unknown id recheck");
    assert_eq!(unknown.status.code(), Some(2));

    fs::write(dir.path().join("src/lib.rs"), IMPROVED_LIB).expect("write improved lib");
    let merged_path = work.path().join("merged.json");
    let merged_str = merged_path.to_str().expect("utf8");
    let mut recheck_args = vec![
        "mutation",
        "recheck",
        "--from-report",
        report_str,
        "--id",
        &survivor_id,
        "--write-report",
        merged_str,
    ];
    recheck_args.extend(base_flags);
    let recheck = run_mutation_in(dir.path(), &work.path().join("recheck"), &recheck_args);
    assert_eq!(
        recheck.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&recheck.stdout),
        String::from_utf8_lossy(&recheck.stderr)
    );

    let merged: Value =
        serde_json::from_str(&fs::read_to_string(&merged_path).expect("read merged"))
            .expect("valid merged json");
    assert_eq!(merged["summary"]["survived"], 0, "{merged}");
    assert_eq!(merged["summary"]["killed"], 2, "{merged}");
    assert_eq!(merged["summary"]["score"], 100.0, "{merged}");
    assert_eq!(
        merged["gate_outcomes"]["surviving-mutants"]["status"],
        "pass"
    );
    let merged_mutants = merged["mutants"].as_array().expect("merged mutants");
    assert!(
        merged_mutants
            .iter()
            .any(|m| m["id"] == survivor_id && m["status"] == "killed")
    );
    assert!(
        merged_mutants
            .iter()
            .any(|m| m["id"] == killed_id && m["status"] == "killed")
    );
}

fn mcp_call(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut BufReader<std::process::ChildStdout>,
    id: u32,
    method: &str,
    params: &Value,
) -> Value {
    let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    writeln!(stdin, "{msg}").expect("write request");
    stdin.flush().expect("flush");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read reply");
    serde_json::from_str(&line).expect("json reply")
}

#[test]
fn mcp_mutation_exposes_tasks_and_compare_and_rejects_recheck() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write manifest");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), INITIAL_LIB).expect("write lib");

    let base_path = dir.path().join("base.json");
    let head_path = dir.path().join("head.json");
    write_json(
        &base_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn check",
            2,
            "killed",
            &[]
        )])),
    );
    write_json(
        &head_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn check",
            2,
            "survived",
            &[]
        )])),
    );

    let bin = assert_cmd::cargo::cargo_bin("cargo-fallow");
    let mut child = Process::new(bin)
        .current_dir(dir.path())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let init = mcp_call(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        &json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }),
    );
    assert!(init["result"]["serverInfo"].is_object());

    let b_str = base_path.to_str().expect("utf8");
    let h_str = head_path.to_str().expect("utf8");

    let tasks = mcp_call(
        &mut stdin,
        &mut stdout,
        2,
        "tools/call",
        &json!({ "name": "mutation", "arguments": { "kind": "tasks", "from_report": h_str, "limit": 5 } }),
    );
    assert_eq!(tasks["result"]["isError"], false, "{tasks}");
    assert_eq!(
        tasks["result"]["structuredContent"]["kind"],
        "mutation-tasks"
    );
    assert_eq!(
        tasks["result"]["structuredContent"]["summary"]["total_tasks"],
        1
    );

    let compare = mcp_call(
        &mut stdin,
        &mut stdout,
        3,
        "tools/call",
        &json!({ "name": "mutation", "arguments": { "kind": "compare", "base_report": b_str, "head_report": h_str } }),
    );
    assert_eq!(compare["result"]["isError"], false, "{compare}");
    assert_eq!(
        compare["result"]["structuredContent"]["kind"],
        "mutation-compare"
    );
    assert_eq!(
        compare["result"]["structuredContent"]["summary"]["new_survivors"],
        1
    );

    let recheck = mcp_call(
        &mut stdin,
        &mut stdout,
        4,
        "tools/call",
        &json!({ "name": "mutation", "arguments": { "kind": "recheck", "from_report": h_str } }),
    );
    assert!(
        recheck["error"].is_object() || recheck["result"]["isError"] == true,
        "recheck must be rejected in MCP: {recheck}"
    );

    drop(stdin);
    assert_eq!(child.wait().expect("wait mcp").code(), Some(0));
}

#[test]
fn recheck_refuses_workspace_and_verdict_overwrites_and_unsupported_output_flags() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write manifest");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), INITIAL_LIB).expect("write lib");

    // Zero open survivors: guard must still run and refuse workspace inputs and verdicts.
    let report_path = dir.path().join("clean-report.json");
    write_json(
        &report_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn check",
            2,
            "killed",
            &[]
        )])),
    );
    let verdicts_path = dir.path().join("verdicts.json");
    write_json(
        &verdicts_path,
        &json!({ "schema_version": 1, "verdicts": [] }),
    );

    let r_str = report_path.to_str().expect("utf8");
    let v_str = verdicts_path.to_str().expect("utf8");

    for bad_target in ["src/lib.rs", "Cargo.toml", v_str] {
        let out = Command::cargo_bin("cargo-fallow")
            .expect("binary")
            .current_dir(dir.path())
            .args([
                "mutation",
                "recheck",
                "--from-report",
                r_str,
                "--verdicts",
                v_str,
                "--write-report",
                bad_target,
                "--format",
                "json",
            ])
            .output()
            .expect("run recheck overwrite check");
        assert_eq!(
            out.status.code(),
            Some(2),
            "target {bad_target}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // Unsupported output flags fail with exit 2.
    for bad_flag in [
        &["--sarif-file", "out.sarif"][..],
        &["--summary"][..],
        &["--lean"][..],
    ] {
        let mut args = vec![
            "mutation",
            "recheck",
            "--from-report",
            r_str,
            "--format",
            "json",
        ];
        args.extend(bad_flag);
        let out = Command::cargo_bin("cargo-fallow")
            .expect("binary")
            .current_dir(dir.path())
            .args(&args)
            .output()
            .expect("run recheck bad flag");
        assert_eq!(out.status.code(), Some(2), "{bad_flag:?}");
    }

    // When both --write-report and --json-file are given, both files are written.
    let out_a = dir.path().join("out-a.json");
    let out_b = dir.path().join("out-b.json");
    let both = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(dir.path())
        .args([
            "mutation",
            "recheck",
            "--from-report",
            r_str,
            "--write-report",
            out_a.to_str().expect("utf8"),
            "--json-file",
            out_b.to_str().expect("utf8"),
            "--format",
            "json",
        ])
        .output()
        .expect("run recheck dual write");
    assert_eq!(
        both.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&both.stdout)
    );
    assert!(out_a.is_file() && out_b.is_file());
}

#[test]
fn recheck_fails_closed_on_deleted_source_file_and_stale_mutant_id() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("Cargo.toml"), MANIFEST).expect("write manifest");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), INITIAL_LIB).expect("write lib");

    let deleted_file_report = dir.path().join("deleted-file.json");
    write_json(
        &deleted_file_report,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/deleted.rs",
            "fn gone",
            2,
            "survived",
            &[]
        )])),
    );
    let out = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(dir.path())
        .args([
            "mutation",
            "recheck",
            "--from-report",
            deleted_file_report.to_str().expect("utf8"),
            "--format",
            "json",
        ])
        .output()
        .expect("run recheck deleted file");
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("stale"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn from_report_with_kill_matrix_and_verdicts_recomputes_summary_and_gates() {
    let dir = TempDir::new().expect("tempdir");
    let report_path = dir.path().join("km-report.json");
    let mut doc = sample_report(&json!([
        sample_mutant("1111111111111111", "src/lib.rs", "fn a", 2, "killed", &[]),
        sample_mutant("2222222222222222", "src/lib.rs", "fn b", 6, "survived", &[]),
    ]));
    doc["kill_matrix"] = json!({
        "status": "complete",
        "reasons": [],
        "tests": [{ "test": "demo t", "kills": ["1111111111111111"], "unique_kills": ["1111111111111111"] }],
        "coverage_without_kills": [],
        "candidates": [],
        "own_lines": {}
    });
    write_json(&report_path, &doc);

    let verdicts_path = dir.path().join("verdicts.json");
    write_json(
        &verdicts_path,
        &json!({
            "schema_version": 1,
            "verdicts": [{
                "id": "2222222222222222",
                "verdict": "equivalent",
                "reason": "no observable difference"
            }]
        }),
    );

    let r_str = report_path.to_str().expect("utf8");
    let v_str = verdicts_path.to_str().expect("utf8");
    let json_out = run_cli(&[
        "mutation",
        "--from-report",
        r_str,
        "--verdicts",
        v_str,
        "--format",
        "json",
    ]);
    assert_eq!(json_out.status.code(), Some(0));
    let updated: Value = serde_json::from_slice(&json_out.stdout).expect("valid json");
    assert_eq!(updated["total_issues"], 0);
    assert_eq!(updated["summary"]["survived"], 0);
    assert_eq!(updated["summary"]["excluded"], 1);
    assert_eq!(updated["summary"]["score"], 100.0);
    assert_eq!(
        updated["gate_outcomes"]["surviving-mutants"]["status"],
        "pass"
    );

    let human_out = run_cli(&[
        "mutation",
        "--from-report",
        r_str,
        "--verdicts",
        v_str,
        "--format",
        "human",
    ]);
    assert_eq!(human_out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(stdout.contains("Verdicts (1)"), "{stdout}");
    assert!(stdout.contains("no observable difference"), "{stdout}");
}

#[test]
fn tasks_rejects_bad_file_or_zero_limit_and_reports_excluded_no_coverage_honestly() {
    let dir = TempDir::new().expect("tempdir");
    let report_path = dir.path().join("uncovered.json");
    write_json(
        &report_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn a",
            2,
            "no_coverage",
            &[]
        )])),
    );
    let r_str = report_path.to_str().expect("utf8");

    let nope = run_cli(&[
        "mutation",
        "tasks",
        "--from-report",
        r_str,
        "--file",
        "src/nope.rs",
        "--format",
        "json",
    ]);
    assert_eq!(nope.status.code(), Some(2));

    let zero_limit = run_cli(&[
        "mutation",
        "tasks",
        "--from-report",
        r_str,
        "--limit",
        "0",
        "--format",
        "json",
    ]);
    assert_eq!(zero_limit.status.code(), Some(2));

    let excluded = run_cli(&[
        "mutation",
        "tasks",
        "--from-report",
        r_str,
        "--include-no-coverage=false",
        "--format",
        "human",
    ]);
    assert_eq!(excluded.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&excluded.stdout);
    assert!(
        stdout.contains("1 uncovered mutant excluded by `--include-no-coverage=false`"),
        "{stdout}"
    );
}

#[test]
fn compare_min_score_delta_fails_on_null_head_score_and_rejects_invalid_globals() {
    let dir = TempDir::new().expect("tempdir");
    let base_path = dir.path().join("base.json");
    let head_path = dir.path().join("head.json");
    write_json(
        &base_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn a",
            2,
            "killed",
            &[]
        )])),
    );
    write_json(
        &head_path,
        &sample_report(&json!([sample_mutant(
            "1111111111111111",
            "src/lib.rs",
            "fn a",
            2,
            "no_coverage",
            &[]
        )])),
    );
    let b_str = base_path.to_str().expect("utf8");
    let h_str = head_path.to_str().expect("utf8");

    let failed = run_cli(&[
        "mutation",
        "compare",
        "--base",
        b_str,
        "--head",
        h_str,
        "--min-score-delta",
        "0",
        "--format",
        "json",
    ]);
    assert_eq!(
        failed.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&failed.stdout)
    );
    let doc: Value = serde_json::from_slice(&failed.stdout).expect("valid json");
    assert_eq!(
        doc["gate_outcomes"]["mutation-regression"]["status"],
        "fail"
    );

    let bad_pkg = run_cli(&[
        "mutation",
        "compare",
        "--base",
        b_str,
        "--head",
        h_str,
        "--package",
        "demo",
    ]);
    assert_eq!(bad_pkg.status.code(), Some(2));
}

#[cfg(unix)]
#[test]
fn verdict_symlink_escapes_are_rejected_across_manifest_subdir_and_symlinked_dir() {
    let outside = TempDir::new().expect("outside tempdir");
    let secret = outside.path().join("secret.json");
    write_json(&secret, &json!({ "schema_version": 1, "verdicts": [] }));

    let ws = TempDir::new().expect("ws tempdir");
    fs::write(ws.path().join("Cargo.toml"), MANIFEST).expect("write manifest");
    fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    fs::write(ws.path().join("src/lib.rs"), INITIAL_LIB).expect("write lib");
    fs::create_dir_all(ws.path().join("sub")).expect("mkdir sub");

    let report_path = ws.path().join("report.json");
    write_json(&report_path, &sample_report(&json!([])));
    let r_str = report_path.to_str().expect("utf8");

    let link_file = ws.path().join("escape.json");
    std::os::unix::fs::symlink(&secret, &link_file).expect("symlink file");
    let link_dir = ws.path().join("link_dir");
    std::os::unix::fs::symlink(outside.path(), &link_dir).expect("symlink dir");

    // 1. Bare --manifest-path Cargo.toml (parent() is "")
    let manifest_case = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(ws.path())
        .args([
            "mutation",
            "recheck",
            "--manifest-path",
            "Cargo.toml",
            "--from-report",
            r_str,
            "--verdicts",
            "escape.json",
            "--format",
            "json",
        ])
        .output()
        .expect("run manifest case");
    assert_eq!(manifest_case.status.code(), Some(2));

    // 2. Relative path from subdirectory (`cd sub && ... --verdicts ../escape.json`)
    let subdir_case = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(ws.path().join("sub"))
        .args([
            "mutation",
            "tasks",
            "--from-report",
            r_str,
            "--verdicts",
            "../escape.json",
            "--format",
            "json",
        ])
        .output()
        .expect("run subdir case");
    assert_eq!(subdir_case.status.code(), Some(2));

    // 3. Symlinked parent directory (`link_dir/secret.json`)
    let dir_case = Command::cargo_bin("cargo-fallow")
        .expect("binary")
        .current_dir(ws.path())
        .args([
            "mutation",
            "tasks",
            "--from-report",
            r_str,
            "--verdicts",
            "link_dir/secret.json",
            "--format",
            "json",
        ])
        .output()
        .expect("run symlinked dir case");
    assert_eq!(dir_case.status.code(), Some(2));
}
