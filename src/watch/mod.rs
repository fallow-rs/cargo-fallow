//! The `watch` command: the combined analysis again after each change.
//!
//! The command polls the inputs of the workspace. It needs no file system
//! events, so it works the same on each platform and on a network drive.

pub mod glob;
pub mod inputs;

use std::io::{self, IsTerminal as _};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

use crate::check;
use crate::console::{self, Progress};
use crate::error::CliError;
use crate::format::Format;
use crate::render::{self, output::Output};
use crate::runner::retained;
use crate::workspace;
use inputs::{Inputs, Snapshot, is_cargo_setting};

/// The part of the time that the command can use to read the inputs is one
/// divided by this number.
const IDLE_FACTOR: u32 = 5;

/// The most reads of the inputs while they still change, before the run
/// starts anyway.
const MAX_SETTLE_READS: u32 = 20;

/// The most changed paths in one line.
const MAX_PATHS: usize = 5;

/// The options of a `watch` run.
#[derive(Debug)]
pub struct Options {
    /// The options of each analysis.
    pub run: Box<check::Options>,
    /// True when the earlier output stays on the screen.
    pub no_clear: bool,
    /// The least time between two reads of the inputs.
    pub interval: Duration,
    /// The number of runs after which the command stops.
    pub max_runs: Option<u32>,
}

/// The name of a change outside the list of files, in the line of the changes.
const CONFIGURATION: &str = "the Cargo configuration";

/// The files that the options of a run name.
pub fn named_files(options: &check::Options) -> Vec<PathBuf> {
    options.scope.baseline.iter().cloned().collect()
}

/// The state between two runs.
struct Session {
    inputs: Inputs,
    /// The inputs from before the last run, so a change during the run counts.
    snapshot: Snapshot,
    /// True when the next run needs a new list of inputs.
    reload: bool,
    /// The changes during the run. They need a new run even when the files are
    /// now the same as before it.
    missed: Vec<String>,
}

fn open(options: &check::Options, before: &Snapshot) -> Result<(Inputs, Snapshot), CliError> {
    Inputs::open(
        options.manifest_path.as_deref(),
        &options.cargo_flags,
        &named_files(options),
        before,
    )
}

impl Session {
    /// Runs the analysis one time and gives its exit code. After an error, the
    /// old list of inputs still finds the edit that repairs the manifest.
    fn analyze(&mut self, options: &check::Options) -> u8 {
        if self.reload {
            match open(options, &self.snapshot) {
                Ok(new) => (self.inputs, self.snapshot) = new,
                Err(err) => {
                    render::error::emit(&err, options.format);
                    return EXIT_INVALID_INPUT;
                }
            }
        }
        workspace::forget_loaded();
        let code = retained::run(|| check::run(options, &Output::default()));
        self.missed = self
            .inputs
            .written_in_run(&self.snapshot, &retained::texts());
        // The run can have found another workspace than the inputs.
        self.reload = !self.inputs.fit_the_run();
        if self.reload && self.missed.is_empty() {
            self.missed.push(CONFIGURATION.to_owned());
        }
        code
    }
}

/// Runs the analysis, and runs it again after each change. The result is the
/// exit code of the last run. An error of the first run stops the command.
pub fn run(options: &Options) -> Result<u8, CliError> {
    let progress = Progress::new(options.run.quiet);
    let (inputs, snapshot) = open(&options.run, &Snapshot::default())?;
    let mut session = Session {
        inputs,
        snapshot,
        reload: false,
        missed: Vec::new(),
    };
    let mut runs = 0_u32;
    loop {
        let code = session.analyze(&options.run);
        runs = runs.saturating_add(1);
        if options.max_runs.is_some_and(|most| runs >= most)
            || (runs == 1 && code == EXIT_INVALID_INPUT)
        {
            return Ok(code);
        }
        progress.step("Watching for changes. Press Ctrl+C to stop.");
        let missed = std::mem::take(&mut session.missed);
        let changed = wait(
            &session.inputs,
            &mut session.snapshot,
            options.interval,
            &missed,
        );
        if clears(options, io::stdout().is_terminal()) {
            console::clear_screen().map_err(|err| CliError::output(&err))?;
        }
        progress.step(&changed_line(&changed));
        session.reload |= changed.iter().any(|path| is_cargo_setting(path));
    }
}

/// Waits for a change, and then until two reads in a row are the same, so an
/// editor that saves many files starts one run. `missed` are changes from
/// before the call.
fn wait(
    inputs: &Inputs,
    snapshot: &mut Snapshot,
    interval: Duration,
    missed: &[String],
) -> Vec<String> {
    let mut last = snapshot.clone();
    let mut reads = 0;
    loop {
        let started = Instant::now();
        let next = inputs.read(&last);
        let cost = started.elapsed();
        let still = last.changes(&next).is_empty();
        last = next;
        let mut changed = snapshot.changes(&last);
        changed.extend_from_slice(missed);
        changed.sort_unstable();
        changed.dedup();
        if changed.is_empty() {
            reads = 0;
        } else {
            reads += 1;
            if (still && reads > 1) || reads >= MAX_SETTLE_READS {
                *snapshot = last;
                return changed;
            }
        }
        thread::sleep(interval.max(cost * IDLE_FACTOR));
    }
}

/// True when the command clears the screen before a run. Output for a program
/// or for a file never gets the escape sequence.
fn clears(options: &Options, terminal: bool) -> bool {
    terminal && !options.no_clear && options.run.format == Format::Human
}

fn changed_line(paths: &[String]) -> String {
    let shown = paths
        .iter()
        .take(MAX_PATHS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match paths.len().checked_sub(MAX_PATHS) {
        Some(more @ 1..) => format!("Changed: {shown} and {more} more"),
        _ => format!("Changed: {shown}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_human_output_on_a_terminal_clears_the_screen() {
        for (format, no_clear, terminal, expected) in [
            (Format::Human, false, true, true),
            (Format::Human, true, true, false),
            (Format::Human, false, false, false),
            (Format::Json, false, true, false),
        ] {
            let options = Options {
                run: Box::new(check::Options {
                    format,
                    ..check::Options::combined()
                }),
                no_clear,
                interval: Duration::ZERO,
                max_runs: None,
            };
            assert_eq!(
                clears(&options, terminal),
                expected,
                "{format:?} {no_clear}"
            );
        }
    }
}
