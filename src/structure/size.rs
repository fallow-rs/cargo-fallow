//! File and function size.
//!
//! The rule is the same as `scripts/check-file-size.mjs` in fallow, for `.rs`
//! files: a file over the line limit must not grow, and a new file must not be
//! over it. A file in a `tests`, `test`, `snapshots` or `__snapshots__` folder,
//! a `tests.rs` file, a `*_test.rs` or `*_tests.rs` file, and a file with a
//! generator header or an `@generated` comment are not checked. Test files
//! grow with each test, and a generator writes the other files.
//!
//! The growth rule needs an old version: `--base <ref>` compares HEAD with the
//! merge base, and `--staged` compares the index with HEAD. Without one, the
//! check only reports the hotspots: the files over the line limit and the
//! functions over the function line limit.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fallow_report_protocol::{GateOutcome, GateStatus};
use serde::Serialize;

use crate::console::printable;
use crate::error::CliError;
use crate::finding::{self as shared, Category, Draft, Impact, Location, Severity};
use crate::gates::count_gate;
use crate::modules::matches_prefix;
use crate::report::RustGateName as Gate;
use crate::scope::Scope;
use crate::section::{Checked, Facts, Section};
use crate::source_set::{has_generated_marker, is_generated};
use crate::structure::config;
use crate::structure::git::{self, Change, Changes, NewVersion};
use crate::structure::report::{Action, Report, plural, shared_actions};
use crate::structure::source::{Loaded, Skipped, count_lines};
use crate::workspace::Workspace;

/// The folders whose files the growth rule skips.
const SKIPPED_FOLDERS: [&str; 4] = ["tests", "test", "snapshots", "__snapshots__"];
/// The number of hotspots that the human output lists.
const HUMAN_HOTSPOTS: usize = 20;

/// True for a `.rs` file that the rule checks: not in a test or snapshot
/// folder, and not a test file.
pub fn is_checked_path(path: &str) -> bool {
    let mut segments: Vec<&str> = path.split('/').collect();
    let Some(name) = segments.pop() else {
        return false;
    };
    let rust = std::path::Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"));
    if !rust
        || segments
            .iter()
            .any(|segment| SKIPPED_FOLDERS.contains(segment))
    {
        return false;
    }
    !(name == "tests.rs" || name.ends_with("_test.rs") || name.ends_with("_tests.rs"))
}

/// The kind of a growth finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(rename = "SizeKind")]
pub enum Kind {
    /// A file over the limit has more lines than its old version.
    GrownFile,
    /// A new file is over the limit.
    NewLargeFile,
}

#[cfg(test)]
impl Kind {
    /// Each kind.
    pub const ALL: [Self; 2] = [Self::GrownFile, Self::NewLargeFile];
}

/// A file that the growth rule rejects.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SizeFinding")]
pub struct Finding {
    /// The kind.
    pub kind: Kind,
    /// The file.
    pub path: String,
    /// The line count now.
    pub lines: u32,
    /// The line count of the old version, or `None` for a new file.
    pub previous: Option<u32>,
    /// The path of the old version, when a rename changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// The message.
    pub message: String,
    /// The next steps.
    pub actions: Vec<Action>,
}

/// A file over the line limit.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct LargeFile {
    /// The file.
    pub path: String,
    /// The line count.
    pub lines: u32,
}

/// A function over the function line limit.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct LargeFunction {
    /// The file.
    pub path: String,
    /// The function name.
    pub name: String,
    /// The line of the name.
    pub line: u32,
    /// The lines of the function.
    pub line_count: u32,
}

/// The summary of a size run.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[schemars(rename = "SizeSummary")]
pub struct Summary {
    /// The file line limit.
    pub max_file_lines: u32,
    /// The function line limit.
    pub max_function_lines: u32,
    /// The old version of the growth rule, or `None` without `--base` and
    /// `--staged`.
    pub compared_with: Option<String>,
    /// The changed `.rs` files that the growth rule checked.
    pub checked_changes: usize,
    /// The parsed files.
    pub files: usize,
    /// The checked files over the line limit, largest first.
    pub large_files: Vec<LargeFile>,
    /// The functions over the function line limit, largest first.
    pub large_functions: Vec<LargeFunction>,
    /// The files that the check skips, with the reason: a file that did not
    /// parse, or a changed path that is not UTF-8 text.
    pub skipped_files: Vec<Skipped>,
}

