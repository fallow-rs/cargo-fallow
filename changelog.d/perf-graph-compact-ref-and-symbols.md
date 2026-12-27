### Performance

- `cargo fallow check`, `cargo fallow visibility` and `cargo fallow deps` use
  less memory on a large workspace. The module graph now stores each name of a
  reference one time.
