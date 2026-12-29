//! Black-box tests of the `fix` command for the `visibility` findings.
//!
//! A fake `cargo` runs the real `cargo metadata` and gives a fixed result for
//! `cargo check`, so most tests compile nothing. One test runs the real check.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// Writes a workspace with the library `core` and the binary `app`, which
/// uses `core`.
fn workspace(core: &str, app: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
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
    write(dir.path(), "core/src/lib.rs", core);
    write(
        dir.path(),
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[dependencies]\ncore-lib = { path = \"../core\" }\n",
    );
    write(dir.path(), "app/src/main.rs", app);
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a file path has a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn read(dir: &TempDir, path: &str) -> String {
    fs::read_to_string(dir.path().join(path)).expect("read a file")
}

/// A fake cargo: `check` exits with `check_code`, each other command runs the
/// real cargo. Returns the path of the script.
#[cfg(unix)]
fn fake_cargo(dir: &TempDir, check_code: i32) -> String {
    use std::os::unix::fs::PermissionsExt as _;

    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  if [ {check_code} -ne 0 ]; then echo 'error[E0603]: function `f` is private' >&2; fi\n  exit {check_code}\nfi\nexec '{real}' \"$@\"\n"
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    script.to_str().expect("the path is UTF-8").to_owned()
}

fn fix(dir: &TempDir, args: &[&str], cargo: Option<&str>) -> (i32, String, String) {
    let mut command = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    command.current_dir(dir.path()).arg("fix").args(args);
    if let Some(cargo) = cargo {
        command.env("CARGO", cargo);
    }
    let output = command.output().expect("run the binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|err| panic!("stdout is JSON ({err}): {text}"))
}

/// A library with one item that only its own crate uses, behind a raw string
/// with wide text on the same line.
const CORE: &str =
    "pub fn used() { helper(); }\nconst S: &str = r#\"é \"#; pub fn helper() { let _ = S; }\n";
const APP: &str = "fn main() { core_lib::used(); }\n";

#[cfg(unix)]
#[test]
fn a_published_library_keeps_its_public_items() {
    let dir = workspace(CORE, APP);
    let manifest = read(&dir, "core/Cargo.toml").replace("publish = false\n", "");
    write(dir.path(), "core/Cargo.toml", &manifest);
    let cargo = fake_cargo(&dir, 0);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let report = json(&stdout);
    assert_eq!(report["fixes"], serde_json::json!([]), "{report}");
}

#[cfg(unix)]
#[test]
fn dry_run_lists_the_keyword_edit_and_changes_nothing() {
    let dir = workspace(CORE, APP);
    let cargo = fake_cargo(&dir, 0);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(read(&dir, "core/src/lib.rs"), CORE);
    let report = json(&stdout);
    let fix = &report["fixes"][0];
    assert_eq!(fix["type"], "change-visibility", "{report}");
    assert_eq!(fix["item"], "helper");
    assert_eq!(fix["from"], "pub");
    assert_eq!(fix["to"], "pub(crate)");
    assert_eq!(fix["applied"], false);
}

#[cfg(unix)]
#[test]
fn yes_narrows_the_keyword_at_its_character_column() {
    let dir = workspace(CORE, APP);
    let cargo = fake_cargo(&dir, 0);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(json(&stdout)["total_fixed"], 1, "{stdout}");
    assert_eq!(
        read(&dir, "core/src/lib.rs"),
        "pub fn used() { helper(); }\nconst S: &str = r#\"é \"#; pub(crate) fn helper() { let _ = S; }\n"
    );
}

#[cfg(unix)]
#[test]
fn failed_check_after_the_edit_writes_back_each_file() {
    let dir = workspace(CORE, APP);
    // The check before the edits passes and the check after them fails: the
    // script counts its `check` calls in a file.
    use std::os::unix::fs::PermissionsExt as _;
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let counter = dir.path().join("checks");
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  if [ -f '{c}' ]; then echo 'error: could not compile' >&2; exit 101; fi\n  touch '{c}'; exit 0\nfi\nexec '{real}' \"$@\"\n",
            c = counter.display()
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let script = script.to_str().expect("the path is UTF-8").to_owned();
    let (code, stdout, _) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 2, "{stdout}");
    let error = json(&stdout);
    assert_eq!(error["code"], "CARGO_FALLOW_FIX_FAILED", "{error}");
    let message = error["message"].as_str().unwrap_or_default();
    assert!(message.contains("could not compile"), "{message}");
    assert_eq!(read(&dir, "core/src/lib.rs"), CORE);
}

#[cfg(unix)]
#[test]
fn workspace_that_does_not_build_before_the_edits_changes_nothing() {
    let dir = workspace(CORE, APP);
    let cargo = fake_cargo(&dir, 101);
    let (code, stdout, _) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 2, "{stdout}");
    let error = json(&stdout);
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("before the edits")),
        "{error}"
    );
    // The help names a way forward, not only the state.
    assert!(
        error["help"]
            .as_str()
            .is_some_and(|help| help.contains("--dry-run")),
        "{error}"
    );
    assert_eq!(read(&dir, "core/src/lib.rs"), CORE);
}

