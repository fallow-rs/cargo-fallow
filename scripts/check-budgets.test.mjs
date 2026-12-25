import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  CLOSURES,
  closureProblem,
  crateCount,
  firstDifference,
  main,
  sizeProblem,
} from "./check-budgets.mjs";

const BUDGETS_PATH = fileURLToPath(new URL("./budgets.json", import.meta.url));
const BUDGETS = JSON.parse(readFileSync(BUDGETS_PATH, "utf8"));

const makeIo = () => {
  const out = [];
  const err = [];
  return {
    out,
    err,
    io: {
      stdout: (line) => out.push(line),
      stderr: (line) => err.push(line),
    },
  };
};

const withTempDir = (fn) => {
  const dir = mkdtempSync(join(tmpdir(), "check-budgets-test-"));
  try {
    return fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
};

const writeExecutable = (dir, name, body) => {
  const file = join(dir, name);
  writeFileSync(file, `#!/bin/sh\n${body}\n`, "utf8");
  chmodSync(file, 0o755);
  return file;
};

test("crateCount counts each crate name and version one time", () => {
  const sample = [
    "cargo-fallow v0.1.0 (/repo)",
    "serde v1.0.219",
    "serde v1.0.219 (*)",
    "hashbrown v0.14.5",
    "hashbrown v0.15.5",
    "hashbrown v0.15.5 (*)",
    "",
  ].join("\n");
  assert.equal(crateCount(sample), 4);
});

test("closureProblem reports equal, over, under and missing budgets", () => {
  assert.equal(closureProblem("default", 93, 93), null);
  assert.match(closureProblem("default", 94, 93), /has 94 crates, and the budget is 93\. Remove/u);
  assert.match(
    closureProblem("default", 92, 93),
    /Lower the budget in scripts\/budgets\.json to 92/u,
  );
  assert.match(closureProblem("default", 93, undefined), /has no budget for the closure/u);
});

test("sizeProblem reports equal, smaller, over and missing budgets", () => {
  assert.equal(sizeProblem("demo", 100, 100), null);
  assert.equal(sizeProblem("demo", 80, 100), null);
  assert.match(sizeProblem("demo", 101, 100), /has 101 bytes, and the budget is 100/u);
  assert.match(sizeProblem("demo", 100, undefined), /has no size budget for `demo`/u);
});

test("firstDifference returns null when equal and the first differing line otherwise", () => {
  assert.equal(firstDifference("a\nb\n", "a\nb\n"), null);
  assert.deepEqual(firstDifference("a\nb\n", "a\nc\n"), {
    line: 2,
    first: "b",
    second: "c",
  });
  assert.deepEqual(firstDifference("a", "a\nb"), {
    line: 2,
    first: "",
    second: "b",
  });
  assert.deepEqual(firstDifference("a", "a\n"), {
    line: 2,
    first: "",
    second: "",
  });
});

test("budgets.json has valid integer budgets for every closure and binary", () => {
  for (const name of Object.keys(CLOSURES)) {
    const value = BUDGETS.dependency_crates?.[name];
    assert.equal(Number.isInteger(value), true, `dependency_crates.${name} must be an integer`);
    assert.ok(value > 0, `dependency_crates.${name} must be positive`);
  }
  assert.ok(
    BUDGETS.dependency_crates.default < BUDGETS.dependency_crates.precise,
    "default closure budget must be smaller than precise closure budget",
  );
  const binaryEntries = Object.entries(BUDGETS.binary_max_bytes ?? {});
  assert.ok(binaryEntries.length > 0, "binary_max_bytes must not be empty");
  for (const [key, value] of binaryEntries) {
    assert.equal(Number.isInteger(value), true, `binary_max_bytes.${key} must be an integer`);
    assert.ok(value > 0, `binary_max_bytes.${key} must be positive`);
  }
});

test("binary-size via main checks at-budget, over-budget and missing keys", () => {
  withTempDir((dir) => {
    const binary = join(dir, "tool");
    writeFileSync(binary, Buffer.alloc(100));
    const budgetsFile = join(dir, "budgets.json");
    writeFileSync(
      budgetsFile,
      JSON.stringify({
        dependency_crates: { default: 1, precise: 2 },
        binary_max_bytes: { exact: 100, tight: 99 },
      }),
      "utf8",
    );

    const ok = makeIo();
    assert.equal(
      main(["binary-size", "--binary", binary, "--key", "exact", "--budgets", budgetsFile], ok.io),
      0,
    );
    assert.equal(ok.err.length, 0);

    const over = makeIo();
    assert.equal(
      main(
        ["binary-size", "--binary", binary, "--key", "tight", "--budgets", budgetsFile],
        over.io,
      ),
      1,
    );
    assert.match(over.err.join("\n"), /has 100 bytes, and the budget is 99/u);

    const missing = makeIo();
    assert.equal(
      main(
        ["binary-size", "--binary", binary, "--key", "unknown", "--budgets", budgetsFile],
        missing.io,
      ),
      1,
    );
    assert.match(missing.err.join("\n"), /has no size budget for `unknown`/u);
  });
});

test(
  "equal-runs via main passes on equal output and fails when output differs",
  { skip: process.platform === "win32" },
  () => {
    withTempDir((dir) => {
      const sameBin = writeExecutable(dir, "same.sh", 'printf "line1\\nline2\\n"');
      const ok = makeIo();
      assert.equal(main(["equal-runs", "--binary", sameBin], ok.io), 0);

      const marker = join(dir, "ran");
      const diffBin = writeExecutable(
        dir,
        "diff.sh",
        `if [ -f "${marker}" ]; then printf "line1\\nsecond\\n"; else touch "${marker}"; printf "line1\\nfirst\\n"; fi`,
      );
      const diff = makeIo();
      assert.equal(main(["equal-runs", "--binary", diffBin], diff.io), 1);
      assert.match(diff.err.join("\n"), /differ at line 2/u);
    });
  },
);

test(
  "equal-runs via main fails when the two runs return different exit codes",
  { skip: process.platform === "win32" },
  () => {
    withTempDir((dir) => {
      const marker = join(dir, "ran");
      const bin = writeExecutable(
        dir,
        "exit-diff.sh",
        `printf "same\\n"; if [ -f "${marker}" ]; then exit 1; else touch "${marker}"; exit 0; fi`,
      );
      const res = makeIo();
      assert.equal(main(["equal-runs", "--binary", bin], res.io), 1);
      const errText = res.err.join("\n");
      assert.match(errText, /exit code 0/u);
      assert.match(errText, /exit code 1/u);
    });
  },
);

test(
  "equal-runs via main throws when the binary exits with 2",
  { skip: process.platform === "win32" },
  () => {
    withTempDir((dir) => {
      const bin = writeExecutable(dir, "fail2.sh", 'echo "bad input" >&2; exit 2');
      const res = makeIo();
      assert.throws(() => main(["equal-runs", "--binary", bin], res.io), /exited with 2/u);
    });
  },
);

test("unknown command or missing required options prints usage and exits 2", () => {
  const unknown = makeIo();
  assert.equal(main(["closures"], unknown.io), 2);
  assert.match(unknown.err.join("\n"), /Usage:/u);

  const missingArgs = makeIo();
  assert.equal(main(["binary-size"], missingArgs.io), 2);
  assert.match(missingArgs.err.join("\n"), /Usage:/u);
});
