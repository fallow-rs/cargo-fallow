//! Black-box tests of the `visibility` command.
//!
//! Each test writes a small workspace to a temporary directory and checks the
//! set of findings. A finding is `kind item`, for example
//! `unnecessary_public util::helper`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// The manifests of a workspace with three members: the binary `app`, the
/// library `mid` that `app` uses, and the library `base` that `mid` uses.
const MANIFESTS: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\"]\nresolver = \"3\"\n",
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
        "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [dev-dependencies]\ntesting = { path = \"../testing\" }\n",
    ),
    (
        "testing/Cargo.toml",
        "[package]\nname = \"testing\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    ),
];

/// Writes the workspace with `files` added to the manifests.
fn workspace(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    for (path, text) in MANIFESTS.iter().chain(files) {
        write(dir.path(), path, text);
    }
    for default in [
        "app/src/main.rs",
        "mid/src/lib.rs",
        "base/src/lib.rs",
        "testing/src/lib.rs",
    ] {
        if !dir.path().join(default).exists() {
            write(dir.path(), default, "");
        }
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

/// The visibility section inside a `dead-code` report, or the report itself.
fn vis_section(report: &Value) -> &Value {
    report
        .get("sections")
        .and_then(|sections| sections.get("visibility"))
        .unwrap_or(report)
}

/// The findings of the run, as `kind item` strings, and the undecided list.
fn findings(dir: &TempDir, extra: &[&str]) -> (BTreeSet<String>, BTreeSet<String>) {
    findings_from_report(&report(dir, extra))
}

fn report(dir: &TempDir, extra: &[&str]) -> Value {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .args(extra)
        .output()
        .expect("run the binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("the output is JSON")
}

fn findings_from_report(report: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let vis = vis_section(report);
    let rows = |key: &str| -> BTreeSet<String> {
        vis[key]
            .as_array()
            .expect("an array of findings")
            .iter()
            .map(|row| {
                format!(
                    "{} {}",
                    row["kind"].as_str().unwrap_or_default(),
                    row["item"].as_str().unwrap_or_default()
                )
            })
            .collect()
    };
    (rows("findings"), rows("undecided"))
}

fn set(rows: &[&str]) -> BTreeSet<String> {
    rows.iter().map(|row| (*row).to_owned()).collect()
}

/// `LABEL` and `WIDTH` are used only as captures in a format string,
/// `{LABEL:>WIDTH$}`. They get `unnecessary-public`, as `local` does.
#[test]
fn public_items_get_the_finding_that_their_uses_allow() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            // Split at the capture, so that no literal here is a format string for clippy.
            concat!(
                "pub fn shared() -> String { local(); format!(\"{",
                "LABEL:>WIDTH$}\") }\npub fn local() {}\npub fn unused() {}\n\
                 pub const LABEL: &str = \"x\";\npub const WIDTH: usize = 4;\n\
                 pub mod inner {\n    pub(crate) fn only_here() {}\n    pub(crate) fn wide() {}\n\
                 fn call() { only_here(); }\n}\nmod other { fn f() { crate::inner::wide(); } }\n",
            ),
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public inner",
            "dead-public unused",
            "unnecessary-public LABEL",
            "unnecessary-public WIDTH",
            "unnecessary-public local",
            "unnecessary-restricted-visibility inner::only_here",
        ])
    );
}

#[test]
fn a_generated_file_gets_no_findings() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            "pub mod proto;\npub mod table;\npub mod hand;\npub fn shared() {}\n",
        ),
        (
            "mid/src/proto.rs",
            "// @generated by a code generator\npub fn unused_proto() {}\n",
        ),
        (
            "mid/src/table.rs",
            "// Generated by build.rs. Do not edit.\npub fn unused_table() {}\n",
        ),
        ("mid/src/hand.rs", "pub fn unused_hand() {}\n"),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public hand",
            "dead-public hand::unused_hand",
            "dead-public proto",
            "dead-public table",
        ])
    );
    assert!(undecided.is_empty(), "{undecided:?}");
}

#[test]
fn method_call_gives_credit_through_a_transitive_reexport() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let value = mid::base::Thing::new(); value.used(); }\n",
        ),
        ("mid/src/lib.rs", "pub use base;\n"),
        (
            "base/src/lib.rs",
            "pub struct Thing;\nimpl Thing {\n    pub fn new() -> Self { Self }\n    pub fn used(&self) {}\n}\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
    assert_eq!(undecided, set(&["dead-public Thing::used"]));
}

#[test]
fn only_a_local_named_reexport_is_a_candidate() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod inner { pub fn run() { crate::helper(); } pub fn helper() {} }\n\
             pub use base::Outside;\npub use inner::{\n    run,\n    helper,\n};\npub use inner as moved;\n",
        ),
        ("base/src/lib.rs", "pub struct Outside;\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-public helper"]));
}

#[test]
fn a_reexport_finding_is_on_the_line_of_its_name() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "mod inner { pub fn first() {} pub fn second() {} }\npub use inner::{\n    first,\n    second,\n};\n",
    )]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let lines: BTreeSet<(String, u64)> = vis_section(&report)["findings"]
        .as_array()
        .expect("an array of findings")
        .iter()
        .filter(|row| row["item_kind"] == "reexport")
        .map(|row| {
            (
                row["item"].as_str().unwrap_or_default().to_owned(),
                row["line"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        BTreeSet::from([("first".to_owned(), 3), ("second".to_owned(), 4)])
    );
}

#[test]
fn members_of_a_reexported_type_are_candidates() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let made = mid::Made::new(); made.show(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "mod hidden {\n    pub struct Made { pub size: u8 }\n    impl Made {\n        \
             pub fn new() -> Self { Self { size: 0 }.grow() }\n        pub fn grow(self) -> Self { self }\n        \
             pub fn show(&self) {}\n        pub fn never(&self) {}\n    }\n}\npub use hidden::Made;\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public hidden::Made::never",
            "unnecessary-public hidden::Made::grow",
            "unnecessary-public hidden::Made::size",
        ])
    );
    assert_eq!(
        undecided,
        set(&[
            "dead-public hidden::Made::grow",
            "dead-public hidden::Made::show"
        ])
    );
}

#[test]
fn each_format_names_the_rule_in_kebab_case_and_the_config_takes_the_snake_case_form() {
    let dir = workspace(&[
        ("mid/src/lib.rs", "pub fn unused() {}\n"),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\"]\nresolver = \"3\"\n\n\
             [workspace.metadata.fallow.visibility]\nkinds = [\"dead_public\"]\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public unused"]));
    for (format, needle) in [
        ("sarif", "\"ruleId\":\"dead-public\""),
        ("compact", "dead-public"),
        ("codeclimate", "fallow/dead-public"),
    ] {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("find the binary")
            .args([
                "dead-code",
                "--only-rules",
                "visibility",
                "--report-only",
                "--format",
                format,
                "--quiet",
            ])
            .current_dir(dir.path())
            .output()
            .expect("run the binary");
        let text = String::from_utf8_lossy(&output.stdout).replace([' ', '\n'], "");
        assert!(text.contains(&needle.replace(' ', "")), "{format}: {text}");
        assert!(!text.contains("dead_public"), "{format}: {text}");
    }
}

#[test]
fn a_saved_baseline_has_the_ids_of_the_report() {
    let dir = workspace(&[("mid/src/lib.rs", "pub fn unused() {}\n")]);
    let baseline = dir.path().join("baseline.json");
    let saved = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--format",
            "json",
            "--quiet",
            "--save-baseline",
        ])
        .arg(&baseline)
        .current_dir(dir.path())
        .output()
        .expect("run the binary");
    assert_eq!(saved.status.code(), Some(0));
    let file: Value =
        serde_json::from_str(&fs::read_to_string(&baseline).expect("read the baseline"))
            .expect("JSON");
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
        ])
        .current_dir(dir.path())
        .output()
        .expect("run the binary");
    let report: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    let ids = |value: &Value| -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut stack = vec![value];
        while let Some(next) = stack.pop() {
            match next {
                Value::Object(map) => {
                    if let (Some(Value::String(id)), Some(Value::String(_))) =
                        (map.get("id"), map.get("rule"))
                    {
                        found.insert(id.clone());
                    }
                    stack.extend(map.values());
                }
                Value::Array(items) => stack.extend(items),
                _ => {}
            }
        }
        found
    };
    let saved_ids = ids(&file);
    assert_eq!(saved_ids.len(), 1, "{file:#}");
    assert_eq!(saved_ids, ids(&report), "{file:#}\n{report:#}");
}

#[test]
fn an_excluded_crate_gets_no_findings() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "pub fn unused() {}\nmod inner { pub(crate) fn here() {} fn call() { here(); } }\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public unused",
            "unnecessary-restricted-visibility inner::here",
        ])
    );
    let (found, _) = findings(&dir, &["--exclude-crate", "mid"]);
    assert_eq!(found, set(&[]));
}

