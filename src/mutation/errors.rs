//! The errors of the engine: a failed step, a guard kill and a failed build.

use std::io;

use crate::error::{CliError, ErrorCode};
use crate::mutation::guard::KillReason;
use crate::mutation::process::Exit;
use crate::mutation::testrun::ListFailure;

/// The error of a step that could not run.
pub(super) fn failure(action: &str, err: &io::Error) -> CliError {
    CliError::new(ErrorCode::MutationFailed, format!("cannot {action}: {err}"))
}

/// A guard kill with no mutant says that the limit is too low for this package,
/// or that the machine has too little free memory.
pub(super) fn stop_on_kill(exit: &Exit) -> io::Result<()> {
    match exit {
        Exit::Killed(reason) => Err(io::Error::other(reason.clone())),
        _ => Ok(()),
    }
}

/// The error of a baseline run, with a hint for a kill at the limit of one test
/// process. The flag does not help when the free memory is low, or for a build.
pub(super) fn baseline_failure(action: &str, err: &io::Error) -> CliError {
    let error = failure(action, err);
    let reason = err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<KillReason>());
    if matches!(reason, Some(KillReason::MemoryLimit { .. })) {
        return error
            .with_help("Raise `--memory-limit` when the tests of this package need more memory.");
    }
    error
}

/// The reason of a failed listing step, then the end of its stderr text.
pub(super) fn detail(failure: &ListFailure) -> String {
    format!("{failure}\n{}", tail(&failure.stderr))
}

/// The last lines of a long error text.
pub(super) fn tail(text: &str) -> String {
    const LINES: usize = 40;
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn only_a_kill_at_the_process_limit_gets_the_memory_limit_hint() {
        let limit = KillReason::MemoryLimit {
            footprint_kib: 2048,
            limit_kib: 1024,
        };
        let Err(err) = stop_on_kill(&Exit::Killed(limit)) else {
            panic!("a kill is an error");
        };
        assert!(baseline_failure("run the baseline", &err).help.is_some());
        let low = KillReason::LowMemory {
            free_percent: 10,
            floor_percent: 25,
            footprint_kib: 2048,
        };
        let Err(err) = stop_on_kill(&Exit::Killed(low)) else {
            panic!("a kill is an error");
        };
        assert!(baseline_failure("run the baseline", &err).help.is_none());
        let listing = ListFailure::new(
            "cargo metadata",
            &Exit::Killed(KillReason::Blind),
            Duration::from_secs(1),
            String::new(),
        );
        let err = io::Error::other(format!("the schema does not build: {}", detail(&listing)));
        assert!(
            baseline_failure("run the schema baseline", &err)
                .help
                .is_none()
        );
    }

    #[test]
    fn tail_keeps_the_last_lines() {
        let text: Vec<String> = (0..50).map(|n| n.to_string()).collect();
        let tail = tail(&text.join("\n"));
        assert_eq!(tail.lines().count(), 40);
        assert!(tail.ends_with("49"));
    }
}
