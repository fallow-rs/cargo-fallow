//! Black-box tests of `setup agent install`, `setup agent status`,
//! `setup agent uninstall`, and `init --agents`.
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]

use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cargo-fallow");
const FALLOW_BLOCK: &str =
    "<!-- fallow:setup-hooks:start -->\nfallow text\n<!-- fallow:setup-hooks:end -->\n";

const ISOLATED_ENV_VARS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "CODEX_HOME",
    "XDG_CONFIG_HOME",
    "COPILOT_HOME",
    "CLAUDECODE",
    "CODEX_THREAD_ID",
    "OPENCODE",
    "COPILOT_CLI",
];

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().expect("a parent")).expect("create a folder");
    fs::write(full, text).expect("write a file");
}

/// A minimal package in a git repository with no harness markers.
fn bare_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
    );
    write(root, "src/main.rs", "fn main() {}\n");
    let output = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .output()
        .expect("run git");
    assert!(output.status.success(), "{output:?}");
    dir
}

/// A package in a git repository, with an `AGENTS.md` that holds the block
/// of fallow for JavaScript, and a `.claude` and a `.codex` folder.
fn repo() -> tempfile::TempDir {
    let dir = bare_repo();
    let root = dir.path();
    write(root, "AGENTS.md", &format!("# Guide\n\n{FALLOW_BLOCK}"));
    fs::create_dir_all(root.join(".codex")).expect("a folder");
    fs::create_dir_all(root.join(".claude")).expect("a folder");
    dir
}

fn run_with_env<V: AsRef<OsStr>>(
    root: &Path,
    home: &Path,
    extra_env: &[(&str, V)],
    args: &[&str],
) -> Output {
    let mut cmd = Command::new(BIN);
    for key in ISOLATED_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env("HOME", home);
    cmd.env("USERPROFILE", home);
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    cmd.args(args)
        .current_dir(root)
        .output()
        .expect("run the binary")
}

fn run(root: &Path, args: &[&str]) -> Output {
    let home = tempfile::tempdir().expect("isolated home");
    run_with_env::<&OsStr>(root, home.path(), &[], args)
}