/// The inputs of one size check.
pub struct Inputs<'a> {
    /// The workspace.
    pub workspace: &'a Workspace,
    /// The source files, with their functions.
    pub loaded: &'a Loaded,
    /// The settings.
    pub settings: &'a config::Size,
    /// The findings that the report keeps.
    pub scope: &'a Scope,
    /// The changes for the growth rule, or `None` without an old version.
    pub changes: Option<&'a Changes>,
    /// True when a growth finding fails the run.
    pub enforced: bool,
}

/// Measures the files and functions, and applies the growth rule to the
/// changes.
pub fn section(inputs: &Inputs<'_>) -> Result<Checked<Report<Summary, Finding>>, CliError> {
    let Inputs {
        workspace,
        loaded,
        settings,
        changes,
        enforced,
        scope,
    } = *inputs;
    let root = workspace.root.as_std_path();
    let mut large_files: Vec<LargeFile> = loaded
        .files
        .iter()
        .filter(|file| is_checked_path(&file.path) && !file.skip_metrics)
        .filter(|file| !matches_prefix(&file.path, &settings.exclude))
        .filter(|file| file.lines > settings.max_file_lines)
        .filter(|file| scope.keeps(&file.path))
        .map(|file| LargeFile {
            path: file.path.clone(),
            lines: file.lines,
        })
        .collect();
    large_files.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.path.cmp(&b.path)));
    let mut large_functions: Vec<LargeFunction> = loaded
        .files
        .iter()
        .filter(|file| !matches_prefix(&file.path, &settings.exclude))
        .filter(|file| scope.keeps(&file.path))
        .flat_map(|file| {
            file.functions
                .iter()
                .filter(|function| function.line_count() > settings.max_function_lines)
                .map(|function| LargeFunction {
                    path: file.path.clone(),
                    name: function.name.clone(),
                    line: function.line,
                    line_count: function.line_count(),
                })
        })
        .collect();
    large_functions.sort_by(|a, b| {
        b.line_count
            .cmp(&a.line_count)
            .then_with(|| (&a.path, a.line).cmp(&(&b.path, b.line)))
    });
    let (findings, checked) = match changes {
        Some(changes) => growth(root, changes, settings, scope)?,
        None => (Vec::new(), 0),
    };
    let mut skipped_files = loaded.skipped_files();
    skipped_files.extend(
        changes
            .iter()
            .flat_map(|changes| &changes.skipped)
            .map(|path| Skipped {
                path: path.clone(),
                reason: "the changed path is not UTF-8 text, so the growth rule cannot check it"
                    .to_owned(),
            }),
    );
    skipped_files.sort();
    let summary = Summary {
        max_file_lines: settings.max_file_lines,
        max_function_lines: settings.max_function_lines,
        compared_with: changes.map(|changes| changes.label.clone()),
        checked_changes: checked,
        files: loaded.files.len(),
        large_files,
        large_functions,
        skipped_files,
    };
    let mut report = Report::new("size", summary, findings);
    let mut findings = shared_findings(&report);
    report.retain_baseline(scope, &mut findings);
    let outcome = if changes.is_some() {
        let counted = report
            .findings
            .iter()
            .filter(|finding| scope.counts_for_gate(&[rule(finding.kind)], true))
            .count();
        count_gate(counted, enforced)
    } else {
        GateOutcome::new(GateStatus::Skipped, false)
    };
    report.gate_outcomes.insert(Gate::FileGrowth, outcome);
    let facts = Facts::new(report.kind, report.total_issues);
    let gates = report.gate_outcomes.clone();
    Ok(Checked {
        report,
        section: Section {
            findings,
            facts,
            gates,
        },
    })
}

pub const fn rule(kind: Kind) -> &'static str {
    match kind {
        Kind::GrownFile => "grown-file",
        Kind::NewLargeFile => "new-large-file",
    }
}

/// The findings in the shared shape. The id uses the rule and the file.
fn shared_findings(report: &Report<Summary, Finding>) -> Vec<shared::Finding> {
    report
        .findings
        .iter()
        .map(|finding| {
            shared::Finding::new(Draft {
                check: "size",
                rule: rule(finding.kind),
                severity: Severity::Error,
                message: finding.message.clone(),
                location: Location::at(finding.path.clone(), 1, 1),
                identity: &[&finding.path],
                category: Category::Complexity,
                impact: Impact::Minor,
            })
            .with_actions(shared_actions(&finding.actions))
        })
        .collect()
}

