#!/usr/bin/env node

// Compare the findings of `cargo fallow check` on the corpus workspaces with
// the verdict file. A finding with no verdict fails the check, so a new false
// positive cannot come back unseen. A true positive that is gone also fails
// the check. See tests/corpus/README.md.

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

/** The verdicts that a finding can have. */
export const VERDICTS = new Set(["true-positive", "false-positive", "baseline"]);

/**
 * The verdict whose loss fails the check. A person found such a finding
 * correct. With the same commit and toolchain, only a change of the tool can
 * lose it.
 */
const LOSS_FAILS = "true-positive";

const USAGE = `Usage: node scripts/corpus-check.mjs --verdicts <file> --results <dir> [--write]

  --verdicts <file>  The verdict file, tests/corpus/verdicts.json.
  --results <dir>    A folder with <workspace>.json, the output of
                     \`cargo fallow check --format json\` in each workspace.
  --write            Add each new finding with the verdict "baseline", and
                     remove each finding that the run no longer reports. A
                     true positive stays, and the command exits 1 when one is
                     gone.

The folder can also hold <workspace>.internal.json, the output of the run with
each library internal. Its findings that the default run does not report are
judged against the \`internal\` verdicts of the workspace.`;

/** The findings of a check report that the verdict file judges, keyed by id. */
export const judgedFindings = (report, checks) => {
  const found = new Map();
  for (const finding of report.findings ?? []) {
    if (checks.includes(finding.check)) {
      found.set(finding.id, {
        check: finding.check,
        rule: finding.rule,
        path: finding.location?.path ?? "",
        line: finding.location?.line ?? null,
        message: finding.message ?? "",
      });
    }
  }
  return found;
};

/**
 * Compares the findings of one workspace with its verdicts. Returns the new
 * findings (no verdict), the removed verdicts (no finding) and the known
 * false positives that the run still reports.
 */
export const compare = (found, verdicts) => {
  const added = [];
  const knownFalse = [];
  for (const [id, finding] of found) {
    const verdict = verdicts[id];
    if (verdict === undefined) {
      added.push({ id, ...finding });
    } else if (verdict.verdict === "false-positive") {
      knownFalse.push({ id, ...finding });
    }
  }
  const removed = Object.keys(verdicts)
    .filter((id) => !found.has(id))
    .map((id) => ({ id, ...verdicts[id] }));
  return { added, removed, knownFalse };
};

/**
 * The problems of a check report that make its findings untrustworthy: a
 * file that did not parse, a judged check that did not run, or an unknown
 * shape. A missing finding then looks like a fixed one.
 */
export const reportProblems = (report, checks) => {
  if (!Array.isArray(report?.findings) || !Array.isArray(report?.checks)) {
    return ["the result is not a `cargo fallow check` report"];
  }
  if (report.schema_version !== 1) {
    return [`the report has the unknown schema_version ${report.schema_version}`];
  }
  const problems = checks
    .filter((check) => !report.checks.includes(check))
    .map((check) => `the check \`${check}\` did not run`);
  for (const finding of report.findings) {
    if (finding.check === "parse") {
      problems.push(`${finding.location?.path ?? "a file"} did not parse`);
    }
  }
  return problems;
};

/** The problems of the shape of a verdict file, as messages. */
export const validate = (file) => {
  const problems = [];
  if (typeof file.workspaces !== "object" || file.workspaces === null) {
    problems.push("`workspaces` must be an object");
  }
  if (!Array.isArray(file.checks) || file.checks.length === 0) {
    problems.push("`checks` must be a list of check names");
  }
  for (const [name, workspace] of Object.entries(file.workspaces ?? {})) {
    if (!/^[0-9a-f]{40}$/u.test(workspace.commit ?? "")) {
      problems.push(`${name}: \`commit\` must be a full commit hash`);
    }
    if (typeof workspace.repository !== "string") {
      problems.push(`${name}: \`repository\` must be a URL`);
    }
    for (const { key } of RUNS) {
      const map = workspace[key];
      if (map !== undefined && (typeof map !== "object" || map === null || Array.isArray(map))) {
        problems.push(`${name}: \`${key}\` must be an object`);
        continue;
      }
      for (const [id, entry] of Object.entries(map ?? {})) {
        if (!VERDICTS.has(entry.verdict)) {
          problems.push(`${name}: ${id} has the unknown verdict \`${entry.verdict}\``);
        }
      }
    }
  }
  return problems;
};

