### Performance

- `cargo fallow size --base` and `--staged` batch git blob reads through `git cat-file --batch` instead of spawning two git processes per file.
