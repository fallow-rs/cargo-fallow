# cargo-fallow repository adapter for Claude

@AGENTS.md
@docs/README.md

`AGENTS.md` is the repository contract for Claude, Codex, and contributors.
It holds the lifecycle, architecture invariants, CLI contract, and validation
rules. `docs/README.md` indexes the command documentation.

Claude-specific facts:

- `.claude/skills/` and `.claude/agents/` (plus `.codex/agents/` for Codex)
  are generated from `skills/`, `.agents/skills/`, and `.agents/agents/`.
  Edit only the canonical source, then run `npm run generate:agent-adapters`.
- `.claude/rules/` holds short constraints that load when Claude touches a
  matching path.
- `.claude/hooks/pre-bash-guard.py` and `.claude/settings.json` enforce the
  local-binary guard, bounded full-suite cargo output, comment-quality
  checks, and the session-start hidden-unicode scan.

Run `npm run check:agent-adapters` after any skill or agent change.
