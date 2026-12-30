### Changed

- `cargo fallow security --candidates` gives `confidence: high` to a weak password
  hash that no name describes: a login that compares the digest with the stored
  password, a new account that keeps the digest as its password, and a
  `verify_password` function whose input has another name. A run without
  `--candidates` does not report these, because the measurement has too few
  judged findings (5 real, 0 noise, 6 unsure).
- `cargo fallow security` no longer reports by default a digest that the code looks
  for in a list of refused passwords with `contains`, `iter().any(..)`, a `for`
  loop or a `while let` loop. It can still report another search. It also no
  longer reports a hash that the data selects, a digest that another hash function
  protects, a digest that the code compares with a token or a value from the
  request, or a file that names a handshake.
