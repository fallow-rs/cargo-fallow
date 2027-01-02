//! Targeted mutant re-execution (`cargo fallow mutation recheck`).
//!
//! Runs only the requested mutant IDs (or all open `survived` and `no_coverage`
//! mutants) from a saved report, merges the newly measured results back into
//! the saved report, and recomputes summary counts and gate outcomes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use fallow_report_protocol::{GateOutcome, GateStatus};
use serde_json::Value;

use crate::console::printable;
use crate::error::{CliError, ErrorCode};
use crate::fsio;
use crate::mutation::report::{GateFlags, MutantRow, Summary};
use crate::mutation::run as mutation_run;
use crate::mutation::saved::{self, SavedMutant};
use crate::mutation::status::Status;
use crate::mutation::verdicts::{VerdictMap, manifest_anchor};
use crate::report::RustGateName;

/// Options for `cargo fallow mutation recheck`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Saved `cargo fallow mutation --format json` report to recheck against.
    pub from_report: PathBuf,
    /// Specific 16-hex-digit mutant IDs to recheck. When empty, rechecks all
    /// open `survived` and `no_coverage` mutants in the report.
    pub ids: Vec<String>,
    /// Optional verdict document applied before selecting open mutants and after merging.
    pub verdicts: Option<PathBuf>,
    /// Optional output paths (`--write-report`, `--json-file`) to write atomically.
    pub write_reports: Vec<PathBuf>,
    /// Base execution options for the mutation engine.
    pub run: mutation_run::Options,
}

/// Before-and-after status of one rechecked mutant.
#[derive(Debug, Clone)]
pub struct RecheckedMutant {
    /// Stable 16-hex-digit id.
    pub id: String,
    /// Workspace-relative file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// Status in the saved report before recheck.
    pub previous: Status,
    /// Status measured by the recheck.
    pub current: Status,
}

/// Result of a `mutation recheck` execution.
#[derive(Debug, Clone)]
pub struct RecheckOutcome {
    /// Merged full report JSON object.
    pub report_json: Value,
    /// Package name.
    pub package: String,
    /// Package version.
    pub package_version: String,
    /// Rechecked mutants with previous and new status.
    pub rechecked: Vec<RecheckedMutant>,
    /// Mutants dismissed by verdicts (for human output).
    pub dismissed: Vec<SavedMutant>,
    /// Recomputed summary counts across the merged mutant list.
    pub summary: Summary,
    /// Recomputed gate outcomes across the merged mutant list.
    pub gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
    /// True when any enforced gate failed.
    pub enforced_failed: bool,
}

/// Applies `verdicts` to a saved report without compiling or running tests,
/// recomputing `summary`, `total_issues`, and `gate_outcomes`.
pub fn apply_verdicts_only(
    from_report: &Path,
    verdicts_path: &Path,
    gates: &GateFlags,
) -> Result<RecheckOutcome, CliError> {
    let mut saved = saved::load(from_report)?;
    let verdicts = VerdictMap::load(verdicts_path, None)?;
    saved::apply_verdicts(&mut saved.mutants, &verdicts);
    let previous: BTreeMap<String, Status> = BTreeMap::new();
    let empty_measured: BTreeMap<String, MutantRow> = BTreeMap::new();
    let merged = merge_into_saved(
        &mut saved.raw,
        &mut saved.mutants,
        &[],
        &previous,
        &empty_measured,
        gates,
    )?;
    let dismissed = dismissed_mutants(&saved.mutants);
    let enforced_failed = merged.gate_outcomes.values().any(GateOutcome::fails_run);
    Ok(RecheckOutcome {
        report_json: saved.raw,
        package: saved.package,
        package_version: saved.package_version,
        rechecked: merged.rechecked,
        dismissed,
        summary: merged.summary,
        gate_outcomes: merged.gate_outcomes,
        enforced_failed,
    })
}

