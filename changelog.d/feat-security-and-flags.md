### Added

- `cargo fallow security` reports candidates for security defects. The check
  runs only as its own command. By default it reports an account password with
  a weak hash in a web service. This category had 92 percent precision (11 of
  12 findings) on public projects that no rule was tuned on. `--candidates`
  adds the other categories: hardcoded secrets, broken ciphers, predictable
  random secrets, requests over `http://`, outside data in a shell script and
  C functions with no bounds check.
- `cargo fallow flags` lists the Cargo features and the environment toggles,
  and finds the flags that are undeclared, unused, always on or behind a guard
  that no build meets.
