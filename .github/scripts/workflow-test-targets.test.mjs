// Policy tests for workflow and nextest test filters. Rust test harnesses exit
// 0 with 0 tests when a filter matches nothing, so a rename or cleanup must not
// silently drop a workflow-selected test or an exclusive nextest override.

import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import test from "node:test";

const ROOT = fileURLToPath(new URL("../../", import.meta.url));
const read = (relativePath) => readFileSync(join(ROOT, relativePath), "utf8");

/** Lists all `.rs` files recursively under `dir`. */
const listRustFiles = (dir) => {
  if (!existsSync(dir)) {
    return [];
  }
  const files = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...listRustFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      files.push(full);
    }
  }
  return files;
};

/**
 * Replaces Rust comments, string literals, raw string literals, and char
 * literals with spaces so inline fixture code cannot mimic real `mod` or
 * `#[test] fn` declarations.
 */
const stripRustLiteralsAndComments = (source) => {
  const out = [];
  let i = 0;
  const n = source.length;
  const isIdentChar = (ch) => /[A-Za-z0-9_]/u.test(ch);

  while (i < n) {
    const ch = source[i];
    const next = source[i + 1];

    // Line comment
    if (ch === "/" && next === "/") {
      while (i < n && source[i] !== "\n") {
        i += 1;
      }
      continue;
    }

    // Nested block comment
    if (ch === "/" && next === "*") {
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (source[i] === "/" && source[i + 1] === "*") {
          depth += 1;
          i += 2;
        } else if (source[i] === "*" && source[i + 1] === "/") {
          depth -= 1;
          i += 2;
        } else {
          if (source[i] === "\n") {
            out.push("\n");
          }
          i += 1;
        }
      }
      out.push(" ");
      continue;
    }

    // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
    const prev = i > 0 ? source[i - 1] : "";
    const startsRawPrefix =
      !isIdentChar(prev) && (ch === "r" || ((ch === "b" || ch === "c") && next === "r"));
    if (startsRawPrefix) {
      let j = ch === "r" ? i + 1 : i + 2;
      let hashes = 0;
      while (j < n && source[j] === "#") {
        hashes += 1;
        j += 1;
      }
      if (j < n && source[j] === '"') {
        j += 1;
        while (j < n) {
          if (source[j] === '"') {
            let k = j + 1;
            let matched = 0;
            while (matched < hashes && k < n && source[k] === "#") {
              matched += 1;
              k += 1;
            }
            if (matched === hashes) {
              j = k;
              break;
            }
          }
          if (source[j] === "\n") {
            out.push("\n");
          }
          j += 1;
        }
        out.push(" ");
        i = j;
        continue;
      }
    }

    // Regular, byte, or C string literal
    if (ch === '"' || ((ch === "b" || ch === "c") && next === '"' && !isIdentChar(prev))) {
      i += ch === '"' ? 1 : 2;
      while (i < n && source[i] !== '"') {
        if (source[i] === "\\") {
          i += 2;
          continue;
        }
        if (source[i] === "\n") {
          out.push("\n");
        }
        i += 1;
      }
      if (i < n) {
        i += 1;
      }
      out.push(" ");
      continue;
    }

    // Character or byte-character literal (skip lifetimes such as `'a` or `'static`)
    if (ch === "'" || (ch === "b" && next === "'" && !isIdentChar(prev))) {
      const start = ch === "'" ? i : i + 1;
      let end = -1;
      if (source[start + 1] === "\\") {
        let j = start + 2;
        while (j < n && j < start + 12 && source[j] !== "'" && source[j] !== "\n") {
          j += 1;
        }
        if (j < n && source[j] === "'") {
          end = j + 1;
        }
      } else if (start + 2 < n && source[start + 2] === "'" && source[start + 1] !== "\n") {
        end = start + 3;
      }
      if (end !== -1) {
        out.push(" ");
        i = end;
        continue;
      }
    }

    out.push(ch);
    i += 1;
  }
  return out.join("");
};

/** Computes the Rust module path segments of a file under `src/`. */
const fileModuleSegments = (srcRoot, filePath) => {
  const rel = relative(srcRoot, filePath).split(sep).join("/");
  const withoutExt = rel.slice(0, -3);
  const parts = withoutExt.split("/");
  if (parts.length === 1 && (parts[0] === "lib" || parts[0] === "main")) {
    return [];
  }
  if (parts.at(-1) === "mod") {
    return parts.slice(0, -1);
  }
  return parts;
};