#[test]
fn real_check_passes_after_a_re_export_and_its_target_change() {
    // `inner::f` has a `pub use` that only the crate uses. The analysis
    // reports the re-export and holds the target, so the edits compile.
    let core =
        "mod inner {\n    pub fn f() {}\n}\npub use inner::f;\npub fn used() {\n    f();\n}\n";
    let dir = workspace(core, APP);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet", "--offline"],
        None,
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    let report = json(&stdout);
    assert!(
        report["total_fixed"]
            .as_u64()
            .is_some_and(|count| count >= 1),
        "{report}"
    );
    let after = read(&dir, "core/src/lib.rs");
    assert!(after.contains("pub(crate) use inner::f;"), "{after}");
}

#[cfg(unix)]
#[test]
fn relative_manifest_path_reaches_the_check_from_the_current_folder() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("create a temporary directory");
    let inner = workspace(CORE, APP);
    let sub = dir.path().join("sub");
    fs::rename(inner.path(), &sub).expect("move the workspace");
    // A fake check that fails when its `--manifest-path` names no file.
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  while [ $# -gt 0 ]; do\n    if [ \"$1\" = --manifest-path ]; then shift; [ -f \"$1\" ] || {{ echo \"error: no manifest $1\" >&2; exit 101; }}; fi\n    shift\n  done\n  exit 0\nfi\nexec '{real}' \"$@\"\n"
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .env("CARGO", &script)
        .args([
            "fix",
            "--yes",
            "--format",
            "json",
            "--quiet",
            "--manifest-path",
            "sub/Cargo.toml",
        ])
        .output()
        .expect("run the binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(json(&stdout)["total_fixed"], 1, "{stdout}");
}

#[cfg(unix)]
#[test]
fn edit_that_the_compiler_names_is_left_out_and_the_rest_stays() {
    use std::os::unix::fs::PermissionsExt as _;

    let core = "pub fn used() { helper(); other(); }\npub fn helper() {}\npub fn other() {}\n";
    let dir = workspace(core, APP);
    // The check fails while `helper` is `pub(crate)`, and names it.
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let lib = dir.path().join("core/src/lib.rs");
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  if grep -q 'pub(crate) fn helper' '{lib}'; then echo 'core/src/lib.rs:2:1: error[E0446]: crate-private type `helper` in public interface' >&2; exit 101; fi\n  exit 0\nfi\nexec '{real}' \"$@\"\n",
            lib = lib.display()
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let script = script.to_str().expect("the path is UTF-8").to_owned();
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    let report = json(&stdout);
    assert_eq!(report["total_fixed"], 1, "{report}");
    assert_eq!(
        read(&dir, "core/src/lib.rs"),
        "pub fn used() { helper(); other(); }\npub fn helper() {}\npub(crate) fn other() {}\n"
    );
}

/// The items of the dry run, by `fix` with the extra root manifest text and
/// the arguments.
fn planned_items(root_extra: &str, args: &[&str]) -> Vec<String> {
    let dir = workspace(CORE, APP);
    let manifest = read(&dir, "Cargo.toml");
    write(dir.path(), "Cargo.toml", &format!("{manifest}{root_extra}"));
    let mut all = vec!["--dry-run", "--format", "json", "--quiet"];
    all.extend_from_slice(args);
    let (code, stdout, stderr) = fix(&dir, &all, None);
    assert_eq!(code, 0, "{stderr}");
    json(&stdout)["fixes"]
        .as_array()
        .expect("fixes is an array")
        .iter()
        .filter_map(|fix| fix["item"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_visibility_rule_at_off_gets_no_edit_and_warn_or_error_keep_it() {
    let rules = |level: &str| {
        format!("\n[workspace.metadata.fallow.rules]\nunnecessary_public = \"{level}\"\n")
    };
    assert_eq!(planned_items("", &[]), ["helper"]);
    assert_eq!(planned_items(&rules("off"), &[]), Vec::<String>::new());
    assert_eq!(planned_items(&rules("warn"), &[]), ["helper"]);
    assert_eq!(planned_items(&rules("error"), &[]), ["helper"]);
}

#[test]
fn package_keeps_only_the_visibility_edits_of_the_named_member() {
    assert_eq!(planned_items("", &["--package", "core-lib"]), ["helper"]);
    assert_eq!(planned_items("", &["-p", "app"]), Vec::<String>::new());
}

#[test]
fn a_suppression_comment_keeps_its_item_out_of_the_edits() {
    let dir = workspace(
        "pub fn used() { helper(); }\n// fallow-ignore-next-line visibility\npub fn helper() {}\n",
        APP,
    );
    let (code, stdout, stderr) = fix(&dir, &["--dry-run", "--format", "json", "--quiet"], None);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(json(&stdout)["fixes"], Value::Array(Vec::new()));
}

#[test]
fn a_configured_baseline_that_is_missing_does_not_stop_fix() {
    let items = planned_items(
        "\n[workspace.metadata.fallow]\nbaseline = \"missing.json\"\n",
        &[],
    );
    assert_eq!(items, ["helper"]);
}

/// A fake cargo whose `check` passes, and prints a JSON warning for each
/// `(pattern, lint, message, line)` when the library file holds the pattern.
/// The primary span of the warning is at the line.
#[cfg(unix)]
fn warning_cargo(dir: &TempDir, warnings: &[(&str, &str, &str, u32)]) -> String {
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let lib = dir.path().join("core/src/lib.rs");
    let mut body = String::new();
    for (pattern, lint, message, line) in warnings {
        let _ = writeln!(
            body,
            "  if grep -q '{pattern}' '{lib}'; then echo '{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"warning\",\"message\":\"{message}\",\"code\":{{\"code\":\"{lint}\"}},\"spans\":[{{\"file_name\":\"core/src/lib.rs\",\"line_start\":{line},\"line_end\":{line},\"column_start\":1,\"is_primary\":true}}]}}}}'; fi",
            lib = lib.display()
        );
    }
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ] || [ \"$2\" = check ]; then\n{body}  exit 0\nfi\nexec '{real}' \"$@\"\n"
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    script.to_str().expect("the path is UTF-8").to_owned()
}

/// The `skip_reason` of the edit of each item, in report order.
#[cfg(unix)]
fn skip_reasons(report: &Value) -> Vec<(String, String)> {
    report["fixes"]
        .as_array()
        .expect("fixes is an array")
        .iter()
        .map(|fix| {
            (
                fix["item"].as_str().unwrap_or_default().to_owned(),
                fix["skip_reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// An edit that adds a compiler warning is left out, the same as an edit
/// that adds an error. A new `dead_code` warning counts too: a narrowed item
/// that the compiler reports as dead breaks a `-D warnings` build.
#[cfg(unix)]
#[test]
fn edit_that_adds_a_warning_or_dead_code_is_left_out_with_its_reason() {
    let core = "pub fn used() { helper(); other(); third(); }\npub fn helper() {}\npub fn other() {}\npub fn third() {}\n";
    let dir = workspace(core, APP);
    let script = warning_cargo(
        &dir,
        &[
            (
                "pub(crate) fn helper",
                "private_interfaces",
                "type `Data` is more private than the item `helper`",
                2,
            ),
            (
                "pub(crate) fn other",
                "dead_code",
                "function `other` is never used",
                3,
            ),
        ],
    );
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    let report = json(&stdout);
    assert_eq!(report["total_fixed"], 1, "{report}");
    assert_eq!(
        read(&dir, "core/src/lib.rs"),
        "pub fn used() { helper(); other(); third(); }\npub fn helper() {}\npub fn other() {}\n\
         pub(crate) fn third() {}\n"
    );
    assert_eq!(
        skip_reasons(&report),
        [
            ("helper".to_owned(), "compiler_warning".to_owned()),
            ("other".to_owned(), "compiler_warning".to_owned()),
            ("third".to_owned(), String::new()),
        ],
        "{report}"
    );
    let diagnostic = report["fixes"][1]["diagnostic"]
        .as_str()
        .unwrap_or_default();
    assert!(diagnostic.contains("is never used"), "{report}");
}

/// A warning that names no item, for example "multiple fields are never
/// read", leaves out the edit at a line of its spans.
#[cfg(unix)]
#[test]
fn a_warning_without_a_name_leaves_out_the_edit_at_its_span() {
    let core = "pub fn used() { helper(); other(); }\npub fn helper() {}\npub fn other() {}\n";
    let dir = workspace(core, APP);
    let script = warning_cargo(
        &dir,
        &[(
            "pub(crate) fn helper",
            "dead_code",
            "multiple fields are never read",
            2,
        )],
    );
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    assert_eq!(json(&stdout)["total_fixed"], 1, "{stdout}");
    assert_eq!(
        read(&dir, "core/src/lib.rs"),
        "pub fn used() { helper(); other(); }\npub fn helper() {}\npub(crate) fn other() {}\n"
    );
}

/// When each edit adds a warning, `fix` leaves out each edit and exits 0
/// with no applied edit, so one bad edit does not stop the run.
#[cfg(unix)]
#[test]
fn a_run_that_leaves_out_each_edit_exits_0_and_changes_nothing() {
    let dir = workspace(CORE, APP);
    let script = warning_cargo(
        &dir,
        &[(
            "pub(crate) fn helper",
            "unused_imports",
            "unused import: `scripts::helper`",
            2,
        )],
    );
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    let report = json(&stdout);
    assert_eq!(report["total_fixed"], 0, "{report}");
    assert_eq!(report["fixes"][0]["skip_reason"], "compiler_warning");
    assert_eq!(read(&dir, "core/src/lib.rs"), CORE);
}

/// A warning that names no edit and has no span at an edit leaves out the
/// edits of its file. The other files keep their edits.
#[cfg(unix)]
#[test]
fn a_warning_that_matches_no_edit_leaves_out_the_edits_of_its_file() {
    let core = "pub fn used() { helper(); }\npub fn helper() {}\n";
    let dir = workspace(core, APP);
    let script = warning_cargo(
        &dir,
        &[("pub(crate) fn helper", "unused_mut", "something changed", 9)],
    );
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    assert_eq!(json(&stdout)["total_fixed"], 0, "{stdout}");
    assert_eq!(read(&dir, "core/src/lib.rs"), core);
}

/// An item that only tests use and a `dead-public` item get no edit: a
/// smaller keyword makes the compiler report them as dead code. A name in a
/// `pub use` group gets no edit, because the keyword applies to each name of
/// the group. Their actions stay for a person, and they count in `skipped`.
#[cfg(unix)]
#[test]
fn a_finding_that_fix_leaves_for_a_person_is_not_auto_fixable_and_counts_as_skipped() {
    let core = "pub fn used() { helper(); one(); two(); three(); }\n\
                pub fn helper() {}\npub fn dead() {}\npub fn probe() {}\n\
                mod inner { pub fn one() {} pub fn two() {} pub fn three() {} }\n\
                pub use inner::/* a; b */{one, two};\npub use inner::three;\n\
                #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        super::probe();\n    }\n}\n";
    let dir = workspace(core, APP);
    let cargo = fake_cargo(&dir, 0);
    let (code, stdout, stderr) = fix(
        &dir,
        &["--dry-run", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr}");
    let report = json(&stdout);
    let items: Vec<&str> = report["fixes"]
        .as_array()
        .expect("fixes is an array")
        .iter()
        .filter_map(|fix| fix["item"].as_str())
        .collect();
    assert_eq!(items, ["helper", "three"], "{report}");
    assert_eq!(report["skipped"], 4, "{report}");
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir.path())
        .args([
            "dead-code",
            "--only-rules",
            "visibility",
            "--report-only",
            "--format",
            "json",
            "--quiet",
        ])
        .output()
        .expect("run the binary");
    let visibility =
        json(&String::from_utf8_lossy(&output.stdout))["sections"]["visibility"].clone();
    let finding = |item: &str| -> Value {
        visibility["findings"]
            .as_array()
            .expect("findings is an array")
            .iter()
            .find(|finding| finding["item"] == item)
            .cloned()
            .unwrap_or_else(|| panic!("no finding for {item}: {visibility}"))
    };
    let dead = finding("dead");
    assert_eq!(dead["kind"], "dead-public", "{dead}");
    assert_eq!(dead["actions"][0]["type"], "change-visibility", "{dead}");
    assert_eq!(dead["actions"][1]["type"], "remove-item", "{dead}");
    let probe = finding("probe");
    assert_eq!(probe["test_only"], true, "{probe}");
    for finding in [dead, probe, finding("one"), finding("two")] {
        let actions = finding["actions"].as_array().expect("actions is an array");
        assert!(!actions.is_empty(), "{finding}");
        assert!(
            actions.iter().all(|action| action["auto_fixable"] == false),
            "{finding}"
        );
    }
    for item in ["helper", "three"] {
        let finding = finding(item);
        assert_eq!(finding["actions"][0]["auto_fixable"], true, "{finding}");
    }
}

/// A warning that the workspace has before the edits is no new warning.
#[cfg(unix)]
#[test]
fn a_warning_from_before_the_edits_keeps_each_edit() {
    let dir = workspace(CORE, APP);
    let script = warning_cargo(
        &dir,
        &[(
            "used",
            "unused_mut",
            "variable does not need to be mutable",
            1,
        )],
    );
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    assert_eq!(json(&stdout)["total_fixed"], 1, "{stdout}");
}

/// When `rustfmt` formatted a file before the edits, `fix` formats it again,
/// so a signature that a shorter keyword lets fit on one line passes
/// `cargo fmt --check`.
#[test]
fn a_formatted_file_stays_formatted_after_the_edits() {
    let has_rustfmt = std::process::Command::new("rustfmt")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !has_rustfmt {
        return;
    }
    let core = "pub fn used() {\n    helper_with_a_long_name_here(1, 2);\n}\n\n\
                pub(crate) fn helper_with_a_long_name_here(\n    first_argument_value: u8,\n\
                \x20   second_argument_value: u8,\n) -> u16 {\n\
                \x20   u16::from(first_argument_value) + u16::from(second_argument_value)\n}\n";
    let dir = workspace(core, APP);
    let formatted = std::process::Command::new("rustfmt")
        .args(["--edition", "2024", "--check"])
        .arg(dir.path().join("core/src/lib.rs"))
        .status()
        .expect("run rustfmt");
    assert!(formatted.success(), "the fixture is formatted");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&cargo),
    );
    assert_eq!(code, 0, "{stderr} {stdout}");
    let after = std::process::Command::new("rustfmt")
        .args(["--edition", "2024", "--check"])
        .arg(dir.path().join("core/src/lib.rs"))
        .status()
        .expect("run rustfmt");
    assert!(after.success(), "{}", read(&dir, "core/src/lib.rs"));
}

/// When `fix` cannot write back the old bytes of a file after a failed
/// check, it stops with exit 2 and names the file. It does not start a new
/// round from the edited bytes.
#[cfg(unix)]
#[test]
fn a_failed_write_back_stops_the_run() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = workspace(CORE, APP);
    let real = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let src = dir.path().join("core/src");
    let lib = src.join("lib.rs");
    let script = dir.path().join("fake-cargo");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = check ]; then\n  if grep -q 'pub(crate) fn helper' '{lib}'; then chmod 555 '{src}'; echo '{{\"reason\":\"compiler-message\",\"message\":{{\"level\":\"warning\",\"message\":\"function `helper` is never used\",\"code\":{{\"code\":\"dead_code\"}},\"spans\":[{{\"file_name\":\"core/src/lib.rs\",\"line_start\":2,\"column_start\":1,\"is_primary\":true}}]}}}}'; fi\n  exit 0\nfi\nexec '{real}' \"$@\"\n",
            lib = lib.display(),
            src = src.display()
        ),
    )
    .expect("write the script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let script = script.to_str().expect("the path is UTF-8").to_owned();
    let (code, stdout, stderr) = fix(
        &dir,
        &["--yes", "--format", "json", "--quiet"],
        Some(&script),
    );
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).expect("make the folder writable");
    assert_eq!(code, 2, "{stderr} {stdout}");
    let error = json(&stdout);
    assert!(
        error["help"]
            .as_str()
            .is_some_and(|help| help.contains("cannot write back")),
        "{error}"
    );
}

/// A `#[cfg(test)]` helper that only its own module uses becomes private, and
/// the workspace still builds with its tests.
#[test]
fn a_test_helper_in_a_private_module_becomes_private() {
    let core = "mod protocol;\npub fn used() { protocol::send(); }\n";
    let dir = workspace(core, APP);
    write(
        dir.path(),
        "core/src/protocol.rs",
        "pub fn send() {}\n#[cfg(test)]\npub fn local() {}\n\
         #[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        super::local();\n    }\n}\n",
    );
    let (code, stdout, stderr) = fix(&dir, &["--yes", "--format", "json", "--quiet"], None);
    assert_eq!(code, 0, "{stderr} {stdout}");
    assert!(
        read(&dir, "core/src/protocol.rs").contains("#[cfg(test)]\nfn local() {}"),
        "{stdout}"
    );
}

#[test]
fn a_visibility_run_that_builds_only_without_all_features_has_no_guard_warning() {
    let core = format!("{CORE}#[cfg(feature = \"x\")]\npub fn broken() -> u8 {{ \"x\" }}\n");
    let dir = workspace(&core, APP);
    write(
        dir.path(),
        "core/Cargo.toml",
        "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[features]\nx = []\n\n[lib]\nname = \"core_lib\"\n",
    );
    let (code, stdout, stderr) = fix(&dir, &["--yes", "--format", "json"], None);
    assert_eq!(code, 0, "{stderr}\n{stdout}");
    assert_eq!(json(&stdout)["total_fixed"], 1, "{stdout}");
    assert!(
        !stderr.contains("guarded dependency edits"),
        "a run without a guarded edit warns about them: {stderr}"
    );
}