#[test]
fn the_exported_api_of_a_published_library_is_an_entry_point() {
    let dir = workspace(&[
        (
            "mid/Cargo.toml",
            "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nbase = { path = \"../base\" }\n",
        ),
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            "pub fn shared() {}\npub fn unused() { base::helper(); }\n\
             mod inner { pub(crate) fn here() {} fn call() { here(); } }\n",
        ),
        (
            "base/src/lib.rs",
            "pub fn helper() {}\npub fn lonely() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    // `mid` is published: its exported items are no findings, and an item
    // that its API calls is live. Its restricted items and the unpublished
    // `base` keep each rule.
    assert_eq!(
        found,
        set(&[
            "dead-public lonely",
            "unnecessary-restricted-visibility inner::here",
        ])
    );
}

#[test]
fn the_publish_list_decides_and_a_binary_target_keeps_each_rule() {
    let manifest = |publish: &str| {
        format!(
            "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{publish}\n\
             [dependencies]\nbase = {{ path = \"../base\" }}\n"
        )
    };
    let files = |publish: &str| {
        vec![
            ("mid/Cargo.toml".to_owned(), manifest(publish)),
            ("mid/src/lib.rs".to_owned(), "pub fn unused() {}\n".to_owned()),
            (
                "mid/src/main.rs".to_owned(),
                "mod tool {\n    pub(crate) fn helper() {}\n    pub fn run() { helper(); }\n}\nfn main() { tool::run(); }\n".to_owned(),
            ),
        ]
    };
    for (publish, expected) in [
        (
            "publish = [\"internal\"]\n",
            vec!["unnecessary-restricted-visibility tool::helper"],
        ),
        (
            "publish = []\n",
            vec![
                "dead-public unused",
                "unnecessary-restricted-visibility tool::helper",
            ],
        ),
    ] {
        let owned = files(publish);
        let borrowed: Vec<(&str, &str)> = owned
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let dir = workspace(&borrowed);
        let (found, _) = findings(&dir, &[]);
        assert_eq!(found, set(&expected), "{publish}");
    }
}

#[test]
fn an_item_that_an_excluded_api_uses_is_live() {
    let dir = workspace(&[
        ("mid/src/lib.rs", "pub fn api() { base::helper(); }\n"),
        ("base/src/lib.rs", "pub fn helper() {}\n"),
    ]);
    let (found, _) = findings(&dir, &["--exclude-crate", "mid"]);
    assert_eq!(found, set(&[]));
}

#[test]
fn a_restricted_type_in_a_wider_signature_keeps_its_visibility() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "mod outer {\n    mod cache {\n        pub(super) struct Span { pub(super) line: u32 }\n        \
         pub(super) struct Snapshot { pub(super) spans: Vec<Span> }\n        \
         pub(super) fn make() -> Snapshot { Snapshot { spans: vec![Span { line: 1 }] } }\n    }\n    \
         fn use_it() -> u32 { cache::make().spans.len() as u32 }\n}\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility outer::cache::Span"),
        "{found:?}"
    );
}

#[test]
fn a_doc_block_credit_does_not_make_a_finding_undecided() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "/// ```\n/// let thing = mid::Thing;\n/// thing.show();\n/// ```\npub struct Thing;\n\
         impl Thing {\n    pub fn show(&self) {}\n}\n",
    )]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
    assert_eq!(undecided, set(&[]));
}

#[test]
fn a_reexport_of_a_required_item_stays() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = mid::graph::Graph.closure(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub mod graph {\n    mod load {\n        pub struct Closure;\n        \
             impl super::Graph {\n            pub fn closure(&self) -> Closure { Closure }\n        }\n    }\n    \
             pub struct Graph;\n    pub use load::Closure;\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(!found.contains("dead-public graph::Closure"), "{found:?}");
}

#[test]
fn a_bare_name_in_tokens_does_not_credit_a_field_or_a_method() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let text = mid::label(); println!(\"{}\", text); }\n",
        ),
        (
            "mid/src/lib.rs",
            "/// ```\n/// let text = mid::label();\n/// ```\npub fn label() -> String { Link { text: String::new() }.text }\n\
             pub struct Link {\n    pub text: String,\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-public Link", "unnecessary-public Link::text"])
    );
}

#[test]
fn a_struct_literal_in_macro_tokens_credits_only_its_own_fields() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let all = vec![mid::Parser { text: None }]; mid::run(&all); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct Parser {\n    pub text: Option<String>,\n}\npub struct Link {\n    pub text: String,\n}\n\
             pub fn run(all: &[Parser]) -> usize { all.len() + make().text.len() }\n\
             fn make() -> Link { Link { text: String::new() } }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-public Link", "unnecessary-public Link::text"])
    );
}

#[test]
fn a_path_from_outside_the_workspace_credits_no_workspace_item() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let text = String::new(); mid::run(&text); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct Thing;\nimpl Thing {\n    pub fn new() -> Self { Thing }\n}\n\
             pub fn run(_: &str) { let _ = Thing::new(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-public Thing", "unnecessary-public Thing::new"])
    );
}

#[test]
fn a_struct_literal_of_an_outside_type_credits_no_workspace_field() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "use std::ops::Range;\nfn main() { let span = Range { start: 0, end: mid::frame().line }; drop(span); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct Frame {\n    pub line: u32,\n    pub start: u32,\n}\n\
             pub fn frame() -> Frame { let made = Frame { line: 1, start: 0 }; let _ = made.start; made }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        found.contains("unnecessary-public Frame::start"),
        "{found:?}"
    );
}

#[test]
fn a_local_variable_does_not_credit_a_field_with_its_name() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let column = 3; mid::show(column); }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct Frame {\n    pub column: u32,\n}\n\
             pub fn show(value: u32) -> u32 { Frame { column: value }.column }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        found.contains("unnecessary-public Frame::column"),
        "{found:?}"
    );
}

