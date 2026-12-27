### Performance

- `cargo fallow tests map` skips coverage instrumentation for dependencies
  outside the workspace root. The command keeps the previous build folder
  and uses a separate folder for new builds.
