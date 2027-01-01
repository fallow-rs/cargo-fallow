# Hooks: the agent gate and the git pre-commit hook

`cargo fallow setup hooks` installs a check that runs before a commit. The
check blocks a commit only when `cargo fallow` finds a new finding in the
changed files. A finding that the base commit already has does not block. An
error of the tool does not block.

```bash
cargo fallow setup hooks install --target agent   # Claude Code and Codex
cargo fallow setup hooks install --target git     # the git pre-commit hook
cargo fallow setup hooks status
cargo fallow setup hooks uninstall --target agent
```

| Flag | Meaning |
| --- | --- |
| `--target agent\|git` | The surface. `agent` is the gate of Claude Code and Codex. `git` is the pre-commit hook. |
| `--agent claude\|codex` | Only this harness of the agent target. The default is each harness whose folder (`.claude/` or `.codex/`) exists, else Claude Code. |
| `--manifest-path <PATH>` | The `Cargo.toml` of the workspace. |
| `--dry-run` | Show the changes, and write nothing. |
| `--force` | Replace or remove a script that someone edited, or a hook that cargo-fallow did not write. |
| `--format human\|json` | The output format. The JSON documents are `hooks` and `hooks-status`. |

The commands write to the git top level of the workspace. When the workspace
is in a subfolder, the scripts record the path of its `Cargo.toml`.

## The agent gate

The gate is a `PreToolUse` hook on the shell tool of the harness:

| Harness | Configuration | Script |
| --- | --- | --- |
| Claude Code | `.claude/settings.json`, matcher `Bash`, timeout 300 seconds | `.claude/hooks/cargo-fallow-gate.sh` |
| Codex | `.codex/hooks.json`, matcher `^Bash$` | `.codex/hooks/cargo-fallow-gate.sh` |

The install keeps each other key and each other handler in the configuration.
The handler of the fallow gate for JavaScript (`fallow-gate.sh`) stays, so the
two gates can run in one repository.

For each shell command of the agent, the gate does these steps:

1. It skips each command that is not a `git commit` or a `git push`. A
   command starts `cargo-fallow` only when it contains `git` followed by
   `commit`, `push`, `$`, or a backtick, when it contains `$` or a backtick
   followed by `commit` or `push`, or when it contains a `\u` escape. An
   indirect command with neither `git` nor a literal `commit` or `push` word
   (such as `$CMD $SUB`) is skipped by the fast pre-filter so ordinary shell
   commands stay fast. The
   script looks for these words only after the `command` key of the payload,
   so the name of the session folder does not count. A description after the
   command counts. An
   expansion after a common built-in subcommand such as `diff`, `log`, `show`
   or `status` is an argument, so `git diff "$BASE"` is not a write. An
   expansion still starts the check in the subcommand position (`git $SUB`),
   after a value option (`git -C "$DIR" status`) or after any other
   subcommand.
2. It finds the workspace of the session folder, and of each folder that the
   command names (`cd`, `git -C`, `--work-tree`, `--git-dir`). A named folder
   counts only when it is in the same repository: in the work tree of the
   session, or in a linked worktree. The check runs `cargo metadata` in the
   folder, so a folder of another repository is not checked.
3. If no file changed since the base, the gate passes immediately. Otherwise
   it runs `cargo fallow --offline` on the files that changed since the base:
   - A commit compares with `HEAD`. Staged, unstaged and untracked changes
     count.
   - A push compares with the upstream of the branch, else with
     `origin/HEAD`, `origin/main`, `origin/master`, `main` or `master`. A push
     also runs the `file-growth` gate of `size` (`--base`).
4. If the work-tree check passes, the gate passes without checking the base
   commit. If an enforced gate fails and no cached baseline exists for the base
   commit, the gate runs the check on the base commit and leaves out each
   finding that the base commit already has. The result of the base commit
   stays as a cache in the git folder (`.git/cargo-fallow-gate/`), so a retry
   after a block runs one check. A commit cannot add a file there.
5. If an enforced gate fails, the hook blocks the command and exits 2.
   It prints the failed gates and the path of the report. It also prints
   one line for each finding that caused the block, up to 50 findings.

```text
cargo-fallow-gate: blocked by cargo-fallow 0.2.0 in /work/ripgrep
cargo-fallow-gate: failed gates: error-severity-findings
cargo-fallow-gate: 1 finding(s) in the changed files caused the block:
  deps/unused-dependency crates/printer/Cargo.toml:22 Remove `globset` from [dependencies].
cargo-fallow-gate: full report: /work/ripgrep/.fallow/cargo-gate-report.json
cargo-fallow-gate: fix the findings and try again. `cargo fallow explain <rule>` explains a rule, and `cargo fallow fix --dry-run --format json` lists the fixable actions.
```

The gate keeps the commit open, with one line on stderr, in these cases:

- The binary is not found (`CARGO_FALLOW_GATE_BIN`, `PATH`, then
  `${CARGO_HOME:-~/.cargo}/bin`).
- The payload is not valid JSON.
- `cargo metadata` fails, for example because `--offline` needs a download.
- The repository has no commit, or a push has no base.
- The runtime crashes or stops on a signal.

The gate needs bash. On Windows, use Git Bash or WSL.