#[test]
fn unit_tests_of_a_library_can_use_its_dev_dependencies() {
    let dir = workspace(&[
        ("testing/src/lib.rs", "pub fn fixture() -> u8 { 1 }\n"),
        (
            "base/src/lib.rs",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn uses() { assert_eq!(testing::fixture(), 1); }\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(!found.contains("dead-public fixture"), "{found:?}");
}

/// Layers of glob re-exports form a graph with many paths to each module. A name
/// that no module defines must not walk each path, and a name at the end must
/// still resolve.
#[test]
fn a_layered_glob_chain_resolves_without_a_walk_of_each_path() {
    const LAYERS: usize = 14;
    const WIDTH: usize = 4;
    let mut lib = String::new();
    for layer in 0..LAYERS {
        for slot in 0..WIDTH {
            writeln!(lib, "pub mod l{layer}_{slot} {{").expect("write to a string");
            if layer + 1 < LAYERS {
                for next in 0..WIDTH {
                    writeln!(lib, "    pub use super::l{}_{next}::*;", layer + 1)
                        .expect("write to a string");
                }
            } else if slot == 0 {
                lib.push_str("    pub fn leaf() {}\n");
            }
            lib.push_str("}\n");
        }
    }
    lib.push_str("pub fn probe() {\n    l0_0::Nope::go();\n}\n");
    let dir = workspace(&[
        ("mid/src/lib.rs", lib.as_str()),
        (
            "app/src/main.rs",
            "fn main() {\n    mid::probe();\n    mid::l0_0::leaf();\n}\n",
        ),
    ]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .expect("run the binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "the run did not finish in time"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let text = vis_section(&report)["findings"].to_string();
    assert!(!text.contains("dead-public\",\"item\":\"mid::l"), "{text}");
    assert!(!text.contains("leaf"), "{text}");
}

/// Two modules that glob-import each other form a cycle. A lookup of a name that
/// neither defines must end, and a name in the cycle must resolve.
#[test]
fn a_glob_cycle_ends_and_resolves() {
    let lib = "pub mod a {\n    pub use super::b::*;\n    pub fn in_a() {}\n}\n\
               pub mod b {\n    pub use super::a::*;\n}\n\
               pub fn probe() {\n    b::Nope::go();\n    b::in_a();\n}\n";
    let dir = workspace(&[
        ("mid/src/lib.rs", lib),
        ("app/src/main.rs", "fn main() {\n    mid::probe();\n}\n"),
    ]);
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .timeout(std::time::Duration::from_secs(20))
        .output()
        .expect("run the binary");
    assert_eq!(
        output.status.code(),
        Some(0),
        "the run did not finish in time"
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let text = vis_section(&report)["findings"].to_string();
    assert!(
        !text.contains("dead-public\",\"item\":\"mid::a::in_a"),
        "{text}"
    );
}

/// An attribute macro such as `#[napi(object)]` reads the fields of its struct,
/// and it can refuse a field that is not `pub`. A derive of the standard
/// library has no helper attributes, so the attribute is not a derive helper.
#[test]
fn the_members_of_an_item_with_an_attribute_macro_get_credit() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "#[napi(object)]\n#[derive(Default, Clone)]\npub struct Options {\n    pub root: Option<String>,\n}\n\
         #[napi(object)]\n#[derive(serde::Deserialize)]\npub struct ParsedOptions {\n    pub path: String,\n}\n\
         #[bindgen]\nimpl Options {\n    pub fn method(&self) {}\n}\n\
         #[serde(rename_all = \"camelCase\")]\n#[derive(serde::Deserialize)]\npub struct Helped {\n    pub field: u8,\n}\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(!found.contains("dead-public Options::root"), "{found:?}");
    assert!(!found.contains("dead-public ParsedOptions"), "{found:?}");
    assert!(
        !found.contains("unnecessary-public ParsedOptions::path"),
        "{found:?}"
    );
    assert!(!found.contains("dead-public Options::method"), "{found:?}");
    assert!(
        found.contains("unnecessary-public Helped::field"),
        "{found:?}"
    );
}

/// `#![allow(dead_code)]` at the top of a module covers each item in it, the
/// same as the attribute on one item.
#[test]
fn an_inner_dead_code_allow_covers_the_items_of_its_module() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub mod util;\nmod inline {\n    #![allow(dead_code)]\n    pub fn kept() {}\n}\n\
             pub fn run() {}\n",
        ),
        (
            "mid/src/util.rs",
            "#![allow(dead_code)]\npub struct Position;\nimpl Position {\n    pub fn new() -> Self { Self }\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.iter().any(|row| row.starts_with("dead-public")),
        "{found:?}"
    );
}

/// The raw run: the exit code and the stdout.
fn run(dir: &TempDir, extra: &[&str]) -> (Option<i32>, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .args(extra)
        .output()
        .expect("run the binary");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn a_finding_fails_the_run_only_with_the_gate_flag() {
    let dir = workspace(&[("mid/src/lib.rs", "pub fn unused() {}\n")]);
    let (code, text) = run(&dir, &["--format", "json", "--report-only"]);
    assert_eq!(code, Some(0));
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(report["kind"], "dead-code");
    assert_eq!(report["total_issues"], 1);
    let gate = &report["gate_outcomes"]["visibility-findings"];
    assert_eq!(
        (gate["status"].as_str(), gate["enforced"].as_bool()),
        (Some("fail"), Some(false))
    );
    let (code, _) = run(&dir, &["--format", "json"]);
    assert_eq!(code, Some(1));
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "unnecessary-public",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn each_finding_has_the_keyword_change_as_its_action() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "pub fn unused() {}\nmod inner {\n    pub(crate) fn here() {}\n    fn call() { here(); }\n}\n",
    )]);
    let (_, text) = run(&dir, &["--format", "json", "--report-only"]);
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let vis = vis_section(&report);
    let actions: Vec<String> = vis["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|row| {
            let action = &row["actions"][0];
            format!(
                "{} {} [{}] -> [{}] at {}:{}-{}",
                action["type"].as_str().unwrap_or_default(),
                row["item"].as_str().unwrap_or_default(),
                action["from"].as_str().unwrap_or_default(),
                action["to"].as_str().unwrap_or_default(),
                action["range"]["line"],
                action["range"]["column"],
                action["range"]["end_column"],
            )
        })
        .collect();
    assert_eq!(
        actions,
        [
            "change-visibility unused [pub] -> [pub(crate)] at 1:1-4",
            "change-visibility inner::here [pub(crate)] -> [] at 3:5-15",
        ]
    );
    // A dead item gets the removal as its second step.
    assert_eq!(vis["findings"][0]["actions"][1]["type"], "remove-item");
    assert_eq!(
        vis["findings"][1]["actions"].as_array().map(Vec::len),
        Some(1)
    );
}

#[test]
fn a_warn_rule_gives_a_sarif_warning() {
    let mut manifest = MANIFESTS[0].1.to_owned();
    manifest.push_str("\n[workspace.metadata.fallow.rules]\ndead-public = \"warn\"\n");
    let dir = workspace(&[
        ("Cargo.toml", &manifest),
        ("mid/src/lib.rs", "pub fn unused() {}\n"),
    ]);
    let (_, text) = run(&dir, &["--format", "sarif"]);
    let log: Value = serde_json::from_str(&text).expect("the output is JSON");
    let results = log["runs"][0]["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "{log:#}");
    assert_eq!(results[0]["ruleId"], "dead-public");
    assert_eq!(results[0]["level"], "warning");
}

#[test]
fn sarif_output_has_one_result_for_each_finding() {
    let dir = workspace(&[("mid/src/lib.rs", "pub fn unused() {}\n")]);
    let (code, text) = run(&dir, &["--format", "sarif"]);
    assert_eq!(code, Some(1));
    let log: Value = serde_json::from_str(&text).expect("the output is JSON");
    let results = log["runs"][0]["results"].as_array().expect("results");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["ruleId"], "dead-public");
    assert_eq!(results[0]["level"], "error");
    assert_eq!(
        results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
        "mid/src/lib.rs"
    );
}

#[cfg(not(feature = "precise"))]
#[test]
fn precise_mode_without_the_feature_is_an_input_error() {
    let dir = workspace(&[("mid/src/lib.rs", "pub fn unused() {}\n")]);
    let (code, text) = run(&dir, &["--format", "json", "--precise"]);
    assert_eq!(code, Some(2));
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("--precise")),
        "{error}"
    );
}

/// A method call by name keeps each method with that name live in the fast
/// mode. `--precise` mode resolves the call to one type.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_resolves_a_method_call_to_its_type() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub struct A;\nimpl A {\n    pub fn helper(&self) {}\n}\npub struct B;\nimpl B {\n    \
             pub fn helper(&self) {}\n}\npub fn run() { B.helper(); }\n",
        ),
    ]);
    let (fast, undecided) = findings(&dir, &[]);
    assert!(fast.contains("unnecessary-public A::helper"), "{fast:?}");
    assert!(undecided.contains("dead-public A::helper"), "{undecided:?}");
    let (_, text) = run(&dir, &["--format", "json", "--precise", "--report-only"]);
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let (precise, left) = findings_from_report(&report);
    assert!(precise.contains("dead-public A::helper"), "{precise:?}");
    assert!(
        !precise.contains("unnecessary-public A::helper"),
        "{precise:?}"
    );
    assert!(
        precise.contains("unnecessary-public B::helper"),
        "{precise:?}"
    );
    assert!(left.is_empty(), "{left:?}");
    let vis = vis_section(&report);
    assert_eq!(vis["type_aware"]["enabled"], true, "{report:#}");
    assert!(vis["type_aware"]["version"].is_string(), "{report:#}");
}

/// Struct update syntax, `S { a: 1, ..Default::default() }`, needs each field
/// of `S` to be visible at the place of the expression.
#[test]
fn struct_update_syntax_keeps_each_field_visible() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = mid::Config { plugins: 1, ..Default::default() }; }\n",
        ),
        (
            "mid/src/lib.rs",
            "#[derive(Default)]\npub struct Config {\n    pub plugins: u8,\n    pub exclude: u8,\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-public Config::exclude"),
        "{found:?}"
    );
}

/// A path through a type alias, `Alias::new()`, names an associated item of the
/// aliased type.
#[test]
fn a_path_through_a_type_alias_credits_the_associated_item() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub struct Match;\nimpl Match {\n    pub fn zero() -> Self { Match }\n}\ntype Range = Match;\n\
             pub fn run() { let _ = Range::zero(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(!found.contains("dead-public Match::zero"), "{found:?}");
}

/// A `macro_rules!` body expands at each call site, so a path in the body is a
/// use from each module that calls the macro.
#[test]
fn a_restricted_item_that_a_macro_body_names_keeps_its_visibility() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "#[macro_use]\nmod messages {\n    pub(crate) fn errored() {}\n    \
         macro_rules! err { () => { $crate::messages::errored() }; }\n}\n\
         mod other {\n    pub(crate) fn call() { err!(); }\n}\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility messages::errored"),
        "{found:?}"
    );
}

/// A trait impl and an enum variant have no visibility keyword, but their
/// signatures have the visibility of the type and of the enum.
#[test]
fn a_restricted_type_in_a_trait_impl_or_a_variant_keeps_its_visibility() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "pub mod outer {\n    pub(crate) struct Item;\n    pub(crate) struct Parents;\n    \
         impl Iterator for Parents {\n        type Item = Item;\n        \
         fn next(&mut self) -> Option<Item> { None }\n    }\n    \
         pub(crate) struct Limited;\n    pub(crate) enum Mode {\n        Limited(Limited),\n    }\n}\n\
         pub fn run() { let _ = outer::Parents; let _ = outer::Mode::Limited(outer::Limited); }\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility outer::Item"),
        "{found:?}"
    );
    assert!(
        !found.contains("unnecessary-restricted-visibility outer::Limited"),
        "{found:?}"
    );
}

