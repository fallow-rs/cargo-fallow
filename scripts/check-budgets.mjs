#!/usr/bin/env node

// Check the dependency closure, the binary size and the output equality of two
// runs against scripts/budgets.json.

import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { runCliMain } from "./cli-main.mjs";

export const CLOSURES = Object.freeze({
  default: Object.freeze([]),
  precise: Object.freeze(["--features", "precise"]),
});

const TREE_ARGS = Object.freeze([
  "tree",
  "--color",
  "never",
  "--locked",
  "--target",
  "all",
  "-e",
  "normal",
  "--prefix",
  "none",
]);

const CHECK_ARGS = Object.freeze(["fallow", "check", "--quiet", "--locked", "--format", "json"]);

const MAX_OUTPUT_BYTES = 256 * 1024 * 1024;
const DEFAULT_BUDGETS = fileURLToPath(new URL("./budgets.json", import.meta.url));

const USAGE = `Usage:
  node scripts/check-budgets.mjs closure [--budgets <file>]
  node scripts/check-budgets.mjs binary-size --binary <path> --key <key> [--budgets <file>]
  node scripts/check-budgets.mjs equal-runs --binary <path> [--budgets <file>]`;

/** Counts each unique crate name and version pair in `cargo tree --prefix none` output. */
export const crateCount = (treeOutput) => {
  const seen = new Set();
  for (const rawLine of treeOutput.split(/\r?\n/u)) {
    const line = rawLine.trim();
    if (line === "") {
      continue;
    }
    const parts = line.split(/\s+/u);
    if (parts.length >= 2) {
      seen.add(`${parts[0]} ${parts[1]}`);
    }
  }
  return seen.size;
};

/** Returns a problem message when the closure crate count differs from its budget, or null. */
export const closureProblem = (name, actual, budget) => {
  if (budget === undefined) {
    return `scripts/budgets.json has no budget for the closure \`${name}\`.`;
  }
  if (actual === budget) {
    return null;
  }
  if (actual > budget) {
    return `Closure \`${name}\` has ${actual} crates, and the budget is ${budget}. Remove the extra dependency or update scripts/budgets.json.`;
  }
  return `Closure \`${name}\` has ${actual} crates, and the budget is ${budget}. Lower the budget in scripts/budgets.json to ${actual}.`;
};

/** Returns a problem message when the binary size exceeds its budget, or null. */
export const sizeProblem = (key, actual, budget) => {
  if (budget === undefined) {
    return `scripts/budgets.json has no size budget for \`${key}\`.`;
  }
  if (actual <= budget) {
    return null;
  }
  return `Binary \`${key}\` has ${actual} bytes, and the budget is ${budget}.`;
};

/** Returns the 1-based line and contents of the first difference, or null when equal. */
export const firstDifference = (first, second) => {
  if (first === second) {
    return null;
  }
  const firstLines = first.split("\n");
  const secondLines = second.split("\n");
  const limit = Math.max(firstLines.length, secondLines.length);
  for (let index = 0; index < limit; index += 1) {
    const left = firstLines[index];
    const right = secondLines[index];
    if (left !== right) {
      return { line: index + 1, first: left ?? "", second: right ?? "" };
    }
  }
  return null;
};

const parseArgs = (argv) => {
  if (argv.length === 0) {
    return null;
  }
  const [command, ...rest] = argv;
  if (command !== "closure" && command !== "binary-size" && command !== "equal-runs") {
    return null;
  }
  const options = {
    budgets: DEFAULT_BUDGETS,
    binary: undefined,
    key: undefined,
  };
  for (let index = 0; index < rest.length; index += 1) {
    const flag = rest[index];
    const value = rest[index + 1];
    if (value === undefined) {
      return null;
    }
    if (flag === "--budgets") {
      options.budgets = value;
      index += 1;
    } else if (flag === "--binary") {
      options.binary = value;
      index += 1;
    } else if (flag === "--key") {
      options.key = value;
      index += 1;
    } else {
      return null;
    }
  }
  if (command === "binary-size" && (options.binary === undefined || options.key === undefined)) {
    return null;
  }
  if (command === "equal-runs" && options.binary === undefined) {
    return null;
  }
  if (command === "closure" && (options.binary !== undefined || options.key !== undefined)) {
    return null;
  }
  if (command === "equal-runs" && options.key !== undefined) {
    return null;
  }
  return { command, options };
};

