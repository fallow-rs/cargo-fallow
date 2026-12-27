### Performance

- `cargo fallow mutants` saves the complete package coverage map after a run with `--file` or `--in-diff`. Later runs and `--inspect` can reuse it.
- `cargo fallow mutants --no-doctests` skips doctests in the clean and schema baselines, also with `--test-workspace`.
