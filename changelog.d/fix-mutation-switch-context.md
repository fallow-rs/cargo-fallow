### Fixed

- The schema build of `cargo fallow mutation` no longer changes the code around an
  operator. A `RefCell` borrow or a lock guard in an operand now lives as long as in
  the source. A replacement operator with another result type now gets a rebuild.
  Before, such a mutant could get another status than with `--no-schema`. About 2
  percent more mutants are rebuilds, for example the `+` in `f(x.len() + 1)`.
