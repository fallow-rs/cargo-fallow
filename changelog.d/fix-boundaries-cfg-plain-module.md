### Fixed

- A `cfg` rule of `cargo fallow architecture` now reports a path through a
  module or a re-export that each build compiles, for example `crate::m::f`
  when only `f` has a `cfg`. A run can fail on a new finding. Use
  `--report-only` to report the findings without failing.
- A `cfg` rule no longer reports a path to a name that an `extern` block, an
  import that is not `pub` or a re-exported glob of an outside crate can give
  in the build. It also gives credit for code in a module file that a
  `cfg_attr` selects.
