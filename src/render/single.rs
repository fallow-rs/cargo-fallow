//! The output of one single-command run in each format.

use crate::error::{CliError, ErrorCode};
use crate::finding::codeclimate;
use crate::format::Format;
use crate::part::{Body, Single};
use crate::render;
use crate::section::pretty;

/// The text of `single` in `format`.
pub fn text(single: &Single, format: Format) -> Result<String, CliError> {
    let section = &single.part.section;
    match format {
        Format::Human => Ok(match &single.part.body {
            Body::Parse => render::parse_human(&single.gates()),
            Body::Legacy(legacy) => legacy.human.clone(),
        }),
        Format::Json => pretty(&single.json()),
        Format::Sarif => pretty(&render::part::sarif(&single.part)),
        Format::Codeclimate => pretty(&codeclimate(&section.findings)),
        Format::Compact => Ok(render::compact::lines(&section.findings)),
        Format::GithubAnnotations => Ok(render::github::annotations(
            &render::part::sarif(&single.part),
            render::github::path_prefix(),
        )),
        Format::GithubSummary => {
            let gates = single.gates();
            let sarif = render::part::sarif(&single.part);
            Ok(render::github::summary(
                &render::github::Summary {
                    kind: section.facts.kind,
                    total_issues: section.facts.total_issues,
                    exit_code: single.exit_code(),
                    mutants_line: render::github::mutants_line(&section.facts.detail),
                    gates: &gates,
                    sarif: &sarif,
                },
                render::github::path_prefix(),
            ))
        }
        Format::Markdown => {
            let command = section.facts.kind;
            let gates = single.gates();
            Ok(render::markdown::render(&render::markdown::Document {
                command,
                notes: render::human::run_lines(&single.policy),
                gates: &gates,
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

/// Writes `single` to stdout in `format` and returns the exit code.
pub fn write(single: &Single, format: Format) -> Result<u8, CliError> {
    let output = text(single, format)?;
    render::write_report(output.trim_end()).map_err(|err| CliError::output(&err))?;
    Ok(single.exit_code())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::section::{Checked, Facts, Section};

    #[test]
    fn codeclimate_of_a_section_without_findings_is_an_empty_array() {
        let single = Single::plain(Checked {
            report: Body::Parse,
            section: Section {
                findings: Vec::new(),
                facts: Facts::default(),
                gates: BTreeMap::new(),
            },
        });
        let output = text(&single, Format::Codeclimate).unwrap_or_default();
        assert_eq!(output, "[]");
    }
}
