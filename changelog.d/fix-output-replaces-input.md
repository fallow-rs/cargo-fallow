### Fixed

- An output file can no longer replace an input of the run. Each command exits 2
  before its first write when the path is the configured baseline, a manifest,
  the lock file or a source file, also through a link or another spelling. This
  applies to `--output-file`, `--json-file`, `--sarif-file`, `--save-baseline`,
  `--save-snapshot` and `tests map --out`. `--save-baseline` can still replace
  the configured baseline.
- A workspace folder with a name that starts with a space now gets the correct
  base commit in the pre-commit hook and in `audit`. The GitHub annotations also
  name the correct path.
