//! Integration tests for impact closure, structured graph queries,
//! multi-hop symbol call chains, and Rust error trace resolution.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::{Value, json};

fn binary() -> Command {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find cargo-fallow");
    command.arg("fallow");
    command
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, text).expect("write fixture file");
}

/// Builds a 3-crate workspace (`core` <- `mid` <- `app`) with multi-hop calls,
/// cycles, method/macro/external calls, and cross-crate imports.
fn make_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = ["crates/core", "crates/mid", "crates/app"]
resolver = "2"
"#,
    );

    write(
        root,
        "crates/core/Cargo.toml",
        r#"[package]
name = "core-pkg"
version = "0.1.0"
edition = "2021"
"#,
    );
    write(
        root,
        "crates/core/src/lib.rs",
        r#"pub mod leaf;

pub fn root_api(x: i32) -> i32 {
    let v = leaf::compute(x);
    let mut items = Vec::new();
    items.push(v);
    println!("{}", items.len());
    v
}

pub fn cycle_a(n: i32) -> i32 {
    if n <= 0 { 0 } else { cycle_b(n - 1) }
}

pub fn cycle_b(n: i32) -> i32 {
    if n <= 0 { 0 } else { cycle_a(n - 1) }
}
"#,
    );
    write(
        root,
        "crates/core/src/leaf.rs",
        r"pub fn compute(x: i32) -> i32 {
    helper(x) + 1
}

fn helper(x: i32) -> i32 {
    x * 2
}
",
    );

    write(
        root,
        "crates/mid/Cargo.toml",
        r#"[package]
name = "mid-pkg"
version = "0.1.0"
edition = "2021"

[dependencies]
core-pkg = { path = "../core" }
"#,
    );
    write(
        root,
        "crates/mid/src/lib.rs",
        r"use core_pkg::root_api;

pub fn middle(x: i32) -> i32 {
    root_api(x)
}
",
    );

    write(
        root,
        "crates/app/Cargo.toml",
        r#"[package]
name = "app-pkg"
version = "0.1.0"
edition = "2021"

[dependencies]
mid-pkg = { path = "../mid" }
"#,
    );
    write(
        root,
        "crates/app/src/main.rs",
        r"use mid_pkg::middle;

fn main() {
    let _ = middle(41);
}
",
    );

    dir
}

fn run_json(root: &Path, args: &[&str]) -> Value {
    let output = binary()
        .current_dir(root)
        .args(args)
        .args(["--format", "json", "--quiet"])
        .output()
        .expect("run cargo-fallow");
    assert!(
        output.status.success(),
        "{args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid JSON output")
}

