# cargo-fallow documentation

The [README](../README.md) is the overview. The pages below are the reference
for each command.

## Commands

| Page | Contents |
| --- | --- |
| [Combined analysis](check.md) | Flags of bare `cargo fallow`, and the health score |
| [Adoption](adoption.md) | Changed files, packages, rule severity, baselines, `init` and suppressions |
| [Unused dependencies](dependencies.md) | Dependency rules of `dead-code`, and the cases where it counts a dependency as used |
| [Fix](fix.md) | What `cargo fallow fix` changes, and how the command checks the result |
| [Unused files](unused-files.md) | How `dead-code` finds `.rs` files that no target compiles |
| [Visibility](visibility.md) | Visibility rules of `dead-code`, and precise mode |
| [Structure checks](structure.md) | `architecture`, `health` and `duplication` |
| [Audit](audit.md) | `audit`: the verdict on a change, the base ref, the review brief and the review formats |
| [Coverage gaps](coverage-gaps.md) | `health --coverage-gaps`: files and public functions that no test runs |
| [Similar code](similar-code.md) | `similar-code`: pairs of functions that do the same work in other words |
| [API changes](api.md) | `api --base <REF>` |
| [Security candidates](security.md) | `security`: opt-in candidates for security defects, with measured precision |
| [Flags](flags.md) | `flags`: Cargo features and environment toggles that are undeclared, unused, always on or dead |
| [Inspect and guard](lookup.md) | References, impact closure, graph queries, hotspots, findings and rules for proposed files |
| [Project inspection](project.md) | `project info`, `project boundaries`, and `project suppressions` |
| [Configuration, baselines, and cache](config.md) | `config show`, `config baselines prune`, and `config cache` |
| [Doctor](doctor.md) | `doctor`: workspace configuration, hooks, agent setup, and CI invocation checks |
| [Trace](trace.md) | Shortest import paths, multi-hop call chains, error trace resolution, and symbol, dependency and clone traces |
| [Watch](watch.md) | `watch`: the combined analysis again after each change |
| [Editors](editors.md) | `lsp`: the setup for VS Code, Neovim, Zed and JetBrains IDEs |
| [MCP server](mcp.md) | `mcp`: the tools, their parameters and their results |
| [Mutation testing](mutation-testing.md) | `mutation`: tiers, status, test selection and safety |
| [Test selection](test-selection.md) | `tests map` and `tests select`: run only the tests that a change can affect |
| [Test integrity (preview)](test-integrity.md) | Opt-in `--preview` rules for empty tests, missing assertions, discarded results, and tests reaching zero production code |
| [Saved reports](output.md#save-and-reuse-a-report) | `report --from`, artifacts, comments and reviews |
| [Workspace map](output.md#workspace-map) | `viz`, module imports and file hotspots |
| [Output formats](output.md) | Each format, the JSON Schema, `explain` and the exit codes |
| [Hooks](hooks.md) | The agent gate of Claude Code and Codex, and the git pre-commit hook |
| [GitHub Action](../action/README.md) | Inputs, outputs and install methods of the action |
| [GitLab CI](gitlab.md) | The template: code quality report and merge request note |

## Reference files

- [`output-schema.json`](output-schema.json) is the JSON Schema of each JSON
  document. `cargo fallow schema` prints the same schema.
- [`health-score.md`](health-score.md) records the corpus data behind the
  weights of the health score.
- [`rule-precision.md`](rule-precision.md) records how often the findings of
  each default error rule are right in real projects.

## Maintainers

- [`release-procedure.md`](release-procedure.md) describes a release.
