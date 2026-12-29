//! Black-box tests of `--trace` on `visibility`, `deps` and `dupes`.
//!
//! Each test writes a small workspace to a temporary directory, runs the
//! command with `--trace` and `--format json`, and checks the trace document.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// The library `base`, the library `mid` that uses `base`, and the binary
/// `app` that uses `mid`.
const FILES: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"mid\", \"base\"]\nresolver = \"3\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nmid = { path = \"../mid\" }\n",
    ),
    (
        "mid/Cargo.toml",
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nbase = { path = \"../base\" }\n",
    ),
    (
        "base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    ),
    (
        "app/src/main.rs",
        "fn main() {\n    mid::run(&base_thing());\n}\n\nfn base_thing() -> mid::Thing {\n    mid::make()\n}\n",
    ),
    (
        "mid/src/lib.rs",
        "pub use base::Thing;\n\
         pub fn run(thing: &Thing) {\n    \
             base::direct();\n    \
             thing.method();\n    \
             let _ = stringify!(base::by_macro);\n\
         }\n\
         pub fn make() -> Thing {\n    \
             Thing\n\
         }\n\
         #[cfg(test)]\n\
         mod tests {\n    \
             use base::direct;\n\
         }\n",
    ),
    (
        "base/src/lib.rs",
        "pub fn direct() {}\n\
         pub struct Thing;\n\
         impl Thing {\n    \
             pub fn method(&self) {}\n\
         }\n\
         pub fn by_macro() {}\n\
         pub fn unused() {}\n",
    ),
];

fn workspace(extra: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    for (path, text) in FILES.iter().chain(extra) {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create a folder");
    }
    fs::write(path, text).expect("write a file");
}

/// Runs the command and returns the exit code and the JSON document.
fn run(dir: &TempDir, args: &[&str]) -> (Option<i32>, Value) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args(args)
        .args(["--format", "json", "--quiet", "--manifest-path"])
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    let json = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "the output is JSON: {err}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code(), json)
}

