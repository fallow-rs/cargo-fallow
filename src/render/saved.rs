//! Reuse the findings, gates and rule descriptions of a completed run.

use std::collections::BTreeMap;
use std::path::Path;

use fallow_report_protocol::{GateFile, GateFileReason, GateOutcome, GateStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::output::{Output, invalid};
use super::sarif::{Log, Note, Row};
use super::{compact, github, human, markdown, review};
use crate::error::CliError;
use crate::finding::{Finding, codeclimate};
use crate::format::Format;
use crate::report::{PROTOCOL_VERSION, RustGateName, SCHEMA_VERSION};
use crate::rules::Rules;
use crate::runner::CheckName;
use crate::section::{Detail, pretty, to_value};

/// Details that the native check reports omit. The combined report already
/// has its own array of shared findings.
#[derive(Serialize, Deserialize, schemars::JsonSchema)]
pub struct RenderData {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    prefix: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    context: Vec<String>,
    rules: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    notifications: Vec<Note>,
    successful: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    findings: Option<Vec<Finding>>,
}

/// Save only the information the shared findings and gates cannot provide.
pub fn attach(
    value: &mut Value,
    log: Log,
    context: Vec<String>,
    findings: Option<&[Finding]>,
) -> Result<(), CliError> {
    let mut data = to_value(&RenderData {
        prefix: github::path_prefix(),
        context,
        rules: log.rules,
        notifications: log.notes,
        successful: log.successful,
        findings: None,
    })?;
    if let Some(rows) = findings {
        data["findings"] = to_value(&rows)?;
    }
    value["render"] = data;
    Ok(())
}

type Gates = BTreeMap<RustGateName, GateOutcome>;

/// A saved run gives a summary its original exit code. The render itself has no gates.
pub fn run(
    from: &Path,
    mutation: Option<&Path>,
    format: Format,
    output: &Output,
) -> Result<u8, CliError> {
    let value = read(from)?;
    let mut saved = Saved::load(&value)
        .map_err(|err| invalid(format!("{}: {}", from.display(), err.message)))?;
    if let Some(path) = mutation {
        if saved.kind == "mutation" {
            return Err(invalid("Use `--mutation-report` with a static report"));
        }
        let other = read(path)?;
        saved.mutation = Some(
            join_mutation(&other, &mut saved.gates)
                .map_err(|err| invalid(format!("{}: {}", path.display(), err.message)))?,
        );
    }
    crate::workspace::check_outputs_nearby()?;
    output.write(format, &|f| saved.text(f))?;
    Ok(0)
}

fn read(path: &Path) -> Result<Value, CliError> {
    let fail = |message: String| invalid(format!("{}: {message}", path.display()));
    let text =
        crate::fsio::read_bounded(path, 128 * 1024 * 1024).map_err(|err| fail(err.to_string()))?;
    let value: Value = serde_json::from_str(&text).map_err(|err| fail(err.to_string()))?;
    if value["language"] != "rust"
        || value["protocol_version"] != PROTOCOL_VERSION
        || value["schema_version"] != SCHEMA_VERSION
        || value["profile"] == "lean"
        || value["profile"] == "summary"
    {
        return Err(fail(
            "Expected a full Rust report from `--format json` without `--lean` or `--summary`"
                .into(),
        ));
    }
    Ok(value)
}

fn decode<'a, T: Deserialize<'a>>(value: &'a Value) -> Result<T, CliError> {
    T::deserialize(value).map_err(|e| invalid(e.to_string()))
}

struct Saved<'a> {
    raw: &'a Value,
    kind: &'a str,
    total: usize,
    checks: Vec<&'static str>,
    data: RenderData,
    findings: Vec<Finding>,
    gates: Gates,
    mutation: Option<String>,
}

