//! Black-box tests of a `dupes` baseline after an edit inside a saved clone.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

const BASELINE: &str = "base.json";

/// A function body that is long enough to be a clone. `extra` goes into the
/// middle of the body.
fn body(name: &str, extra: &str) -> String {
    format!(
        "pub fn {name}(items: &[u32]) -> u32 {{\n    let mut total = 0;\n    for item in items {{\n        if *item > 10 {{\n            total += item * 2;\n        }} else {{\n            total += item + 1;\n        }}\n    }}\n{extra}    let extra = items.iter().filter(|x| **x % 3 == 0).count() as u32;\n    total + extra * 7\n}}\n"
    )
}

/// Another body that is long enough to be a clone, with no shared tokens of
/// `body`.
fn other_body(name: &str) -> String {
    format!(
        "pub fn {name}(text: &str) -> Vec<String> {{\n    let words: Vec<&str> = text.split_whitespace().collect();\n    let mut out = Vec::new();\n    for word in words {{\n        match word.len() {{\n            0 => continue,\n            1 | 2 => out.push(word.to_uppercase()),\n            _ => out.push(word.chars().rev().collect()),\n        }}\n    }}\n    out.sort();\n    out.dedup();\n    out\n}}\n"
    )
}

/// A crate with the same function in `src/a.rs` and `src/b.rs`, and a saved
/// baseline.
fn workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"copies\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[workspace.metadata.fallow.duplication]\nmin-tokens = 30\nmin-lines = 3\n",
    );
    write(
        root,
        "src/lib.rs",
        "pub mod a;\npub mod b;\npub mod c;\npub mod d;\npub mod e;\n",
    );
    write(root, "src/a.rs", &format!("// a\n\n{}", body("first", "")));
    write(root, "src/b.rs", &format!("{}\n", body("second", "")));
    write(root, "src/c.rs", "");
    write(root, "src/d.rs", "");
    write(root, "src/e.rs", "");
    let (code, report) = dupes(&dir, &["--save-baseline", BASELINE]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["findings"].as_array().map_or(0, Vec::len),
        1,
        "the setup has one clone group"
    );
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn dupes(dir: &TempDir, args: &[&str]) -> (i32, Value) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args(["fallow", "duplication", "--format", "json", "--quiet"])
        .args(args)
        .output()
        .expect("run the binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("stdout is JSON ({err}): {stdout}"));
    (output.status.code().unwrap_or(-1), report)
}

fn groups(dir: &TempDir, args: &[&str]) -> usize {
    let (_, report) = dupes(dir, args);
    report["findings"].as_array().map_or(0, Vec::len)
}

/// Runs with the baseline and `--fail-on-findings`.
fn gated(dir: &TempDir) -> (i32, Value) {
    dupes(
        dir,
        &[
            "--baseline",
            BASELINE,
            "--fail-on-findings",
            "--fail-on-stale-baseline",
        ],
    )
}

const ADDED: &str = "    total += items.len() as u32;\n    total -= 1;\n";

#[test]
fn an_edit_inside_both_copies_keeps_the_saved_clone() {
    let dir = workspace();
    write(
        dir.path(),
        "src/a.rs",
        &format!("// a\n\n{}", body("first", ADDED)),
    );
    write(
        dir.path(),
        "src/b.rs",
        &format!("{}\n", body("second", ADDED)),
    );
    let (code, report) = gated(&dir);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["findings"], Value::Array(Vec::new()), "{report}");
    assert_eq!(report["baseline"]["matched"], 1, "{report}");
    assert_eq!(report["baseline"]["stale"], Value::Array(Vec::new()));
}

#[test]
fn an_edit_above_and_inside_both_copies_keeps_the_saved_clone() {
    let dir = workspace();
    let header = format!(
        "// a\n\n{}\n{}",
        other_body("helper"),
        "// pad\n".repeat(40)
    );
    write(
        dir.path(),
        "src/a.rs",
        &format!("{header}{}", body("first", ADDED)),
    );
    write(
        dir.path(),
        "src/b.rs",
        &format!("{}{}\n", "// pad\n".repeat(60), body("second", ADDED)),
    );
    let (code, report) = gated(&dir);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["findings"], Value::Array(Vec::new()), "{report}");
    assert_eq!(report["baseline"]["stale"], Value::Array(Vec::new()));
}

#[test]
fn an_unchanged_third_copy_still_fails() {
    let dir = workspace();
    write(dir.path(), "src/e.rs", &body("third", ""));
    let (code, report) = gated(&dir);
    assert_eq!(code, 1, "{report}");
}

/// The statements that the bodies of `body` share, without the header and the
/// last expression.
fn block() -> String {
    let copy = body("first", "");
    let (_, statements) = copy.split_once('\n').expect("the function has a header");
    statements
        .strip_suffix("    total + extra * 7\n}\n")
        .expect("the function has a last expression")
        .to_owned()
}

