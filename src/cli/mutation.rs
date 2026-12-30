//! The gate flags of `mutation`, and the flags that add detail to a run.

use clap::Args;

use super::{GatePolicy, mutant_id_arg};
use crate::mutation::report::GateFlags;
use crate::mutation::run::TypecheckMode;

#[derive(Debug, Args)]
pub(super) struct GateArgs {
    /// Exit 1 when a mutant times out: the tests did not finish in the time limit.
    #[arg(long, conflicts_with_all = ["inspect", "list", "from_report"])]
    fail_on_timeout: bool,
    /// Exit 1 when no test executes a mutant, unless `--allow-no-coverage` names it.
    #[arg(long, conflicts_with_all = ["inspect", "list", "from_report"])]
    fail_on_no_coverage: bool,
    /// With `--fail-on-no-coverage`: do not count the mutant with this id. The mutant
    /// keeps the status `no_coverage`, and it runs when a test executes it. The flag
    /// can repeat. An id that names no mutant of the run changes nothing.
    #[arg(
        long,
        value_name = "ID",
        requires = "fail_on_no_coverage",
        conflicts_with_all = ["inspect", "list", "from_report"],
        value_parser = mutant_id_arg
    )]
    allow_no_coverage: Vec<String>,
}

#[derive(Debug, Args)]
pub(super) struct DepthArgs {
    /// With `--list`: also list the mutants that a run leaves out, because the
    /// syntax proves that they cannot change a result.
    #[arg(long, requires = "list")]
    pub(super) skipped: bool,
    /// Compile schema mutants alone with `cargo check`. A mutant that fails gets the
    /// status `compile_error` and leaves the score. `survivors` checks each survivor
    /// after its tests, and `all` checks each mutant that a test executes before its
    /// tests.
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "survivors",
        conflicts_with_all = ["inspect", "list", "from_report", "no_run"]
    )]
    pub(super) typecheck: Option<TypecheckMode>,
}

impl GateArgs {
    /// The gate flags of a run. `--no-findings-gate` relaxes only the survivor gate,
    /// because the other gates are explicit. `--report-only` enforces no gate.
    pub(super) fn flags(self, policy: GatePolicy) -> GateFlags {
        GateFlags {
            survivors: policy.enforces_findings(),
            timeout: self.fail_on_timeout,
            no_coverage: self.fail_on_no_coverage,
            allowed_no_coverage: self.allow_no_coverage,
            report_only: !policy.enforces_explicit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use fallow_report_protocol::exit_code::EXIT_INVALID_INPUT;

    use super::super::{Parsed, parse};
    use super::GateFlags;

    const ID: &str = "0123456789abcdef";

    fn run(flags: &[&str]) -> Parsed {
        let args = [&["cargo-fallow", "mutation"], flags].concat();
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    fn gates(flags: &[&str]) -> GateFlags {
        let Parsed::Mutation(options) = run(flags) else {
            panic!("valid arguments: {flags:?}");
        };
        options.gates
    }

    #[test]
    fn the_explicit_gates_stay_enforced_until_report_only() {
        let both = ["--fail-on-timeout", "--fail-on-no-coverage"];
        for (policy, survivors, report_only) in [
            (&[][..], true, false),
            (&["--no-findings-gate"], false, false),
            (&["--report-only"], false, true),
        ] {
            let flags = gates(&[&both[..], policy].concat());
            assert!(flags.timeout && flags.no_coverage, "{policy:?}");
            assert_eq!(flags.survivors, survivors, "{policy:?}");
            assert_eq!(flags.report_only, report_only, "{policy:?}");
        }
    }

    #[test]
    fn a_gate_flag_needs_a_run_and_an_allowed_id_needs_its_gate() {
        for flag in [
            &["--fail-on-timeout"][..],
            &["--fail-on-no-coverage"],
            &["--allow-no-coverage", ID],
        ] {
            for mode in [
                &["--list"][..],
                &["--inspect", ID],
                &["--from-report", "r.json"],
            ] {
                let args = [flag, mode].concat();
                assert!(
                    matches!(run(&args), Parsed::Exit(EXIT_INVALID_INPUT)),
                    "{args:?}"
                );
            }
        }
        for args in [
            &["--allow-no-coverage", ID][..],
            &["--fail-on-no-coverage", "--allow-no-coverage", "0123"],
        ] {
            assert!(
                matches!(run(args), Parsed::Exit(EXIT_INVALID_INPUT)),
                "{args:?}"
            );
        }
        let upper = ID.to_ascii_uppercase();
        let flags = gates(&["--fail-on-no-coverage", "--allow-no-coverage", &upper]);
        assert_eq!(flags.allowed_no_coverage, [ID]);
    }
}
