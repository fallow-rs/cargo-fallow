//! Terminal output: stdout, stderr, warnings, progress lines and printable text.

use std::cell::RefCell;
use std::io::{self, Write};
use std::time::Instant;

thread_local! {
    /// The stdout text of a command that runs inside [`capture`].
    static CAPTURED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `command` and returns its result and its stdout text. The text does
/// not go to stdout, where the messages of the `mcp` session are. Only the
/// writes of this thread count.
pub fn capture<T>(command: impl FnOnce() -> T) -> (T, String) {
    CAPTURED.set(Some(String::new()));
    let result = command();
    (result, CAPTURED.take().unwrap_or_default())
}

/// Writes one block of text and a newline to stdout. A closed pipe counts as
/// success, so `cargo fallow | head` does not fail.
pub fn write_stdout(text: &str) -> io::Result<()> {
    let captured = CAPTURED.with_borrow_mut(|captured| {
        captured.as_mut().is_some_and(|out| {
            out.push_str(text);
            out.push('\n');
            true
        })
    });
    if captured {
        return Ok(());
    }
    ignore_broken_pipe(writeln!(io::stdout().lock(), "{text}"))
}

/// Writes one message of a session to stdout, with no text after it. A closed
/// pipe is an error, because the client is gone.
pub fn write_message(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

/// Clears the screen and the scroll history of the terminal on stdout.
pub fn clear_screen() -> io::Result<()> {
    write_message(b"\x1b[2J\x1b[3J\x1b[H")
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
/// compiler. GitHub reads a line that starts with `::` as a workflow command.
/// Append it to the last nonblank line or separate the colons at the start.
pub fn printable_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        let line = printable(line);
        if let Some(rest) = line.trim_start().strip_prefix("::") {
            let end = out.trim_end().len();
            if end == 0 {
                out.clear();
                out.push_str(": :");
                out.push_str(rest);
                continue;
            }
            if out[end..].contains('\n') {
                out.truncate(end);
            }
            out.push(' ');
        } else if index > 0 {
            out.push('\n');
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
        for text in [
            "::error::first",
            "\n\n::error::first",
            " \n  \r::error::first",
        ] {
            assert_eq!(printable_lines(text), ": :error::first");
        }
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
