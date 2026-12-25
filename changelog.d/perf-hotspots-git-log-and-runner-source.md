### Performance

- `cargo fallow check --hotspots` filters `git log` to Rust files, streams the log output, and reads git churn concurrently with static checks.
- `cargo fallow check --only deps` and `check --only boundaries` skip the redundant source walk when the module graph or boundary module rules already count workspace files.
