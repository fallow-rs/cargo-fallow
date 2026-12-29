//! Black-box integration tests for `cargo fallow doctor`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use assert_cmd::Command;
use serde_json::Value;

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

fn git(dir: &Path, args: &[&str]) {
    let output = StdCommand::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    );
    write(
        root,
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "app/src/main.rs", "fn main() {}\n");
    git(root, &["init", "-q"]);
    dir
}

fn run(dir: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .expect("run cargo-fallow");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run_json(dir: &Path, args: &[&str]) -> (i32, Value) {
    let (code, stdout, stderr) = run(dir, args);
    let json = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("not JSON ({err}): stdout={stdout:?} stderr={stderr:?}"));
    (code, json)
}

#[test]
fn clean_workspace_is_healthy() {
    let dir = workspace();
    let (code, report) = run_json(dir.path(), &["doctor", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["kind"], "doctor");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["healthy"], true);
    assert_eq!(report["warnings"].as_array().expect("warnings").len(), 0);

    let (code, human, stderr) = run(dir.path(), &["doctor", "--quiet"]);
    assert_eq!(code, 0, "{human}");
    assert!(stderr.is_empty(), "{stderr}");
    assert!(human.contains("healthy"), "{human}");
}

fn write_sequential_fixtures(root: &Path) {
    // 1. GitHub Actions workflow: one job with sequential `run:` + action steps.
    write(
        root,
        ".github/workflows/ci.yml",
        "\
name: CI
on: [push]
jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - run: |
          cargo fallow deps --fail-on-issues
          cargo fallow visibility --fail-on-issues
          cargo fallow dupes --fail-on-issues
  action-seq:
    runs-on: ubuntu-latest
    steps:
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: check
          args: --only deps
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: check
          args: --only files
",
    );

    // 2. Shell script under scripts/.
    write(
        root,
        "scripts/check.sh",
        "#!/bin/sh\nset -e\ncargo fallow deps && cargo fallow files\n",
    );

    // 3. Makefile target.
    write(
        root,
        "Makefile",
        "quality:\n\tcargo fallow boundaries\n\tcargo fallow complexity\n",
    );

    // 4. justfile recipe.
    write(
        root,
        "justfile",
        "quality:\n    cargo fallow check --only deps\n    cargo fallow check --only size\n",
    );

    // 5. hk.pkl hook.
    write(
        root,
        "hk.pkl",
        r#"hooks {
  ["pre-commit"] {
    steps {
      ["a"] { check = "cargo fallow deps" }
      ["b"] { check = "cargo fallow files" }
    }
  }
}
"#,
    );

    // 6. Git hook.
    write(
        root,
        ".git/hooks/pre-commit",
        "#!/bin/sh\ncargo-fallow fallow deps\ncargo-fallow fallow visibility\n",
    );
}

