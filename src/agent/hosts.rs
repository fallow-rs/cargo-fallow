//! Capability-based detection of coding-agent harnesses for `setup agent`.
//!
//! A harness matches when a project marker, a user configuration folder, or a
//! session environment variable is present. `AGENTS.md` is shared across
//! harnesses and is never a detection signal.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use serde::Serialize;

use crate::hooks::settings::Harness as GateHarness;

/// A coding-agent harness that `setup agent` configures.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AgentHarness {
    /// Claude Code (`.claude/`, `CLAUDE.md`, `.mcp.json`).
    Claude,
    /// OpenAI Codex (`.codex/`, `.agents/skills/`).
    Codex,
    /// OpenCode (`opencode.json`, `opencode.jsonc`, `.opencode/`).
    Opencode,
    /// GitHub Copilot (`.github/copilot-instructions.md`, `.github/skills/`, `.mcp.json`).
    Copilot,
}

impl AgentHarness {
    /// All supported coding-agent harnesses in display order.
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Opencode, Self::Copilot];

    /// The lowercase name in CLI flags and reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Copilot => "copilot",
        }
    }

    /// The commit-gate harness for this agent, when `PreToolUse` bash hooks exist.
    pub const fn gate_harness(self) -> Option<GateHarness> {
        match self {
            Self::Claude => Some(GateHarness::Claude),
            Self::Codex => Some(GateHarness::Codex),
            Self::Opencode | Self::Copilot => None,
        }
    }

    /// True when this harness reads skills from the shared `.agents/skills/` folder.
    pub const fn uses_neutral_skills_root(self) -> bool {
        matches!(self, Self::Codex | Self::Opencode | Self::Copilot)
    }

    /// Relative skill file path under the install base (project root or `$HOME`).
    pub const fn skill_relative_path(self) -> &'static str {
        match self {
            Self::Claude => ".claude/skills/cargo-fallow/SKILL.md",
            Self::Codex | Self::Opencode | Self::Copilot => ".agents/skills/cargo-fallow/SKILL.md",
        }
    }
}

/// One detected coding-agent harness and the signals that matched it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Detection {
    /// The detected harness.
    pub harness: AgentHarness,
    /// Signals that matched this harness: project paths, home folders, or session variables.
    pub evidence: Vec<String>,
}

/// Resolves the current user home directory from environment variables.
pub fn home_dir() -> Option<PathBuf> {
    home_dir_with(|key| std::env::var_os(key))
}

fn home_dir_with(env_get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let vars: &[&str] = if cfg!(windows) {
        &["USERPROFILE", "HOME"]
    } else {
        &["HOME"]
    };
    vars.iter().find_map(|key| absolute_env_dir(&env_get, key))
}

/// Detects harnesses from the project root, user home folders, and session variables.
pub fn detect(root: &Path, home: Option<&Path>) -> Vec<Detection> {
    detect_with_env(Some(root), home, |key| std::env::var_os(key))
}

/// Detects harnesses from user home folders and session variables only (`--user` scope).
pub fn detect_user(home: Option<&Path>) -> Vec<Detection> {
    detect_with_env(None, home, |key| std::env::var_os(key))
}

fn detect_with_env(
    root: Option<&Path>,
    home: Option<&Path>,
    env_get: impl Fn(&str) -> Option<OsString>,
) -> Vec<Detection> {
    let claude_native = root.is_some_and(has_claude_project_marker);
    let copilot_project = root.is_some_and(has_copilot_project_marker);
    let mut found = Vec::new();
    for harness in AgentHarness::ALL {
        let mut evidence = Vec::new();
        if let Some(root) = root {
            collect_project_evidence(root, harness, claude_native, copilot_project, &mut evidence);
        }
        for (dir, label) in home_signals(harness, home, &env_get) {
            if !dir.is_symlink() && dir.is_dir() {
                evidence.push(label);
            }
        }
        let session = session_signal(harness);
        if env_get(session).is_some_and(|value| !value.is_empty()) {
            evidence.push(format!("${session}"));
        }
        if !evidence.is_empty() {
            found.push(Detection { harness, evidence });
        }
    }
    found
}

fn collect_project_evidence(
    root: &Path,
    harness: AgentHarness,
    claude_native: bool,
    copilot_project: bool,
    evidence: &mut Vec<String>,
) {
    for &(relative, kind) in project_signals(harness) {
        // `.mcp.json` is shared between Claude Code and GitHub Copilot.
        // Ignore it for Claude Code in a Copilot-only repository.
        if harness == AgentHarness::Claude
            && kind == SignalKind::McpJson
            && copilot_project
            && !claude_native
        {
            continue;
        }
        if project_path_hit(root, relative, kind) {
            evidence.push(relative.to_owned());
        }
    }
}

