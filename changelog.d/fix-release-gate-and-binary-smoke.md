### Security

- The GitLab CI template now runs `cargo install` without `GITLAB_TOKEN` in
  its environment. Only the script that writes the merge request note gets
  the token.
