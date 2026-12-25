### Fixed

- The GitHub Action comment step selects the first sticky pull request comment
  in `jq` without `head -n 1`. Multiple sticky comments no longer cause a
  `SIGPIPE` failure, and a comment parse error degrades to a warning.