/// Executes targeted mutant rechecks and merges the outcomes into the saved report.
pub fn run(options: &Options) -> Result<RecheckOutcome, CliError> {
    validate_write_targets(&options.write_reports, options.verdicts.as_deref())?;
    let mut saved = saved::load(&options.from_report)?;
    let anchor = manifest_anchor(options.run.manifest_path.as_deref());
    let verdicts = options
        .verdicts
        .as_deref()
        .map(|path| VerdictMap::load(path, anchor.as_deref()))
        .transpose()?;
    if let Some(map) = &verdicts {
        saved::apply_verdicts(&mut saved.mutants, map);
    }

    let previous_status: BTreeMap<String, Status> = saved
        .mutants
        .iter()
        .map(|mutant| (mutant.id.clone(), mutant.status))
        .collect();

    let target_ids = select_target_ids(&saved.mutants, &options.ids)?;
    let mut measured: BTreeMap<String, MutantRow> = BTreeMap::new();

    if !target_ids.is_empty() {
        let files = collect_existing_target_files(options, &saved.mutants, &target_ids)?;
        let mut run_opts = options.run.clone();
        if run_opts.package.is_none() && !saved.package.is_empty() {
            run_opts.package = Some(saved.package.clone());
        }
        run_opts.files = files;
        run_opts.only_ids.clone_from(&target_ids);
        run_opts.verdicts = None;

        let fresh = mutation_run::run(&run_opts)?;
        if fresh.stopped_by.is_some() || fresh.gate_has_no_verdict() {
            return Err(CliError::new(
                ErrorCode::MutationFailed,
                "the recheck stopped early before judging every targeted mutant",
            )
            .with_help(
                "Run the recheck again with enough memory and time so every targeted mutant finishes.",
            ));
        }
        for mut row in fresh.mutants {
            if let Some(map) = &verdicts {
                map.apply_to_row(&mut row);
            }
            measured.insert(row.id.clone(), row);
        }
        check_no_stale_targets(&target_ids, &measured)?;
    }

    let merged = merge_into_saved(
        &mut saved.raw,
        &mut saved.mutants,
        &target_ids,
        &previous_status,
        &measured,
        &options.run.gates,
    )?;

    write_all_outputs(&options.write_reports, &saved.raw)?;

    let dismissed = dismissed_mutants(&saved.mutants);
    let enforced_failed = merged.gate_outcomes.values().any(GateOutcome::fails_run);
    Ok(RecheckOutcome {
        report_json: saved.raw,
        package: saved.package,
        package_version: saved.package_version,
        rechecked: merged.rechecked,
        dismissed,
        summary: merged.summary,
        gate_outcomes: merged.gate_outcomes,
        enforced_failed,
    })
}

/// Validates output paths before running tests: refuses workspace inputs and
/// the verdicts file, and checks parent directories exist.
fn validate_write_targets(
    write_reports: &[PathBuf],
    verdicts: Option<&Path>,
) -> Result<(), CliError> {
    if write_reports.is_empty() {
        return Ok(());
    }
    crate::workspace::check_outputs_nearby()?;
    let verdicts_resolved = verdicts.and_then(fsio::resolve);
    for path in write_reports {
        if let (Some(verdict_real), Some(out_real)) = (&verdicts_resolved, fsio::resolve(path))
            && verdict_real == &out_real
        {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "output path `{}` would overwrite the `--verdicts` input file",
                    path.display()
                ),
            )
            .with_help("Pass a different path to `--write-report` or `--json-file`."));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && !parent.is_dir()
        {
            return Err(CliError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "output folder `{}` for `{}` does not exist",
                    parent.display(),
                    path.display()
                ),
            )
            .with_help("Create the folder first, or pass an existing output path."));
        }
    }
    Ok(())
}

