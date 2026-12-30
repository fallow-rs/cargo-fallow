import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { applyFinding } from "./rule-precision/edits.mjs";
import { buildsFor, readBuild, splitByBuild } from "./rule-precision/judge.mjs";
import {
  clopperPearson,
  floorErrors,
  ledgerErrors,
  missingErrors,
  precision,
  renderSummary,
  retire,
  seededSample,
  transitionErrors,
} from "./rule-precision/ledger.mjs";
import { coverageErrors, defaultErrorRules } from "./rule-precision/rules.mjs";

const RULE = { rule: "unused-dependency", config: "" };
const REF = "https://github.com/fallow-rs/cargo-fallow/pull/1";

const verdictsOf = (real, noise) =>
  Array.from({ length: real + noise }, (_, index) =>
    index < real
      ? { id: `f${index}`, place: "Cargo.toml:1", verdict: "real", reason: "no use" }
      : {
          id: `f${index}`,
          place: "Cargo.toml:1",
          verdict: "noise",
          class: "macro",
          reason: "used",
        },
  );

/** A ledger with one rule. Each project is `[name, findings, real, noise]`. */
const ledgerOf = (...projects) => ({
  schema_version: 1,
  corpus: Object.fromEntries(
    projects.map(([name]) => [
      name,
      { repo: `owner/${name}`, commit: "a".repeat(40), role: "held_out", tuned_by: [] },
    ]),
  ),
  rows: [
    {
      ...RULE,
      version: "4.1.0",
      reviewed_on: "2026-12-31",
      sample_size: 30,
      projects: projects.map(([project, findings, real, noise]) => ({
        project,
        commit: "a".repeat(40),
        findings,
        verdicts: verdictsOf(real, noise),
      })),
    },
  ],
});

test("a sample depends only on the findings and the seed", () => {
  const findings = Array.from({ length: 100 }, (_, index) => ({ id: `id${index}` }));
  const sample = seededSample(findings, 30, "seed");
  assert.deepEqual(seededSample(findings.toReversed(), 30, "seed"), sample);
  assert.notDeepEqual(seededSample(findings, 30, "other"), sample);
  assert.equal(new Set(sample.map((finding) => finding.id)).size, 30);
});

test("the interval is the exact binomial interval", () => {
  const { low, high } = clopperPearson(8, 10, 0.05);
  assert.equal(low.toFixed(4), "0.4439");
  assert.equal(high.toFixed(4), "0.9748");
});

test("a project counts with its share of the findings", () => {
  const { rows } = ledgerOf(["large", 90, 30, 0], ["small", 10, 0, 10]);
  assert.equal(precision(rows[0].projects).estimate.toFixed(2), "0.90");
});

test("the floor needs 80 percent and 30 verdicts, or all findings", () => {
  const errors = (...projects) => {
    const ledger = ledgerOf(...projects);
    assert.deepEqual(ledgerErrors(ledger), []);
    return floorErrors(ledger, [RULE]);
  };
  assert.deepEqual(errors(["a", 30, 24, 6]), []);
  assert.match(errors(["a", 30, 23, 7])[0], /77% held-out precision, needs 80%/u);
  assert.deepEqual(errors(["a", 2, 2, 0]), []);
  assert.deepEqual(errors(["a", 0, 0, 0]), []);
  const ledger = ledgerOf(["a", 30, 30, 0]);
  ledger.rows[0].projects[0].verdicts[0].verdict = "unsure";
  assert.match(floorErrors(ledger, [RULE])[0], /29 judged held-out findings, needs 30/u);
  assert.match(
    floorErrors(retire(ledger, "a", { ref: REF, date: "2026-12-31" }), [RULE])[0] ?? "none",
    /none/u,
  );
  assert.deepEqual(floorErrors({ ...ledger, rows: [] }, [RULE]), [
    "unused-dependency: no measurement",
  ]);
});

test("a ledger with a missing or a double verdict is not valid", () => {
  const ledger = ledgerOf(["a", 30, 29, 0]);
  assert.match(ledgerErrors(ledger)[0], /29 verdicts, but the sample has 30 findings/u);
  const double = ledgerOf(["a", 2, 2, 0]);
  double.rows[0].projects[0].verdicts[1].id = "f0";
  assert.match(ledgerErrors(double)[0], /a finding has two verdicts/u);
  const other = ledgerOf(["a", 1, 1, 0]);
  other.corpus.a.commit = "b".repeat(40);
  assert.match(ledgerErrors(other)[0], /pins another commit/u);
});

test("a new held-out project needs a measurement, but does not stop a retirement", () => {
  const ledger = ledgerOf(["a", 1, 1, 0]);
  ledger.corpus.b = { ...ledger.corpus.a, repo: "x/b" };
  const retired = retire(ledger, "a", { ref: REF, date: "2026-12-31" });
  assert.deepEqual(ledgerErrors(retired), []);
  assert.deepEqual(missingErrors(retired), [
    "unused-dependency b: no measurement of this held-out project",
  ]);
});

