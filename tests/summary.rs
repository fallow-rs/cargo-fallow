//! Black-box tests for `--summary` counts-only output mode.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when fixture setup fails"
)]

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use assert_cmd::Command;
use serde_json::Value;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

fn binary() -> Command {
    let mut command = Command::cargo_bin("cargo-fallow").expect("find the binary");
    command.arg("fallow");
    command
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create fixture directory");
    for entry in fs::read_dir(from).expect("read fixture directory") {
        let entry = entry.expect("read entry");
        if entry.file_name() == "target" {
            continue;
        }
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = StdCommand::new("git")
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
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let output = binary()
        .current_dir(root)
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

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|err| panic!("invalid JSON ({err}): {text}"))
}

#[test]
fn summary_preserves_exit_codes_and_omits_findings_across_commands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    copy_dir(&Path::new(FIXTURES).join("ws-structure"), root);
    git(root, &["init", "--quiet"]);
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "base"]);
    fs::write(
        root.join("crates/app/src/orphan.rs"),
        "pub fn orphan() {}\n",
    )
    .expect("write orphan");

    let commands: Vec<Vec<&str>> = vec![
        vec![],
        vec!["dead-code"],
        vec!["architecture"],
        vec!["duplication", "--min-tokens", "30"],
        vec!["health"],
        vec!["audit", "--base", "main"],
    ];

    for base_args in commands {
        let mut full_args = base_args.clone();
        full_args.extend(["--format", "json", "--quiet"]);
        let (full_code, full_out, full_err) = run(root, &full_args);
        assert!(
            full_code == 0 || full_code == 1,
            "{base_args:?}: {full_err}"
        );
        let full_doc = parse_json(&full_out);

        let mut sum_json_args = base_args.clone();
        sum_json_args.extend(["--summary", "--format", "json", "--quiet"]);
        let (sum_code, sum_out, sum_err) = run(root, &sum_json_args);
        assert_eq!(sum_code, full_code, "{base_args:?}: {sum_err}");
        let sum_doc = parse_json(&sum_out);

        assert_eq!(sum_doc["profile"], "summary", "{base_args:?}: {sum_doc:#}");
        assert_eq!(sum_doc["kind"], full_doc["kind"], "{base_args:?}");
        assert_eq!(
            sum_doc["total_issues"], full_doc["total_issues"],
            "{base_args:?}"
        );
        assert_eq!(
            sum_doc["gate_outcomes"], full_doc["gate_outcomes"],
            "{base_args:?}"
        );
        assert!(
            sum_doc.get("findings").is_none(),
            "{base_args:?} must omit findings: {sum_doc:#}"
        );
        assert!(
            sum_doc.get("sections").is_none(),
            "{base_args:?} must omit sections: {sum_doc:#}"
        );

        let mut sum_human_args = base_args.clone();
        sum_human_args.extend(["--summary", "--quiet"]);
        let (human_code, human_out, human_err) = run(root, &sum_human_args);
        assert_eq!(human_code, full_code, "{base_args:?}: {human_err}");
        assert!(
            human_out.contains("Gates:"),
            "{base_args:?} human summary must include Gates: {human_out}"
        );
        assert!(
            !human_out.contains("crates/app/src/orphan.rs"),
            "{base_args:?} human summary must not list individual finding paths: {human_out}"
        );
    }
}

#[test]
fn summary_rejects_conflicting_flags_and_unsupported_formats() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    copy_dir(&Path::new(FIXTURES).join("ws-structure"), root);
    git(root, &["init", "--quiet"]);
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "base"]);

    let cases: &[&[&str]] = &[
        &["--summary", "--lean", "--format", "json"],
        &["--summary", "--json-file", "out.json", "--format", "json"],
        &["--summary", "--sarif-file", "out.sarif", "--format", "json"],
        &["--summary", "--explain", "--format", "json"],
        &[
            "--summary",
            "--save-baseline",
            "base.json",
            "--format",
            "json",
        ],
        &["--summary", "--format", "sarif"],
        &[
            "audit",
            "--base",
            "main",
            "--summary",
            "--brief",
            "--format",
            "json",
        ],
        &[
            "audit",
            "--base",
            "main",
            "--summary",
            "--decisions",
            "--format",
            "json",
        ],
    ];

    for args in cases {
        let (code, _, _) = run(root, args);
        assert_eq!(code, 2, "expected exit 2 for {args:?}");
    }

    let global_before_subcmd: &[&[&str]] = &[
        &[
            "--summary",
            "flags",
            "--json-file",
            "flags.json",
            "--format",
            "json",
        ],
        &[
            "--summary",
            "flags",
            "--sarif-file",
            "flags.sarif",
            "--format",
            "json",
        ],
        &["--summary", "flags", "--lean", "--format", "json"],
    ];
    for args in global_before_subcmd {
        let (code, _, _) = run(root, args);
        assert_eq!(code, 2, "expected exit 2 for {args:?}");
    }
    assert!(!root.join("flags.json").exists());
    assert!(!root.join("flags.sarif").exists());
}

#[test]
fn summary_omits_nested_detail_arrays_for_duplication_flags_changed_since_and_baseline() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    copy_dir(&Path::new(FIXTURES).join("ws-structure"), root);
    git(root, &["init", "--quiet"]);
    git(root, &["add", "--all"]);
    git(root, &["commit", "--quiet", "-m", "base"]);
    fs::write(
        root.join("crates/app/src/orphan.rs"),
        "pub fn orphan() {}\n",
    )
    .expect("write orphan");

    let (code, out, err) = run(
        root,
        &[
            "duplication",
            "--min-tokens",
            "30",
            "--summary",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert!(code == 0 || code == 1, "{err}");
    let dupes = parse_json(&out);
    assert!(
        dupes["summary"].get("clone_families").is_none(),
        "{dupes:#}"
    );
    assert!(dupes["summary"].get("skipped_files").is_none(), "{dupes:#}");
    assert!(dupes["summary"]["stats"].is_object(), "{dupes:#}");

    let (code, out, err) = run(root, &["flags", "--summary", "--format", "json", "--quiet"]);
    assert!(code == 0 || code == 1, "{err}");
    let flags = parse_json(&out);
    assert!(flags["summary"].get("flags").is_none(), "{flags:#}");
    assert!(flags["summary"].get("skipped").is_none(), "{flags:#}");
    assert!(flags["summary"]["total_flags"].is_number(), "{flags:#}");

    let (code, out, err) = run(
        root,
        &[
            "--changed-since",
            "main",
            "--summary",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert!(code == 0 || code == 1, "{err}");
    let changed = parse_json(&out);
    assert!(
        changed["changed_since"].get("changed_files").is_none(),
        "{changed:#}"
    );
    assert!(
        changed["changed_since"]["changed_files_count"].is_number(),
        "{changed:#}"
    );

    let baseline = root.join("base.json");
    let baseline_str = baseline.to_str().expect("UTF-8");
    let (save_code, _, save_err) = run(root, &["--save-baseline", baseline_str, "--quiet"]);
    assert_eq!(save_code, 0, "{save_err}");
    let (code, out, err) = run(
        root,
        &[
            "--baseline",
            baseline_str,
            "--summary",
            "--format",
            "json",
            "--quiet",
        ],
    );
    assert!(code == 0 || code == 1, "{err}");
    let base = parse_json(&out);
    assert!(base["baseline"].get("stale").is_none(), "{base:#}");
    assert!(base["baseline"]["stale_count"].is_number(), "{base:#}");
}