/// Verifies every targeted mutant's file still exists in the workspace before
/// invoking the mutation engine.
fn collect_existing_target_files(
    options: &Options,
    mutants: &[SavedMutant],
    target_ids: &[String],
) -> Result<Vec<String>, CliError> {
    let ws = crate::workspace::load(
        options.run.manifest_path.as_deref(),
        &options.run.cargo_flags,
    )?;
    let root = ws.root.as_std_path();
    let target_set: BTreeSet<&str> = target_ids.iter().map(String::as_str).collect();
    let mut existing = BTreeSet::new();
    let mut stale = Vec::new();
    for mutant in mutants
        .iter()
        .filter(|mutant| target_set.contains(mutant.id.as_str()))
    {
        if root.join(&mutant.file).is_file() {
            existing.insert(mutant.file.clone());
        } else {
            stale.push(format!("{} ({})", mutant.id, mutant.file));
        }
    }
    if !stale.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "saved report is stale: targeted file(s) no longer exist on disk: {}",
                stale.join(", ")
            ),
        )
        .with_help("Run `cargo fallow mutation` again to generate a fresh report."));
    }
    Ok(existing.into_iter().collect())
}

fn check_no_stale_targets(
    target_ids: &[String],
    measured: &BTreeMap<String, MutantRow>,
) -> Result<(), CliError> {
    let missing: Vec<&str> = target_ids
        .iter()
        .filter(|id| !measured.contains_key(id.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "saved report is stale: mutant id(s) no longer exist in current source: {}",
                missing.join(", ")
            ),
        )
        .with_help("Run `cargo fallow mutation` again to generate a fresh report."));
    }
    Ok(())
}

fn write_all_outputs(write_reports: &[PathBuf], raw: &Value) -> Result<(), CliError> {
    if write_reports.is_empty() {
        return Ok(());
    }
    let pretty = serde_json::to_string_pretty(raw)
        .map_err(|err| CliError::new(ErrorCode::OutputFailed, err.to_string()))?;
    let payload = format!("{pretty}\n");
    let mut written: Vec<PathBuf> = Vec::new();
    for path in write_reports {
        let key = fsio::resolve(path).unwrap_or_else(|| path.clone());
        if written.iter().any(|seen| seen == &key) {
            continue;
        }
        fsio::write_atomic(path, payload.as_bytes()).map_err(|err| CliError::output(&err))?;
        written.push(key);
    }
    Ok(())
}

fn dismissed_mutants(mutants: &[SavedMutant]) -> Vec<SavedMutant> {
    mutants
        .iter()
        .filter(|mutant| mutant.verdict.is_some())
        .cloned()
        .collect()
}

/// Validates requested IDs or selects all open (`survived` / `no_coverage`) mutants.
pub fn select_target_ids(
    mutants: &[SavedMutant],
    requested: &[String],
) -> Result<Vec<String>, CliError> {
    if requested.is_empty() {
        return Ok(mutants
            .iter()
            .filter(|mutant| matches!(mutant.status, Status::Survived | Status::NoCoverage))
            .map(|mutant| mutant.id.clone())
            .collect());
    }
    let known: BTreeSet<&str> = mutants.iter().map(|mutant| mutant.id.as_str()).collect();
    let mut missing = Vec::new();
    let mut unique = Vec::new();
    let mut seen = BTreeSet::new();
    for id in requested {
        if !known.contains(id.as_str()) {
            missing.push(id.as_str());
        } else if seen.insert(id.as_str()) {
            unique.push(id.clone());
        }
    }
    if !missing.is_empty() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("the saved report has no mutant id: {}", missing.join(", ")),
        )
        .with_help(
            "Pass a 16-hex-digit id from the saved report, or omit `--id` to recheck all open mutants.",
        ));
    }
    Ok(unique)
}

struct MergedReport {
    rechecked: Vec<RecheckedMutant>,
    summary: Summary,
    gate_outcomes: BTreeMap<RustGateName, GateOutcome>,
}

