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
| `weak-crypto` | MD5 or SHA-1 for the password of an account in a web service, when a name says so | Yes |
| `weak-crypto` | The same hash, when only the use of the digest shows it, as in a login | No |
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

The table counts the `high` findings only. A password hash that only its use
shows has its own measurement below. The held-out sample has 457 public projects.
Before the measurement, no rule changed because of a finding in them. Two earlier
samples, with 511 and 602 projects, showed too much noise. They became tuning
data, and the rules were changed on them.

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
  precision, and the table stands on the first one alone.
- The table measures the rule before its last change. That change made the rule
  more narrow, because of false findings in a tuning sample of 2,176 projects. A
  run without `--candidates` can lose a finding by it, and cannot get a new one.
- A run of the changed rule on the 10 projects of the table gives the same 12
  findings. This is no independent measurement, because the work on the change
  used these projects to find lost findings. The ledger has the last commit that
  the sample did not influence in `held_out_until`.
- The measurement does not show how many defects the check misses.

### A password hash that only its use shows

A login can compare an MD5 digest with a stored password while no name says that
it is a password hash. Only `--candidates` reports this, with `confidence: high`.

The measurement used 3,730 public projects from a code search. Nobody used them
for the rule. 693 of them have a web server, a database and a hash crate. The run
with `--candidates` gave 11 `high` findings in 6 projects:

| Findings | Real | Noise | Unsure |
| --- | --- | --- | --- |
| 11 | 5 | 0 | 6 |

- These are the verdicts of the stricter one of two readings. The author of the
  rule called 10 findings real and 1 unsure. The other reader did not know these
  verdicts.
- Most of the unsure findings are functions that hash a password and that no
  code of the project calls.
- 3 of the 11 findings are a copy of one file in a second project.
- The projects came in three batches, and the last two were added because the
  count was too low. The rule did not change between the batches.
- After the measurement, code reviews led to corrections of the rule. No finding
  of these projects caused one. The corrected rule gives the same 11 findings.
- A run without `--candidates` gives 1 finding on these projects. It is one of
  the unsure findings.

Five judged findings are too few to prove a precision, so this evidence is not on
by default.

### When a category is on by default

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

A weak password hash has `confidence: high` only when:

- the workspace depends on a web server crate and on a database crate;
- the hash is MD5 or SHA-1;
- the package depends on the crate of the hash;
- the code shows that the hash protects the password of an account, by a name or
  by the use of the digest. A run without `--candidates` reports only the first
  of these facts:
  - the name of the function, the file or the result says that it is a password
    hash, and the hash reads a password. A local name such as `digest` or
    `hasher` counts only in a function with the name of a password, such as
    `verify_password`. In another function of `password.rs` it does not. The name
    `pwd` for the password is not enough without `--candidates`, because it is
    often the working directory;
  - the function makes a digest, for example `md5_hex`, and the hash reads a
    password;
  - the code compares the digest of a password with a stored one, for example
    `user.password`, `Column::Password` or `row.get("password_hash")`;
  - the code keeps the digest of a password under the name of a password, for
    example in the field `password` of a new user;
  - a function such as `verify_password` compares the digest of its input with
    a stored hash. The input then needs no name of a password;
- the password is a value of the running program: a parameter, a field of one,
  or data from outside, such as an environment variable. After a branch that
  can change it, it is still a password on each way. An empty text for a
  missing password, as in `unwrap_or_default()`, does not count as another
  value. For a hash object such as `Md5::new()`, one call that gives it a
  password is enough, also in a branch;
- the file does not name a protocol, an old format, a strong password hash or
  an HTTP client;
- the data does not select the algorithm, as in `Scheme::Md5 => ..`,
  `if user.scheme == "md5"` or `scheme == "md5" && ..`. This counts for the hash
  itself and for the code that compares or keeps the digest. When such a branch
  only returns a digest from before it, a name such as `hash_password` is still
  enough.

A login and a wire protocol both compare a digest. The other side of the
comparison decides: a `token`, a `response` or a value from the request is not a
stored password. An element of a list, such as a list of refused passwords, is
no stored password. A digest that goes into another hash function, except MD5 and
SHA-1, is no stored password either. The check knows such a function by its name:
`verify(digest, stored)`, `encrypt(digest)` and `builder.hash(digest)` count as
one, and `builder.password_hash(digest)` does not. These facts are stronger than
each name.
The check follows the digest through the variables of the function until a
variable gets a second value, or another function can change it through `&mut`.
A use of the digest under a `#[cfg(..)]` counts only against a finding. The
check does not read the text of an SQL query.

The check reads names, so it can be wrong in both directions. It misses a
comparison with a variable `expected` that has the stored password. It cannot
see that `list.get(index)` reads a list of refused passwords, because
`users.get(name)` reads an account in the same way. It also does not know each
search in a list, for example `binary_search_by`. `--candidates` lists each
weak hash.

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