const place = (finding) =>
  `${finding.path}${finding.line === null || finding.line === undefined ? "" : `:${finding.line}`}`;

/** The verdict entry of a new finding for --write. */
const baselineEntry = (finding) => ({
  check: finding.check,
  rule: finding.rule,
  path: finding.path,
  line: finding.line,
  verdict: "baseline",
});

/**
 * The runs of each workspace: the default run, and a run where each library is
 * internal (`public-crates = []`). In the default run, the API of a library
 * that a registry can publish is an entry point, so the visibility rules
 * report almost nothing in such a library. The internal run checks them there.
 */
export const RUNS = Object.freeze([
  { key: "findings", suffix: "", label: "", optional: false },
  { key: "internal", suffix: ".internal", label: " (internal)", optional: true },
]);

/**
 * Loads and validates one result file. Returns `broken: true` when the result
 * cannot be judged, or the judged findings map.
 */
const loadRun = ({ name, resultPath, checks, log }) => {
  if (!existsSync(resultPath)) {
    log(`error: ${name}: no result file ${resultPath}`);
    return { broken: true };
  }
  const report = readJson(resultPath, log);
  const reportIssues =
    report === null ? ["the result is not JSON"] : reportProblems(report, checks);
  if (reportIssues.length > 0) {
    for (const problem of reportIssues) {
      log(`error: ${name}: ${problem}`);
    }
    return { broken: true };
  }
  return { broken: false, found: judgedFindings(report, checks) };
};

/**
 * Judges the findings of one run against its verdicts. `workspaceFound` holds
 * every finding id reported by any run of the workspace, so a finding that
 * moved between runs is not reported as lost. `existingVerdicts` maps each id
 * of the workspace to its prior verdict so `--write` keeps it on a move.
 */
const judgeRun = ({ name, found, verdicts, workspaceFound, existingVerdicts, write, log }) => {
  const { added, removed, knownFalse } = compare(found, verdicts);
  for (const finding of added) {
    log(
      `error: ${name}: new finding ${finding.id} ${finding.check}/${finding.rule} at ${place(finding)}: ${finding.message}`,
    );
  }
  const isLost = (finding) => finding.verdict === LOSS_FAILS && !workspaceFound.has(finding.id);
  const lost = removed.filter(isLost);
  for (const finding of removed) {
    const lostFinding = isLost(finding);
    const prefix = lostFinding ? "error" : "note";
    const kind = lostFinding ? "the true positive " : "";
    log(
      `${prefix}: ${name}: ${kind}${finding.id} ${finding.check}/${finding.rule} at ${place(finding)} is gone`,
    );
  }
  for (const finding of knownFalse) {
    log(`note: ${name}: known false positive ${finding.id} at ${place(finding)}`);
  }
  log(
    `${name}: ${found.size} findings, ${added.length} new, ${removed.length} gone, ${lost.length} lost true positives, ${knownFalse.length} known false positives`,
  );
  if (!write) {
    return { added: added.length, lost: lost.length };
  }
  const kept = { ...verdicts };
  for (const finding of added) {
    const entry = baselineEntry(finding);
    const prior = existingVerdicts.get(finding.id);
    if (prior !== undefined) {
      entry.verdict = prior;
    }
    kept[finding.id] = entry;
  }
  for (const finding of removed) {
    if (!isLost(finding)) {
      delete kept[finding.id];
    }
  }
  return {
    added: added.length,
    lost: lost.length,
    verdicts: Object.fromEntries(Object.entries(kept).toSorted(([a], [b]) => a.localeCompare(b))),
  };
};