/// A call of a tuple struct, `Wrapper(value)`, needs each tuple field to be
/// visible at the call.
#[test]
fn a_tuple_struct_constructor_keeps_its_fields_visible() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "mod util {\n    pub(crate) struct Wrapper(pub(crate) u8);\n}\n\
         pub fn run() -> u8 { let _ = util::Wrapper(1); 0 }\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility util::Wrapper::0"),
        "{found:?}"
    );
}

/// A field of a variant of a `pub` enum is a public signature, also for a type
/// that only macro tokens name elsewhere.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_keeps_a_type_in_a_variant_of_a_public_enum() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { let _ = mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub struct QueryError;\npub enum Error {\n    Query(QueryError),\n}\n\
             macro_rules! make { () => { QueryError } }\n\
             pub fn run() -> Error { Error::Query(make!()) }\n",
        ),
    ]);
    let (fast, undecided) = findings(&dir, &[]);
    let (precise, _) = findings(&dir, &["--precise"]);
    assert!(
        !precise.contains("unnecessary-public QueryError"),
        "fast {fast:?} undecided {undecided:?} precise {precise:?}"
    );
}

/// A raw identifier, `r#gen`, names the same field as `gen`.
#[test]
fn a_raw_identifier_credits_its_item() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "mod map {\n    pub(crate) struct MapGen {\n        pub(crate) r#gen: u8,\n    }\n}\n\
         pub fn run() -> u8 { let value = map::MapGen { r#gen: 1 }; value.r#gen }\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.iter().any(|row| row.ends_with("MapGen::gen")),
        "{found:?}"
    );
}

/// Each bench target declares `mod data;`, so one file is in two crates. A
/// change must hold in each crate that holds the file.
#[test]
fn a_file_in_two_crates_gets_a_finding_only_when_both_crates_allow_it() {
    let dir = workspace(&[
        (
            "mid/Cargo.toml",
            "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [[bench]]\nname = \"one\"\nharness = false\n\n[[bench]]\nname = \"two\"\nharness = false\n",
        ),
        (
            "mid/benches/data.rs",
            "pub(crate) fn name() -> u8 { 1 }\npub(crate) fn local() -> u8 { 2 }\n\
             pub(crate) fn here() -> u8 { local() }\n",
        ),
        (
            "mid/benches/one.rs",
            "mod data;\nfn main() { let _ = data::here(); }\n",
        ),
        (
            "mid/benches/two.rs",
            "mod data;\nfn main() { let _ = data::name() + data::here(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility data::name"),
        "{found:?}"
    );
    assert!(
        found.contains("unnecessary-restricted-visibility data::local"),
        "{found:?}"
    );
}

/// The file has one keyword, so the report has one finding. A saved baseline can
/// have the id of only one of the targets, and it hides the finding
/// (fallow-rs/cargo-fallow#476).
#[test]
fn a_file_in_two_crates_gets_one_finding_that_each_saved_id_hides() {
    let test = "mod common;\n#[test]\nfn t() { common::outer(); }\n";
    let dir = workspace(&[
        ("app/tests/a.rs", test),
        ("app/tests/b.rs", test),
        (
            "app/tests/common/mod.rs",
            "pub(crate) fn inner() {}\npub(crate) fn outer() { inner() }\n",
        ),
    ]);
    let saved = dir.path().join("saved.json");
    let run = |args: &[&str]| -> Value {
        let output = Command::cargo_bin("cargo-fallow")
            .expect("find the binary")
            .args(["dead-code", "--only-rules", "visibility", "--report-only"])
            .args(["--format", "json", "--quiet"])
            .args(args)
            .arg(&saved)
            .current_dir(dir.path())
            .output()
            .expect("run the binary");
        serde_json::from_slice(&output.stdout).expect("the output is JSON")
    };
    let report = run(&["--save-baseline"]);
    assert_eq!(report["total_issues"], 1, "{report:#}");
    let text = fs::read_to_string(&saved).expect("read the baseline");
    let baseline: Value = serde_json::from_str(&text).expect("the baseline is JSON");
    let entries = baseline["findings"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{baseline:#}");
    for entry in entries {
        let mut one = baseline.clone();
        one["findings"] = Value::Array(vec![entry.clone()]);
        fs::write(&saved, one.to_string()).expect("write the baseline");
        let report = run(&["--baseline"]);
        assert_eq!(report["total_issues"], 0, "{entry}: {report:#}");
    }
}

/// Only tests of the library use `only`, but normal code of the example uses it. So
/// `#[cfg(test)]` is not a correct step for the item.
#[test]
fn a_shared_item_gets_the_step_that_is_correct_in_each_crate() {
    let dir = workspace(&[
        (
            "mid/src/lib.rs",
            "mod shared;\npub fn go() { shared::live() }\n\
             #[cfg(test)]\nmod t { #[test] fn u() { crate::shared::deep() } }\n",
        ),
        (
            "mid/src/shared.rs",
            "pub(crate) fn live() {}\npub(crate) fn deep() { only() }\npub(crate) fn only() {}\n",
        ),
        (
            "mid/examples/e.rs",
            "#[path = \"../src/shared.rs\"]\nmod shared;\n\
             fn main() { shared::live(); shared::deep() }\n",
        ),
    ]);
    let report = report(&dir, &[]);
    let rows: Vec<&Value> = vis_section(&report)["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter(|row| row["item"] == "shared::only")
        .collect();
    assert_eq!(rows.len(), 1, "{report:#}");
    assert_eq!(rows[0]["test_only"], false, "{report:#}");
    assert_eq!(rows[0]["actions"][0]["auto_fixable"], true, "{report:#}");
}

/// The same holds for a `#[macro_export]` macro, also in a binary.
#[test]
fn a_restricted_item_that_an_exported_macro_names_keeps_its_visibility() {
    let dir = workspace(&[(
        "app/src/main.rs",
        "#[macro_use]\nmod messages {\n    pub(crate) fn shown() -> bool { true }\n    \
         #[macro_export]\n    macro_rules! message { () => { if $crate::messages::shown() {} }; }\n}\n\
         fn main() { message!(); }\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility messages::shown"),
        "{found:?}"
    );
}

/// A `pub use` of an item needs the item to stay `pub`. When the re-export has
/// a finding, only the re-export is reported, so each change compiles alone.
#[test]
fn a_reexported_item_waits_for_its_reexport() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub mod css {\n    pub fn located() {}\n}\npub use css::located;\n\
             pub fn run() { located(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(found.contains("unnecessary-public located"), "{found:?}");
    assert!(
        !found.contains("unnecessary-public css::located"),
        "{found:?}"
    );
}

/// A derive outside the standard library, such as `Deserialize` or the
/// `#[from]` of an error derive, can construct each variant of its enum.
#[test]
fn the_variants_of_an_enum_with_a_helper_derive_get_credit() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = mid::Kind::Used; let _ = mid::Plain::Used; }\n",
        ),
        (
            "mid/src/lib.rs",
            "#[derive(Debug, serde::Deserialize)]\npub enum Kind {\n    Used,\n    Read,\n}\n\
             #[derive(Debug, Clone)]\npub enum Plain {\n    Used,\n    Unused,\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert!(!found.contains("dead-public Kind::Read"), "{found:?}");
    assert!(found.contains("dead-public Plain::Unused"), "{found:?}");
}

/// A method of a `pub` trait has no keyword, but its signature is as visible as
/// the trait.
#[test]
fn a_restricted_type_in_a_trait_method_keeps_its_visibility() {
    let dir = workspace(&[(
        "mid/src/lib.rs",
        "pub mod outer {\n    pub(crate) struct Input;\n    pub(crate) trait Source {\n        \
         fn read(&self) -> Input;\n    }\n}\npub fn run() {}\n",
    )]);
    let (found, _) = findings(&dir, &[]);
    assert!(
        !found.contains("unnecessary-restricted-visibility outer::Input"),
        "{found:?}"
    );
}

/// rust-analyzer does not see code that a `cfg` for another platform turns off,
/// so such a candidate stays undecided in `--precise` mode.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_leaves_a_candidate_with_a_use_under_cfg_undecided() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/Cargo.toml",
            "[package]\nname = \"mid\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [features]\nextra = []\n\n[dependencies]\nbase = { path = \"../base\" }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct A;\nimpl A {\n    pub fn helper(&self) {}\n}\n\
             pub fn run() {\n    #[cfg(target_os = \"none\")]\n    A.helper();\n    \
             #[cfg(feature = \"extra\")]\n    B.seen();\n}\n\
             pub struct B;\nimpl B {\n    pub fn seen(&self) {}\n}\n\
             #[cfg(feature = \"extra\")]\nmod extra;\n\
             pub struct C;\nimpl C {\n    pub fn used(&self) {}\n}\n",
        ),
        (
            "mid/src/extra.rs",
            "pub(crate) fn go() { crate::C.used(); }\n",
        ),
    ]);
    let (precise, left) = findings(&dir, &["--precise"]);
    assert!(!precise.contains("dead-public A::helper"), "{precise:?}");
    assert!(left.contains("dead-public A::helper"), "{left:?}");
    // A feature is on in precise mode, so the use under it is in its view.
    assert!(!left.contains("dead-public B::seen"), "{left:?}");
    assert!(!left.contains("dead-public C::used"), "{left:?}");
}

