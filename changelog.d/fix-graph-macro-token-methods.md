### Fixed

- `visibility` now counts an associated function or a method that macro tokens
  name after a macro variable or a qualified type, such as `$t::build()`,
  `<$t>::make()` and `<A as B>::NAME`. Such an item moves to `undecided`.
- `visibility`, `deps` and `boundaries` now read a path with a turbofish in
  macro tokens, such as `Gen::<u8>::fresh()` in `assert_eq!`, as the path
  `Gen::fresh`. Before, `visibility` reported that the method can be private.
