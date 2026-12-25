//! The summary for a person.

use std::fmt::Write;

use std::collections::BTreeMap;

use fallow_report_protocol::{GateFileReason, GateOutcome, GateStatus};

use crate::baseline;
use crate::console::printable;
use crate::diff::ChangedFiles;
use crate::policy::RunPolicy;
use crate::report::RustGateName;

/// The gate block of a `check` run, with the files of each gate.
pub fn gates_block(gates: &BTreeMap<RustGateName, GateOutcome>) -> String {
    let mut text = String::from("Gates:");
    for (name, outcome) in gates {
        text.push_str(&gate_entry(*name, outcome));
        // The findings already name the files of the other gates. A file that
        // does not parse has no finding, so only this gate lists its files.
        if *name != RustGateName::ParseError {
            continue;
        }
        for file in &outcome.files {
            // Writing to a String does not fail.
            let _ = write!(text, "\n    {}", printable(&file.path));
            if file.reason == Some(GateFileReason::NestingTooDeep) {
                text.push_str(" (nests too deep to parse)");
            }
        }
    }
    text
}

/// The line of one gate in the gate block, after a line break.
pub(super) fn gate_entry(name: RustGateName, outcome: &GateOutcome) -> String {
    format!("\n  {}: {}", name.as_str(), gate_line(outcome))
}

fn gate_line(outcome: &GateOutcome) -> String {
    let status = match outcome.status {
        GateStatus::Pass => "pass",
        GateStatus::Warn => "warn",
        GateStatus::Fail => "fail",
        GateStatus::Skipped => "skipped",
    };
    let mut line = status.to_owned();
    if !outcome.files.is_empty() {
        let count = outcome.files.len();
        let _ = write!(line, " ({count} {})", plural(count, "file", "files"));
    }
    if !outcome.enforced {
        line.push_str(", not enforced");
    }
    line
}

pub(super) const fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// The line of the human output that names the changed files.
pub fn changed_line(changed: &ChangedFiles) -> String {
    let count = changed.files.len();
    let base: String = changed.base.chars().take(12).collect();
    format!(
        "Scope: {count} {} changed since `{}` (fork point {base})\n",
        plural(count, "file", "files"),
        printable(&changed.reference),
    )
}

/// The line of the human output that names the packages.
pub fn packages_line(names: &[String]) -> String {
    format!(
        "Scope: {} {}\n",
        plural(names.len(), "package", "packages"),
        printable(&names.join(", "))
    )
}

/// The line of the human output that names the baseline.
pub fn baseline_line(summary: &baseline::Summary) -> String {
    format!(
        "Baseline: `{}`, {} {} left out, {} stale\n",
        printable(&summary.path),
        summary.matched,
        plural(summary.matched, "finding", "findings"),
        summary.stale.len(),
    )
}

/// The scope and baseline note lines of a run, without trailing newlines.
pub(super) fn run_lines(policy: &RunPolicy) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(changed) = &policy.changed_since {
        notes.push(changed_line(changed).trim_end().to_owned());
    }
    if let Some(names) = &policy.packages {
        notes.push(packages_line(names).trim_end().to_owned());
    }
    if let Some((summary, _)) = &policy.baseline {
        notes.push(baseline_line(summary).trim_end().to_owned());
    }
    notes
}

#[cfg(test)]
mod tests {
    use fallow_report_protocol::GateFile;

    use super::*;

    #[test]
    fn too_deep_file_names_its_reason() {
        let files = ["a.rs", "b.rs"].map(|path| GateFile {
            path: path.to_owned(),
            error_count: 1,
            panicked: true,
            reason: (path == "b.rs").then_some(GateFileReason::NestingTooDeep),
        });
        let gates = BTreeMap::from([(
            RustGateName::ParseError,
            GateOutcome::with_files(GateStatus::Fail, true, files.to_vec()),
        )]);
        let text = gates_block(&gates);
        assert!(
            text.ends_with("\n    a.rs\n    b.rs (nests too deep to parse)"),
            "{text}"
        );
    }

    #[test]
    fn a_line_break_in_a_path_does_not_start_a_line() {
        let files = vec![GateFile {
            path: "src/l\n::error title=x::lib.rs".to_owned(),
            error_count: 1,
            panicked: false,
            reason: None,
        }];
        let gates = BTreeMap::from([(
            RustGateName::ParseError,
            GateOutcome::with_files(GateStatus::Fail, true, files),
        )]);
        let text = gates_block(&gates);
        assert!(
            text.ends_with("\n    src/l ::error title=x::lib.rs"),
            "{text}"
        );
    }
}