/// A precise finding goes through the same filters as a fast finding: the
/// target of a flagged re-export waits for the next run.
#[cfg(feature = "precise")]
#[test]
fn a_precise_finding_waits_for_its_reexport() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub mod a {\n    pub fn f() {}\n}\npub use a::f;\n\
             macro_rules! call { () => { f() } }\npub fn run() { call!(); }\n",
        ),
    ]);
    let (fast, undecided) = findings(&dir, &[]);
    let (precise, _) = findings(&dir, &["--precise"]);
    assert!(
        !precise.iter().any(|row| row.ends_with(" a::f")),
        "fast {fast:?} undecided {undecided:?} precise {precise:?}"
    );
}

/// The manifest of `app` with a dependency on `mid` and on `base`.
const APP_WITH_TWO_DEPENDENCIES: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\
     edition = \"2024\"\npublish = false\n\n[dependencies]\nmid = { path = \"../mid\" }\n\
     base = { path = \"../base\" }\n";

/// A build script that writes code into `OUT_DIR`. The code names `mid`.
const GENERATING_BUILD_SCRIPT: &str = "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
     std::fs::write(format!(\"{out}/g.rs\"), \"pub fn generated() { mid::from_generated(); }\")\n        \
     .unwrap();\n}\n";

/// The files of a workspace whose binary includes code from `OUT_DIR`.
fn generated_code_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("app/Cargo.toml", APP_WITH_TWO_DEPENDENCIES),
        ("app/build.rs", GENERATING_BUILD_SCRIPT),
        (
            "app/src/main.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/g.rs\"));\nfn main() { generated(); }\n\
             mod inner {\n    pub(super) fn helper() {}\n    pub(super) fn call() { helper(); }\n}\n",
        ),
        ("mid/src/lib.rs", "pub fn from_generated() {}\n"),
        ("base/src/lib.rs", "pub fn unrelated() {}\n"),
    ]
}

/// The graph cannot read code that a build script writes. An item that this
/// code can name is undecided, not a finding: a smaller visibility can break
/// the build. The build script names only `mid`, so `base` keeps its findings.
#[test]
fn an_item_that_generated_code_can_name_is_undecided() {
    let dir = workspace(&generated_code_files());
    let (found, undecided) = findings(&dir, &[]);
    assert!(found.contains("dead-public unrelated"), "{found:?}");
    assert!(
        !found
            .iter()
            .any(|row| row.ends_with("from_generated") || row.ends_with("inner::helper")),
        "{found:?}"
    );
    assert!(
        undecided.contains("dead-public from_generated"),
        "{undecided:?}"
    );
    assert!(
        undecided.contains("unnecessary-restricted-visibility inner::helper"),
        "{undecided:?}"
    );
}

/// Without a build script, an `include!` with a path that is not a literal can
/// read any file, so each dependency is open to it.
#[test]
fn an_include_without_a_literal_path_opens_each_dependency() {
    let dir = workspace(&[
        ("app/Cargo.toml", APP_WITH_TWO_DEPENDENCIES),
        (
            "app/src/main.rs",
            "include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/gen.rs\"));\nfn main() {}\n",
        ),
        ("app/gen.rs", "pub fn g() { mid::a(); base::b(); }\n"),
        ("mid/src/lib.rs", "pub fn a() {}\n"),
        ("base/src/lib.rs", "pub fn b() {}\n"),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert!(found.is_empty(), "{found:?}");
    assert_eq!(undecided, set(&["dead-public a", "dead-public b"]));
}

/// The graph does not have the uses of a file that does not parse. Such a file
/// can name each item of its crate and each `pub` item of a dependency. It can
/// also call a method of an indirect dependency. It cannot name a function of
/// an indirect dependency.
#[test]
fn a_file_that_does_not_parse_holds_what_it_can_name() {
    let deep = format!(
        "fn user() {{\n    crate::api::helper();\n    mid::make().only_here();\n    {}\n}}\n",
        "(".repeat(20_000)
    );
    let dir = workspace(&[
        ("app/src/main.rs", "mod api;\nmod deep;\nfn main() {}\n"),
        ("app/src/api.rs", "pub(crate) fn helper() {}\n"),
        ("app/src/deep.rs", &deep),
        (
            "mid/src/lib.rs",
            "pub fn make() -> base::Thing { base::Thing }\n",
        ),
        (
            "base/src/lib.rs",
            "pub struct Thing;\nimpl Thing {\n    pub fn only_here(&self) {}\n}\npub fn unrelated() {}\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public unrelated"]));
    assert_eq!(
        undecided,
        set(&[
            "dead-public Thing::only_here",
            "dead-public make",
            "unnecessary-restricted-visibility api::helper",
        ])
    );
    let (_, json) = run(&dir, &["--format", "json", "--report-only"]);
    let report: Value = serde_json::from_str(&json).expect("the output is JSON");
    let vis = vis_section(&report);
    assert_eq!(vis["summary"]["held"], 3, "{report}");
    assert_eq!(
        vis["graph"]["gaps"],
        serde_json::json!([{
            "kind": "unread-file",
            "package": "app",
            "crate": "app",
            "path": "app/src/deep.rs",
            "line": null,
            "reason": "the parse failed: TooDeep",
        }])
    );
    let (_, text) = run(&dir, &["--format", "human", "--report-only"]);
    assert!(
        text.contains("3 candidates stay undecided, because"),
        "{text}"
    );
    assert!(!text.contains("--precise"), "{text}");
}

/// The code behind a macro is alone in its module. It can name an item of its own
/// crate only through a path that the build script writes. The code of `part` can
/// also name the module of the other call.
#[test]
fn a_macro_that_includes_generated_code_holds_what_the_code_names() {
    let own = GENERATING_BUILD_SCRIPT.replace("mid::from_generated", "crate::inner::helper");
    let (public, restricted, module) = (
        "dead-public from_generated",
        "unnecessary-restricted-visibility inner::helper",
        "unnecessary-restricted-visibility google::rpc",
    );
    for (script, free, held) in [
        (GENERATING_BUILD_SCRIPT, restricted, public),
        (own.as_str(), public, restricted),
    ] {
        let mut files = generated_code_files();
        files.push(("app/build.rs", script));
        files.push((
            "app/src/main.rs",
            "mod part {\n    tonic::include_proto!(\"g\");\n}\nmod google {\n    \
             tonic::include_proto!(\"google\");\n    \
             pub(crate) mod rpc {\n        tonic::include_proto!(\"google.rpc\");\n    }\n}\n\
             mod inner {\n    pub(super) fn helper() {}\n    \
             pub(super) fn call() { helper(); }\n}\n\
             fn main() { part::generated(); inner::call(); }\n",
        ));
        let (found, undecided) = findings(&workspace(&files), &[]);
        assert_eq!(found, set(&["dead-public unrelated", free]), "{script}");
        assert_eq!(undecided, set(&[held, module]), "{script}");
    }
}

/// When one target of a shared file has a gap, no target reports a finding on
/// that file.
#[test]
fn a_shared_file_stays_undecided_when_one_target_has_a_gap() {
    let deep = "(".repeat(20_000);
    let dir = workspace(&[
        ("app/src/lib.rs", "mod api;\n"),
        ("app/src/main.rs", "mod api;\nmod deep;\nfn main() {}\n"),
        ("app/src/api.rs", "pub(crate) fn helper() {}\n"),
        ("app/src/deep.rs", &deep),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
    assert_eq!(
        undecided,
        set(&["unnecessary-restricted-visibility api::helper"])
    );
}

/// A gap holds the signature types of a held member, and does not open a
/// dev-dependency of a dependency.
#[test]
fn a_gap_holds_signature_types_and_skips_transitive_dev_dependencies() {
    let deep = "(".repeat(20_000);
    let dir = workspace(&[
        ("app/src/main.rs", "mod deep;\nfn main() {}\n"),
        ("app/src/deep.rs", &deep),
        (
            "mid/src/lib.rs",
            "pub fn make() -> base::Thing { base::Thing }\n",
        ),
        (
            "base/src/lib.rs",
            "pub struct Extra;\npub struct Thing;\nimpl Thing {\n    \
             pub fn only_here(&self) -> Extra { Extra }\n}\n",
        ),
        (
            "testing/src/lib.rs",
            "pub struct Mock;\nimpl Mock {\n    pub fn unused_method(&self) {}\n}\n",
        ),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["dead-public Mock", "dead-public Mock::unused_method"])
    );
    assert_eq!(
        undecided,
        set(&[
            "dead-public Extra",
            "dead-public Thing::only_here",
            "dead-public make",
        ])
    );
}

/// When a build script has an unread file, generated code can name any
/// dependency of the package.
#[test]
fn an_unread_build_script_file_opens_each_dependency() {
    let deep = "(".repeat(20_000);
    let dir = workspace(&[
        ("app/build.rs", "mod gen_code;\nfn main() {}\n"),
        ("app/gen_code.rs", &deep),
        (
            "app/src/main.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/g.rs\"));\nfn main() {}\n",
        ),
        ("mid/src/lib.rs", "pub fn from_generated() {}\n"),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
    assert_eq!(undecided, set(&["dead-public from_generated"]));
}

/// rust-analyzer does not search the files in the target folder, so `--precise`
/// mode must not decide an item that generated code can name.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_leaves_an_item_that_generated_code_can_name_undecided() {
    let mut files = generated_code_files();
    // A method call in `base` gives the worker one candidate to decide.
    files.push((
        "base/src/lib.rs",
        "pub struct A;\nimpl A {\n    pub fn helper(&self) {}\n}\npub struct B;\nimpl B {\n    \
         pub fn helper(&self) {}\n}\npub fn run() { B.helper(); }\n",
    ));
    files.push((
        "app/src/main.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/g.rs\"));\nfn main() { generated(); base::run(); }\n",
    ));
    let dir = workspace(&files);
    let (code, text) = run(&dir, &["--format", "json", "--precise", "--report-only"]);
    assert_eq!(code, Some(0), "{text}");
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(
        vis_section(&report)["precise"]["status"],
        "complete",
        "{report}"
    );
    let (found, undecided) = findings_from_report(&report);
    assert!(
        !found
            .iter()
            .any(|row| row.ends_with("from_generated") || row.ends_with("inner::helper")),
        "{found:?}"
    );
    assert!(
        undecided.contains("dead-public from_generated"),
        "{undecided:?}"
    );
}

#[cfg(feature = "precise")]
#[path = "visibility/precise.rs"]
mod precise;
#[cfg(feature = "precise")]
use precise::{FAULT, method_call_files, precise_run};

/// Without the source of the standard library, rust-analyzer does not know
/// the standard types, and it misses uses. The run stops with exit code 2.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_without_the_standard_library_source_is_an_error() {
    let dir = workspace(&method_call_files());
    let (code, text) = precise_run(&dir, &["--format", "json"], &[(FAULT, "no-std-source")]);
    assert_eq!(code, Some(2), "{text}");
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(error["code"], "CARGO_FALLOW_PRECISE_FAILED", "{error}");
    assert!(
        error["help"]
            .as_str()
            .is_some_and(|help| help.contains("rustup component add rust-src")),
        "{error}"
    );
}

/// Without a proc-macro server, rust-analyzer does not see the output of a
/// proc-macro, and it misses uses. The run stops with exit code 2.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_without_a_proc_macro_server_is_an_error() {
    let mut files = method_call_files();
    files.extend([
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [dependencies]\nmid = { path = \"../mid\" }\npm = { path = \"../pm\" }\n",
        ),
        ("app/src/main.rs", "pm::make!();\nfn main() { mid::run(); }\n"),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\", \"pm\"]\n\
             resolver = \"3\"\n",
        ),
        (
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [lib]\nproc-macro = true\n",
        ),
        (
            "pm/src/lib.rs",
            "use proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn make(_input: TokenStream) -> TokenStream { TokenStream::new() }\n",
        ),
    ]);
    let dir = workspace(&files);
    let (code, text) = precise_run(
        &dir,
        &["--format", "json"],
        &[(FAULT, "no-proc-macro-server")],
    );
    assert_eq!(code, Some(2), "{text}");
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(error["code"], "CARGO_FALLOW_PRECISE_FAILED", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("proc-macro")),
        "{error}"
    );
}

/// The worker runs `cargo check` in its own target folder, so it does not wait
/// for the build lock of the user's target folder.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_builds_in_its_own_target_folder() {
    let dir = workspace(&method_call_files());
    let (code, text) = precise_run(&dir, &["--format", "json", "--report-only"], &[]);
    assert_eq!(code, Some(0), "{text}");
    let target = dir.path().join("target");
    assert!(target.join("rust-analyzer").is_dir(), "{target:?}");
    assert!(!target.join("debug").exists(), "{target:?}");
}

