#!/usr/bin/env node

// Measure the precision of each rule that is an error by default, and check the
// ledger in benchmarks/rule-precision.json. See docs/rule-precision.md.

import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";

import { runCliMain } from "./cli-main.mjs";
import { clean, judgeProject } from "./rule-precision/judge.mjs";
import {
  buildRow,
  floorErrors,
  futureErrors,
  keepTuning,
  ledgerErrors,
  missingErrors,
  renderSummary,
  retire,
  SAMPLE_SIZE,
  seededSample,
  transitionErrors,
} from "./rule-precision/ledger.mjs";
import { coverageErrors, defaultErrorRules, MEASURED_RULES } from "./rule-precision/rules.mjs";

const LEDGER = "benchmarks/rule-precision.json";
const SUMMARY = "benchmarks/rule-precision-summary.md";
const MAX_BUFFER = 1 << 30;

const USAGE = `Usage: node scripts/rule-precision.mjs <command> [options]

  sample  --clones <dir> --out <dir> [--binary <path>] [--projects <a,b>]
          Clone each held-out project, run cargo fallow, and write a sample.
  judge   --clones <dir> --samples <dir> --out <dir> --projects <a,b>
          Compile each project with the change of each sampled finding. This
          runs the build scripts of the projects.
  record  --samples <dir> --verdicts <file>
          Write the rows of the ledger from the samples and the verdicts.
  retire  <project> --ref <issue or pull request URL> --date <date>
          Make a project a tuning project, before a rule changes because of it.
  summary Write ${SUMMARY}.
  check   [--base <git ref>]
          Check the ledger, the floors and the summary. With --base, also check
          that no result of that ref is gone or changed without a record.`;

const readJson = (path) => JSON.parse(readFileSync(path, "utf8"));
const writeJson = (path, value) => writeFileSync(path, `${JSON.stringify(value, null, 2)}\n`);
const need = (options, ...names) => {
  for (const name of names) if (!options[name]) throw new Error(`--${name} is missing`);
};

const heldOut = (ledger, names) => {
  const all = Object.keys(ledger.corpus).filter((name) => ledger.corpus[name].role === "held_out");
  const wanted = names ? names.split(",") : all;
  const wrong = wanted.filter((name) => !all.includes(name));
  if (wrong.length > 0) throw new Error(`not a held-out project: ${wrong.join(", ")}`);
  return wanted;
};

const checkOut = (dir, { repo, commit }) => {
  const git = (...args) => execFileSync("git", ["-C", dir, ...args], { stdio: "pipe" });
  if (!existsSync(dir)) {
    mkdirSync(dir, { recursive: true });
    git("init", "--quiet");
    git("fetch", "--quiet", "--depth", "1", `https://github.com/${repo}`, commit);
  }
  git("checkout", "--quiet", "--force", "--detach", commit);
};

