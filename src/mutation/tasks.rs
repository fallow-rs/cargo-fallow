//! Read-only task extraction from a saved mutation JSON report
//! (`cargo fallow mutation tasks`).

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::mutation::report::LANGUAGE;
use crate::mutation::run::{file_selected, shell_word};
use crate::mutation::saved::{self, SavedMutant};
use crate::mutation::status::Status;
use crate::mutation::verdicts::VerdictMap;
use crate::report::{PROTOCOL_VERSION, SCHEMA_VERSION, TOOL_VERSION};

/// The `kind` of a mutation tasks report.
pub const TASKS_KIND: &str = "mutation-tasks";

/// Options for `cargo fallow mutation tasks`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Path to a saved `cargo fallow mutation --format json` report.
    pub from_report: PathBuf,
    /// Optional verdict document to dismiss equivalent or ignored mutants.
    pub verdicts: Option<PathBuf>,
    /// Maximum number of tasks to emit.
    pub limit: Option<usize>,
    /// Optional file or folder filters (workspace-relative).
    pub files: Vec<String>,
    /// Whether `no_coverage` mutants are included alongside `survived` mutants.
    pub include_no_coverage: bool,
    /// Output format (`human` or `json`).
    pub format: Format,
}

/// Summary counts of a mutation tasks report.
#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct MutationTasksSummary {
    /// Total open tasks matching the filters before `--limit`.
    pub total_tasks: usize,
    /// Number of tasks emitted in `tasks` (after `--limit`).
    pub shown_tasks: usize,
    /// Open `survived` mutants matching the filters.
    pub survivors: usize,
    /// Open `no_coverage` mutants matching the filters.
    pub no_coverage: usize,
    /// `no_coverage` mutants excluded by `--include-no-coverage=false`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub uncovered_excluded: usize,
    /// Mutants dismissed by `--verdicts` or recorded with a verdict.
    pub verdict_dismissed: usize,
    /// Total mutants in the saved report.
    pub total_mutants: usize,
    /// Mutation score in percent after applying verdicts, or `null` without test results.
    pub score: Option<f64>,
}

/// One actionable mutation task for a developer or agent.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct MutationTask {
    /// Stable 16-hex-digit mutant id.
    pub id: String,
    /// Workspace-relative file path.
    pub file: String,
    /// Enclosing item path in the file, outermost first.
    pub item: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based byte column.
    pub column: usize,
    /// Operator name.
    pub operator: String,
    /// Original source snippet.
    pub original: String,
    /// Replacement source snippet.
    pub replacement: String,
    /// Current mutant status (`survived` or `no_coverage`).
    pub status: Status,
    /// Tests known to cover this mutant site, sorted.
    pub covering_tests: Vec<String>,
    /// Shell-safe command to recheck this mutant after writing a test.
    pub recheck_command: String,
}

/// JSON report emitted by `cargo fallow mutation tasks`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct MutationTasksReport {
    /// Shared report protocol version.
    pub protocol_version: u32,
    /// Report schema version.
    pub schema_version: u32,
    /// `cargo-fallow` version.
    pub version: &'static str,
    /// Always `mutation-tasks`.
    pub kind: &'static str,
    /// Always `rust`.
    pub language: &'static str,
    /// Package name from the saved report.
    pub package: String,
    /// Package version from the saved report.
    pub package_version: String,
    /// Task and mutant summary counts.
    pub summary: MutationTasksSummary,
    /// Deterministically ordered list of open mutation tasks.
    pub tasks: Vec<MutationTask>,
}

