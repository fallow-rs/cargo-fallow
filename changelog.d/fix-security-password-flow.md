### Fixed

- `cargo fallow security` no longer reports a weak password hash when the code
  hashes only a replacement text: after `if other && password.is_empty()`, after
  `mem::take` or `mem::replace` through a named `&mut`, and in a closure that
  uses the same variable name in another branch.
- `cargo fallow security` reports a weak password hash after a read or an append
  through a named `&mut`, and after a long chain of `map` calls.

### Performance

- `cargo fallow security` no longer reads the rest of a block again for each
  `let name = &mut place`. A block with 1,000 of these statements took more
  than a second.
