//! Integration tests for `cargo fallow project` (`info`, `boundaries`,
//! `suppressions`) and `cargo fallow trace --dependency <NAME> --sites`.
#![expect(
    clippy::expect_used,
    reason = "tests fail loudly when fixture setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent folder")).expect("create folder");
    fs::write(full, text).expect("write file");
}

fn run_json(root: &Path, args: &[&str]) -> (Value, Option<i32>) {
    let output = Command::new(BIN)
        .args(["fallow"])
        .args(args)
        .args(["--offline", "--quiet", "--format", "json"])
        .current_dir(root)
        .output()
        .expect("run cargo-fallow");
    let doc = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{args:?}: invalid JSON ({err}): {output:?}"));
    (doc, output.status.code())
}

fn fixture_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["app", "core"]
resolver = "3"

[workspace.metadata.fallow]
baseline = ".fallow-baseline.json"

[workspace.metadata.fallow.boundaries.groups]
frontend = ["app"]

[[workspace.metadata.fallow.boundaries.crates]]
rule = "core-no-app"
from = ["core"]
deny = ["app"]

[[workspace.metadata.fallow.boundaries.modules]]
rule = "no-internal"
package = "core"
from = ["crate::api"]
deny = ["crate::secret"]
"#,
    );
    write(
        root,
        "app/Cargo.toml",
        r#"[package]
name = "app"
version = "0.2.0"
edition = "2024"
publish = false

[dependencies]
# fallow-ignore-next-line unused-dependency -- kept for runtime plugin
core = { path = "../core" }
"#,
    );
    write(
        root,
        "app/src/main.rs",
        r"use core::answer;

fn main() {
    let _ = answer();
    let _ = core::double(2);
}
",
    );
    write(
        root,
        "core/Cargo.toml",
        r#"[package]
name = "core"
version = "0.1.0"
edition = "2024"
"#,
    );
    write(
        root,
        "core/src/lib.rs",
        r"// fallow-ignore-file security
// fallow-ignore-next-line visibility -- public for callers
pub fn answer() -> u32 {
    42
}

// fallow-ignore-next-line command-injection
pub fn double(n: u32) -> u32 {
    n * 2
}

// fallow-ignore-next-line security -- validated static command
pub fn safe() -> u32 {
    1
}
",
    );
    dir
}

