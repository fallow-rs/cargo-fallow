### Fixed

- The graph checks the package ID or the dependency path or version
  requirement before it links a dependency to a workspace member.
  This prevents false results in `api`, `boundaries`, `visibility`, `deps`,
  `check`, `tests` and `mutants` when packages share a name.