fn json(root: &Path, args: &[&str]) -> Value {
    let output = run(root, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    serde_json::from_slice(&output.stdout).expect("JSON")
}

fn json_with_env<V: AsRef<OsStr>>(
    root: &Path,
    home: &Path,
    extra_env: &[(&str, V)],
    args: &[&str],
) -> Value {
    let output = run_with_env(root, home, extra_env, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    serde_json::from_slice(&output.stdout).expect("JSON")
}

fn outcomes(report: &Value) -> Vec<(String, String)> {
    report["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|file| {
            (
                file["path"].as_str().unwrap_or_default().to_owned(),
                file["outcome"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[test]
fn install_writes_each_part_once_and_status_shows_them() {
    let dir = repo();
    let root = dir.path();
    let report = json(root, &["setup", "agent", "install", "--format", "json"]);
    assert_eq!(report["scope"], "project", "{report}");
    let paths: Vec<String> = outcomes(&report)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        paths,
        [
            "AGENTS.md",
            ".claude/skills/cargo-fallow/SKILL.md",
            ".agents/skills/cargo-fallow/SKILL.md",
            ".mcp.json",
            ".codex/config.toml",
            ".claude/hooks/cargo-fallow-gate.sh",
            ".claude/settings.json",
            ".codex/hooks/cargo-fallow-gate.sh",
            ".codex/hooks.json",
        ]
    );
    let guide = fs::read_to_string(root.join("AGENTS.md")).expect("read");
    assert!(
        guide.starts_with(&format!("# Guide\n\n{FALLOW_BLOCK}")),
        "{guide}"
    );
    assert!(
        guide.contains("<!-- cargo-fallow:agents:start -->"),
        "{guide}"
    );
    assert!(
        guide.contains("cargo fallow --changed-since origin/main --format json --quiet"),
        "{guide}"
    );
    assert!(
        guide.contains("cargo fallow --format json --quiet"),
        "{guide}"
    );
    assert!(guide.contains("cargo fallow doctor"), "{guide}");
    let skill =
        fs::read_to_string(root.join(".claude/skills/cargo-fallow/SKILL.md")).expect("read");
    assert!(skill.starts_with("---\nname: cargo-fallow\n"), "{skill}");
    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".mcp.json")).expect("read .mcp.json"))
            .expect("parse .mcp.json");
    assert_eq!(
        mcp_json["mcpServers"]["cargo-fallow"]["command"],
        "cargo-fallow"
    );
    assert_eq!(
        mcp_json["mcpServers"]["cargo-fallow"]["args"],
        serde_json::json!(["mcp"])
    );
    let codex_toml =
        fs::read_to_string(root.join(".codex/config.toml")).expect("read .codex/config.toml");
    assert!(
        codex_toml.contains("[mcp_servers.cargo-fallow]"),
        "{codex_toml}"
    );

    // Windows has no permission bits.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &str| {
            let meta = fs::metadata(root.join(path)).expect("metadata");
            meta.permissions().mode() & 0o777
        };
        let plain = mode("Cargo.toml");
        assert_eq!(mode("AGENTS.md"), plain, "install changed the mode");
        assert_eq!(mode(".claude/settings.json"), plain);
        assert_eq!(mode(".claude/hooks/cargo-fallow-gate.sh"), 0o755);
        assert_eq!(mode(".claude/skills/cargo-fallow/SKILL.md"), plain);
    }

    let again = json(root, &["setup", "agent", "install", "--format", "json"]);
    let again_outcomes = outcomes(&again);
    assert_eq!(again_outcomes.len(), paths.len(), "{again}");
    assert!(
        again_outcomes
            .iter()
            .all(|(_, outcome)| outcome == "unchanged"),
        "{again}"
    );

    let status = json(root, &["setup", "agent", "status", "--format", "json"]);
    assert_eq!(status["scope"], "project", "{status}");
    assert_eq!(status["guide"]["state"], "current", "{status}");
    assert_eq!(status["skills"][0]["state"], "current", "{status}");
    assert_eq!(status["skills"][1]["state"], "current", "{status}");
    assert_eq!(status["mcp"][0]["state"], "current", "{status}");
    assert_eq!(status["mcp"][1]["state"], "current", "{status}");
    assert_eq!(
        status["gate"]["surfaces"][0]["state"], "installed",
        "{status}"
    );
    let detected: Vec<&str> = status["detected"]
        .as_array()
        .expect("detected")
        .iter()
        .filter_map(|item| item["harness"].as_str())
        .collect();
    assert_eq!(detected, ["claude", "codex"], "{status}");
}

#[test]
fn uninstall_keeps_an_edited_skill_and_the_other_block() {
    let dir = repo();
    let root = dir.path();
    json(root, &["setup", "agent", "install", "--format", "json"]);
    let skill = root.join(".claude/skills/cargo-fallow/SKILL.md");
    let mut edited = fs::read_to_string(&skill).expect("read");
    edited.push_str("\nMy note.\n");
    fs::write(&skill, &edited).expect("write");
    let status = json(root, &["setup", "agent", "status", "--format", "json"]);
    assert_eq!(status["skills"][0]["state"], "edited", "{status}");

    let report = json(root, &["setup", "agent", "uninstall", "--format", "json"]);
    let outcomes = outcomes(&report);
    assert!(
        outcomes.contains(&(
            ".claude/skills/cargo-fallow/SKILL.md".to_owned(),
            "kept".to_owned()
        )),
        "{report}"
    );
    assert!(
        outcomes.contains(&("AGENTS.md".to_owned(), "updated".to_owned())),
        "{report}"
    );
    assert_eq!(fs::read_to_string(&skill).ok().as_deref(), Some(&*edited));
    assert_eq!(
        fs::read_to_string(root.join("AGENTS.md")).ok().as_deref(),
        Some(&*format!("# Guide\n\n{FALLOW_BLOCK}"))
    );
    assert!(!root.join(".agents/skills/cargo-fallow/SKILL.md").exists());
    assert!(!root.join(".mcp.json").exists());
    assert!(!root.join(".codex/config.toml").exists());
    assert!(!root.join(".claude/hooks/cargo-fallow-gate.sh").exists());
    assert!(!root.join(".codex/hooks.json").exists());
}