fn merge_into_saved(
    raw: &mut Value,
    saved_mutants: &mut [SavedMutant],
    target_ids: &[String],
    previous_status: &BTreeMap<String, Status>,
    measured: &BTreeMap<String, MutantRow>,
    gates: &GateFlags,
) -> Result<MergedReport, CliError> {
    let mut rechecked = Vec::new();
    let target_set: BTreeSet<&str> = target_ids.iter().map(String::as_str).collect();

    if let Some(arr) = raw.get_mut("mutants").and_then(Value::as_array_mut) {
        for (index, mutant) in saved_mutants.iter_mut().enumerate() {
            apply_merged_slot(mutant, arr.get_mut(index), measured.get(&mutant.id))?;
            if target_set.contains(mutant.id.as_str()) {
                let prev = previous_status
                    .get(&mutant.id)
                    .copied()
                    .unwrap_or(mutant.status);
                rechecked.push(RecheckedMutant {
                    id: mutant.id.clone(),
                    file: mutant.file.clone(),
                    line: mutant.line,
                    previous: prev,
                    current: mutant.status,
                });
            }
        }
    }

    // Recheck does not recompute full kill-matrix data across all mutants.
    if !target_ids.is_empty()
        && let Some(obj) = raw.as_object_mut()
    {
        obj.remove("kill_matrix");
    }

    let summary = saved::summary_of_saved(saved_mutants);
    let gate_outcomes = saved::outcomes_of_saved(saved_mutants, gates);
    saved::write_summary_and_gates(raw, &summary, &gate_outcomes)?;

    Ok(MergedReport {
        rechecked,
        summary,
        gate_outcomes,
    })
}

fn apply_merged_slot(
    mutant: &mut SavedMutant,
    slot: Option<&mut Value>,
    fresh: Option<&MutantRow>,
) -> Result<(), CliError> {
    if let Some(row) = fresh {
        mutant.status = row.status;
        mutant.reason.clone_from(&row.reason);
        mutant.killed_by.clone_from(&row.killed_by);
        mutant.killers.clone_from(&row.killers);
        mutant.covering_tests.clone_from(&row.covering_tests);
        mutant.accepted = row.accepted;
        mutant.verdict.clone_from(&row.verdict);
        if let Some(slot) = slot {
            *slot = serde_json::to_value(row)
                .map_err(|err| CliError::new(ErrorCode::OutputFailed, err.to_string()))?;
        }
        return Ok(());
    }
    if let Some(slot) = slot {
        saved::patch_verdict_slot(slot, mutant)?;
    }
    Ok(())
}

