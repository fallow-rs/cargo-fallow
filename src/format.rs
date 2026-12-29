//! The output formats of the CLI, and the JSON text of a report.

use std::io;

use clap::ValueEnum;
use fallow_report_protocol::TypeAwareStatus;
use serde_json::{Map, Value};

use crate::error::CliError;
use crate::report::{PROTOCOL_VERSION, SCHEMA_VERSION};

/// The output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// A short summary for a person.
    Human,
    /// The report as JSON.
    Json,
    /// A SARIF 2.1.0 log.
    Sarif,
    /// A CodeClimate report: a JSON array of issues, for GitLab code quality.
    Codeclimate,
    /// One line for each finding: `path:line:col: rule: message`.
    Compact,
    /// Markdown with a gate table and one table for each check, for a pull
    /// request body.
    Markdown,
    /// GitHub workflow commands: one annotation for each finding, at most 50,
    /// the errors first.
    GithubAnnotations,
    /// A GitHub job summary in markdown: the gate table and the findings.
    GithubSummary,
    /// A flat SVG badge with the health grade. Only `check` gives it, and it
    /// exits 0 also when a gate fails.
    Badge,
}

/// The value parser of `--format` for a command with only human and JSON
/// output, so the help lists only these two values.
pub fn human_or_json() -> impl clap::builder::TypedValueParser<Value = Format> {
    use clap::builder::TypedValueParser as _;
    clap::builder::PossibleValuesParser::new(["human", "json"]).map(|value| {
        if value == "json" {
            Format::Json
        } else {
            Format::Human
        }
    })
}

/// A report as pretty JSON with the report header. Each report type goes
/// through one JSON tree, so the binary holds the pretty printer one time and
/// not one time for each type.
pub fn report_text(report: &impl serde::Serialize) -> Result<String, CliError> {
    pretty(&with_header(to_value(report)?)?)
}

/// A JSON tree as pretty JSON.
pub fn pretty(value: &Value) -> Result<String, CliError> {
    serde_json::to_string_pretty(value).map_err(|err| CliError::output(&io::Error::other(err)))
}

/// The report with the members of the report header first: `protocol_version`,
/// `schema_version` and `type_aware`. A member that the report has keeps its
/// value. Without one, the version is the current one, and the report uses no
/// type analysis.
pub fn with_header(report: Value) -> Result<Value, CliError> {
    let Value::Object(mut members) = report else {
        return Ok(report);
    };
    let mut document = Map::new();
    for (name, default) in [
        ("protocol_version", Value::from(PROTOCOL_VERSION)),
        ("schema_version", Value::from(SCHEMA_VERSION)),
        ("type_aware", to_value(&TypeAwareStatus::default())?),
    ] {
        document.insert(
            name.to_owned(),
            members.shift_remove(name).unwrap_or(default),
        );
    }
    document.extend(members);
    Ok(Value::Object(document))
}

/// A value as a JSON tree.
pub fn to_value(value: &impl serde::Serialize) -> Result<Value, CliError> {
    serde_json::to_value(value).map_err(|err| CliError::output(&io::Error::other(err)))
}
