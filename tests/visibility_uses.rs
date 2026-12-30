//! Black-box tests of the visibility rules: the uses that the code does not
//! write as a plain path, and the step for an item that only tests need.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;

use assert_cmd::Command;
use serde_json::Value;

const MANIFESTS: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"tool\"]\nresolver = \"3\"\n",
    ),
    (
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [build-dependencies]\ntool = { path = \"../tool\" }\n",
    ),
    (
        "tool/Cargo.toml",
        "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    ),
    ("tool/src/lib.rs", ""),
];

/// The findings of a workspace with `files`, as `item: step`.
fn steps(files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    for (path, text) in MANIFESTS.iter().chain(files) {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("create a folder");
        fs::write(path, text).expect("write a file");
    }
    let output = Command::cargo_bin("cargo-fallow")
        .expect("find the binary")
        .args(["dead-code", "--only-rules", "visibility"])
        .args(["--format", "json", "--report-only", "--offline"])
        .current_dir(dir.path())
        .output()
        .expect("run the command");
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    report["sections"]["visibility"]["findings"]
        .as_array()
        .expect("a list of findings")
        .iter()
        .map(|row| {
            let item = row["item"].as_str().expect("an item");
            let step = match row["actions"][0]["to"].as_str() {
                _ if row["test_only"] == true => "cfg(test)",
                Some("") => "private",
                Some(to) => to,
                None => "remove",
            };
            format!("{item}: {step}")
        })
        .collect()
}

/// Each build of a package runs its build script, so the items that the script
/// needs are no test code.
#[test]
fn an_item_that_a_build_script_reaches_is_not_test_only() {
    let found = steps(&[
        ("app/src/main.rs", "fn main() {}\n"),
        ("app/build.rs", "fn main() { tool::gather(); }\n"),
        (
            "tool/src/lib.rs",
            "pub mod info;\npub fn gather() { info::plain(); }\n",
        ),
        ("tool/src/info.rs", "pub fn plain() {}\n"),
    ]);
    assert_eq!(found, ["info::plain: pub(crate)", "info: pub(crate)"]);
}

/// `#[cfg(test)]` on an item breaks the build when a function or a `use` without
/// that attribute names the item.
#[test]
fn an_item_that_other_code_names_does_not_get_the_test_only_step() {
    let found = steps(&[
        (
            "app/src/main.rs",
            "mod part;\nuse part::used;\nfn main() { used(); }\n\
             #[cfg(test)]\nmod t { #[test] fn t() { crate::part::outer(); } }\n",
        ),
        (
            "app/src/part.rs",
            "pub(crate) fn used() {}\npub(crate) fn outer() { inner(); }\npub(crate) fn inner() {}\n",
        ),
        (
            "tool/src/lib.rs",
            "pub mod util;\n#[cfg(test)]\nmod t { #[test] fn t() { crate::util::outer(); } }\n",
        ),
        (
            "tool/src/util.rs",
            "pub fn outer() { inner(); }\npub fn inner() {}\n",
        ),
    ]);
    assert_eq!(
        found,
        [
            "part::inner: private",
            "util: cfg(test)",
            "util::outer: cfg(test)",
            "util::inner: pub(crate)",
        ]
    );
}

/// The string of an attribute can hold a type, bounds or an expression. The words
/// of a sentence are no uses.
#[test]
fn the_code_in_an_attribute_string_is_a_use() {
    let found = steps(&[
        (
            "app/src/main.rs",
            "mod schema;\n#[derive(Schema)]\nstruct A {\n\
             #[schemars(with = \"Option<Vec<schema::Listed>>\")]\na: u8,\n\
             #[builder(default = \"schema::build(1)\")]\nb: u8,\n\
             #[serde(bound = \"u8: schema::Bound\")]\nc: u8,\n\
             #[arg(help = \"Use a Sentence (schema::Sentence) for this\")]\nd: u8,\n}\n\
             fn main() {}\n",
        ),
        (
            "app/src/schema.rs",
            "pub(super) struct Listed;\npub(super) fn build(x: u8) -> u8 { x }\n\
             pub(super) trait Bound {}\npub(super) struct Sentence;\n\
             fn _own(_: Listed, _: Sentence) -> u8 where u8: Bound { build(2) }\n",
        ),
    ]);
    assert_eq!(found, ["schema::Sentence: private"]);
}

/// `write!` and `writeln!` call the method `write_fmt` of their first argument,
/// which can be an inherent method.
#[test]
fn a_write_macro_uses_the_method_write_fmt() {
    let out = |name: &str| {
        format!(
            "pub struct {name};\nimpl {name} {{\n    pub fn write_fmt(&mut self, _: std::fmt::Arguments<'_>) \
             -> std::fmt::Result {{ Ok(()) }}\n}}\n"
        )
    };
    for call in [
        "write!(out, \"x\").ok();",
        "assert!(writeln!(out, \"x\").is_ok());",
    ] {
        let main = format!("mod out;\nfn main() {{ let mut out = out::Out; {call} }}\n");
        let found = steps(&[("app/src/main.rs", &main), ("app/src/out.rs", &out("Out"))]);
        assert!(
            !found.iter().any(|row| row.contains("write_fmt")),
            "{call}: {found:?}"
        );
    }
}
