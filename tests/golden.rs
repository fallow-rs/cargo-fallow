//! Golden output tests for every output format of every static command.
//!
//! Run with `CARGO_FALLOW_UPDATE_GOLDEN=1` to rewrite the expected files
//! under `tests/golden/`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use assert_cmd::Command;

const UPDATE_ENV: &str = "CARGO_FALLOW_UPDATE_GOLDEN";

const COMMANDS: &[&str] = &[
    "check",
    "deps",
    "files",
    "visibility",
    "boundaries",
    "size",
    "complexity",
    "dupes",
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

fn formats_for(command: &str) -> Vec<&'static str> {
    let mut list = FORMATS.to_vec();
    if command == "check" {
        list.push("badge");
    }
    list
}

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

fn update_mode() -> bool {
    matches!(
        env::var(UPDATE_ENV).ok().as_deref(),
        Some("1" | "true" | "yes")
    )
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create destination directory");
    let mut entries: Vec<_> = fs::read_dir(src)
        .expect("read source directory")
        .map(|entry| entry.expect("read directory entry"))
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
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

fn first_diff_message(path: &Path, expected: &str, actual: &str) -> String {
    let expected_lines: Vec<&str> = expected.lines().collect();
    let actual_lines: Vec<&str> = actual.lines().collect();
    let shared = expected_lines.len().min(actual_lines.len());
    for idx in 0..shared {
        if expected_lines[idx] != actual_lines[idx] {
            return format!(
                "{}:{}: output differs\n  expected: {:?}\n  actual:   {:?}",
                path.display(),
                idx + 1,
                expected_lines[idx],
                actual_lines[idx],
            );
        }
    }
    if expected_lines.len() != actual_lines.len() {
        return format!(
            "{}:{}: line count differs (expected {}, actual {})",
            path.display(),
            shared + 1,
            expected_lines.len(),
            actual_lines.len(),
        );
    }
    format!(
        "{}:1: trailing newline or byte content differs",
        path.display()
    )
}

fn compare_or_update(path: &Path, actual: &str, update: bool, failures: &mut Vec<String>) {
    if update {
        fs::write(path, actual).expect("write golden file");
        return;
    }
    let Ok(expected) = fs::read_to_string(path) else {
        failures.push(format!("{}:1: missing golden file", path.display()));
        return;
    };
    let expected = expected.replace("\r\n", "\n");
    if expected != actual {
        failures.push(first_diff_message(path, &expected, actual));
    }
}

fn handle_unexpected_files(
    dir: &Path,
    expected_names: &BTreeSet<String>,
    update: bool,
    failures: &mut Vec<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut extras = Vec::new();
    for entry in entries {
        let entry = entry.expect("read golden directory entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if !expected_names.contains(&name) {
            extras.push(dir.join(name));
        }
    }
    extras.sort();
    for extra in extras {
        if update {
            if extra.is_dir() {
                fs::remove_dir_all(&extra).expect("remove unexpected directory");
            } else {
                fs::remove_file(&extra).expect("remove unexpected golden file");
            }
        } else {
            failures.push(format!(
                "{}:1: unexpected file in golden directory",
                extra.display()
            ));
        }
    }
}

fn run_command(work_dir: &Path, command: &str, format: &str, extra_args: &[&str]) -> (i32, String) {
    let mut cmd = Command::cargo_bin("cargo-fallow").expect("the binary exists");
    cmd.current_dir(work_dir).env("NO_COLOR", "1");
    for var in SCRUBBED_GIT_VARS {
        cmd.env_remove(var);
    }
    let output = cmd
        .arg(command)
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

fn check_workspace(name: &str, extra_args: &[&str], stage_size: bool) {
    let temp = tempfile::tempdir().expect("create temporary workspace");
    let work_dir = temp.path().join(name);
    copy_dir_all(&fixture_dir(name), &work_dir);
    init_git_repo(&work_dir, stage_size);

    let out_dir = golden_dir(name);
    let update = update_mode();
    if update {
        fs::create_dir_all(&out_dir).expect("create golden directory");
    }

    let mut expected_names = BTreeSet::new();
    let mut exit_codes = String::new();
    let mut failures = Vec::new();

    for &command in COMMANDS {
        let mut args = extra_args.to_vec();
        if stage_size && command == "size" {
            args.push("--staged");
        }
        for format in formats_for(command) {
            let (code, stdout) = run_command(&work_dir, command, format, &args);
            let _ = writeln!(exit_codes, "{command} {format} {code}");

            let file_name = format!("{command}.{format}.txt");
            let file_path = out_dir.join(&file_name);
            expected_names.insert(file_name);
            compare_or_update(&file_path, &stdout, update, &mut failures);
        }
    }

    let codes_name = "exit-codes.txt";
    expected_names.insert(codes_name.to_owned());
    compare_or_update(
        &out_dir.join(codes_name),
        &exit_codes,
        update,
        &mut failures,
    );

    handle_unexpected_files(&out_dir, &expected_names, update, &mut failures);

    assert!(
        failures.is_empty(),
        "golden mismatches for `{name}` (run with {UPDATE_ENV}=1 to update):\n{}",
        failures.join("\n")
    );
}

fn possible_values(flag: &str) -> Vec<String> {
    let output = Command::cargo_bin("cargo-fallow")
        .expect("the binary exists")
        .env("NO_COLOR", "1")
        .args(["check", "--help"])
        .output()
        .expect("run cargo-fallow check --help");
    assert!(
        output.status.success(),
        "check --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).expect("help output is valid UTF-8");
    let mut in_flag = false;
    let mut in_values = false;
    let mut values = Vec::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !in_flag {
            if trimmed.starts_with(flag)
                && trimmed
                    .as_bytes()
                    .get(flag.len())
                    .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b',')
            {
                in_flag = true;
            }
            continue;
        }
        if !in_values {
            if trimmed == "Possible values:" {
                in_values = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- ") {
            let name = rest.split(':').next().expect("possible value name").trim();
            values.push(name.to_owned());
        } else {
            break;
        }
    }
    assert!(
        !values.is_empty(),
        "found no possible values for `{flag}` in check --help"
    );
    values
}

#[test]
fn the_findings_workspace_gives_the_golden_output() {
    check_workspace("golden-findings", &["--fail-on-issues"], true);
}

#[test]
fn the_clean_workspace_gives_the_golden_output() {
    check_workspace("golden-clean", &["--fail-on-issues"], false);
}

#[test]
fn the_baseline_workspace_gives_the_golden_output() {
    check_workspace(
        "golden-baseline",
        &[
            "--baseline",
            "fallow-baseline.json",
            "--fail-on-stale-baseline",
        ],
        false,
    );
}

#[test]
fn the_format_list_is_the_list_of_the_cli() {
    let mut expected: Vec<String> = FORMATS.iter().map(|&name| name.to_owned()).collect();
    expected.push("badge".to_owned());
    assert_eq!(possible_values("--format"), expected);
}

#[test]
fn the_command_list_is_the_check_list_of_the_cli() {
    let mut expected = vec!["parse".to_owned()];
    expected.extend(COMMANDS[1..].iter().map(|&name| name.to_owned()));
    assert_eq!(possible_values("--only"), expected);
}
