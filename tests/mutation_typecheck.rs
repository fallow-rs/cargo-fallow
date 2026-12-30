//! Black-box tests of `mutation --typecheck`: a run compiles a mutant alone.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

#[path = "support/mutation_demo.rs"]
mod demo;
#[path = "support/memory_guard.rs"]
mod memory_guard;
use demo::{MANIFEST, fixture, json, mutation};
use memory_guard::guard_flags;

/// `count` compiles in the schema without its first arm, because the original arm
/// is still in the build. Alone, the change leaves `Vec<_>` with no element type.
const TYPES: &str = r"pub fn count(k: u8) -> usize {
    let mut v = Vec::new();
    match k {
        1 => v.push(1u8),
        _ => {}
    }
    v.len()
}

pub fn double(k: u8) -> u8 {
    k + k
}

pub fn times_one(k: u8) -> u8 {
    k * 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn runs() {
        let _ = super::count(1);
        assert_eq!(super::double(1), 2);
        assert_eq!(super::times_one(3), 3);
    }
}
";

/// The status of the mutant that deletes the arm of `count`, and the report.
fn typechecked(flag: &[&str]) -> (Value, Value) {
    let dir = fixture(TYPES);
    let args = [
        &["--no-cache", "--no-findings-gate", "-j", "1"],
        guard_flags(flag),
        flag,
    ]
    .concat();
    let report = json(dir.path(), &args);
    (deleted_arm(&report), report)
}

fn deleted_arm(report: &Value) -> Value {
    let mut rows = report["mutants"].as_array().expect("the mutants").iter();
    rows.find(|row| row["operator"] == "deleted-match-arm")
        .expect("the deleted arm")
        .clone()
}

/// The arm gives `Vec` its type in a build with debug assertions only, and the test
/// profile has none.
#[test]
fn a_type_check_uses_the_test_profile() {
    let types = TYPES.replace(
        "Vec::new();\n",
        "Vec::new();\n    #[cfg(not(debug_assertions))]\n    let _: &Vec<u8> = &v;\n",
    );
    let dir = fixture(&types);
    let manifest = format!("{MANIFEST}[profile.test]\ndebug-assertions = false\n");
    fs::write(dir.path().join("Cargo.toml"), manifest).expect("write the manifest");
    let flags = ["--no-cache", "--no-findings-gate", "-j", "1", "--typecheck"];
    let report = json(dir.path(), &[&flags, guard_flags(&flags)].concat());
    assert_eq!(deleted_arm(&report)["status"], "survived", "{report}");
}

/// Only the build of the tests has a type for `Vec`, so the library that a user builds
/// does not compile without the arm.
#[test]
fn a_type_check_builds_the_library_without_its_tests() {
    let types = TYPES.replace(
        "Vec::new();\n",
        "Vec::new();\n    #[cfg(test)]\n    let _: &Vec<u8> = &v;\n",
    );
    let dir = fixture(&types);
    let flags = ["--no-cache", "--no-findings-gate", "-j", "1", "--typecheck"];
    let report = json(dir.path(), &[&flags, guard_flags(&flags)].concat());
    assert_eq!(deleted_arm(&report)["status"], "compile_error", "{report}");
}

/// A package with the feature `extra`, and a member that turns it on and runs `count`.
fn featured(lib: &str) -> TempDir {
    let dir = fixture(lib);
    let root = dir.path();
    let manifest = MANIFEST.replace(
        "[workspace]\n",
        "[features]\nextra = []\n\n[workspace]\nmembers = [\"user\"]\n",
    );
    fs::write(root.join("Cargo.toml"), manifest).expect("write the manifest");
    fs::create_dir_all(root.join("user/src")).expect("create a member");
    fs::write(
        root.join("user/Cargo.toml"),
        "[package]\nname = \"user\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\ndemo = { path = \"..\", features = [\"extra\"] }\n",
    )
    .expect("write a manifest");
    fs::write(
        root.join("user/src/lib.rs"),
        "#[test]\nfn runs() {\n    let _ = demo::count(1);\n}\n",
    )
    .expect("write a member");
    dir
}

fn workspace_run(root: &Path, extra: &[&str]) -> Value {
    let flags = [
        "--no-findings-gate",
        "--no-doctests",
        "-j",
        "1",
        "--test-workspace",
        "--package",
        "demo",
    ];
    json(root, &[&flags, guard_flags(&flags), extra].concat())
}

