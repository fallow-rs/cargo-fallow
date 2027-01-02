//! The output of one single-command run in each format.

use crate::error::{CliError, ErrorCode};
use crate::finding::codeclimate;
use crate::format::Format;
use crate::part::{Body, Single};
use crate::render;
use crate::render::sarif::{Log, Note};
use crate::report::RustGateName;
use crate::section::pretty;

/// The human text of a single command.
fn human(single: &Single) -> String {
    match &single.part.body {
        Body::Parse => render::parse_human(&single.gates()),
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
                text.push_str(&render::human::gate_entry(
                    RustGateName::StaleBaseline,
                    gate,
                ));
            }
            text.push('\n');
            if let Body::Mutants(report) = &single.part.body {
                text.push_str(render::mutants::closing(report));
            }
            text
        }
    }
}

/// The typed SARIF log of a single command, with `stale-baseline` last.
fn log(single: &Single) -> Log {
    let mut log = render::part::log(&single.part, &single.policy.levels);
    if let Some((_, gate)) = &single.policy.baseline {
        log.notes
            .extend(Note::of_gate(RustGateName::StaleBaseline, gate));
    }
    log
}

/// The text of `single` in `format`.
pub fn text(single: &Single, format: Format) -> Result<String, CliError> {
    let section = &single.part.section;
    match format {
        Format::Human => Ok(human(single)),
        Format::Json => {
            let mut value = single.json()?;
            render::saved::attach(
                &mut value,
                log(single),
                render::human::run_lines(&single.policy),
                Some(&section.findings),
            )?;
            pretty(&value)
        }
        Format::Sarif => pretty(&log(single).to_value()),
        Format::Codeclimate => pretty(&codeclimate(&section.findings)),
        Format::Compact => {
            let mut out = render::compact::lines(&section.findings);
            if let Body::Flags(report) = &single.part.body
                && let Some(plan) = &report.summary.retirement
            {
                let extra = crate::flags::retirement::compact_lines(plan);
                if !extra.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&extra.join("\n"));
                }
            }
            Ok(out)
        }
        Format::GithubAnnotations => Ok(render::github::annotations(
            &log(single).rows,
            &render::github::path_prefix(),
        )),
        Format::GithubSummary
        | Format::PrCommentGithub
        | Format::PrCommentGitlab
        | Format::ReviewGithub
        | Format::ReviewGitlab => {
            let gates = single.gates();
            let log = log(single);
            render::review::render(
                format,
                &render::github::Summary {
                    kind: section.facts.kind,
                    total_issues: section.facts.total_issues,
                    exit_code: single.exit_code(),
                    note: render::github::mutants_line(&section.facts.detail),
                    gates: &gates,
                    rows: &log.rows,
                },
                &section.findings,
                &render::github::path_prefix(),
            )
        }
        Format::Markdown => {
            let command = section.facts.kind;
            let gates = single.gates();
            let mut out = render::markdown::render(&render::markdown::Document {
                command,
                notes: render::human::run_lines(&single.policy),
                gates: &gates,
                groups: vec![render::markdown::Group {
                    check: command,
                    findings: &section.findings,
                }],
            });
            if let Body::Flags(report) = &single.part.body
                && let Some(plan) = &report.summary.retirement
            {
                out.push_str(&crate::flags::retirement::markdown_section(plan));
            }
            Ok(out)
        }
        Format::Badge => Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`--format badge` needs the health score of `cargo fallow`",
        )
        .with_help("Run `cargo fallow --format badge`.")),
    }
}

/// Write all requested formats from this run.
pub fn write(
    single: &Single,
    format: Format,
    output: &render::output::Output,
) -> Result<u8, CliError> {
    output.write(format, &|f| text(single, f))?;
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
