//! The output of a run.

pub mod badge;
pub mod compact;
pub mod deps;
pub mod github;
pub mod human;
pub mod markdown;
pub mod mutants;
pub mod part;
mod sarif;
pub mod single;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::time::Instant;

use fallow_report_protocol::{GateFile, GateOutcome};

use crate::gates::RustGateName;

/// The human gate block of the parse gate, with the files that do not parse.
pub fn parse_human(gates: &BTreeMap<RustGateName, GateOutcome>) -> String {
    human::gates_block(gates)
}

/// The SARIF log of the parse gate.
pub fn parse_sarif(gates: &BTreeMap<RustGateName, GateOutcome>) -> serde_json::Value {
    sarif::gate_log(gates)
}

/// The message of a file that does not parse.
pub const fn parse_message(file: &GateFile) -> &'static str {
    sarif::file_message(RustGateName::ParseError, file)
}

/// The SARIF notification of a gate that did not pass, or `None` when it
/// passed or did not run.
pub fn gate_notification(name: RustGateName, outcome: &GateOutcome) -> Option<serde_json::Value> {
    sarif::level(outcome).map(|level| sarif::notification(name, outcome, level))
}

/// The line of a gate in the human gate block.
pub fn gate_block_line(name: RustGateName, outcome: &GateOutcome) -> String {
    format!("\n  {}: {}", name.as_str(), human::gate_line(outcome))
}

/// The empty SARIF log of a run with no result.
pub fn empty_sarif() -> serde_json::Value {
    sarif::document(&[], &[], &[])
}

/// The gate outcome as one line for a person, for the reports of other commands.
pub fn gate_text(outcome: &fallow_report_protocol::GateOutcome) -> String {
    human::gate_line(outcome)
}

/// A SARIF log with one run, for the reports of other commands. Each gate that
/// did not pass becomes a tool execution notification.
pub fn sarif_document(
    rules: &[serde_json::Value],
    outcomes: &std::collections::BTreeMap<
        crate::gates::RustGateName,
        fallow_report_protocol::GateOutcome,
    >,
    results: &[serde_json::Value],
) -> serde_json::Value {
    let flagged: Vec<_> = outcomes
        .iter()
        .filter_map(|(name, outcome)| sarif::level(outcome).map(|level| (*name, outcome, level)))
        .collect();
    sarif::document(rules, &flagged, results)
}

/// Writes one block of text and a newline to stdout. A closed pipe counts as
/// success, so `cargo fallow | head` does not fail.
pub fn write_stdout(text: &str) -> io::Result<()> {
    ignore_broken_pipe(writeln!(io::stdout().lock(), "{text}"))
}

/// Writes the text of a report to stdout. An empty text writes nothing, so a
/// compact run with no finding has no output.
pub fn write_report(text: &str) -> io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    write_stdout(text)
}

/// Writes one block of text and a newline to stderr.
pub fn write_stderr(text: &str) -> io::Result<()> {
    ignore_broken_pipe(writeln!(io::stderr().lock(), "{text}"))
}

/// The text with a space for each control character and for each Unicode
/// line or paragraph separator. A name from the workspace, such as a file
/// path, can hold a line break or a terminal escape sequence. Use this
/// function for each such value in text for a person, so that the value
/// cannot start a line.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Writes `warning: <message>` to stderr, on one line. `--quiet` does not
/// hide it.
pub fn warn(message: &str) {
    // A warning is optional. A failed write must not stop the run.
    let _ = write_stderr(&warning_line(message));
}

/// The line of a warning. A message can hold a path or an error text.
fn warning_line(message: &str) -> String {
    format!("warning: {}", printable(message))
}

fn ignore_broken_pipe(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

/// Progress lines on stderr. `--quiet` hides them.
#[derive(Debug, Clone, Copy)]
pub struct Progress {
    quiet: bool,
}

impl Progress {
    /// A progress writer that writes nothing when `quiet` is true.
    pub const fn new(quiet: bool) -> Self {
        Self { quiet }
    }

    /// Writes one progress line.
    pub fn step(self, message: &str) {
        if self.quiet {
            return;
        }
        // Progress is optional. A failed write must not stop the run.
        let _ = write_stderr(message);
    }

    /// Writes the start line of a phase. The phase writes its time when the
    /// returned guard drops, also when the phase stops on an error. Several
    /// phases can run at the same time, so a start line alone does not show
    /// when the phase before it ended.
    #[must_use = "the phase ends when the guard drops"]
    pub fn phase(self, message: &'static str) -> Phase {
        self.step(message);
        Phase {
            progress: self,
            message,
            started: Instant::now(),
        }
    }
}

/// A running phase of the progress output. On drop, it writes
/// `<message>: <seconds> s`.
#[derive(Debug)]
pub struct Phase {
    progress: Progress,
    message: &'static str,
    started: Instant,
}

impl Drop for Phase {
    fn drop(&mut self) {
        let seconds = self.started.elapsed().as_secs_f64();
        self.progress
            .step(&format!("{}: {seconds:.1} s", self.message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_character_becomes_a_space() {
        assert_eq!(printable("a\nb\u{1b}[31m\u{2028}c\td"), "a b [31m c d");
        assert_eq!(
            warning_line("x\n::error title=t::y"),
            "warning: x ::error title=t::y"
        );
    }
}
