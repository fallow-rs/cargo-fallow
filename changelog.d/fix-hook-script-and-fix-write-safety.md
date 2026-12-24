### Fixed

- `cargo fallow fix` leaves a file that another process changed during the run.
  Before, the command wrote its own text or the old text over that change, with no
  message. After a failed check, it now names the file and exits 2.
