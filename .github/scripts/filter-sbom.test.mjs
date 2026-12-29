import assert from "node:assert/strict";
import test from "node:test";

import { filterSbom, parseCargoTree } from "./filter-sbom.mjs";

const component = (name, version = "1.0.0") => ({ name, version, "bom-ref": `ref-${name}` });
const sbom = () => ({
  bomFormat: "CycloneDX",
  metadata: { component: component("cargo-fallow", "0.8.0") },
  components: [component("serde"), component("bytes")],
  dependencies: [
    { ref: "ref-cargo-fallow", dependsOn: ["ref-serde", "ref-bytes"] },
    { ref: "ref-serde", dependsOn: ["ref-bytes"] },
    { ref: "ref-bytes" },
  ],
});
const TREE = "cargo-fallow v0.8.0 (/work)\nserde v1.0.0\nserde v1.0.0 (*)\n[build-dependencies]\n";

test("a crate that the build does not use leaves the SBOM and its dependency lists", () => {
  const result = filterSbom(sbom(), parseCargoTree(TREE));
  assert.deepEqual(
    result.sbom.components.map(({ name }) => name),
    ["serde"],
  );
  assert.deepEqual(result.sbom.dependencies, [
    { ref: "ref-cargo-fallow", dependsOn: ["ref-serde"] },
    { ref: "ref-serde", dependsOn: [] },
  ]);
  assert.deepEqual(result.removed, ["bytes@1.0.0"]);
  assert.deepEqual(result.missing, []);
});

test("a crate of the build with no component is missing", () => {
  const result = filterSbom(sbom(), parseCargoTree(`${TREE}serde v2.0.0\n`));
  assert.deepEqual(result.missing, ["serde@2.0.0"]);
});

test("an empty tree or a tree of another package is an error", () => {
  assert.throws(
    () => filterSbom(sbom(), parseCargoTree("")),
    /does not list cargo-fallow@0\.8\.0/u,
  );
});