/// A worker that fails makes the run fail by default, and SARIF
/// marks the run as not successful.
#[cfg(feature = "precise")]
#[test]
fn a_failed_worker_is_visible_in_the_exit_code_and_in_sarif() {
    let dir = workspace(&method_call_files());
    let (code, text) = precise_run(&dir, &["--format", "json"], &[(FAULT, "abort")]);
    assert_eq!(code, Some(2), "{text}");
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(error["code"], "CARGO_FALLOW_PRECISE_FAILED", "{error}");
    let (code, text) = precise_run(
        &dir,
        &["--format", "json", "--report-only"],
        &[(FAULT, "abort")],
    );
    assert_eq!(code, Some(0), "{text}");
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(
        vis_section(&report)["precise"]["status"],
        "failed",
        "{report}"
    );
    let (_, text) = precise_run(
        &dir,
        &["--format", "sarif", "--report-only"],
        &[(FAULT, "abort")],
    );
    let log: Value = serde_json::from_str(&text).expect("the output is JSON");
    let invocation = &log["runs"][0]["invocations"][0];
    assert_eq!(invocation["executionSuccessful"], false, "{invocation}");
    assert!(
        invocation["toolExecutionNotifications"]
            .as_array()
            .is_some_and(|list| list
                .iter()
                .any(|note| note["descriptor"]["id"] == "visibility-precise")),
        "{invocation}"
    );
}

/// Unix only: the memory guard has no probe on Windows.
#[cfg(all(feature = "precise", unix))]
#[test]
fn a_hung_worker_stops_at_the_time_limit_and_leaves_no_process() {
    let (code, report) = precise::stopped_worker(
        "hang",
        &[
            "--format",
            "json",
            "--report-only",
            "--precise-timeout",
            "1",
        ],
        15,
    );
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(
        vis_section(&report)["precise"]["status"],
        "time_limit",
        "{report}"
    );
}

/// Unix only: the memory guard has no probe on Windows.
#[cfg(all(feature = "precise", unix))]
#[test]
fn a_worker_over_the_memory_limit_is_stopped_and_leaves_no_process() {
    let report_args = vec![
        "--format",
        "json",
        "--report-only",
        "--precise-memory-limit",
        "64",
        "--precise-timeout",
        "60",
    ];
    let (code, report) = precise::stopped_worker("grow", &report_args, 30);
    assert_eq!(code, Some(0), "{report}");
    let summary = &vis_section(&report)["precise"];
    assert_eq!(summary["status"], "memory_limit", "{summary}");
    assert!(
        summary["candidates"].as_u64().is_some_and(|n| n > 0),
        "{summary}"
    );
    assert_eq!(summary["left"], summary["candidates"], "{summary}");
    assert_eq!(summary["reported"], 0, "{summary}");
    assert!(
        summary["message"]
            .as_str()
            .is_some_and(|s| s.contains("MemoryLimit")),
        "{summary}"
    );

    let enforced_args = vec![
        "--format",
        "json",
        "--precise-memory-limit",
        "64",
        "--precise-timeout",
        "60",
    ];
    let (code, error) = precise::stopped_worker("grow", &enforced_args, 30);
    assert_eq!(code, Some(2), "{error}");
    assert_eq!(error["code"], "CARGO_FALLOW_PRECISE_FAILED", "{error}");
}

/// The JSON report is the same in each run, except the run times.
#[cfg(feature = "precise")]
#[test]
fn the_precise_report_is_the_same_in_each_run() {
    let dir = workspace(&method_call_files());
    let report = || -> Value {
        let (code, text) = precise_run(&dir, &["--format", "json", "--report-only"], &[]);
        assert_eq!(code, Some(0), "{text}");
        let mut report: Value = serde_json::from_str(&text).expect("the output is JSON");
        for key in ["elapsed_ms", "load_ms", "search_ms"] {
            report["sections"]["visibility"]["precise"][key] = Value::Null;
        }
        report
    };
    let first = report();
    assert_eq!(
        vis_section(&first)["precise"]["status"],
        "complete",
        "{first}"
    );
    assert_eq!(first, report());
}

