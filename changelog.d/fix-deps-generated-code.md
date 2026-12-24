### Fixed

- `cargo fallow deps` gives the warning `feature-only-dependency` for a
  dev-dependency that only a feature value such as `key/feature` names. Before,
  `cargo fallow fix` removed the entry and the feature value.
