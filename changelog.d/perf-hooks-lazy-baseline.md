### Performance

- `cargo fallow hooks` skips the base commit export and baseline run when no Rust or Cargo file changed, or when the working tree passes.
- The agent hook wrapper and `cargo-fallow-gate.sh` use shell builtins instead of subprocess forks on the fast path.