/// The first source has `count` only with the feature. The second source gives `Vec` its
/// type only with the feature, so the package alone does not compile without the arm.
#[test]
fn a_type_check_judges_the_package_and_the_workspace() {
    let gated = TYPES
        .replace("pub fn count", "#[cfg(feature = \"extra\")]\npub fn count")
        .replace("let _ = super::count(1);", "");
    let typed = TYPES.replace(
        "Vec::new();\n",
        "Vec::new();\n    #[cfg(feature = \"extra\")]\n    let _: &Vec<u8> = &v;\n",
    );
    for (name, lib) in [("gated", gated), ("typed", typed)] {
        for mode in ["--typecheck", "--typecheck=all"] {
            let dir = featured(&lib);
            let report = workspace_run(dir.path(), &["--no-cache", mode]);
            assert_eq!(
                deleted_arm(&report)["status"],
                "compile_error",
                "{name} {mode}: {report}"
            );
            assert_eq!(report["typecheck"]["completed"], true, "{name} {mode}");
        }
    }
}

/// The check of the workspace finds the error before a test, and the journal keeps it.
#[test]
fn a_resumed_run_keeps_a_type_error_of_the_workspace() {
    let gated = TYPES
        .replace("pub fn count", "#[cfg(feature = \"extra\")]\npub fn count")
        .replace("let _ = super::count(1);", "");
    let dir = featured(&gated);
    let list = json(dir.path(), &["--list", "--package", "demo"]);
    let last = list["mutants"].as_array().expect("the plan").len() - 1;
    let cap = last.to_string();
    let report = workspace_run(dir.path(), &["--typecheck=all", "--max-mutants", &cap]);
    assert_eq!(deleted_arm(&report)["status"], "compile_error", "{report}");
    let report = workspace_run(dir.path(), &["--typecheck=all", "--time-budget", "0"]);
    assert_eq!(deleted_arm(&report)["status"], "compile_error", "{report}");
}

/// A run that stops keeps the journal, and the next run reads it.
#[test]
fn a_resumed_run_keeps_the_result_of_the_type_check() {
    let dir = fixture(TYPES);
    let args = |extra: &[&'static str]| {
        let flags = [
            "--no-findings-gate",
            "--no-doctests",
            "-j",
            "1",
            "--typecheck",
        ];
        [&flags, guard_flags(&flags), extra].concat()
    };
    let list = json(dir.path(), &["--list"]);
    let last = list["mutants"].as_array().expect("the plan").len() - 1;
    let cap = last.to_string();
    let mut capped: Vec<&str> = args(&[]);
    capped.extend(["--max-mutants", &cap]);
    let report = json(dir.path(), &capped);
    assert_eq!(deleted_arm(&report)["status"], "compile_error", "{report}");
    let report = json(dir.path(), &args(&["--time-budget", "0"]));
    assert_eq!(deleted_arm(&report)["status"], "compile_error", "{report}");
    assert_eq!(report["typecheck"]["completed"], false, "{report}");
    assert_eq!(report["typecheck"]["compile_errors"], 1, "{report}");
}

#[test]
fn a_type_check_removes_a_survivor_that_does_not_compile_alone() {
    let (row, report) = typechecked(&[]);
    assert_eq!(row["status"], "survived", "{row}");
    assert!(report.get("typecheck").is_none());
    // The mutant of `times_one` cannot change a result, so no run has it.
    assert_eq!(report["gaps"]["equivalent"], 1);
    assert!(report.get("skipped").is_none());

    let (row, report) = typechecked(&["--typecheck"]);
    assert_eq!(row["status"], "compile_error", "{row}");
    assert_eq!(report["typecheck"]["mode"], "survivors");
    assert_eq!(report["typecheck"]["completed"], true);
    assert_eq!(report["typecheck"]["compile_errors"], 1);
    assert_eq!(report["typecheck"]["compile_errors_before_tests"], 0);
}

#[test]
fn a_type_check_of_all_mutants_runs_no_test_of_a_mutant_that_does_not_compile() {
    let (row, report) = typechecked(&["--typecheck=all", "--kill-matrix"]);
    assert_eq!(row["status"], "compile_error", "{row}");
    assert_eq!(row["tests_run"], 0);
    assert_eq!(report["typecheck"]["compile_errors_before_tests"], 1);
    assert!(report["typecheck"]["checked"].as_u64() > Some(1));
    assert_eq!(report["kill_matrix"]["status"], "complete", "{report}");
}

#[test]
fn a_type_check_needs_a_run() {
    let dir = fixture(TYPES);
    for mode in [&["--list"][..], &["--no-run"], &["--from-report", "r.json"]] {
        let args = [&["--typecheck"], mode].concat();
        assert_eq!(mutation(dir.path(), &args).0, Some(2), "{mode:?}");
    }
}
