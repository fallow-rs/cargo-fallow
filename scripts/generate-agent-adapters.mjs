#!/usr/bin/env node
/**
 * Generate skill and reviewer-agent adapters from the client-neutral
 * `.agents/skills` and `.agents/agents` source trees.
 *
 * Codex and other Agent Skills clients read `.agents/skills` directly.
 * Claude receives byte-stable generated copies under `.claude/skills` and
 * `.claude/agents`. Codex loads custom agents from `.codex/agents/*.toml`,
 * so each reviewer agent also gets a generated TOML file there.
 *
 * Each released product skill under `skills/<name>` is mirrored into
 * `.agents/skills/<name>` before adapter generation so the maintainer tree
 * and the Claude copy stay identical to the shipped skill.
 */

import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

import { runCliMain } from "./cli-main.mjs";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const MARKER = "<!-- Generated from .agents/skills. Do not edit. -->";
export const AGENT_MARKER = "<!-- Generated from .agents/agents. Do not edit. -->";
export const CODEX_AGENT_MARKER = "# Generated from .agents/agents. Do not edit.";

const RELEASED_SKILLS_ROOT = ["skills"];
const MAINTAINER_SKILLS_ROOT = [".agents", "skills"];
const AGENTS_SOURCE_ROOT = [".agents", "agents"];
const CLAUDE_SKILLS_ROOT = [".claude", "skills"];
const ADAPTER_ROOTS = [".agents/skills", ".claude", ".codex"];
const AGENT_TEMPLATE_NAME = "_template.md";
const SKILL_FILE = "SKILL.md";
const FRONTMATTER = /^---\n(?<head>[\s\S]*?)\n---\n(?<body>[\s\S]*)$/u;
const NAME = /^name:[ \t]*(?<name>[a-z0-9-]+)[ \t]*$/mu;

const USAGE = `Usage: node scripts/generate-agent-adapters.mjs [--check]

Mirrors released skills from skills/<name> into .agents/skills/<name>,
writes Claude skill adapters under .claude/skills/<name>, and writes
Claude (.claude/agents/<name>.md) and Codex (.codex/agents/<name>.toml)
adapters from .agents/agents/<name>.md.

--check  Change nothing. Exit 1 when any mirror or adapter is missing,
         differs from its source, or has no source.`;

const posix = (path) => path.replaceAll("\\", "/");
const repoPath = (repoRoot, path) => posix(relative(repoRoot, path));
const normalizeNewlines = (text) => text.replace(/^\uFEFF/u, "").replaceAll("\r\n", "\n");