/// The uses of the one traced item as `file:line credit` strings.
fn uses(trace: &Value) -> Vec<String> {
    let items = trace["items"].as_array().expect("the trace has items");
    assert_eq!(items.len(), 1, "{trace:#}");
    items[0]["uses"]
        .as_array()
        .expect("the item has uses")
        .iter()
        .map(|entry| {
            format!(
                "{}:{} {}",
                entry["file"].as_str().unwrap_or_default(),
                entry["line"],
                entry["credit"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

#[test]
fn a_visibility_trace_labels_a_path_a_method_name_and_macro_tokens() {
    let dir = workspace(&[]);
    let (code, trace) = run(&dir, &["dead-code", "--trace", "base::direct"]);
    assert_eq!(code, Some(0), "{trace:#}");
    assert_eq!(trace["kind"], "visibility-trace");
    assert_eq!(trace["trace"], "base::direct");
    assert_eq!(
        uses(&trace),
        ["mid/src/lib.rs:3 path", "mid/src/lib.rs:12 import"]
    );
    let item = &trace["items"][0];
    assert_eq!(item["path"], "direct");
    assert_eq!(item["crate"], "base");
    assert_eq!(item["file"], "base/src/lib.rs");
    assert_eq!(item["line"], 1);
    assert_eq!(item["is_used"], true);
    assert_eq!(item["uses"][1]["test_only"], true);

    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::Thing::method"]);
    assert_eq!(uses(&trace), ["mid/src/lib.rs:4 method-name"]);
    assert_eq!(trace["items"][0]["uses"][0]["class"], "untyped");
    assert_eq!(
        trace["items"][0]["undecided"].as_array().map(Vec::len),
        Some(1),
        "only an untyped credit keeps the method: {trace:#}"
    );

    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::by_macro"]);
    assert_eq!(uses(&trace), ["mid/src/lib.rs:5 macro-tokens"]);
}

#[test]
fn a_visibility_trace_gives_the_verdict_of_an_unused_item() {
    let dir = workspace(&[]);
    let (code, trace) = run(&dir, &["dead-code", "--trace", "base::unused"]);
    assert_eq!(code, Some(0), "{trace:#}");
    let item = &trace["items"][0];
    assert_eq!(item["is_used"], false);
    assert_eq!(item["findings"][0], "dead-public");
    assert_eq!(uses(&trace), Vec::<String>::new());
}

#[test]
fn a_visibility_trace_names_a_published_crate_hold() {
    let dir = workspace(&[(
        "base/Cargo.toml",
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::unused"]);
    let item = &trace["items"][0];
    assert_eq!(item["findings"], serde_json::json!([]), "{trace:#}");
    assert!(
        item["holds"]
            .as_array()
            .is_some_and(|holds| holds.iter().any(|hold| hold == "published-crate")),
        "{trace:#}"
    );
}

#[test]
fn a_visibility_trace_names_a_glob_reexport_hold() {
    let dir = workspace(&[(
        "base/src/lib.rs",
        "mod inner {\n    pub fn deep() {}\n}\npub use inner::*;\n",
    )]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::inner::deep"]);
    let holds = &trace["items"][0]["holds"];
    assert!(
        holds
            .as_array()
            .is_some_and(|holds| holds.iter().any(|hold| hold == "glob-reexport")),
        "{trace:#}"
    );
}

#[test]
fn a_visibility_trace_names_the_gap_that_holds_an_item() {
    let deep = "(".repeat(20_000);
    let dir = workspace(&[
        ("mid/src/lib.rs", "mod api;\nmod deep;\n"),
        ("mid/src/api.rs", "pub(crate) fn helper() {}\n"),
        ("mid/src/deep.rs", &deep),
    ]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "mid::api::helper"]);
    let item = &trace["items"][0];
    assert_eq!(item["findings"], serde_json::json!([]), "{trace:#}");
    assert_eq!(item["holds"], serde_json::json!(["graph-gap"]), "{trace:#}");
    let reason = item["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("does not have"), "{reason}");
}

#[test]
fn a_trace_of_an_unknown_item_is_an_input_error() {
    let dir = workspace(&[]);
    let (code, error) = run(&dir, &["dead-code", "--trace", "base::missing"]);
    assert_eq!(code, Some(2), "{error:#}");
    assert_eq!(error["error"], true, "{error:#}");
}

#[test]
fn a_deps_trace_lists_each_use_site_with_its_context() {
    let dir = workspace(&[]);
    let (code, trace) = run(
        &dir,
        &["dead-code", "--offline", "--trace-dependency", "base"],
    );
    assert_eq!(code, Some(0), "{trace:#}");
    assert_eq!(trace["kind"], "deps-trace");
    assert_eq!(trace["package_name"], "base");
    assert_eq!(trace["is_used"], true);
    let declarations = trace["declarations"].as_array().expect("declarations");
    assert_eq!(declarations.len(), 1, "{trace:#}");
    assert_eq!(declarations[0]["package"], "mid");
    assert_eq!(declarations[0]["section"], "dependencies");
    assert_eq!(declarations[0]["line"], 8);
    let sites: Vec<String> = trace["uses"]
        .as_array()
        .expect("uses")
        .iter()
        .map(|site| {
            format!(
                "{}:{} {} {}",
                site["file"].as_str().unwrap_or_default(),
                site["line"],
                site["context"].as_str().unwrap_or_default(),
                site["via"].as_str().unwrap_or_default()
            )
        })
        .collect();
    assert_eq!(
        sites,
        [
            "mid/src/lib.rs:1 lib import",
            "mid/src/lib.rs:3 lib path",
            "mid/src/lib.rs:5 lib macro-tokens",
            "mid/src/lib.rs:12 unit-test import",
        ]
    );
    assert_eq!(trace["findings"], Value::Array(Vec::new()));
}

#[test]
fn a_deps_trace_of_an_unused_dependency_shows_the_finding() {
    let dir = workspace(&[(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\nmid = { path = \"../mid\" }\nbase = { path = \"../base\" }\n",
    )]);
    let (_, trace) = run(
        &dir,
        &["dead-code", "--offline", "--trace-dependency", "base"],
    );
    let rules: Vec<&str> = trace["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter_map(|finding| finding["rule"].as_str())
        .collect();
    assert_eq!(rules, ["unused-dependency"], "{trace:#}");
    assert_eq!(trace["is_used"], true, "mid uses it");
    let used: Vec<String> = trace["declarations"]
        .as_array()
        .expect("declarations")
        .iter()
        .map(|entry| {
            format!(
                "{} {}",
                entry["package"].as_str().unwrap_or_default(),
                entry["used"]
            )
        })
        .collect();
    assert_eq!(used, ["app false", "mid true"], "{trace:#}");
}

#[test]
fn a_deps_trace_of_an_unknown_dependency_is_an_input_error() {
    let dir = workspace(&[]);
    let (code, error) = run(
        &dir,
        &["dead-code", "--offline", "--trace-dependency", "missing"],
    );
    assert_eq!(code, Some(2), "{error:#}");
    assert_eq!(error["error"], true, "{error:#}");
}

#[test]
fn a_dupes_trace_lists_the_instances_of_one_group() {
    let body = "pub fn a(values: &[u32]) -> u32 {\n    let mut total = 0;\n    for value in values {\n        if *value > 10 {\n            total += value * 2;\n        } else {\n            total += value + 1;\n        }\n    }\n    total\n}\n";
    let second = body.replace("pub fn a", "pub fn b");
    let dir = workspace(&[("base/src/one.rs", body), ("base/src/two.rs", &second)]);
    write(
        dir.path(),
        "base/src/lib.rs",
        "pub mod one;\npub mod two;\n",
    );
    let (_, report) = run(
        &dir,
        &["duplication", "--min-tokens", "20", "--min-lines", "3"],
    );
    let fingerprint = report["findings"][0]["fingerprint"]
        .as_str()
        .unwrap_or_else(|| panic!("a clone group: {report:#}"))
        .to_owned();
    let (code, trace) = run(
        &dir,
        &[
            "duplication",
            "--min-tokens",
            "20",
            "--min-lines",
            "3",
            "--trace",
            &fingerprint,
        ],
    );
    assert_eq!(code, Some(0), "{trace:#}");
    assert_eq!(trace["kind"], "duplication-trace");
    let standalone = run(
        &dir,
        &[
            "trace",
            "--clone",
            &fingerprint,
            "--min-tokens",
            "20",
            "--min-lines",
            "3",
        ],
    );
    assert_eq!(standalone.1, trace);
    assert_eq!(trace["fingerprint"], fingerprint.as_str());
    let files: Vec<&str> = trace["clone_groups"][0]["instances"]
        .as_array()
        .expect("instances")
        .iter()
        .filter_map(|instance| instance["file"].as_str())
        .collect();
    assert_eq!(files, ["base/src/one.rs", "base/src/two.rs"]);

    let (code, _) = run(&dir, &["duplication", "--trace", "dup:00000000"]);
    assert_eq!(code, Some(2));
}

#[test]
fn a_trace_refuses_a_format_without_a_trace_form() {
    let dir = workspace(&[]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args(["dead-code", "--trace", "base::direct", "--format", "sarif"])
        .arg("--manifest-path")
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_human_trace_names_each_use() {
    let dir = workspace(&[]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args(["dead-code", "--quiet", "--trace", "base::Thing::method"])
        .arg("--manifest-path")
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("mid/src/lib.rs:4"), "{text}");
    assert!(text.contains("method-name"), "{text}");
}

#[test]
fn a_reexport_trace_does_not_list_its_own_use_item() {
    let dir = workspace(&[]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "mid::Thing"]);
    // The `pub use` item at mid/src/lib.rs:1 is the traced item itself.
    assert_eq!(
        uses(&trace),
        [
            "app/src/main.rs:5 path",
            "mid/src/lib.rs:2 path",
            "mid/src/lib.rs:7 path",
            "mid/src/lib.rs:8 path",
        ]
    );
}

#[test]
fn a_visibility_trace_gives_the_line_of_the_name_of_a_method_chain() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "pub fn run(thing: &base::Thing) {\n    let _ = thing\n        .clone_ref()\n        .method();\n}\n",
    )]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::Thing::method"]);
    assert_eq!(uses(&trace), ["mid/src/lib.rs:4 method-name"]);
}

#[test]
fn a_visibility_trace_gives_the_line_of_an_attribute_and_a_doc_code_block() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "/// Runs.\n\
         ///\n\
         /// ```\n\
         /// base::direct();\n\
         /// ```\n\
         pub fn documented() {}\n\
         \n\
         /// Tagged.\n\
         #[tool::tag(base::by_macro)]\n\
         pub fn tagged() {}\n",
    )]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::direct"]);
    assert_eq!(uses(&trace), ["mid/src/lib.rs:4 doc-code"]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::by_macro"]);
    assert_eq!(uses(&trace), ["mid/src/lib.rs:9 attribute"]);
}

#[test]
fn a_visibility_trace_follows_the_kinds_of_the_configuration() {
    let dir = workspace(&[(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"mid\", \"base\"]\nresolver = \"3\"\n\n\
         [workspace.metadata.fallow.visibility]\nkinds = [\"unnecessary-public\"]\n",
    )]);
    let (_, trace) = run(&dir, &["dead-code", "--trace", "base::unused"]);
    assert_eq!(
        trace["items"][0]["findings"],
        Value::Array(Vec::new()),
        "{trace:#}"
    );
}

#[test]
fn inspect_limits_evidence_to_the_requested_file_or_symbol() {
    let dir = workspace(&[]);
    let (code, file) = run(&dir, &["inspect", "--file", "./base/src/lib.rs"]);
    assert_eq!(code, Some(0), "{file:#}");
    assert_eq!(file["kind"], "inspect");
    assert_eq!(file["file"], "base/src/lib.rs");
    assert!(file["hotspots"].is_array());
    assert!(
        file["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|i| i["path"] == "unused")
    );
    assert!(
        file["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .any(|f| f["rule"] == "dead-public")
    );
    for symbol in ["base::direct", "base/src/lib.rs:direct"] {
        let (code, item) = run(&dir, &["inspect", "--symbol", symbol]);
        assert_eq!(code, Some(0), "{item:#}");
        assert_eq!(
            uses(&item),
            ["mid/src/lib.rs:3 path", "mid/src/lib.rs:12 import"]
        );
        assert_eq!(item["complexity"].as_array().expect("functions").len(), 1);
        assert_eq!(item["complexity"][0]["name"], "direct");
        assert_eq!(item["complexity"][0]["cyclomatic"], 1);
        assert_eq!(item["findings"], serde_json::json!([]));
    }
    for args in [["--file", "missing.rs"], ["--symbol", "base::missing"]] {
        let (code, error) = run(&dir, &["inspect", args[0], args[1]]);
        assert_eq!(code, Some(2), "{error:#}");
        assert_eq!(error["error"], true);
    }
}

#[test]
fn guard_matches_future_modules_packages_and_source_exclusions() {
    let dir = workspace(&[(
        "Cargo.toml",
        r#"
[workspace]
members = ["app", "mid", "base"]
resolver = "3"
[workspace.metadata.fallow.boundaries.groups]
libs = ["base", "mid"]
[[workspace.metadata.fallow.boundaries.crates]]
rule = "no-app"
from = ["@libs"]
deny = ["app"]
[[workspace.metadata.fallow.boundaries.modules]]
rule = "isolated"
package = "base"
from = ["crate::internal"]
deny = ["crate::ui"]
[[workspace.metadata.fallow.boundaries.sources]]
rule = "no-print"
paths = ["base/src"]
exclude = ["base/src/lib.rs"]
deny = ["println!"]
"#,
    )]);
    let (code, doc) = run(
        &dir,
        &[
            "guard",
            "./base/src/internal/new.rs",
            "base/src/lib.rs",
            "app/src/main.rs",
        ],
    );
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["kind"], "guard");
    let files = &doc["files"];
    assert_eq!(files[0]["path"], "base/src/internal/new.rs");
    assert_eq!(files[0]["exists"], false);
    assert!(!dir.path().join("base/src/internal").exists());
    let names = |i: usize| {
        files[i]["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .map(|r| r["rule"].as_str().expect("name"))
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(names(0), ["isolated", "no-app", "no-print"].into());
    assert_eq!(files[1]["exists"], true);
    assert_eq!(names(1), ["no-app"].into());
    assert!(names(2).is_empty());
    assert_eq!(run(&dir, &["guard", "../outside.rs"]).0, Some(2));
}

#[test]
fn path_traces_follow_directed_imports_across_crates() {
    let dir = workspace(&[]);
    let (code, doc) = run(
        &dir,
        &["trace", "--path", "app/src/main.rs", "base/src/lib.rs"],
    );
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["kind"], "path-trace");
    assert_eq!(doc["reachable"], true);
    assert_eq!(doc["hops"], 2);
    assert_eq!(doc["path"][0]["from"], "app/src/main.rs");
    assert_eq!(doc["path"][0]["to"], "mid/src/lib.rs");
    assert_eq!(doc["path"][1]["to"], "base/src/lib.rs");
    assert_eq!(run(&dir, &["trace", "--path", "app", "base"]).1["hops"], 2);
    for (to, reachable) in [("app", false), ("base", true)] {
        let (code, path) = run(&dir, &["trace", "--path", "base", to]);
        assert_eq!(code, Some(0), "{path:#}");
        assert_eq!(path["reachable"], reachable);
        assert_eq!(path["path"], serde_json::json!([]));
    }
    assert_eq!(run(&dir, &["trace", "--path", "app", "missing"]).0, Some(2));
}

#[test]
fn path_traces_choose_a_short_route_despite_cycles() {
    let dir = workspace(&[
        ("base/src/lib.rs", "mod a; mod b; mod c; mod d; mod e;"),
        (
            "base/src/a.rs",
            "use crate::b::b; use crate::d::d; pub fn a() {}",
        ),
        ("base/src/b.rs", "use crate::c::c; pub fn b() {}"),
        ("base/src/c.rs", "use crate::e::e; pub fn c() {}"),
        (
            "base/src/d.rs",
            "use crate::a::a; use crate::e::e; pub fn d() {}",
        ),
        ("base/src/e.rs", "pub fn e() {}"),
    ]);
    let (code, doc) = run(&dir, &["trace", "--path", "base::a", "base::e"]);
    assert_eq!(code, Some(0), "{doc:#}");
    assert_eq!(doc["hops"], 2);
    assert_eq!(doc["path"][0]["to"], "base::d");
}

#[test]
fn standalone_traces_keep_the_original_documents() {
    let dir = workspace(&[]);
    for (new, old) in [
        (
            vec!["trace", "base::direct"],
            vec!["dead-code", "--trace", "base::direct"],
        ),
        (
            vec!["trace", "--dependency", "base"],
            vec!["dead-code", "--trace-dependency", "base"],
        ),
    ] {
        let (code, doc) = run(&dir, &new);
        assert_eq!(code, Some(0), "{doc:#}");
        assert_eq!(doc, run(&dir, &old).1);
    }
}

#[test]
fn inspecting_a_symbol_excludes_other_items_on_its_line() {
    let dir = workspace(&[(
        "base/src/lib.rs",
        "pub fn unused() {} pub fn direct() {} pub fn other() {}\n",
    )]);
    let (code, item) = run(&dir, &["inspect", "--symbol", "base::direct"]);
    assert_eq!(code, Some(0), "{item:#}");
    assert_eq!(item["complexity"].as_array().expect("functions").len(), 1);
    assert_eq!(item["complexity"][0]["name"], "direct");
    assert_eq!(item["findings"], serde_json::json!([]));
}

#[test]
fn guard_uses_declared_module_paths_and_effective_rule_levels() {
    let dir = workspace(&[
        ("base/src/lib.rs", "#[path = \"shared.rs\"] mod internals;"),
        ("base/src/shared.rs", "pub fn direct() {}"),
        (
            "Cargo.toml",
            r#"
[workspace]
members = ["app", "mid", "base"]
resolver = "3"
[workspace.metadata.fallow.rules]
isolated = "warn"
no-print = "off"
[[workspace.metadata.fallow.boundaries.modules]]
rule = "isolated"
package = "base"
from = ["crate::internals"]
deny = ["crate::ui"]
[[workspace.metadata.fallow.boundaries.sources]]
rule = "no-print"
paths = ["base/src"]
deny = ["println!"]
"#,
        ),
    ]);
    let (code, report) = run(&dir, &["guard", "base/src/shared.rs"]);
    assert_eq!(code, Some(0), "{report:#}");
    let file = &report["files"][0];
    assert_eq!(file["modules"], serde_json::json!(["crate::internals"]));
    assert_eq!(file["rules"].as_array().expect("rules").len(), 1);
    assert_eq!(file["rules"][0]["severity"], "warn");
    assert_eq!(file["rules"][0]["rule"], "isolated");
}

#[test]
fn path_traces_keep_named_and_glob_reexports_as_separate_hops() {
    let dir = workspace(&[
        (
            "base/src/lib.rs",
            "mod user; mod facade; mod implementation;",
        ),
        ("base/src/user.rs", "use crate::facade::run;"),
        ("base/src/implementation.rs", "pub fn run() {}"),
    ]);
    for name in ["run", "*"] {
        write(
            dir.path(),
            "base/src/facade.rs",
            &format!("pub use crate::implementation::{name};"),
        );
        let (code, route) = run(
            &dir,
            &["trace", "--path", "base::user", "base::implementation"],
        );
        assert_eq!(code, Some(0), "{route:#}");
        assert_eq!(route["hops"], 2, "{route:#}");
        assert_eq!(route["path"][0]["to"], "base::facade");
    }
}

#[test]
fn path_traces_stop_at_the_first_import_in_a_chain() {
    let dir = workspace(&[
        (
            "base/src/lib.rs",
            "mod client; mod middle; mod z; mod core;",
        ),
        (
            "base/src/client.rs",
            "use crate::z::run; fn f(){crate::z::nested::call();}",
        ),
        (
            "base/src/z.rs",
            "pub use crate::middle::run; pub(crate) use crate::middle::nested;",
        ),
        ("base/src/middle.rs", "pub use crate::core::{run, nested};"),
        (
            "base/src/core.rs",
            "pub fn run() {} pub mod nested { pub fn call() {} }",
        ),
    ]);
    let (code, route) = run(
        &dir,
        &["trace", "--path", "base/src/client.rs", "base/src/core.rs"],
    );
    assert_eq!(code, Some(0), "{route:#}");
    assert_eq!(route["hops"], 3, "{route:#}");
    assert_eq!(route["path"][0]["to"], "base/src/z.rs");
}

#[test]
fn file_routes_keep_distinct_sources_of_one_module() {
    let dir = workspace(&[
        (
            "base/src/lib.rs",
            r#"#[cfg(unix)] #[path="unix.rs"] mod imp;
#[cfg(windows)] #[path="windows.rs"] mod imp;
include!("extra.rs");
mod common;"#,
        ),
        ("base/src/unix.rs", "use crate::common::run;"),
        ("base/src/windows.rs", ""),
        ("base/src/extra.rs", "use crate::common::run;"),
        ("base/src/common.rs", "pub fn run() {}"),
    ]);
    for (name, reachable) in [("unix", true), ("windows", false), ("extra", true)] {
        let path = format!("base/src/{name}.rs");
        let (code, doc) = run(&dir, &["trace", "--path", &path, "base/src/common.rs"]);
        assert_eq!(code, Some(0), "{doc:#}");
        assert_eq!(doc["reachable"], reachable, "{doc:#}");
        if reachable {
            assert_eq!(doc["path"][0]["file"], path);
        }
    }
}

#[test]
fn guard_uses_the_package_of_the_target_and_predicts_new_target_roots() {
    let dir = workspace(&[
        (
            "Cargo.toml",
            r#"[workspace]
members = ["app", "mid", "base"]
resolver = "3"
[[workspace.metadata.fallow.boundaries.modules]]
rule = "root"
package = "base"
from = ["crate"]
deny = ["crate::private"]
[[workspace.metadata.fallow.boundaries.sources]]
rule = "in-production"
paths = ["base"]
scope = "production"
deny = ["println!"]
"#,
        ),
        (
            "base/src/lib.rs",
            "#[path = \"../../shared/core.rs\"] mod private;",
        ),
        ("shared/core.rs", ""),
    ]);
    let (code, doc) = run(
        &dir,
        &[
            "guard",
            "shared/core.rs",
            "base/tests/new.rs",
            "base/src/bin/task.rs",
            "base/examples/new/main.rs",
        ],
    );
    assert_eq!(code, Some(0), "{doc:#}");
    let files = &doc["files"];
    assert_eq!(files[0]["package"], "base");
    assert_eq!(files[0]["modules"][0], "crate::private");
    assert_eq!(files[0]["rules"][0]["rule"], "root");
    for i in 1..=3 {
        assert_eq!(files[i]["modules"][0], "crate", "{doc:#}");
    }
    assert_eq!(files[1]["rules"].as_array().expect("rules").len(), 1);
    assert_eq!(files[1]["rules"][0]["rule"], "root");
    assert_eq!(files[2]["rules"][0]["rule"], "in-production");
}

#[test]
fn guard_rejects_bad_rules_even_when_the_path_does_not_match() {
    let dir = workspace(&[(
        "Cargo.toml",
        r#"[workspace]
members = ["app", "mid", "base"]
resolver = "3"
[[workspace.metadata.fallow.boundaries.crates]]
rule = "no-tools"
from = ["base"]
deny = ["typo"]
"#,
    )]);
    let (code, error) = run(&dir, &["guard", "app/src/other.rs"]);
    assert_eq!(code, Some(2), "{error:#}");
    assert!(error["message"].as_str().expect("message").contains("typo"));
}
