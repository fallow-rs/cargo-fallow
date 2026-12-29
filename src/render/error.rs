//! Writes a [`CliError`] in the format of the run.

use std::io;

use fallow_report_protocol::ErrorOutput;
use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

use crate::console;
use crate::error::CliError;
use crate::format::Format;

/// Writes the error. JSON goes to stdout as an error document. The other
/// formats write `error: <message>` to stderr.
pub fn emit(error: &CliError, format: Format) {
    // A failed write of the error changes nothing: the exit code stays 2.
    let _ = match format {
        Format::Json => emit_json(error),
        Format::Human
        | Format::Sarif
        | Format::Codeclimate
        | Format::Compact
        | Format::Markdown
        | Format::Badge
        | Format::PrCommentGithub
        | Format::PrCommentGitlab
        | Format::ReviewGithub
        | Format::ReviewGitlab => emit_text(error),
        Format::GithubSummary => emit_summary(error),
        Format::GithubAnnotations => emit_annotation(error),
    };
}

fn emit_json(error: &CliError) -> io::Result<()> {
    let document = ErrorOutput::new(error.message.clone(), EXIT_INVALID_INPUT)
        .with_code(Some(error.code.as_str().to_owned()))
        .with_help(error.help.clone());
    let text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    console::write_stdout(&text)
}

/// The error as a workflow command on stdout, so the job shows it, and as
/// text on stderr.
fn emit_annotation(error: &CliError) -> io::Result<()> {
    let mut text = error.message.clone();
    if let Some(help) = &error.help {
        text.push(' ');
        text.push_str(help);
    }
    console::write_stdout(&format!(
        "::error title=cargo-fallow {}::{}",
        error.code.as_str(),
        super::github::data_escape(&text)
    ))?;
    emit_text(error)
}

/// The error as a job summary on stdout, the same as the summary filter
/// of the action, and as text on stderr.
fn emit_summary(error: &CliError) -> io::Result<()> {
    let mut text = format!(
        "### cargo fallow\n\nThe run failed with exit code {EXIT_INVALID_INPUT}: {}\n\n- Code: `{}`",
        super::markdown::escape(&error.message),
        error.code.as_str()
    );
    if let Some(help) = &error.help {
        text.push_str("\n- Help: ");
        text.push_str(&super::markdown::escape(help));
    }
    console::write_stdout(&text)?;
    emit_text(error)
}

fn emit_text(error: &CliError) -> io::Result<()> {
    // A message can hold the last lines of a failed build, so its line
    // breaks stay.
    let mut text = format!("error: {}", console::printable_lines(&error.message));
    if let Some(help) = &error.help {
        text.push_str("\nhelp: ");
        text.push_str(&console::printable_lines(help));
    }
    console::write_stderr(&text)
}
