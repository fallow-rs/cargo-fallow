import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";

import {
  AGENT_MARKER,
  CODEX_AGENT_MARKER,
  MARKER,
  adapterProblems,
  generateAgentAdapters,
  renderAdapter,
  writeAdapters,
} from "./generate-agent-adapters.mjs";

const SKILL = "---\nname: ship\ndescription: Land the work.\n---\n\n# Ship\n\n1. Merge.\n";
const AGENT =
  "---\nname: rust-reviewer\ndescription: Review Rust code changes.\ntools: Glob, Grep, Read, Bash\n---\n\nReview Rust code.\n";

const write = (root, path, text) => {
  mkdirSync(dirname(join(root, path)), { recursive: true });
  writeFileSync(join(root, path), text);
};

const git = (root, ...args) => {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  delete env.GIT_INDEX_FILE;
  return execFileSync("git", args, { cwd: root, env, stdio: "pipe" });
};

const createRepo = (t) => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "agent-adapters-")));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  git(root, "init", "-q");
  git(root, "config", "user.email", "test@example.com");
  git(root, "config", "user.name", "Test");
  git(root, "config", "commit.gpgsign", "false");
  write(root, ".agents/skills/ship/SKILL.md", SKILL);
  return root;
};

const skillAdapterPath = (name) => `.claude/skills/${name}/SKILL.md`;
const claudeAgentPath = (name) => `.claude/agents/${name}.md`;
const codexAgentPath = (name) => `.codex/agents/${name}.toml`;

test("renderAdapter puts the marker right after the frontmatter", () => {
  assert.equal(
    renderAdapter(SKILL, "ship"),
    `---\nname: ship\ndescription: Land the work.\n---\n${MARKER}\n\n# Ship\n\n1. Merge.\n`,
  );
});

test("renderAdapter rejects a skill without frontmatter or valid single-line description", () => {
  assert.throws(() => renderAdapter("# Ship\n", "ship"), /ship: missing YAML frontmatter/u);
  assert.throws(
    () => renderAdapter("---\nname: ship\n---\nBody\n", "ship"),
    /ship: missing description/u,
  );
  assert.throws(
    () => renderAdapter("---\nname: ship\ndescription: Use: bad yaml\n---\nBody\n", "ship"),
    /invalid YAML description/u,
  );
  assert.throws(
    () => renderAdapter('---\nname: ship\ndescription: "unterminated\n---\nBody\n', "ship"),
    /unterminated quoted scalar/u,
  );
  assert.throws(
    () => renderAdapter("---\nname: ship\ndescription: |\n  block\n---\nBody\n", "ship"),
    /must be a single line/u,
  );
  assert.throws(
    () =>
      renderAdapter("---\nname: ship\ndescription: One.\ndescription: Two.\n---\nBody\n", "ship"),
    /duplicate description/u,
  );
});

test("renderAdapter rejects a name that is not the directory name", () => {
  assert.throws(() => renderAdapter(SKILL, "review"), /review: the name is "ship"/u);
});

test("renderAdapter reads a source with CRLF line ends and a BOM", () => {
  const crlf = `\uFEFF${SKILL.replaceAll("\n", "\r\n")}`;
  assert.equal(renderAdapter(crlf, "ship"), renderAdapter(SKILL, "ship"));
});

test("a missing skill adapter is reported until writeAdapters writes it", (t) => {
  const root = createRepo(t);
  assert.deepEqual(adapterProblems(root), [skillAdapterPath("ship")]);
  writeAdapters(root);
  assert.equal(
    readFileSync(join(root, skillAdapterPath("ship")), "utf8"),
    renderAdapter(SKILL, "ship"),
  );
  assert.deepEqual(adapterProblems(root), []);
});

test("skill companion files copy to .claude/skills and retire when removed", (t) => {
  const root = createRepo(t);
  write(root, ".agents/skills/ship/references/checks.md", "# Checks\n");
  writeAdapters(root);
  assert.equal(
    readFileSync(join(root, ".claude/skills/ship/references/checks.md"), "utf8"),
    "# Checks\n",
  );
  git(root, "add", "-f", "-A", ".");
  rmSync(join(root, ".agents/skills/ship/references/checks.md"));
  assert.deepEqual(adapterProblems(root), [".claude/skills/ship/references/checks.md"]);
  writeAdapters(root);
  assert.equal(existsSync(join(root, ".claude/skills/ship/references/checks.md")), false);
  assert.deepEqual(adapterProblems(root), []);
});

test("a hand edit of a skill adapter is reported as drift", (t) => {
  const root = createRepo(t);
  writeAdapters(root);
  write(root, skillAdapterPath("ship"), `${renderAdapter(SKILL, "ship")}extra\n`);
  assert.deepEqual(adapterProblems(root), [skillAdapterPath("ship")]);
});

