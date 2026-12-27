### Performance

- `cargo fallow visibility --precise` stops the search when a reference requires the current visibility.
  For restricted items, it skips files that belong only to the home module.
