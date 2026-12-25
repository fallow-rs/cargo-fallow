//! The output of a run.

pub mod badge;
pub mod compact;
pub mod deps;
pub mod github;
pub mod human;
pub mod markdown;
pub mod mutants;
pub mod part;
pub mod sarif;
pub mod single;
pub mod visibility;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::time::Instant;

use fallow_report_protocol::{GateFile, GateOutcome};

use crate::gates::RustGateName;

/// The human gate block of the parse gate, with the files that do not parse.
pub fn parse_human(gates: &BTreeMap<RustGateName, GateOutcome>) -> String {
    human::gates_block(gates)
}

/// The message of a file that does not parse.
pub const fn parse_message(file: &GateFile) -> &'static str {
    sarif::file_message(RustGateName::ParseError, file)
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

/// The text with each of its lines through [`printable`]. Use this function
/// for a text that has more than one line by design, such as the output of a
/// compiler. A line that starts with `::` goes on the line before it, because
/// GitHub reads such a line as a workflow command.
pub fn printable_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        let line = printable(line);
        if index > 0 {
            if line.trim_start().starts_with("::") {
                let on_blank_line = out
                    .rsplit_once('\n')
                    .map_or(out.as_str(), |(_, tail)| tail)
                    .trim()
                    .is_empty();
                if on_blank_line {
                    let end = out
                        .trim_end_matches(|c: char| c == '\n' || c.is_whitespace())
                        .len();
                    out.truncate(end);
                }
                if !out.is_empty() {
                    out.push(' ');
                }
            } else {
                out.push('\n');
            }
        }
        out.push_str(&line);
    }
    out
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
        let _ = write_stderr(&printable(message));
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
    fn a_line_of_a_long_text_does_not_start_a_workflow_command() {
        assert_eq!(
            printable_lines("a\n  b\u{1b}\n::error::c\n \r::error::d\ne"),
            "a\n  b  ::error::c   ::error::d\ne"
        );
        assert_eq!(
            printable_lines("r1\n\n::error::from-rule"),
            "r1 ::error::from-rule"
        );
        assert_eq!(
            printable_lines("r1\n  \n::error::from-rule"),
            "r1 ::error::from-rule"
        );
        assert_eq!(printable_lines("\n\n::error::first"), "::error::first");
    }

    #[test]
    fn a_control_character_becomes_a_space() {
        assert_eq!(printable("a\nb\u{1b}[31m\u{2028}c\td"), "a b [31m c d");
        assert_eq!(
            warning_line("x\n::error title=t::y"),
            "warning: x ::error title=t::y"
        );
    }
}
