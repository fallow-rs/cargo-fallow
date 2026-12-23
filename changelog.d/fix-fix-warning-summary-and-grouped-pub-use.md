### Fixed

- `cargo fallow visibility` gives `auto_fixable: false` to a finding in a
  `pub use` with a `{...}` group. `cargo fallow fix` counts the finding in
  `skipped`.
- `cargo fallow fix` no longer changes the keyword of a `pub use` group when a
  comment before the group contains a `;`.
- The first line of the `cargo fallow fix` text report counts only the edits
  that the command applied. Before, it also counted the edits that the command
  left out.