/// An enum variant has no keyword. The text of a variant finding tells the
/// user to remove the variant, as the action does.
#[test]
fn the_text_of_a_variant_finding_matches_its_action() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = mid::Kind::Used; }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub enum Kind {\n    Used,\n    Unused,\n}\n",
        ),
    ]);
    let (_, text) = run(&dir, &["--format", "json", "--report-only"]);
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let rows = vis_section(&report)["findings"]
        .as_array()
        .expect("findings");
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["actions"][0]["type"], "remove-item");
    let (_, human) = run(&dir, &["--report-only"]);
    let line = human
        .lines()
        .find(|line| line.contains("Kind::Unused"))
        .expect("a line for the variant");
    assert!(!line.contains("private"), "{line}");
    assert!(line.contains("remove"), "{line}");
    let (_, text) = run(&dir, &["--format", "sarif", "--report-only"]);
    let log: Value = serde_json::from_str(&text).expect("the output is JSON");
    let message = log["runs"][0]["results"][0]["message"]["text"]
        .as_str()
        .expect("a message");
    assert!(!message.contains("private"), "{message}");
    assert!(message.contains("Remove"), "{message}");
}

/// The root manifest of the shared workspace with a visibility table.
fn manifest_with_table(table: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\"]\nresolver = \"3\"\n\n\
         [workspace.metadata.fallow.visibility]\n{table}"
    )
}

/// `[workspace.metadata.fallow.visibility]` sets the options, and a flag on
/// the command line wins over the table.
#[test]
fn the_visibility_table_sets_the_options() {
    let manifest = manifest_with_table(
        "exclude-crates = [\"mid\"]\nkinds = [\"dead-public\"]\nuniform-fields = true\n\
         production = [\"app:app\"]\n",
    );
    let dir = workspace(&[
        ("Cargo.toml", manifest.as_str()),
        ("mid/src/lib.rs", "pub fn in_mid() {}\n"),
        (
            "base/src/lib.rs",
            "pub fn in_base() {}\nmod m {\n    pub(crate) fn here() {}\n    \
             fn call() { here(); }\n}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public in_base"]));
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args([
            "dead-code",
            "--only-rules",
            "unnecessary-restricted-visibility",
            "--exclude-crate",
            "base",
            "--report-only",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
        ])
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .expect("run the binary");
    assert_eq!(output.status.code(), Some(0));
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let (found, _) = findings_from_report(&report);
    assert_eq!(found, set(&[]));
    let (found, _) = findings(&dir, &["--exclude-crate", "testing"]);
    assert!(found.contains("dead-public in_mid"), "{found:?}");
}

/// An unknown key in the table is a configuration error.
#[test]
fn an_unknown_key_in_the_visibility_table_is_an_error() {
    let manifest = manifest_with_table("exclude = [\"mid\"]\n");
    let dir = workspace(&[("Cargo.toml", manifest.as_str())]);
    let (code, text) = run(&dir, &["--format", "json"]);
    assert_eq!(code, Some(2), "{text}");
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(error["code"], "CARGO_FALLOW_INVALID_CONFIG", "{error}");
}

/// `cargo check` builds the library of a proc-macro crate only when a crate
/// that it checks needs it. rust-analyzer lists a crate without dependents as
/// not built. It expands no code, so the run goes on.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_accepts_a_proc_macro_crate_that_the_build_does_not_need() {
    let mut files = method_call_files();
    files.extend([
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\", \"pm\"]\n\
             resolver = \"3\"\n",
        ),
        (
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [lib]\nproc-macro = true\n",
        ),
        (
            "pm/src/lib.rs",
            "use proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn make(_input: TokenStream) -> TokenStream { TokenStream::new() }\n",
        ),
    ]);
    let dir = workspace(&files);
    let (code, text) = precise_run(&dir, &["--format", "json", "--report-only"], &[]);
    assert_eq!(code, Some(0), "{text}");
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(
        vis_section(&report)["precise"]["status"],
        "complete",
        "{report}"
    );
}

/// After a failed `cargo check`, a proc-macro crate that the build needs can
/// be missing, and its output stays hidden. The run stops with exit code 2.
#[cfg(feature = "precise")]
#[test]
fn precise_mode_with_a_proc_macro_crate_that_does_not_build_is_an_error() {
    let mut files = method_call_files();
    files.extend([
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"mid\", \"base\", \"testing\", \"pm\"]\n\
             resolver = \"3\"\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [dependencies]\nmid = { path = \"../mid\" }\npm = { path = \"../pm\" }\n",
        ),
        ("app/src/main.rs", "pm::make!();\nfn main() { mid::run(); }\n"),
        (
            "pm/Cargo.toml",
            "[package]\nname = \"pm\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
             [lib]\nproc-macro = true\n",
        ),
        (
            "pm/src/lib.rs",
            "use proc_macro::TokenStream;\n#[proc_macro]\n\
             pub fn make(_input: TokenStream) -> TokenStream { let _n: u8 = \"text\"; \
             TokenStream::new() }\n",
        ),
    ]);
    let dir = workspace(&files);
    let (code, text) = precise_run(&dir, &["--format", "json"], &[]);
    assert_eq!(code, Some(2), "{text}");
    let error: Value = serde_json::from_str(&text).expect("the output is JSON");
    assert_eq!(error["code"], "CARGO_FALLOW_PRECISE_FAILED", "{error}");
}

/// rustc warns with `private_interfaces` when an item that stays `pub` names a
/// type that is less visible. An attribute macro keeps `start` public, so each
/// type that its signature reaches keeps `pub` too.
#[test]
fn a_type_in_the_signature_of_an_item_that_stays_public_gets_no_finding() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            "pub fn shared() {}\n\
             pub struct Task;\npub struct Output;\npub struct Extra;\npub struct Lonely;\n\
             pub trait Runner { type Out; }\nimpl Runner for Task { type Out = Output; }\n\
             mod inner {\n    pub struct Hidden;\n    impl Hidden { pub fn extra(&self) -> crate::Extra { crate::Extra } }\n}\n\
             #[bridge(js_name = \"start\")]\n\
             pub fn start(task: Task) -> (inner::Hidden, Wrapper<Task>) { todo!() }\n\
             pub struct Wrapper<T>(T);\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public Lonely"]));
}

/// A `pub` item that gets its own finding does not hold the types of its
/// signature: both change in the same run.
#[test]
fn a_type_in_the_signature_of_a_reported_item_keeps_its_finding() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            "pub fn shared() { let _ = local(); }\npub struct Data;\npub fn local() -> Data { Data }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["unnecessary-public Data", "unnecessary-public local"])
    );
}

/// rustdoc resolves an intra-doc link from the module of the doc comment. The
/// link is a use, so the target keeps the visibility that the link needs.
#[test]
fn an_intra_doc_link_is_a_use_from_the_module_of_the_doc_comment() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod tools;\npub fn run() { tools::audit::run_audit(); }\n",
        ),
        (
            "mid/src/tools.rs",
            "pub(crate) mod api;\npub(crate) mod audit;\n",
        ),
        (
            "mid/src/tools/api.rs",
            "pub(super) fn plain() {}\npub(super) fn inline() {}\npub(super) fn labeled() {}\n\
             pub(super) fn tagged() {}\npub(super) fn called() {}\npub(super) fn defined() {}\n\
             pub(super) fn only_here() {}\nfn use_it() { only_here(); plain(); inline(); labeled(); \
             tagged(); called(); defined(); }\n",
        ),
        (
            "mid/src/tools/audit.rs",
            "/// See [`super::api::plain`], [the call](super::api::inline) and\n\
             /// [text][`super::api::labeled`], [fn@super::api::tagged],\n\
             /// [`super::api::called()`] and [the label].\n\
             ///\n\
             /// [the label]: super::api::defined\n\
             pub(crate) fn run_audit() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "unnecessary-restricted-visibility tools::api",
            "unnecessary-restricted-visibility tools::api::only_here",
        ])
    );
}

/// rustdoc warns with `private_intra_doc_links` when the documentation of an
/// item that stays `pub` links to an item that is less visible.
#[test]
fn an_intra_doc_link_from_an_item_that_stays_public_keeps_the_target_public() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "//! The crate. See [`crate::inner::Guide`].\n\
             /// Calls [`helper`] and [`Config`] in [`inner`].\n\
             pub fn run() {}\npub fn helper() {}\npub struct Config;\npub fn unlinked() {}\n\
             pub mod inner { pub struct Guide; }\n\
             /// A code block is no link: `[not_linked]`.\n\
             ///\n\
             /// ```\n/// let value = [linked_in_code];\n/// ```\n\
             pub fn shown() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public shown", "dead-public unlinked"]));
}

