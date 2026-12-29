//! Black-box CLI smoke tests against the golden outputs.
//!
//! Full multi-format golden verification across all workspaces lives in
//! `src/golden_tests.rs`, which runs each command once per workspace and
//! renders every format in-process. Run `CARGO_FALLOW_UPDATE_GOLDEN=1 cargo
//! test --lib golden_tests` to rewrite the expected files under
//! `tests/golden/`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use assert_cmd::Command;

const COMMANDS: &[&str] = &[
    "combined",
    "dead-code",
    "architecture",
    "health",
    "duplication",
];

const FORMATS: &[&str] = &[
    "human",
    "json",
    "sarif",
    "codeclimate",
    "compact",
    "markdown",
    "github-annotations",
    "github-summary",
];

fn fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn golden_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create destination directory");
    let mut entries: Vec<_> = fs::read_dir(src)
        .expect("read source directory")
        .map(|entry| entry.expect("read directory entry"))
        .collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let target = dst.join(entry.file_name());
        if entry.file_type().expect("read entry file type").is_dir() {
            copy_dir_all(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

const SCRUBBED_GIT_VARS: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

/// Initializes a temporary git repository so commands that query git (such as
/// the GitHub path prefix or `size --staged`) stay isolated from the outer
/// checkout.
fn init_git_repo(dir: &Path, stage_files: bool) {
    let mut init = process::Command::new("git");
    init.current_dir(dir)
        .args(["-c", "init.defaultBranch=main", "init", "--quiet"]);
    for var in SCRUBBED_GIT_VARS {
        init.env_remove(var);
    }
    let status = init.status().expect("run git init");
    assert!(status.success(), "git init failed in {}", dir.display());

    if stage_files {
        let mut add = process::Command::new("git");
        add.current_dir(dir).args(["add", "-A"]);
        for var in SCRUBBED_GIT_VARS {
            add.env_remove(var);
        }
        let status = add.status().expect("run git add");
        assert!(status.success(), "git add failed in {}", dir.display());
    }
}

fn normalize_output(raw: &str) -> String {
    let current = format!("\"version\": \"{}\"", env!("CARGO_PKG_VERSION"));
    raw.replace(&current, "\"version\": \"[VERSION]\"")
}

fn run_command(work_dir: &Path, command: &str, format: &str, extra_args: &[&str]) -> (i32, String) {
    let mut cmd = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    cmd.current_dir(work_dir).env("NO_COLOR", "1");
    for var in SCRUBBED_GIT_VARS {
        cmd.env_remove(var);
    }
    if command != "combined" {
        cmd.arg(command);
    }
    let output = cmd
        .args(["--format", format, "--quiet", "--offline"])
        .args(extra_args)
        .arg("--manifest-path")
        .arg(work_dir.join("Cargo.toml"))
        .output()
        .expect("run cargo-fallow");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.is_empty(),
        "unexpected stderr for `{command} --format {format}`:\n{stderr}"
    );
    let code = output.status.code().expect("process exit code");
    let stdout = String::from_utf8(output.stdout).expect("stdout is valid UTF-8");
    (code, normalize_output(&stdout))
}

fn expected_exit_codes(workspace: &str) -> BTreeMap<(String, String), i32> {
    let raw = fs::read_to_string(golden_dir(workspace).join("exit-codes.txt"))
        .expect("read golden exit-codes.txt");
    raw.lines()
        .map(|line| {
            let mut parts = line.split_whitespace();
            let command = parts.next().expect("command").to_owned();
            let format = parts.next().expect("format").to_owned();
            let code: i32 = parts
                .next()
                .expect("exit code")
                .parse()
                .expect("numeric exit code");
            ((command, format), code)
        })
        .collect()
}

fn assert_matches_golden(workspace: &str, command: &str, format: &str, code: i32, stdout: &str) {
    let codes = expected_exit_codes(workspace);
    let expected_code = codes
        .get(&(command.to_owned(), format.to_owned()))
        .copied()
        .expect("golden exit code exists");
    assert_eq!(
        code, expected_code,
        "exit code mismatch for `{workspace}` `{command} --format {format}`"
    );
    let path = golden_dir(workspace).join(format!("{command}.{format}.txt"));
    let expected = fs::read_to_string(&path)
        .expect("read golden file")
        .replace("\r\n", "\n");
    assert_eq!(
        stdout,
        expected,
        "golden output mismatch for `{}`",
        path.display()
    );
}

fn line_mentions_flag(trimmed: &str, flag: &str) -> bool {
    let Some(pos) = trimmed.find(flag) else {
        return false;
    };
    let before_ok = pos == 0
        || trimmed
            .as_bytes()
            .get(pos - 1)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b',');
    let after_ok = trimmed
        .as_bytes()
        .get(pos + flag.len())
        .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b',');
    before_ok && after_ok
}

