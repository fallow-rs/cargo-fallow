### Fixed

- The SARIF output now percent-encodes each `uri`. A path with a space, a `#`
  or a `%` no longer gives a wrong location in code scanning. The GitHub Action
  shows the plain path in annotations and in the job summary.
