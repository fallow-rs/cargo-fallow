/**
 * Judges findings with the Rust compiler, which knows nothing of cargo-fallow.
 *
 * The judge applies the change that a finding asks for and compiles the whole
 * workspace. When the build fails, the code still needs the old state, and the
 * finding is noise. For `dead-public`, the compiler must also call the item dead
 * after it is `pub(crate)`.
 *
 * The compiler sees only the targets and features that it builds. So the result
 * also has the lines that name the item, and a person reads those before a
 * verdict counts.
 */
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, statfsSync, writeFileSync } from "node:fs";
import { basename, dirname, join, normalize } from "node:path";
import { applyFinding } from "./edits.mjs";

const MAX_BUFFER = 1 << 30;
const MAX_MENTIONS = 8;
/** Reports dead code also below an `allow` attribute. */
const RUSTFLAGS =
  "--force-warn dead_code --force-warn private_interfaces --force-warn private_bounds --cap-lints warn";
/** These lints name an item that a more visible item has in its signature. */
const SIGNATURE_LINTS = new Set(["private_interfaces", "private_bounds"]);
/** One build of the largest project needs less than this. */
const MIN_FREE_BYTES = 15 * 1024 ** 3;
const WINDOWS = "x86_64-pc-windows-gnu";

/** The builds that can judge a finding. A project uses the ones that pass without a change. */
export const BUILDS = [
  { name: "all features", args: ["--workspace", "--all-targets", "--all-features"] },
  { name: "default features", args: ["--workspace", "--all-targets"] },
  { name: "windows", args: ["--workspace", "--target", WINDOWS] },
];

/** Removes the build output of a project. */
export const clean = (dir) => rmSync(join(dir, "target"), { recursive: true, force: true });

/**
 * A change in a manifest gives new names to the build output of the packages that
 * depend on it, and cargo keeps the old output. So a large project can fill the disk.
 */
const freeSpace = (dir, files) => {
  const { bavail, bsize } = statfsSync(dir);
  if (bavail * bsize >= MIN_FREE_BYTES) return;
  clean(dir);
  createFiles(dir, files);
};

const cargo = (dir, args, { create, rustflags = [] } = {}) => {
  freeSpace(dir, create);
  return spawnSync("cargo", args, {
    cwd: dir,
    encoding: "utf8",
    maxBuffer: MAX_BUFFER,
    stdio: ["ignore", "pipe", "pipe"],
    env: {
      ...process.env,
      // This variable replaces the flags in the cargo configuration of the project.
      RUSTFLAGS: [RUSTFLAGS, ...rustflags].join(" "),
      CARGO_TERM_COLOR: "never",
      CARGO_INCREMENTAL: "1",
      CARGO_PROFILE_DEV_DEBUG: "0",
    },
  });
};

const jsonLines = (text) =>
  text
    .split("\n")
    .filter((line) => line.startsWith("{"))
    .map((line) => JSON.parse(line));

/** The source files of one compilation, from the file that rustc writes next to its output. */
const sourcesOf = (output) => {
  const name = basename(output)
    .replace(/^lib/u, "")
    .replace(/\.\w+$/u, "");
  const path = join(dirname(output), `${name}.d`);
  if (!existsSync(path)) return [];
  const rules = readFileSync(path, "utf8").split("\n");
  return rules.filter((line) => line.endsWith(".rs:")).map((line) => line.slice(0, -1));
};

/** The file and line of a span. A `#[path]` attribute can put `../` inside a path. */
const placeOf = (span) => `${normalize(span.file_name)}:${span.line_start}`;

/**
 * The places that the compiler calls dead in each compilation of the file. Cargo
 * compiles a library with and without its unit tests, and two targets can share a
 * file. `counts` has the number of warnings for each column of each place: a line can
 * hold two items, and each compilation must call every one of them dead. Without the
 * source files of the compilations, no place counts as dead.
 */
const deadEverywhere = (counts, artifacts, sources) => {
  const compiled = new Map();
  for (const { filenames } of artifacts) {
    const files = filenames.length > 0 ? sources(filenames[0]) : [];
    for (const file of new Set(files.map((path) => normalize(path)))) {
      compiled.set(file, (compiled.get(file) ?? 0) + 1);
    }
  }
  const isDead = ([place, columns]) => {
    const wanted = compiled.get(place.slice(0, place.lastIndexOf(":"))) ?? Infinity;
    return [...columns.values()].every((count) => count >= wanted);
  };
  return new Set([...counts].filter(isDead).map(([place]) => place));
};

