### Added

- Add `cargo fallow doctor` to validate `[workspace.metadata.fallow]`, hook and agent setup, and CI workflows or scripts that run multiple `cargo fallow` analysis commands in sequence instead of one `cargo fallow check` pass.

### Changed

- Align `cargo fallow init`, `cargo fallow init --ci github`, the `AGENTS.md` guide block, and `skills/cargo-fallow/SKILL.md` to recommend one single-pass `cargo fallow check --fail-on-issues` gate and one changed-scope `cargo fallow check --changed-since ... --fail-on-issues` gate by default.