fn has_claude_project_marker(root: &Path) -> bool {
    project_path_hit(root, ".claude", SignalKind::Dir)
        || project_path_hit(root, "CLAUDE.md", SignalKind::File)
}

fn has_copilot_project_marker(root: &Path) -> bool {
    project_signals(AgentHarness::Copilot)
        .iter()
        .any(|&(relative, kind)| project_path_hit(root, relative, kind))
}

fn codex_user_dir(
    home: Option<&Path>,
    env_get: impl Fn(&str) -> Option<OsString>,
) -> Option<(PathBuf, String)> {
    if let Some(dir) = absolute_env_dir(&env_get, "CODEX_HOME") {
        return Some((dir, "$CODEX_HOME".to_owned()));
    }
    home.map(|h| (h.join(".codex"), "~/.codex".to_owned()))
}

fn opencode_user_dir(
    home: Option<&Path>,
    env_get: impl Fn(&str) -> Option<OsString>,
) -> Option<(PathBuf, String)> {
    if let Some(xdg) = absolute_env_dir(&env_get, "XDG_CONFIG_HOME") {
        return Some((xdg.join("opencode"), "$XDG_CONFIG_HOME/opencode".to_owned()));
    }
    home.map(|h| {
        (
            h.join(".config").join("opencode"),
            "~/.config/opencode".to_owned(),
        )
    })
}

fn copilot_user_dir(
    home: Option<&Path>,
    env_get: impl Fn(&str) -> Option<OsString>,
) -> Option<(PathBuf, String)> {
    if let Some(dir) = absolute_env_dir(&env_get, "COPILOT_HOME") {
        return Some((dir, "$COPILOT_HOME".to_owned()));
    }
    home.map(|h| (h.join(".copilot"), "~/.copilot".to_owned()))
}

fn resolves_outside_root(root: &Path, path: &Path) -> bool {
    let Ok(canon_root) = crate::fsio::canonical(root) else {
        return true;
    };
    let Some(resolved) = crate::fsio::resolve(path) else {
        return true;
    };
    !resolved.starts_with(&canon_root)
}

