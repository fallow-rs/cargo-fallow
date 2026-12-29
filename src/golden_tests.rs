//! In-process golden output tests for every output format of every static
//! command.
//!
//! Each workspace runs each static command once and renders every supported
//! format from the resulting report. Run with `CARGO_FALLOW_UPDATE_GOLDEN=1`
//! to rewrite the expected files under `tests/golden/`.

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use crate::cli::{self, Parsed};
use crate::format::Format;
use crate::runner::spec::RunSpec;
use crate::{check, render, runner};

const UPDATE_ENV: &str = "CARGO_FALLOW_UPDATE_GOLDEN";

const COMMANDS: &[&str] = &[
    "combined",
    "dead-code",
    "architecture",
    "health",
    "duplication",
];

const FORMATS: &[(&str, Format)] = &[
    ("human", Format::Human),
    ("json", Format::Json),
    ("sarif", Format::Sarif),
    ("codeclimate", Format::Codeclimate),
    ("compact", Format::Compact),
    ("markdown", Format::Markdown),
    ("github-annotations", Format::GithubAnnotations),
    ("github-summary", Format::GithubSummary),
];

fn formats_for(command: &str) -> Vec<(&'static str, Format)> {
    let mut list = FORMATS.to_vec();
    if command == "combined" {
        list.push(("badge", Format::Badge));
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

fn init_git_repo(dir: &Path, stage_files: bool) {
    let mut init = process::Command::new("git");
    init.current_dir(dir)
        .args(["-c", "init.defaultBranch=main", "init", "--quiet"]);
    for var in crate::diff::SCRUBBED_VARIABLES {
        init.env_remove(var);
    }
    let status = init.status().expect("run git init");
    assert!(status.success(), "git init failed in {}", dir.display());

    if stage_files {
        let mut add = process::Command::new("git");
        add.current_dir(dir).args(["add", "-A"]);
        for var in crate::diff::SCRUBBED_VARIABLES {
            add.env_remove(var);
        }
        let status = add.status().expect("run git add");
        assert!(status.success(), "git add failed in {}", dir.display());
    }
}

fn format_stdout(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

fn normalize_output(raw: &str, baseline_rewrite: Option<(&str, &str)>) -> String {
    let current = format!("\"version\": \"{}\"", env!("CARGO_PKG_VERSION"));
    let mut out = raw.replace(&current, "\"version\": \"[VERSION]\"");
    if let Some((actual_path, relative_name)) = baseline_rewrite {
        let json_actual = serde_json::to_string(actual_path).expect("serialize path");
        let json_relative = serde_json::to_string(relative_name).expect("serialize name");
        out = out.replace(&json_actual, &json_relative);
        let markdown_actual = actual_path.replace('\\', "\\\\").replace('|', "\\|");
        out = out.replace(&markdown_actual, relative_name);
        out = out.replace(actual_path, relative_name);
    }
    out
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

enum Rendered {
    Check(Box<check::report::CheckReport>),
    Single(Box<crate::part::Single>),
}

impl Rendered {
    fn render(&self, format: Format) -> (u8, String) {
        match self {
            Self::Check(report) => {
                let text = report.text(format).expect("render check report");
                (report.exit_code(format), format_stdout(&text))
            }
            Self::Single(single) => {
                let text = render::single::text(single, format).expect("render single report");
                (single.exit_code(), format_stdout(&text))
            }
        }
    }
}

fn execute_command(work_dir: &Path, command: &str, extra_args: &[String]) -> Rendered {
    let mut args: Vec<OsString> = vec![OsString::from("cargo-fallow")];
    if command != "combined" {
        args.push(OsString::from(command));
    }
    args.extend([
        OsString::from("--format"),
        OsString::from("human"),
        OsString::from("--quiet"),
        OsString::from("--offline"),
    ]);
    args.extend(extra_args.iter().map(OsString::from));
    args.push(OsString::from("--manifest-path"));
    args.push(work_dir.join("Cargo.toml").into_os_string());

    let parsed = cli::parse(&args);
    match parsed {
        Parsed::Run(options) => {
            let report = check::execute(&options).expect("run check");
            Rendered::Check(Box::new(report))
        }
        Parsed::Architecture { spec, .. } => run_single(&spec),
        Parsed::Duplication {
            manifest_path,
            quiet,
            scope,
            cargo_flags,
            rule_filter,
            gate_policy,
            clones,
            ..
        } => {
            let checks = vec![runner::CheckName::Duplication];
            let enforced = RunSpec::enforced_gates(&checks, gate_policy, false);
            run_single(&RunSpec {
                manifest_path,
                cargo_flags,
                quiet,
                scope,
                rule_filter,
                gate_policy,
                staleness: runner::spec::Staleness::unless(clones.narrows()),
                enforced,
                clones,
                ..RunSpec::new("duplication", checks)
            })
        }
        other => panic!("unexpected parsed command for `{command}`: {other:?}"),
    }
}

fn run_single(spec: &RunSpec) -> Rendered {
    let single = runner::run(spec)
        .expect("run static check")
        .single()
        .expect("single report");
    Rendered::Single(Box::new(single))
}

fn check_workspace(name: &str, extra_args: &[&str], stage_size: bool, baseline_file: Option<&str>) {
    let temp = tempfile::tempdir().expect("create temporary workspace");
    let work_dir = temp.path().join(name);
    copy_dir_all(&fixture_dir(name), &work_dir);
    init_git_repo(&work_dir, stage_size);

    let baseline_abs = baseline_file.map(|file| work_dir.join(file).display().to_string());
    let baseline_rewrite = baseline_abs.as_deref().zip(baseline_file);

    let out_dir = golden_dir(name);
    let update = update_mode();
    if update {
        fs::create_dir_all(&out_dir).expect("create golden directory");
    }

    let mut expected_names = BTreeSet::new();
    let mut exit_codes = String::new();
    let mut failures = Vec::new();

    for &command in COMMANDS {
        let mut args: Vec<String> = extra_args.iter().map(|&arg| arg.to_owned()).collect();
        if let Some(abs) = &baseline_abs {
            args.push("--baseline".to_owned());
            args.push(abs.clone());
        }
        if stage_size && matches!(command, "combined" | "health") {
            args.push("--staged".to_owned());
        }
        // `render::github::path_prefix()` caches one prefix per process; every
        // golden fixture sits at its own git root, so the prefix is empty.
        let rendered = execute_command(&work_dir, command, &args);
        for (format_name, format) in formats_for(command) {
            let (code, stdout) = rendered.render(format);
            let normalized = normalize_output(&stdout, baseline_rewrite);
            let _ = writeln!(exit_codes, "{command} {format_name} {code}");

            let file_name = format!("{command}.{format_name}.txt");
            let file_path = out_dir.join(&file_name);
            expected_names.insert(file_name);
            compare_or_update(&file_path, &normalized, update, &mut failures);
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

#[test]
fn the_findings_workspace_gives_the_golden_output() {
    check_workspace("golden-findings", &["--fail-on-findings"], true, None);
}

#[test]
fn the_clean_workspace_gives_the_golden_output() {
    check_workspace("golden-clean", &["--fail-on-findings"], false, None);
}

#[test]
fn the_baseline_workspace_gives_the_golden_output() {
    check_workspace(
        "golden-baseline",
        &["--fail-on-stale-baseline"],
        false,
        Some("fallow-baseline.json"),
    );
}

#[test]
fn normalize_output_rewrites_windows_markdown_and_json_baseline_paths() {
    let actual =
        r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpH4wFcV\golden-baseline\fallow-baseline.json";
    let rewrite = Some((actual, "fallow-baseline.json"));

    let human = format!("Baseline: `{actual}`, 15 findings left out, 1 stale\n");
    assert_eq!(
        normalize_output(&human, rewrite),
        "Baseline: `fallow-baseline.json`, 15 findings left out, 1 stale\n"
    );

    let markdown = format!(
        "Baseline: `{}`, 15 findings left out, 1 stale\n",
        actual.replace('\\', "\\\\")
    );
    assert_eq!(
        normalize_output(&markdown, rewrite),
        "Baseline: `fallow-baseline.json`, 15 findings left out, 1 stale\n"
    );

    let json = format!(
        "{{\"path\": {}}}\n",
        serde_json::to_string(actual).expect("serialize path")
    );
    assert_eq!(
        normalize_output(&json, rewrite),
        "{\"path\": \"fallow-baseline.json\"}\n"
    );
}
