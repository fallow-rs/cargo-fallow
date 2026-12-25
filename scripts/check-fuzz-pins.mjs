#!/usr/bin/env node

// Check that the fuzz crate uses the parser versions of the root crate. The
// fuzz target includes src/parse.rs, so another `ra_ap_*` version in fuzz/
// tests a parser that does not ship.

import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

/** The crates that release together with the parser. */
const PARSER_CRATE = /^ra[_-]ap[_-]/u;

/** Matches a parser crate name anywhere in a non-comment manifest line. */
const PARSER_CRATE_MENTION = /\b(ra[_-]ap[_-][\w-]+)/u;

/** A dependency table header such as `[dependencies]` or `[target.*.dependencies]`. */
const DEPENDENCIES_TABLE = /^(?:target\.[^[\]]+\.)?dependencies$/u;

/** A subtable header for one dependency, such as `[dependencies.ra_ap_syntax]`. */
const DEPENDENCY_SUBTABLE = /^(?:target\.[^[\]]+\.)?dependencies\.([\w-]+)$/u;

/** The version requirement of each parser crate in dependency tables of a manifest text. */
export const manifestPins = (text) => {
  const pins = new Map();
  let table = "";
  let subtableCrate = null;
  for (const rawLine of text.split(/\r?\n/u)) {
    const line = rawLine.trim();
    if (line === "" || line.startsWith("#")) {
      continue;
    }
    const header = /^\[([^\]]+)\]\s*(?:#.*)?$/u.exec(line);
    if (header !== null) {
      table = header[1].trim();
      const sub = DEPENDENCY_SUBTABLE.exec(table);
      subtableCrate = sub !== null && PARSER_CRATE.test(sub[1]) ? sub[1] : null;
      if (subtableCrate !== null && !pins.has(subtableCrate)) {
        pins.set(subtableCrate, null);
      }
      continue;
    }
    if (subtableCrate !== null) {
      const version = /^version\s*=\s*(?:"([^"]+)"|'([^']+)')/u.exec(line);
      if (version !== null) {
        pins.set(subtableCrate, version[1] ?? version[2]);
      }
      continue;
    }
    if (!DEPENDENCIES_TABLE.test(table)) {
      continue;
    }
    const dotted = /^([\w-]+)\.version\s*=\s*(?:"([^"]+)"|'([^']+)')/u.exec(line);
    if (dotted !== null && PARSER_CRATE.test(dotted[1])) {
      pins.set(dotted[1], dotted[2] ?? dotted[3]);
      continue;
    }
    const entry =
      /^([\w-]+)\s*=\s*(?:"([^"]+)"|'([^']+)'|\{.*\bversion\s*=\s*(?:"([^"]+)"|'([^']+)'))/u.exec(
        line,
      );
    if (entry !== null && PARSER_CRATE.test(entry[1])) {
      pins.set(entry[1], entry[2] ?? entry[3] ?? entry[4] ?? entry[5]);
      continue;
    }
    // Fail loudly when a dependency line names a parser crate in a TOML form
    // that the line parser does not read (for example a multi-line table).
    const beforeComment = line.replace(/#.*$/u, "");
    const mention = PARSER_CRATE_MENTION.exec(beforeComment);
    if (mention !== null && !pins.has(mention[1])) {
      pins.set(mention[1], null);
    }
  }
  return pins;
};

/** The locked versions of each parser crate in a lock file text. */
export const lockedVersions = (text) => {
  const versions = new Map();
  const pattern = /\[\[package\]\]\r?\nname = "([^"]+)"\r?\nversion = "([^"]+)"/gu;
  for (const [, name, version] of text.matchAll(pattern)) {
    if (PARSER_CRATE.test(name)) {
      versions.set(name, (versions.get(name) ?? new Set()).add(version));
    }
  }
  return versions;
};

/** The differences between the fuzz crate and the root crate, as messages. */
export const pinProblems = ({ rootManifest, fuzzManifest, rootLock, fuzzLock }) => {
  const problems = [];
  const rootPins = manifestPins(rootManifest);
  const fuzzPins = manifestPins(fuzzManifest);
  if (fuzzPins.size === 0) {
    problems.push("fuzz/Cargo.toml names no `ra_ap_*` crate");
  }
  for (const [name, pin] of fuzzPins) {
    if (pin === null) {
      problems.push(`fuzz/Cargo.toml: cannot read the version requirement of ${name}`);
      continue;
    }
    const rootPin = rootPins.get(name);
    if (rootPin !== pin) {
      problems.push(
        `fuzz/Cargo.toml: ${name} is "${pin}", but the root Cargo.toml has ${rootPin === undefined ? "no such dependency" : `"${rootPin}"`}`,
      );
    }
  }
  const rootLocked = lockedVersions(rootLock);
  const fuzzLocked = lockedVersions(fuzzLock);
  if (fuzzLocked.size === 0) {
    problems.push("fuzz/Cargo.lock names no `ra_ap_*` crate");
  }
  for (const [name, versions] of fuzzLocked) {
    for (const version of versions) {
      if (!rootLocked.get(name)?.has(version)) {
        const known = [...(rootLocked.get(name) ?? [])].join(", ") || "no version";
        problems.push(
          `fuzz/Cargo.lock: ${name} ${version} is not in the root Cargo.lock (${known})`,
        );
      }
    }
  }
  return problems;
};

/** Reads the four files below `root` and returns the problems. */
export const repositoryProblems = (root) => {
  const read = (path) => readFileSync(join(root, path), "utf8");
  return pinProblems({
    rootManifest: read("Cargo.toml"),
    fuzzManifest: read("fuzz/Cargo.toml"),
    rootLock: read("Cargo.lock"),
    fuzzLock: read("fuzz/Cargo.lock"),
  });
};

const main = () => {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const problems = repositoryProblems(root);
  for (const problem of problems) {
    console.error(`check-fuzz-pins: ${problem}`);
  }
  if (problems.length > 0) {
    console.error(
      "Set the versions of the root Cargo.toml in fuzz/Cargo.toml, then update fuzz/Cargo.lock.",
    );
    return 1;
  }
  console.log("check-fuzz-pins: the fuzz crate uses the parser versions of the root crate.");
  return 0;
};

const invokedPath =
  process.argv[1] === undefined ? null : pathToFileURL(resolve(process.argv[1])).href;
if (invokedPath === import.meta.url) {
  process.exitCode = main();
}
