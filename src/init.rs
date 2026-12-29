//! The `init` command: a starting configuration for a workspace.
//!
//! The command runs `check` and gives the tables of
//! `[workspace.metadata.fallow]` with the limits at the current maximum of the
//! workspace. With `--write`, it saves the findings of a run with the new
//! limits as a baseline, so the first `cargo fallow check --fail-on-issues`
//! passes, and a new finding later fails it. `--write` adds the tables to the root `Cargo.toml` with
//! `toml_edit` and writes the baseline file. A key that the manifest has
//! already keeps its value, so a second `--write` changes nothing. The printed
//! tables are the tables of the manifest after the edit.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use fallow_report_protocol::TypeAwareStatus;
use fallow_report_protocol::exit_code::EXIT_OK;
use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::console::{self, Progress, printable, printable_lines};
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::report::{NO_TYPE_ANALYSIS, PROTOCOL_VERSION, TOOL_VERSION};
use crate::runner::spec::RunSpec;
use crate::runner::{self, CheckName};
use crate::scope::ScopeArgs;
use crate::section::pretty;

/// The name of the baseline file in the workspace root.
pub const BASELINE_FILE: &str = "fallow-baseline.json";

/// The default limits of the checks, from the configuration modules.
const DEFAULT_CYCLOMATIC: u32 = 20;
const DEFAULT_COGNITIVE: u32 = 15;

/// A CI system for `--ci`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Ci {
    /// A GitHub Actions workflow that uses the cargo-fallow action.
    Github,
}

/// The flags of `init`.
#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Path to the Cargo.toml of the workspace.
    #[arg(long, value_name = "PATH")]
    manifest_path: Option<PathBuf>,
    /// The output format: `human` or `json`.
    #[arg(long, default_value = "human", value_parser = crate::format::human_or_json())]
    format: Format,
    /// Hide the progress lines on stderr. Warnings stay, and the report on stdout does not change.
    #[arg(long)]
    quiet: bool,
    /// Add the tables to the root Cargo.toml and write the baseline file. A key
    /// that the manifest has keeps its value.
    #[arg(long)]
    write: bool,
    /// Print a CI workflow file that runs the checks, instead of the tables.
    #[arg(long, value_enum, value_name = "SYSTEM")]
    ci: Option<Ci>,
    /// Set up the repository for coding agents instead: the same as `cargo
    /// fallow agent install`.
    #[arg(long, conflicts_with_all = ["write", "ci"])]
    agents: bool,
    #[command(flatten)]
    cargo: crate::workspace::CargoArgs,
}

impl InitArgs {
    /// The output format.
    pub const fn format(&self) -> Format {
        self.format
    }
}

/// The report of `init`. The field order is the wire order.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct InitReport {
    /// The version of the shared report protocol.
    pub protocol_version: u32,
    /// The version of the document shape.
    pub schema_version: u32,
    /// Always `init`.
    pub kind: &'static str,
    /// The version of cargo-fallow.
    pub version: &'static str,
    /// The type analysis status of the run.
    pub type_aware: TypeAwareStatus,
    /// The `[workspace.metadata.fallow]` tables of the root manifest after
    /// `--write`, as TOML text, also in a run without `--write`.
    pub tables: String,
    /// The baseline file, relative to the workspace root.
    pub baseline: String,
    /// The number of entries in the baseline file that this run wrote, or
    /// `null` when the run wrote no baseline. A clone group has one entry.
    pub baseline_findings: Option<usize>,
    /// True when the command changed the manifest or wrote the baseline.
    pub written: bool,
}

/// The limits at the current maximum of the workspace. The table has no
/// `max-file-lines`: a larger file limit only turns off the growth rule of
/// `size`, and the default limit gives no finding without `--base`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Limits {
    max_cyclomatic: u32,
    max_cognitive: u32,
    threshold: f64,
}

