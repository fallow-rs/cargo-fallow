### Fixed

- `cargo fallow api` no longer skips a library when a macro declares a module
  file that does not parse, and only a library that the command does not read
  has that macro.

### Performance

- `cargo fallow api` now parses only the selected libraries and the
  libraries that they depend on.
- `cargo fallow api` parses each file one time for the module graph and the
  item headers. Before, it parsed a file with a public item two times.
- `cargo fallow api` writes the files of the merge base on parallel threads
  while `git archive` runs. It no longer keeps the full archive in memory.