const plainYamlScalarHazard = (value) => {
  if (/^["'>|]/u.test(value)) {
    return null;
  }
  if (/^(?:[&*!%`@{}[\],#]|[-?:](?:\s|$))/u.test(value)) {
    return "unquoted value starts with a YAML indicator character";
  }
  if (/:(?:\s|$)/u.test(value)) {
    return "unquoted ': ' starts a nested YAML mapping";
  }
  if (/\s#/u.test(value)) {
    return "unquoted ' #' starts a YAML comment";
  }
  return null;
};

const validateQuotedSingleLine = (value, sourcePath) => {
  const quote = value[0];
  if (value.length < 2 || !value.endsWith(quote)) {
    throw new Error(`${sourcePath}: invalid YAML description (unterminated quoted scalar)`);
  }
  if (quote === '"') {
    try {
      JSON.parse(value);
    } catch {
      throw new Error(`${sourcePath}: invalid YAML description (invalid double-quoted scalar)`);
    }
  }
};

const validateFrontmatterDescription = (frontmatter, sourcePath) => {
  const lines = frontmatter.split("\n");
  const matches = lines
    .map((line, index) => (/^description:[ \t]*(.*)$/u.test(line) ? index : -1))
    .filter((index) => index !== -1);
  if (matches.length === 0) {
    throw new Error(`${sourcePath}: missing description`);
  }
  if (matches.length > 1) {
    throw new Error(`${sourcePath}: duplicate description`);
  }
  const index = matches[0];
  const value = lines[index].replace(/^description:[ \t]*/u, "").trim();
  if (value.length === 0) {
    throw new Error(`${sourcePath}: empty description`);
  }
  if (/^[>|]/u.test(value)) {
    throw new Error(`${sourcePath}: description must be a single line`);
  }
  const nextLine = lines[index + 1];
  if (nextLine !== undefined && /^[ \t]+\S/u.test(nextLine)) {
    throw new Error(`${sourcePath}: description must be a single line`);
  }
  if (value.startsWith('"') || value.startsWith("'")) {
    validateQuotedSingleLine(value, sourcePath);
    return;
  }
  const hazard = plainYamlScalarHazard(value);
  if (hazard !== null) {
    throw new Error(`${sourcePath}: invalid YAML description (${hazard})`);
  }
};

const parseFrontmatter = (source, sourcePath) => {
  const match = FRONTMATTER.exec(normalizeNewlines(source));
  if (!match) {
    throw new Error(`${sourcePath}: missing YAML frontmatter`);
  }
  const name = NAME.exec(match.groups.head)?.groups.name;
  if (!name) {
    throw new Error(`${sourcePath}: missing valid name`);
  }
  validateFrontmatterDescription(match.groups.head, sourcePath);
  return { body: match.groups.body, frontmatter: match.groups.head, name };
};

const renderMarkedAdapter = ({ body, frontmatter }, marker) =>
  `---\n${frontmatter}\n---\n${marker}\n${body}`;

/** The Claude skill adapter text for the source text of the skill in `dir`. */
export const renderAdapter = (source, dir) => {
  const parsed = parseFrontmatter(source, dir);
  if (parsed.name !== dir) {
    throw new Error(`${dir}: the name is "${parsed.name}", expected "${dir}"`);
  }
  return renderMarkedAdapter(parsed, MARKER);
};

// The generator reads raw frontmatter text rather than a full YAML parser.
// Only a plain single-line value is accepted so YAML quoting syntax never
// leaks into Codex agent descriptions.
const codexDescription = (frontmatter, sourcePath) => {
  const description = frontmatter.match(/^description:[ \t]*(.+?)[ \t]*$/mu)?.[1];
  if (description === undefined) {
    throw new Error(`${sourcePath}: missing description`);
  }
  if (/^["'>|]/u.test(description)) {
    throw new Error(`${sourcePath}: description must be a plain one-line value`);
  }
  return description;
};

// A TOML literal string cannot hold `'''` or a control character other than
// tab and newline.
const codexInstructions = (body, sourcePath) => {
  const instructions = body.replace(/^\n+/u, "");
  if (instructions.includes("'''")) {
    throw new Error(`${sourcePath}: body contains ''', which ends a TOML literal string`);
  }
  // oxlint-disable-next-line no-control-regex
  if (/[\u0000-\u0008\u000b-\u001f\u007f]/u.test(instructions)) {
    throw new Error(`${sourcePath}: body contains a control character, which TOML does not allow`);
  }
  return instructions;
};

/** Render a Codex custom agent TOML file from a parsed canonical agent. */
export const renderCodexAgent = ({ body, frontmatter, name }, sourcePath) => {
  const description = codexDescription(frontmatter, sourcePath);
  const instructions = codexInstructions(body, sourcePath);
  const terminated = instructions.endsWith("\n") ? instructions : `${instructions}\n`;
  // JSON string escapes are a subset of TOML basic string escapes.
  return [
    CODEX_AGENT_MARKER,
    `name = ${JSON.stringify(name)}`,
    `description = ${JSON.stringify(description)}`,
    `developer_instructions = '''\n${terminated}'''`,
    "",
  ].join("\n");
};

// Git hooks export repository variables that would point child git commands at
// the hook's checkout instead of `repoRoot`.
const gitEnv = () => {
  const env = { ...process.env };
  delete env.GIT_DIR;
  delete env.GIT_WORK_TREE;
  delete env.GIT_INDEX_FILE;
  return env;
};

// Repository-relative paths under ADAPTER_ROOTS that git tracks, or `null`
// when git cannot answer. Untracked local files stay untouched.
const trackedAdapterPaths = (repoRoot) => {
  const result = spawnSync("git", ["ls-files", "-z", "--", ...ADAPTER_ROOTS], {
    cwd: repoRoot,
    encoding: "utf8",
    env: gitEnv(),
    maxBuffer: 8 * 1024 * 1024,
  });
  if (result.error || result.status !== 0) {
    return null;
  }
  return new Set(result.stdout.split("\0").filter((path) => path.length > 0));
};

const isTracked = (tracked, relativePath) => tracked === null || tracked.has(relativePath);
// Unmarked companion and mirrored files have no generated header to prove
// ownership outside Git, so require confirmed Git tracking before deleting.
const isConfirmedTracked = (tracked, relativePath) => tracked !== null && tracked.has(relativePath);

const changedSinceHead = (repoRoot, path) => {
  const result = spawnSync("git", ["diff", "--quiet", "HEAD", "--", repoPath(repoRoot, path)], {
    cwd: repoRoot,
    env: gitEnv(),
  });
  if (result.error || (result.status !== 0 && result.status !== 1)) {
    return null;
  }
  return result.status === 1;
};

const companionFiles = (skillDir, prefix = "") => {
  const root = join(skillDir, prefix);
  if (!existsSync(root)) {
    return [];
  }
  return readdirSync(root, { withFileTypes: true })
    .flatMap((entry) => {
      const relativePath = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        return companionFiles(skillDir, relativePath);
      }
      return relativePath === SKILL_FILE ? [] : [relativePath];
    })
    .toSorted();
};

const pruneEmptyDirs = (dir) => {
  if (!existsSync(dir)) {
    return;
  }
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.isDirectory()) {
      pruneEmptyDirs(join(dir, entry.name));
    }
  }
  if (readdirSync(dir).length === 0) {
    rmdirSync(dir);
  }
};

