### Breaking

- The ids of the visibility findings changed: they now have the package, the
  file and the number of the item. A baseline entry does not follow an item to
  another file. Save the baseline again with `--save-baseline <PATH>`.

### Fixed

- A saved baseline no longer hides a new visibility finding on an item that has
  the crate name, path and kind of an old one. Examples are two functions with
  opposite `cfg` conditions, and two packages with a test target of one name
  (#484).