/// The growth findings in the scope and the number of checked changes. The rule
/// reads old blobs only for files over the limit, because a partial clone
/// fetches each missing blob over the network.
fn growth(
    root: &std::path::Path,
    changes: &Changes,
    settings: &config::Size,
    scope: &Scope,
) -> Result<(Vec<Finding>, usize), CliError> {
    let checked: Vec<&Change> = changes
        .files
        .iter()
        .filter(|change| is_checked_path(&change.path))
        .filter(|change| !matches_prefix(&change.path, &settings.exclude))
        .collect();
    let new_texts = new_texts(root, &checked, &changes.new_version)?;

    let mut candidates: Vec<(&Change, u32)> = Vec::new();
    for (&change, text) in checked.iter().zip(new_texts) {
        let Some(text) = text else {
            continue;
        };
        let Some(lines) = lines_over_limit(&text, settings.max_file_lines) else {
            continue;
        };
        // The comments must come from the version that the rule measures.
        if let NewVersion::Index(_) = changes.new_version {
            scope.read_suppressions_from("size", &change.path, &text);
        }
        candidates.push((change, lines));
    }

    let old_specs: Vec<&str> = candidates
        .iter()
        .flat_map(|(change, _)| change.old_specs.iter().map(String::as_str))
        .collect();
    let blob_root = changes.git_root.as_deref().unwrap_or(root);
    let mut old_blobs = git::blobs(blob_root, None, &old_specs)?.into_iter();

    let mut findings: Vec<Finding> = Vec::new();
    for (change, lines) in candidates {
        let mut previous: Option<u32> = None;
        for _ in &change.old_specs {
            if let Some(old) = old_blobs.next().flatten() {
                previous = previous.max(Some(count_lines(&old)));
            }
        }
        if previous.is_some_and(|old| lines <= old) {
            continue;
        }
        findings.push(finding(
            change,
            lines,
            previous,
            &changes.label,
            settings.max_file_lines,
        ));
    }
    retain_in_scope(&mut findings, root, &changes.new_version, scope)?;
    findings.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((findings, checked.len()))
}

/// The text of the new version of each change.
fn new_texts(
    root: &std::path::Path,
    changes: &[&Change],
    version: &NewVersion,
) -> Result<Vec<Option<String>>, CliError> {
    if *version == NewVersion::WorkTree {
        // The target of a link is another file, with its own check.
        let read = |change: &&Change| {
            let path = root.join(&change.path);
            let is_file = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file());
            is_file.then(|| std::fs::read(path).ok()).flatten()
        };
        return Ok(changes
            .iter()
            .map(|change| Some(String::from_utf8_lossy(&read(change)?).into_owned()))
            .collect());
    }
    let specs: Vec<&str> = changes
        .iter()
        .map(|change| change.new_spec.as_str())
        .collect();
    git::blobs(root, version.index_file(), &specs)
}

/// The line count of a file over `limit`, or `None` for a file in the limit and
/// for a generated file.
fn lines_over_limit(text: &str, limit: u32) -> Option<u32> {
    let lines = count_lines(text);
    (lines > limit && !is_generated(text) && !has_generated_marker(text)).then_some(lines)
}

/// Keeps the growth findings in the scope.
///
/// `--changed-since` reads the working tree, and the growth rule does not. A
/// working file can be equal to the ref when its version in HEAD or in the index
/// is not. So the files that HEAD changed and each staged file are in the scope.
fn retain_in_scope(
    findings: &mut Vec<Finding>,
    root: &std::path::Path,
    new_version: &NewVersion,
    scope: &Scope,
) -> Result<(), CliError> {
    match new_version {
        NewVersion::Head if findings.is_empty() => {}
        NewVersion::Head => {
            let committed = scope.committed_files(root)?;
            findings.retain(|finding| {
                scope.keeps(&finding.path)
                    || (committed.contains(&finding.path) && scope.keeps_package_of(&finding.path))
            });
        }
        NewVersion::Index(_) => findings.retain(|finding| scope.keeps_package_of(&finding.path)),
        NewVersion::WorkTree => findings.retain(|finding| scope.keeps(&finding.path)),
    }
    Ok(())
}

fn finding(change: &Change, lines: u32, previous: Option<u32>, label: &str, limit: u32) -> Finding {
    let path = change.path.clone();
    let renamed = (change.old_path != change.path).then(|| change.old_path.clone());
    let (kind, message) = match previous {
        None => (
            Kind::NewLargeFile,
            format!(
                "{path}: new file with {lines} lines. The limit for a new file is {limit} lines."
            ),
        ),
        Some(old) => {
            let source = renamed.as_ref().map_or_else(
                || label.to_owned(),
                |old_path| format!("{label} ({old_path})"),
            );
            (
                Kind::GrownFile,
                format!(
                    "{path}: {lines} lines, {source} has {old}. A file over {limit} lines must not grow."
                ),
            )
        }
    };
    Finding {
        kind,
        path,
        lines,
        previous,
        old_path: renamed,
        message,
        actions: vec![Action::manual(
            "split-file",
            "Move the new code to a new module, or remove lines from the file in the same change",
        )],
    }
}