/// Runs `init` and returns the process exit code.
pub fn run(args: &InitArgs) -> Result<u8, CliError> {
    if args.agents {
        return crate::agent::install(&crate::agent::InstallArgs::defaults(
            args.manifest_path.clone(),
            args.format,
        ));
    }
    if args.ci == Some(Ci::Github) {
        console::write_stdout(github_workflow().trim_end())
            .map_err(|err| CliError::output(&err))?;
        return Ok(EXIT_OK);
    }
    let progress = Progress::new(args.quiet);
    progress.step("Running each static check");
    let scratch = temp_dir()?;
    let probe = scratch.path().join("probe.json");
    let first = run_check(args, &probe, runner::spec::Limits::default())?;
    let root = first.workspace.root.as_std_path();
    let limits = limits(&first);
    let merged = merge(root, &limits)?;
    let tables = fallow_tables(&merged.doc);
    let mut findings = None;
    let mut written = false;
    let baseline = configured_baseline(&merged.doc);
    let path = crate::scope::resolve_baseline_key(root, &baseline)?;
    if args.write {
        if fs::symlink_metadata(&path).is_ok() {
            console::warn(&format!(
                "kept the baseline `{baseline}` that exists. Run `cargo fallow check \
                 --save-baseline {baseline}` to save the current findings."
            ));
        } else {
            // Apply the new limits in memory. A failed baseline must not
            // leave a manifest that requires a missing file.
            progress.step("Saving the findings with the new limits");
            let saved = scratch.path().join("saved.json");
            run_check(args, &saved, merged.new_limits)?;
            let text = crate::fsio::read_bounded(&saved, crate::baseline::MAX_BASELINE_BYTES)
                .map_err(|err| {
                    CliError::new(
                        ErrorCode::OutputFailed,
                        format!("cannot read the saved baseline: {err}"),
                    )
                })?;
            findings = Some(baseline_entries(&text)?);
            // The folder can change while the checks run.
            let path = crate::scope::resolve_baseline_key(root, &baseline)?;
            write_baseline(&path, text.as_bytes())?;
        }
        written = merged.write(root)? || findings.is_some();
    }
    let report = InitReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: 1,
        kind: "init",
        version: TOOL_VERSION,
        type_aware: NO_TYPE_ANALYSIS,
        tables,
        baseline,
        baseline_findings: findings,
        written,
    };
    let text = match args.format {
        Format::Json => pretty(&report)?,
        _ => human(&report, args.write),
    };
    console::write_stdout(text.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(EXIT_OK)
}

/// The limits at the current maximum of the run, never under the defaults.
fn limits(report: &runner::Report) -> Limits {
    let (cyclomatic, cognitive) = match report
        .facts(CheckName::Complexity)
        .map(|facts| &facts.detail)
    {
        Some(crate::section::Detail::Complexity {
            worst_cyclomatic,
            worst_cognitive,
            ..
        }) => (*worst_cyclomatic, *worst_cognitive),
        _ => (None, None),
    };
    let percentage = match report.facts(CheckName::Dupes).map(|facts| &facts.detail) {
        Some(crate::section::Detail::Dupes {
            duplication_percentage,
        }) => *duplication_percentage,
        _ => 0.0,
    };
    limits_of(cyclomatic, cognitive, percentage)
}

/// The limits for the worst complexity counts and the duplication percentage,
/// never under the defaults.
fn limits_of(cyclomatic: Option<u32>, cognitive: Option<u32>, percentage: f64) -> Limits {
    Limits {
        max_cyclomatic: cyclomatic.unwrap_or(0).max(DEFAULT_CYCLOMATIC),
        max_cognitive: cognitive.unwrap_or(0).max(DEFAULT_COGNITIVE),
        // One decimal up, so the current percentage passes.
        threshold: (percentage * 10.0).ceil() / 10.0,
    }
}

/// The `[workspace.metadata.fallow]` tables of `doc` as TOML text, in the
/// order of the manifest.
fn fallow_tables(doc: &DocumentMut) -> String {
    let mut out = DocumentMut::new();
    if let Some(fallow) = doc
        .get("workspace")
        .and_then(|item| item.get("metadata"))
        .and_then(|item| item.get("fallow"))
    {
        let mut metadata = Table::new();
        metadata.set_implicit(true);
        metadata.insert("fallow", fallow.clone());
        let mut workspace = Table::new();
        workspace.set_implicit(true);
        workspace.insert("metadata", Item::Table(metadata));
        out.insert("workspace", Item::Table(workspace));
    }
    let mut text = out.to_string().trim().to_owned();
    text.push('\n');
    text
}

/// A temporary directory for scratch baseline files.
///
/// `check --save-baseline` replaces the target path with a rename, which fails
/// with `Access is denied` on Windows when an open `NamedTempFile` handle holds
/// the target path.
fn temp_dir() -> Result<tempfile::TempDir, CliError> {
    tempfile::tempdir().map_err(|err| {
        CliError::new(
            ErrorCode::OutputFailed,
            format!("cannot make a temporary directory: {err}"),
        )
    })
}

/// Runs each check with no gate and saves the findings to `save_to`, as a
/// baseline of `check`. The `--save-baseline` flag also keeps the run from
/// reading a configured baseline.
fn run_check(
    args: &InitArgs,
    save_to: &Path,
    limits: runner::spec::Limits,
) -> Result<runner::Report, CliError> {
    runner::run(&RunSpec {
        limits,
        manifest_path: args.manifest_path.clone(),
        cargo_flags: args.cargo.flags(),
        quiet: true,
        scope: ScopeArgs {
            save_baseline: Some(save_to.to_path_buf()),
            ..ScopeArgs::default()
        },
        ..RunSpec::new("check", CheckName::ALL.to_vec())
    })
}

