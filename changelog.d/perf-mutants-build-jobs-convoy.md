### Performance

- `cargo fallow mutants` now scales `CARGO_BUILD_JOBS` up to 8 cores independently of `--jobs`, defers isolated kill confirmation out of the parallel schema worker loop, skips synchronous orphan sweeps on normal test exits, backs off process polling, and batches journal disk syncs.