const releasedSkillNames = (repoRoot) => {
  const root = join(repoRoot, ...RELEASED_SKILLS_ROOT);
  if (!existsSync(root)) {
    return [];
  }
  return readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && existsSync(join(root, entry.name, SKILL_FILE)))
    .map((entry) => entry.name)
    .toSorted();
};

const refuseMirrorHandEdits = (repoRoot, releasedDir, maintainerDir, files) => {
  const misplaced = files.filter((file) => {
    const mirror = join(maintainerDir, file);
    return (
      existsSync(mirror) &&
      readFileSync(mirror, "utf8") !== readFileSync(join(releasedDir, file), "utf8") &&
      changedSinceHead(repoRoot, mirror) === true &&
      changedSinceHead(repoRoot, join(releasedDir, file)) === false
    );
  });
  if (misplaced.length === 0) {
    return;
  }
  const lines = misplaced.map(
    (file) =>
      `  ${repoPath(repoRoot, join(maintainerDir, file))} -> edit ${repoPath(repoRoot, join(releasedDir, file))}`,
  );
  throw new Error(
    `the generated skill copy has edits that its released source does not have. Move each edit to the released file, then run the generator again:\n${lines.join("\n")}`,
  );
};

const mirrorReleasedSkill = (repoRoot, name, check, tracked, onSkip) => {
  const releasedDir = join(repoRoot, ...RELEASED_SKILLS_ROOT, name);
  const maintainerDir = join(repoRoot, ...MAINTAINER_SKILLS_ROOT, name);
  const mirroredFiles = (skillDir) => [
    ...(existsSync(join(skillDir, SKILL_FILE)) ? [SKILL_FILE] : []),
    ...companionFiles(skillDir, "references"),
  ];
  const expected = mirroredFiles(releasedDir);
  if (!check) {
    refuseMirrorHandEdits(repoRoot, releasedDir, maintainerDir, expected);
  }
  const drifted = [];
  for (const file of expected) {
    const source = readFileSync(join(releasedDir, file), "utf8");
    const destination = join(maintainerDir, file);
    const current = existsSync(destination) ? readFileSync(destination, "utf8") : null;
    if (current === source) {
      continue;
    }
    drifted.push(repoPath(repoRoot, destination));
    if (!check) {
      mkdirSync(dirname(destination), { recursive: true });
      writeFileSync(destination, source);
    }
  }
  const expectedSet = new Set(expected);
  for (const orphan of mirroredFiles(maintainerDir)) {
    if (expectedSet.has(orphan)) {
      continue;
    }
    const orphanPath = join(maintainerDir, orphan);
    const orphanRelative = repoPath(repoRoot, orphanPath);
    if (!isConfirmedTracked(tracked, orphanRelative)) {
      onSkip(orphanRelative);
      continue;
    }
    drifted.push(orphanRelative);
    if (!check) {
      rmSync(orphanPath, { force: true });
      pruneEmptyDirs(dirname(orphanPath));
    }
  }
  return drifted;
};

const mirrorReleasedSkills = (repoRoot, check, tracked, onSkip) =>
  releasedSkillNames(repoRoot).flatMap((name) =>
    mirrorReleasedSkill(repoRoot, name, check, tracked, onSkip),
  );

const canonicalSkills = (repoRoot) => {
  const sourceRoot = join(repoRoot, ...MAINTAINER_SKILLS_ROOT);
  if (!existsSync(sourceRoot)) {
    return [];
  }
  return readdirSync(sourceRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => {
      const sourcePath = join(sourceRoot, entry.name, SKILL_FILE);
      if (!existsSync(sourcePath)) {
        throw new Error(`missing canonical skill: ${repoPath(repoRoot, sourcePath)}`);
      }
      const parsed = parseFrontmatter(
        readFileSync(sourcePath, "utf8"),
        repoPath(repoRoot, sourcePath),
      );
      if (parsed.name !== entry.name) {
        throw new Error(
          `${repoPath(repoRoot, sourcePath)}: name ${parsed.name} does not match directory ${entry.name}`,
        );
      }
      return { ...parsed, sourcePath };
    })
    .toSorted((left, right) => left.name.localeCompare(right.name));
};