The script needs LF line ends. With CRLF line ends, bash can stop with a syntax
error, and the harness then blocks each shell command. When git writes CRLF
files in a checkout (`core.autocrlf=true`), add `*.sh text eol=lf` to
`.gitattributes`. Then run `cargo fallow setup hooks install --target agent`
again: it writes the script with LF line ends.

On a workspace of about 1800 `.rs` files, a release build took 17 seconds for
a clean commit (work tree only) or a retry with the cache, and 34 seconds for
the first failing check of a commit (work tree and base commit). The Claude
Code handler has a timeout of 300 seconds. A timeout keeps the commit open.

### Settings

| Variable | Meaning |
| --- | --- |
| `CARGO_FALLOW_GATE_BIN` | The `cargo-fallow` binary to run. |
| `CARGO_FALLOW_GATE_MIN_VERSION` | The lowest version that the gate accepts. The default is the version that installed the gate. Below the floor, the gate blocks and prints the upgrade command. An empty value turns the floor off. |
| `CARGO_FALLOW_GATE_REPORT` | The path of the JSON report. The default is `.fallow/cargo-gate-report.json` in the workspace root. A relative path is relative to the workspace root. |
| `CARGO_FALLOW_GATE_DEBUG=1` | Also log each command that the gate skips. |

The report is the JSON report of `check`. The gate refuses a symbolic link
at the report file or in a folder below the workspace root. This rule also
applies to absolute paths. For an absolute path outside the workspace, the
gate permits links in the folders. If the gate refuses a link, it writes the
report to a temporary file and names that file. The gate writes
`.fallow/.gitignore` with `*`, so the report does not make the work tree
dirty.

### Edited scripts

Each generated script holds a checksum. `hooks install` replaces a script
whose checksum matches. A script that someone edited stays: `install` exits 2,
and `uninstall` keeps it. Give `--force` to replace or remove it. CRLF line
ends are not an edit.

## The git pre-commit hook

`--target git` writes the `pre-commit` hook in the hooks folder that git uses
(`git rev-parse --git-path hooks`), so `core.hooksPath` and worktrees work.
With a `.husky/` folder, the hook is `.husky/pre-commit`. When `hk.pkl`,
`lefthook.yml` or `.pre-commit-config.yaml` exists, the command writes no file
and prints the command to add to the pre-commit step of that tool. When the
workspace is in a subfolder, the printed command sets
`CARGO_FALLOW_GATE_MANIFEST` to the path of its `Cargo.toml`. The path is
relative to the git top level.

The hook runs the same commit check as the agent gate. It blocks only on new
findings, and an error of the tool does not block. Skip it for one commit with
`git commit --no-verify`.

## Status

`cargo fallow setup hooks status` gives the state of `claude`, `codex` and `git`:

| State | Meaning |
| --- | --- |
| `installed` | The handler and the generated script are in place. |
| `partial` | The handler or the script is missing. |
| `edited` | The script is not the generated one. |
| `managed` | A hook manager runs the git hooks. |
| `absent` | Nothing is installed. |

## Agent setup in one step

`cargo fallow setup agent install` configures Claude Code, Codex, OpenCode, and
GitHub Copilot. All four receive the `guide`, `skill`, and `mcp` parts. Claude
Code and Codex also receive the `gate` part.

| Part | Files |
| --- | --- |
| `guide` | A block in `AGENTS.md` between `<!-- cargo-fallow:agents:start -->` and `<!-- cargo-fallow:agents:end -->`. Project scope only. |
| `skill` | `.claude/skills/cargo-fallow/SKILL.md` (Claude Code) and `.agents/skills/cargo-fallow/SKILL.md` (Codex, OpenCode, GitHub Copilot), from [`skills/cargo-fallow/SKILL.md`](../skills/cargo-fallow/SKILL.md). |
| `mcp` | Registers `cargo-fallow mcp` under `"cargo-fallow"`: `.mcp.json` (Claude Code, GitHub Copilot), `.codex/config.toml` (Codex), and `opencode.json` (OpenCode). Unrelated servers and TOML comments stay untouched. |
| `gate` | The files of `setup hooks install --target agent`. Claude Code and Codex in project scope only. |

```bash
cargo fallow setup agent install --dry-run
cargo fallow setup agent install --harness opencode
cargo fallow setup agent install --user
cargo fallow setup agent status --user
cargo fallow setup agent uninstall --user
```

| Flag | Meaning |
| --- | --- |
| `--harness claude\|codex\|opencode\|copilot` | Only this harness. By default, detection checks project markers, home folders, and session variables, then falls back to Claude Code. `AGENTS.md` is not a signal. |
| `--without guide,skill,gate,mcp` | Leave out these parts. |
| `--user` | Manage user-level skills and MCP entries under `$HOME`, `$CODEX_HOME`, `$XDG_CONFIG_HOME`, and `$COPILOT_HOME`. Skips `guide` and `gate`. Conflicts with `--manifest-path`. |
| `--manifest-path <PATH>`, `--dry-run`, `--force`, `--format human\|json` | The same as for `setup hooks install`. |

`cargo fallow init --agents` runs `setup agent install` with the defaults.
`cargo fallow setup agent status` lists detected harnesses, the guide, each
skill and MCP state (`current`, `outdated`, `edited`, or `absent`), and the
gate. `cargo fallow setup agent uninstall` removes managed parts and keeps
customized files or MCP entries unless you pass `--force`. The JSON documents
are `agent` and `agent-status`.
