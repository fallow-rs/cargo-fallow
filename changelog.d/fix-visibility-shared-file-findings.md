### Fixed

- `cargo fallow dead-code` reports one visibility finding for an item in a file
  that more than one target holds, for example `tests/common/mod.rs`. Before, each
  target got its own finding, and two of them could give different steps for one
  keyword. A saved baseline has the id of each target, and each of them hides the
  finding.
  `cargo fallow audit` keeps the finding `inherited` when a target is added, removed
  or renamed.
