//! Black-box tests of the inputs that a rule of `boundaries` accepts or refuses.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn boundaries(dir: &TempDir) -> (i32, Value) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args([
            "fallow",
            "architecture",
            "--report-only",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run the binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("stdout is JSON ({err}): {stdout}"));
    (output.status.code().unwrap_or(-1), report)
}

#[test]
fn a_comment_is_a_valid_text_pattern() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let manifest = |extra: &str, deny: &str| {
        format!(
            "[package]\nname = \"c2\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.sources]]\nrule = \"no-todo\"\npaths = [\"src\"]\ndeny = [{deny}]\nmatch = \"text\"\n{extra}"
        )
    };
    write(root, "Cargo.toml", &manifest("", "\"// TODO\""));
    write(
        root,
        "src/main.rs",
        "mod a;\nmod b;\nfn main() {\n    println!(\"{}\", a::f());\n}\n",
    );
    write(
        root,
        "src/a.rs",
        "// TODO: remove this\npub(crate) fn f() -> String {\n    format!(\"{}\", crate::b::g())\n}\npub(crate) fn direct() -> u8 {\n    crate::b::g()\n}\n",
    );
    write(root, "src/b.rs", "pub(crate) fn g() -> u8 {\n    1\n}\n");

    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["path"], "src/a.rs");
    assert_eq!(findings[0]["line"], 1);

    write(root, "Cargo.toml", &manifest("", "\"  \""));
    let (code, report) = boundaries(&dir);
    assert_eq!(code, 2, "{report}");
    assert_eq!(report["code"], "CARGO_FALLOW_INVALID_CONFIG", "{report}");

    write(
        root,
        "Cargo.toml",
        &manifest(
            "allow = [{ path = \"src/a.rs\", max = 1, require = [\"// TODO\"] }]\n",
            "\"// TODO\"",
        ),
    );
    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["findings"].as_array().expect("findings array").len(),
        0,
        "{report:#}"
    );
}

#[test]
fn a_path_in_macro_arguments_breaks_a_module_rule() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"c6m\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"a-does-not-use-b\"\npackage = \"c6m\"\nfrom = [\"crate::a\"]\ndeny = [\"crate::b\"]\n",
    );
    write(
        root,
        "src/main.rs",
        "mod a;\nmod b;\nfn main() {\n    println!(\"{}\", a::f());\n}\n",
    );
    write(
        root,
        "src/a.rs",
        "pub(crate) fn f() -> String {\n    format!(\"{}\", crate::b::g())\n}\n",
    );
    write(root, "src/b.rs", "pub(crate) fn g() -> u8 {\n    1\n}\n");

    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["rule"], "a-does-not-use-b");
    assert_eq!(findings[0]["path"], "src/a.rs");
    assert_eq!(findings[0]["line"], 2);
}

#[test]
fn a_visibility_is_no_use_and_a_raw_name_is_a_plain_name() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"a-uses-nothing\"\npackage = \"app\"\nfrom = [\"crate::a\"]\ndeny = [\"crate\"]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"b-uses-nothing\"\npackage = \"app\"\nfrom = [\"crate::b\"]\ndeny = [\"crate\"]\n",
    );
    write(root, "src/lib.rs", "mod a;\npub mod b;\n");
    write(root, "src/a.rs", "pub(crate) fn one() -> u32 {\n    1\n}\n");
    write(
        root,
        "src/b.rs",
        "pub fn two() -> u32 {\n    crate::a::one() + 1\n}\n",
    );

    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["rule"], "b-uses-nothing");

    let raw_dir = tempfile::tempdir().expect("create a temporary directory");
    let raw_root = raw_dir.path();
    let manifest = |deny: &str| {
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"no-b-type\"\npackage = \"app\"\nfrom = [\"crate::a\"]\ndeny = [\"{deny}\"]\n"
        )
    };
    write(raw_root, "src/lib.rs", "pub mod a;\npub mod b;\n");
    write(
        raw_root,
        "src/a.rs",
        "pub fn call() -> u8 {\n    crate::b::r#type()\n}\n",
    );
    write(raw_root, "src/b.rs", "pub fn r#type() -> u8 {\n    1\n}\n");

    for deny in ["crate::b::type", "crate::b::r#type"] {
        write(raw_root, "Cargo.toml", &manifest(deny));
        let (code, report) = boundaries(&raw_dir);
        assert_eq!(code, 0, "{deny}: {report}");
        let findings = report["findings"].as_array().expect("findings array");
        assert_eq!(findings.len(), 1, "{deny}: {report:#}");
        assert_eq!(findings[0]["to"], "crate::b::type", "{deny}: {report:#}");
    }
}

