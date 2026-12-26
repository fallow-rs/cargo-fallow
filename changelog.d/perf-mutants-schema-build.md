### Performance

- `cargo fallow mutants` probes the mutation sites before it builds the schema.
  Cargo can reuse the compiled schema for the baseline tests.
