### Added

- The GitHub Action accepts `command: audit`. An empty `base` input uses the
  base commit of the pull request. A push uses the default branch, and a push to
  the default branch uses the commit before the push. The job summary, the
  annotations and the SARIF log mark the inherited findings. On a pull request,
  the new outputs `pr-comment` and `review` give the paths of a comment and a
  review. The action does not post them.
