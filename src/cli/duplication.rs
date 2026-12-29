//! The options of a clone search.

use super::{
    CliError, CloneSearch, DuplicationArgs, ErrorCode, Parsed, ResolvedGlobal, RuleSurface,
    rule_filter_of,
};

fn parse_duplication_mode(raw: &str) -> Result<crate::structure::dupes::Mode, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "exact" => Ok(crate::structure::dupes::Mode::Exact),
        "structural" => Ok(crate::structure::dupes::Mode::Structural),
        "loose" => Ok(crate::structure::dupes::Mode::Loose),
        legacy @ ("strict" | "mild") => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("duplication mode `{legacy}` was removed"),
        )
        .with_help("Use `--mode exact`.")),
        "weak" => Err(CliError::new(
            ErrorCode::InvalidArgument,
            "duplication mode `weak` was removed",
        )
        .with_help(
            "Use `--mode exact` with `ignore-string-values = true` in `[workspace.metadata.fallow.duplication]`.",
        )),
        "semantic" => Err(CliError::new(
            ErrorCode::InvalidArgument,
            "duplication mode `semantic` was removed",
        )
        .with_help("Use `--mode loose`.")),
        other => Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("unknown duplication mode `{other}`"),
        )
        .with_help("Valid modes: exact, structural, loose.")),
    }
}

pub(super) fn build_duplication(
    args: DuplicationArgs,
    resolved: ResolvedGlobal,
) -> Result<Parsed, CliError> {
    let ResolvedGlobal {
        global,
        format,
        quiet,
        gate_policy,
        cargo_flags,
        scope,
    } = resolved;
    let search = args.search;
    let ignore_imports = if search.ignore_imports {
        Some(true)
    } else if search.no_ignore_imports {
        Some(false)
    } else {
        None
    };
    let mode = search
        .mode
        .as_deref()
        .map(parse_duplication_mode)
        .transpose()?;
    let clones = CloneSearch {
        mode,
        min_tokens: search.min_tokens,
        min_lines: search.min_lines,
        min_occurrences: search.min_occurrences,
        skip_local: search.skip_local,
        ignore_imports,
        threshold: args.threshold,
        production: global.production_override(),
    };
    let rule_filter = rule_filter_of(RuleSurface::Duplication, args.rules);
    Ok(Parsed::Duplication {
        manifest_path: global.manifest_path,
        format,
        quiet,
        scope,
        cargo_flags,
        rule_filter,
        gate_policy,
        fail_on_parse_error: global.fail_on_parse_error,
        clones,
        trace: args.trace,
    })
}
