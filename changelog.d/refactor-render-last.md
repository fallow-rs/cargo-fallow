### Fixed

- The SARIF output now percent-encodes each `uri`. A path with a space, a `#`
  or a `%` no longer gives a wrong location in code scanning. The GitHub Action
  shows the plain path in annotations and in the job summary.
- The human output and the error text now show each control character in a name,
  a path or a rule of the workspace as a space. Such a value can no longer
  start a line, for example a workflow command in the log of a CI job.