#[test]
fn a_module_path_that_matches_nothing_is_a_config_error() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    let manifest = |from: &str, deny: &str, allow: &str| {
        format!(
            "[package]\nname = \"c6m\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"a-does-not-use-b\"\npackage = \"c6m\"\nfrom = [\"{from}\"]\ndeny = [\"{deny}\"]\n{allow}"
        )
    };
    write(
        root,
        "src/main.rs",
        "use std::fmt::{self, Write};\nextern crate core as core_crate;\nmod a;\nmod b;\nmod sub;\nfn main() {\n    let _ = (fmt::Error, core_crate::mem::size_of::<u8>());\n    println!(\"{}\", a::f());\n}\n",
    );
    write(
        root,
        "src/a.rs",
        "pub(crate) fn f() -> String {\n    crate::my_mac!();\n    format!(\"{}\", crate::b::g())\n}\n",
    );
    write(
        root,
        "src/b.rs",
        "use std::fmt::{self};\npub(crate) fn g() -> u8 {\n    let _ = fmt::Error;\n    1\n}\n",
    );
    write(
        root,
        "src/sub.rs",
        "#[macro_export]\nmacro_rules! my_mac {\n    () => {};\n}\n",
    );

    for (from, deny, allow, bad) in [
        ("crate::aa", "crate::b", "", "crate::aa"),
        ("crate::a", "crate::bb", "", "crate::bb"),
        ("crate::a", "crate::b::nope", "", "crate::b::nope"),
        ("crate::a", "crate::b::r#nope", "", "crate::b::r#nope"),
        (
            "crate::a",
            "crate::b",
            "allow = [\"crate::b::missing\"]\n",
            "crate::b::missing",
        ),
    ] {
        write(root, "Cargo.toml", &manifest(from, deny, allow));
        let (code, report) = boundaries(&dir);
        assert_eq!(code, 2, "{bad}: {report}");
        assert_eq!(
            report["code"], "CARGO_FALLOW_INVALID_CONFIG",
            "{bad}: {report}"
        );
        let message = report["message"].as_str().unwrap_or_default();
        assert!(message.contains(bad), "{bad}: {message}");
    }

    for deny in ["crate::b", "crate::b::g", "crate::my_mac"] {
        write(root, "Cargo.toml", &manifest("crate::a", deny, ""));
        let (code, report) = boundaries(&dir);
        assert_eq!(code, 0, "{deny}: {report}");
        let findings = report["findings"].as_array().expect("findings array");
        assert_eq!(findings.len(), 1, "{deny}: {report:#}");
    }

    // A module with a glob import is open, so a name in it passes validation.
    write(
        root,
        "src/b.rs",
        "pub use crate::sub::*;\npub(crate) fn g() -> u8 {\n    1\n}\n",
    );
    write(
        root,
        "Cargo.toml",
        &manifest("crate::a", "crate::b::from_glob", ""),
    );
    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
}

#[test]
fn macro_visibility_and_inline_mod_in_macro_give_no_false_positive() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"a-not-b\"\npackage = \"app\"\nfrom = [\"crate::a\"]\ndeny = [\"crate::b\"]\n",
    );
    write(
        root,
        "src/lib.rs",
        "macro_rules! id { ($($t:tt)*) => { $($t)* }; }\npub mod a;\npub mod b;\n",
    );
    write(
        root,
        "src/a.rs",
        "mod b { pub fn local() {} }\nthread_local! { pub(in crate::a) static X: u8 = 1; }\nid! { mod inner { fn f() { super::b::local(); } } }\npub fn real_violation() -> u8 { crate::b::g() }\n",
    );
    write(root, "src/b.rs", "pub fn g() -> u8 { 1 }\n");

    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["line"], 4);
    assert_eq!(findings[0]["to"], "crate::b::g");
}

#[test]
fn a_package_name_that_matches_nothing_is_a_config_error() {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "crates/a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\nb = { path = \"../b\" }\n",
    );
    write(root, "crates/a/src/lib.rs", "pub fn f() -> u8 { b::g() }\n");
    write(
        root,
        "crates/b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "crates/b/src/lib.rs", "pub fn g() -> u8 { 1 }\n");

    let cases = [
        (
            "[[workspace.metadata.fallow.boundaries.crates]]\nrule = \"a-not-bb\"\nfrom = [\"a\"]\ndeny = [\"bb\"]\n",
            "bb",
        ),
        (
            "[workspace.metadata.fallow.boundaries.groups]\nlow = [\"bb\"]\n",
            "bb",
        ),
        (
            "[[workspace.metadata.fallow.boundaries.modules]]\nrule = \"bad-pkg\"\npackage = \"nope\"\nfrom = [\"crate\"]\ndeny = [\"crate\"]\n",
            "nope",
        ),
    ];
    for (table, bad) in cases {
        write(
            root,
            "Cargo.toml",
            &format!(
                "[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\nresolver = \"3\"\n\n{table}"
            ),
        );
        let (code, report) = boundaries(&dir);
        assert_eq!(code, 2, "{bad}: {report}");
        assert_eq!(
            report["code"], "CARGO_FALLOW_INVALID_CONFIG",
            "{bad}: {report}"
        );
        let message = report["message"].as_str().unwrap_or_default();
        assert!(message.contains(bad), "{bad}: {message}");
    }

    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\nresolver = \"3\"\n\n[[workspace.metadata.fallow.boundaries.crates]]\nrule = \"a-not-b\"\nfrom = [\"a\"]\ndeny = [\"b\"]\n",
    );
    let (code, report) = boundaries(&dir);
    assert_eq!(code, 0, "{report}");
    let findings = report["findings"].as_array().expect("findings array");
    assert_eq!(findings.len(), 1, "{report:#}");
    assert_eq!(findings[0]["kind"], "crate-dependency");
}