const staleGeneratedSkillAdapters = (repoRoot, names) => {
  const root = join(repoRoot, ...CLAUDE_SKILLS_ROOT);
  if (!existsSync(root)) {
    return [];
  }
  return readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && !names.has(entry.name))
    .map((entry) => join(root, entry.name, SKILL_FILE))
    .filter((path) => existsSync(path) && readFileSync(path, "utf8").includes(MARKER));
};

const retireStaleSkillAdapters = (repoRoot, names, check, tracked, onSkip) => {
  const drifted = [];
  for (const stalePath of staleGeneratedSkillAdapters(repoRoot, names)) {
    const staleRelative = repoPath(repoRoot, stalePath);
    if (!isTracked(tracked, staleRelative)) {
      onSkip(staleRelative);
      continue;
    }
    const staleDir = dirname(stalePath);
    // Remove SKILL.md last so a partial failure keeps the marker visible.
    for (const file of [...companionFiles(staleDir), SKILL_FILE]) {
      const fileRelative = repoPath(repoRoot, join(staleDir, file));
      const owned = file === SKILL_FILE || (tracked !== null && tracked.has(fileRelative));
      if (!owned) {
        onSkip(fileRelative);
        continue;
      }
      drifted.push(fileRelative);
      if (!check) {
        rmSync(join(staleDir, file), { force: true });
      }
    }
    if (!check) {
      pruneEmptyDirs(staleDir);
    }
  }
  return drifted;
};

const generateSkillAdapters = (repoRoot, check, tracked, onSkip) => {
  const skills = canonicalSkills(repoRoot);
  const drifted = [];
  for (const skill of skills) {
    const destination = join(repoRoot, ...CLAUDE_SKILLS_ROOT, skill.name, SKILL_FILE);
    const expected = renderMarkedAdapter(skill, MARKER);
    const current = existsSync(destination) ? readFileSync(destination, "utf8") : null;
    if (current !== expected) {
      drifted.push(repoPath(repoRoot, destination));
      if (!check) {
        mkdirSync(dirname(destination), { recursive: true });
        writeFileSync(destination, expected);
      }
    }

    const sourceDir = dirname(skill.sourcePath);
    const sourceCompanions = companionFiles(sourceDir);
    for (const companion of sourceCompanions) {
      const companionSource = readFileSync(join(sourceDir, companion), "utf8");
      const companionDestination = join(dirname(destination), companion);
      const companionCurrent = existsSync(companionDestination)
        ? readFileSync(companionDestination, "utf8")
        : null;
      if (companionCurrent === companionSource) {
        continue;
      }
      drifted.push(repoPath(repoRoot, companionDestination));
      if (!check) {
        mkdirSync(dirname(companionDestination), { recursive: true });
        writeFileSync(companionDestination, companionSource);
      }
    }

    const expectedCompanions = new Set(sourceCompanions);
    for (const orphan of companionFiles(dirname(destination))) {
      if (expectedCompanions.has(orphan)) {
        continue;
      }
      const orphanPath = join(dirname(destination), orphan);
      const orphanRelative = repoPath(repoRoot, orphanPath);
      if (!isConfirmedTracked(tracked, orphanRelative)) {
        onSkip(orphanRelative);
        continue;
      }
      drifted.push(orphanRelative);
      if (!check) {
        rmSync(orphanPath, { force: true });
        pruneEmptyDirs(dirname(orphanPath));
      }
    }
  }

  const names = new Set(skills.map(({ name }) => name));
  drifted.push(...retireStaleSkillAdapters(repoRoot, names, check, tracked, onSkip));
  return drifted;
};

const canonicalAgents = (repoRoot) => {
  const sourceRoot = join(repoRoot, ...AGENTS_SOURCE_ROOT);
  if (!existsSync(sourceRoot)) {
    return [];
  }
  return readdirSync(sourceRoot, { withFileTypes: true })
    .filter(
      (entry) => entry.isFile() && entry.name.endsWith(".md") && entry.name !== AGENT_TEMPLATE_NAME,
    )
    .map((entry) => {
      const sourcePath = join(sourceRoot, entry.name);
      const expectedName = basename(entry.name, ".md");
      const parsed = parseFrontmatter(
        readFileSync(sourcePath, "utf8"),
        repoPath(repoRoot, sourcePath),
      );
      if (parsed.name !== expectedName) {
        throw new Error(
          `${repoPath(repoRoot, sourcePath)}: name ${parsed.name} does not match file ${expectedName}`,
        );
      }
      return { ...parsed, sourcePath };
    })
    .toSorted((left, right) => left.name.localeCompare(right.name));
};

