//! Black-box tests for `cargo fallow fix --plan <PATH>`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when fixture setup fails"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

#[path = "support/sh_program.rs"]
mod sh_program;
use sh_program::sh_program;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("parent folder")).expect("create folder");
    fs::write(full, text).expect("write file");
}

fn read(dir: &TempDir, path: &str) -> String {
    fs::read_to_string(dir.path().join(path)).expect("read file")
}

fn workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"3\"\n",
    );
    write(
        dir.path(),
        "core/Cargo.toml",
        "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[lib]\nname = \"core_lib\"\n",
    );
    write(
        dir.path(),
        "core/src/lib.rs",
        "pub fn used() { helper(); }\npub fn helper() {}\n",
    );
    write(
        dir.path(),
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\ncore-lib = { path = \"../core\" }\n",
    );
    write(
        dir.path(),
        "app/src/main.rs",
        "fn main() { core_lib::used(); }\n",
    );
    dir
}

fn clean_workspace() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"clean\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(dir.path(), "src/main.rs", "fn main() {}\n");
    dir
}

fn fake_cargo(dir: &TempDir, fail_after_edit: bool) -> String {
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let marker = dir.path().join(".cargo-check-count");
    let body = if fail_after_edit {
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  if [ -f '{}' ]; then\n    echo 'error: simulated post-edit check failure' >&2\n    exit 1\n  fi\n  : > '{}'\n  exit 0\nfi\nexec '{real}' \"$@\"\n",
            marker.display(),
            marker.display()
        )
    } else {
        format!("#!/bin/sh\nif [ \"$1\" = check ]; then\n  exit 0\nfi\nexec '{real}' \"$@\"\n")
    };
    let script = sh_program(&dir.path().join("fake-cargo"), &body);
    script.to_str().expect("UTF-8 path").to_owned()
}

fn fix(dir: &TempDir, args: &[&str], cargo: Option<&str>) -> (i32, String, String) {
    let mut command = Command::cargo_bin("cargo-fallow").expect("binary exists");
    command.current_dir(dir.path()).arg("fix").args(args);
    if let Some(cargo) = cargo {
        command.env("CARGO", cargo);
    }
    let output = command.output().expect("run cargo-fallow");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|err| panic!("invalid JSON ({err}): {text}"))
}

#[test]
fn dry_run_emits_plan_and_plan_flag_applies_without_yes() {
    let dir = workspace();
    let cargo = fake_cargo(&dir, false);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let preview = parse_json(&stdout);
    assert_eq!(preview["dry_run"], true);
    assert!(preview["plan_digest"].is_string(), "{preview:#}");
    assert_eq!(preview["plan"]["digest"], preview["plan_digest"]);
    assert_eq!(preview["plan"]["files"].as_array().map(Vec::len), Some(1));
    assert_eq!(preview["plan"]["edits"].as_array().map(Vec::len), Some(1));

    let plan_path = dir.path().join("plan.json");
    fs::write(&plan_path, &stdout).expect("write plan");

    let (code, stdout, stderr) = fix(
        &dir,
        &[
            "--plan",
            plan_path.to_str().expect("UTF-8"),
            "--format",
            "json",
            "--quiet",
        ],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}\n{stdout}");
    let applied = parse_json(&stdout);
    assert_eq!(applied["dry_run"], false);
    assert_eq!(applied["total_fixed"], 1);
    assert_eq!(applied["skipped"], preview["skipped"]);
    assert!(applied["plan"].is_null(), "{applied:#}");
    assert!(
        read(&dir, "core/src/lib.rs").contains("pub(crate) fn helper()"),
        "{}",
        read(&dir, "core/src/lib.rs")
    );
}

#[test]
fn plan_rejects_tampered_digest_and_writes_nothing() {
    let dir = workspace();
    let cargo = fake_cargo(&dir, false);
    let before = read(&dir, "core/src/lib.rs");
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let mut doc = parse_json(&stdout);
    doc["plan"]["edits"][0]["to"] = Value::from("");
    let plan_path = dir.path().join("tampered.json");
    fs::write(
        &plan_path,
        serde_json::to_string_pretty(&doc).expect("serialize"),
    )
    .expect("write tampered plan");

    let (code, stdout, _) = fix(
        &dir,
        &[
            "--plan",
            plan_path.to_str().expect("UTF-8"),
            "--format",
            "json",
            "--quiet",
        ],
        Some(&cargo),
    );
    assert_eq!(code, 2, "{stdout}");
    let err = parse_json(&stdout);
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|m| m.contains("digest mismatch")),
        "{err:#}"
    );
    assert_eq!(read(&dir, "core/src/lib.rs"), before);
}

