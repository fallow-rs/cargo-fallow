//! The output of one single-command section in each format.

use crate::error::{CliError, ErrorCode};
use crate::finding::codeclimate;
use crate::format::Format;
use crate::render;
use crate::section::{Section, pretty};

/// The text of `section` in `format`.
pub fn text(section: &Section, format: Format) -> Result<String, CliError> {
    match format {
        Format::Human => Ok(section.human.clone()),
        Format::Json => pretty(&section.json),
        Format::Sarif => pretty(&section.sarif),
        Format::Codeclimate => pretty(&codeclimate(&section.findings)),
        Format::Compact => Ok(render::compact::lines(&section.findings)),
        Format::GithubAnnotations => Ok(render::github::annotations(
            &section.sarif,
            render::github::path_prefix(),
        )),
        Format::GithubSummary => Ok(render::github::summary(
            &render::github::Summary {
                kind: section.facts.kind,
                total_issues: section.facts.total_issues,
                exit_code: section.exit_code(),
                mutants_line: render::github::mutants_line(&section.facts.detail),
                gates: &section.gates,
                sarif: &section.sarif,
            },
            render::github::path_prefix(),
        )),
        Format::Markdown => {
            let command = section.facts.kind;
            Ok(render::markdown::render(&render::markdown::Document {
                command,
                notes: section.facts.notes.clone(),
                gates: &section.gates,
                groups: vec![render::markdown::Group {
                    check: command,
                    findings: &section.findings,
                }],
            }))
        }
        Format::Badge => Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--format badge` needs the health score of `cargo fallow check`",
        )
        .with_help("Run `cargo fallow check --format badge`.")),
    }
}

/// Writes `section` to stdout in `format` and returns the exit code.
pub fn write(section: &Section, format: Format) -> Result<u8, CliError> {
    let output = text(section, format)?;
    render::write_report(output.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(section.exit_code())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::Value;

    use super::*;
    use crate::section::Facts;

    #[test]
    fn codeclimate_of_a_section_without_findings_is_an_empty_array() {
        let section = Section {
            human: String::new(),
            json: Value::Null,
            sarif: Value::Null,
            findings: Vec::new(),
            facts: Facts::default(),
            gates: BTreeMap::new(),
        };
        let output = text(&section, Format::Codeclimate).unwrap_or_default();
        assert_eq!(output, "[]");
    }
}
