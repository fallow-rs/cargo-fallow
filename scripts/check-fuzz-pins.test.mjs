import assert from "node:assert/strict";
import { dirname, resolve } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  lockedVersions,
  manifestPins,
  pinProblems,
  repositoryProblems,
} from "./check-fuzz-pins.mjs";

const manifest = (version) =>
  [
    "[package]",
    'name = "demo"',
    "",
    "[dependencies]",
    'libfuzzer-sys = "0.4"',
    `ra_ap_parser = "=${version}"`,
    `ra_ap_syntax = { version = "=${version}", optional = true }`,
    "",
    "[dev-dependencies]",
    'ra_ap_hir = "=9.9.9"',
    "",
  ].join("\n");

const lock = (version) =>
  [
    "version = 4",
    "",
    "[[package]]",
    'name = "ra_ap_parser"',
    `version = "${version}"`,
    "",
    "[[package]]",
    'name = "serde"',
    'version = "1.0.0"',
    "",
  ].join("\n");

const inputs = (root, fuzz, rootLocked = root, fuzzLocked = fuzz) => ({
  rootManifest: manifest(root),
  fuzzManifest: manifest(fuzz),
  rootLock: lock(rootLocked),
  fuzzLock: lock(fuzzLocked),
});

test("manifestPins reads the parser crates of the dependencies table only", () => {
  assert.deepEqual(
    [...manifestPins(manifest("0.0.1"))],
    [
      ["ra_ap_parser", "=0.0.1"],
      ["ra_ap_syntax", "=0.0.1"],
    ],
  );
});

test("lockedVersions reads the parser crates only", () => {
  assert.deepEqual([...lockedVersions(lock("0.0.1")).keys()], ["ra_ap_parser"]);
});

test("equal pins and equal locked versions give no problem", () => {
  assert.deepEqual(pinProblems(inputs("0.0.1", "0.0.1")), []);
});

test("a different requirement in the fuzz manifest is a problem", () => {
  const problems = pinProblems(inputs("0.0.1", "0.0.2", "0.0.1", "0.0.1"));
  assert.equal(problems.length, 2, problems.join("\n"));
  assert.ok(problems[0].includes('ra_ap_parser is "=0.0.2", but the root Cargo.toml has "=0.0.1"'));
});

test("a different locked version in the fuzz lock file is a problem", () => {
  const problems = pinProblems(inputs("0.0.1", "0.0.1", "0.0.1", "0.0.2"));
  assert.deepEqual(problems, [
    "fuzz/Cargo.lock: ra_ap_parser 0.0.2 is not in the root Cargo.lock (0.0.1)",
  ]);
});

test("a fuzz manifest or a fuzz lock file without a parser crate is a problem", () => {
  const equal = inputs("0.0.1", "0.0.1");
  assert.deepEqual(pinProblems({ ...equal, fuzzManifest: "[dependencies]\n" }), [
    "fuzz/Cargo.toml names no `ra_ap_*` crate",
  ]);
  assert.deepEqual(pinProblems({ ...equal, fuzzLock: "version = 4\n" }), [
    "fuzz/Cargo.lock names no `ra_ap_*` crate",
  ]);
});

test("manifestPins reads single-quoted pins, subtables, dotted keys and header comments", () => {
  const toml = [
    "[dependencies] # parser",
    "  ra_ap_parser = '=0.0.2'",
    "ra_ap_syntax.version = '=0.0.2'",
    "",
    "[dependencies.ra_ap_stdx]",
    'version = "=0.0.2"',
    "",
    "[dev-dependencies] # ignored",
    'ra_ap_hir = "=9.9.9"',
  ].join("\r\n");
  assert.deepEqual(
    [...manifestPins(toml)],
    [
      ["ra_ap_parser", "=0.0.2"],
      ["ra_ap_syntax", "=0.0.2"],
      ["ra_ap_stdx", "=0.0.2"],
    ],
  );
});

test("an unreadable parser dependency form in the fuzz manifest fails", () => {
  const equal = inputs("0.0.1", "0.0.1");
  const fuzzManifest = ["[dependencies]", "ra_ap_parser = {", '  version = "=0.0.2"', "}"].join(
    "\n",
  );
  assert.deepEqual(pinProblems({ ...equal, fuzzManifest }), [
    "fuzz/Cargo.toml: cannot read the version requirement of ra_ap_parser",
  ]);
});

test("the fuzz crate of this repository uses the parser versions of the root crate", () => {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  assert.deepEqual(repositoryProblems(root), []);
});