/// Renders a human summary of a `mutation recheck` run.
pub fn render_human(outcome: &RecheckOutcome) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "cargo fallow mutation recheck: {} {}",
        printable(&outcome.package),
        printable(&outcome.package_version)
    );
    let score = outcome.summary.score.map_or_else(
        || "no score".to_owned(),
        |score| format!("score {score:.1}%"),
    );
    let _ = writeln!(
        out,
        "{} mutants, {score}: {} killed, {} survived, {} no coverage, {} excluded",
        outcome.summary.total,
        outcome.summary.killed,
        outcome.summary.survived,
        outcome.summary.no_coverage,
        outcome.summary.excluded,
    );
    if outcome.rechecked.is_empty() {
        out.push_str("No open mutants to recheck.\n");
    } else {
        let _ = writeln!(out, "\nRechecked ({})", outcome.rechecked.len());
        for entry in &outcome.rechecked {
            let _ = writeln!(
                out,
                "  {}:{} [{}] {} -> {}",
                printable(&entry.file),
                entry.line,
                entry.id,
                entry.previous.name(),
                entry.current.name(),
            );
        }
    }
    if !outcome.dismissed.is_empty() {
        let _ = writeln!(out, "\nVerdicts ({})", outcome.dismissed.len());
        for mutant in &outcome.dismissed {
            if let Some(verdict) = &mutant.verdict {
                let _ = writeln!(
                    out,
                    "  {}:{} [{}]: {} ({})",
                    printable(&mutant.file),
                    mutant.line,
                    mutant.id,
                    verdict.kind.as_str(),
                    printable(&verdict.reason),
                );
            }
        }
    }
    out.push_str("\nGates:\n");
    for (name, gate) in &outcome.gate_outcomes {
        let status = match gate.status {
            GateStatus::Pass => "pass",
            GateStatus::Warn => "warn",
            GateStatus::Fail => "fail",
            GateStatus::Skipped => "skipped",
        };
        let _ = writeln!(out, "  {}: {status}", name.as_str());
    }
    out
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::mutation::status::Tier;

    fn sample_saved() -> saved::SavedReport {
        let raw = json!({
            "kind": "mutation",
            "package": "demo",
            "package_version": "0.1.0",
            "total_issues": 1,
            "summary": {
                "total": 2,
                "killed": 1,
                "survived": 1,
                "timeout": 0,
                "flaky": 0,
                "no_coverage": 0,
                "compile_error": 0,
                "runtime_error": 0,
                "pending": 0,
                "excluded": 0,
                "score": 50.0
            },
            "mutants": [
                {
                    "id": "1111111111111111",
                    "tier": "schema",
                    "operator": "relational-operator",
                    "file": "src/lib.rs",
                    "item": "fn a",
                    "line": 2,
                    "column": 5,
                    "original": "a == 1",
                    "replacement": "!=",
                    "status": "killed",
                    "killed_by": "demo::demo tests::a_works"
                },
                {
                    "id": "2222222222222222",
                    "tier": "schema",
                    "operator": "relational-operator",
                    "file": "src/lib.rs",
                    "item": "fn b",
                    "line": 6,
                    "column": 5,
                    "original": "b == 2",
                    "replacement": "!=",
                    "status": "survived"
                }
            ]
        });
        saved::parse(&raw.to_string(), Path::new("report.json")).expect("valid report")
    }

    #[test]
    fn select_target_ids_rejects_unknown_id_and_selects_open_mutants() {
        let report = sample_saved();
        let open = select_target_ids(&report.mutants, &[]).expect("open mutants");
        assert_eq!(open, vec!["2222222222222222"]);

        let err = select_target_ids(&report.mutants, &["deadbeefdeadbeef".to_owned()])
            .expect_err("unknown id must fail");
        assert!(err.message.contains("deadbeefdeadbeef"), "{}", err.message);
    }

    #[test]
    fn merge_updates_only_rechecked_mutant_and_recomputes_score_and_gates() {
        let mut report = sample_saved();
        let previous: BTreeMap<String, Status> = report
            .mutants
            .iter()
            .map(|m| (m.id.clone(), m.status))
            .collect();
        let killed_row = MutantRow {
            id: "2222222222222222".to_owned(),
            tier: Tier::Schema,
            operator: "relational-operator",
            file: "src/lib.rs".to_owned(),
            item: "fn b".to_owned(),
            line: 6,
            column: 5,
            original: "b == 2".to_owned(),
            replacement: "!=".to_owned(),
            status: Status::Killed,
            reason: None,
            killed_by: Some("demo::demo tests::b_works".to_owned()),
            killers: Vec::new(),
            retried: false,
            removed_from_schema: false,
            under_cfg: false,
            duration_ms: 10,
            tests_run: 1,
            doctests_run: 0,
            no_line_data: false,
            accepted: false,
            covering: None,
            covering_tests: Vec::new(),
            verdict: None,
            actions: Vec::new(),
        };
        let measured = BTreeMap::from([(killed_row.id.clone(), killed_row)]);
        let gates = GateFlags {
            survivors: true,
            ..GateFlags::default()
        };
        let merged = merge_into_saved(
            &mut report.raw,
            &mut report.mutants,
            &["2222222222222222".to_owned()],
            &previous,
            &measured,
            &gates,
        )
        .expect("merge succeeds");
        let (rechecked, summary, gate_outcomes) =
            (merged.rechecked, merged.summary, merged.gate_outcomes);

        assert_eq!(rechecked.len(), 1);
        assert_eq!(rechecked[0].previous, Status::Survived);
        assert_eq!(rechecked[0].current, Status::Killed);
        assert_eq!(summary.killed, 2);
        assert_eq!(summary.survived, 0);
        assert_eq!(summary.score, Some(100.0));
        assert_eq!(
            gate_outcomes[&RustGateName::SurvivingMutants].status,
            GateStatus::Pass
        );
        assert_eq!(report.raw["total_issues"], 0);
        assert_eq!(report.raw["mutants"][0]["status"], "killed");
        assert_eq!(report.raw["mutants"][1]["status"], "killed");
    }
}