#[test]
fn a_third_copy_inside_a_function_of_the_saved_clone_fails() {
    let dir = workspace();
    let block = block();
    // The tokens next to each copy differ, so no two copies are a longer clone.
    let first = |more: &str| {
        format!(
            "pub fn first(items: &[u32]) -> u32 {{\n    assert!(!items.is_empty());\n{block}    let one = total;\n{more}    return one;\n}}\n"
        )
    };
    write(dir.path(), "src/a.rs", &first(""));
    write(
        dir.path(),
        "src/b.rs",
        &format!(
            "pub fn second(items: &[u32]) -> String {{\n    let name = \"b\";\n{block}    format!(\"{{name}}{{total}}{{extra}}\")\n}}\n"
        ),
    );
    let (_, saved) = dupes(&dir, &["--save-baseline", BASELINE]);
    let (code, report) = gated(&dir);
    assert_eq!(code, 0, "{report}");

    write(dir.path(), "src/a.rs", &first(&block));
    let (code, report) = gated(&dir);
    assert_eq!(code, 1, "{report}");
    let found = &report["findings"][0];
    assert_eq!(found["fingerprint"], saved["findings"][0]["fingerprint"]);
    assert_eq!(found["instances"].as_array().map(Vec::len), Some(3));
}

#[test]
fn a_new_copy_on_a_shared_line_fails_but_a_line_break_does_not() {
    let dir = workspace();
    let block = block();
    let first = |copies: &str| {
        format!(
            "pub fn first(items: &[u32]) -> u32 {{\n    assert!(!items.is_empty());\n{copies}    return one;\n}}\n"
        )
    };
    let one = first(&format!("{block}    let one = total;\n"));
    let joined = first(&format!("{} let one = total; {block}", block.trim_end()));
    let split = first(&format!("{block}    let one = total;\n{block}"));
    write(dir.path(), "src/a.rs", &one);
    write(
        dir.path(),
        "src/b.rs",
        &format!(
            "pub fn second(items: &[u32]) -> String {{\n    let name = \"b\";\n{block}    format!(\"{{name}}{{total}}{{extra}}\")\n}}\n"
        ),
    );
    dupes(&dir, &["--save-baseline", BASELINE]);
    write(dir.path(), "src/a.rs", &joined);
    let (code, report) = gated(&dir);
    assert_eq!(code, 1, "{report}");
    let copies = report["findings"][0]["instances"].as_array().map(Vec::len);
    assert_eq!(
        copies,
        Some(3),
        "two copies sharing a line stay separate instances"
    );

    dupes(&dir, &["--save-baseline", BASELINE]);
    write(dir.path(), "src/a.rs", &split);
    let (code, report) = gated(&dir);
    assert_eq!(code, 0, "{report}");
}

#[test]
fn an_edit_that_exposes_a_repeat_inside_the_saved_clone_keeps_it() {
    let dir = workspace();
    let block = block();
    let twice = |name: &str, second: &str| {
        format!(
            "pub fn {name}(items: &[u32]) -> u32 {{\n{block}    let _ = (total, extra);\n{second}    total + extra * 7\n}}\n"
        )
    };
    write(dir.path(), "src/a.rs", &twice("first", &block));
    write(dir.path(), "src/b.rs", &twice("second", &block));
    dupes(&dir, &["--save-baseline", BASELINE]);
    // The first half of `first` now equals both halves of `second`.
    let edited = "    let total = items.len() as u32;\n    let extra = total;\n";
    write(dir.path(), "src/a.rs", &twice("first", edited));
    let (_, plain) = dupes(&dir, &[]);
    assert!(
        plain["findings"]
            .as_array()
            .is_some_and(|found| found.iter().any(|group| group["instances"]
                .as_array()
                .is_some_and(|copies| copies.len() == 3))),
        "the edit gives a group with three copies: {plain}"
    );
    let (code, report) = gated(&dir);
    assert_eq!(code, 0, "{report}");
}

#[test]
fn a_new_clone_added_inside_the_functions_of_an_edited_clone_still_fails() {
    let dir = workspace();
    let block = "    let words: Vec<&str> = vec![\"a\", \"bb\", \"ccc\"];\n    let mut out = Vec::new();\n    for word in words {\n        match word.len() {\n            0 => continue,\n            1 | 2 => out.push(word.to_uppercase()),\n            _ => out.push(word.chars().rev().collect::<String>()),\n        }\n    }\n    out.sort();\n    out.dedup();\n    total += out.len() as u32;\n";
    // Different code before the new block in each copy keeps the new block
    // apart from the saved clone.
    let first = format!("{ADDED}    if items.is_empty() {{ return 0; }}\n{block}");
    let second = format!("{ADDED}    let unused = Some(3).map_or(0, |x| x + 1);\n{block}");
    write(
        dir.path(),
        "src/a.rs",
        &format!("// a\n\n{}", body("first", &first)),
    );
    write(
        dir.path(),
        "src/b.rs",
        &format!("{}\n", body("second", &second)),
    );
    assert!(
        groups(&dir, &[]) >= 2,
        "the run finds the old and the new clone"
    );
    let (code, report) = gated(&dir);
    assert_eq!(code, 1, "{report}");
}