fn possible_values(flag: &str) -> Vec<String> {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .env("NO_COLOR", "1")
        .args(["--help"])
        .output()
        .expect("run cargo-fallow --help");
    assert!(
        output.status.success(),
        "--help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).expect("help output is valid UTF-8");
    let mut in_flag = false;
    let mut in_values = false;
    let mut values = Vec::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !in_flag {
            in_flag = line_mentions_flag(trimmed, flag);
            continue;
        }
        if !in_values {
            in_values = trimmed == "Possible values:";
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("- ") else {
            break;
        };
        let name = rest.split(':').next().expect("possible value name").trim();
        values.push(name.to_owned());
    }
    assert!(
        !values.is_empty(),
        "found no possible values for `{flag}` in --help"
    );
    values
}

#[test]
fn the_cli_matches_the_golden_output_for_each_command() {
    let name = "golden-findings";
    let temp = tempfile::tempdir().expect("create temporary workspace");
    let work_dir = temp.path().join(name);
    copy_dir_all(&fixture_dir(name), &work_dir);
    init_git_repo(&work_dir, true);

    for &command in COMMANDS {
        let mut args = vec!["--fail-on-findings"];
        if matches!(command, "combined" | "health") {
            args.push("--staged");
        }
        let (code, stdout) = run_command(&work_dir, command, "json", &args);
        assert_matches_golden(name, command, "json", code, &stdout);
    }
    let (code, stdout) = run_command(
        &work_dir,
        "combined",
        "human",
        &["--fail-on-findings", "--staged"],
    );
    assert_matches_golden(name, "combined", "human", code, &stdout);
    let (code, stdout) = run_command(
        &work_dir,
        "combined",
        "github-summary",
        &["--fail-on-findings", "--staged"],
    );
    assert_matches_golden(name, "combined", "github-summary", code, &stdout);
}

#[test]
fn the_cli_matches_the_clean_and_baseline_golden_outputs() {
    let clean = "golden-clean";
    let clean_temp = tempfile::tempdir().expect("create temporary workspace");
    let clean_dir = clean_temp.path().join(clean);
    copy_dir_all(&fixture_dir(clean), &clean_dir);
    init_git_repo(&clean_dir, false);
    let (code, stdout) = run_command(&clean_dir, "combined", "json", &["--fail-on-findings"]);
    assert_matches_golden(clean, "combined", "json", code, &stdout);

    let baseline = "golden-baseline";
    let baseline_temp = tempfile::tempdir().expect("create temporary workspace");
    let baseline_dir = baseline_temp.path().join(baseline);
    copy_dir_all(&fixture_dir(baseline), &baseline_dir);
    init_git_repo(&baseline_dir, false);

    for format in ["json", "human"] {
        let (code, stdout) = run_command(
            &baseline_dir,
            "combined",
            format,
            &[
                "--baseline",
                "fallow-baseline.json",
                "--fail-on-stale-baseline",
            ],
        );
        assert_matches_golden(baseline, "combined", format, code, &stdout);
    }
}

#[test]
fn the_format_list_is_the_list_of_the_cli() {
    let mut expected: Vec<String> = FORMATS.iter().map(|&name| name.to_owned()).collect();
    expected.push("badge".to_owned());
    // Only `audit` has these formats, and `tests/audit.rs` covers them.
    expected.extend(
        [
            "pr-comment-github",
            "pr-comment-gitlab",
            "review-github",
            "review-gitlab",
        ]
        .map(str::to_owned),
    );
    assert_eq!(possible_values("--format"), expected);
}
