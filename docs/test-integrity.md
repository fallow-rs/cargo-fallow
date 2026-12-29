# Test integrity (preview)

The `test-integrity` check finds low-signal Rust tests from the syntax tree and
the workspace module graph, without running the tests.

All four rules are opt-in preview rules. Default `cargo fallow` runs do
not include them.

## Enable preview rules

Pass `--preview` to `cargo fallow` to enable all four rules at `warn`
severity:

```bash
cargo fallow --preview
cargo fallow --only-analyses test-integrity
```

Passing `--only-analyses test-integrity` also enables all four preview rules at
`warn` severity unless overridden in `[workspace.metadata.fallow.rules]`.

Preview findings have `warn` severity by default, so a default run exits 0
unless you pass `--fail-on-findings` or promote a rule to `error` in
`[workspace.metadata.fallow.rules]`.

You can also enable or disable individual rules in the root `Cargo.toml`:

```toml
[workspace.metadata.fallow.rules]
test-empty-body = "error"
test-no-assertions = "warn"
test-discarded-result = "off"
test-no-production-reach = "warn"
```

When `[workspace.metadata.fallow.rules]` sets at least one test-integrity rule
to `warn` or `error`, `cargo fallow` runs only the configured rules even
without `--preview`.

## Rules

| Rule | Default with `--preview` | What it checks |
| --- | --- | --- |
| `test-empty-body` | `warn` | A test function (`#[test]`, `#[tokio::test]`, `#[rstest]`, and similar test attributes) whose body has zero statements and no tail expression. |
| `test-no-assertions` | `warn` | A non-empty test function that has no `#[should_panic]`, no assertion or panic macro, no `.unwrap()`/`.expect()`/`.assert()`/`.debug_assert()`, no fallible return check, and no call to an asserting helper (including helpers whose names start with `assert`, `check_`, `verify`, `expect_`, `ensure_`, `must_`, or `require_`). |
| `test-discarded-result` | `warn` | A `let _ = expr;` or `_ = expr;` statement inside a test that discards a call, method, macro, or block result (excluding benign cleanup and infallible formatting idioms). |
| `test-no-production-reach` | `warn` | A test function that statically reaches zero production items of the workspace in the module graph and does not invoke a workspace binary target. |

Run `cargo fallow explain <rule>` to see the meaning, example, and fix for any
rule.

## Held findings

The module graph does not have all the code that the compiler reads. It does
not have the items of these files:

- a source file that cannot be read or parsed;
- a file that a non-literal `include!`, an expression-level `include!`, or a
  macro that calls `include!` adds;
- a module file that a macro call or a block declares.

A test can call a helper or production code in such a file. The check then
holds the `test-no-assertions` and `test-no-production-reach` findings of the
test, and does not report them. It holds a finding when both conditions are
true:

- The crate of the test, or a direct dependency of that crate in the workspace,
  has such a file.
- The test, or a helper that it reaches, uses a path, a method, an `include!`
  file or a macro that is not from the standard library.

`summary.held` in the JSON report counts the held findings. The human report
shows the count when it is more than zero. A suppression comment on a held
finding is not stale, and that finding is not in the count. A baseline entry of
a held finding is stale. Save the baseline again when you use
`--fail-on-stale-baseline`.

The `test-empty-body` and `test-discarded-result` rules read only the body of
the test, so the check never holds their findings.

## Suppressions

The `test-integrity` check supports inline suppression comments:

```rust
// fallow-ignore-next-line test-discarded-result
let _ = parse_input(sample);
```