#[test]
fn without_leaves_out_parts_and_init_agents_installs() {
    let dir = repo();
    let root = dir.path();
    let report = json(
        root,
        &[
            "setup",
            "agent",
            "install",
            "--harness",
            "claude",
            "--without",
            "guide,gate,mcp",
            "--format",
            "json",
        ],
    );
    assert_eq!(
        outcomes(&report),
        [(
            ".claude/skills/cargo-fallow/SKILL.md".to_owned(),
            "created".to_owned()
        )]
    );
    let report = json(root, &["init", "--agents", "--format", "json"]);
    assert_eq!(report["kind"], "agent", "{report}");
    assert!(root.join(".codex/hooks/cargo-fallow-gate.sh").is_file());
    assert!(root.join(".codex/config.toml").is_file());
    let output = run(root, &["init", "--agents", "--write"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}

#[test]
fn a_refused_file_stops_the_install_before_any_change() {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        ".codex/hooks/cargo-fallow-gate.sh",
        "#!/bin/sh\nmine\n",
    );
    let before = fs::read_to_string(root.join("AGENTS.md")).expect("read");
    let output = run(root, &["setup", "agent", "install"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(
        fs::read_to_string(root.join("AGENTS.md")).ok(),
        Some(before)
    );
    assert!(!root.join(".claude/skills").exists());
    assert!(!root.join(".mcp.json").exists());
    assert!(!root.join(".claude/settings.json").exists());
}

#[test]
fn an_edited_guide_block_is_edited_and_stays() {
    let dir = repo();
    let root = dir.path();
    json(root, &["setup", "agent", "install", "--format", "json"]);
    let path = root.join("AGENTS.md");
    let edited = fs::read_to_string(&path)
        .expect("read")
        .replace("## cargo-fallow", "## cargo-fallow (our notes)");
    fs::write(&path, &edited).expect("write");
    let status = json(root, &["setup", "agent", "status", "--format", "json"]);
    assert_eq!(status["guide"]["state"], "edited", "{status}");
    let report = json(root, &["setup", "agent", "install", "--format", "json"]);
    assert_eq!(report["files"][0]["outcome"], "kept", "{report}");
    assert_eq!(fs::read_to_string(&path).ok().as_deref(), Some(&*edited));
}

#[test]
fn without_every_supported_part_is_an_error() {
    let dir = repo();
    let all = run(
        dir.path(),
        &[
            "setup",
            "agent",
            "install",
            "--without",
            "guide,skill,gate,mcp",
        ],
    );
    assert_eq!(all.status.code(), Some(2), "{all:?}");

    // OpenCode has no commit gate, so excluding guide, skill, and mcp leaves nothing.
    let opencode_empty = run(
        dir.path(),
        &[
            "setup",
            "agent",
            "install",
            "--harness",
            "opencode",
            "--without",
            "guide,skill,mcp",
        ],
    );
    assert_eq!(opencode_empty.status.code(), Some(2), "{opencode_empty:?}");
}

#[test]
fn the_human_text_names_each_file_and_each_state() {
    let dir = repo();
    let root = dir.path();
    let text = |args: &[&str]| {
        let output = run(root, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let planned = text(&["setup", "agent", "install", "--dry-run"]);
    assert!(
        planned.contains("Would create .claude/skills/cargo-fallow/SKILL.md\n"),
        "{planned}"
    );
    assert!(planned.contains("Would create .mcp.json\n"), "{planned}");
    assert!(!planned.contains("setup agent status"), "{planned}");
    assert!(!root.join(".claude/skills").exists());
    assert!(!root.join(".mcp.json").exists());

    let installed = text(&["setup", "agent", "install"]);
    assert!(
        installed.contains("Created .codex/hooks/cargo-fallow-gate.sh\n"),
        "{installed}"
    );
    assert!(
        installed.ends_with("\n\nRun `cargo fallow setup agent status` to see the state.\n"),
        "{installed}"
    );

    let status = text(&["setup", "agent", "status"]);
    assert!(status.starts_with("detected: claude, codex\n"), "{status}");
    assert!(status.contains("guide  current: AGENTS.md\n"), "{status}");
    assert!(
        status.contains("skill  current (claude): .claude/skills/cargo-fallow/SKILL.md\n"),
        "{status}"
    );
    assert!(
        status.contains("mcp    current (claude): .mcp.json\n"),
        "{status}"
    );
    assert!(
        status.contains("gate   installed (codex): .codex/hooks/cargo-fallow-gate.sh\n"),
        "{status}"
    );
}

#[test]
fn opencode_and_copilot_install_without_inventing_hooks_or_claude() {
    let dir = bare_repo();
    let root = dir.path();
    write(root, "opencode.json", "{\n  \"theme\": \"dark\"\n}\n");
    write(root, ".github/copilot-instructions.md", "# Copilot\n");
    write(
        root,
        ".mcp.json",
        "{\n  \"mcpServers\": {\n    \"fallow\": {\n      \"command\": \"fallow-mcp\",\n      \"args\": []\n    }\n  }\n}\n",
    );

    let report = json(root, &["setup", "agent", "install", "--format", "json"]);
    let paths: Vec<String> = outcomes(&report)
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(
        paths,
        [
            "AGENTS.md",
            ".agents/skills/cargo-fallow/SKILL.md",
            "opencode.json",
            ".mcp.json",
        ],
        "{report}"
    );
    assert!(!root.join(".claude").exists());
    assert!(!root.join(".codex").exists());

    let opencode: Value = serde_json::from_str(
        &fs::read_to_string(root.join("opencode.json")).expect("read opencode.json"),
    )
    .expect("parse opencode.json");
    assert_eq!(opencode["theme"], "dark");
    assert_eq!(
        opencode["mcp"]["servers"]["cargo-fallow"],
        serde_json::json!({
            "type": "local",
            "command": ["cargo-fallow", "mcp"],
        })
    );

    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".mcp.json")).expect("read .mcp.json"))
            .expect("parse .mcp.json");
    assert_eq!(mcp_json["mcpServers"]["fallow"]["command"], "fallow-mcp");
    assert_eq!(
        mcp_json["mcpServers"]["cargo-fallow"]["command"],
        "cargo-fallow"
    );

    let status = json(root, &["setup", "agent", "status", "--format", "json"]);
    let detected: Vec<&str> = status["detected"]
        .as_array()
        .expect("detected")
        .iter()
        .filter_map(|item| item["harness"].as_str())
        .collect();
    assert_eq!(detected, ["opencode", "copilot"], "{status}");
}

#[test]
fn user_scope_install_status_and_uninstall_use_env_display_paths() {
    let scratch = tempfile::tempdir().expect("scratch cwd without Cargo.toml");
    let home = tempfile::tempdir().expect("fake home");
    let codex_home = tempfile::tempdir().expect("fake codex home");
    let xdg_home = tempfile::tempdir().expect("fake xdg config home");
    let copilot_home = tempfile::tempdir().expect("fake copilot home");
    fs::create_dir_all(home.path().join(".claude")).expect("mkdir .claude");
    fs::create_dir_all(xdg_home.path().join("opencode")).expect("mkdir opencode");
    let env = [
        ("CODEX_HOME", codex_home.path().as_os_str()),
        ("XDG_CONFIG_HOME", xdg_home.path().as_os_str()),
        ("COPILOT_HOME", copilot_home.path().as_os_str()),
    ];
    let run_user = |args: &[&str]| json_with_env(scratch.path(), home.path(), &env, args);

    let dry = run_user(&[
        "setup",
        "agent",
        "install",
        "--user",
        "--dry-run",
        "--format",
        "json",
    ]);
    assert_eq!(dry["scope"], "user", "{dry}");
    assert_eq!(dry["dry_run"], true, "{dry}");
    let dry_paths: Vec<String> = outcomes(&dry).into_iter().map(|(p, _)| p).collect();
    for expected in [
        "~/.claude.json",
        "$CODEX_HOME/config.toml",
        "$XDG_CONFIG_HOME/opencode/opencode.json",
        "$COPILOT_HOME/mcp-config.json",
    ] {
        assert!(
            dry_paths.contains(&expected.to_owned()),
            "{expected}: {dry}"
        );
    }
    assert!(!home.path().join(".claude.json").exists());
    assert!(!codex_home.path().join("config.toml").exists());

    let installed = run_user(&["setup", "agent", "install", "--user", "--format", "json"]);
    assert_eq!(installed["scope"], "user", "{installed}");
    for file in [
        home.path().join(".claude/skills/cargo-fallow/SKILL.md"),
        home.path().join(".agents/skills/cargo-fallow/SKILL.md"),
        home.path().join(".claude.json"),
        codex_home.path().join("config.toml"),
        xdg_home.path().join("opencode/opencode.json"),
        copilot_home.path().join("mcp-config.json"),
    ] {
        assert!(file.is_file(), "missing {}", file.display());
    }

    let status = run_user(&["setup", "agent", "status", "--user", "--format", "json"]);
    assert_eq!(status["scope"], "user", "{status}");
    assert!(
        status.get("guide").is_none() && status.get("gate").is_none(),
        "{status}"
    );
    let mcp_paths: Vec<&str> = status["mcp"]
        .as_array()
        .expect("mcp")
        .iter()
        .filter_map(|e| e["path"].as_str())
        .collect();
    assert_eq!(
        mcp_paths,
        [
            "~/.claude.json",
            "$CODEX_HOME/config.toml",
            "$XDG_CONFIG_HOME/opencode/opencode.json",
            "$COPILOT_HOME/mcp-config.json",
        ],
        "{status}"
    );
    for entry in status["mcp"].as_array().expect("mcp") {
        assert_eq!(entry["state"], "current", "{status}");
    }

    let conflict = run_with_env(
        scratch.path(),
        home.path(),
        &env,
        &[
            "setup",
            "agent",
            "install",
            "--user",
            "--manifest-path",
            "Cargo.toml",
        ],
    );
    assert_eq!(conflict.status.code(), Some(2), "{conflict:?}");

    let removed = run_user(&["setup", "agent", "uninstall", "--user", "--format", "json"]);
    assert_eq!(removed["scope"], "user", "{removed}");
    assert!(!home.path().join(".claude.json").exists());
    assert!(!codex_home.path().join("config.toml").exists());
    assert!(!xdg_home.path().join("opencode/opencode.json").exists());
    assert!(!copilot_home.path().join("mcp-config.json").exists());
}

#[test]
fn selective_uninstall_preserves_shared_files_for_sibling_harnesses() {
    let dir = bare_repo();
    let root = dir.path();
    let home = tempfile::tempdir().expect("isolated home");

    // Claude + Copilot via session env vars: uninstalling Claude keeps AGENTS.md and .mcp.json.
    let claude_copilot = [("CLAUDECODE", "1"), ("COPILOT_CLI", "1")];
    json_with_env(
        root,
        home.path(),
        &claude_copilot,
        &["setup", "agent", "install", "--format", "json"],
    );
    json_with_env(
        root,
        home.path(),
        &claude_copilot,
        &[
            "setup",
            "agent",
            "uninstall",
            "--harness",
            "claude",
            "--format",
            "json",
        ],
    );
    let status = json_with_env(
        root,
        home.path(),
        &claude_copilot,
        &["setup", "agent", "status", "--format", "json"],
    );
    assert_eq!(status["guide"]["state"], "current", "{status}");
    assert_eq!(status["mcp"][3]["state"], "current", "{status}");
    assert_eq!(status["skills"][3]["state"], "current", "{status}");
    assert_eq!(status["skills"][0]["state"], "absent", "{status}");

    // Codex + Copilot via session env vars: uninstalling Codex keeps .agents/skills/ and AGENTS.md.
    let codex_copilot = [("CODEX_THREAD_ID", "1"), ("COPILOT_CLI", "1")];
    json_with_env(
        root,
        home.path(),
        &codex_copilot,
        &["setup", "agent", "install", "--format", "json"],
    );
    json_with_env(
        root,
        home.path(),
        &codex_copilot,
        &[
            "setup",
            "agent",
            "uninstall",
            "--harness",
            "codex",
            "--format",
            "json",
        ],
    );
    let status = json_with_env(
        root,
        home.path(),
        &codex_copilot,
        &["setup", "agent", "status", "--format", "json"],
    );
    assert_eq!(status["guide"]["state"], "current", "{status}");
    assert_eq!(status["skills"][3]["state"], "current", "{status}");
    assert_eq!(status["mcp"][1]["state"], "absent", "{status}");
}

#[test]
fn doctor_warns_on_outdated_mcp_entry() {
    let dir = bare_repo();
    let root = dir.path();
    write(
        root,
        ".codex/config.toml",
        "[mcp_servers.cargo-fallow]\ncommand = \"cargo\"\nargs = [\"fallow\", \"mcp\"]\n",
    );
    let report = json(root, &["doctor", "--format", "json", "--quiet"]);
    let warnings = report["warnings"].as_array().expect("warnings");
    assert!(
        warnings
            .iter()
            .any(|w| w["code"] == "outdated-agent" && w["path"] == ".codex/config.toml"),
        "{report}"
    );
}

/// Unix only: creating a symlink on Windows needs a privilege.
#[cfg(unix)]
#[test]
fn symlinks_escaping_project_or_user_roots_are_refused() {
    let dir = repo();
    let root = dir.path();
    let outside = tempfile::tempdir().expect("outside dir");
    let target = outside.path().join("victim.json");
    fs::write(&target, "{}\n").expect("write victim");
    std::os::unix::fs::symlink(&target, root.join(".mcp.json")).expect("symlink .mcp.json");

    let output = run(
        root,
        &[
            "setup",
            "agent",
            "install",
            "--harness",
            "claude",
            "--without",
            "guide,skill,gate",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(fs::read_to_string(&target).ok().as_deref(), Some("{}\n"));

    // `--user` must also refuse symlinks in `$HOME` (e.g. ~/.codex, ~/.agents, ~/.claude.json).
    let home = tempfile::tempdir().expect("fake home");
    let ext = tempfile::tempdir().expect("external dir");
    std::os::unix::fs::symlink(ext.path(), home.path().join(".codex")).expect("symlink .codex");
    std::os::unix::fs::symlink(ext.path(), home.path().join(".agents")).expect("symlink .agents");
    let ext_claude = ext.path().join("claude.json");
    fs::write(&ext_claude, "{}\n").expect("write ext claude");
    std::os::unix::fs::symlink(&ext_claude, home.path().join(".claude.json"))
        .expect("symlink .claude.json");

    for harness in ["codex", "claude"] {
        let out = run_with_env::<&OsStr>(
            root,
            home.path(),
            &[],
            &["setup", "agent", "install", "--user", "--harness", harness],
        );
        assert_eq!(out.status.code(), Some(2), "{harness}: {out:?}");
    }
    assert!(!ext.path().join("config.toml").exists());
    assert!(!ext.path().join("skills").exists());
    assert_eq!(
        fs::read_to_string(&ext_claude).ok().as_deref(),
        Some("{}\n")
    );
}
