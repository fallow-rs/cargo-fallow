//! The output of one single-command run in each format.

use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::finding::codeclimate;
use crate::format::Format;
use crate::gates::RustGateName;
use crate::part::{Body, Single};
use crate::render;
use crate::render::sarif::Note;
use crate::section::pretty;

/// The human text of a single command.
fn human(single: &Single) -> String {
    match &single.part.body {
        Body::Parse => render::parse_human(&single.gates()),
        Body::Legacy(legacy) => legacy.human.clone(),
        _ => {
            let mut text = String::new();
            if let Some(changed) = &single.policy.changed_since {
                text.push_str(&render::human::changed_line(changed));
            }
            if let Some(packages) = &single.policy.packages {
                text.push_str(&render::human::packages_line(packages));
            }
            if let Some((summary, gate)) = &single.policy.baseline {
                text.push_str(&render::human::baseline_line(summary));
                if gate.fails_run() {
                    text.push_str(
                        "The `stale-baseline` gate fails: remove the stale entries with `--save-baseline`.\n",
                    );
                }
            }
            text.push_str(&render::part::human_body(&single.part));
            text.push_str(&render::human::gates_block(&single.part.section.gates));
            if let Some((_, gate)) = &single.policy.baseline {
                text.push_str(&render::gate_block_line(RustGateName::StaleBaseline, gate));
            }
            text.push('\n');
            if let Body::Mutants(report) = &single.part.body {
                text.push_str(render::mutants::closing(report));
            }
            text
        }
    }
}

/// The SARIF JSON log of a single command, with `stale-baseline` last.
fn sarif(single: &Single) -> Value {
    match &single.part.body {
        Body::Legacy(legacy) => legacy.sarif.clone(),
        _ => {
            let mut log = render::part::log(&single.part, &single.policy.levels);
            if let Some((_, gate)) = &single.policy.baseline
                && let Some(note) = Note::of_gate(RustGateName::StaleBaseline, gate)
            {
                log.notes.push(note);
            }
            log.to_value()
        }
    }
}

/// The text of `single` in `format`.
pub fn text(single: &Single, format: Format) -> Result<String, CliError> {
    let section = &single.part.section;
    match format {
        Format::Human => Ok(human(single)),
        Format::Json => pretty(&single.json()?),
        Format::Sarif => pretty(&sarif(single)),
        Format::Codeclimate => pretty(&codeclimate(&section.findings)),
        Format::Compact => Ok(render::compact::lines(&section.findings)),
        Format::GithubAnnotations => Ok(render::github::annotations(
            &sarif(single),
            render::github::path_prefix(),
        )),
        Format::GithubSummary => {
            let gates = single.gates();
            let log = sarif(single);
            Ok(render::github::summary(
                &render::github::Summary {
                    kind: section.facts.kind,
                    total_issues: section.facts.total_issues,
                    exit_code: single.exit_code(),
                    mutants_line: render::github::mutants_line(&section.facts.detail),
                    gates: &gates,
                    sarif: &log,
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
