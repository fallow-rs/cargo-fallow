### Fixed

- When `cargo fallow mutants` cannot list the test binaries, the error now
  gives the reason. It names the time limit, the stop by the memory guard, or
  the exit code of `cargo nextest list` or `cargo metadata`. Before, a timeout
  looked the same as a compile error.