/// Returns an absolute path from environment variable `var`, ignoring unset, empty, or relative values.
pub fn absolute_env_dir(env_get: &impl Fn(&str) -> Option<OsString>, var: &str) -> Option<PathBuf> {
    let raw = env_get(var)?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

fn project_path_hit(root: &Path, relative: &str, kind: SignalKind) -> bool {
    let path = root.join(relative);
    if resolves_outside_root(root, &path) {
        return false;
    }
    match kind {
        SignalKind::Dir => path.is_dir(),
        SignalKind::File => path.is_file(),
        SignalKind::McpJson => super::mcp::mcp_json_has_non_cargo_fallow_servers(&path),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalKind {
    Dir,
    File,
    /// A `.mcp.json` with at least one server other than `cargo-fallow`.
    McpJson,
}

const fn project_signals(harness: AgentHarness) -> &'static [(&'static str, SignalKind)] {
    match harness {
        AgentHarness::Claude => &[
            (".claude", SignalKind::Dir),
            ("CLAUDE.md", SignalKind::File),
            (".mcp.json", SignalKind::McpJson),
        ],
        AgentHarness::Codex => &[(".codex", SignalKind::Dir)],
        AgentHarness::Opencode => &[
            ("opencode.json", SignalKind::File),
            ("opencode.jsonc", SignalKind::File),
            (".opencode", SignalKind::Dir),
        ],
        AgentHarness::Copilot => &[
            (".github/copilot-instructions.md", SignalKind::File),
            (".github/skills", SignalKind::Dir),
        ],
    }
}

fn home_signals(
    harness: AgentHarness,
    home: Option<&Path>,
    env_get: &impl Fn(&str) -> Option<OsString>,
) -> Vec<(PathBuf, String)> {
    match harness {
        AgentHarness::Claude => {
            home.map_or_default(|h| vec![(h.join(".claude"), "~/.claude".to_owned())])
        }
        AgentHarness::Codex => codex_user_dir(home, env_get).into_iter().collect(),
        AgentHarness::Opencode => opencode_user_dir(home, env_get).into_iter().collect(),
        AgentHarness::Copilot => copilot_user_dir(home, env_get).into_iter().collect(),
    }
}

const fn session_signal(harness: AgentHarness) -> &'static str {
    match harness {
        AgentHarness::Claude => "CLAUDECODE",
        AgentHarness::Codex => "CODEX_THREAD_ID",
        AgentHarness::Opencode => "OPENCODE",
        AgentHarness::Copilot => "COPILOT_CLI",
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().expect("create temporary directory")
    }

    #[test]
    fn agents_md_alone_detects_no_harness() {
        let root = temp();
        fs::write(root.path().join("AGENTS.md"), "# Agents\n").expect("write AGENTS.md");
        let found = detect_with_env(Some(root.path()), None, |_| None);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn copilot_only_project_with_mcp_json_does_not_fabricate_claude() {
        let root = temp();
        fs::create_dir_all(root.path().join(".github")).expect("create .github");
        fs::write(
            root.path().join(".github/copilot-instructions.md"),
            "# Copilot\n",
        )
        .expect("write copilot instructions");
        fs::write(
            root.path().join(".mcp.json"),
            r#"{"mcpServers":{"other":{"command":"other"}}}"#,
        )
        .expect("write .mcp.json");

        let found = detect_with_env(Some(root.path()), None, |_| None);
        let harnesses: Vec<AgentHarness> = found.iter().map(|d| d.harness).collect();
        assert_eq!(harnesses, vec![AgentHarness::Copilot], "{found:?}");

        // Adding a native Claude marker lets `.mcp.json` count for Claude too.
        fs::write(root.path().join("CLAUDE.md"), "# Claude\n").expect("write CLAUDE.md");
        let found = detect_with_env(Some(root.path()), None, |_| None);
        let harnesses: Vec<AgentHarness> = found.iter().map(|d| d.harness).collect();
        assert_eq!(
            harnesses,
            vec![AgentHarness::Claude, AgentHarness::Copilot],
            "{found:?}"
        );
    }

    #[test]
    fn detects_project_home_and_session_signals_for_all_four_harnesses() {
        let root = temp();
        let home = temp();
        let codex_home = temp();
        let xdg = temp();
        let copilot_home = temp();

        fs::create_dir_all(home.path().join(".claude")).expect("create .claude");
        fs::create_dir_all(xdg.path().join("opencode")).expect("create xdg opencode");
        fs::write(root.path().join("opencode.json"), "{}").expect("write opencode.json");

        let mut env: BTreeMap<&str, OsString> = BTreeMap::new();
        env.insert("CODEX_HOME", codex_home.path().as_os_str().to_owned());
        env.insert("XDG_CONFIG_HOME", xdg.path().as_os_str().to_owned());
        env.insert("COPILOT_HOME", copilot_home.path().as_os_str().to_owned());
        env.insert("CLAUDECODE", OsString::from("1"));
        env.insert("COPILOT_CLI", OsString::from("1"));

        let found = detect_with_env(Some(root.path()), Some(home.path()), |key| {
            env.get(key).cloned()
        });
        assert_eq!(found.len(), 4, "{found:?}");
        assert_eq!(found[0].harness, AgentHarness::Claude);
        assert!(found[0].evidence.contains(&"~/.claude".to_owned()));
        assert!(found[0].evidence.contains(&"$CLAUDECODE".to_owned()));
        assert_eq!(found[1].harness, AgentHarness::Codex);
        assert!(found[1].evidence.contains(&"$CODEX_HOME".to_owned()));
        assert_eq!(found[2].harness, AgentHarness::Opencode);
        assert!(found[2].evidence.contains(&"opencode.json".to_owned()));
        assert!(
            found[2]
                .evidence
                .contains(&"$XDG_CONFIG_HOME/opencode".to_owned())
        );
        assert_eq!(found[3].harness, AgentHarness::Copilot);
        assert!(found[3].evidence.contains(&"$COPILOT_HOME".to_owned()));
        assert!(found[3].evidence.contains(&"$COPILOT_CLI".to_owned()));
    }

    #[test]
    fn relative_env_dir_overrides_are_ignored() {
        let home = temp();
        fs::create_dir_all(home.path().join(".codex")).expect("create .codex");
        let (dir, label) = codex_user_dir(Some(home.path()), |key| {
            (key == "CODEX_HOME").then(|| OsString::from("relative/codex"))
        })
        .expect("fallback to home");
        assert_eq!(dir, home.path().join(".codex"));
        assert_eq!(label, "~/.codex");
    }

    /// Unix only: creating a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn symlink_marker_pointing_outside_root_is_ignored() {
        let root = temp();
        let outside = temp();
        std::os::unix::fs::symlink(outside.path(), root.path().join(".claude"))
            .expect("create symlink");
        std::os::unix::fs::symlink(outside.path(), root.path().join(".opencode"))
            .expect("create symlink");
        let found = detect_with_env(Some(root.path()), None, |_| None);
        assert!(found.is_empty(), "{found:?}");
    }
}
