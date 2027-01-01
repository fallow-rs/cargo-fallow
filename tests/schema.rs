//! The published JSON Schema: `docs/output-schema.json` equals the output of
//! `cargo fallow schema`, and each JSON document of the tool validates against
//! the schema of its kind.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use assert_cmd::Command;
use serde_json::{Value, json};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const PUBLISHED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/output-schema.json");

fn binary() -> Command {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find the binary");
    command.arg("fallow");
    command
}

fn generated() -> String {
    let output = binary()
        .arg("schema")
        .output()
        .expect("run the schema command");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).expect("UTF-8")
}

fn schema() -> Value {
    serde_json::from_str(&generated()).expect("the schema is JSON")
}

#[test]
fn the_published_schema_equals_the_generated_schema() {
    // The file is the exact output of `cargo fallow schema`.
    let text = generated();
    let published = fs::read_to_string(PUBLISHED).expect("read docs/output-schema.json");
    assert!(
        published == text,
        "docs/output-schema.json differs from `cargo fallow schema`. See the update command in `docs/output.md`."
    );
}

#[test]
fn each_definition_has_a_stable_name() {
    let schema = schema();
    let names: Vec<&String> = schema["$defs"].as_object().expect("defs").keys().collect();
    // A name with a number at the end means that two types share a name, and
    // the number changes when a type is added.
    let numbered: Vec<&&String> = names
        .iter()
        .filter(|name| name.ends_with(|c: char| c.is_ascii_digit()))
        .collect();
    assert!(numbered.is_empty(), "{numbered:?}");
}

/// The validator of the definition `document-<kind>`.
fn validator(schema: &Value, kind: &str) -> jsonschema::Validator {
    let one = json!({
        "$schema": schema["$schema"],
        "$ref": format!("#/$defs/document-{kind}"),
        "$defs": schema["$defs"],
    });
    jsonschema::draft202012::new(&one).expect("the schema compiles")
}

/// Validates `document` against the definition `document-<kind>`.
fn assert_valid(schema: &Value, kind: &str, document: &Value) {
    let validator = validator(schema, kind);
    let errors: Vec<String> = validator
        .iter_errors(document)
        .map(|error| {
            let mut text = error.to_string();
            text.truncate(200);
            format!("{text} at {}", error.instance_path())
        })
        .collect();
    assert!(errors.is_empty(), "{kind}: {errors:#?}");
}

/// The documents that the tool reads back from a file. They are not reports, so
/// they have no report header.
const STORED: [&str; 2] = ["baseline", "health-snapshot"];

/// The members of the report header.
const HEADER: [&str; 3] = ["protocol_version", "schema_version", "type_aware"];

/// Checks the header of a report with no type analysis.
fn assert_header(document: &Value) {
    assert_eq!(document["protocol_version"], 1, "{document:#}");
    assert_eq!(document["schema_version"], 1, "{document:#}");
    assert_eq!(
        document["type_aware"],
        json!({ "enabled": false, "version": null }),
        "{document:#}"
    );
}

