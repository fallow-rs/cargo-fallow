### Performance

- `cargo fallow mutants` now defaults `CARGO_BUILD_JOBS` to up to 8 cores while keeping the safe default for `--jobs`.
- `cargo fallow mutants` now confirms killed schema mutants in isolated serial batches after parallel test passes.
- `cargo fallow mutants` now polls child processes with an interval from 1 ms to 10 ms, combines orphan folder checks into one `pgrep` call, and batches journal disk syncs.