/// Builds a [`MutationTasksReport`] without compiling code or running tests.
pub fn run(options: &Options) -> Result<MutationTasksReport, CliError> {
    if options.limit == Some(0) {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--limit` must be at least 1",
        ));
    }
    let mut report = saved::load(&options.from_report)?;
    validate_file_filters(&options.files, &report.mutants)?;
    let verdicts = options
        .verdicts
        .as_deref()
        .map(|path| VerdictMap::load(path, None))
        .transpose()?;
    if let Some(map) = &verdicts {
        saved::apply_verdicts(&mut report.mutants, map);
    }

    let verdict_dismissed = report
        .mutants
        .iter()
        .filter(|mutant| mutant.verdict.is_some())
        .count();
    let total_mutants = report.mutants.len();
    let score = saved::compute_score(&report.mutants);

    let uncovered_excluded = if options.include_no_coverage {
        0
    } else {
        report
            .mutants
            .iter()
            .filter(|mutant| {
                mutant.status == Status::NoCoverage && file_selected(&options.files, &mutant.file)
            })
            .count()
    };

    let mut open: Vec<&SavedMutant> = report
        .mutants
        .iter()
        .filter(|mutant| {
            let open_status = mutant.status == Status::Survived
                || (options.include_no_coverage && mutant.status == Status::NoCoverage);
            open_status && file_selected(&options.files, &mutant.file)
        })
        .collect();

    open.sort_by(|left, right| {
        (&left.file, left.line, left.column, &left.id).cmp(&(
            &right.file,
            right.line,
            right.column,
            &right.id,
        ))
    });

    let survivors = open
        .iter()
        .filter(|mutant| mutant.status == Status::Survived)
        .count();
    let no_coverage = open
        .iter()
        .filter(|mutant| mutant.status == Status::NoCoverage)
        .count();
    let total_tasks = open.len();

    let tasks = build_tasks(open, options);
    let shown_tasks = tasks.len();
    Ok(MutationTasksReport {
        protocol_version: PROTOCOL_VERSION,
        schema_version: SCHEMA_VERSION,
        version: TOOL_VERSION,
        kind: TASKS_KIND,
        language: LANGUAGE,
        package: report.package,
        package_version: report.package_version,
        summary: MutationTasksSummary {
            total_tasks,
            shown_tasks,
            survivors,
            no_coverage,
            uncovered_excluded,
            verdict_dismissed,
            total_mutants,
            score,
        },
        tasks,
    })
}

fn build_tasks(open: Vec<&SavedMutant>, options: &Options) -> Vec<MutationTask> {
    let report_arg = shell_word(&options.from_report.to_string_lossy());
    let verdicts_flag = options
        .verdicts
        .as_ref()
        .map_or_default(|path| format!(" --verdicts {}", shell_word(&path.to_string_lossy())));
    open.into_iter()
        .take(options.limit.unwrap_or(usize::MAX))
        .map(|mutant| {
            let mut covering = mutant.covering_tests.clone();
            covering.sort_unstable();
            covering.dedup();
            MutationTask {
                id: mutant.id.clone(),
                file: mutant.file.clone(),
                item: mutant.item.clone(),
                line: mutant.line,
                column: mutant.column,
                operator: mutant.operator.clone(),
                original: mutant.original.clone(),
                replacement: mutant.replacement.clone(),
                status: mutant.status,
                covering_tests: covering,
                recheck_command: format!(
                    "cargo fallow mutation recheck --from-report {report_arg}{verdicts_flag} --id {}",
                    mutant.id
                ),
            }
        })
        .collect()
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
const fn is_zero(count: &usize) -> bool {
    *count == 0
}

fn validate_file_filters(files: &[String], mutants: &[SavedMutant]) -> Result<(), CliError> {
    for raw in files {
        let path = Path::new(raw);
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--file {raw}` must be a relative path inside the workspace"),
            )
            .with_help("Pass a workspace-relative path, for example `src/lib.rs`."));
        }
        let one = std::slice::from_ref(raw);
        if !mutants.is_empty()
            && !mutants
                .iter()
                .any(|mutant| file_selected(one, &mutant.file))
        {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!("`--file {raw}` matches no file in the saved report"),
            )
            .with_help("Pass a workspace-relative file or folder present in the saved report."));
        }
    }
    Ok(())
}

/// Renders a [`MutationTasksReport`] as a compact, numbered agent-ready list.
pub fn render_human(report: &MutationTasksReport) -> String {
    let mut out = String::new();
    let summary = &report.summary;
    if report.tasks.is_empty() {
        render_empty_human(&mut out, summary);
        return out;
    }

    render_header(&mut out, summary);
    for (index, task) in report.tasks.iter().enumerate() {
        render_task_item(&mut out, index + 1, task);
    }
    out
}

fn render_empty_human(out: &mut String, summary: &MutationTasksSummary) {
    if summary.uncovered_excluded > 0 {
        let noun = if summary.uncovered_excluded == 1 {
            "mutant"
        } else {
            "mutants"
        };
        let _ = writeln!(
            out,
            "No open survivor tasks ({} uncovered {noun} excluded by `--include-no-coverage=false`).",
            summary.uncovered_excluded
        );
    } else {
        out.push_str("No open mutation tasks: no mutant survived and each mutant has coverage.\n");
    }
    if summary.verdict_dismissed > 0 {
        let noun = if summary.verdict_dismissed == 1 {
            "mutant"
        } else {
            "mutants"
        };
        let _ = writeln!(
            out,
            "Verdicts dismissed {} {noun}.",
            summary.verdict_dismissed
        );
    }
}

fn render_header(out: &mut String, summary: &MutationTasksSummary) {
    let mut parts = Vec::new();
    if summary.survivors > 0 {
        parts.push(format!("{} survived", summary.survivors));
    }
    if summary.no_coverage > 0 {
        parts.push(format!("{} without coverage", summary.no_coverage));
    }
    let _ = write!(
        out,
        "Mutation tasks: {} open ({})",
        summary.total_tasks,
        parts.join(", ")
    );
    if summary.verdict_dismissed > 0 {
        let _ = write!(out, "; {} dismissed by verdict", summary.verdict_dismissed);
    }
    if summary.shown_tasks < summary.total_tasks {
        let _ = write!(
            out,
            " (showing {} of {})",
            summary.shown_tasks, summary.total_tasks
        );
    }
    out.push_str("\n\n");
    out.push_str(
        "Each item is a small code change that no test detected. Write a test that passes on the \
         current code and fails on the changed code. Dismiss equivalent mutants with `--verdicts`.\n",
    );
}

