# Security

`cargo fallow security` finds places in the Rust code of the workspace that can
be a security defect. A finding is a candidate to verify, and not a proven
defect. A run with no finding does not show that the code is safe.

The check runs only as its own command. Bare `cargo fallow` and
`cargo fallow audit` do not include it. It sends no data to a server. It does
not check the dependencies for known advisories: use `cargo audit` or
`cargo deny` for that.

```bash
cargo fallow security
cargo fallow security --candidates
cargo fallow security --candidates --only-rules hardcoded-secret --format json
cargo fallow security --fail-on-findings --format sarif
```

## Rules

A run without flags reports only the categories with a measured precision of
90 percent or more. `--candidates` adds each other pattern. The summary counts
the candidates that a run leaves out in `omitted_candidates`.

| Rule | What it finds | Without `--candidates` |
| --- | --- | --- |
| `weak-crypto` | MD5 or SHA-1 for the password of an account in a web service | Yes |
| `weak-crypto` | Each other use of MD2, MD4, MD5 or SHA-1, and DES, Triple DES, RC2, RC4, Blowfish, CAST5 and the ECB mode | No |
| `hardcoded-secret` | A token with the format of a known provider, a private key, or a random text under the name of a secret | No |
| `insecure-randomness` | A predictable generator, such as `fastrand` or `SmallRng`, that makes a password, a key or a token | No |
| `command-injection` | A script for `sh -c`, `cmd /C` or `powershell -Command` that is not a fixed text | No |
| `cleartext-transport` | A request, or a URL, to a public host over `http://` | No |
| `unsafe-ffi` | A C function with no limit on the length, such as `strcpy`, or a native library from an outside path | No |

Each finding has a `confidence`. `high` means that the code shows the weakness
itself. `low` means that the pattern is often harmless.

A `command-injection` finding with `source_backed: true` has a `trace` from the
source of the data to the script. A source is an environment variable, a
program argument, the standard input or the data of a web request.

The report never shows the value of a secret or the text of a constant. It
gives only the place and the kind.

## Precision

Precision is the share of real findings among the real and the noise verdicts.
A finding is real when a maintainer can act on it without a second look. A
hash that a protocol, a file format or another service requires is noise.

| Rule | Findings | Real | Noise | Unsure | Precision | Sample |
| --- | --- | --- | --- | --- | --- | --- |
| `weak-crypto` | 12 | 11 | 1 | 0 | 92% | Held-out |
| `insecure-randomness` | 10 | 5 | 4 | 1 | 56% | Held-out |
| `cleartext-transport` | 31 | 23 | 8 | 0 | 74% | Tuning |
| `hardcoded-secret` | 6 | 2 | 4 | 0 | 33% | Tuning |
| `command-injection` | 3 | 0 | 3 | 0 | 0% | Tuning |

The table counts the `high` findings only. The held-out sample has 457 public
projects. No rule changed because of a finding in them. Two earlier samples,
with 511 and 602 projects, showed too much noise. They became tuning data, and
the rules were changed on them.

Read the numbers with these limits:

- The samples come from a code search for the patterns of the rules. The
  precision on other code can be different.
- The held-out sample of `weak-crypto` is small: 12 findings in 10 projects.
  The 95 percent interval goes from 62 to 100 percent.
- Two independent reviews of the `weak-crypto` findings gave the same verdicts.
  One of the real findings is a double MD5 of a password. A stricter reader can
  call it noise, because a new hash alone does not repair that login. The
  precision is then 83 percent.
- After the measurement, the rule became more narrow: the hash must read a
  value with the name of a password. A second run on the same projects lost 3
  real findings and gave no new one. The table has the counts of that run. Later
  corrections of the way in which the check follows a value kept the same 12
  findings.
- A second held-out sample, with 700 other projects, gave no `weak-crypto`
  finding in a run without `--candidates`. 193 of these projects have a web
  server, a database and a hash crate. So this sample says nothing about the
  precision, and the table stands on the first one alone. It does show that the
  category is narrow: it leaves out a password hash in a function such as
  `login` when no name says that it is a hash. `--candidates` lists these.
- The measurement does not show how many defects the check misses.

A category is on by default only with at least 10 judged findings and 90
percent precision on held-out projects.
[`tests/corpus/security-precision.json`](../tests/corpus/security-precision.json)
holds the counts and the commits, and a test compares it with the code.

## How the check decides

The check reads production code only. It skips test items, test targets,
benches, examples, build scripts, generated files and folders such as
`fixtures` and `mocks`. It also skips code that no build compiles, such as an
item with `#[cfg(any())]`.

It resolves a name through the imports of its own module, so a local type `Md5`
is not the hash, and an import in a test module does not change the code around
it. It follows a value through the variables of one function. It does
not follow a value into another function or another file. It does not know the
names behind an import with `*` from another crate or file.

The work for one function has a limit. In a function with very deep nested
closures, the check stops to follow the values, and it can miss a finding.

A run without `--candidates` reports a weak password hash only when:

- the workspace depends on a web server crate and on a database crate;
- the hash is MD5 or SHA-1;
- the package depends on the crate of the hash;
- the hash reads a password, and the name of the function, the file or the
  result says that it is a password hash. The name of the function alone is not
  enough;
- the password is a value of the running program: a parameter, a field of one,
  or data from outside, such as an environment variable. After a branch that
  can change it, it is still a password on each way. An empty text for a
  missing password, as in `unwrap_or_default()`, does not count as another
  value. For a hash object such as `Md5::new()`, one call that gives it a
  password is enough, also in a branch;
- the file does not name a protocol, an old format, a strong password hash or
  an HTTP client.

## Gate

`--fail-on-parse-error` adds the `parse-error` gate, as for bare `cargo fallow`.

Each rule has the `warn` severity by default. The `security-findings` gate
counts a finding only with `--fail-on-findings`, with `--ci`, or when
`[workspace.metadata.fallow.rules]` sets the rule to `error`:

```toml
[workspace.metadata.fallow.rules]
weak-crypto = "error"
unsafe-ffi = "off"
```

## Suppressions

```rust
// fallow-ignore-next-line weak-crypto -- the partner API requires MD5
let signature = md5::compute(text);
```

`fallow-ignore-next-line security` hides each rule of the check. A run without
`--candidates` does not call a comment stale, because it leaves out the
candidates that the comment can hide. `--baseline`, `--changed-since` and `-p`
work the same as for the other checks, see [adoption](adoption.md).
