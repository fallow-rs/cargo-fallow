//! Shared reader for saved `cargo fallow mutation --format json` reports.

use std::collections::BTreeMap;
use std::path::Path;

use fallow_report_protocol::{GateFile, GateOutcome, GateStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::fsio;
use crate::mutation::report::{GateFlags, KIND, Summary};
use crate::mutation::status::{Status, Tier, score};
use crate::mutation::verdicts::{AppliedVerdict, VerdictMap, verdict_reason};
use crate::report::RustGateName;

/// Maximum size of a saved mutation report (128 MiB).
pub const MAX_REPORT_BYTES: u64 = 128 * 1024 * 1024;

/// Deserialized mutant entry from a saved `mutation` JSON report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedMutant {
    /// Stable 16-hex-digit id.
    pub id: String,
    /// Execution tier.
    pub tier: Tier,
    /// Operator name.
    pub operator: String,
    /// Workspace-relative file path.
    pub file: String,
    /// Enclosing item path, if recorded.
    #[serde(default)]
    pub item: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based byte column.
    pub column: usize,
    /// Original source snippet.
    pub original: String,
    /// Replacement source snippet.
    pub replacement: String,
    /// Recorded mutant status.
    pub status: Status,
    /// Optional status reason.
    #[serde(default)]
    pub reason: Option<String>,
    /// First killing test, if any.
    #[serde(default)]
    pub killed_by: Option<String>,
    /// All killing tests from `--kill-matrix`, if present.
    #[serde(default)]
    pub killers: Vec<String>,
    /// Covering tests recorded for this mutant, if present.
    #[serde(default)]
    pub covering_tests: Vec<String>,
    /// Whether `--allow-no-coverage` accepted this mutant.
    #[serde(default)]
    pub accepted: bool,
    /// Verdict applied to this mutant, if present.
    #[serde(default)]
    pub verdict: Option<AppliedVerdict>,
}

/// Deserialized view of a saved `cargo fallow mutation --format json` report.
#[derive(Debug, Clone)]
pub struct SavedReport {
    /// Full raw JSON object so `recheck` can merge rows while preserving fields.
    pub raw: Value,
    /// Package name.
    pub package: String,
    /// Package version.
    pub package_version: String,
    /// Parsed mutant rows.
    pub mutants: Vec<SavedMutant>,
}

/// Loads and validates a saved `mutation` JSON report from `path`.
pub fn load(path: &Path) -> Result<SavedReport, CliError> {
    let text = fsio::read_bounded(path, MAX_REPORT_BYTES).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read mutation report `{}`: {err}", path.display()),
        )
    })?;
    parse(&text, path)
}

/// Parses a saved `mutation` JSON report from text.
pub fn parse(text: &str, path: &Path) -> Result<SavedReport, CliError> {
    let raw: Value = serde_json::from_str(text).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{}` is not valid JSON: {err}", path.display()),
        )
    })?;
    if !raw.is_object() {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{}` is not a JSON object", path.display()),
        ));
    }
    if let Some(kind) = raw.get("kind")
        && !matches!(kind.as_str(), Some(KIND | "mutants"))
    {
        let found = kind.as_str().unwrap_or("<non-string>");
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!(
                "`{}` is a `{found}` report, not a `{KIND}` report",
                path.display()
            ),
        )
        .with_help("Pass a JSON report from `cargo fallow mutation --format json`."));
    }
    let package = raw
        .get("package")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let package_version = raw
        .get("package_version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mutants_val = raw.get("mutants").ok_or_else(|| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("`{}` has no `mutants` array", path.display()),
        )
        .with_help("Pass a JSON report from `cargo fallow mutation --format json`.")
    })?;
    let mutants: Vec<SavedMutant> = serde_json::from_value(mutants_val.clone()).map_err(|err| {
        CliError::new(
            ErrorCode::InvalidArgument,
            format!("cannot read `mutants` in `{}`: {err}", path.display()),
        )
    })?;
    Ok(SavedReport {
        raw,
        package,
        package_version,
        mutants,
    })
}

/// Applies `verdicts` to `mutants` in place and returns the count of newly
/// dismissed mutants.
pub fn apply_verdicts(mutants: &mut [SavedMutant], verdicts: &VerdictMap) -> usize {
    let mut dismissed = 0;
    for mutant in mutants {
        if !matches!(mutant.status, Status::Survived | Status::NoCoverage) {
            continue;
        }
        let Some(entry) = verdicts.get(&mutant.id) else {
            continue;
        };
        mutant.status = Status::Excluded;
        mutant.reason = Some(verdict_reason(entry.verdict, &entry.reason));
        mutant.verdict = Some(AppliedVerdict {
            kind: entry.verdict,
            reason: entry.reason.clone(),
        });
        mutant.accepted = false;
        dismissed += 1;
    }
    dismissed
}

/// Computes the mutation score over `mutants`.
pub fn compute_score(mutants: &[SavedMutant]) -> Option<f64> {
    let mut killed = 0;
    let mut timeout = 0;
    let mut survived = 0;
    for mutant in mutants {
        match mutant.status {
            Status::Killed => killed += 1,
            Status::Timeout => timeout += 1,
            Status::Survived => survived += 1,
            _ => {}
        }
    }
    score(killed, timeout, survived)
}

