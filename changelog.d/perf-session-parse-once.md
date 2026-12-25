### Performance

- `cargo fallow check` reads and parses each source file one time. Before, each
  source rule with `scope = "production"` parsed its files again.