test("a tuning project stays a tuning project", () => {
  const before = retire(ledgerOf(["a", 1, 1, 0]), "a", { ref: REF, date: "2026-12-31" });
  assert.deepEqual(ledgerErrors(before), []);
  assert.deepEqual(transitionErrors(before, before), []);
  assert.match(
    transitionErrors(before, ledgerOf(["a", 1, 1, 0]))[0],
    /must stay a tuning project/u,
  );
  assert.match(
    transitionErrors(before, ledgerOf(["b", 1, 1, 0]))[0],
    /must stay a tuning project/u,
  );
  assert.equal(transitionErrors(before, { ...before, rows: [] }).length, 1);
});

test("the summary shows the held-out precision and the causes of noise", () => {
  const text = renderSummary(ledgerOf(["a", 30, 24, 6]));
  assert.match(
    text,
    /\| `unused-dependency` \| 30 \| 30 \| 24 \| 6 \| 0 \| 80% \(61 to 92\) \| n\/a \|/u,
  );
  assert.match(text, /- `unused-dependency`: macro \(6\)/u);
});

test("each rule that is an error by default has a measurement or a reason", () => {
  const rules = defaultErrorRules(readFileSync("src/registry.rs", "utf8"));
  assert.deepEqual(coverageErrors(rules), []);
  assert.match(coverageErrors([...rules, "new-rule"])[0], /new-rule is an error by default/u);
});

const edit = (text, rule, message, line, column) =>
  applyFinding(text, {
    rule,
    message,
    check: /dependency/u.test(rule) ? "deps" : "visibility",
    location: { path: "x", line, column },
  });

test("the change of a dependency finding covers the whole entry", () => {
  const manifest = '[dependencies]\na = { version = "1", features = [\n  "x",\n] }\nb = "1"\n';
  assert.equal(edit(manifest, "unused-dependency", "", 2), '[dependencies]\nb = "1"\n');
  assert.equal(
    edit(manifest, "misplaced-dependency", "Move `b` to [dev-dependencies].", 5),
    '[dependencies]\na = { version = "1", features = [\n  "x",\n] }\n\n[dev-dependencies]\nb = "1"\n',
  );
  const table = '[dependencies.a]\nversion = "1"\n\n[features]\n';
  assert.equal(edit(table, "unused-dependency", "", 1), "[features]\n");
});

test("the change of a visibility finding edits one keyword", () => {
  const source = "pub struct A { pub(super) b: u8, pub c: u8 }\n";
  assert.equal(
    edit(source, "unnecessary-public", "Make it `pub(crate)`.", 1, 38),
    "pub struct A { pub(super) b: u8, pub(crate) c: u8 }\n",
  );
  assert.equal(
    edit(
      source,
      "unnecessary-restricted-visibility",
      "Put it there, or make the field private.",
      1,
      27,
    ),
    "pub struct A { b: u8, pub c: u8 }\n",
  );
  assert.equal(
    edit("pub use a::{B, C};\n", "unnecessary-public", "Make it `pub(crate)`.", 1, 13),
    null,
  );
});

test("a project can name files to make and packages to leave out", () => {
  const ledger = ledgerOf(["a", 30, 30, 0]);
  const errorsOf = (build) => {
    ledger.corpus.a.build = build;
    return ledgerErrors(ledger).map((error) => error.replace("corpus a: ", ""));
  };
  const valid = { create: ["target/a.wasm"], exclude: ["plugin"], rustflags: ["--cfg", "a"] };
  assert.deepEqual(errorsOf(valid), []);
  assert.deepEqual(errorsOf({ create: ["../a"] }), [
    "each path of `build.create` must stay inside the project",
  ]);
  assert.deepEqual(errorsOf({ exclude: "plugin" }), ["`build.exclude` must be a list of texts"]);
  assert.deepEqual(errorsOf({ run: ["make"] }), ["`build.run` is unknown"]);
  assert.ok(buildsFor(valid).every((build) => build.args.join(" ").endsWith("--exclude plugin")));
  assert.deepEqual(buildsFor(valid)[0].rustflags, ["--cfg", "a"]);
  assert.ok(buildsFor().every((build) => !build.args.includes("--exclude")));
});

test("the judge finds each change that does not compile", () => {
  const findings = Array.from({ length: 9 }, (_, index) => ({ id: index }));
  const failureOf = (part) => (part.some(({ id }) => id === 2 || id === 7) ? "E0603" : null);
  const failed = splitByBuild(findings, failureOf).filter((entry) => entry.error);
  assert.deepEqual(
    failed.map((entry) => entry.finding.id),
    [2, 7],
  );
});

test("the judge reads the dead code of each target and the first error", () => {
  const message = (level, code, text) =>
    JSON.stringify({
      reason: "compiler-message",
      target: { src_path: "/p/src/lib.rs", kind: ["lib"] },
      message: {
        level,
        code: { code },
        message: text,
        spans: [{ is_primary: true, file_name: "src/a.rs", line_start: 3 }],
      },
    });
  const passed = readBuild(message("warning", "dead_code", "never used"), "", 0);
  assert.deepEqual([...passed.dead.values()], [new Set(["src/a.rs:3"])]);
  const failed = readBuild(message("error", "E0603", "`a` is private"), "", 101);
  assert.equal(failed.error, "E0603: `a` is private at src/a.rs:3");
});
