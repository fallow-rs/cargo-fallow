//! The `deps` command: dependencies in `Cargo.toml` that no code uses.
//!
//! The command resolves the workspace with `cargo metadata`, so it knows the
//! library name and the `links` key of each dependency. The module graph gives
//! the first segment of each path, import, `extern crate` and macro path in
//! each target. A dependency that no such name reaches is a finding.
//!
//! The rules stay silent where the code can use a dependency in a way that
//! syntax does not show:
//! - a dependency with a `links` key, which can link a native library or give
//!   its build script facts to the build script of the package,
//! - in a target with an `include!` call that the graph cannot read, or a call
//!   of a macro with an `include!`, each `name::` in the text of the build script
//!   and the runtime crate of an `X-build` build dependency, or each dependency
//!   when the package has no build script. The graph reads the file of
//!   `include!("path")`,
//! - each dependency of a package with a file that did not parse,
//! - a dev-dependency that repeats a normal dependency,
//! - each dev-dependency of a package with a compile-test harness, such as
//!   `trybuild`, and each normal dependency that only a file in `tests/` names,
//!   because the harness builds files that no target declares,
//! - each crate that the `quote!` output of a workspace proc-macro names, in a
//!   package that uses the macro or a re-export of it,
//! - each crate that an exported `macro_rules!` macro of the workspace names
//!   without `$crate`, in a package that calls the macro.
//!
//! An optional dependency and a dependency that a feature configures give a
//! warning, not an error.

mod analyze;
pub mod drift;
mod features;
pub mod manifest;
pub mod report;
pub mod trace;
pub mod usage;

use std::path::PathBuf;

use fallow_report_protocol::{GateOutcome, GateStatus};

use crate::baseline::Entry;
use crate::finding::Severity;
use crate::format::Format;
use crate::graph;
use crate::scope::Scope;
use crate::workspace;
use report::DepsReport;

/// The rule severity that the gate counts.
const ERROR_SEVERITY: &str = "error";

/// The options of one `deps` run.
#[derive(Debug, Clone)]
pub struct Options {
    /// The `Cargo.toml` of the workspace, when the user gave one.
    pub manifest_path: Option<PathBuf>,
    /// The output format.
    pub format: Format,
    /// True when progress lines stay hidden.
    pub quiet: bool,
    /// True when an `error` finding fails the run.
    pub fail_on_issues: bool,
    /// The flags for `cargo metadata`: `--locked`, `--offline`, `--frozen`.
    pub cargo_flags: Vec<String>,
    /// The scope flags: `--changed-since` and the baseline flags.
    pub scope: crate::scope::ScopeArgs,
    /// The dependency of `--trace`.
    pub trace: Option<String>,
}

/// Runs the `feature-unification-drift` rule for validated `members` under
/// one shared `Cargo.lock` guard.
pub fn run_feature_drift(
    workspace: &workspace::Workspace,
    members: &[String],
    manifest_path: Option<&std::path::Path>,
    cargo_flags: &[String],
) -> drift::Drift {
    if members.is_empty() {
        return drift::Drift::default();
    }
    let root = workspace.root.as_std_path();
    workspace::with_lock_guard(root, || {
        drift::check(workspace, members, |scope| {
            workspace::cargo_tree(manifest_path, root, cargo_flags, scope)
        })
    })
    .unwrap_or_else(|reason| drift::skipped_all(members, &reason))
}

/// Checks the dependencies of a resolved workspace. The graph can have any
/// production selection: the rules do not read it. `enforced` is true when an
/// `error` finding fails the run. The report keeps only the findings in
/// `scope`.
pub fn report(
    workspace: &workspace::Workspace,
    metadata: &cargo_metadata::Metadata,
    module_graph: &graph::Graph,
    enforced: bool,
    scope: &Scope,
) -> DepsReport {
    report_with(
        workspace,
        metadata,
        module_graph,
        enforced,
        scope,
        &drift::Drift::default(),
    )
}

/// [`report()`] with the findings of the `feature-unification-drift` rule.
pub fn report_with(
    workspace: &workspace::Workspace,
    metadata: &cargo_metadata::Metadata,
    module_graph: &graph::Graph,
    enforced: bool,
    scope: &Scope,
    drift: &drift::Drift,
) -> DepsReport {
    let classify = |finding: &report::Finding| {
        if !scope.keeps(&finding.manifest_path) {
            if scope.rules().is_off(&[finding.rule.as_str()]) {
                return analyze::Visibility::Hidden;
            }
            if scope
                .packages
                .as_ref()
                .is_some_and(|packages| !packages.keeps(&finding.manifest_path))
            {
                return analyze::Visibility::OutOfPackage;
            }
            return analyze::Visibility::OutOfChanged;
        }
        let lines = finding.line.map(|line| line..=line);
        if scope.hides(
            "deps",
            finding.rule.as_str(),
            &finding.manifest_path,
            lines.as_ref(),
        ) || scope.rules().is_off(&[finding.rule.as_str()])
        {
            return analyze::Visibility::Hidden;
        }
        analyze::Visibility::Keep
    };
    let mut analysis = analyze::analyze_with(workspace, metadata, module_graph, classify);
    analysis.findings.extend(
        drift
            .findings
            .iter()
            .filter(|finding| classify(finding) == analyze::Visibility::Keep)
            .cloned(),
    );
    analysis.skipped.extend(drift.skipped.iter().cloned());
    analysis
        .findings
        .retain(|finding| scope.keeps_entry_of(|| Entry::of(&report::shared_finding(finding))));
    // A configured level sets the severity, so the gate counts it.
    for finding in &mut analysis.findings {
        match scope.rules().level(&[finding.rule.as_str()]) {
            Some(crate::rules::Level::Error) => finding.severity = Severity::Error,
            Some(crate::rules::Level::Warn) => finding.severity = Severity::Warn,
            _ => {}
        }
    }
    for skipped in &analysis.skipped {
        crate::console::warn(&format!(
            "the `deps` command does not judge the package `{}`: {}",
            skipped.package, skipped.reason
        ));
    }
    let errors = analysis
        .findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .count();
    let status = if errors == 0 {
        GateStatus::Pass
    } else {
        GateStatus::Fail
    };
    let gate = GateOutcome::counted(status, enforced, errors as f64, ERROR_SEVERITY);
    DepsReport::new(
        workspace.members.len(),
        analysis.findings,
        analysis.skipped,
        gate,
    )
}

/// The section of a report.
pub fn section(report: DepsReport) -> crate::section::Checked<DepsReport> {
    let findings = report::findings(&report);
    let facts = crate::section::Facts {
        skipped_packages: report
            .skipped
            .iter()
            .map(|entry| entry.package.clone())
            .collect(),
        ..crate::section::Facts::new(report.kind, report.total_issues)
    };
    let gates = report.gate_outcomes.clone();
    crate::section::Checked {
        report,
        section: crate::section::Section {
            findings,
            facts,
            gates,
        },
    }
}