/// The required members of `node`, also through `$ref` and `allOf`.
fn required<'a>(schema: &'a Value, node: &'a Value, found: &mut BTreeSet<&'a str>) {
    if let Some(name) = node["$ref"]
        .as_str()
        .and_then(|target| target.strip_prefix("#/$defs/"))
    {
        required(schema, &schema["$defs"][name], found);
    }
    for part in node["allOf"].as_array().into_iter().flatten() {
        required(schema, part, found);
    }
    found.extend(
        node["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    );
}

#[test]
fn each_report_requires_the_header() {
    let schema = schema();
    let defs = schema["$defs"].as_object().expect("defs");
    let mut missing = Vec::new();
    let mut reports = 0;
    for (name, node) in defs {
        let Some(kind) = name.strip_prefix("document-") else {
            continue;
        };
        if STORED.contains(&kind) {
            continue;
        }
        reports += 1;
        let mut found = BTreeSet::new();
        required(&schema, node, &mut found);
        for member in HEADER {
            if !found.contains(member) {
                missing.push(format!("{kind}: {member}"));
            }
        }
    }
    assert!(reports > STORED.len(), "the schema has no report");
    assert!(missing.is_empty(), "{missing:#?}");
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the fixture directory");
    for entry in fs::read_dir(from).expect("read the fixture directory") {
        let entry = entry.expect("read a fixture entry");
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

fn git(dir: &Path, args: &[&str]) {
    let status = StdCommand::new("git")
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
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

fn json_run(root: &Path, args: &[&str]) -> Value {
    let output = binary()
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .args(["--format", "json", "--quiet"])
        .output()
        .expect("run cargo-fallow");
    serde_json::from_str(&String::from_utf8_lossy(&output.stdout))
        .unwrap_or_else(|err| panic!("{args:?}: not JSON: {err}: {output:?}"))
}

fn assert_reviews(schema: &Value, root: &Path) {
    for format in ["review-github", "review-gitlab"] {
        let output = binary()
            .current_dir(root)
            .args(["audit", "--base", "main", "--quiet", "--format", format])
            .output()
            .expect("run cargo-fallow");
        let review: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert_ne!(review["comments"], json!([]), "{review:#}");
        assert_header(&review);
        assert_valid(schema, "review-envelope", &review);
    }
}

fn assert_profiles(schema: &Value, root: &Path) {
    for args in [vec!["--lean"], vec!["architecture", "--lean"]] {
        assert_valid(schema, "lean", &json_run(root, &args));
    }
    for args in [
        vec!["--summary"],
        vec!["architecture", "--summary"],
        vec!["audit", "--base", "main", "--summary"],
    ] {
        let doc = json_run(root, &args);
        assert_header(&doc);
        assert_valid(schema, "summary", &doc);
    }
}

fn assert_graph_lookups(schema: &Value, root: &Path) {
    fs::write(
        root.join("panic.log"),
        "thread 'main' panicked at crates/core/src/lib.rs:1:1:\n",
    )
    .expect("write");
    for (kind, args) in [
        (
            "impact-closure",
            &["inspect", "--impact-closure", "crates/core/src/lib.rs"][..],
        ),
        ("graph-query", &["inspect", "--query", "graph.packages"][..]),
        (
            "trace-chain",
            &[
                "trace",
                "--symbol",
                "core::branchy",
                "--callers",
                "--callees",
            ][..],
        ),
        ("trace-error", &["trace", "--error", "panic.log"][..]),
    ] {
        let doc = json_run(root, args);
        assert_header(&doc);
        assert_eq!(doc["kind"], kind, "{args:?}: {doc:#}");
        assert_valid(schema, kind, &doc);
    }
}

#[test]
fn each_report_of_the_structure_fixture_validates() {
    let schema = schema();
    let dir = tempfile::tempdir().expect("temporary directory");
    let root = dir.path();
    copy_dir(&Path::new(FIXTURES).join("ws-structure"), root);
    git(root, &["init", "--quiet"]);
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "base"]);
    let core = fs::read_to_string(root.join("crates/core/src/lib.rs")).expect("read");
    fs::write(
        root.join("crates/core/src/lib.rs"),
        format!("{core}\n// More.\n"),
    )
    .expect("write");
    fs::write(
        root.join("crates/app/src/orphan.rs"),
        "pub fn orphan() {}\n",
    )
    .expect("write");

    let baseline = root.join("baseline.json");
    let baseline = baseline.to_str().expect("UTF-8");
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("combined", vec![]),
        (
            "combined",
            vec!["--skip-analyses", "duplication", "--changed-since", "main"],
        ),
        ("combined", vec!["--save-baseline", baseline]),
        ("combined", vec!["--baseline", baseline]),
        ("init", vec!["init"]),
        ("dead-code", vec!["dead-code"]),
        ("dead-code", vec!["dead-code", "--only-rules", "deps"]),
        ("dead-code", vec!["dead-code", "--only-rules", "files"]),
        ("dead-code", vec!["dead-code", "--only-rules", "visibility"]),
        ("fix", vec!["fix", "--dry-run"]),
        (
            "visibility-trace",
            vec!["dead-code", "--trace", "core::branchy"],
        ),
        (
            "deps-trace",
            vec!["dead-code", "--trace-dependency", "core"],
        ),
        ("inspect", vec!["inspect", "--symbol", "core::branchy"]),
        ("guard", vec!["guard", "crates/app/src/new.rs"]),
        ("path-trace", vec!["trace", "--path", "app", "core"]),
        ("architecture", vec!["architecture"]),
        ("health", vec!["health", "--base", "main"]),
        ("health", vec!["health", "--staged"]),
        ("health", vec!["health", "--changed-since", "main"]),
        (
            "duplication",
            vec!["duplication", "--min-tokens", "30", "--threshold", "1"],
        ),
        ("duplication", vec!["duplication", "--baseline", baseline]),
        ("audit", vec!["audit", "--base", "main", "--explain"]),
        ("audit", vec!["audit", "--base", "main", "--gate", "all"]),
        ("audit-brief", vec!["audit", "--base", "main", "--brief"]),
        (
            "decision-surface",
            vec!["audit", "--base", "main", "--decisions"],
        ),
        ("error", vec!["health", "--base", "no-such-ref"]),
        ("error", vec!["--bogus"]),
    ];
    for (kind, args) in cases {
        let document = json_run(root, &args);
        assert_header(&document);
        for section in document["sections"].as_object().into_iter().flatten() {
            assert_header(section.1);
        }
        if kind != "error" {
            assert_eq!(document["kind"], kind, "{args:?}: {document:#}");
        }
        assert_valid(&schema, kind, &document);
    }
    assert_reviews(&schema, root);
    assert_profiles(&schema, root);
    assert_graph_lookups(&schema, root);
    let dupes = json_run(root, &["duplication", "--min-tokens", "30"]);
    let fingerprint = dupes["findings"][0]["fingerprint"]
        .as_str()
        .unwrap_or_else(|| panic!("the fixture has a clone group: {dupes:#}"));
    let traced = json_run(
        root,
        &["duplication", "--min-tokens", "30", "--trace", fingerprint],
    );
    assert_header(&traced);
    assert_eq!(traced["kind"], "duplication-trace", "{traced:#}");
    assert_valid(&schema, "duplication-trace", &traced);
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(baseline).expect("read")).expect("JSON");
    assert_valid(&schema, "baseline", &saved);
}

#[test]
fn a_mutants_list_validates() {
    let schema = schema();
    let dir = tempfile::tempdir().expect("temporary directory");
    copy_dir(&Path::new(FIXTURES).join("action-mutants"), dir.path());
    let document = json_run(dir.path(), &["mutation", "--list"]);
    assert_header(&document);
    assert_eq!(document["kind"], "mutation", "{document:#}");
    assert_valid(&schema, "mutation", &document);

    let first_id = document["mutants"][0]["id"]
        .as_str()
        .expect("a mutant id")
        .to_owned();
    let excluded = json_run(dir.path(), &["mutation", "--list", "--exclude", &first_id]);
    assert_eq!(excluded["summary"]["excluded"], 1, "{excluded:#}");
    assert_valid(&schema, "mutation", &excluded);
}

#[test]
fn a_document_of_another_kind_does_not_validate() {
    let schema = schema();
    assert!(
        !validator(&schema, "dead-code")
            .is_valid(&json!({ "schema_version": 1, "kind": "dead-code" }))
    );
}

#[test]
fn the_hooks_reports_validate() {
    let schema = schema();
    let dir = tempfile::tempdir().expect("temporary directory");
    copy_dir(&Path::new(FIXTURES).join("action-mutants"), dir.path());
    git(dir.path(), &["init", "--quiet"]);
    for (args, kind) in [
        (
            &["setup", "hooks", "install", "--target", "agent"][..],
            "hooks",
        ),
        (
            &["setup", "hooks", "install", "--target", "git", "--dry-run"],
            "hooks",
        ),
        (&["setup", "hooks", "status"], "hooks-status"),
        (
            &["setup", "hooks", "uninstall", "--target", "agent"],
            "hooks",
        ),
    ] {
        let output = binary()
            .current_dir(dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .args(args)
            .args(["--format", "json"])
            .output()
            .expect("run cargo-fallow");
        let document: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{args:?}: not JSON: {err}: {output:?}"));
        assert_header(&document);
        assert_eq!(document["kind"], kind, "{document:#}");
        assert_valid(&schema, kind, &document);
    }
}

#[test]
fn the_agent_reports_validate() {
    let schema = schema();
    let dir = tempfile::tempdir().expect("temporary directory");
    copy_dir(&Path::new(FIXTURES).join("action-mutants"), dir.path());
    git(dir.path(), &["init", "--quiet"]);
    for (args, kind) in [
        (&["setup", "agent", "install"][..], "agent"),
        (&["setup", "agent", "status"], "agent-status"),
        (&["setup", "agent", "uninstall", "--dry-run"], "agent"),
    ] {
        let output = binary()
            .current_dir(dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .args(args)
            .args(["--format", "json"])
            .output()
            .expect("run cargo-fallow");
        let document: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{args:?}: not JSON: {err}: {output:?}"));
        assert_header(&document);
        assert_eq!(document["kind"], kind, "{document:#}");
        assert_valid(&schema, kind, &document);
    }
}

#[test]
fn the_doctor_report_validates() {
    let schema = schema();
    let dir = tempfile::tempdir().expect("temporary directory");
    copy_dir(&Path::new(FIXTURES).join("action-mutants"), dir.path());
    git(dir.path(), &["init", "--quiet"]);
    let output = binary()
        .current_dir(dir.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args(["doctor", "--format", "json", "--quiet"])
        .output()
        .expect("run cargo-fallow");
    assert!(output.status.success(), "{output:?}");
    let document: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("doctor: not JSON: {err}: {output:?}"));
    assert_header(&document);
    assert_eq!(document["kind"], "doctor", "{document:#}");
    assert_valid(&schema, "doctor", &document);
}

#[test]
fn the_explain_report_validates() {
    let output = binary()
        .args(["explain", "dead-public", "--format", "json"])
        .output()
        .expect("run cargo-fallow");
    let document: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("explain: not JSON: {err}: {output:?}"));
    assert_header(&document);
    assert_valid(&schema(), "explain", &document);
}