impl<'a> Saved<'a> {
    fn load(raw: &'a Value) -> Result<Self, CliError> {
        let kind: &str = decode(&raw["kind"])?;
        if !raw["version"].is_string() || !raw["render"].is_object() {
            return Err(invalid(
                "Missing report details. Save a new full report with `--format json`.",
            ));
        }
        let mut data: RenderData = decode(&raw["render"])?;
        let total = decode(&raw["total_issues"])?;
        let gates = gates(raw)?;
        let (findings, checks) = match kind {
            "combined" | "dead-code" | "health" => {
                let findings: Vec<Finding> = decode(&raw["findings"])?;
                let checks = check_list(raw)?;
                if total != findings.len() || !raw["sections"].is_object() {
                    return Err(invalid("Incomplete combined report"));
                }
                (findings, checks)
            }
            "architecture" | "duplication" | "api" | "security" | "flags" | "mutation" => (
                data.findings
                    .take()
                    .ok_or_else(|| invalid("Missing shared findings"))?,
                Vec::new(),
            ),
            _ => return Err(invalid("Expected an analysis report")),
        };
        if findings.iter().any(|f| {
            f.id.len() != 16
                || !f.id.bytes().all(|c| c.is_ascii_hexdigit())
                || f.location.line == Some(0)
        }) {
            return Err(invalid("Invalid finding id or location"));
        }
        let line = if kind == "mutation" {
            github::mutants_line(&detail(raw)?)
        } else {
            None
        };
        Ok(Self {
            raw,
            kind,
            total,
            checks,
            data,
            findings,
            gates,
            mutation: line,
        })
    }

    fn text(&self, format: Format) -> Result<String, CliError> {
        let prefix = &self.data.prefix;
        match format {
            Format::Human => {
                let mut lines = vec![format!("cargo fallow {}: {} issues", self.kind, self.total)];
                lines.extend(self.data.context.iter().cloned());
                lines.extend(self.mutation.iter().cloned());
                lines.push(compact::lines(&self.findings));
                lines.push(human::gates_block(&self.gates));
                Ok(crate::console::printable_lines(&lines.join("\n")))
            }
            Format::Json => pretty(self.raw),
            Format::Sarif => {
                let mut value = self.log()?.to_value();
                value["runs"][0]["tool"]["driver"]["version"] = self.raw["version"].clone();
                pretty(&value)
            }
            Format::Codeclimate => pretty(&codeclimate(&self.findings)),
            Format::Compact => Ok(compact::lines(&self.findings)),
            Format::Markdown => self.markdown(),
            Format::GithubAnnotations => Ok(github::annotations(&self.log()?.rows, prefix)),
            Format::Badge => Err(invalid("A saved report has no badge")),
            _ => review::render(
                format,
                &github::Summary {
                    kind: self.kind,
                    total_issues: self.total,
                    exit_code: u8::from(self.gates.values().any(GateOutcome::fails_run)),
                    note: self.mutation.clone(),
                    gates: &self.gates,
                    rows: &self.log()?.rows,
                },
                &self.findings,
                prefix,
            ),
        }
    }

    fn markdown(&self) -> Result<String, CliError> {
        let mut groups = Vec::new();
        let mut rest = self.findings.as_slice();
        if self.checks.is_empty() {
            groups.push(markdown::Group {
                check: self.kind,
                findings: rest,
            });
        } else {
            for &check in &self.checks {
                let count = rest.iter().take_while(|row| row.check == check).count();
                let (findings, tail) = rest.split_at(count);
                rest = tail;
                if check != "parse" || count != 0 {
                    groups.push(markdown::Group { check, findings });
                }
            }
            if !rest.is_empty() {
                return Err(invalid("The checks and findings disagree"));
            }
        }
        Ok(markdown::render(&markdown::Document {
            command: self.kind,
            notes: self.data.context.clone(),
            gates: &self.gates,
            groups,
        }))
    }