/** Runs cargo fallow with `config` in a new table at the end of the root manifest. */
const report = (binary, dir, config) => {
  const manifest = join(dir, "Cargo.toml");
  const text = readFileSync(manifest, "utf8");
  if (/^\s*\[(?:workspace|package)\.metadata\.fallow/mu.test(text)) {
    throw new Error(`${dir}: the project has its own fallow configuration`);
  }
  const kind = /^\[workspace\]/mu.test(text) ? "workspace" : "package";
  const table = `\n[${kind}.metadata.fallow.visibility]\n${config}\n`;
  try {
    if (config) writeFileSync(manifest, text + table);
    const args = ["fallow", "--format", "json", "--quiet", "--locked", "--report-only"];
    const run = spawnSync(binary, args, { cwd: dir, encoding: "utf8", maxBuffer: MAX_BUFFER });
    if (run.status !== 0) throw new Error(`${dir}: ${run.stdout}${run.stderr}`);
    return JSON.parse(run.stdout);
  } finally {
    writeFileSync(manifest, text);
  }
};

const sampleProject = (binary, dir, name, commit) => {
  const reports = new Map();
  const rules = {};
  for (const { rule, config } of MEASURED_RULES) {
    if (!reports.has(config)) reports.set(config, report(binary, dir, config));
    const findings = reports.get(config).findings.filter((entry) => entry.rule === rule);
    const sampled = seededSample(findings, SAMPLE_SIZE, `${rule} ${name} ${commit}`).map(
      ({ id, check, message, location }) => ({ id, check, rule, message, location }),
    );
    rules[rule] = { findings: findings.length, sampled };
  }
  return { project: name, commit, version: reports.get("").version, rules };
};

const sample = (options) => {
  need(options, "clones", "out");
  const ledger = readJson(LEDGER);
  const binary = resolve(options.binary ?? "target/release/cargo-fallow");
  mkdirSync(options.out, { recursive: true });
  for (const name of heldOut(ledger, options.projects)) {
    const dir = resolve(options.clones, name);
    checkOut(dir, ledger.corpus[name]);
    const result = sampleProject(binary, dir, name, ledger.corpus[name].commit);
    writeJson(join(options.out, `${name}.json`), result);
    const counts = Object.entries(result.rules).map(([rule, part]) => `${rule} ${part.findings}`);
    console.log(`${name}: ${counts.join(", ")}`);
  }
  return 0;
};

const judge = (options) => {
  need(options, "clones", "samples", "out", "projects");
  const ledger = readJson(LEDGER);
  mkdirSync(options.out, { recursive: true });
  for (const name of heldOut(ledger, options.projects)) {
    const dir = resolve(options.clones, name);
    checkOut(dir, ledger.corpus[name]);
    const { rules } = readJson(join(options.samples, `${name}.json`));
    const findings = Object.values(rules).flatMap((part) => part.sampled);
    const log = (line) => console.log(`${name}: ${line}`);
    const results = judgeProject(dir, findings, ledger.corpus[name].build, log);
    writeJson(join(options.out, `${name}.json`), { project: name, results });
    clean(dir);
  }
  return 0;
};

const record = (options) => {
  need(options, "samples", "verdicts");
  const ledger = readJson(LEDGER);
  const files = readdirSync(options.samples).filter((name) => name.endsWith(".json"));
  const samples = files.map((name) => readJson(join(options.samples, name)));
  const order = Object.keys(ledger.corpus);
  samples.sort((a, b) => order.indexOf(a.project) - order.indexOf(b.project));
  const { reviewed_on: reviewedOn, verdicts } = readJson(options.verdicts);
  // The workflow samples held-out projects only, so the results of tuning projects stay.
  const rows = MEASURED_RULES.map((rule) => {
    const old = ledger.rows.find((row) => row.rule === rule.rule);
    return keepTuning(buildRow(rule, samples, verdicts, reviewedOn), old, ledger.corpus);
  });
  return save({ ...ledger, rows }, missingErrors);
};

/** `retire` has no `extra` errors: the project that replaces it has no measurement yet. */
const save = (ledger, extra = () => []) => {
  const errors = [...ledgerErrors(ledger), ...extra(ledger)];
  if (errors.length > 0) throw new Error(errors.join("\n"));
  writeJson(LEDGER, ledger);
  return summary(ledger);
};

const summary = (ledger = readJson(LEDGER)) => {
  writeFileSync(SUMMARY, renderSummary(ledger));
  return 0;
};

/** The ledger at a git ref, or null when the ref has none. */
const ledgerAt = (ref) => {
  execFileSync("git", ["rev-parse", "--verify", "--quiet", `${ref}^{commit}`]);
  const show = spawnSync("git", ["show", `${ref}:${LEDGER}`], {
    encoding: "utf8",
    maxBuffer: MAX_BUFFER,
  });
  return show.status === 0 ? JSON.parse(show.stdout) : null;
};

/** The date of tomorrow in UTC, because a reviewer can be ahead of UTC. */
const tomorrow = () => new Date(Date.now() + 86_400_000).toISOString().slice(0, 10);

const check = (options) => {
  const ledger = readJson(LEDGER);
  const errors = [
    ...coverageErrors(defaultErrorRules(readFileSync("src/registry.rs", "utf8"))),
    ...ledgerErrors(ledger),
    ...missingErrors(ledger),
    ...futureErrors(ledger, tomorrow()),
  ];
  // The floors need a ledger with a valid shape.
  if (errors.length === 0) errors.push(...floorErrors(ledger, MEASURED_RULES));
  if (errors.length === 0 && readFileSync(SUMMARY, "utf8") !== renderSummary(ledger)) {
    errors.push(`${SUMMARY} is old. Run: node scripts/rule-precision.mjs summary`);
  }
  const before = options.base ? ledgerAt(options.base) : null;
  if (before) errors.push(...transitionErrors(before, ledger));
  for (const error of errors) console.error(`error: ${error}`);
  if (errors.length === 0) console.log(`The ledger is valid, with ${ledger.rows.length} rules.`);
  return errors.length === 0 ? 0 : 1;
};

const main = () => {
  const text = { type: "string" };
  const names = "clones out binary projects samples verdicts ref date base".split(" ");
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      ...Object.fromEntries(names.map((name) => [name, text])),
      help: { type: "boolean", short: "h" },
    },
  });
  const [command, project] = positionals;
  const commands = {
    sample,
    judge,
    record,
    retire: (options) => save(retire(readJson(LEDGER), project, options)),
    summary: () => summary(),
    check,
  };
  if (values.help || !Object.hasOwn(commands, command ?? "")) {
    console.log(USAGE);
    return values.help ? 0 : 2;
  }
  return commands[command](values);
};

runCliMain(main);
