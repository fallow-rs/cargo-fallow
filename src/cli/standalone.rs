//! The options of `security` and `flags`.

use super::{Parsed, ResolvedGlobal, RuleFilterArgs};
use crate::flags::FlagsArgs;
use crate::security::SecurityArgs;
use crate::structure::standalone::Options;

pub(super) fn security(args: SecurityArgs, resolved: ResolvedGlobal) -> Parsed {
    Parsed::Security {
        options: Box::new(options(args.rules, resolved)),
        candidates: args.candidates,
    }
}

pub(super) fn flags(args: FlagsArgs, resolved: ResolvedGlobal) -> Parsed {
    Parsed::Flags(Box::new(options(args.rules, resolved)), args.retirement)
}

fn options(rules: RuleFilterArgs, resolved: ResolvedGlobal) -> Options {
    Options {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        cargo_flags: resolved.cargo_flags,
        scope: resolved.scope,
        gate_policy: resolved.gate_policy,
        fail_on_parse_error: resolved.global.fail_on_parse_error,
        rules,
    }
}