#[test]
fn impact_closure_reports_direct_and_transitive_importers_across_crates() {
    let ws = make_workspace();
    let doc = run_json(
        ws.path(),
        &["inspect", "--impact-closure", "crates/core/src/leaf.rs"],
    );
    assert_eq!(doc["kind"], "impact-closure");
    assert_eq!(doc["language"], "rust");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["target"], "crates/core/src/leaf.rs");
    assert_eq!(doc["package"], "core-pkg");

    let direct = doc["direct_importers"].as_array().expect("direct array");
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0]["file"], "crates/core/src/lib.rs");
    assert_eq!(direct[0]["depth"], 1);
    assert_eq!(direct[0]["via"], "crates/core/src/leaf.rs");

    let transitive = doc["transitive_importers"]
        .as_array()
        .expect("transitive array");
    assert_eq!(transitive.len(), 2);
    assert_eq!(transitive[0]["file"], "crates/mid/src/lib.rs");
    assert_eq!(transitive[0]["depth"], 2);
    assert_eq!(transitive[0]["via"], "crates/core/src/lib.rs");
    assert_eq!(transitive[1]["file"], "crates/app/src/main.rs");
    assert_eq!(transitive[1]["depth"], 3);
    assert_eq!(transitive[1]["via"], "crates/mid/src/lib.rs");

    assert_eq!(doc["total_affected_files"], 3);
    assert_eq!(doc["max_depth"], 3);
    assert_eq!(
        doc["affected_packages"],
        json!(["app-pkg", "core-pkg", "mid-pkg"])
    );

    // Unknown file exits 2.
    let err = binary()
        .current_dir(ws.path())
        .args([
            "inspect",
            "--impact-closure",
            "crates/core/src/does_not_exist.rs",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run unknown impact-closure");
    assert_eq!(err.status.code(), Some(2));
}

#[test]
fn graph_queries_support_all_six_ops_and_arrays() {
    let ws = make_workspace();

    // Bare op shorthand.
    let pkgs = run_json(ws.path(), &["inspect", "--query", "graph.packages"]);
    assert_eq!(pkgs["kind"], "graph-query");
    assert_eq!(pkgs["results"][0]["op"], "graph.packages");
    assert_eq!(pkgs["results"][0]["count"], 3);

    // Multi-query array covering the remaining 5 operations.
    let multi_query = json!([
        {"op": "graph.modules", "params": {"package": "core-pkg", "prefix": "core_pkg"}},
        {"op": "graph.edges", "params": {"view": "files", "from": "crates/mid/src/lib.rs", "limit": 5}},
        {"op": "graph.importers", "params": {"file": "crates/core/src/lib.rs"}},
        {"op": "graph.imports", "params": {"file": "crates/mid/src/lib.rs"}},
        {"op": "graph.items", "params": {"file": "crates/core/src/leaf.rs", "kind": "function", "visibility": "pub"}}
    ])
    .to_string();

    let doc = run_json(ws.path(), &["inspect", "--query", &multi_query]);
    assert_eq!(doc["kind"], "graph-query");
    let results = doc["results"].as_array().expect("results array");
    assert_eq!(results.len(), 5);

    assert_eq!(results[0]["op"], "graph.modules");
    assert_eq!(results[0]["count"], 2);

    assert_eq!(results[1]["op"], "graph.edges");
    assert_eq!(results[1]["count"], 1);
    assert_eq!(results[1]["data"][0]["to"], "crates/core/src/lib.rs");

    assert_eq!(results[2]["op"], "graph.importers");
    assert_eq!(results[2]["count"], 1);
    assert_eq!(results[2]["data"][0]["file"], "crates/mid/src/lib.rs");

    assert_eq!(results[3]["op"], "graph.imports");
    assert_eq!(results[3]["count"], 1);
    assert_eq!(results[3]["data"][0]["file"], "crates/core/src/lib.rs");

    assert_eq!(results[4]["op"], "graph.items");
    assert_eq!(results[4]["count"], 1);
    assert_eq!(results[4]["data"][0]["name"], "compute");

    // Unknown op exits 2 and lists supported operations.
    let err = binary()
        .current_dir(ws.path())
        .args([
            "inspect",
            "--query",
            "graph.unknown",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run unknown query");
    assert_eq!(err.status.code(), Some(2));
    let payload: Value = serde_json::from_slice(&err.stdout).expect("error JSON");
    let msg = payload["message"].as_str().unwrap_or_default();
    assert!(msg.contains("graph.packages"), "message: {msg}");
}

#[test]
fn trace_symbol_call_chains_walk_callers_callees_cycles_and_unresolved() {
    let ws = make_workspace();

    // Multi-hop callers + callees of core_pkg::root_api at depth 2.
    let doc = run_json(
        ws.path(),
        &[
            "trace",
            "--symbol",
            "core_pkg::root_api",
            "--callers",
            "--callees",
            "--depth",
            "2",
        ],
    );
    assert_eq!(doc["kind"], "trace-chain");
    assert_eq!(doc["target"], "core_pkg::root_api");
    assert_eq!(doc["depth"], 2);

    let callers = doc["callers"].as_array().expect("callers");
    assert!(
        callers
            .iter()
            .any(|h| h["symbol"] == "mid_pkg::middle" && h["depth"] == 1),
        "callers: {callers:#?}"
    );
    assert!(
        callers
            .iter()
            .any(|h| h["symbol"] == "app_pkg::main" && h["depth"] == 2),
        "callers: {callers:#?}"
    );

    let callees = doc["callees"].as_array().expect("callees");
    assert!(
        callees
            .iter()
            .any(|h| h["symbol"] == "core_pkg::leaf::compute" && h["depth"] == 1),
        "callees: {callees:#?}"
    );
    assert!(
        callees
            .iter()
            .any(|h| h["symbol"] == "core_pkg::leaf::helper" && h["depth"] == 2),
        "callees: {callees:#?}"
    );

    let unresolved = doc["unresolved_callees"]
        .as_array()
        .expect("unresolved_callees");
    assert!(
        unresolved
            .iter()
            .any(|u| u["name"] == "push" && u["reason"] == "method-call"),
        "unresolved: {unresolved:#?}"
    );
    assert!(
        unresolved
            .iter()
            .any(|u| u["name"] == "println!" && u["reason"] == "macro-call"),
        "unresolved: {unresolved:#?}"
    );
    assert!(
        unresolved
            .iter()
            .any(|u| u["name"] == "Vec::new" && u["reason"] == "external-call"),
        "unresolved: {unresolved:#?}"
    );

    // Cycle handling terminates cleanly.
    let cycle = run_json(
        ws.path(),
        &[
            "trace",
            "--symbol",
            "core_pkg::cycle_a",
            "--callees",
            "--depth",
            "4",
        ],
    );
    assert_eq!(cycle["kind"], "trace-chain");
    assert_eq!(cycle["callees"].as_array().expect("cycle callees").len(), 1);
    assert_eq!(cycle["callees"][0]["symbol"], "core_pkg::cycle_b");

    // Existing `trace --symbol` without chain flags preserves `visibility-trace`.
    let legacy = run_json(ws.path(), &["trace", "--symbol", "core_pkg::root_api"]);
    assert_eq!(legacy["kind"], "visibility-trace");

    // Flag conflict validation before early returns.
    for bad_args in [
        vec!["trace", "--dependency", "core-pkg", "--callers"],
        vec!["trace", "--path", "app_pkg", "core_pkg", "--callees"],
        vec!["trace", "--error", "-", "--depth", "2"],
    ] {
        let out = binary()
            .current_dir(ws.path())
            .args(&bad_args)
            .args(["--format", "json", "--quiet"])
            .output()
            .expect("run conflicting trace flags");
        assert_eq!(out.status.code(), Some(2), "args={bad_args:?}");
    }
}

#[test]
fn trace_error_resolves_panic_and_rustc_frames_from_file_and_stdin() {
    let ws = make_workspace();
    let abs_mid = ws.path().join("crates/mid/src/lib.rs");
    let trace_text = format!(
        "\
thread 'main' panicked at crates/core/src/leaf.rs:2:5:
boom
stack backtrace:
   0: core_pkg::root_api
             at ./crates/core/src/lib.rs:4:13
   1: mid_pkg::middle
             at {}:4:5
   2: std::panicking::begin_panic
             at /rustc/abcdef/library/std/src/panicking.rs:100:5
error[E0308]: mismatched types
 --> crates/app/src/missing.rs:9:1
",
        abs_mid.display()
    );

    let log_path = ws.path().join("panic.log");
    fs::write(&log_path, &trace_text).expect("write panic.log");

    // From file.
    let doc = run_json(ws.path(), &["trace", "--error", "panic.log"]);
    assert_eq!(doc["kind"], "trace-error");
    assert_eq!(doc["summary"]["total_frames"], 5);
    assert_eq!(doc["summary"]["resolved_frames"], 3);
    assert_eq!(doc["summary"]["external_frames"], 1);
    assert_eq!(doc["summary"]["unresolved_frames"], 1);

    let frames = doc["frames"].as_array().expect("frames");
    assert_eq!(frames[0]["status"], "resolved");
    assert_eq!(frames[0]["file"], "crates/core/src/leaf.rs");
    assert_eq!(frames[0]["package"], "core-pkg");
    assert_eq!(frames[0]["function"], "core_pkg::leaf::compute");
    assert_eq!(
        frames[0]["direct_importers"],
        json!(["crates/core/src/lib.rs"])
    );

    assert_eq!(frames[2]["status"], "resolved");
    assert_eq!(frames[2]["file"], "crates/mid/src/lib.rs");
    assert_eq!(frames[2]["function"], "mid_pkg::middle");
    assert_eq!(
        frames[2]["direct_importers"],
        json!(["crates/app/src/main.rs"])
    );

    assert_eq!(frames[3]["status"], "external");
    assert_eq!(frames[4]["status"], "unresolved");

    // From stdin `-` with zero workspace frames still exits 0.
    let stdin_out = binary()
        .current_dir(ws.path())
        .args(["trace", "--error", "-", "--format", "json", "--quiet"])
        .write_stdin(
            "   0: std::rt::lang_start\n             at /rustc/123/library/std/src/rt.rs:10:5\n",
        )
        .output()
        .expect("run trace --error -");
    assert!(
        stdin_out.status.success(),
        "expected exit 0 when zero workspace frames resolve: stderr={}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    let stdin_doc: Value = serde_json::from_slice(&stdin_out.stdout).expect("stdin JSON");
    assert_eq!(stdin_doc["kind"], "trace-error");
    assert_eq!(stdin_doc["source"], "stdin");
    assert_eq!(stdin_doc["summary"]["resolved_frames"], 0);
    assert_eq!(stdin_doc["summary"]["external_frames"], 1);
}

#[test]
fn graph_queries_reject_invalid_types_unknown_fields_and_missing_files() {
    let ws = make_workspace();
    let bad_queries = [
        r#"{"op":"graph.edges","params":{"limit":"1"}}"#,
        r#"{"op":"graph.edges","params":{"limit":-1}}"#,
        r#"{"op":"graph.edges","params":{"view":3}}"#,
        r#"{"op":"graph.edges","params":{"unknown_view":"crates"}}"#,
        r#"{"op":"graph.modules","params":{"package":5}}"#,
        r#"{"op":"graph.modules","params":"x"}"#,
        r#"{"op":"graph.modules","unknown_params":{"package":"core-pkg"}}"#,
        r#"{"op":"graph.items","params":{"file":7}}"#,
        r#"{"op":"graph.items","params":{"file":"crates/core/src/nope.rs"}}"#,
        r#"{"op":"graph.items","params":{"kind":"fn"}}"#,
        r#"{"op":"graph.items","params":{"visibility":"invalid"}}"#,
    ];
    for query in bad_queries {
        let out = binary()
            .current_dir(ws.path())
            .args(["inspect", "--query", query, "--format", "json", "--quiet"])
            .output()
            .expect("run invalid query");
        assert_eq!(out.status.code(), Some(2), "expected exit 2 for {query}");
    }
}

#[test]
fn impact_closure_includes_qualified_paths_inside_macro_arguments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[package]
name = "macro-edge"
version = "0.1.0"
edition = "2021"
"#,
    );
    write(
        root,
        "src/lib.rs",
        r#"pub mod viamacro;

pub fn show() {
    println!("{}", viamacro::text());
}
"#,
    );
    write(
        root,
        "src/viamacro.rs",
        r#"pub fn text() -> &'static str {
    "hello"
}
"#,
    );

    let doc = run_json(root, &["inspect", "--impact-closure", "src/viamacro.rs"]);
    assert_eq!(doc["total_affected_files"], 1, "{doc:#}");
    assert_eq!(doc["direct_importers"][0]["file"], "src/lib.rs");
}

fn make_chain_edge_cases_workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        r#"[package]
name = "demo"
version = "0.1.0"
edition = "2021"
"#,
    );
    write(
        root,
        "src/lib.rs",
        r"pub fn helper(x: i32) -> i32 {
    x + 1
}