/// The root manifest with the tables of `init` added.
struct Merged {
    /// The text of the manifest before the edit.
    before: String,
    /// The manifest after the edit.
    doc: DocumentMut,
    /// Only new complexity limits change the findings. The duplication
    /// threshold affects only the gate.
    new_limits: runner::spec::Limits,
}

impl Merged {
    /// Writes the manifest when the edit changed it. Returns true when the
    /// manifest changed.
    fn write(&self, root: &Path) -> Result<bool, CliError> {
        let new = self.doc.to_string();
        if new == self.before {
            return Ok(false);
        }
        let manifest = root.join("Cargo.toml");
        crate::fsio::write_atomic(&manifest, new.as_bytes())
            .map_err(|err| failed(&manifest, &err))?;
        Ok(true)
    }
}

/// Adds the tables to the root manifest in memory. A key that exists keeps
/// its value.
fn merge(root: &Path, limits: &Limits) -> Result<Merged, CliError> {
    let manifest = root.join("Cargo.toml");
    let before = fs::read_to_string(&manifest).map_err(|err| failed(&manifest, &err))?;
    let mut doc: DocumentMut = before.parse().map_err(|err| {
        CliError::new(
            ErrorCode::InvalidConfig,
            format!("the root Cargo.toml does not parse: {err}"),
        )
    })?;
    let fallow = table(&mut doc, &["workspace", "metadata", "fallow"])?;
    keep_or_set(fallow, "baseline", value(BASELINE_FILE));
    let complexity = table(&mut doc, &["workspace", "metadata", "fallow", "complexity"])?;
    let mut add_limit = |key: &str, limit: u32| {
        keep_or_set(complexity, key, value(i64::from(limit))).then_some(limit)
    };
    let new_limits = runner::spec::Limits {
        max_cyclomatic: add_limit("max-cyclomatic", limits.max_cyclomatic),
        max_cognitive: add_limit("max-cognitive", limits.max_cognitive),
    };
    let dupes = table(&mut doc, &["workspace", "metadata", "fallow", "dupes"])?;
    keep_or_set(dupes, "threshold", value(limits.threshold));
    Ok(Merged {
        before,
        doc,
        new_limits,
    })
}

/// The number of entries in the baseline. A clone group has
/// one entry, so the number can be lower than the number of findings.
fn baseline_entries(text: &str) -> Result<usize, CliError> {
    let file: crate::baseline::File =
        serde_json::from_str(text).map_err(|err| CliError::output(&std::io::Error::other(err)))?;
    Ok(file.findings.len())
}

/// The `baseline` key of the root manifest after the edit.
fn configured_baseline(doc: &DocumentMut) -> String {
    doc.get("workspace")
        .and_then(|item| item.get("metadata"))
        .and_then(|item| item.get("fallow"))
        .and_then(|item| item.get("baseline"))
        .and_then(Item::as_str)
        .unwrap_or(BASELINE_FILE)
        .to_owned()
}

/// Writes the saved findings to a new baseline file. `create_new` does not
/// follow a link at the path.
fn write_baseline(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| failed(path, &err))?;
    std::io::Write::write_all(&mut file, bytes).map_err(|err| failed(path, &err))
}

/// The table at `path`, made when it is missing. The parent tables stay
/// implicit, so the manifest gets no empty `[workspace.metadata]` header.
fn table<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut Table, CliError> {
    let mut current = doc.as_table_mut();
    for (depth, key) in path.iter().enumerate() {
        let last = depth + 1 == path.len();
        let item = current.entry(key).or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(!last);
            Item::Table(table)
        });
        current = item.as_table_mut().ok_or_else(|| {
            CliError::new(
                ErrorCode::InvalidConfig,
                format!(
                    "`{}` in the root Cargo.toml is not a table",
                    path[..=depth].join(".")
                ),
            )
        })?;
    }
    Ok(current)
}

/// Returns true if the table needed a new key.
fn keep_or_set(table: &mut Table, key: &str, item: Item) -> bool {
    if table.contains_key(key) {
        return false;
    }
    table.insert(key, item);
    true
}

fn failed(path: &Path, err: &std::io::Error) -> CliError {
    CliError::new(
        ErrorCode::OutputFailed,
        format!("cannot write `{}`: {err}", path.display()),
    )
}

