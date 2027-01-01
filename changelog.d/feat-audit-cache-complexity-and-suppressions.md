### Added

- Add a content-addressed base-commit cache for `cargo fallow audit` under
  `<target_dir>/fallow/audit/`, with `--no-cache` and `FALLOW_NO_CACHE=1` to
  bypass it.
- Report `cleared_complexity` in `cargo fallow audit` with `expanded_cognitive`
  across single-use private helpers when a base complexity finding clears.
- Record `reason`, `reason_present`, and `security_without_reason` on
  suppression comments, and report security suppressions without reasons in
  `cargo fallow audit`.
- Add read-only `cargo fallow project info`, `cargo fallow project boundaries`,
  and `cargo fallow project suppressions` (`--missing-reason`) subcommands.
- Add `--sites` to `cargo fallow trace --dependency <NAME>` to list concrete
  reference sites with column, imported names, and source text.