/** Runs the check and returns the exit code. */
export const run = ({ verdictsPath, resultsDir, write, log = console.log }) => {
  const file = readJson(verdictsPath, log);
  if (file === null) {
    return 2;
  }
  const problems = validate(file);
  if (problems.length > 0) {
    for (const problem of problems) {
      log(`error: ${problem}`);
    }
    return 2;
  }
  let failed = false;
  let lostTruePositive = false;
  let broken = false;
  for (const [name, workspace] of Object.entries(file.workspaces)) {
    // A finding of the default run has its verdict there, so the internal run
    // judges only the findings that the default run does not report.
    const judged = new Set();
    const loaded = [];
    let workspaceBroken = false;
    for (const mode of RUNS) {
      const resultPath = join(resultsDir, `${name}${mode.suffix}.json`);
      // The default run is always judged. The internal run is judged when the
      // verdict file or the run has it.
      if (mode.optional && workspace[mode.key] === undefined && !existsSync(resultPath)) {
        continue;
      }
      const state = loadRun({
        name: `${name}${mode.label}`,
        resultPath,
        checks: file.checks,
        log,
      });
      if (state.broken) {
        broken = true;
        workspaceBroken = true;
        continue;
      }
      for (const id of judged) {
        state.found.delete(id);
      }
      for (const id of state.found.keys()) {
        judged.add(id);
      }
      loaded.push({ mode, name: `${name}${mode.label}`, found: state.found });
    }
    if (workspaceBroken) {
      continue;
    }
    const existingVerdicts = new Map();
    for (const mode of RUNS) {
      for (const [id, entry] of Object.entries(workspace[mode.key] ?? {})) {
        if (!existingVerdicts.has(id)) {
          existingVerdicts.set(id, entry.verdict);
        }
      }
    }
    for (const entry of loaded) {
      const state = judgeRun({
        name: entry.name,
        found: entry.found,
        verdicts: workspace[entry.mode.key] ?? {},
        workspaceFound: judged,
        existingVerdicts,
        write,
        log,
      });
      if (write) {
        workspace[entry.mode.key] = state.verdicts;
      } else if (state.added > 0) {
        failed = true;
      }
      if (state.lost > 0) {
        lostTruePositive = true;
      }
    }
  }
  if (broken) {
    log("The run cannot judge each workspace, so the verdict file stays as it is.");
    return 2;
  }
  if (write) {
    writeFileSync(verdictsPath, `${JSON.stringify(file, null, 2)}\n`);
    log(`wrote ${verdictsPath}`);
  }
  if (failed) {
    log(
      "Each new finding needs a verdict. Check it by hand, then add it to tests/corpus/verdicts.json.",
    );
  }
  if (lostTruePositive) {
    log(
      "A true positive is gone. Find the change that lost it. If the loss is correct, remove its entry from tests/corpus/verdicts.json by hand.",
    );
  }
  return failed || lostTruePositive ? 1 : 0;
};

/** The JSON of a file, or null with an error line when it does not parse. */
const readJson = (path, log) => {
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    log(`error: cannot read ${path}: ${error.message}`);
    return null;
  }
};

const parseArgs = (argv) => {
  const options = { write: false };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--verdicts") {
      options.verdictsPath = argv[(index += 1)];
    } else if (arg === "--results") {
      options.resultsDir = argv[(index += 1)];
    } else if (arg === "--write") {
      options.write = true;
    } else {
      return null;
    }
  }
  return options.verdictsPath && options.resultsDir ? options : null;
};

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
  const options = parseArgs(process.argv.slice(2));
  if (options === null) {
    console.error(USAGE);
    process.exit(2);
  }
  process.exit(run(options));
}
