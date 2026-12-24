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
        .args(["fallow", "boundaries", "--format", "json", "--quiet"])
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
