### Performance

- `cargo fallow api --base` now parses only library targets and warms them in
  parallel. It reuses cached parse results for files that did not change between
  base and head. It extracts item headers in parallel without walking function
  bodies or macro token trees.

### Fixed

- `cargo fallow api --base` no longer reports a block-local `pub use` inside a
  function or `const` body as a public path.
