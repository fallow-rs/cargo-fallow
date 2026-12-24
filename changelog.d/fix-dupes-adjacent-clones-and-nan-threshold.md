### Fixed

- `cargo fallow dupes` keeps non-overlapping clone instances that share a
  boundary line. Adjacent identical functions before another `pub fn` and
  adjacent `else if` branches now form a clone group. Workspaces with existing
  baselines or strict `threshold` gates can see new adjacent clones and may
  need to save the baseline again.
- `cargo fallow dupes --threshold` rejects non-finite (`NaN`, `inf`, `-inf`)
  and negative values with exit code 2 instead of disabling the threshold gate.
- `[workspace.metadata.fallow.dupes].threshold` rejects negative values with
  exit code 2 in `dupes` and `check`.
