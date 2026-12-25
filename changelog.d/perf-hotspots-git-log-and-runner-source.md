### Performance

- `cargo fallow check --hotspots` filters `git log` to Rust files with `--full-history`, streams the log output, and reads git churn concurrently with static checks. Using `--full-history` keeps commits on merged side branches (and in subfolder workspaces) from being dropped by git history simplification.
- `cargo fallow check --only deps` and `check --only boundaries` skip the redundant source walk when the module graph or boundary module rules already parse every workspace file.
