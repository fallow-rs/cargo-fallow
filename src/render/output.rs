//! Primary output and additional files from the same run.

use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::format::Format;
use crate::workspace::check_output;
use crate::{console, fsio, section};

/// The file and JSON options of an analysis or a saved report.
#[derive(Args, Debug, Default, PartialEq, Eq)]
#[command(next_help_heading = "Output")]
pub struct Output {
    /// Write the primary output to this file instead of stdout.
    #[arg(short = 'o', long = "output-file", global = true, value_name = "PATH")]
    pub primary_file: Option<PathBuf>,
    /// Also write the full JSON report to this file.
    #[arg(long, global = true, value_name = "PATH")]
    pub json_file: Option<PathBuf>,
    /// Also write the SARIF log to this file.
    #[arg(long, global = true, value_name = "PATH")]
    pub sarif_file: Option<PathBuf>,
    /// Indent JSON, also with --lean or a review format.
    #[arg(long, global = true)]
    pub pretty: bool,
    /// Keep a compact summary and the findings in the primary JSON output.
    #[arg(long, global = true)]
    pub lean: bool,
    /// Show only issue counts and gate outcomes without individual findings.
    #[arg(
        long,
        global = true,
        conflicts_with_all = ["lean", "json_file", "sarif_file"]
    )]
    pub summary: bool,
}

impl Output {
    /// Reject conflicts before the run creates any file.
    pub fn validate(&self, format: Format, inputs: &[&Path]) -> Result<(), CliError> {
        if self.lean && format != Format::Json {
            return Err(invalid("`--lean` requires `--format json`"));
        }
        self.validate_summary(format)?;
        if self.pretty && self.json_file.is_none() && !format.is_json() {
            return Err(invalid("`--pretty` requires JSON output"));
        }
        let mut taken = inputs.to_vec();
        for path in self.files() {
            // The write needs the folder. Without it, the run stops here and
            // not after the analysis.
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
            fsio::canonical(parent.unwrap_or_else(|| Path::new(".")))
                .map_err(|err| write_error(path, &err))?;
            check_output(path, &taken)?;
            if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                return Err(invalid(format!("{} is not a regular file", path.display())));
            }
            taken.push(path);
        }
        Ok(())
    }

    /// Reject `--summary` conflicts on the merged options regardless of flag position.
    fn validate_summary(&self, format: Format) -> Result<(), CliError> {
        if !self.summary {
            return Ok(());
        }
        if self.lean {
            return Err(invalid("`--summary` cannot be used with `--lean`"));
        }
        if self.json_file.is_some() {
            return Err(invalid("`--summary` cannot be used with `--json-file`"));
        }
        if self.sarif_file.is_some() {
            return Err(invalid("`--summary` cannot be used with `--sarif-file`"));
        }
        if !matches!(format, Format::Human | Format::Json) {
            return Err(invalid(
                "`--summary` requires `--format human` or `--format json`",
            ));
        }
        Ok(())
    }

    /// The files that the run writes.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        [&self.primary_file, &self.json_file, &self.sarif_file]
            .into_iter()
            .filter_map(|path| path.as_deref())
    }

    /// Render each requested format once. The full JSON file never uses the lean profile.
    pub fn write(
        &self,
        format: Format,
        render: &dyn Fn(Format) -> Result<String, CliError>,
    ) -> Result<(), CliError> {
        if self.summary {
            return self.write_summary(format, render);
        }
        let mut primary = render(format)?;
        self.write_extra_files(format, &primary, render)?;
        if self.lean || (self.pretty && format.is_review()) {
            primary = self.reformat_json(&primary)?;
        }
        self.primary(&primary)
    }

    fn write_extra_files(
        &self,
        format: Format,
        primary: &str,
        render: &dyn Fn(Format) -> Result<String, CliError>,
    ) -> Result<(), CliError> {
        for (path, other) in [
            (&self.json_file, Format::Json),
            (&self.sarif_file, Format::Sarif),
        ] {
            let Some(path) = path else {
                continue;
            };
            if format == other {
                write(path, primary)?;
            } else {
                write(path, &render(other)?)?;
            }
        }
        Ok(())
    }

    fn reformat_json(&self, primary: &str) -> Result<String, CliError> {
        let mut value: Value = serde_json::from_str(primary).map_err(|e| invalid(e.to_string()))?;
        if self.lean {
            lean(&mut value);
        }
        if self.pretty {
            section::pretty(&value)
        } else {
            compact(&value)
        }
    }

    fn write_summary(
        &self,
        format: Format,
        render: &dyn Fn(Format) -> Result<String, CliError>,
    ) -> Result<(), CliError> {
        let json = render(Format::Json)?;
        let mut value: Value = serde_json::from_str(&json).map_err(|e| invalid(e.to_string()))?;
        summary_json(&mut value);
        let text = match format {
            Format::Json if self.pretty => section::pretty(&value)?,
            Format::Json => compact(&value)?,
            _ => summary_human(&value),
        };
        self.primary(&text)
    }

    /// Write the primary report or the HTML map.
    pub fn primary(&self, text: &str) -> Result<(), CliError> {
        match &self.primary_file {
            Some(path) => write(path, text),
            None => console::write_report(text.trim_end()).map_err(|err| CliError::output(&err)),
        }
    }
}

