//! Black-box tests of `init` and of the `baseline` key of the configuration.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use assert_cmd::Command;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// A package with an unused file, a public item that no code uses and an
/// unused dependency: findings of `files`, `visibility` and `deps`.
fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\", \"lib\"]\nresolver = \"3\"\n",
    );
    write(
        dir.path(),
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(dir.path(), "app/src/main.rs", "fn main() {}\n");
    write(
        dir.path(),
        "lib/Cargo.toml",
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(dir.path(), "lib/src/lib.rs", "pub fn unused() {}\n");
    write(dir.path(), "lib/src/orphan.rs", "");
    dir
}

#[test]
fn write_then_check_passes_and_a_new_finding_fails() {
    let dir = package();
    let (code, _) = run(dir.path(), &["--quiet", "--format", "json"]);
    assert_eq!(code, 1, "the fixture has findings");
    let (code, text) = run(dir.path(), &["init", "--write", "--quiet"]);
    assert_eq!(code, 0, "{text}");
    assert!(dir.path().join("fallow-baseline.json").is_file());
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    assert!(
        manifest.contains("baseline = \"fallow-baseline.json\""),
        "{manifest}"
    );
    let (code, report) = run(dir.path(), &["--quiet", "--format", "json"]);
    assert_eq!(code, 0, "{report}");
    write(dir.path(), "lib/src/second.rs", "");
    let (code, _) = run(dir.path(), &["--quiet", "--format", "json"]);
    assert_eq!(code, 1, "a new unused file fails the run");
}

#[test]
fn print_changes_no_file_and_ci_gives_a_workflow() {
    let dir = package();
    let before = fs::read(dir.path().join("Cargo.toml")).expect("read the manifest");
    let (code, text) = run(dir.path(), &["init", "--quiet"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("[workspace.metadata.fallow.health]"),
        "{text}"
    );
    assert!(!text.contains("holds"), "{text}");
    assert!(text.contains("cargo fallow init --write"), "{text}");
    assert!(
        text.contains("cargo fallow --changed-since origin/main"),
        "{text}"
    );
    assert_eq!(
        fs::read(dir.path().join("Cargo.toml")).expect("read"),
        before
    );
    assert!(!dir.path().join("fallow-baseline.json").exists());
    let (code, json) = run(dir.path(), &["init", "--quiet", "--format", "json"]);
    assert_eq!(code, 0, "{json}");
    let json: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(json["written"], false);
    assert!(json["baseline_findings"].is_null(), "{json}");
    let (code, workflow) = run(dir.path(), &["init", "--ci-template", "github"]);
    assert_eq!(code, 0);
    assert!(
        workflow.contains("uses: fallow-rs/cargo-fallow@v0\n"),
        "{workflow}"
    );
    assert!(
        workflow.contains("auto-changed-since: 'true'\n"),
        "{workflow}"
    );
    let (code, workflow2) = run(dir.path(), &["setup", "ci-template", "github"]);
    assert_eq!(code, 0);
    assert_eq!(workflow2, workflow);
}

/// A function with a cyclomatic complexity over the default limit of 20.
fn complex_function() -> String {
    let branches = (0..24).fold(String::new(), |mut text, value| {
        let _ = writeln!(text, "    if x == {value} {{ return {value}; }}");
        text
    });
    format!("pub fn complex(x: u32) -> u32 {{\n{branches}    0\n}}\n")
}

#[test]
fn the_baseline_has_no_entry_that_the_new_limits_make_stale() {
    let dir = package();
    write(
        dir.path(),
        "lib/src/lib.rs",
        &format!("pub fn unused() {{}}\n{}", complex_function()),
    );
    let (code, text) = run(dir.path(), &["init", "--write", "--quiet"]);
    assert_eq!(code, 0, "{text}");
    let (code, report) = run(
        dir.path(),
        &["--fail-on-stale-baseline", "--quiet", "--format", "json"],
    );
    assert_eq!(code, 0, "{report}");
}

#[test]
fn a_configured_baseline_outside_the_root_or_missing_exits_2() {
    let dir = package();
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    for (path, text) in [
        ("../outside.json", "leaves the workspace root"),
        ("missing.json", "does not exist"),
    ] {
        write(
            dir.path(),
            "Cargo.toml",
            &format!("{manifest}\n[workspace.metadata.fallow]\nbaseline = \"{path}\"\n"),
        );
        let (code, error) = run(
            dir.path(),
            &[
                "dead-code",
                "--only-rules",
                "files",
                "--quiet",
                "--format",
                "json",
            ],
        );
        assert_eq!(code, 2, "{error}");
        assert!(error.contains(text), "{error}");
    }
}

#[test]
fn init_has_only_human_and_json_output() {
    let dir = package();
    let before = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    for format in [
        "sarif",
        "codeclimate",
        "compact",
        "markdown",
        "github-annotations",
        "github-summary",
    ] {
        let (code, stdout) = run(
            dir.path(),
            &["init", "--write", "--quiet", "--format", format],
        );
        assert_eq!(code, 2, "{format}: {stdout}");
    }
    // No run wrote the configuration.
    let after = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    assert_eq!(before, after);
}

/// A source file with `lines` lines and a first line `head`.
fn long_file(head: &str, lines: usize) -> String {
    let mut text = format!("{head}\n");
    for index in 1..lines {
        let _ = writeln!(text, "const C{index}: u32 = {index};");
    }
    text
}

#[test]
fn size_skips_a_file_with_an_at_generated_comment() {
    let dir = package();
    write(
        dir.path(),
        "lib/src/lib.rs",
        "pub fn unused() {}\nmod tables;\nmod big;\n",
    );
    write(
        dir.path(),
        "lib/src/tables.rs",
        &long_file("// This file is @generated by a build tool", 3000),
    );
    write(
        dir.path(),
        "lib/src/big.rs",
        &long_file("// Hand-written.", 2100),
    );
    let (code, report) = run(
        dir.path(),
        &[
            "health",
            "--only-rules",
            "size",
            "--quiet",
            "--format",
            "json",
        ],
    );
    assert_eq!(code, 0, "{report}");
    let report: serde_json::Value = serde_json::from_str(&report).expect("JSON");
    let paths: Vec<&str> = report["sections"]["size"]["summary"]["large_files"]
        .as_array()
        .expect("large_files")
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    assert_eq!(paths, ["lib/src/big.rs"]);
}

#[test]
fn write_keeps_an_existing_baseline_and_reports_no_saved_findings() {
    let dir = package();
    write(dir.path(), "fallow-baseline.json", "{}\n");
    let (code, json) = run(
        dir.path(),
        &["init", "--write", "--quiet", "--format", "json"],
    );
    assert_eq!(code, 0, "{json}");
    let json: serde_json::Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(json["written"], true, "{json}");
    assert!(json["baseline_findings"].is_null(), "{json}");
    assert_eq!(
        fs::read_to_string(dir.path().join("fallow-baseline.json")).expect("read"),
        "{}\n"
    );
    let (code, text) = run(dir.path(), &["init", "--write", "--quiet"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("exists, so the command kept it"), "{text}");
}

/// The `[workspace.metadata.fallow]` tree of a TOML text.
fn fallow_tree(text: &str) -> toml_edit::Item {
    let doc: toml_edit::DocumentMut = text.parse().expect("the text parses");
    doc.get("workspace")
        .and_then(|item| item.get("metadata"))
        .and_then(|item| item.get("fallow"))
        .cloned()
        .expect("the text has the fallow table")
}

fn json(dir: &Path, args: &[&str]) -> serde_json::Value {
    let (code, text) = run(dir, args);
    assert_eq!(code, 0, "{text}");
    serde_json::from_str(&text).expect("JSON")
}

#[test]
fn the_tables_are_the_tables_that_write_writes() {
    let dir = package();
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    write(
        dir.path(),
        "Cargo.toml",
        &format!("{manifest}\n[workspace.metadata.fallow.duplication]\nproduction = true\n"),
    );
    let printed = json(dir.path(), &["init", "--quiet", "--format", "json"]);
    let printed = printed["tables"].as_str().expect("tables").to_owned();
    assert!(printed.contains("production = true"), "{printed}");
    let written = json(
        dir.path(),
        &["init", "--write", "--quiet", "--format", "json"],
    );
    assert_eq!(written["tables"].as_str(), Some(printed.as_str()));
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    assert_eq!(
        fallow_tree(&printed).to_string(),
        fallow_tree(&manifest).to_string(),
        "{printed}\n---\n{manifest}"
    );
}

/// The same function body twice, long enough to be a clone.
fn clone_body(name: &str) -> String {
    format!(
        "pub fn {name}(items: &[u32]) -> u32 {{\n    let mut total = 0;\n    for item in items {{\n        if *item > 10 {{\n            total += item * 2;\n        }} else {{\n            total += item + 1;\n        }}\n    }}\n    let extra = items.iter().filter(|x| **x % 3 == 0).count() as u32;\n    total + extra * 7\n}}\n"
    )
}

#[test]
fn the_saved_count_is_the_number_of_baseline_entries() {
    let dir = package();
    write(
        dir.path(),
        "lib/src/lib.rs",
        &format!(
            "pub fn unused() {{}}\npub mod copy;\n{}",
            clone_body("first")
        ),
    );
    write(dir.path(), "lib/src/copy.rs", &clone_body("second"));
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    write(
        dir.path(),
        "Cargo.toml",
        &format!(
            "{manifest}\n[workspace.metadata.fallow.duplication]\nmin-tokens = 30\nmin-lines = 3\n"
        ),
    );
    let report = json(
        dir.path(),
        &["init", "--write", "--quiet", "--format", "json"],
    );
    let baseline = fs::read_to_string(dir.path().join("fallow-baseline.json")).expect("read");
    let baseline: serde_json::Value = serde_json::from_str(&baseline).expect("JSON");
    let entries = baseline["findings"].as_array().expect("findings");
    assert!(
        entries.iter().any(|entry| entry["check"] == "duplication"),
        "{baseline}"
    );
    assert_eq!(report["baseline_findings"], entries.len(), "{report}");
}

#[test]
fn the_reported_baseline_is_the_configured_baseline() {
    let dir = package();
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    write(
        dir.path(),
        "Cargo.toml",
        &format!("{manifest}\n[workspace.metadata.fallow]\nbaseline = \"custom.json\"\n"),
    );
    let printed = json(dir.path(), &["init", "--quiet", "--format", "json"]);
    assert_eq!(
        printed["baseline"].as_str(),
        Some("custom.json"),
        "{printed}"
    );
    let (code, text) = run(dir.path(), &["init", "--quiet"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("saves the current findings to `custom.json`"),
        "{text}"
    );
    let written = json(
        dir.path(),
        &["init", "--write", "--quiet", "--format", "json"],
    );
    assert_eq!(
        written["baseline"].as_str(),
        Some("custom.json"),
        "{written}"
    );
    assert!(dir.path().join("custom.json").is_file());
    // A run names the file as the key does, not with an absolute path.
    let report = json(
        dir.path(),
        &[
            "dead-code",
            "--only-rules",
            "files",
            "--quiet",
            "--format",
            "json",
        ],
    );
    assert_eq!(
        report["baseline"]["path"].as_str(),
        Some("custom.json"),
        "{report}"
    );
}

#[test]
fn init_without_write_rejects_what_write_rejects() {
    let dir = package();
    let manifest = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
    for (extra, text) in [
        (
            "\n[workspace.metadata]\nfallow = { baseline = \"x.json\" }\n",
            "is not a table",
        ),
        (
            "\n[workspace.metadata.fallow]\nbaseline = \"../outside.json\"\n",
            "leaves the workspace root",
        ),
    ] {
        write(dir.path(), "Cargo.toml", &format!("{manifest}{extra}"));
        for args in [
            &["init", "--quiet", "--format", "json"][..],
            &["init", "--write", "--quiet", "--format", "json"][..],
        ] {
            let (code, error) = run(dir.path(), args);
            assert_eq!(code, 2, "{args:?}: {error}");
            assert!(error.contains(text), "{args:?}: {error}");
        }
    }
}

/// Unix only: a symlink on Windows needs a privilege.
#[cfg(unix)]
#[test]
fn a_configured_baseline_must_resolve_inside_the_workspace() {
    use std::os::unix::fs::symlink;

    let dir = package();
    let root = dir.path();
    let outside = tempfile::tempdir().expect("create a second folder");
    let (code, text) = run(
        root,
        &[
            "dead-code",
            "--only-rules",
            "files",
            "--save-baseline",
            "base.json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{text}");
    fs::copy(root.join("base.json"), outside.path().join("base.json")).expect("copy baseline");
    symlink("base.json", root.join("inside.json")).expect("link inside");
    symlink(outside.path().join("base.json"), root.join("linked.json")).expect("link outside");
    symlink(outside.path(), root.join("dir")).expect("link the folder");
    symlink("missing.json", root.join("dangling.json")).expect("link a missing file");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read the manifest");
    let args = [
        "dead-code",
        "--only-rules",
        "files",
        "--quiet",
        "--format",
        "json",
    ];
    assert_eq!(run(root, &args).0, 1, "the package has an unused file");
    for path in [
        "inside.json",
        "linked.json",
        "dir/base.json",
        "dangling.json",
    ] {
        write(
            root,
            "Cargo.toml",
            &format!("{manifest}\n[workspace.metadata.fallow]\nbaseline = \"{path}\"\n"),
        );
        let (code, report) = run(root, &args);
        if path == "inside.json" {
            assert_eq!(code, 0, "{report}");
            let json: serde_json::Value = serde_json::from_str(&report).expect("JSON");
            assert_eq!(json["baseline"]["path"], path);
        } else {
            assert_eq!(code, 2, "{path}: {report}");
            assert!(report.contains("leaves the workspace root"), "{report}");
        }
    }
    let mut explicit = args.to_vec();
    explicit.extend(["--baseline", "linked.json"]);
    let (code, report) = run(root, &explicit);
    assert_eq!(code, 0, "{report}");
}

/// Unix only: a symlink on Windows needs a privilege.
#[cfg(unix)]
#[test]
fn init_does_not_write_through_a_linked_folder() {
    let dir = package();
    let root = dir.path();
    let outside = tempfile::tempdir().expect("create a second folder");
    std::os::unix::fs::symlink(outside.path(), root.join("dir")).expect("link the folder");
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read the manifest");
    let before = format!("{manifest}\n[workspace.metadata.fallow]\nbaseline = \"dir/base.json\"\n");
    write(root, "Cargo.toml", &before);
    let (code, report) = run(root, &["init", "--write", "--quiet", "--format", "json"]);
    assert_eq!(code, 2, "{report}");
    assert!(report.contains("leaves the workspace root"), "{report}");
    assert!(!outside.path().join("base.json").exists());
    assert_eq!(
        fs::read_to_string(root.join("Cargo.toml")).expect("read the manifest"),
        before
    );
}
