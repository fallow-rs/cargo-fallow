# Maintainer agent resources

`.agents/` is the client-neutral source of truth for cargo-fallow repository
workflows and reviewer guidance.

## Skills

Canonical maintainer workflows live at:

```text
.agents/skills/<skill-name>/SKILL.md
```

Codex and other Agent Skills clients read this tree directly. Claude adapters
under `.claude/skills/` are generated from it. The released end-user skill
under `skills/cargo-fallow/` is mirrored into `.agents/skills/cargo-fallow/`
and `.claude/skills/cargo-fallow/` in the same run:

```bash
npm run generate:agent-adapters
npm run check:agent-adapters
```

Never edit generated `.claude/skills/` files or mirrored copies of
`skills/cargo-fallow/`. Do not require `.codex/skills`, sibling checkouts, or
machine-local symlinks for repository workflows.

Every skill must:

- use matching lowercase kebab-case directory and frontmatter names;
- include a plain single-line trigger-oriented description;
- keep procedural instructions concise;
- route stable architecture and reference knowledge into `AGENTS.md`,
  `CONTRIBUTING.md`, and `docs/`;
- avoid private knowledge and local absolute paths.

## Reviewer agents

Canonical reviewer agent definitions live at:

```text
.agents/agents/<agent-name>.md
```

The generator writes two adapters from each definition:

- a Claude agent at `.claude/agents/<agent-name>.md`;
- a Codex custom agent at `.codex/agents/<agent-name>.toml`.

Codex loads custom agents from `.codex/agents/`. Run the generator the same
way as for skills:

```bash
npm run generate:agent-adapters
npm run check:agent-adapters
```

Never edit generated Claude or Codex agent files. `.agents/agents/_template.md`
is a starting point for new agents and is not emitted as an adapter.

## Runtime-specific configuration

- `AGENTS.md` is the universal repository router.
- `CLAUDE.md` is the thin Claude adapter.
- `.claude/rules/` contains Claude path-scoped constraints.
- `.claude/hooks/pre-bash-guard.py` prevents running an installed binary on
  this checkout and prevents unbounded full-suite cargo output.
- `.claude/settings.json` wires the Claude PreToolUse, SessionStart, and Stop
  hooks.

## Public end-user skill

This tree is for developing cargo-fallow itself. The released product skill
under `skills/cargo-fallow/` is embedded in the binary and installed into user
workspaces by `cargo fallow setup agent install`.
