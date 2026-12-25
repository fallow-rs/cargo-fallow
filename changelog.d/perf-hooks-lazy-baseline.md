### Performance

- `cargo fallow hooks` skips the check when no file changed, and skips the base commit export and baseline run when the working tree passes.
- The agent hook wrapper and `cargo-fallow-gate.sh` use shell builtins instead of unnecessary subprocess forks on the fast path.