/// Computes a [`Summary`] across deserialized [`SavedMutant`] rows.
pub fn summary_of_saved(mutants: &[SavedMutant]) -> Summary {
    let mut summary = Summary {
        total: mutants.len(),
        ..Summary::default()
    };
    for mutant in mutants {
        let count = match mutant.status {
            Status::Killed => &mut summary.killed,
            Status::Survived => &mut summary.survived,
            Status::Timeout => &mut summary.timeout,
            Status::Flaky => &mut summary.flaky,
            Status::NoCoverage => &mut summary.no_coverage,
            Status::CompileError => &mut summary.compile_error,
            Status::RuntimeError => &mut summary.runtime_error,
            Status::Pending => &mut summary.pending,
            Status::Excluded => &mut summary.excluded,
        };
        *count += 1;
    }
    summary.score = score(summary.killed, summary.timeout, summary.survived);
    summary
}

/// Computes gate outcomes across deserialized [`SavedMutant`] rows.
pub fn outcomes_of_saved(
    mutants: &[SavedMutant],
    gates: &GateFlags,
) -> BTreeMap<RustGateName, GateOutcome> {
    let enforced = !gates.report_only;
    let mut out = BTreeMap::from([(
        RustGateName::SurvivingMutants,
        saved_row_gate(mutants, gates.survivors, |m| m.status == Status::Survived),
    )]);
    if gates.timeout {
        out.insert(
            RustGateName::TimedOutMutants,
            saved_row_gate(mutants, enforced, |m| m.status == Status::Timeout),
        );
    }
    if gates.no_coverage {
        out.insert(
            RustGateName::UncoveredMutants,
            saved_row_gate(mutants, enforced, |m| {
                m.status == Status::NoCoverage && !m.accepted
            }),
        );
    }
    out
}

fn saved_row_gate(
    mutants: &[SavedMutant],
    enforced: bool,
    fails: impl Fn(&SavedMutant) -> bool,
) -> GateOutcome {
    let mut per_file: BTreeMap<&str, u32> = BTreeMap::new();
    let mut undecided = false;
    for mutant in mutants {
        if fails(mutant) {
            *per_file.entry(&mutant.file).or_default() += 1;
        }
        undecided |= matches!(mutant.status, Status::Pending | Status::RuntimeError);
    }
    let observed: u32 = per_file.values().sum();
    let status = if observed > 0 {
        GateStatus::Fail
    } else if undecided {
        GateStatus::Warn
    } else {
        GateStatus::Pass
    };
    let mut outcome = GateOutcome::measured(status, enforced, f64::from(observed), 0.0);
    outcome.files = per_file
        .into_iter()
        .map(|(path, error_count)| GateFile {
            path: path.to_owned(),
            error_count,
            panicked: false,
            reason: None,
        })
        .collect();
    outcome
}

/// Applies `verdicts` directly to a raw saved report JSON object and recomputes
/// `mutants`, `total_issues`, `summary`, and `gate_outcomes`.
pub fn apply_verdicts_to_json(
    raw: &mut Value,
    verdicts: &VerdictMap,
    gates: &GateFlags,
) -> Result<Vec<SavedMutant>, CliError> {
    let Some(mutants_val) = raw.get("mutants").cloned() else {
        return Ok(Vec::new());
    };
    let mut saved_mutants: Vec<SavedMutant> =
        serde_json::from_value(mutants_val).map_err(|err| {
            CliError::new(
                ErrorCode::InvalidArgument,
                format!("cannot read `mutants`: {err}"),
            )
        })?;
    apply_verdicts(&mut saved_mutants, verdicts);
    if let Some(arr) = raw.get_mut("mutants").and_then(Value::as_array_mut) {
        for (slot, mutant) in arr.iter_mut().zip(&saved_mutants) {
            patch_verdict_slot(slot, mutant)?;
        }
    }
    let summary = summary_of_saved(&saved_mutants);
    let gate_outcomes = outcomes_of_saved(&saved_mutants, gates);
    write_summary_and_gates(raw, &summary, &gate_outcomes)?;
    Ok(saved_mutants)
}

/// Patches a single JSON mutant slot when a verdict was applied to it.
pub fn patch_verdict_slot(slot: &mut Value, mutant: &SavedMutant) -> Result<(), CliError> {
    let Some(verdict) = &mutant.verdict else {
        return Ok(());
    };
    let Some(obj) = slot.as_object_mut() else {
        return Ok(());
    };
    obj.insert(
        "status".to_owned(),
        Value::String(mutant.status.name().to_owned()),
    );
    if let Some(reason) = &mutant.reason {
        obj.insert("reason".to_owned(), Value::String(reason.clone()));
    }
    obj.insert(
        "verdict".to_owned(),
        serde_json::to_value(verdict)
            .map_err(|err| CliError::new(ErrorCode::OutputFailed, err.to_string()))?,
    );
    obj.insert("actions".to_owned(), Value::Array(Vec::new()));
    obj.remove("accepted");
    Ok(())
}

/// Writes recomputed `total_issues`, `summary`, and `gate_outcomes` onto a raw
/// mutation report JSON object.
pub fn write_summary_and_gates(
    raw: &mut Value,
    summary: &Summary,
    gate_outcomes: &BTreeMap<RustGateName, GateOutcome>,
) -> Result<(), CliError> {
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("total_issues".to_owned(), Value::from(summary.survived));
        obj.insert(
            "summary".to_owned(),
            serde_json::to_value(summary)
                .map_err(|err| CliError::new(ErrorCode::OutputFailed, err.to_string()))?,
        );
        obj.insert(
            "gate_outcomes".to_owned(),
            serde_json::to_value(gate_outcomes)
                .map_err(|err| CliError::new(ErrorCode::OutputFailed, err.to_string()))?,
        );
    }
    Ok(())
}
