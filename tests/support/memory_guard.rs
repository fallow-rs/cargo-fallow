//! The memory guard flag of a `mutation` run in a test.

/// The flags that a run with `flags` needs on this system.
///
/// The memory guard has no probe on Windows, so a run there must switch it off.
/// The time limit still bounds each mutant.
pub fn guard_flags(flags: &[&str]) -> &'static [&'static str] {
    // `--from-report` runs no mutant and refuses the flag.
    let refused = ["--no-memory-guard", "--from-report"];
    if cfg!(windows) && !flags.iter().any(|flag| refused.contains(flag)) {
        &["--no-memory-guard"]
    } else {
        &[]
    }
}
