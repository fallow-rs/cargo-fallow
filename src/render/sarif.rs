//! The SARIF 2.1.0 log.
//!
//! A CI system that reads only SARIF must see a failed gate. Each file of a
//! failed gate becomes a result, and each failed gate becomes a tool
//! execution notification. A failed gate is not a tool failure, so
//! `executionSuccessful` stays true.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fallow_report_protocol::{GateFile, GateFileReason, GateOutcome, GateStatus};
use serde_json::{Value, json};

use crate::finding::{Finding, Location};
use crate::report::RustGateName;
use crate::report::TOOL_VERSION;
use crate::rules::{Level, Rules};

const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const SARIF_VERSION: &str = "2.1.0";
const TOOL_NAME: &str = "cargo-fallow";
const INFORMATION_URI: &str = "https://github.com/fallow-rs/cargo-fallow";

/// A file location in a SARIF result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The workspace-relative file path.
    pub path: String,
    /// One-based start line, when known.
    pub start_line: Option<u32>,
    /// One-based start column, when known.
    pub start_column: Option<u32>,
    /// One-based end line, when known.
    pub end_line: Option<u32>,
}

impl Place {
    /// A place with line and column filled in (defaulting to 1), matching
    /// structure check locations.
    pub fn filled(location: &Location) -> Self {
        let line = location.line.unwrap_or(1).max(1);
        let col = location.column.unwrap_or(1).max(1);
        Self {
            path: location.path.clone(),
            start_line: Some(line),
            start_column: Some(col),
            end_line: location.end_line.map(|end| end.max(line)),
        }
    }
}

/// One typed SARIF result row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The SARIF `ruleId`.
    pub rule: String,
    /// The SARIF `level` (`"error"`, `"warning"`, or `"note"`).
    pub level: &'static str,
    /// The result message text.
    pub message: String,
    /// The primary location, when the result points to a file.
    pub place: Option<Place>,
    /// Related locations of the result.
    pub related: Vec<Place>,
    /// The mutant id for `partialFingerprints.mutantId`, when present.
    pub mutant_id: Option<String>,
}

impl Row {
    /// Converts a shared [`Finding`] into a typed SARIF row, applying
    /// configured rule `levels`.
    pub fn of_finding(finding: &Finding, levels: &Rules) -> Self {
        Self {
            rule: finding.rule.clone(),
            level: finding.severity.sarif_level(),
            message: finding.message.clone(),
            place: Some(Place::filled(&finding.location)),
            related: finding
                .related_locations
                .iter()
                .map(Place::filled)
                .collect(),
            mutant_id: None,
        }
        .leveled(levels)
    }

    /// The row with the level that the rules table gives to its rule. A rule
    /// that the table does not name keeps its level.
    pub fn leveled(mut self, levels: &Rules) -> Self {
        match levels.level(&[&self.rule]) {
            Some(Level::Error) => self.level = "error",
            Some(Level::Warn) => self.level = "warning",
            _ => {}
        }
        self
    }
}

/// One SARIF tool execution notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// The SARIF notification level (`"error"` or `"warning"`).
    pub level: &'static str,
    /// The notification message text.
    pub text: String,
    /// The descriptor id.
    pub id: String,
}

impl Note {
    /// The SARIF notification of a gate that did not pass, or `None` when it
    /// passed or did not run.
    pub fn of_gate(name: RustGateName, outcome: &GateOutcome) -> Option<Self> {
        let level = level(outcome)?;
        let status = if outcome.status == GateStatus::Warn {
            "warned"
        } else {
            "failed"
        };
        let enforced = if outcome.enforced {
            "enforced"
        } else {
            "not enforced"
        };
        Some(Self {
            level,
            text: format!("The `{}` gate {status} ({enforced}).", name.as_str()),
            id: name.as_str().to_owned(),
        })
    }
}

/// A typed SARIF log before serialization to JSON.
#[derive(Debug, Clone)]
pub struct Log {
    /// The id and the short description of each used rule, in output order.
    pub rules: Vec<(String, String)>,
    /// The result rows.
    pub rows: Vec<Row>,
    /// Tool execution notifications.
    pub notes: Vec<Note>,
    /// True when the tool execution succeeded.
    pub successful: bool,
}

impl Log {
    /// The log of a run with no result.
    pub const fn empty() -> Self {
        Self {
            rules: Vec::new(),
            rows: Vec::new(),
            notes: Vec::new(),
            successful: true,
        }
    }

    /// Adds the rules, the rows and the notes of `other` after its own. A rule
    /// that both logs have stays at its first place.
    pub fn merge(&mut self, other: Self) {
        for rule in other.rules {
            if !self.rules.iter().any(|(id, _)| *id == rule.0) {
                self.rules.push(rule);
            }
        }
        self.rows.extend(other.rows);
        self.notes.extend(other.notes);
        self.successful &= other.successful;
    }

