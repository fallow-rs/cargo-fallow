import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const guard = resolve(import.meta.dirname, "../.claude/hooks/pre-bash-guard.py");

const createFixture = (t) => {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "cargo-fallow-bash-guard-")));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const checkout = join(home, "cargo-fallow");
  mkdirSync(join(checkout, "skills/cargo-fallow"), { recursive: true });
  mkdirSync(join(checkout, ".plans/probe"), { recursive: true });
  mkdirSync(join(checkout, "src"), { recursive: true });
  mkdirSync(join(home, "other"));
  writeFileSync(join(checkout, "skills/cargo-fallow/SKILL.md"), "");
  assert.equal(spawnSync("git", ["init", "-q", checkout]).status, 0);

  const denies = (command, extraEnv = {}) => {
    const env = {
      ...process.env,
      HOME: home,
      PATH: `${process.env.PATH}:${join(home, "tools")}`,
      ...extraEnv,
    };
    if (!("GIT_DIR" in extraEnv)) {
      delete env.GIT_DIR;
      delete env.GIT_WORK_TREE;
      delete env.GIT_INDEX_FILE;
      delete env.GIT_COMMON_DIR;
    }
    const run = spawnSync("python3", [guard], {
      encoding: "utf8",
      env,
      input: JSON.stringify({ tool_name: "Bash", tool_input: { command }, cwd: checkout }),
    });
    assert.equal(run.status, 0, run.stderr);
    return run.stdout.includes('"permissionDecision": "deny"');
  };

  return { checkout, denies, home };
};

test("the Bash guard refuses an installed cargo fallow or cargo-fallow on this checkout", (t) => {
  const { denies } = createFixture(t);
  for (const command of [
    "cargo fallow --format json",
    "cargo +stable fallow audit --base origin/main",
    "cargo-fallow dead-code",
    "cargo fmt && RUST_LOG=debug cargo fallow",
    "/opt/homebrew/bin/cargo-fallow audit --base origin/main",
    "cd src && cargo fallow dead-code",
    "cargo fallow --version; cargo fallow dead-code",
    "cargo-fallow --version\ncargo-fallow dead-code",
    ".plans/probe/cargo-fallow dead-code; cargo-fallow dead-code",
    "cd ~/other && ls && cd ~/cargo-fallow && cargo fallow dead-code",
    "(cd ~/other && ls) && cargo fallow dead-code",
    "x=1; (mkdir -p y; cd ~/other) && cargo fallow dead-code",
    "cd $UNKNOWN && cargo fallow dead-code",
    "pushd ~/other && cargo fallow dead-code",
    "cd .plans && cd -- .. && cargo fallow dead-code",
    "cd ~/other && cargo fallow dead-code --manifest-path ~/cargo-fallow/Cargo.toml",
    'cd ~/other && cargo fallow dead-code --manifest-path "$OLDPWD/Cargo.toml"',
    "echo cd ~/other && cargo fallow dead-code",
    "$HOME/.cargo/bin/cargo-fallow dead-code",
    "~/tools/cargo-fallow dead-code",
  ]) {
    assert.ok(denies(command), `must refuse: ${command}`);
  }
});

test("the Bash guard permits local target builds, saved builds, version queries, and external projects", (t) => {
  const { denies } = createFixture(t);
  for (const command of [
    "cargo run --bin cargo-fallow -- audit",
    "./target/debug/cargo-fallow audit",
    "./target/release/cargo-fallow --format json",
    'echo "a && cargo fallow b"',
    "printf '%s' '&&' 'cargo-fallow'",
    "cat <<'EOF'\ncargo fallow dead-code\nEOF",
    "cat <<'END-DOC'\ncargo fallow dead-code\nEND-DOC",
    "cargo fallow --version",
    "cargo-fallow -V",
    "cargo fallow dead-code --manifest-path ~/other/Cargo.toml",
    "cargo fallow dead-code --manifest-path=~/other/Cargo.toml",
    "/opt/homebrew/bin/cargo-fallow --version; git log -1",
    ".plans/probe/cargo-fallow-0.8.0/cargo-fallow dead-code",
    "cd ~/other && cargo fallow dead-code",
    "cd .plans/probe && cargo fallow dead-code",
    'P=$HOME/other; cd "$P/new" && cargo fallow dead-code',
    "d=$(mktemp -d) && cd $d && cargo fallow dead-code",
    "d=$(mktemp -d /tmp/probe.XXXX); cd $d && cargo fallow dead-code",
    "(cd ~/other && cargo fallow dead-code)",
    "SKIP_CARGO_FALLOW_AGENT_GUARD=1 cargo fallow dead-code",
  ]) {
    assert.ok(!denies(command), `must permit: ${command}`);
  }
});

test("the Bash guard isolates inherited GIT_DIR and GIT_WORK_TREE when targeting external projects", (t) => {
  const { checkout, denies } = createFixture(t);
  assert.ok(
    !denies("cd ~/other && cargo fallow dead-code", {
      GIT_DIR: join(checkout, ".git"),
      GIT_WORK_TREE: checkout,
    }),
    "external project run must stay permitted under inherited GIT_DIR/GIT_WORK_TREE",
  );
});

test("the Bash guard requires redirected or paged output per pipeline for --all-targets or --workspace cargo runs", (t) => {
  const { denies } = createFixture(t);
  for (const command of [
    "cargo test --all-targets --locked",
    "cargo +nightly test --all-targets --locked",
    "cargo clippy --all-targets --locked -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace 2>&1",
    "cargo test --workspace 1>&2",
  ]) {
    assert.ok(denies(command), `must refuse unbounded: ${command}`);
  }
  for (const command of [
    "cargo test --all-targets --locked > /tmp/test.log 2>&1; tail -80 /tmp/test.log",
    "cargo test --all-targets --locked > /tmp/test.log 2>&1 && git status",
    "cargo clippy --all-targets --locked -- -D warnings 2>&1 | tail -80",
    "cargo test --workspace | tail -50 && git status",
    "cargo test --locked --lib",
    "cargo test --locked --test docs_commands",
  ]) {
    assert.ok(!denies(command), `must permit bounded or scoped: ${command}`);
  }
});