test("a tracked skill adapter without a source is retired, while untracked local skills stay", (t) => {
  const root = createRepo(t);
  writeAdapters(root);
  write(root, skillAdapterPath("old"), `---\nname: old\n---\n${MARKER}\n`);
  git(root, "add", "-f", "-A", ".");
  write(root, skillAdapterPath("local-only"), `---\nname: local-only\n---\n${MARKER}\n`);
  write(root, ".claude/skills/old/notes.md", "local notes\n");

  const skipped = [];
  assert.deepEqual(
    generateAgentAdapters({ check: true, onSkip: (p) => skipped.push(p), repoRoot: root }),
    [skillAdapterPath("old")],
  );
  assert.ok(skipped.includes(skillAdapterPath("local-only")));

  writeAdapters(root);
  assert.equal(existsSync(join(root, skillAdapterPath("old"))), false);
  assert.equal(existsSync(join(root, ".claude/skills/old/notes.md")), true);
  assert.equal(existsSync(join(root, skillAdapterPath("local-only"))), true);
  assert.deepEqual(adapterProblems(root), []);
});

test("agent definitions generate Claude markdown and Codex TOML and skip _template.md", (t) => {
  const root = createRepo(t);
  write(root, ".agents/agents/rust-reviewer.md", AGENT);
  write(
    root,
    ".agents/agents/_template.md",
    "---\nname: agent-name\ndescription: Template.\n---\n",
  );

  writeAdapters(root);
  assert.equal(existsSync(join(root, claudeAgentPath("_template"))), false);
  assert.equal(existsSync(join(root, codexAgentPath("_template"))), false);

  const claudeText = readFileSync(join(root, claudeAgentPath("rust-reviewer")), "utf8");
  assert.ok(claudeText.includes(AGENT_MARKER));
  assert.ok(claudeText.includes("Review Rust code."));

  const codexText = readFileSync(join(root, codexAgentPath("rust-reviewer")), "utf8");
  assert.ok(codexText.startsWith(`${CODEX_AGENT_MARKER}\n`));
  assert.ok(codexText.includes('name = "rust-reviewer"\n'));
  assert.ok(codexText.includes('description = "Review Rust code changes."\n'));
  assert.ok(codexText.includes("developer_instructions = '''\nReview Rust code.\n'''\n"));
  assert.deepEqual(adapterProblems(root), []);
});

test("agent generator rejects triple single quotes in body for TOML safety", (t) => {
  const root = createRepo(t);
  write(
    root,
    ".agents/agents/bad-agent.md",
    "---\nname: bad-agent\ndescription: Bad body.\n---\n\nDo not use ''' here.\n",
  );
  assert.throws(() => writeAdapters(root), /ends a TOML literal string/u);
});

test("tracked stale agent adapters are retired from both .claude/agents and .codex/agents", (t) => {
  const root = createRepo(t);
  write(root, ".agents/agents/rust-reviewer.md", AGENT);
  writeAdapters(root);
  git(root, "add", "-f", "-A", ".");
  rmSync(join(root, ".agents/agents/rust-reviewer.md"));

  assert.deepEqual(adapterProblems(root), [
    claudeAgentPath("rust-reviewer"),
    codexAgentPath("rust-reviewer"),
  ]);
  writeAdapters(root);
  assert.equal(existsSync(join(root, claudeAgentPath("rust-reviewer"))), false);
  assert.equal(existsSync(join(root, codexAgentPath("rust-reviewer"))), false);
  assert.deepEqual(adapterProblems(root), []);
});

test("released product skills under skills/ mirror into .agents/skills and .claude/skills", (t) => {
  const root = createRepo(t);
  const released =
    "---\nname: cargo-fallow\ndescription: Analyze Rust workspaces.\n---\n\n# Guide\n";
  write(root, "skills/cargo-fallow/SKILL.md", released);
  writeAdapters(root);
  assert.equal(readFileSync(join(root, ".agents/skills/cargo-fallow/SKILL.md"), "utf8"), released);
  assert.ok(readFileSync(join(root, skillAdapterPath("cargo-fallow")), "utf8").includes(MARKER));
  assert.deepEqual(adapterProblems(root), []);

  git(root, "add", "-f", "-A", ".");
  git(root, "commit", "-qm", "init");
  write(root, ".agents/skills/cargo-fallow/references/local-notes.md", "keep me\n");
  assert.deepEqual(adapterProblems(root), [
    ".claude/skills/cargo-fallow/references/local-notes.md",
  ]);
  writeAdapters(root);
  assert.equal(
    existsSync(join(root, ".agents/skills/cargo-fallow/references/local-notes.md")),
    true,
  );

  write(root, ".agents/skills/cargo-fallow/SKILL.md", `${released}\nhand edit\n`);
  assert.throws(() => writeAdapters(root), /Move each edit to the released file/u);
});

test("outside a git repo, untracked companion files in .claude/skills are not deleted", (t) => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "agent-adapters-nogit-")));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  write(root, ".agents/skills/ship/SKILL.md", SKILL);
  writeAdapters(root);
  write(root, ".claude/skills/ship/references/local.md", "local\n");
  const skipped = [];
  assert.deepEqual(
    generateAgentAdapters({ check: false, onSkip: (p) => skipped.push(p), repoRoot: root }),
    [],
  );
  assert.ok(skipped.includes(".claude/skills/ship/references/local.md"));
  assert.equal(existsSync(join(root, ".claude/skills/ship/references/local.md")), true);
});