    /// Serializes this typed log into a SARIF 2.1.0 JSON document.
    pub fn to_value(&self) -> Value {
        let rules: Vec<Value> = self
            .rules
            .iter()
            .map(|(id, text)| {
                json!({
                    "id": id,
                    "shortDescription": { "text": text },
                })
            })
            .collect();
        let results: Vec<Value> = self.rows.iter().map(row_value).collect();
        let mut invocation = json!({ "executionSuccessful": self.successful });
        if !self.notes.is_empty() {
            invocation["toolExecutionNotifications"] = self
                .notes
                .iter()
                .map(|note| {
                    json!({
                        "level": note.level,
                        "message": { "text": note.text },
                        "descriptor": { "id": note.id },
                    })
                })
                .collect();
        }
        json!({
            "$schema": SARIF_SCHEMA,
            "version": SARIF_VERSION,
            "runs": [{
                "tool": {
                    "driver": {
                        "name": TOOL_NAME,
                        "version": TOOL_VERSION,
                        "informationUri": INFORMATION_URI,
                        "rules": rules,
                    }
                },
                "invocations": [invocation],
                "results": results,
            }],
        })
    }
}

/// Serializes one typed row into a SARIF result object.
fn row_value(row: &Row) -> Value {
    let mut value = json!({
        "ruleId": row.rule,
        "level": row.level,
        "message": { "text": row.message },
    });
    if let Some(place) = &row.place {
        value["locations"] = Value::Array(vec![location(place)]);
    }
    if !row.related.is_empty() {
        value["relatedLocations"] = row
            .related
            .iter()
            .enumerate()
            .map(|(index, place)| {
                let mut related = location(place);
                related["id"] = json!(index);
                related
            })
            .collect();
    }
    if let Some(id) = &row.mutant_id {
        value["partialFingerprints"] = json!({ "mutantId": id });
    }
    value
}

/// A path as a URI: each byte outside the unreserved set is percent-encoded,
/// and each `/` stays. Without this, a `#` or a `%` in a path gives a wrong
/// location in each reader that decodes the `uri`.
fn uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            // A write to a `String` cannot fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Serializes one typed place into a SARIF location object.
fn location(place: &Place) -> Value {
    let mut physical = json!({
        "artifactLocation": { "uri": uri(&place.path) },
    });
    if place.start_line.is_some() || place.start_column.is_some() || place.end_line.is_some() {
        let mut region = serde_json::Map::new();
        if let Some(line) = place.start_line {
            region.insert("startLine".to_owned(), json!(line));
        }
        if let Some(col) = place.start_column {
            region.insert("startColumn".to_owned(), json!(col));
        }
        if let Some(end) = place.end_line {
            region.insert("endLine".to_owned(), json!(end));
        }
        physical["region"] = Value::Object(region);
    }
    json!({ "physicalLocation": physical })
}

/// The typed SARIF log of the gates of a `check` run. Each file of a failed
/// gate is a result.
pub fn gate_rows(gates: &BTreeMap<RustGateName, GateOutcome>) -> Log {
    let mut rules = Vec::new();
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    for (name, outcome) in gates {
        let Some(gate_level) = level(outcome) else {
            continue;
        };
        if let Some(note) = Note::of_gate(*name, outcome) {
            notes.push(note);
        }
        if !outcome.files.is_empty() {
            rules.push((name.as_str().to_owned(), rule_description(*name).to_owned()));
        }
        for file in &outcome.files {
            rows.push(Row {
                rule: name.as_str().to_owned(),
                level: gate_level,
                message: file_message(*name, file).to_owned(),
                place: Some(Place {
                    path: file.path.clone(),
                    start_line: None,
                    start_column: None,
                    end_line: None,
                }),
                related: Vec::new(),
                mutant_id: None,
            });
        }
    }
    Log {
        rules,
        rows,
        notes,
        successful: true,
    }
}

/// The SARIF level of a gate that did not pass, or `None` when it passed or
/// did not run. Only an enforced failure is an `error`, because only that
/// failure gives exit code 1.
const fn level(outcome: &GateOutcome) -> Option<&'static str> {
    match outcome.status {
        GateStatus::Fail if outcome.enforced => Some("error"),
        GateStatus::Fail | GateStatus::Warn => Some("warning"),
        GateStatus::Pass | GateStatus::Skipped => None,
    }
}

pub(super) const fn file_message(name: RustGateName, file: &GateFile) -> &'static str {
    match (name, file.reason) {
        (RustGateName::ParseError, Some(GateFileReason::NestingTooDeep)) => {
            "The file nests too deep to parse."
        }
        (RustGateName::ParseError, None) => "The file does not parse.",
        (RustGateName::ErrorSeverityFindings, _) => {
            "The file has a finding with the error severity."
        }
        (RustGateName::SurvivingMutants, _) => "The file has a mutant that no test detects.",
        (RustGateName::VisibilityFindings, _) => {
            "The file has an item whose visibility can be smaller."
        }
        // The structure gates count findings and list no gate files.
        (
            RustGateName::ApiRemovals
            | RustGateName::BoundaryViolations
            | RustGateName::DuplicationFindings
            | RustGateName::DuplicationThreshold
            | RustGateName::FileGrowth
            | RustGateName::StaleBaseline
            | RustGateName::HealthFindings
            | RustGateName::UnusedFiles,
            _,
        ) => "The file has a finding of the gate.",
    }
}

