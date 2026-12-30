# Rule precision

A rule with the default level `error` fails a build, so most of its findings must
be right. [`benchmarks/rule-precision.json`](../benchmarks/rule-precision.json)
records how often that is so, for each such rule, in real projects. The generated
[summary](../benchmarks/rule-precision-summary.md) shows the results.

This ledger and the [corpus](../tests/corpus/README.md) answer different
questions. The corpus finds a change in the findings of a fixed set of projects.
The ledger measures the share of the findings that is right.

## Held-out and tuning projects

Each project of the ledger has a role:

- `held_out`: no rule changed because of a finding in this project. Only these
  projects count for the floor.
- `tuning`: somebody used its findings to change a rule. `tuned_by` has the issue
  or the pull request, and the date.

A project that helped to improve a rule gives a precision that is too good. So
retire the project before you change a rule because of it. A retired project
never becomes held out again, and CI checks this. Choose a new held-out project
before you run cargo-fallow on it, and do not remove a project because its
result is bad. A project must have a `Cargo.lock` in the repository and compile
without changes on a stable Rust version. Replace a project that does not,
because a result must be repeatable. `removed` in the ledger lists each project
that left the corpus, with the reason.

Some projects need more than `cargo check`. The optional member `build` of a
project in the ledger tells the compile step what to do:

- `create`: empty files to make first. This is for files that the code embeds
  and that another build tool of the project makes.
- `exclude`: packages that compile for another target only, such as a plugin for
  WebAssembly. Read the findings about these packages without the compiler.
- `rustflags`: the compiler flags of the `.cargo/config.toml` of the project,
  because the flags of the compile step replace them.

## Verdicts

The ledger holds a verdict and a reason for each sampled finding. All counts come
from the verdicts.

| Verdict | Meaning |
| --- | --- |
| `real` | The statement of the finding is true, and the change that it asks for is valid. When only other dead code uses an item, the change can need the removal of that code too. |
| `noise` | The statement is false, or the change breaks the project. The verdict needs a `class` that names the cause. |
| `unsure` | The available evidence does not decide it. It counts for neither side. |

A maintainer can still have a reason to keep the code. That does not make a
finding `noise`. When you correct a verdict, put the earlier one in `was` and
explain the change in `reason`.

## Floor

`node scripts/rule-precision.mjs check` fails when a rule misses one of these
limits in the held-out projects:

- a precision of 80 percent or more,
- 30 judged findings, or a `real` or `noise` verdict on each finding when there
  are fewer.

Large projects have more findings than small ones. The precision weights each
project by its count of findings. The range in the summary comes from an exact
interval for each project. With several projects, each interval uses a stricter
level, so the range holds with 95 percent for all of them together. The range
treats the findings of a project as independent. It is too narrow when one cause
gives many of them.

When a rule misses the floor, repair the rule or lower its default level. Do not
change a verdict or the limit.

With `--base`, the check also fails when a result of the base branch is gone or
changed without a record: a project or a row that is not there, another pinned
commit, another sample without a later `reviewed_on`, or another verdict without
`was` and a new reason. A project with a result cannot leave the corpus.

A script cannot see if a new result is true. The reviewer of a new measurement
must run `sample` again and compare the ids, and must judge some of the findings.

## Results that changed a rule

These held-out projects showed a defect, and became tuning projects. The table in
the summary does not count them, so it says nothing about code like this in the
release that had the defect.

| Project | Result before the change | Change |
| --- | --- | --- |
| atuin, jj, lychee and five more | 14 wrong `unused-dependency` findings in atuin, 5 wrong `unnecessary-restricted-visibility` findings in lychee and 3 wrong `dead-public` findings in jj. `unused-dependency` was below the floor | [#456](https://github.com/fallow-rs/cargo-fallow/pull/456) |
| nextest | 277 wrong findings about the package of `cargo hakari`: 208 `unused-dependency`, 63 `unused-build-dependency` and 6 in other members | [#458](https://github.com/fallow-rs/cargo-fallow/pull/458) |
| gleam, nushell | each sampled `unused-workspace-dependency` finding was wrong. In the first run, this rule also failed the compile step in atuin, jj and typst | [#463](https://github.com/fallow-rs/cargo-fallow/pull/463) |
| biome | about half of the 84 `unused-dependency` findings were wrong, because a procedural macro declares the files that use the crates | [#469](https://github.com/fallow-rs/cargo-fallow/pull/469) |

## Rules without a measurement

`scripts/rule-precision/rules.mjs` lists the measured rules, and the other rules
with the reason why they need no measurement. A new rule with the default level
`error` must go in one of the two lists.

`dead-public` and `unnecessary-public` do not judge the API of a library that a
registry can publish. Most projects of the ledger are such libraries. Their
measurement makes each library internal with `public-crates = []`, so the
findings hold inside the workspace only.

## Measure again

1. Start the `Rule precision` workflow. It samples up to 30 findings of each rule
   in each held-out project, with a seed that depends on the rule, the project
   and the commit. Then it compiles each project with the change of each finding.
   Compiling runs the build scripts of the projects, so do this on a runner.
2. Download the `samples` artifact and the result of each project.
3. Read the code of each finding that the compiler result does not decide. A
   build that passes is not enough: a finding can be wrong about a feature, a
   platform or a test that the build does not cover.
4. Write a file with the verdicts and record them:

   ```bash
   node scripts/rule-precision.mjs record --samples samples --verdicts verdicts.json
   ```

   ```json
   {
     "reviewed_on": "2026-12-30",
     "verdicts": [
       { "project": "name", "id": "…", "verdict": "noise", "class": "…", "reason": "…" }
     ]
   }
   ```

Before you change a rule because of a finding, retire the project:

```bash
node scripts/rule-precision.mjs retire name --ref https://github.com/fallow-rs/cargo-fallow/pull/1 --date 2026-12-30
```
