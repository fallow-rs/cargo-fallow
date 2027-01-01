# Similar code

`cargo fallow similar-code` finds pairs of functions that do the same work with
other names or another structure. `duplication` finds copied tokens. This command
finds a function that a person wrote again, for example in another crate.

```bash
cargo fallow similar-code
cargo fallow similar-code --cross-crate
cargo fallow similar-code --min-score 0.85 --format json --quiet
cargo fallow similar-code --changed-since origin/main
```

The search runs in the process of the command. It reads the source files of the
workspace, starts no program except `cargo metadata` (and `git` with
`--changed-since`), and sends nothing to a network.

A pair is a candidate for a person to read. It is not a finding, so it has no
rule, no severity, no baseline and no gate. The exit code is 0 for each result,
and 2 for invalid input or an execution error. No other command runs this
search.

| Flag | Meaning |
| --- | --- |
| `--min-score <SCORE>` | The smallest score of a pair, from 0 to 1. The default is 0.8. |
| `--min-tokens <N>` | The smallest function body to compare, in tokens. The default is 60. |
| `--top <N>` | Show at most this number of pairs. The default is 20. |
| `--cross-crate` | Show only pairs with functions of two packages. |
| `--changed-since <REF>`, `--package <NAME>` | Show only pairs with at least one function in the changed files or the package. The search still compares all functions. |
| `--format <FORMAT>` | `human` or `json`. |

## Score

The score is the mean of two values from 0 to 1. A pair needs at least 0.6 in
each value and at least 4 shared names.

- `shape` compares the control flow and the operations. Different ways to write
  one step count as the same step: a `for` loop and `.map(..)`, an `if` and a
  `match`, `a < b` and `b > a`, `x += y` and `x = x + y`. An intermediate `let`,
  a borrow, `.clone()` and a log line do not count.
- `names` compares the names that the functions use from other code: functions,
  methods, fields, types, macros and literals. A name that few functions use has
  more weight. The names of the function and of its variables do not count.

`shared_names` gives the rarest names that both functions use.

## Pairs that the command leaves out

- Copies that `duplication --mode loose` finds.
- Two implementations of the same method of the same trait.
- Two functions whose names differ only in a suffix such as `_mut` or `_async`.
- Functions in tests, examples, benchmarks and generated files, at each path, and
  functions in the `exclude` list of `[workspace.metadata.fallow.duplication]`.
- A pair with a `// fallow-ignore-next-line code-duplication` comment above one
  of the functions.

## Inspecting a saved snapshot

`cargo fallow similar-code --format json` includes a `snapshot` object with a
`digest` and a map of `xxh3` file hashes for every candidate file. Pass that
JSON file to `similar-code inspect` to view full function source text,
signatures, token counts, and direct workspace callers:

```bash
cargo fallow similar-code --format json --quiet > similar.json
cargo fallow similar-code inspect --candidates similar.json --format json --quiet
cargo fallow similar-code inspect --candidates similar.json --id sc_0123456789abcdef --format json --quiet
```

`similar-code inspect` fails closed with exit code 2 if the snapshot digest is
corrupt or if a path escapes the workspace. It also exits 2 if a path crosses a
symbolic link or if a referenced source file changed on disk since discovery.

## Limits

The command reads syntax. It does not know the types, so a high score is no proof
that two functions give the same result. A function with few names from other code
gets no pair, because its shape alone is weak evidence.
