### Performance

- `cargo fallow api --base` now parses only library targets, reuses cached parse
  results for files that did not change between base and head, and extracts item
  headers in parallel without walking function bodies or macro token trees.