pub(super) fn compact(value: &Value) -> Result<String, CliError> {
    serde_json::to_string(value).map_err(|err| CliError::output(&std::io::Error::other(err)))
}

fn write(path: &Path, text: &str) -> Result<(), CliError> {
    let mut bytes = text.trim_end().as_bytes().to_vec();
    if !bytes.is_empty() {
        bytes.push(b'\n');
    }
    fsio::write_owned(path, &bytes, fsio::Mode::Keep).map_err(|err| write_error(path, &err))
}

fn write_error(path: &Path, err: &std::io::Error) -> CliError {
    CliError::new(
        ErrorCode::OutputFailed,
        format!("Cannot write {}: {err}", path.display()),
    )
}

pub fn invalid(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::InvalidArgument, message)
}

fn lean(value: &mut Value) {
    if let Some(findings) = value["render"].get_mut("findings").map(Value::take) {
        value["findings"] = findings;
    }
    let Some(map) = value.as_object_mut() else {
        return;
    };
    map.retain(|name, _| {
        matches!(
            name.as_str(),
            "protocol_version"
                | "schema_version"
                | "type_aware"
                | "version"
                | "language"
                | "kind"
                | "summary"
                | "total_issues"
                | "gate_outcomes"
                | "findings"
                | "health"
                | "checks"
                | "hotspots"
                | "file_scores"
                | "packages"
                | "changed_since"
                | "baseline"
        )
    });
    map.insert("profile".into(), Value::from("lean"));
    for key in ["hotspots", "file_scores"] {
        if let Some(rows) = map.get_mut(key).and_then(Value::as_array_mut) {
            rows.truncate(10);
        }
    }
    for row in map
        .get_mut("findings")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(fields) = row.as_object_mut() {
            fields.retain(|name, _| !matches!(name.as_str(), "actions" | "category" | "impact"));
        }
    }
}

fn summary_json(value: &mut Value) {
    let section_summary = build_section_summary(value);
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if let Some((counts, suppressed)) = section_summary {
        map.insert("summary".into(), Value::Object(counts));
        if let Some(total) = suppressed {
            map.insert("suppressed".into(), Value::from(total));
        }
    }
    map.retain(|name, _| {
        matches!(
            name.as_str(),
            "protocol_version"
                | "schema_version"
                | "type_aware"
                | "version"
                | "language"
                | "kind"
                | "total_issues"
                | "gate_outcomes"
                | "summary"
                | "suppressed"
                | "checks"
                | "health"
                | "packages"
                | "changed_since"
                | "baseline"
                | "verdict"
                | "base_ref"
                | "base_description"
                | "base_sha"
                | "head_sha"
                | "changed_files_count"
                | "analyses"
                | "attribution"
                | "exit_code"
        )
    });
    map.insert("profile".into(), Value::from("summary"));
    if let Some(summary) = map.get_mut("summary") {
        project_scalar_summary(summary);
    }
    if let Some(changed) = map.get_mut("changed_since") {
        project_changed_since(changed);
    }
    if let Some(baseline) = map.get_mut("baseline") {
        project_baseline(baseline);
    }
}

/// Strips nested detail arrays from `summary`, keeping scalar counts and nested
/// scalar-only maps (such as `stats` and `by_rule`).
fn project_scalar_summary(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    map.retain(|_, field| match field {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        Value::Array(_) => false,
        Value::Object(_) => {
            project_scalar_summary(field);
            true
        }
    });
}

/// Replaces the `changed_files` path array in `changed_since` with its scalar count.
fn project_changed_since(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if let Some(files) = map.remove("changed_files").and_then(|v| match v {
        Value::Array(items) => Some(items.len()),
        _ => None,
    }) {
        map.insert("changed_files_count".into(), Value::from(files));
    }
}

/// Replaces the `stale` detail array in `baseline` with its scalar count.
fn project_baseline(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if let Some(stale) = map.remove("stale").and_then(|v| match v {
        Value::Array(items) => Some(items.len()),
        _ => None,
    }) {
        map.insert("stale_count".into(), Value::from(stale));
    }
}

