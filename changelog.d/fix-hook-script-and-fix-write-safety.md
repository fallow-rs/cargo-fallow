### Fixed

- `cargo fallow fix` leaves a file that another process changed during the run.
  Before, the command wrote its own text or the old text over that change, with no
  message. After a failed check, it now names the file and exits 2.
- A checkout with CRLF line ends no longer makes a generated script or skill an
  edited file. `cargo fallow hooks install` and `cargo fallow agent install`
  write it again with LF line ends, without `--force`.
- The filter of the agent gate script reads only the shell command. Before, the
  session folder counted too, so `echo $HOME` in a folder below `github` started
  `cargo-fallow`. Run `cargo fallow hooks install --target agent` again to get
  the new script.
