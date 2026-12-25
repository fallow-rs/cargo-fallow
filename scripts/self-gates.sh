#!/bin/sh
# Run the static self-gates of this repository. A plain `cargo fallow check`
# exits 0 on a gate failure, so it does not show a function over the complexity
# limits. This script enforces every gate.
#
# A gate that has nothing to judge passes. Thus the script also fails when
# Cargo.toml has no module rule, and when the files check skips a package.
#
# Usage: sh scripts/self-gates.sh [base]
# The size gate compares with `base`. The default is `origin/main`.
# CARGO_FALLOW_BIN is the path of a built binary. Without it, the script
# builds the debug binary. The script reads two JSON reports with node.
set -eu

base="${1:-origin/main}"
# The limit for the duplicated lines, in percent of all lines.
dupes_limit=5

if ! command -v node >/dev/null 2>&1; then
  echo "self-gates: node is not on the PATH." >&2
  exit 2
fi

if [ -n "${CARGO_FALLOW_BIN:-}" ]; then
  bin="$CARGO_FALLOW_BIN"
else
  cargo build --quiet --locked
  bin="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/cargo-fallow"
fi

status=0
fail() {
  echo "self-gates: $1" >&2
  status=1
}
gate() {
  name="$1"
  shift
  if ! "$bin" fallow "$name" --quiet --fail-on-issues "$@" >/dev/null; then
    fail "the ${name} gate failed. Run: cargo run -- fallow ${name} $*"
  fi
}
# Prints one member of `summary` in the JSON report of a command. For a list,
# it prints the count of the entries.
summary() {
  "$bin" fallow "$1" --quiet --format json | node -e '
    const report = JSON.parse(require("node:fs").readFileSync(0, "utf8"));
    const value = report.summary?.[process.argv[1]];
    const count = Array.isArray(value) ? value.length : value;
    if (!Number.isInteger(count)) process.exit(1);
    console.log(count);
  ' "$2"
}

gate deps
gate boundaries --fail-on-violations
gate size --fail-on-growth --base "$base"
gate complexity --fail-on-complexity
gate files
gate visibility

if ! rules="$(summary boundaries module_rules)"; then
  fail "cannot read module_rules from the boundaries report."
elif ! [ "$rules" -ge 1 ]; then
  fail "Cargo.toml has no module rule, so the boundaries gate judges nothing."
fi
if ! skipped="$(summary files skipped_packages)"; then
  fail "cannot read skipped_packages from the files report."
elif ! [ "$skipped" -eq 0 ]; then
  fail "the files check skips a package, so the files gate does not judge it. Run: cargo run -- fallow files"
fi
# `--fail-on-issues` fails on each clone group, so this gate uses the limit.
if ! "$bin" fallow dupes --quiet --threshold "$dupes_limit" >/dev/null; then
  fail "more than ${dupes_limit} percent of the lines are duplicated. Run: cargo run -- fallow dupes --threshold ${dupes_limit}"
fi
exit "$status"