#[test]
fn warns_on_sequential_invocations_across_ci_scripts_and_hooks() {
    let dir = workspace();
    let root = dir.path();
    write_sequential_fixtures(root);

    // Default exit code is 0 even with warnings.
    let (code, report) = run_json(root, &["doctor", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["healthy"], false, "{report:#}");

    let warnings = report["warnings"].as_array().expect("warnings");
    let paths: Vec<(&str, Option<&str>)> = warnings
        .iter()
        .map(|w| (w["path"].as_str().expect("path"), w["scope"].as_str()))
        .collect();

    assert!(
        paths.contains(&(".github/workflows/ci.yml", Some("job: lint"))),
        "{paths:?}"
    );
    assert!(
        paths.contains(&(".github/workflows/ci.yml", Some("job: action-seq"))),
        "{paths:?}"
    );
    assert!(paths.contains(&("scripts/check.sh", None)), "{paths:?}");
    assert!(
        paths.contains(&("Makefile", Some("target: quality"))),
        "{paths:?}"
    );
    assert!(
        paths.contains(&("justfile", Some("recipe: quality"))),
        "{paths:?}"
    );
    assert!(
        paths.contains(&("hk.pkl", Some("hook: pre-commit"))),
        "{paths:?}"
    );
    assert!(
        paths.contains(&(".git/hooks/pre-commit", None)),
        "{paths:?}"
    );

    // `--fail-on-warnings` exits 1 when warnings exist.
    let (code, _) = run_json(
        root,
        &[
            "doctor",
            "--fail-on-warnings",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 1);
}

#[test]
fn negative_controls_do_not_produce_false_positives() {
    let dir = workspace();
    let root = dir.path();

    // Separate jobs each running a single-pass check.
    write(
        root,
        ".github/workflows/ci.yml",
        "\
name: CI
on: [push, pull_request]
jobs:
  pr-gate:
    runs-on: ubuntu-latest
    steps:
      - run: cargo fallow check --changed-since origin/main --fail-on-issues
  full-gate:
    runs-on: ubuntu-latest
    steps:
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: check
  non-mergeable:
    runs-on: ubuntu-latest
    steps:
      - run: |
          # cargo fallow deps
          # cargo fallow visibility
          cargo fallow check --fail-on-issues
          cargo fallow explain unused-dependency
          cargo fallow fix --dry-run
          cargo fallow hooks status
          cargo fallow mutants --in-diff origin/main
          cargo fallow tests select
          cargo fallow visibility --precise
          cargo fallow deps --trace serde
          echo \"cargo fallow deps && cargo fallow files\"
",
    );

    // Markdown and comments in scripts/ should not trigger warnings.
    write(
        root,
        "scripts/notes.md",
        "Run `cargo fallow deps` then `cargo fallow visibility`.\n",
    );
    write(
        root,
        "scripts/single.sh",
        "#!/bin/sh\n# cargo fallow deps\n# cargo fallow files\ncargo fallow check --fail-on-issues\n",
    );

    // hk.pkl comments must be ignored.
    write(
        root,
        "hk.pkl",
        r#"// cargo fallow deps && cargo fallow files
hooks {
  ["pre-commit"] {
    steps {
      ["check"] { check = "cargo fallow check --changed-since HEAD --fail-on-issues" }
    }
  }
  ["pre-push"] {
    steps {
      ["check"] { check = "cargo fallow check --fail-on-issues" }
    }
  }
}
"#,
    );

    let (code, report) = run_json(
        root,
        &[
            "doctor",
            "--fail-on-warnings",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["healthy"], true, "{report:#}");
    assert!(
        report["warnings"].as_array().expect("warnings").is_empty(),
        "{report:#}"
    );
}

#[test]
fn detects_missing_baseline_and_partial_hooks() {
    let dir = workspace();
    let root = dir.path();

    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n\
         [workspace.metadata.fallow]\nbaseline = \"missing-baseline.json\"\n",
    );
    // Partial Claude hook: install agent hook, then remove the script.
    let (code, stdout, stderr) = run(root, &["setup", "hooks", "install", "--target", "agent"]);
    assert_eq!(code, 0, "hooks install failed: {stdout}\n{stderr}");
    fs::remove_file(root.join(".claude/hooks/cargo-fallow-gate.sh")).expect("remove gate script");

    let (code, report) = run_json(
        root,
        &[
            "doctor",
            "--fail-on-warnings",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 1, "{report:#}");
    let codes: Vec<&str> = report["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .filter_map(|w| w["code"].as_str())
        .collect();
    assert!(codes.contains(&"missing-baseline"), "{codes:?}");
    assert!(codes.contains(&"partial-hook"), "{codes:?}");
}

#[test]
fn invalid_manifest_exits_2_with_json_error_on_stdout() {
    let dir = workspace();
    let (code, err) = run_json(
        dir.path(),
        &[
            "doctor",
            "--manifest-path",
            "does-not-exist/Cargo.toml",
            "--format",
            "json",
        ],
    );
    assert_eq!(code, 2, "{err:#}");
    assert_eq!(err["error"], true, "{err:#}");
    assert_eq!(err["exit_code"], 2, "{err:#}");
}

#[test]
fn detects_invalid_config_values_and_unknown_keys() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n\
         [workspace.metadata.fallow]\nbogus = 1\n\n\
         [workspace.metadata.fallow.rules]\nnonsense = \"loud\"\n",
    );
    let (code, report) = run_json(
        root,
        &[
            "doctor",
            "--fail-on-warnings",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 1, "{report:#}");
    assert_eq!(report["healthy"], false, "{report:#}");
    let warnings = report["warnings"].as_array().expect("warnings");
    assert!(
        warnings.iter().any(|w| w["code"] == "invalid-config"
            && w["message"].as_str().unwrap_or("").contains("bogus")),
        "{warnings:#?}"
    );
    assert!(
        warnings.iter().any(|w| w["code"] == "invalid-config"
            && w["message"].as_str().unwrap_or("").contains("rules")),
        "{warnings:#?}"
    );
}

#[test]
fn exclusive_branches_and_distinct_scopes_do_not_warn() {
    let dir = workspace();
    let root = dir.path();

    write(
        root,
        "scripts/gate.sh",
        "\
#!/bin/sh
if [ \"$CI\" = \"1\" ]; then
  cargo fallow check --changed-since origin/main --fail-on-issues
else
  cargo fallow check --fail-on-issues
fi
cargo fallow check --manifest-path a/Cargo.toml
cargo fallow check --manifest-path b/Cargo.toml
cargo fallow check --save-baseline b.json
cargo fallow check --baseline b.json --fail-on-issues
",
    );
    write(
        root,
        ".github/workflows/ci.yml",
        "\
name: CI
on: [push, pull_request]
jobs:
  pr-or-push: # comment
    runs-on: ubuntu-latest
    steps:
      - if: github.event_name == 'pull_request'
        run: cargo fallow check --changed-since origin/main --fail-on-issues
      - if: github.event_name == 'push'
        run: cargo fallow check --fail-on-issues
  \"mutants\":
    runs-on: ubuntu-latest
    steps:
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: mutants # full
      - uses: fallow-rs/cargo-fallow@v0
        with: {command: mutants}
",
    );

    let (code, report) = run_json(
        root,
        &[
            "doctor",
            "--fail-on-warnings",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["healthy"], true, "{report:#}");
}

/// Unix only: Windows has no FIFO in the file system.
#[cfg(unix)]
#[test]
fn special_fifo_in_scripts_does_not_hang_doctor() {
    let dir = workspace();
    let root = dir.path();
    fs::create_dir_all(root.join("scripts")).expect("create scripts");
    let fifo = root.join("scripts/pipe.sh");
    let status = StdCommand::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("create fifo");
    assert!(status.success(), "mkfifo failed");

    let (code, report) = run_json(root, &["doctor", "--format", "json", "--quiet"]);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["healthy"], true, "{report:#}");
}

/// Unix only: a symlink on Windows needs a privilege.
#[cfg(unix)]
#[test]
fn doctor_warns_about_a_baseline_behind_a_link() {
    let dir = workspace();
    let outside = tempfile::tempdir().expect("create another folder");
    write(outside.path(), "base.json", "{}");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("dir")).expect("link the folder");
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n\
        [workspace.metadata.fallow]\nbaseline = \"dir/base.json\"\n",
    );
    let (_, report) = run_json(dir.path(), &["doctor", "--format", "json", "--quiet"]);
    assert!(
        report["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|warning| {
                warning["code"] == "invalid-config"
                    && warning["message"]
                        .as_str()
                        .is_some_and(|s| s.contains("dir/base.json"))
            }),
        "{report}"
    );
}
