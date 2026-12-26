# Test integrity (preview)

The `test-integrity` check finds low-signal Rust tests from the syntax tree and
the workspace module graph, without running the tests.

All four rules are opt-in preview rules. Default `cargo fallow check` runs do
not include them.

## Enable preview rules

Pass `--preview` to `cargo fallow check` to enable all four rules at `warn`
severity:

```bash
cargo fallow check --preview
cargo fallow check --only test-integrity
```

Passing `--only test-integrity` also enables all four preview rules at `warn`
severity unless overridden in `[workspace.metadata.fallow.rules]`.

Preview findings have `warn` severity by default, so `--fail-on-issues` does
not fail a run unless you promote a rule to `error` in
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
to `warn` or `error`, `cargo fallow check` runs only the configured rules even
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

## Suppressions

The `test-integrity` check supports inline suppression comments:

```rust
// fallow-ignore-next-line test-discarded-result
let _ = parse_input(sample);
```
