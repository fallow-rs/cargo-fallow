### Fixed

- `cargo fallow dead-code` no longer gives a `pub(crate)` step for a module
  that a `pub use` re-exports. The report first gives the re-export.