/**
 * Extracts fully qualified `#[test]` function IDs from one Rust file, tracking
 * inline `mod name { ... }` blocks by brace depth.
 */
const extractTestIds = (source, baseSegments) => {
  const clean = stripRustLiteralsAndComments(source);
  const ids = [];
  const modStack = [];
  let braceDepth = 0;
  let pendingTestAttr = false;
  let pendingModName = null;

  const tokenPattern = /#\[[^\]]*\]|\bmod\s+([A-Za-z_]\w*)\b|\bfn\s+([A-Za-z_]\w*)\s*\(|\{|\}|;/gu;
  for (const match of clean.matchAll(tokenPattern)) {
    const token = match[0];
    if (token.startsWith("#[")) {
      if (/^#\[\s*(?:core::prelude::\w+::|std::prelude::\w+::)?test\s*\]$/u.test(token)) {
        pendingTestAttr = true;
      }
      continue;
    }
    if (match[1]) {
      pendingModName = match[1];
      pendingTestAttr = false;
      continue;
    }
    if (match[2]) {
      if (pendingTestAttr) {
        const prefix = [...baseSegments, ...modStack.map((entry) => entry.name)];
        ids.push([...prefix, match[2]].join("::"));
        pendingTestAttr = false;
      }
      pendingModName = null;
      continue;
    }
    if (token === "{") {
      braceDepth += 1;
      if (pendingModName !== null) {
        modStack.push({ name: pendingModName, depth: braceDepth });
        pendingModName = null;
      }
      pendingTestAttr = false;
      continue;
    }
    if (token === "}") {
      while (modStack.length > 0 && modStack.at(-1).depth === braceDepth) {
        modStack.pop();
      }
      braceDepth = Math.max(0, braceDepth - 1);
      pendingModName = null;
      pendingTestAttr = false;
      continue;
    }
    if (token === ";") {
      pendingModName = null;
      pendingTestAttr = false;
    }
  }
  return ids;
};

/** Builds the inventory of real lib and integration `#[test]` IDs. */
const loadRustInventory = () => {
  const srcRoot = join(ROOT, "src");
  const testsRoot = join(ROOT, "tests");
  const fixturesRoot = `${join(testsRoot, "fixtures")}${sep}`;
  const libTestIds = listRustFiles(srcRoot).flatMap((file) =>
    extractTestIds(readFileSync(file, "utf8"), fileModuleSegments(srcRoot, file)),
  );
  const testIdsByBinary = new Map();
  for (const file of listRustFiles(testsRoot)) {
    if (file.startsWith(fixturesRoot)) {
      continue;
    }
    const bin = basename(file, ".rs");
    testIdsByBinary.set(bin, extractTestIds(readFileSync(file, "utf8"), []));
  }
  return {
    libTestIds,
    testIdsByBinary,
    allTestIds: [...libTestIds, ...[...testIdsByBinary.values()].flat()],
  };
};

/** Extracts all YAML `run:` script bodies (inline and multiline block scalars). */
const extractWorkflowRunScripts = (yaml) => {
  const lines = yaml.split(/\r?\n/u);
  const scripts = [];
  for (let i = 0; i < lines.length; i += 1) {
    const match = /^(\s*)(?:-\s+)?run:\s*(.*)$/u.exec(lines[i]);
    if (!match) {
      continue;
    }
    const baseIndent = match[1].length + (lines[i].trimStart().startsWith("-") ? 2 : 0);
    const rest = match[2].trim();
    if (/^[|>][+-]?\d*$/u.test(rest)) {
      const block = [];
      let blockIndent = null;
      for (let j = i + 1; j < lines.length; j += 1) {
        const line = lines[j];
        if (line.trim() === "") {
          block.push("");
          continue;
        }
        const indent = line.length - line.trimStart().length;
        if (indent <= baseIndent) {
          break;
        }
        if (blockIndent === null) {
          blockIndent = indent;
        }
        block.push(line.slice(Math.min(blockIndent, indent)));
        i = j;
      }
      scripts.push(block.join("\n"));
    } else if (rest !== "") {
      scripts.push(rest);
    }
  }
  return scripts;
};