/// Each documentation form that rustdoc renders holds its link targets: a
/// `//!` comment of a module file and of the crate root, an inline module
/// comment, a `#[doc]` string, a trait method comment, a link over two lines,
/// a link with a title, a link after an open bracket and a line that only
/// looks like a reference definition.
#[test]
fn each_documentation_form_of_a_public_item_holds_its_link_targets() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "use mid::Shape as _;\nfn main() { mid::run(); mid::attr(); let _ = (mid::net::N, mid::inline::I); }\n",
        ),
        (
            "mid/src/lib.rs",
            "//! The crate root links [`codec::Root`].\n\
             pub mod net;\npub mod codec;\n\
             pub mod inline { //! Links [`crate::codec::Inline`].\n pub struct I; }\n\
             #[doc = \"Links [`codec::Attr`].\"]\npub fn attr() {}\n\
             pub trait Shape {\n    /// Links [`crate::codec::Method`].\n    fn area(&self);\n}\n\
             /// Wraps the text [over\n/// two lines](codec::Wrapped) here.\n\
             /// A [titled](codec::Titled \"the title\") link and [angled](<codec::Angled>).\n\
             /// Index [i and [`codec::Opened`] next.\n\
             /// [`codec::Defined`]: the item, see [`codec::After`]: it is here.\n\
             pub fn run() { codec::use_all(); }\n",
        ),
        (
            "mid/src/net.rs",
            "//! Links [`crate::codec::File`].\npub struct N;\n",
        ),
        (
            "mid/src/codec.rs",
            "pub struct Root;\npub struct Inline;\npub struct Attr;\npub struct Method;\n\
             pub struct Wrapped;\npub struct Titled;\npub struct Angled;\npub struct Opened;\n\
             pub struct Defined;\npub struct After;\npub struct File;\npub struct Unlinked;\n\
             pub fn use_all() { let _ = (Root, Inline, Attr, Method, Wrapped, Titled, Angled, \
             Opened, Defined, After, File, Unlinked); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    let codec: BTreeSet<String> = found
        .into_iter()
        .filter(|row| row.contains("codec::"))
        .collect();
    assert_eq!(
        codec,
        set(&[
            "unnecessary-public codec::Unlinked",
            "unnecessary-public codec::use_all",
        ])
    );
}

/// A `#[doc = include_str!(..)]` file is documentation of the item that
/// holds the attribute.
#[test]
fn an_included_documentation_file_holds_its_link_targets() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub mod codec;\n#[doc = include_str!(\"../GUIDE.md\")]\npub fn run() { codec::use_all(); }\n",
        ),
        ("mid/GUIDE.md", "Run it. See [`crate::codec::Guide`].\n"),
        (
            "mid/src/codec.rs",
            "pub struct Guide;\npub fn use_all() { let _ = Guide; }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-public codec::use_all"]));
}

/// With uniform field groups, a field that has a finding can stay `pub`
/// because a field of its group must stay. Its type then stays `pub` too.
#[test]
fn a_type_of_a_field_that_a_filter_keeps_public_gets_no_finding() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let s = mid::Shape::new(); let _ = s.wide; }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct Data;\npub struct Shape { pub wide: u8, pub narrow: Data }\n\
             impl Shape { pub fn new() -> Self { Self { wide: 0, narrow: Data } } }\n\
             fn local(shape: &Shape) -> &Data { &shape.narrow }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &["--uniform-fields"]);
    assert_eq!(found, set(&[]));
}

/// A doc link from an item that gets its own finding holds nothing: both
/// items change in the same run.
#[test]
fn an_intra_doc_link_from_a_reported_item_holds_nothing() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub fn run() { let _ = Target; }\n/// Links [`Target`].\npub fn dead_doc() {}\n\
             pub struct Target;\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&["dead-public dead_doc", "unnecessary-public Target"])
    );
}

/// In a private module, `pub` already gives crate visibility, and
/// `clippy::redundant_pub_crate` rejects `pub(crate)` there. A test helper
/// in such a module gets no `pub(crate)` change. When only its own module
/// uses it, it can be private.
#[test]
fn a_test_helper_in_a_private_module_gets_no_pub_crate_change() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod protocol;\npub mod open;\npub fn run() { protocol::send(); }\n\
             #[cfg(test)]\nmod tests { #[test] fn t() { crate::protocol::shared(); crate::open::exposed(); } }\n",
        ),
        (
            "mid/src/protocol.rs",
            "pub fn send() {}\n#[cfg(test)]\npub fn shared() {}\n#[cfg(test)]\npub fn local() {}\n\
             #[cfg(test)]\nmod tests { #[test] fn t() { super::local(); } }\n",
        ),
        ("mid/src/open.rs", "#[cfg(test)]\npub fn exposed() {}\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "unnecessary-public open",
            "unnecessary-public open::exposed",
            "unnecessary-restricted-visibility protocol::local",
        ])
    );
}

/// An item that exists only in test builds already has `#[cfg(test)]`, so its
/// step is the keyword change, and `fix` can apply it.
#[test]
fn a_test_helper_gets_the_keyword_change_as_its_step() {
    let dir = workspace(&[
        (
            "mid/src/lib.rs",
            "mod protocol;\npub fn run() { protocol::send(); }\n",
        ),
        (
            "mid/src/protocol.rs",
            "pub fn send() {}\n#[cfg(test)]\npub fn local() {}\n\
             #[cfg(test)]\nmod tests { #[test] fn t() { super::local(); } }\n",
        ),
    ]);
    let (_, text) = run(&dir, &["--format", "json", "--report-only"]);
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let row = vis_section(&report)["findings"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["item"] == "protocol::local"))
        .unwrap_or_else(|| panic!("a finding on protocol::local: {report:#}"));
    assert_eq!(
        row["kind"], "unnecessary-restricted-visibility",
        "{report:#}"
    );
    assert_eq!(row["test_only"], false, "{report:#}");
    let action = &row["actions"][0];
    assert_eq!(action["type"], "change-visibility", "{report:#}");
    assert_eq!(action["to"], "", "{report:#}");
    assert_eq!(action["auto_fixable"], true, "{report:#}");
    let step = action["description"].as_str().unwrap_or_default();
    assert!(!step.contains("cfg(test)"), "{step}");
}

/// `pub(crate)` on an item that a `#[cfg(all(test, ..))]` module uses can add a
/// dead code warning in a build without that `cfg`, so the step stays for a
/// person.
#[test]
fn a_public_test_helper_keeps_the_test_only_step() {
    let dir = workspace(&[
        (
            "mid/src/lib.rs",
            "pub mod util;\n#[cfg(all(test, debug_assertions))]\n\
             mod t { #[test] fn t() { crate::util::helper(); } }\n",
        ),
        ("mid/src/util.rs", "#[cfg(test)]\npub fn helper() {}\n"),
    ]);
    let (_, text) = run(&dir, &["--format", "json", "--report-only"]);
    let report: Value = serde_json::from_str(&text).expect("the output is JSON");
    let row = vis_section(&report)["findings"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["item"] == "util::helper"))
        .unwrap_or_else(|| panic!("a finding on util::helper: {report:#}"));
    assert_eq!(row["kind"], "unnecessary-public", "{report:#}");
    assert_eq!(row["test_only"], true, "{report:#}");
    assert_eq!(row["actions"][0]["auto_fixable"], false, "{report:#}");
}

/// rustc rejects a `use` that re-exports an item with more visibility than
/// the item has, so a re-exported item keeps its visibility.
#[test]
fn an_item_that_a_visible_use_re_exports_keeps_its_visibility() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        ("mid/src/lib.rs", "mod a;\npub fn run() { a::x(); }\n"),
        (
            "mid/src/a.rs",
            "pub fn x() { y(); }\n#[cfg(test)]\npub fn helper() {}\n#[cfg(test)]\npub use self::helper as alias;\n\
             pub(crate) fn inner() {}\npub(crate) use self::inner as y;\n\
             #[cfg(test)]\nmod t { #[test] fn t() { super::alias(); } }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// A method call from another module is a use from that module, also when
/// only the name of the method is known.
#[test]
fn a_test_helper_method_that_another_module_calls_keeps_pub() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "mod a;\npub fn run() { let _ = a::Foo; }\n\
             #[cfg(test)]\nmod tests { #[test] fn t() { crate::a::Foo.helper(); } }\n",
        ),
        (
            "mid/src/a.rs",
            "pub struct Foo;\n#[cfg(test)]\nimpl Foo { pub fn helper(&self) {} }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// Each `cfg_attr` path of a module is a file of the crate, so a use in a
/// file of another platform counts.
#[test]
fn a_use_in_a_cfg_attr_path_file_counts() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::shared(); }\n"),
        (
            "mid/src/lib.rs",
            "#[cfg_attr(windows, path = \"imp_w.rs\")]\npub mod imp;\n\
             pub fn shared() { imp::run(); }\npub fn helper() {}\n",
        ),
        ("mid/src/imp.rs", "pub fn run() {}\n"),
        (
            "mid/src/imp_w.rs",
            "pub fn run() { crate::helper(); }\npub fn w_unused() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(
        found,
        set(&[
            "dead-public imp::w_unused",
            "unnecessary-public helper",
            "unnecessary-public imp",
            "unnecessary-public imp::run",
        ])
    );
}
