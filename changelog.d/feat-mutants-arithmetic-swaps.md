### Changed

- `cargo fallow mutation` now makes two mutants for most arithmetic and bitwise
  operators. For example, it replaces `a * b` with `a / b` and `a + b`.
  Existing mutants keep their ids. A new survivor can fail the run by default.
