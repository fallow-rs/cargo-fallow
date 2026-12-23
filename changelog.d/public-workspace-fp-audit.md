### Fixed

- `deps`, `visibility`, `boundaries`, `size`, `complexity` and `dupes` now read
  the file of a `mod name;` in a macro call, such as `cfg_unix! { mod signal; }`.
  Before, `deps` reported a dependency that only such a file uses, and
  `visibility` reported an item that only such a file uses. The other commands
  left the file out with no message. A workspace with such modules can get more
  findings from these commands.
- Each command except `mutants` now reads the files that an `automod::dir!` call
  declares. Before, `files` reported each of them as an unused file.
- `visibility` no longer tells you to make a method private when other modules
  call it through a type in macro tokens, such as a type in `bitflags!`.
- `visibility` no longer tells you to make an item private when code uses it
  through a glob import of another module. The import leaves out a private item.
- `visibility` no longer reports a `pub` item under `#[cfg(doctest)]` as dead
  code. The removal of such an item also removes its documentation tests.
- `deps` no longer tells you to move a dependency to `[dev-dependencies]` when a
  test build loads a mock file for the module that uses it, such as
  `#[cfg(not(test))] mod imp;` with `#[cfg(test)] #[path = "mock.rs"] mod imp;`.
- `visibility` now knows each file below a `#[cfg(test)] mod name;` as test code.
  Before, the result depended on the order of the file paths, and some findings
  in test code were missing.