fn render_task_item(out: &mut String, number: usize, task: &MutationTask) {
    let status = match task.status {
        Status::NoCoverage => "no test reaches it",
        _ => "survived",
    };
    let _ = write!(
        out,
        "\n{number}. {}:{}:{}",
        printable(&task.file),
        task.line,
        task.column
    );
    if !task.item.is_empty() {
        let _ = write!(out, ", {}", printable(&task.item));
    }
    let _ = writeln!(out, " ({status}) [{}]", task.id);
    let _ = writeln!(
        out,
        "   {}: `{}` -> `{}`",
        printable(&task.operator),
        printable(&task.original),
        printable(&task.replacement)
    );
    if !task.covering_tests.is_empty() {
        let _ = writeln!(
            out,
            "   tests: {}",
            printable(&task.covering_tests.join(", "))
        );
    }
    let _ = writeln!(out, "   recheck: {}", task.recheck_command);
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn write_sample_report(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("report.json");
        let report = json!({
            "protocol_version": 1,
            "schema_version": 1,
            "version": "0.10.0",
            "kind": "mutation",
            "language": "rust",
            "package": "demo",
            "package_version": "0.1.0",
            "mutants": [
                {
                    "id": "bbbbbbbbbbbbbbbb",
                    "tier": "schema",
                    "operator": "relational-operator",
                    "file": "src/b.rs",
                    "item": "fn second",
                    "line": 10,
                    "column": 5,
                    "original": "x > 1",
                    "replacement": ">=",
                    "status": "no_coverage",
                    "covering_tests": []
                },
                {
                    "id": "aaaaaaaaaaaaaaaa",
                    "tier": "schema",
                    "operator": "relational-operator",
                    "file": "src/a.rs",
                    "item": "fn first",
                    "line": 4,
                    "column": 5,
                    "original": "a == 1",
                    "replacement": "!=",
                    "status": "survived",
                    "covering_tests": ["demo::demo tests::smoke"]
                },
                {
                    "id": "cccccccccccccccc",
                    "tier": "schema",
                    "operator": "relational-operator",
                    "file": "src/a.rs",
                    "item": "fn killed",
                    "line": 2,
                    "column": 5,
                    "original": "a == 0",
                    "replacement": "!=",
                    "status": "killed",
                    "killed_by": "demo::demo tests::exact"
                }
            ]
        });
        fs::write(&path, report.to_string()).expect("write sample report");
        path
    }

    #[test]
    fn extracts_ordered_tasks_with_filters_limit_and_verdicts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report_path = write_sample_report(dir.path());
        let verdicts_path = dir.path().join("verdicts.json");
        fs::write(
            &verdicts_path,
            r#"{
                "schema_version": 1,
                "verdicts": [
                    {
                        "id": "bbbbbbbbbbbbbbbb",
                        "verdict": "ignore",
                        "reason": "platform-only code path"
                    }
                ]
            }"#,
        )
        .expect("write verdicts");

        let full = run(&Options {
            from_report: report_path.clone(),
            verdicts: None,
            limit: None,
            files: Vec::new(),
            include_no_coverage: true,
            format: Format::Json,
        })
        .expect("tasks succeed");
        assert_eq!(full.summary.total_tasks, 2);
        assert_eq!(full.summary.survivors, 1);
        assert_eq!(full.summary.no_coverage, 1);
        assert_eq!(full.tasks[0].id, "aaaaaaaaaaaaaaaa");
        assert_eq!(full.tasks[1].id, "bbbbbbbbbbbbbbbb");
        assert_eq!(full.tasks[0].covering_tests, ["demo::demo tests::smoke"]);
        assert!(
            full.tasks[0]
                .recheck_command
                .contains("cargo fallow mutation recheck --from-report")
        );

        let human = render_human(&full);
        assert!(human.contains("1. src/a.rs:4:5, fn first (survived) [aaaaaaaaaaaaaaaa]"));
        assert!(human.contains("tests: demo::demo tests::smoke"));
        assert!(human.contains("recheck: cargo fallow mutation recheck"));

        let limited = run(&Options {
            from_report: report_path.clone(),
            verdicts: None,
            limit: Some(1),
            files: Vec::new(),
            include_no_coverage: true,
            format: Format::Json,
        })
        .expect("limited tasks succeed");
        assert_eq!(limited.summary.total_tasks, 2);
        assert_eq!(limited.summary.shown_tasks, 1);
        assert_eq!(limited.tasks.len(), 1);

        let with_verdicts = run(&Options {
            from_report: report_path,
            verdicts: Some(verdicts_path),
            limit: None,
            files: vec!["src/a.rs".to_owned()],
            include_no_coverage: true,
            format: Format::Json,
        })
        .expect("verdict tasks succeed");
        assert_eq!(with_verdicts.summary.verdict_dismissed, 1);
        assert_eq!(with_verdicts.summary.total_tasks, 1);
        assert_eq!(with_verdicts.tasks[0].id, "aaaaaaaaaaaaaaaa");
    }
}