/** Splits a shell script into simple commands after joining `\` continuations. */
const splitShellCommands = (script) => {
  const joined = script.replace(/\\\r?\n/gu, " ");
  const commands = [];
  let current = "";
  let quote = null;
  for (let i = 0; i < joined.length; i += 1) {
    const ch = joined[i];
    if (quote !== null) {
      current += ch;
      if (ch === quote && joined[i - 1] !== "\\") {
        quote = null;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === "#") {
      while (i < joined.length && joined[i] !== "\n") {
        i += 1;
      }
      continue;
    }
    if (ch === "\n" || ch === ";") {
      if (current.trim() !== "") {
        commands.push(current.trim());
      }
      current = "";
      continue;
    }
    if ((ch === "&" && joined[i + 1] === "&") || (ch === "|" && joined[i + 1] === "|")) {
      if (current.trim() !== "") {
        commands.push(current.trim());
      }
      current = "";
      i += 1;
      continue;
    }
    current += ch;
  }
  if (current.trim() !== "") {
    commands.push(current.trim());
  }
  return commands;
};

/** Tokenizes one shell command, unquoting single- and double-quoted tokens. */
const shellTokens = (command) => {
  const tokens = [];
  let current = "";
  let quote = null;
  let inToken = false;
  for (let i = 0; i < command.length; i += 1) {
    const ch = command[i];
    if (quote !== null) {
      if (ch === quote) {
        quote = null;
      } else if (quote === '"' && ch === "\\" && i + 1 < command.length) {
        i += 1;
        current += command[i];
      } else {
        current += ch;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      inToken = true;
      continue;
    }
    if (/\s/u.test(ch)) {
      if (inToken) {
        tokens.push(current);
        current = "";
        inToken = false;
      }
      continue;
    }
    current += ch;
    inToken = true;
  }
  if (inToken) {
    tokens.push(current);
  }
  return tokens;
};

const CARGO_TEST_VALUE_FLAGS = new Set([
  "-p",
  "--package",
  "--profile",
  "--test",
  "--bin",
  "--bench",
  "--example",
  "--features",
  "-F",
  "--target",
  "--target-dir",
  "--manifest-path",
  "-j",
  "--jobs",
  "--color",
  "--message-format",
  "--config",
  "-Z",
]);

const LIBTEST_VALUE_FLAGS = new Set([
  "--test-threads",
  "--format",
  "--color",
  "--skip",
  "--logfile",
  "--report-time",
  "-Z",
]);

/** Parses a `cargo test` command into its target scope, `--exact` flag, and test filters. */
const parseCargoTestCommand = (tokens) => {
  const idx = tokens.indexOf("cargo");
  if (idx === -1) {
    return null;
  }
  let pos = idx + 1;
  if (tokens[pos]?.startsWith("+")) {
    pos += 1;
  }
  if (tokens[pos] !== "test") {
    return null;
  }
  pos += 1;
  let doc = false;
  let lib = false;
  let testTarget = null;
  let exact = false;
  const filters = [];
  let afterSeparator = false;

  for (let i = pos; i < tokens.length; i += 1) {
    const token = tokens[i];
    if (!afterSeparator) {
      if (token === "--") {
        afterSeparator = true;
        continue;
      }
      if (token === "--doc") {
        doc = true;
        continue;
      }
      if (token === "--lib") {
        lib = true;
        continue;
      }
      if (token === "--test" && i + 1 < tokens.length) {
        testTarget = tokens[i + 1];
        i += 1;
        continue;
      }
      if (token.startsWith("--test=")) {
        testTarget = token.slice("--test=".length);
        continue;
      }
      if (CARGO_TEST_VALUE_FLAGS.has(token)) {
        i += 1;
        continue;
      }
      if (token.startsWith("-")) {
        continue;
      }
      filters.push(token);
    } else {
      if (token === "--exact") {
        exact = true;
        continue;
      }
      if (LIBTEST_VALUE_FLAGS.has(token)) {
        i += 1;
        continue;
      }
      if (token.startsWith("-")) {
        continue;
      }
      filters.push(token);
    }
  }
  return { doc, lib, testTarget, exact, filters };
};

/** Verifies every filter of a parsed `cargo test` command matches at least one real `#[test]`. */
const assertCargoTestCommandMatches = (inventory, parsed, origin) => {
  if (parsed.doc || parsed.filters.length === 0) {
    return 0;
  }
  let pool;
  if (parsed.testTarget !== null) {
    assert.ok(
      inventory.testIdsByBinary.has(parsed.testTarget),
      `--test ${parsed.testTarget} in ${origin} has no matching tests/${parsed.testTarget}.rs`,
    );
    pool = inventory.testIdsByBinary.get(parsed.testTarget);
  } else if (parsed.lib) {
    pool = inventory.libTestIds;
  } else {
    pool = inventory.allTestIds;
  }
  for (const filter of parsed.filters) {
    const matched = parsed.exact
      ? pool.some((id) => id === filter)
      : pool.some((id) => id.includes(filter));
    assert.ok(matched, `cargo test filter '${filter}' in ${origin} matches no #[test] function`);
  }
  return parsed.filters.length;
};

/** Extracts balanced `test(...)` arguments from a nextest filter expression. */
const extractTestPredicates = (expr) => {
  const predicates = [];
  const prefix = /\btest\(/gu;
  for (const match of expr.matchAll(prefix)) {
    let depth = 1;
    let i = match.index + match[0].length;
    const start = i;
    while (i < expr.length && depth > 0) {
      if (expr[i] === "\\") {
        i += 2;
        continue;
      }
      if (expr[i] === "(") {
        depth += 1;
      } else if (expr[i] === ")") {
        depth -= 1;
        if (depth === 0) {
          break;
        }
      }
      i += 1;
    }
    assert.equal(depth, 0, `unclosed test(...) predicate in filter: ${expr}`);
    predicates.push(expr.slice(start, i).trim());
  }
  return predicates;
};

/** Checks every `binary(...)` and `test(...)` predicate inside a nextest filter expression. */
const assertNextestFilterMatches = (inventory, expr, origin) => {
  const binaries = [...expr.matchAll(/\bbinary\(([A-Za-z_][\w-]*)\)/gu)].map((m) => m[1]);
  for (const bin of binaries) {
    assert.ok(
      inventory.testIdsByBinary.has(bin),
      `binary(${bin}) in ${origin} has no matching tests/${bin}.rs`,
    );
  }
  const scopedIds =
    binaries.length > 0 && expr.includes("&")
      ? binaries.flatMap((bin) => inventory.testIdsByBinary.get(bin) ?? [])
      : inventory.allTestIds;

  const predicates = extractTestPredicates(expr);
  for (const raw of predicates) {
    if (raw.startsWith("=")) {
      const exact = raw.slice(1);
      assert.ok(
        scopedIds.includes(exact),
        `test(${raw}) in ${origin} matches no #[test] fn ${exact}()`,
      );
    } else if (raw.startsWith("/") && raw.endsWith("/")) {
      const regex = new RegExp(raw.slice(1, -1), "u");
      assert.ok(
        scopedIds.some((id) => regex.test(id)),
        `test(${raw}) in ${origin} matches no #[test] function`,
      );
    } else {
      assert.ok(
        scopedIds.some((id) => id.includes(raw)),
        `test(${raw}) in ${origin} matches no #[test] function`,
      );
    }
  }
  return { binaries: binaries.length, testPredicates: predicates.length };
};

/** Extracts every `-E` / `--filter-expr` argument from a `cargo nextest run` command. */
const extractNextestExprs = (tokens) => {
  const idx = tokens.indexOf("cargo");
  if (idx === -1 || tokens[idx + 1] !== "nextest" || tokens[idx + 2] !== "run") {
    return [];
  }
  const exprs = [];
  for (let i = idx + 3; i < tokens.length; i += 1) {
    const token = tokens[i];
    if ((token === "-E" || token === "--filter-expr") && i + 1 < tokens.length) {
      exprs.push(tokens[i + 1]);
      i += 1;
    } else if (token.startsWith("--filter-expr=")) {
      exprs.push(token.slice("--filter-expr=".length));
    }
  }
  return exprs;
};

test("every cargo test and nextest filter in .github/workflows/ matches real tests", () => {
  const inventory = loadRustInventory();
  const workflowDir = join(ROOT, ".github/workflows");
  let cargoFiltersChecked = 0;
  let nextestFiltersChecked = 0;

  for (const entry of readdirSync(workflowDir)) {
    if (!entry.endsWith(".yml") && !entry.endsWith(".yaml")) {
      continue;
    }
    const rel = `.github/workflows/${entry}`;
    for (const script of extractWorkflowRunScripts(read(rel))) {
      for (const command of splitShellCommands(script)) {
        const tokens = shellTokens(command);
        const cargoParsed = parseCargoTestCommand(tokens);
        if (cargoParsed !== null) {
          cargoFiltersChecked += assertCargoTestCommandMatches(inventory, cargoParsed, rel);
        }
        for (const expr of extractNextestExprs(tokens)) {
          const counts = assertNextestFilterMatches(inventory, expr, rel);
          assert.ok(
            counts.binaries + counts.testPredicates > 0,
            `nextest -E expression in ${rel} checked nothing`,
          );
          nextestFiltersChecked += 1;
        }
      }
    }
  }

  assert.ok(
    cargoFiltersChecked >= 2,
    `expected at least 2 cargo test filters, checked ${cargoFiltersChecked}`,
  );
  assert.ok(
    nextestFiltersChecked >= 1,
    `expected at least 1 nextest -E filter, checked ${nextestFiltersChecked}`,
  );
});

test("every override filter in .config/nextest.toml matches real binaries and tests", () => {
  const inventory = loadRustInventory();
  const config = read(".config/nextest.toml");
  let overridesChecked = 0;

  for (const match of config.matchAll(/^filter\s*=\s*"([^"]+)"/gmu)) {
    const counts = assertNextestFilterMatches(inventory, match[1], ".config/nextest.toml");
    assert.ok(counts.binaries > 0, "override in .config/nextest.toml must name a binary");
    overridesChecked += 1;
  }

  assert.ok(
    overridesChecked >= 2,
    `expected at least 2 nextest overrides, checked ${overridesChecked}`,
  );
});

test("filter validators reject non-test fns, wrong modules, fixture strings, and parse flags", () => {
  const inventory = loadRustInventory();

  // Production helper function is not a #[test].
  assert.throws(
    () =>
      assertCargoTestCommandMatches(
        inventory,
        parseCargoTestCommand(shellTokens("cargo test --lib -- scan_depth")),
        "fixture.yml",
      ),
    /matches no #\[test\] function/u,
  );

  // Real test function under the wrong module must fail.
  assert.throws(
    () =>
      assertCargoTestCommandMatches(
        inventory,
        parseCargoTestCommand(
          shellTokens(
            "cargo test --lib -- parse::tests::the_walk_of_a_deep_tree_fits_on_the_parse_stack",
          ),
        ),
        "fixture.yml",
      ),
    /matches no #\[test\] function/u,
  );

  // Inline fixture `#[test] fn slow()` inside a Rust raw string is not a real test.
  assert.throws(
    () => assertNextestFilterMatches(inventory, "binary(mutation) & test(=slow)", "fixture.toml"),
    /matches no #\[test\] fn slow/u,
  );

  // Missing integration test binary must fail.
  assert.throws(
    () => assertNextestFilterMatches(inventory, "binary(no_such_bin)", "fixture.toml"),
    /no matching tests\/no_such_bin\.rs/u,
  );

  // Valid libtest flags and flag values produce zero test filters and pass.
  assert.equal(
    assertCargoTestCommandMatches(
      inventory,
      parseCargoTestCommand(shellTokens("cargo test --lib -- --nocapture --test-threads 1")),
      "fixture.yml",
    ),
    0,
  );

  // Positional filter before `--` and multiline YAML run blocks are parsed.
  const yaml = [
    "steps:",
    "  - name: Multiline",
    "    run: |",
    "      cargo test --lib \\",
    "        parse::tests",
  ].join("\n");
  const cmds = extractWorkflowRunScripts(yaml).flatMap(splitShellCommands);
  assert.equal(cmds.length, 1);
  assert.equal(
    assertCargoTestCommandMatches(inventory, parseCargoTestCommand(shellTokens(cmds[0])), "m.yml"),
    1,
  );

  // Nextest regex containing parentheses is extracted intact.
  const counts = assertNextestFilterMatches(
    inventory,
    "binary(mutation) & test(/(the_guard_kills|the_watchdog_kills)/)",
    "fixture.toml",
  );
  assert.equal(counts.testPredicates, 1);
});
