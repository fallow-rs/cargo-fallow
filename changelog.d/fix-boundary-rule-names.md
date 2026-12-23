### Fixed

- `[workspace.metadata.fallow.rules]` accepts the `rule` name of an `items`,
  `reexports` or `cfg` boundary rule. Before, the run exited 2. A
  `fallow-ignore` comment with such a name no longer gives the warning "names
  no check or rule" (#277).
- A `// fallow-ignore-next-line` comment above a `use` item or an item macro
  hides the finding of an `items`, `reexports` or `cfg` boundary rule. Before,
  the finding had the line of the comment, so the comment did not hide it.
- `cargo fallow api` keeps a `pub use` item when a `#[doc(hidden)]` item is on
  the next line and a comment is at the end of the `pub use` line.