pub fn shadow_let() -> i32 {
    let helper = |x: i32| x + 2;
    helper(1)
}

pub fn shadow_param(helper: fn(i32) -> i32) -> i32 {
    helper(1)
}

macro_rules! call_helper {
    () => {
        crate::helper(5)
    };
}

pub fn uses_ws_macro() -> i32 {
    call_helper!()
}

pub const FROM_CONST: i32 = const_target();

pub const fn const_target() -> i32 {
    7
}

pub struct A;
impl A {
    pub fn new() -> Self {
        Self
    }
    pub fn hit(&self) {}
}

pub struct B;
impl B {
    pub fn new() -> Self {
        Self
    }
}

pub fn call_method(a: &A) {
    a.hit();
}

pub fn same_line_calls() {
    let _ = (A::new(), Vec::<u8>::new());
}
",
    );
    dir
}

#[test]
fn trace_chain_handles_shadowing_and_workspace_macros() {
    let dir = make_chain_edge_cases_workspace();
    let root = dir.path();

    for sym in ["demo::shadow_let", "demo::shadow_param"] {
        let doc = run_json(root, &["trace", "--symbol", sym, "--callees"]);
        assert_eq!(doc["callees"], json!([]), "{doc:#}");
        assert!(
            doc["unresolved_callees"]
                .as_array()
                .expect("unresolved")
                .iter()
                .any(|u| u["name"] == "helper" && u["reason"] == "dynamic-call"),
            "{doc:#}"
        );
    }

    let helper_callers = run_json(root, &["trace", "--symbol", "demo::helper", "--callers"]);
    assert_eq!(helper_callers["callers"], json!([]), "{helper_callers:#}");
    assert!(
        helper_callers["unresolved_callers"]
            .as_array()
            .expect("unresolved_callers")
            .iter()
            .any(|u| u["reason"] == "macro-token"),
        "{helper_callers:#}"
    );

    let ws_macro = run_json(
        root,
        &["trace", "--symbol", "demo::uses_ws_macro", "--callees"],
    );
    assert!(
        ws_macro["unresolved_callees"]
            .as_array()
            .expect("unresolved")
            .iter()
            .any(|u| u["name"] == "call_helper!" && u["reason"] == "macro-call"),
        "{ws_macro:#}"
    );
}