/// The human body of the `size` report without its gate block.
pub fn human_body(report: &Report<Summary, Finding>) -> String {
    let summary = &report.summary;
    let mut text = format!(
        "cargo fallow size: {} {}, limits {} lines for a file and {} for a function\n",
        summary.files,
        plural(summary.files, "file", "files"),
        summary.max_file_lines,
        summary.max_function_lines,
    );
    match &summary.compared_with {
        Some(label) => {
            let _ = writeln!(
                text,
                "Growth rule: {} changed {} against {}",
                summary.checked_changes,
                plural(summary.checked_changes, "file", "files"),
                printable(label),
            );
            if report.findings.is_empty() {
                text.push_str("No file over the limit grew\n");
            }
            for finding in &report.findings {
                let _ = writeln!(text, "  {}", printable(&finding.message));
            }
        }
        None => text.push_str(
            "Growth rule: not run. Add `--changed-since <ref>` or `--staged` to `cargo fallow health` or `cargo fallow`.\n",
        ),
    }
    hotspots(
        &mut text,
        "Files over the limit",
        summary
            .large_files
            .iter()
            .map(|file| format!("{} ({} lines)", printable(&file.path), file.lines)),
    );
    hotspots(
        &mut text,
        "Functions over the limit",
        summary.large_functions.iter().map(|function| {
            format!(
                "{}:{} {} ({} lines)",
                printable(&function.path),
                function.line,
                printable(&function.name),
                function.line_count
            )
        }),
    );
    for file in &summary.skipped_files {
        let _ = writeln!(
            text,
            "  skipped {}: {}",
            printable(&file.path),
            printable(&file.reason)
        );
    }
    text
}

fn hotspots(text: &mut String, title: &str, lines: impl ExactSizeIterator<Item = String>) {
    let count = lines.len();
    if count == 0 {
        return;
    }
    let _ = writeln!(text, "{title}: {count}");
    for line in lines.take(HUMAN_HOTSPOTS) {
        let _ = writeln!(text, "  {line}");
    }
    if count > HUMAN_HOTSPOTS {
        let _ = writeln!(
            text,
            "  and {} more. Use `--format json` for the full list.",
            count - HUMAN_HOTSPOTS
        );
    }
}

/// The SARIF rule descriptions of the `size` check.
pub fn sarif_rules() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "grown-file".to_owned(),
            "A file over the line limit grew.".to_owned(),
        ),
        (
            "new-large-file".to_owned(),
            "A new file is over the line limit.".to_owned(),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_paths_skip_tests_snapshots_and_other_extensions() {
        assert!(is_checked_path("crates/a/src/lib.rs"));
        assert!(is_checked_path("src/main.RS"));
        assert!(!is_checked_path("crates/a/tests/it.rs"));
        assert!(!is_checked_path("crates/a/src/test/x.rs"));
        assert!(!is_checked_path("crates/a/src/snapshots/x.rs"));
        assert!(!is_checked_path("src/tests.rs"));
        assert!(!is_checked_path("src/parse_test.rs"));
        assert!(!is_checked_path("src/parse_tests.rs"));
        assert!(!is_checked_path("src/x.mjs"));
        assert!(is_checked_path("src/attests.rs"));
        assert!(is_checked_path("src/tests_util.rs"));
    }

    fn change(path: &str, old_path: &str) -> Change {
        Change {
            path: path.to_owned(),
            old_path: old_path.to_owned(),
            new_spec: String::new(),
            old_specs: Vec::new(),
        }
    }

    #[test]
    fn messages_match_the_script() {
        let grown = finding(
            &change("a.rs", "a.rs"),
            2010,
            Some(2001),
            "merge base abc",
            2000,
        );
        assert_eq!(
            grown.message,
            "a.rs: 2010 lines, merge base abc has 2001. A file over 2000 lines must not grow."
        );
        let renamed = finding(&change("b.rs", "a.rs"), 2010, Some(2001), "HEAD", 2000);
        assert_eq!(
            renamed.message,
            "b.rs: 2010 lines, HEAD (a.rs) has 2001. A file over 2000 lines must not grow."
        );
        let new = finding(&change("c.rs", "c.rs"), 2500, None, "HEAD", 2000);
        assert_eq!(new.kind, Kind::NewLargeFile);
        assert_eq!(
            new.message,
            "c.rs: new file with 2500 lines. The limit for a new file is 2000 lines."
        );
    }
}