const readBudgets = (path) => JSON.parse(readFileSync(path, "utf8"));

const runClosure = (budgetsPath, io) => {
  const budgets = readBudgets(budgetsPath);
  const expected = budgets.dependency_crates ?? {};
  let failed = false;
  for (const [name, featureArgs] of Object.entries(CLOSURES)) {
    const output = execFileSync("cargo", [...TREE_ARGS, ...featureArgs], {
      encoding: "utf8",
      maxBuffer: MAX_OUTPUT_BYTES,
      stdio: ["ignore", "pipe", "inherit"],
    });
    const actual = crateCount(output);
    const problem = closureProblem(name, actual, expected[name]);
    if (problem !== null) {
      io.stderr(`check-budgets: ${problem}`);
      failed = true;
    } else {
      io.stdout(
        `check-budgets: closure \`${name}\` has ${actual} crates (budget ${expected[name]}).`,
      );
    }
  }
  return failed ? 1 : 0;
};

const runBinarySize = (binary, key, budgetsPath, io) => {
  const budgets = readBudgets(budgetsPath);
  const expected = budgets.binary_max_bytes ?? {};
  const actual = statSync(binary).size;
  const problem = sizeProblem(key, actual, expected[key]);
  if (problem !== null) {
    io.stderr(`check-budgets: ${problem}`);
    return 1;
  }
  io.stdout(`check-budgets: binary \`${key}\` has ${actual} bytes (budget ${expected[key]}).`);
  return 0;
};

const checkRun = (binary) => {
  const result = spawnSync(binary, CHECK_ARGS, {
    encoding: "utf8",
    maxBuffer: MAX_OUTPUT_BYTES,
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (result.error !== undefined) {
    throw result.error;
  }
  if (result.signal !== null) {
    throw new Error(`${binary} exited on signal ${result.signal}`);
  }
  if (result.status !== 0 && result.status !== 1) {
    const detail = (result.stderr ?? "").trim();
    throw new Error(
      detail === ""
        ? `${binary} exited with ${result.status}`
        : `${binary} exited with ${result.status}: ${detail}`,
    );
  }
  return { status: result.status, stdout: result.stdout };
};

const runEqualRuns = (binary, io) => {
  const first = checkRun(binary);
  const second = checkRun(binary);
  if (first.status !== second.status) {
    io.stderr(
      `check-budgets: two runs exited with different codes (exit code ${first.status} vs exit code ${second.status}).`,
    );
    return 1;
  }
  const diff = firstDifference(first.stdout, second.stdout);
  if (diff !== null) {
    io.stderr(
      `check-budgets: two runs differ at line ${diff.line}.\n  first:  ${diff.first}\n  second: ${diff.second}`,
    );
    return 1;
  }
  io.stdout(
    `check-budgets: two runs of \`${binary}\` produced equal output (exit code ${first.status}).`,
  );
  return 0;
};

const DEFAULT_IO = {
  stdout: (line) => console.log(line),
  stderr: (line) => console.error(line),
};

export const main = (argv = process.argv.slice(2), io = DEFAULT_IO) => {
  const parsed = parseArgs(argv);
  if (parsed === null) {
    io.stderr(USAGE);
    return 2;
  }
  if (parsed.command === "closure") {
    return runClosure(parsed.options.budgets, io);
  }
  if (parsed.command === "binary-size") {
    return runBinarySize(parsed.options.binary, parsed.options.key, parsed.options.budgets, io);
  }
  return runEqualRuns(parsed.options.binary, io);
};

const invokedPath =
  process.argv[1] === undefined ? null : pathToFileURL(resolve(process.argv[1])).href;
if (invokedPath === import.meta.url) {
  runCliMain(() => main());
}
