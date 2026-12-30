### Breaking

- The ids of boundary, complexity, `code-duplication`, `stale-suppression`,
  `security`, `flags`, coverage gap and test integrity findings changed. A saved
  baseline does not match these findings, so its old entries are stale and the
  findings count as new. Save the baseline again with `--save-baseline <PATH>`.
  Clone group entries still match. The ids of dependency, file, visibility and
  size findings did not change. A review or pull request comment on an old
  finding can appear one more time, because its fingerprint changed.

### Fixed

- A new denied call no longer changes the id of the other boundary findings in
  the file. The id comes from the function and the text of the call and not from
  its number in the file, so a baseline entry and a review comment stay with
  their own call. Two different boundary findings no longer share an id (#461).
- The id of a `code-duplication` or a `stale-suppression` finding no longer uses
  its line.
- A saved boundary finding that is gone is now a stale baseline entry. Before,
  `--fail-on-stale-baseline` did not report it.