/** The result of one build: the first error, the dead places and the signature lints. */
export const readBuild = (stdout, stderr, status, sources = sourcesOf) => {
  const lines = jsonLines(stdout);
  const messages = lines.filter((entry) => entry.reason === "compiler-message");
  const artifacts = lines.filter((entry) => entry.reason === "compiler-artifact");
  const errors = messages.filter((entry) => entry.message.level === "error");
  const counts = new Map();
  const signatures = new Map();
  for (const { message } of messages) {
    if (SIGNATURE_LINTS.has(message.code?.code)) {
      // The place of the less visible item is in a note.
      for (const span of message.children.flatMap((child) => child.spans)) {
        signatures.set(placeOf(span), message.message);
      }
    }
    if (message.code?.code !== "dead_code") continue;
    for (const span of message.spans.filter((entry) => entry.is_primary)) {
      const columns = counts.get(placeOf(span)) ?? new Map();
      columns.set(span.column_start, (columns.get(span.column_start) ?? 0) + 1);
      counts.set(placeOf(span), columns);
    }
  }
  const dead = deadEverywhere(counts, artifacts, sources);
  if (status === 0) return { ok: true, dead, signatures };
  const first = errors.find((entry) => entry.message.code) ?? errors[0];
  const span = first?.message.spans.find((entry) => entry.is_primary);
  const place = span ? ` at ${placeOf(span)}` : "";
  const error = first
    ? `${first.message.code?.code ?? "error"}: ${first.message.message}${place}`
    : (stderr.split("\n").find((line) => line.startsWith("error")) ?? "the build failed");
  return { ok: false, error, dead, signatures };
};

/**
 * The builds for a project. `exclude` names the packages that compile for another
 * target only, for example a plugin for WebAssembly. `rustflags` has the flags that
 * the project sets for itself.
 */
export const buildsFor = (settings = {}) =>
  BUILDS.map((build) => ({
    ...build,
    create: settings.create ?? [],
    rustflags: settings.rustflags ?? [],
    args: [...build.args, ...(settings.exclude ?? []).flatMap((name) => ["--exclude", name])],
  }));

/**
 * Makes the empty files that the code of a project embeds and that its own build
 * tool makes. `cargo check` needs the files, not their content.
 */
const createFiles = (dir, files = []) => {
  for (const file of files) {
    const path = join(dir, file);
    mkdirSync(dirname(path), { recursive: true });
    if (!existsSync(path)) writeFileSync(path, "");
  }
};

const check = (dir, build) => {
  const options = ["--offline", "--ignore-rust-version", "--message-format=json"];
  const run = cargo(dir, ["check", ...options, ...build.args], build);
  return readBuild(run.stdout ?? "", run.stderr ?? "", run.status);
};

/** The builds that pass on the unchanged project. */
const usableBuilds = (dir, settings, log) =>
  buildsFor(settings).filter((build) => {
    const result = check(dir, build);
    log(`${build.name}: ${result.ok ? "passes" : `not used, ${result.error}`}`);
    return result.ok;
  });

/** Runs `use` with the changes of `findings` in the files, and restores the files. */
const withEdits = (dir, findings, use) => {
  const lock = join(dir, "Cargo.lock");
  const before = new Map([[lock, readFileSync(lock, "utf8")]]);
  try {
    // From the last place to the first, so an edit does not move the next one.
    const ordered = findings.toSorted(
      (a, b) =>
        a.location.path.localeCompare(b.location.path) ||
        b.location.line - a.location.line ||
        (b.location.column ?? 0) - (a.location.column ?? 0),
    );
    const moved = ordered.filter((finding) => finding.rule === "misplaced-dependency");
    for (const finding of [...ordered.filter((entry) => !moved.includes(entry)), ...moved]) {
      const path = join(dir, finding.location.path);
      const text = readFileSync(path, "utf8");
      if (!before.has(path)) before.set(path, text);
      // Two targets can report one item of a shared file. The first edit is then enough.
      writeFileSync(path, applyFinding(text, finding) ?? text);
    }
    return use();
  } finally {
    for (const [path, text] of before) writeFileSync(path, text);
  }
};

/** The first failed build with the changes of `findings`, or null when all pass. */
const failure = (dir, builds, findings) =>
  withEdits(dir, findings, () => {
    for (const build of builds) {
      const result = check(dir, build);
      if (!result.ok) return `${build.name}: ${result.error}`;
    }
    return null;
  });

/**
 * Splits findings into the ones whose change compiles and the ones whose change
 * does not. Tries all changes together first and halves the list on a failure.
 */