#[test]
fn trace_chain_reports_unresolved_callers_same_line_and_ambiguity() {
    let dir = make_chain_edge_cases_workspace();
    let root = dir.path();

    let const_callers = run_json(
        root,
        &["trace", "--symbol", "demo::const_target", "--callers"],
    );
    assert!(
        const_callers["unresolved_callers"]
            .as_array()
            .expect("unresolved_callers")
            .iter()
            .any(|u| u["reason"] == "non-function-owner" && u["name"] == "demo::FROM_CONST"),
        "{const_callers:#}"
    );

    let hit_callers = run_json(root, &["trace", "--symbol", "demo::A::hit", "--callers"]);
    assert!(
        hit_callers["unresolved_callers"]
            .as_array()
            .expect("unresolved_callers")
            .iter()
            .any(|u| u["reason"] == "method-call" && u["name"] == "hit"),
        "{hit_callers:#}"
    );

    let same_line = run_json(
        root,
        &["trace", "--symbol", "demo::same_line_calls", "--callees"],
    );
    assert!(
        same_line["callees"]
            .as_array()
            .expect("callees")
            .iter()
            .any(|h| h["symbol"] == "demo::A::new"),
        "{same_line:#}"
    );
    assert!(
        same_line["unresolved_callees"]
            .as_array()
            .expect("unresolved")
            .iter()
            .any(|u| u["name"] == "Vec::new" && u["reason"] == "external-call"),
        "{same_line:#}"
    );

    let amb = binary()
        .current_dir(root)
        .args([
            "trace",
            "--symbol",
            "src/lib.rs:new",
            "--callers",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run ambiguous trace");
    assert_eq!(amb.status.code(), Some(2));
    let msg = serde_json::from_slice::<Value>(&amb.stdout).expect("error JSON")["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        msg.contains("demo::A::new") && msg.contains("demo::B::new"),
        "{msg}"
    );
}

#[test]
fn trace_error_handles_spaces_windows_drives_and_cwd_paths() {
    let outer = tempfile::tempdir().expect("tempdir");
    let ws_root = outer.path().join("sp ace").join("ws");
    write(
        &ws_root,
        "Cargo.toml",
        r#"[package]
name = "spaced"
version = "0.1.0"
edition = "2021"
"#,
    );
    write(&ws_root, "src/lib.rs", "pub fn entry() {}\n");

    let subdir = ws_root.join("logs");
    fs::create_dir_all(&subdir).expect("create logs dir");
    let abs_lib = ws_root.join("src/lib.rs");
    let trace_text = format!(
        "   0: spaced::entry\n             at {}:1:1\n   1: ext\n             at C:\\other\\src\\lib.rs:9:2\n",
        abs_lib.display()
    );
    fs::write(subdir.join("err.log"), trace_text).expect("write err.log");

    // Run from `logs/` with `--manifest-path ../Cargo.toml` and relative `--error err.log`.
    let output = binary()
        .current_dir(&subdir)
        .args([
            "trace",
            "--manifest-path",
            "../Cargo.toml",
            "--error",
            "err.log",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run trace --error from subdir");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(doc["summary"]["resolved_frames"], 1, "{doc:#}");
    assert_eq!(doc["summary"]["external_frames"], 1, "{doc:#}");
    assert_eq!(doc["frames"][0]["file"], "src/lib.rs");
    assert_eq!(doc["frames"][1]["status"], "external");
}