/// Computes per-check finding counts and total suppressed count for combined
/// reports that hold a `sections` map.
fn build_section_summary(value: &Value) -> Option<(serde_json::Map<String, Value>, Option<u64>)> {
    let sections = value.get("sections")?.as_object()?;
    let mut counts = serde_json::Map::new();
    if let Some(checks) = value.get("checks").and_then(Value::as_array) {
        for check in checks.iter().filter_map(Value::as_str) {
            counts.insert(check.to_owned(), Value::from(0_u64));
        }
    }
    for name in sections.keys() {
        counts
            .entry(name.clone())
            .or_insert_with(|| Value::from(0_u64));
    }
    for finding in value
        .get("findings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(check) = finding.get("check").and_then(Value::as_str) {
            let entry = counts
                .entry(check.to_owned())
                .or_insert_with(|| Value::from(0_u64));
            let next = entry.as_u64().unwrap_or(0).saturating_add(1);
            *entry = Value::from(next);
        }
    }
    let mut has_suppressed = false;
    let mut total_suppressed = 0_u64;
    for section in sections.values() {
        if let Some(count) = section.get("suppressed").and_then(Value::as_u64) {
            has_suppressed = true;
            total_suppressed = total_suppressed.saturating_add(count);
        }
    }
    Some((counts, has_suppressed.then_some(total_suppressed)))
}

fn summary_human(value: &Value) -> String {
    use std::fmt::Write as _;

    let kind = value["kind"].as_str().unwrap_or("report");
    let total = value["total_issues"].as_u64().unwrap_or(0);
    let noun = if total == 1 { "issue" } else { "issues" };
    let mut text = match kind {
        "combined" => format!("cargo fallow: {total} {noun}\n"),
        "audit" => {
            let verdict = value["verdict"].as_str().unwrap_or("unknown");
            format!("cargo fallow audit: {verdict} ({total} {noun})\n")
        }
        _ => format!("cargo fallow {kind}: {total} {noun}\n"),
    };
    if kind == "audit" {
        append_audit_summary(&mut text, value);
    }
    append_checks_summary(&mut text, value);
    if let Some(health) = value.get("health").and_then(Value::as_object)
        && let (Some(score), Some(grade)) = (
            health.get("score").and_then(Value::as_f64),
            health.get("grade").and_then(Value::as_str),
        )
    {
        let _ = writeln!(text, "Health (rust): {score:.1} ({grade})");
    }
    if let Some(suppressed) = value.get("suppressed").and_then(Value::as_u64)
        && suppressed > 0
    {
        let _ = writeln!(text, "Suppressed: {suppressed}");
    }
    if let Some(retirement) = value
        .get("summary")
        .and_then(|summary| summary.get("retirement"))
        .and_then(Value::as_object)
        && let Some(total) = retirement.get("total_candidates").and_then(Value::as_u64)
    {
        let high = retirement
            .get("high_confidence")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let medium = retirement
            .get("medium_confidence")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            text,
            "Retirement candidates: {total} ({high} high confidence, {medium} medium confidence)"
        );
    }
    append_gates_summary(&mut text, value);
    text
}

fn append_audit_summary(text: &mut String, value: &Value) {
    use std::fmt::Write as _;

    if let Some(base_ref) = value["base_ref"].as_str() {
        let files = value["changed_files_count"].as_u64().unwrap_or(0);
        let file_noun = if files == 1 { "file" } else { "files" };
        let _ = writeln!(text, "Base: `{base_ref}`, {files} changed {file_noun}");
    }
    let Some(attr) = value["attribution"].as_object() else {
        return;
    };
    if attr.get("gate").and_then(Value::as_str) != Some("new-only") {
        return;
    }
    let introduced = sum_fields(
        attr,
        &[
            "dead_code_introduced",
            "architecture_introduced",
            "complexity_introduced",
            "duplication_introduced",
        ],
    );
    let inherited = sum_fields(
        attr,
        &[
            "dead_code_inherited",
            "architecture_inherited",
            "complexity_inherited",
            "duplication_inherited",
        ],
    );
    let _ = writeln!(text, "Introduced: {introduced}, inherited: {inherited}");
}

fn append_checks_summary(text: &mut String, value: &Value) {
    use std::fmt::Write as _;

    let Some(checks) = value.get("checks").and_then(Value::as_array) else {
        return;
    };
    let Some(summary) = value.get("summary").and_then(Value::as_object) else {
        return;
    };
    let parts: Vec<String> = checks
        .iter()
        .filter_map(Value::as_str)
        .map(|name| {
            let count = summary.get(name).and_then(Value::as_u64).unwrap_or(0);
            format!("{name} ({count})")
        })
        .collect();
    if !parts.is_empty() {
        let _ = writeln!(text, "Checks: {}", parts.join(", "));
    }
}

fn append_gates_summary(text: &mut String, value: &Value) {
    use std::fmt::Write as _;

    let Some(gates) = value.get("gate_outcomes").and_then(Value::as_object) else {
        return;
    };
    if gates.is_empty() {
        return;
    }
    text.push_str("Gates:");
    for (name, outcome) in gates {
        let status = outcome["status"].as_str().unwrap_or("unknown");
        let enforced = outcome["enforced"].as_bool().unwrap_or(false);
        let suffix = if enforced { "" } else { ", not enforced" };
        let _ = write!(text, "\n  {name}: {status}{suffix}");
    }
    text.push('\n');
}

fn sum_fields(map: &serde_json::Map<String, Value>, keys: &[&str]) -> u64 {
    keys.iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_u64))
        .sum()
}