pub(super) const fn rule_description(name: RustGateName) -> &'static str {
    name.description()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Category, Draft, Impact, Severity};
    use crate::part::{Body, Part};
    use crate::policy::CheckPolicy;
    use crate::section::{Facts, Section};
    use crate::structure::report::count_gate;

    #[test]
    fn parse_error_message_names_the_reason() {
        let mut file = GateFile {
            path: "a.rs".to_owned(),
            error_count: 1,
            panicked: true,
            reason: None,
        };
        assert_eq!(
            file_message(RustGateName::ParseError, &file),
            "The file does not parse."
        );
        file.reason = Some(GateFileReason::NestingTooDeep);
        assert_eq!(
            file_message(RustGateName::ParseError, &file),
            "The file nests too deep to parse."
        );
    }

    #[test]
    fn a_failed_gate_becomes_a_notification_and_rules_list_only_used_ids() {
        let rules = BTreeMap::from([
            ("a".to_owned(), "Rule a.".to_owned()),
            ("b".to_owned(), "Rule b.".to_owned()),
        ]);
        let items = vec![
            Finding::new(Draft {
                check: "size",
                rule: "a",
                severity: Severity::Warning,
                message: "m".to_owned(),
                location: Location::at("x.rs", 3, 1),
                identity: &[],
                category: Category::Complexity,
                impact: Impact::Minor,
            })
            .with_related(vec![Location::at("y.rs", 4, 1)]),
        ];
        let gates = BTreeMap::from([(RustGateName::FileGrowth, count_gate(1, true))]);
        let part = Part {
            body: Body::Parse,
            section: Section {
                findings: items,
                facts: Facts::default(),
                gates,
            },
            policy: CheckPolicy::default(),
        };
        let log = crate::render::part::of_findings(&rules, &part, &Rules::default()).to_value();
        let run = &log["runs"][0];
        assert_eq!(
            run["tool"]["driver"]["rules"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            run["results"][0]["locations"][0]["physicalLocation"]["region"]["startLine"],
            3
        );
        assert_eq!(run["results"][0]["relatedLocations"][0]["id"], 0);
        // A warning stays a warning, also when its gate is enforced.
        assert_eq!(run["results"][0]["level"], "warning");
        let notes = &run["invocations"][0]["toolExecutionNotifications"];
        assert_eq!(notes[0]["descriptor"]["id"], "file-growth");
        assert_eq!(notes[0]["level"], "error");
        assert_eq!(run["invocations"][0]["executionSuccessful"], true);
    }

    #[test]
    fn a_passed_gate_has_no_notification() {
        let gates = BTreeMap::from([(RustGateName::FileGrowth, count_gate(0, true))]);
        let part = Part {
            body: Body::Parse,
            section: Section {
                findings: Vec::new(),
                facts: Facts::default(),
                gates,
            },
            policy: CheckPolicy::default(),
        };
        let log =
            crate::render::part::of_findings(&BTreeMap::new(), &part, &Rules::default()).to_value();
        assert!(
            log["runs"][0]["invocations"][0]
                .get("toolExecutionNotifications")
                .is_none()
        );
    }

    #[test]
    fn a_log_has_the_sarif_shape_and_a_row_with_a_line_only() {
        let log = Log {
            rules: vec![("surviving-mutants".to_owned(), "Text.".to_owned())],
            rows: vec![Row {
                rule: "surviving-mutants".to_owned(),
                level: "error",
                message: "m".to_owned(),
                place: Some(Place {
                    path: "src/lib.rs".to_owned(),
                    start_line: Some(3),
                    start_column: None,
                    end_line: None,
                }),
                related: Vec::new(),
                mutant_id: Some("a1b2".to_owned()),
            }],
            notes: vec![Note {
                level: "error",
                text: "n".to_owned(),
                id: "surviving-mutants".to_owned(),
            }],
            successful: true,
        };
        assert_eq!(
            log.to_value(),
            json!({
                "$schema": SARIF_SCHEMA,
                "version": "2.1.0",
                "runs": [{
                    "tool": { "driver": {
                        "name": "cargo-fallow",
                        "version": TOOL_VERSION,
                        "informationUri": INFORMATION_URI,
                        "rules": [{
                            "id": "surviving-mutants",
                            "shortDescription": { "text": "Text." },
                        }],
                    }},
                    "invocations": [{
                        "executionSuccessful": true,
                        "toolExecutionNotifications": [{
                            "level": "error",
                            "message": { "text": "n" },
                            "descriptor": { "id": "surviving-mutants" },
                        }],
                    }],
                    "results": [{
                        "ruleId": "surviving-mutants",
                        "level": "error",
                        "message": { "text": "m" },
                        "locations": [{ "physicalLocation": {
                            "artifactLocation": { "uri": "src/lib.rs" },
                            "region": { "startLine": 3 },
                        }}],
                        "partialFingerprints": { "mutantId": "a1b2" },
                    }],
                }],
            })
        );
    }
}