#[test]
fn plan_rejects_stale_file_on_disk_and_writes_nothing() {
    let dir = workspace();
    let cargo = fake_cargo(&dir, false);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let plan_path = dir.path().join("plan.json");
    fs::write(&plan_path, &stdout).expect("write plan");

    let modified = "pub fn used() { helper(); }\npub fn helper() { let _ = 42; }\n";
    write(dir.path(), "core/src/lib.rs", modified);

    let (code, stdout, _) = fix(
        &dir,
        &[
            "--plan",
            plan_path.to_str().expect("UTF-8"),
            "--format",
            "json",
            "--quiet",
        ],
        Some(&cargo),
    );
    assert_eq!(code, 2, "{stdout}");
    let err = parse_json(&stdout);
    assert!(
        err["message"]
            .as_str()
            .is_some_and(|m| m.contains("core/src/lib.rs") && m.contains("changed")),
        "{err:#}"
    );
    assert_eq!(read(&dir, "core/src/lib.rs"), modified);
}

#[test]
fn plan_rolls_back_when_post_edit_check_fails() {
    let dir = workspace();
    let cargo = fake_cargo(&dir, true);
    let before = read(&dir, "core/src/lib.rs");
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let plan_path = dir.path().join("plan.json");
    fs::write(&plan_path, &stdout).expect("write plan");

    let (code, stdout, _) = fix(
        &dir,
        &[
            "--plan",
            plan_path.to_str().expect("UTF-8"),
            "--format",
            "json",
            "--quiet",
        ],
        Some(&cargo),
    );
    assert_eq!(code, 2, "{stdout}");
    assert_eq!(read(&dir, "core/src/lib.rs"), before);
}

#[test]
fn empty_plan_exits_zero_and_writes_nothing() {
    let dir = clean_workspace();
    let cargo = fake_cargo(&dir, false);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let plan_path = dir.path().join("empty.json");
    fs::write(&plan_path, &stdout).expect("write empty plan");

    let (code, stdout, stderr) = fix(
        &dir,
        &[
            "--plan",
            plan_path.to_str().expect("UTF-8"),
            "--format",
            "json",
            "--quiet",
        ],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let applied = parse_json(&stdout);
    assert_eq!(applied["total_fixed"], 0);
    assert_eq!(applied["fixes"], serde_json::json!([]));
}

#[test]
fn plan_rejects_conflicting_flags() {
    let dir = clean_workspace();
    let plan_path = dir.path().join("plan.json");
    fs::write(&plan_path, "{}").expect("write placeholder");
    let plan_arg = plan_path.to_str().expect("UTF-8");

    for args in [
        vec!["--plan", plan_arg, "--dry-run"],
        vec!["--plan", plan_arg, "--only-rules", "deps"],
        vec!["--plan", plan_arg, "--skip-rules", "visibility"],
        vec!["--plan", plan_arg, "--package", "clean"],
    ] {
        let (code, _, _) = fix(&dir, &args, None);
        assert_eq!(code, 2, "expected exit 2 for {args:?}");
    }
}

#[test]
fn plan_enforces_locked_and_frozen_when_lockfile_is_missing() {
    let dir = workspace();
    let cargo = fake_cargo(&dir, false);
    let before = read(&dir, "core/src/lib.rs");
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--offline", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let plan_path = dir.path().join("plan.json");
    fs::write(&plan_path, &stdout).expect("write plan");
    let _ = fs::remove_file(dir.path().join("Cargo.lock"));

    let plan_arg = plan_path.to_str().expect("UTF-8");
    for flag in ["--locked", "--frozen"] {
        let (code, stdout, _) = fix(
            &dir,
            &["--plan", plan_arg, flag, "--format", "json", "--quiet"],
            Some(&cargo),
        );
        assert_eq!(code, 2, "{flag} must reject missing Cargo.lock: {stdout}");
        assert_eq!(read(&dir, "core/src/lib.rs"), before);
    }
}
