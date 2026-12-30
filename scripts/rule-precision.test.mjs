import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { applyFinding } from "./rule-precision/edits.mjs";
import { buildsFor, compilerVerdict, readBuild, splitByBuild } from "./rule-precision/judge.mjs";
import {
  clopperPearson,
  floorErrors,
  futureErrors,
  keepTuning,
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
  assert.match(transitionErrors(before, ledgerOf(["b", 1, 1, 0]))[0], /must stay in the corpus/u);
  assert.equal(transitionErrors(before, { ...before, rows: [] }).length, 1);
});

test("a result cannot go or change without a record", () => {
  const before = ledgerOf(["a", 2, 1, 1], ["b", 1, 1, 0]);
  const errorsOf = (change) => {
    const after = structuredClone(before);
    change(after, after.rows[0]);
    return transitionErrors(before, after).join("\n");
  };
  assert.equal(
    errorsOf(() => {}),
    "",
  );
  const withoutA = (after, row) => {
    delete after.corpus.a;
    row.projects.shift();
    after.removed = [{ repo: before.corpus.a.repo, reason: "no lock file", date: "2026-12-31" }];
  };
  assert.match(errorsOf(withoutA), /a project with a result must stay in the corpus/u);
  assert.match(
    errorsOf((_, row) => row.projects.shift()),
    /the result is gone/u,
  );
  assert.match(
    errorsOf((after) => (after.corpus.a.commit = "c".repeat(40))),
    /commit must stay the same/u,
  );
  const more = (_, row) => (row.projects[0].findings = 200);
  assert.match(errorsOf(more), /another sample needs a later `reviewed_on`/u);
  const later = (after, row) => {
    more(after, row);
    row.reviewed_on = "2027-01-31";
  };
  assert.equal(errorsOf(later), "");
  const noise = (_, row) => (row.projects[0].verdicts[1].verdict = "real");
  assert.match(errorsOf(noise), /the verdict was `noise`, so it needs `was`/u);
  const corrected = (reason) => (_, row) =>
    Object.assign(row.projects[0].verdicts[1], { verdict: "real", was: "noise", reason });
  assert.match(
    errorsOf(corrected(before.rows[0].projects[0].verdicts[1].reason)),
    /needs a new `reason`/u,
  );
  assert.equal(errorsOf(corrected("the macro does not name it")), "");
  assert.match(
    errorsOf((_, row) => (row.projects[0].verdicts[0].place = "other")),
    /later `reviewed_on`/u,
  );
  assert.match(
    errorsOf((_, row) => (row.reviewed_on = "2026-01-31")),
    /went back/u,
  );
  assert.equal(futureErrors(before, "2026-12-30").length, 1);
});

test("a project leaves without a result, and its record stays", () => {
  const before = { ...ledgerOf(["a", 1, 1, 0]), rows: [] };
  const entry = { repo: before.corpus.a.repo, reason: "no lock file", date: "2026-12-31" };
  const after = { ...before, corpus: {}, removed: [entry] };
  assert.deepEqual(transitionErrors(before, after), []);
  assert.match(transitionErrors(before, { ...after, removed: [] })[0], /needs an entry/u);
  assert.match(transitionErrors(after, { ...after, removed: [] })[0], /the entry is gone/u);
});

test("a new measurement keeps the results of tuning projects", () => {
  const ledger = retire(ledgerOf(["a", 1, 1, 0], ["b", 1, 1, 0]), "a", {
    ref: REF,
    date: "2026-12-31",
  });
  const [old] = ledger.rows;
  const measured = { ...old, projects: old.projects.slice(1) };
  assert.deepEqual(keepTuning(measured, old, ledger.corpus), old);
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
  const dotted = '[dependencies]\na.workspace = true\na.features = ["x"]\nb = "1"\n';
  assert.equal(edit(dotted, "unused-dependency", "", 2), '[dependencies]\nb = "1"\n');
  const long = '[dependencies]\na.features = [\n  "x",\n]\na.version = "1"\nb = "1"\n';
  assert.equal(edit(long, "unused-dependency", "", 2), '[dependencies]\nb = "1"\n');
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
  assert.equal(edit("pub enum E { A, B }\n", "dead-public", "the variant `E::A`", 1, 14), null);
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
  const message = (level, code, text, file = "src/a.rs", column = 1) =>
    JSON.stringify({
      reason: "compiler-message",
      target: { src_path: "/p/src/lib.rs", kind: ["lib"] },
      message: {
        level,
        code: { code },
        message: text,
        spans: [{ is_primary: true, file_name: file, line_start: 3, column_start: column }],
      },
    });
  const dead = message("warning", "dead_code", "never used");
  const artifact = (name) =>
    JSON.stringify({ reason: "compiler-artifact", filenames: [`/t/${name}`] });
  const deadIn = (files, ...lines) =>
    readBuild(lines.join("\n"), "", 0, (output) => files[output] ?? []).dead;
  const files = { "/t/lib": ["src/a.rs"], "/t/test": ["src/a.rs"], "/t/bin": ["src/main.rs"] };
  const [lib, unit, bin] = ["lib", "test", "bin"].map(artifact);
  assert.deepEqual(deadIn(files, dead, lib, bin), new Set(["src/a.rs:3"]));
  assert.deepEqual(deadIn(files, dead, dead, lib, unit), new Set(["src/a.rs:3"]));
  assert.deepEqual(deadIn(files, dead, lib, unit), new Set());
  assert.deepEqual(deadIn({}, dead, lib), new Set());
  // Another target reaches the same file through a `#[path]` attribute.
  const shared = { "/t/lib": ["src/a.rs"], "/t/bin": ["b/../src/a.rs"] };
  const deadThere = message("warning", "dead_code", "never used", "b/../src/a.rs");
  assert.deepEqual(deadIn(shared, dead, lib, bin), new Set());
  assert.deepEqual(deadIn(shared, dead, deadThere, lib, bin), new Set(["src/a.rs:3"]));
  // Two items on one line, which the unit tests use.
  const second = message("warning", "dead_code", "never used", "src/a.rs", 20);
  assert.deepEqual(deadIn(files, dead, second, lib, unit), new Set());
  const failed = readBuild(message("error", "E0603", "`a` is private"), "", 101);
  assert.equal(failed.error, "E0603: `a` is private at src/a.rs:3");
});

test("an item is dead only when each build calls it dead", () => {
  const finding = { id: "f", rule: "dead-public", location: { path: "a.rs", line: 3 } };
  const resultOf = (...dead) =>
    compilerVerdict(finding, new Map([["f", null]]), { dead, signatures: new Map() }).compiler;
  assert.equal(resultOf(new Set(["a.rs:3"]), new Set(["a.rs:3"])), "real");
  assert.equal(resultOf(new Set(["a.rs:3"]), new Set()), "manual");
});