const AGENT_TARGETS = [
  {
    extension: ".md",
    marker: AGENT_MARKER,
    render: (agent) => renderMarkedAdapter(agent, AGENT_MARKER),
    root: [".claude", "agents"],
  },
  {
    extension: ".toml",
    marker: CODEX_AGENT_MARKER,
    render: renderCodexAgent,
    root: [".codex", "agents"],
  },
];

const staleGeneratedAgentAdapters = (repoRoot, names, target) => {
  const root = join(repoRoot, ...target.root);
  if (!existsSync(root)) {
    return [];
  }
  return readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name.endsWith(target.extension))
    .filter((entry) => !names.has(basename(entry.name, target.extension)))
    .map((entry) => join(root, entry.name))
    .filter((path) => readFileSync(path, "utf8").includes(target.marker));
};

const writeAgentAdapters = (repoRoot, agents, target, check) => {
  const drifted = [];
  for (const agent of agents) {
    const destination = join(repoRoot, ...target.root, `${agent.name}${target.extension}`);
    const expected = target.render(agent, repoPath(repoRoot, agent.sourcePath));
    const current = existsSync(destination) ? readFileSync(destination, "utf8") : null;
    if (current === expected) {
      continue;
    }
    drifted.push(repoPath(repoRoot, destination));
    if (!check) {
      mkdirSync(dirname(destination), { recursive: true });
      writeFileSync(destination, expected);
    }
  }
  return drifted;
};

const retireStaleAgentAdapters = (repoRoot, names, target, check, tracked, onSkip) => {
  const drifted = [];
  for (const stalePath of staleGeneratedAgentAdapters(repoRoot, names, target)) {
    const staleRelative = repoPath(repoRoot, stalePath);
    if (!isTracked(tracked, staleRelative)) {
      onSkip(staleRelative);
      continue;
    }
    drifted.push(staleRelative);
    if (!check) {
      rmSync(stalePath, { force: true });
    }
  }
  return drifted;
};

const generateAgentDefinitionAdapters = (repoRoot, check, tracked, onSkip) => {
  const agents = canonicalAgents(repoRoot);
  const names = new Set(agents.map(({ name }) => name));
  return AGENT_TARGETS.flatMap((target) => [
    ...writeAgentAdapters(repoRoot, agents, target, check),
    ...retireStaleAgentAdapters(repoRoot, names, target, check, tracked, onSkip),
  ]);
};

/** Synchronize mirrors and adapters, or list drifted paths when `check` is true. */
export const generateAgentAdapters = ({
  check = false,
  onSkip = () => {},
  repoRoot = REPO_ROOT,
} = {}) => {
  const tracked = trackedAdapterPaths(repoRoot);
  const drifted = [
    ...mirrorReleasedSkills(repoRoot, check, tracked, onSkip),
    ...generateSkillAdapters(repoRoot, check, tracked, onSkip),
    ...generateAgentDefinitionAdapters(repoRoot, check, tracked, onSkip),
  ];
  return drifted.toSorted();
};

/** List every mirror or adapter path that is missing, out of date, or stale. */
export const adapterProblems = (repoRoot) => generateAgentAdapters({ check: true, repoRoot });

/** Write all mirrors and adapters and retire stale tracked adapters. */
export const writeAdapters = (repoRoot) => generateAgentAdapters({ check: false, repoRoot });

const main = () => {
  const { values } = parseArgs({
    options: { check: { type: "boolean" }, help: { type: "boolean" } },
  });
  if (values.help) {
    console.log(USAGE);
    return 0;
  }
  const check = values.check === true;
  const skipped = [];
  const drifted = generateAgentAdapters({ check, onSkip: (path) => skipped.push(path) });
  for (const path of skipped.toSorted()) {
    console.log(`untracked, left alone: ${path}`);
  }
  for (const path of drifted) {
    console.log(`${check ? "stale" : "generated"}: ${path}`);
  }
  if (check && drifted.length > 0) {
    console.error("Run: npm run generate:agent-adapters");
    return 1;
  }
  return 0;
};

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  runCliMain(main);
}
