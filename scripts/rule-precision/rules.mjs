/** The rules that the ledger measures, and the configuration of each measurement. */

/** Makes each library internal, so the visibility rules judge the API of a library too. */
export const INTERNAL = "public-crates = []";

/** The measured rules. `config` is the configuration that the run adds, or an empty text. */
export const MEASURED_RULES = Object.freeze([
  { rule: "unused-dependency", config: "" },
  { rule: "unused-dev-dependency", config: "" },
  { rule: "unused-build-dependency", config: "" },
  { rule: "unused-workspace-dependency", config: "" },
  { rule: "misplaced-dependency", config: "" },
  { rule: "feature-unification-drift", config: "" },
  { rule: "unused-file", config: "" },
  { rule: "unnecessary-restricted-visibility", config: "" },
  { rule: "dead-public", config: INTERNAL },
  { rule: "unnecessary-public", config: INTERNAL },
]);

const LIMIT = "it compares a measured number with a limit, so a finding cannot be wrong";
const POLICY = "it reports a breach of a policy that the project itself writes";
const RUN = "it reports the result of a command that ran, not a conclusion from the source";

/** The rules with the default level `error` that need no measurement, with the reason. */
export const EXEMPT_RULES = Object.freeze({
  "parse-error": "it reports a file that the parser cannot read",
  boundaries: POLICY,
  "crate-dependency": POLICY,
  "source-pattern": POLICY,
  "module-path": POLICY,
  "item-path": POLICY,
  "glob-reexport": POLICY,
  "cfg-path": POLICY,
  "allow-entry": POLICY,
  "grown-file": LIMIT,
  "new-large-file": LIMIT,
  complexity: LIMIT,
  "complexity-crap": LIMIT,
  "api-removal": "it compares two versions of an API, and the corpus pins one version of a project",
  "surviving-mutant": RUN,
});

/** The rules of `src/registry.rs` with the default level `error`. */
export const defaultErrorRules = (registry) =>
  [...registry.matchAll(/^\s+id: ([^,]+),\n\s+check: "[^"]*",\n\s+level: DefaultLevel::(\w+),/gmu)]
    .filter(([, , level]) => level === "Error")
    .map(([, id]) => {
      if (id.startsWith('"')) return id.slice(1, -1);
      const constant = new RegExp(`const ${id}: &str = "([^"]+)";`, "u").exec(registry);
      return constant?.[1] ?? id;
    });

/** The rules that need a measurement or a reason, and have neither or both. */
export const coverageErrors = (rules) => {
  const measured = new Set(MEASURED_RULES.map((entry) => entry.rule));
  const errors = [];
  if (rules.length === 0) errors.push("src/registry.rs has no rule with the default level error");
  for (const rule of rules) {
    if (!measured.has(rule) && !(rule in EXEMPT_RULES)) {
      errors.push(`${rule} is an error by default, but rules.mjs does not measure or exempt it`);
    }
  }
  for (const rule of [...measured, ...Object.keys(EXEMPT_RULES)]) {
    if (!rules.includes(rule)) {
      errors.push(`rules.mjs has ${rule}, which is not an error by default in src/registry.rs`);
    }
  }
  return errors;
};
