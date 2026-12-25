//! The output formats of the CLI.

use clap::ValueEnum;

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
