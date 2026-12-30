//! The command line of `api`.

use super::{CliError, ErrorCode, Parsed, ResolvedGlobal};
use crate::api::{ApiArgs, ApiOptions};

/// The options of `api`.
pub(super) fn build(args: ApiArgs, resolved: ResolvedGlobal) -> Result<Parsed, CliError> {
    let Some(base) = resolved.global.changed_since else {
        return Err(CliError::new(
            ErrorCode::InvalidArgument,
            "`cargo fallow api` requires `--base <REF>` (or `--changed-since <REF>`)",
        )
        .with_help("Pass `--base origin/main` to compare published library APIs."));
    };
    let mut api_scope = resolved.scope;
    api_scope.changed_since = None;
    Ok(Parsed::Api(Box::new(ApiOptions {
        manifest_path: resolved.global.manifest_path,
        format: resolved.format,
        quiet: resolved.quiet,
        scope: api_scope,
        cargo_flags: resolved.cargo_flags,
        base,
        gate_policy: resolved.gate_policy,
        public_crate: args.public_crate,
        all_published: args.all_published,
    })))
}