export const splitByBuild = (findings, failureOf) => {
  if (findings.length === 0) return [];
  const error = failureOf(findings);
  if (error === null) return findings.map((finding) => ({ finding, error: null }));
  if (findings.length === 1) return [{ finding: findings[0], error }];
  const middle = Math.ceil(findings.length / 2);
  return [
    ...splitByBuild(findings.slice(0, middle), failureOf),
    ...splitByBuild(findings.slice(middle), failureOf),
  ];
};

/** The dead places in each build, and the items in a more visible signature. */
const lintPlaces = (dir, builds, findings) =>
  withEdits(dir, findings, () => {
    const dead = [];
    const signatures = new Map();
    for (const build of builds) {
      const result = check(dir, build);
      dead.push(result.dead);
      for (const [place, message] of result.signatures) signatures.set(place, message);
    }
    return { dead, signatures };
  });

/** The name of the item or the dependency that a finding is about. */
export const subject = (finding) => {
  const name = finding.message.match(/`([^`]+)`/u)?.[1] ?? "";
  return name.split("::").at(-1);
};

/** The lines of the project that name the subject of a finding, without its own line. */
const mentions = (dir, finding) => {
  const name = subject(finding);
  if (name === "") return [];
  const word = finding.check === "deps" ? name.replaceAll("-", "_") : name;
  const patterns = [...new Set([word, name])].flatMap((text) => ["-e", text]);
  const run = spawnSync(
    "git",
    ["grep", "-nIwF", ...patterns, "--", "*.rs", "*.toml", "*.md", "*.yml", "*.yaml"],
    { cwd: dir, encoding: "utf8", maxBuffer: MAX_BUFFER },
  );
  const own = `${finding.location.path}:${finding.location.line}:`;
  return (run.stdout ?? "").split("\n").filter((line) => line !== "" && !line.startsWith(own));
};

/**
 * Judges the findings of one project. `settings` is the `build` member of the
 * project in the ledger. Returns one result for each finding.
 */
export const judgeProject = (dir, findings, settings, log) => {
  // A project without this target still has the other builds.
  spawnSync("rustup", ["target", "add", WINDOWS], { cwd: dir, stdio: "ignore" });
  const fetch = cargo(dir, ["fetch", "--locked"]);
  if (fetch.status !== 0) throw new Error(`cargo fetch failed:\n${fetch.stderr}`);
  createFiles(dir, settings?.create);
  const builds = usableBuilds(dir, settings, log);
  if (!builds.some((build) => build.name !== "windows")) {
    throw new Error("no build of the unchanged project passes");
  }
  const results = [];
  const byRule = Map.groupBy(findings, (finding) => finding.rule);
  for (const [rule, group] of byRule) {
    const editable = group.filter((finding) => {
      const path = join(dir, finding.location.path);
      return existsSync(path) && applyFinding(readFileSync(path, "utf8"), finding) !== null;
    });
    log(`${rule}: ${editable.length} of ${group.length} findings have an automatic change`);
    const judged = new Map(
      splitByBuild(editable, (part) => {
        const error = failure(dir, builds, part);
        log(`${rule}: ${part.length} changes: ${error ?? "pass"}`);
        return error;
      }).map((entry) => [entry.finding.id, entry.error]),
    );
    const passed = editable.filter((finding) => judged.get(finding.id) === null);
    const lints = group[0].check === "visibility" ? lintPlaces(dir, builds, passed) : null;
    for (const finding of group) {
      const lines = mentions(dir, finding);
      results.push({
        id: finding.id,
        rule,
        message: finding.message,
        path: finding.location.path,
        line: finding.location.line,
        builds: builds.map((build) => build.name),
        ...compilerVerdict(finding, judged, lints),
        mentions: lines.slice(0, MAX_MENTIONS).map((line) => line.slice(0, 200)),
        mention_count: lines.length,
      });
    }
  }
  return results;
};

/** What the compiler says about a finding. `manual` needs a person. */
export const compilerVerdict = (finding, judged, lints) => {
  const error = judged.get(finding.id);
  if (error === undefined) return { compiler: "manual", evidence: "no automatic change" };
  if (error !== null) return { compiler: "noise", evidence: error };
  const place = `${finding.location.path}:${finding.location.line}`;
  const signature = lints?.signatures.get(place);
  if (signature) return { compiler: "manual", evidence: signature };
  if (finding.rule !== "dead-public") return { compiler: "real", evidence: "the change compiles" };
  const reported = lints.dead.filter((places) => places.has(place)).length;
  // One build can call an item dead that the code of another platform or feature uses.
  return reported === lints.dead.length
    ? { compiler: "real", evidence: `dead_code in each of ${reported} builds` }
    : {
        compiler: "manual",
        evidence: `it compiles as pub(crate), but only ${reported} of ${lints.dead.length} builds call it dead`,
      };
};
