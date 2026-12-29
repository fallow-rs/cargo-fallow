//! Black-box tests of the `visibility` command: the forms of documentation
//! and macro output that hold the visibility of an item.
//!
//! Each test writes a small workspace to a temporary directory and checks the
//! set of findings. A finding is `kind item`, for example
//! `unnecessary_public util::helper`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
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

/// The findings of the run, as `kind item` strings, and the undecided list.
fn findings(dir: &TempDir, extra: &[&str]) -> (BTreeSet<String>, BTreeSet<String>) {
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
    let report: Value = serde_json::from_slice(&output.stdout).expect("the output is JSON");
    let vis = &report["sections"]["visibility"];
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

/// A `Self::` path in a doc link names the self type of the `impl` block, or
/// the type that the comment documents.
#[test]
fn a_self_path_in_a_doc_link_names_the_self_type() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let t = mid::T::make(); t.doc(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "/// Build it with [`Self::make`] or [`Self::other`].\npub struct T;\n\
             impl T {\n    /// See [`Self::helper`] and [`Self::K`].\n    pub fn doc(&self) {}\n\
             pub fn helper(&self) {}\n    pub const K: u8 = 1;\n    pub fn make() -> Self { Self }\n\
             pub fn other() {}\n    pub fn unlinked() {}\n}\n\
             fn local(t: &T) { t.helper(); let _ = T::K; T::other(); T::unlinked(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public T::unlinked"]));
}

/// `include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/", "README.md"))` reads a
/// file relative to the package from multiple literal segments.
#[test]
fn a_readme_from_the_manifest_folder_holds_its_link_targets() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "#![doc = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/docs/\", \"README.md\"))]\n\
             pub fn run() { let _ = Readme; }\npub struct Readme;\n",
        ),
        ("mid/docs/README.md", "# mid\n\nSee [`crate::Readme`].\n"),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// A `pub` item that a `macro_rules!` body writes keeps `pub`, so each type
/// that the body names keeps `pub` too.
#[test]
fn a_type_in_a_macro_that_writes_a_public_item_gets_no_finding() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { mid::run(); mid::via_macro(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "macro_rules! mk { ($n:ident) => { pub fn $n() -> Made { Made } }; }\n\
             mk!(via_macro);\npub struct Made;\npub struct Plain;\n\
             macro_rules! private { () => { fn hidden() -> Plain { Plain } }; }\n\
             private!();\npub fn run() {}\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&["unnecessary-public Plain"]));
}

/// In the documentation of a field or a variant, `Self` is the enclosing
/// type.
#[test]
fn a_self_path_in_the_docs_of_a_field_or_a_variant_names_the_type() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { let _ = mid::F { x: 0 }; let _ = mid::E::A; }\n",
        ),
        (
            "mid/src/lib.rs",
            "pub struct F {\n    /// See [`Self::fld`].\n    pub x: u8,\n}\nimpl F { pub fn fld() {} }\n\
             pub enum E {\n    /// See [`Self::vm`].\n    A,\n}\nimpl E { pub fn vm() {} }\n\
             fn local() { F::fld(); E::vm(); }\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// A `vis` fragment and a call with `pub` tokens can write a `pub` item too.
#[test]
fn a_type_in_a_vis_macro_or_a_public_macro_call_gets_no_finding() {
    let dir = workspace(&[
        (
            "app/src/main.rs",
            "fn main() { mid::via_macro(); mid::viat(); }\n",
        ),
        (
            "mid/src/lib.rs",
            "macro_rules! mk { ($vis:vis $n:ident) => { $vis fn $n() -> Made { Made } }; }\n\
             mk!(pub via_macro);\npub struct Made;\n\
             macro_rules! pass { ($($t:tt)*) => { $($t)* }; }\n\
             pass!(pub fn viat() -> Made2 { Made2 });\npub struct Made2;\n",
        ),
    ]);
    let (found, _) = findings(&dir, &[]);
    assert_eq!(found, set(&[]));
}

/// Only rustdoc compiles an item under `cfg(doctest)`, for the code blocks of
/// its documentation. The removal of the item would remove those tests.
#[test]
fn an_item_that_exists_only_for_doc_tests_gets_no_finding() {
    let dir = workspace(&[
        ("app/src/main.rs", "fn main() { mid::run(); }\n"),
        (
            "mid/src/lib.rs",
            "pub fn run() {}\n\
             #[doc = include_str!(\"../README.md\")]\n#[cfg(doctest)]\npub struct ReadmeDoctests;\n\
             #[cfg(all(doctest, feature = \"std\"))]\npub struct FeatureDoctests;\n\
             #[cfg(any(doctest))]\npub mod guide;\n\
             #[cfg(any(doctest, feature = \"std\"))]\npub struct Dead;\n",
        ),
        ("mid/src/guide.rs", "pub struct GuideDoctests;\n"),
        ("mid/README.md", "# mid\n"),
    ]);
    let (found, undecided) = findings(&dir, &[]);
    assert_eq!(found, set(&["dead-public Dead"]));
    assert_eq!(undecided, set(&[]));
}