    fn log(&self) -> Result<Log, CliError> {
        let mut survivors = self.raw["mutants"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["status"] == "survived");
        let mut rows = Vec::with_capacity(self.findings.len());
        let levels = Rules::default();
        for finding in &self.findings {
            let mut row = Row::of_finding(finding, &levels);
            if let Some(place) = &mut row.place {
                match finding.check {
                    "deps" | "visibility" if finding.rule != crate::suppress::STALE_RULE => {
                        place.start_line = finding.location.line;
                        place.start_column = finding.location.column;
                        place.end_line = None;
                    }
                    "parse" if !self.checks.is_empty() => {
                        place.start_line = None;
                        place.start_column = None;
                        if !self
                            .gates
                            .get(&RustGateName::ParseError)
                            .is_some_and(GateOutcome::fails_run)
                        {
                            row.level = "warning";
                        }
                    }
                    "mutation" => {
                        let mutant = survivors
                            .next()
                            .ok_or_else(|| invalid("Missing surviving mutant"))?;
                        row.mutant_id = Some(decode(&mutant["id"])?);
                        row.rule = RustGateName::SurvivingMutants.as_str().into();
                        place.start_column = None;
                    }
                    _ => {}
                }
            }
            rows.push(row);
        }
        if matches!(self.kind, "security" | "flags") {
            rows.extend(crate::render::sarif::parse_rows(&self.gates).rows);
        }
        Ok(Log {
            rules: self.data.rules.clone(),
            rows,
            notes: self.data.notifications.clone(),
            successful: self.data.successful,
        })
    }
}

fn check_list(raw: &Value) -> Result<Vec<&'static str>, CliError> {
    let names: Vec<&str> = decode(&raw["checks"])?;
    if names.is_empty() || names.len() > CheckName::ALL.len() {
        return Err(invalid("Invalid list of checks"));
    }
    names
        .into_iter()
        .map(|name| {
            CheckName::ALL
                .iter()
                .map(|check| check.as_str())
                .find(|&check| check == name)
                .ok_or_else(|| invalid("Unknown check"))
        })
        .collect()
}

/// The protocol crate serializes gates. Read the fields that the output uses.
fn gates(raw: &Value) -> Result<Gates, CliError> {
    let entries = raw["gate_outcomes"]
        .as_object()
        .ok_or_else(|| invalid("Missing gate outcomes"))?;
    let mut gates = Gates::new();
    for (key, gate) in entries {
        let name = RustGateName::ALL
            .into_iter()
            .find(|name| name.as_str() == key)
            .ok_or_else(|| invalid("Unknown gate"))?;
        let status = match gate["status"].as_str() {
            Some("pass") => GateStatus::Pass,
            Some("warn") => GateStatus::Warn,
            Some("fail") => GateStatus::Fail,
            Some("skipped") => GateStatus::Skipped,
            _ => return Err(invalid("Invalid gate status")),
        };
        let mut outcome = GateOutcome::new(status, decode(&gate["enforced"])?);
        outcome.observed = decode(&gate["observed"])?;
        if let Some(files) = gate["files"].as_array() {
            for file in files {
                outcome.files.push(GateFile {
                    path: decode(&file["path"])?,
                    error_count: decode(&file["error_count"])?,
                    panicked: decode(&file["panicked"])?,
                    reason: (file["reason"] == "nesting-too-deep")
                        .then_some(GateFileReason::NestingTooDeep),
                });
            }
        }
        gates.insert(name, outcome);
    }
    Ok(gates)
}

fn detail(raw: &Value) -> Result<Detail, CliError> {
    let summary = &raw["summary"];
    let score: Option<f64> = decode(&summary["score"])?;
    if raw["kind"] != "mutation" || score.is_some_and(|s| !(0.0..=100.0).contains(&s)) {
        return Err(invalid("Expected a mutation report with a valid score"));
    }
    Ok(Detail::Mutants {
        score,
        killed: decode(&summary["killed"])?,
        survived: decode(&summary["survived"])?,
        no_coverage: decode(&summary["no_coverage"])?,
        timeout: decode(&summary["timeout"])?,
        pending: decode(&summary["pending"])?,
    })
}

fn join_mutation(raw: &Value, target: &mut Gates) -> Result<String, CliError> {
    let detail = detail(raw)?;
    let mut gates = gates(raw)?;
    if !gates.contains_key(&RustGateName::SurvivingMutants) {
        return Err(invalid("Missing mutation gate"));
    }
    for name in [
        RustGateName::SurvivingMutants,
        RustGateName::TimedOutMutants,
        RustGateName::UncoveredMutants,
    ] {
        target.extend(gates.remove_entry(&name));
    }
    Ok(github::mutants_line(&detail).unwrap_or_else(|| {
        format!(
            "Mutation score unavailable. {} killed, {} survived, {} pending.",
            raw["summary"]["killed"], raw["summary"]["survived"], raw["summary"]["pending"]
        )
    }))
}
