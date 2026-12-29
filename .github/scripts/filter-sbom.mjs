// Release step: keep only the crates of the build in the CycloneDX SBOM.
//
// `cargo cyclonedx --target` also lists crates that no enabled feature of the
// build uses. A consumer that scans the SBOM then gets advisories for crates
// that are not in the binary. `cargo tree` gives the crates of the build, with
// its build scripts and procedural macros. This script keeps only the
// components that the tree lists. It exits 1, and writes nothing, when a crate
// of the tree has no component.
//
// Usage:
//   node .github/scripts/filter-sbom.mjs --sbom <in.cdx.json> --tree <cargo-tree.txt> --out <out.cdx.json>
//
// <cargo-tree.txt> is the output of
//   cargo tree --target <target> -e normal,build --prefix none --format '{p}' --locked

import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

// A line is `<name> v<version>`, optionally followed by a source path,
// `(proc-macro)` or `(*)`.
const TREE_LINE = /^(\S+) v(\S+)/u;

const keyOf = ({ name, version }) => `${name}@${version}`;

/** Returns the `name@version` keys of the crates in a `cargo tree` output. */
export const parseCargoTree = (text) =>
  new Set(
    text
      .split("\n")
      .map((line) => TREE_LINE.exec(line.trim()))
      .filter(Boolean)
      .map(([, name, version]) => keyOf({ name, version })),
  );

/**
 * Keeps only the components whose crate is in `treeKeys`, and removes the
 * dependency entries of the other components. `missing` lists the crates of
 * the tree that have no component. It returns a new SBOM.
 */
export const filterSbom = (sbom, treeKeys) => {
  const root = sbom.metadata?.component;
  if (root === undefined || !Array.isArray(sbom.components)) {
    throw new Error("the SBOM has no root component or no components");
  }
  if (!treeKeys.has(keyOf(root))) {
    throw new Error(`the cargo tree output does not list ${keyOf(root)}`);
  }
  const components = sbom.components.filter((component) => treeKeys.has(keyOf(component)));
  const known = new Set([keyOf(root), ...components.map(keyOf)]);
  const refs = new Set([root["bom-ref"], ...components.map((component) => component["bom-ref"])]);
  const dependencies = (sbom.dependencies ?? [])
    .filter((entry) => refs.has(entry.ref))
    .map((entry) => ({ ...entry, dependsOn: (entry.dependsOn ?? []).filter((r) => refs.has(r)) }));
  return {
    sbom: { ...sbom, components, dependencies },
    missing: [...treeKeys].filter((key) => !known.has(key)).toSorted(),
    removed: sbom.components
      .map(keyOf)
      .filter((key) => !treeKeys.has(key))
      .toSorted(),
  };
};

const main = (args) => {
  const { values } = parseArgs({
    args,
    options: { sbom: { type: "string" }, tree: { type: "string" }, out: { type: "string" } },
  });
  if (!values.sbom || !values.tree || !values.out) {
    throw new Error("usage: filter-sbom.mjs --sbom <file> --tree <file> --out <file>");
  }
  const result = filterSbom(
    JSON.parse(readFileSync(values.sbom, "utf8")),
    parseCargoTree(readFileSync(values.tree, "utf8")),
  );
  if (result.missing.length > 0) {
    throw new Error(`the SBOM has no component for: ${result.missing.join(", ")}`);
  }
  writeFileSync(values.out, `${JSON.stringify(result.sbom, null, 2)}\n`);
  console.log(`The SBOM has ${result.sbom.components.length} components.`);
  console.log(
    `Removed, because the build does not use them: ${result.removed.join(", ") || "none"}`,
  );
};

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`::error::${error.message}`);
    process.exitCode = 1;
  }
}