#[test]
fn project_info_lists_members_sections_and_baseline() {
    let dir = fixture_workspace();
    let (doc, code) = run_json(dir.path(), &["project", "info"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["kind"], "project-info");
    assert_eq!(doc["baseline"], ".fallow-baseline.json");
    let sections = doc["configured_sections"].as_array().expect("sections");
    assert!(sections.iter().any(|item| item == "boundaries"));
    assert!(sections.iter().any(|item| item == "baseline"));

    let members = doc["members"].as_array().expect("members");
    assert_eq!(members.len(), 2);
    let app = members
        .iter()
        .find(|member| member["name"] == "app")
        .expect("app member");
    assert_eq!(app["version"], "0.2.0");
    assert_eq!(app["edition"], "2024");
    assert_eq!(app["published"], false);
    assert_eq!(app["workspace_dependencies"], serde_json::json!(["core"]));

    let core = members
        .iter()
        .find(|member| member["name"] == "core")
        .expect("core member");
    assert_eq!(core["published"], true);
}

#[test]
fn project_boundaries_lists_configured_rules() {
    let dir = fixture_workspace();
    let (doc, code) = run_json(dir.path(), &["project", "boundaries"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["kind"], "project-boundaries");
    assert_eq!(doc["total_rules"], 2);
    assert_eq!(doc["groups"]["frontend"], serde_json::json!(["app"]));
    assert_eq!(doc["crates"][0]["rule"], "core-no-app");
    assert_eq!(doc["modules"][0]["rule"], "no-internal");
}

#[test]
fn project_suppressions_reports_reason_hygiene_and_filters_missing_reason() {
    let dir = fixture_workspace();
    let (doc, code) = run_json(dir.path(), &["project", "suppressions"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["kind"], "project-suppressions");
    assert_eq!(doc["summary"]["total"], 5);
    assert_eq!(doc["summary"]["without_reason"], 2);
    assert_eq!(doc["summary"]["security_without_reason"], 2);
    assert_eq!(doc["summary"]["filtered_missing_reason"], false);

    let (filtered, code) = run_json(dir.path(), &["project", "suppressions", "--missing-reason"]);
    assert_eq!(code, Some(0), "{filtered:#}");
    assert_eq!(filtered["summary"]["total"], 2);
    assert_eq!(filtered["summary"]["filtered_missing_reason"], true);
    let list = filtered["suppressions"].as_array().expect("suppressions");
    assert!(
        list.iter()
            .all(|entry| entry["reason_present"] == false
                && entry["security_without_reason"] == true),
        "{list:#?}"
    );
}

#[test]
fn trace_dependency_sites_lists_concrete_reference_sites() {
    let dir = fixture_workspace();
    let (without, code) = run_json(dir.path(), &["trace", "--dependency", "core"]);
    assert_eq!(code, Some(0), "{without:#}");
    assert!(without.get("sites").is_none(), "{without:#}");

    let (with, code) = run_json(dir.path(), &["trace", "--dependency", "core", "--sites"]);
    assert_eq!(code, Some(0), "{with:#}");
    assert_eq!(with["kind"], "deps-trace");
    let sites = with["sites"].as_array().expect("sites array");
    assert_eq!(sites.len(), 2, "{sites:#?}");
    assert_eq!(sites[0]["package"], "app");
    assert_eq!(sites[0]["path"], "app/src/main.rs");
    assert_eq!(sites[0]["line"], 1);
    assert_eq!(sites[0]["col"], 5);
    assert_eq!(sites[0]["imported_names"], serde_json::json!(["answer"]));
    assert_eq!(sites[0]["text"], "use core::answer;");

    assert_eq!(sites[1]["line"], 5);
    assert_eq!(sites[1]["imported_names"], serde_json::json!(["double"]));
    assert!(
        sites[1]["text"]
            .as_str()
            .is_some_and(|text| text.contains("core::double(2)")),
        "{sites:#?}"
    );

    // `--sites` without `--dependency` exits 2 for symbol, path, and clone targets.
    let (_, bad_symbol) = run_json(dir.path(), &["trace", "core::answer", "--sites"]);
    assert_eq!(bad_symbol, Some(2));
    let (_, bad_path) = run_json(dir.path(), &["trace", "--sites", "--path", "app", "core"]);
    assert_eq!(bad_path, Some(2));
    let (_, bad_clone) = run_json(dir.path(), &["trace", "--sites", "--clone", "dup:deadbeef"]);
    assert_eq!(bad_clone, Some(2));
}

#[test]
fn trace_dependency_sites_uses_exact_tokens_and_reports_multiple_sites_on_one_line() {
    let dir = fixture_workspace();
    write(
        dir.path(),
        "app/src/main.rs",
        "fn main() { let _core_count = 0; let _ = core::answer(); let _ = core::double(2); let _ = _core_count; }\n",
    );
    let (doc, code) = run_json(dir.path(), &["trace", "--dependency", "core", "--sites"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let sites = doc["sites"].as_array().expect("sites array");
    assert_eq!(sites.len(), 2, "{sites:#?}");
    // Columns must point to `core::answer` (42) and `core::double` (66), not `_core_count` (18).
    assert_eq!(sites[0]["line"], 1);
    assert_eq!(sites[0]["col"], 42);
    assert_eq!(sites[0]["imported_names"], serde_json::json!(["answer"]));
    assert_eq!(sites[1]["line"], 1);
    assert_eq!(sites[1]["col"], 66);
    assert_eq!(sites[1]["imported_names"], serde_json::json!(["double"]));
}

#[test]
fn project_suppressions_includes_build_rs_and_excludes_gitignored_files() {
    let dir = fixture_workspace();
    let root = dir.path();
    write(root, ".gitignore", "target\ncore/src/ignored.rs\n");
    write(
        root,
        "core/build.rs",
        "// fallow-ignore-next-line security\nfn main() {}\n",
    );
    write(
        root,
        "core/src/ignored.rs",
        "// fallow-ignore-next-line security\nfn hidden() {}\n",
    );
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git init");
    assert!(git.status.success(), "{git:?}");

    let (doc, code) = run_json(root, &["project", "suppressions"]);
    assert_eq!(code, Some(0), "{doc:#}");
    let paths: Vec<&str> = doc["suppressions"]
        .as_array()
        .expect("suppressions")
        .iter()
        .filter_map(|entry| entry["path"].as_str())
        .collect();
    assert!(paths.contains(&"core/build.rs"), "{paths:#?}");
    assert!(!paths.contains(&"core/src/ignored.rs"), "{paths:#?}");
}
