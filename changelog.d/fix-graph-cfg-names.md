### Fixed

- `cargo fallow visibility` no longer reports an item that a glob import brings in
  for one platform, when the module has an item with the same name for another
  platform. For example, `#[cfg(windows)] use sys::*;` with
  `#[cfg(not(windows))] mod net;` gave a finding for `sys::net`.
