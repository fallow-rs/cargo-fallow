### Fixed

- `cargo fallow dead-code` finds the line of a dependency in a `cfg` table with
  a trailing comma, for example `cfg(any(unix, windows,))`. `cargo fallow fix`
  then edits the entry of the finding when the manifest has two spellings of
  one `cfg`. It stops and changes nothing when one line has two different
  entries for that `cfg`.
- `cargo fallow audit` finds the call in the guard of a `matches!` with a
  trailing comma, a comma in generic arguments or a struct literal, so the
  `inherited` mark goes to the old call.
