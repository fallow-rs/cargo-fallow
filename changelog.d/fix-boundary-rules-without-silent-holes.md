### Changed

- `cargo fallow boundaries` stops with exit code 2 and the code
  `CARGO_FALLOW_INVALID_CONFIG` when a rule names a package, a group member
  or a module that the workspace does not have. Before, a wrong package name
  gave a warning, and a wrong module path gave no message.

### Fixed

- A module rule of `cargo fallow boundaries` reads the paths in the arguments
  of a macro call, for example `format!("{}", crate::b::g())`.
- A module rule does not report the path in a visibility, for example `pub(crate)`,
  as a use. The name `r#type` in a rule or in the code is equal to `type`.
- A source rule with `match = "text"` accepts a comment as a pattern, for
  example `// TODO`.
- More module rules for one package no longer make `boundaries` and `check` slower:
  the rules share one read of the package.