fn human(report: &InitReport, write: bool) -> String {
    let mut text = String::new();
    if write {
        let what = if report.written {
            "added the tables to Cargo.toml and wrote the baseline"
        } else {
            "changed nothing: Cargo.toml and the baseline are up to date"
        };
        let _ = writeln!(text, "cargo fallow init: {what}\n");
    } else {
        let _ = writeln!(
            text,
            "# The tables after `cargo fallow init --write`. A key that Cargo.toml has keeps its value."
        );
    }
    text.push_str(&printable_lines(&report.tables));
    let baseline = printable(&report.baseline);
    let _ = match (write, report.baseline_findings) {
        (_, Some(findings)) => writeln!(
            text,
            "\n# The baseline `{baseline}` holds {findings} entries for the current findings, so the\n\
             # first `cargo fallow check --fail-on-issues` passes. A new finding fails it.\n\
             # For pull requests or local branches, run one changed-scope pass:\n\
             #   cargo fallow check --changed-since origin/main --fail-on-issues"
        ),
        (true, None) => writeln!(
            text,
            "\n# The baseline `{baseline}` exists, so the command kept it as it was.\n\
             # Run one single-pass gate on the workspace or only on changed files:\n\
             #   cargo fallow check --fail-on-issues\n\
             #   cargo fallow check --changed-since origin/main --fail-on-issues"
        ),
        (false, None) => writeln!(
            text,
            "\n# `cargo fallow init --write` also saves the current findings to `{baseline}`,\n\
             # so the first `cargo fallow check --fail-on-issues` passes. A new finding fails it.\n\
             # For pull requests or local branches, run one changed-scope pass:\n\
             #   cargo fallow check --changed-since origin/main --fail-on-issues"
        ),
    };
    text
}

/// A GitHub Actions workflow that runs `check` on each pull request and push.
fn github_workflow() -> String {
    "# .github/workflows/cargo-fallow.yml
# Pin each action to a commit before you use this file.
name: cargo-fallow
on:
  pull_request:
  push:
    branches: [main]
permissions:
  contents: read
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          persist-credentials: false
          fetch-depth: 0
      - uses: dtolnay/rust-toolchain@stable
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: check
          auto-changed-since: 'true'
"
    .to_owned()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        max_cyclomatic: 31,
        max_cognitive: 15,
        threshold: 3.5,
    };

    #[test]
    fn the_printed_tables_parse_and_hold_the_limits() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers = []\n")
            .expect("write the manifest");
        let merged = merge(dir.path(), &LIMITS).expect("the merge works");
        let doc: DocumentMut = fallow_tables(&merged.doc)
            .parse()
            .expect("the tables parse");
        let fallow = &doc["workspace"]["metadata"]["fallow"];
        assert_eq!(fallow["baseline"].as_str(), Some(BASELINE_FILE));
        assert_eq!(
            fallow["complexity"]["max-cyclomatic"].as_integer(),
            Some(31)
        );
        assert!(fallow.get("size").is_none());
        assert_eq!(fallow["dupes"]["threshold"].as_float(), Some(3.5));
        assert!(doc.get("package").is_none());
    }

    #[test]
    fn limits_take_the_maximum_and_keep_the_defaults() {
        assert_eq!(limits_of(Some(31), Some(9), 3.42), LIMITS);
        let empty = limits_of(None, None, 0.0);
        assert_eq!(empty.max_cyclomatic, DEFAULT_CYCLOMATIC);
        assert_eq!(empty.max_cognitive, DEFAULT_COGNITIVE);
        assert!(empty.threshold.abs() < f64::EPSILON);
    }

    #[test]
    fn a_second_write_changes_nothing_and_a_kept_key_stays() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let manifest = "[workspace]\nmembers = []\n\n[workspace.metadata.fallow.complexity]\nmax-cyclomatic = 50 # kept\n";
        fs::write(dir.path().join("Cargo.toml"), manifest).expect("write the manifest");
        let limits = merge(dir.path(), &LIMITS).expect("merge").new_limits;
        assert_eq!(limits.max_cyclomatic, None);
        assert_eq!(limits.max_cognitive, Some(LIMITS.max_cognitive));
        let write = || {
            merge(dir.path(), &LIMITS)
                .and_then(|merged| merged.write(dir.path()))
                .expect("the write works")
        };
        assert!(write());
        let first = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
        assert!(first.contains("max-cyclomatic = 50 # kept"), "{first}");
        assert!(first.contains("max-cognitive = 15"), "{first}");
        assert!(!first.contains("[workspace.metadata]\n"), "{first}");
        assert!(!write());
        let second = fs::read_to_string(dir.path().join("Cargo.toml")).expect("read the manifest");
        assert_eq!(first, second);
        assert_eq!(
            configured_baseline(&merge(dir.path(), &LIMITS).expect("a merge").doc),
            BASELINE_FILE
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_baseline_path_is_not_followed() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let target = dir.path().join("elsewhere.txt");
        let link = dir.path().join(BASELINE_FILE);
        std::os::unix::fs::symlink(&target, &link).expect("make a link");
        assert!(write_baseline(&link, b"{}").is_err());
        assert!(!target.exists(), "the write followed the link");
    }
}
