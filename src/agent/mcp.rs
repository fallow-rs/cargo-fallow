//! MCP server registration for `setup agent`.
//!
//! Registers `cargo-fallow mcp` under the server key `"cargo-fallow"` so it
//! coexists with fallow for JavaScript (`"fallow"`). Preserves unrelated
//! servers, formatting, and TOML comments via `toml_edit`, and refuses to
//! overwrite a customized `"cargo-fallow"` entry without `--force`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table};

use crate::fsio::Mode;
use crate::hooks::files::{Outcome, read_error, write_error};
use crate::hooks::report::refuse_links;

use super::hosts::{self, AgentHarness};

const SERVER_KEY: &str = "cargo-fallow";

const COMMAND: &str = "cargo-fallow";
const ARG_MCP: &str = "mcp";
const MAX_KEPT_INDENT: usize = 8;

/// The state of a harness MCP registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpState {
    /// Registered with the current managed shape.
    Current,
    /// Registered with an older managed `cargo-fallow` shape.
    Outdated,
    /// Present with custom user settings or an unsupported file structure.
    Edited,
    /// Not registered.
    Absent,
}

impl McpState {
    /// The state name in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Edited => "edited",
            Self::Absent => "absent",
        }
    }
}

/// The state of the MCP server registration of one harness.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct McpStatus {
    /// `claude`, `codex`, `opencode` or `copilot`.
    pub harness: &'static str,
    /// The config file path, relative to the install root, `~/...`, or `$ENV/...` in `--user` scope.
    pub path: String,
    /// `current`, `outdated`, `edited` or `absent`.
    pub state: &'static str,
}

/// A validated MCP configuration target path and its display form.
#[derive(Debug, Clone)]
pub struct TargetPath {
    /// Base directory that owns `relative` (project root, `$HOME`, or an env override root).
    pub root: PathBuf,
    /// Path relative to `root`.
    pub relative: PathBuf,
    /// Full path (`root.join(&relative)`).
    pub full: PathBuf,
    /// Display path (project-relative, `~/...`, or `$ENV/...`).
    pub display: String,
}

impl TargetPath {
    fn new(root: PathBuf, relative: &str, display: String) -> Result<Self, String> {
        let rel = PathBuf::from(relative);
        refuse_links(&root, &rel).map_err(|_| {
            format!(
                "{display} or one of its folders is a symbolic link. Remove the link, then run the command again."
            )
        })?;
        let full = root.join(&rel);
        Ok(Self {
            root,
            relative: rel,
            full,
            display,
        })
    }

    /// Sibling `opencode.jsonc` target when `opencode.json` is absent.
    fn opencode_jsonc_sibling(&self) -> Result<Self, String> {
        let rel = self.relative.with_file_name("opencode.jsonc");
        let display = self.display.strip_suffix("opencode.json").map_or_else(
            || "opencode.jsonc".to_owned(),
            |p| format!("{p}opencode.jsonc"),
        );
        refuse_links(&self.root, &rel).map_err(|_| {
            format!(
                "{display} or one of its folders is a symbolic link. Remove the link, then run the command again."
            )
        })?;
        let full = self.root.join(&rel);
        Ok(Self {
            root: self.root.clone(),
            relative: rel,
            full,
            display,
        })
    }
}

/// Target MCP config path for `harness` in project or `--user` scope.
pub fn target_path(
    root: Option<&Path>,
    home: Option<&Path>,
    harness: AgentHarness,
    user: bool,
) -> Result<TargetPath, String> {
    target_path_with_env(root, home, harness, user, |key| std::env::var_os(key))
}

fn target_path_with_env(
    root: Option<&Path>,
    home: Option<&Path>,
    harness: AgentHarness,
    user: bool,
    env_get: impl Fn(&str) -> Option<OsString>,
) -> Result<TargetPath, String> {
    if !user {
        let root = root.ok_or_else(|| "project root is missing".to_owned())?;
        let rel = project_relative_path(harness);
        return TargetPath::new(root.to_path_buf(), rel, rel.to_owned());
    }
    let missing_home =
        || "cannot resolve the user home directory. Set $HOME or remove --user.".to_owned();
    match harness {
        AgentHarness::Claude => {
            let h = home.ok_or_else(missing_home)?;
            TargetPath::new(h.to_path_buf(), ".claude.json", "~/.claude.json".to_owned())
        }
        AgentHarness::Codex => {
            if let Some(dir) = hosts::absolute_env_dir(&env_get, "CODEX_HOME") {
                TargetPath::new(dir, "config.toml", "$CODEX_HOME/config.toml".to_owned())
            } else {
                let h = home.ok_or_else(missing_home)?;
                TargetPath::new(
                    h.to_path_buf(),
                    ".codex/config.toml",
                    "~/.codex/config.toml".to_owned(),
                )
            }
        }
        AgentHarness::Opencode => {
            if let Some(xdg) = hosts::absolute_env_dir(&env_get, "XDG_CONFIG_HOME") {
                TargetPath::new(
                    xdg,
                    "opencode/opencode.json",
                    "$XDG_CONFIG_HOME/opencode/opencode.json".to_owned(),
                )
            } else {
                let h = home.ok_or_else(missing_home)?;
                TargetPath::new(
                    h.to_path_buf(),
                    ".config/opencode/opencode.json",
                    "~/.config/opencode/opencode.json".to_owned(),
                )
            }
        }
        AgentHarness::Copilot => {
            if let Some(dir) = hosts::absolute_env_dir(&env_get, "COPILOT_HOME") {
                TargetPath::new(
                    dir,
                    "mcp-config.json",
                    "$COPILOT_HOME/mcp-config.json".to_owned(),
                )
            } else {
                let h = home.ok_or_else(missing_home)?;
                TargetPath::new(
                    h.to_path_buf(),
                    ".copilot/mcp-config.json",
                    "~/.copilot/mcp-config.json".to_owned(),
                )
            }
        }
    }
}

/// Relative MCP config path in project scope.
pub const fn project_relative_path(harness: AgentHarness) -> &'static str {
    match harness {
        AgentHarness::Claude | AgentHarness::Copilot => ".mcp.json",
        AgentHarness::Codex => ".codex/config.toml",
        AgentHarness::Opencode => "opencode.json",
    }
}

/// True when `path` is a `.mcp.json` containing at least one server other than `cargo-fallow`.
pub fn mcp_json_has_non_cargo_fallow_servers(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(Value::Object(map)) = serde_json::from_str(&text) else {
        return false;
    };
    map.get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|servers| servers.keys().any(|key| key != SERVER_KEY))
}

/// Installs the `cargo-fallow` MCP entry for `harness`. Returns the actual display path and outcome.
pub fn install(
    target: &TargetPath,
    harness: AgentHarness,
    force: bool,
    dry_run: bool,
) -> Result<(String, Outcome), String> {
    match harness {
        AgentHarness::Claude | AgentHarness::Copilot => {
            let outcome = merge_json_mcp_servers(&target.full, true, force, dry_run)?;
            Ok((target.display.clone(), outcome))
        }
        AgentHarness::Codex => {
            let outcome = merge_codex_toml(&target.full, true, force, dry_run)?;
            Ok((target.display.clone(), outcome))
        }
        AgentHarness::Opencode => merge_opencode_json(target, true, force, dry_run),
    }
}

/// Removes the `cargo-fallow` MCP entry for `harness`. Returns the actual display path and outcome.
pub fn uninstall(
    target: &TargetPath,
    harness: AgentHarness,
    force: bool,
    dry_run: bool,
) -> Result<(String, Outcome), String> {
    match harness {
        AgentHarness::Claude | AgentHarness::Copilot => {
            let outcome = merge_json_mcp_servers(&target.full, false, force, dry_run)?;
            Ok((target.display.clone(), outcome))
        }
        AgentHarness::Codex => {
            let outcome = merge_codex_toml(&target.full, false, force, dry_run)?;
            Ok((target.display.clone(), outcome))
        }
        AgentHarness::Opencode => merge_opencode_json(target, false, force, dry_run),
    }
}

/// Inspects the MCP registration state for `harness` and returns the effective display path and state.
pub fn status_for(target: &TargetPath, harness: AgentHarness) -> (String, McpState) {
    match harness {
        AgentHarness::Claude | AgentHarness::Copilot => (
            target.display.clone(),
            inspect_json_mcp_servers(&target.full),
        ),
        AgentHarness::Codex => (target.display.clone(), inspect_codex_toml(&target.full)),
        AgentHarness::Opencode => inspect_opencode(target),
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(read_error(path, &err)),
    }
}

fn write_config(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| write_error(parent, &err))?;
    }
    crate::fsio::write_owned(path, text.as_bytes(), Mode::Keep)
        .map_err(|err| write_error(path, &err))
}

fn remove_empty_file(path: &Path, dry_run: bool) -> Result<Outcome, String> {
    if !dry_run {
        fs::remove_file(path).map_err(|err| write_error(path, &err))?;
    }
    Ok(Outcome::Removed)
}

/// Preserves indentation and trailing newline of an existing JSON file.
struct JsonStyle {
    indent: Vec<u8>,
    trailing_newline: bool,
}

impl JsonStyle {
    fn detect(text: &str) -> Self {
        let indent = text
            .lines()
            .find_map(|line| {
                let width = line.len() - line.trim_start_matches([' ', '\t']).len();
                (width > 0 && width < line.len()).then_some(&line[..width])
            })
            .filter(|ws| ws.len() <= MAX_KEPT_INDENT)
            .unwrap_or("  ")
            .as_bytes()
            .to_vec();
        Self {
            indent,
            trailing_newline: text.is_empty() || text.ends_with('\n'),
        }
    }

    fn default_style() -> Self {
        Self {
            indent: b"  ".to_vec(),
            trailing_newline: true,
        }
    }

    fn render(&self, value: &Value) -> Result<String, String> {
        let indent = if self.indent.is_empty() {
            b"  ".as_slice()
        } else {
            self.indent.as_slice()
        };
        let mut buf = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(indent);
        let mut serializer = serde_json::Serializer::with_formatter(&mut buf, formatter);
        serde::Serialize::serialize(value, &mut serializer).map_err(|err| err.to_string())?;
        let mut text = String::from_utf8(buf).map_err(|err| err.to_string())?;
        if self.trailing_newline {
            text.push('\n');
        }
        Ok(text)
    }
}

fn canonical_stdio_entry() -> Value {
    json!({
        "type": "stdio",
        "command": COMMAND,
        "args": [ARG_MCP],
    })
}

fn canonical_opencode_entry() -> Value {
    json!({
        "type": "local",
        "command": [COMMAND, ARG_MCP],
    })
}

/// Returns `Some(true)` for the exact canonical command, `Some(false)` for a
/// managed legacy command (`cargo fallow mcp`), and `None` for custom or
/// pinned executable paths.
fn classify_managed_command(command: &str, args: &[String]) -> Option<bool> {
    if command == COMMAND && args == [ARG_MCP] {
        return Some(true);
    }
    if command == "cargo" && args == ["fallow", ARG_MCP] {
        return Some(false);
    }
    None
}

fn parse_json_string_args(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn classify_stdio_entry(entry: &Value) -> McpState {
    let Some(obj) = entry.as_object() else {
        return McpState::Edited;
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "command" | "args"))
    {
        return McpState::Edited;
    }
    if let Some(kind) = obj.get("type")
        && kind.as_str() != Some("stdio")
    {
        return McpState::Edited;
    }
    let Some(command) = obj.get("command").and_then(Value::as_str) else {
        return McpState::Edited;
    };
    let Some(args) = parse_json_string_args(obj.get("args")) else {
        return McpState::Edited;
    };
    match classify_managed_command(command, &args) {
        Some(true) if obj.get("type").and_then(Value::as_str) == Some("stdio") => McpState::Current,
        Some(_) => McpState::Outdated,
        None => McpState::Edited,
    }
}

fn inspect_json_mcp_servers(path: &Path) -> McpState {
    let Ok(Some(text)) = read_optional(path) else {
        return McpState::Absent;
    };
    if text.trim().is_empty() {
        return McpState::Absent;
    }
    if check_json_safety(path, &text).is_err() {
        return McpState::Edited;
    }
    let Ok(Value::Object(map)) = serde_json::from_str(&text) else {
        return McpState::Edited;
    };
    let Some(servers) = map.get("mcpServers") else {
        return McpState::Absent;
    };
    let Some(servers_obj) = servers.as_object() else {
        return McpState::Edited;
    };
    servers_obj
        .get(SERVER_KEY)
        .map_or(McpState::Absent, classify_stdio_entry)
}

fn parse_json_object(path: &Path, text: &str) -> Result<Map<String, Value>, String> {
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    check_json_safety(path, text)?;
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(format!(
            "{} is not a valid JSON object. Fix the file, then run the command again.",
            path.display()
        )),
    }
}

/// Validates that `text` has no duplicate object keys and no integers that
/// `serde_json` would silently round to `f64`.
fn check_json_safety(path: &Path, text: &str) -> Result<(), String> {
    let mut parser = JsonSafetyScanner { path, text, pos: 0 };
    parser.skip_ws();
    if parser.pos >= text.len() {
        return Ok(());
    }
    parser.scan_value()
}

struct JsonSafetyScanner<'a> {
    path: &'a Path,
    text: &'a str,
    pos: usize,
}

impl JsonSafetyScanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn scan_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.scan_object(),
            Some(b'[') => self.scan_array(),
            Some(b'"') => self.scan_string().map(|_| ()),
            Some(b'-' | b'0'..=b'9') => self.scan_number(),
            Some(_) => {
                self.scan_literal();
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn scan_object(&mut self) -> Result<(), String> {
        self.pos += 1;
        let mut keys = BTreeSet::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(());
            }
            if self.peek() != Some(b'"') {
                return Ok(());
            }
            let key = self.scan_string()?;
            if !keys.insert(key.clone()) {
                return Err(format!(
                    "{} has duplicate JSON key `{key}`. Fix the file, then run the command again.",
                    self.path.display()
                ));
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Ok(());
            }
            self.pos += 1;
            self.scan_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }
    }

    fn scan_array(&mut self) -> Result<(), String> {
        self.pos += 1;
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(());
            }
            self.scan_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }
    }

    fn scan_string(&mut self) -> Result<String, String> {
        let start = self.pos;
        self.pos += 1;
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'\\' && self.pos < self.text.len() {
                self.pos += 1;
            } else if b == b'"' {
                let raw = &self.text[start..self.pos];
                return serde_json::from_str::<String>(raw).map_err(|_| {
                    format!(
                        "{} is not a valid JSON object. Fix the file, then run the command again.",
                        self.path.display()
                    )
                });
            }
        }
        Ok(String::new())
    }

    fn scan_number(&mut self) -> Result<(), String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let raw = &self.text[start..self.pos];
        let is_integer = !raw.contains(['.', 'e', 'E']);
        if is_integer && raw.parse::<i64>().is_err() && raw.parse::<u64>().is_err() {
            return Err(format!(
                "{} contains JSON integer `{raw}` that cannot be rewritten without losing precision. Edit the file by hand.",
                self.path.display()
            ));
        }
        Ok(())
    }

    fn scan_literal(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_alphabetic() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }
}

fn merge_json_mcp_servers(
    path: &Path,
    install: bool,
    force: bool,
    dry_run: bool,
) -> Result<Outcome, String> {
    let Some(existing_text) = read_optional(path)? else {
        return create_json_mcp_servers(path, install, dry_run);
    };
    let style = JsonStyle::detect(&existing_text);
    let mut map = parse_json_object(path, &existing_text)?;
    let before = style.render(&Value::Object(map.clone()))?;
    validate_mcp_servers_object(path, &map)?;
    if !force && json_entry_is_edited(&map) {
        return Ok(Outcome::Kept);
    }
    if install {
        upsert_json_mcp_server(&mut map);
    } else if !remove_json_mcp_server(&mut map) {
        return Ok(Outcome::NotPresent);
    } else if map.is_empty() {
        return remove_empty_file(path, dry_run);
    }
    let after = style.render(&Value::Object(map))?;
    if after == before {
        return Ok(Outcome::Unchanged);
    }
    if !dry_run {
        write_config(path, &after)?;
    }
    Ok(Outcome::Updated)
}

fn create_json_mcp_servers(path: &Path, install: bool, dry_run: bool) -> Result<Outcome, String> {
    if !install {
        return Ok(Outcome::NotPresent);
    }
    let doc = json!({ "mcpServers": { SERVER_KEY: canonical_stdio_entry() } });
    let rendered = JsonStyle::default_style().render(&doc)?;
    if !dry_run {
        write_config(path, &rendered)?;
    }
    Ok(Outcome::Created)
}

fn validate_mcp_servers_object(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    if map.get("mcpServers").is_some_and(|s| !s.is_object()) {
        return Err(format!(
            "{} has a `mcpServers` value that is not an object. Fix the file, then run the command again.",
            path.display()
        ));
    }
    Ok(())
}

fn json_entry_is_edited(map: &Map<String, Value>) -> bool {
    map.get("mcpServers")
        .and_then(|s| s.get(SERVER_KEY))
        .is_some_and(|entry| classify_stdio_entry(entry) == McpState::Edited)
}

fn upsert_json_mcp_server(map: &mut Map<String, Value>) {
    let servers = map
        .entry("mcpServers".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(servers_obj) = servers.as_object_mut() {
        servers_obj.insert(SERVER_KEY.to_owned(), canonical_stdio_entry());
    }
}

fn remove_json_mcp_server(map: &mut Map<String, Value>) -> bool {
    let Some(servers_obj) = map.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return false;
    };
    if servers_obj.shift_remove(SERVER_KEY).is_none() {
        return false;
    }
    if servers_obj.is_empty() {
        map.shift_remove("mcpServers");
    }
    true
}

fn classify_opencode_entry(entry: &Value, is_v2: bool) -> McpState {
    let Some(obj) = entry.as_object() else {
        return McpState::Edited;
    };
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "command" | "enabled"))
    {
        return McpState::Edited;
    }
    if obj.get("type").and_then(Value::as_str) != Some("local") {
        return McpState::Edited;
    }
    if let Some(enabled) = obj.get("enabled")
        && enabled.as_bool() != Some(true)
    {
        return McpState::Edited;
    }
    let Some(words) = parse_json_string_args(obj.get("command")) else {
        return McpState::Edited;
    };
    let Some((command, args)) = words.split_first() else {
        return McpState::Edited;
    };
    match classify_managed_command(command, args) {
        Some(true) if is_v2 && !obj.contains_key("enabled") => McpState::Current,
        Some(_) => McpState::Outdated,
        None => McpState::Edited,
    }
}

fn inspect_opencode_value(value: &Value) -> McpState {
    let Some(map) = value.as_object() else {
        return McpState::Edited;
    };
    let Some(mcp) = map.get("mcp") else {
        return McpState::Absent;
    };
    let Some(mcp_obj) = mcp.as_object() else {
        return McpState::Edited;
    };
    let servers = mcp_obj.get("servers");
    if servers.is_some_and(|s| !s.is_object()) {
        return McpState::Edited;
    }
    let v2 = servers
        .and_then(Value::as_object)
        .and_then(|s| s.get(SERVER_KEY));
    let v1 = mcp_obj.get(SERVER_KEY);
    match (v2, v1) {
        (Some(_), Some(_)) => McpState::Edited,
        (Some(entry), None) => classify_opencode_entry(entry, true),
        (None, Some(entry)) => classify_opencode_entry(entry, false),
        (None, None) => McpState::Absent,
    }
}

fn inspect_opencode(target: &TargetPath) -> (String, McpState) {
    if let Ok(Some(text)) = read_optional(&target.full) {
        if text.trim().is_empty() {
            return (target.display.clone(), McpState::Absent);
        }
        if check_json_safety(&target.full, &text).is_err() {
            return (target.display.clone(), McpState::Edited);
        }
        let state = serde_json::from_str::<Value>(&text)
            .map_or(McpState::Edited, |val| inspect_opencode_value(&val));
        return (target.display.clone(), state);
    }
    if let Ok(jsonc) = target.opencode_jsonc_sibling()
        && let Ok(Some(text)) = read_optional(&jsonc.full)
    {
        let stripped = strip_jsonc(&text);
        let state = if check_json_safety(&jsonc.full, &stripped).is_err() {
            McpState::Edited
        } else {
            serde_json::from_str::<Value>(&stripped)
                .map_or(McpState::Edited, |val| inspect_opencode_value(&val))
        };
        return (jsonc.display, state);
    }
    (target.display.clone(), McpState::Absent)
}

fn merge_opencode_json(
    target: &TargetPath,
    install: bool,
    force: bool,
    dry_run: bool,
) -> Result<(String, Outcome), String> {
    let existing = read_optional(&target.full)?;
    if existing.is_none() {
        let jsonc = target.opencode_jsonc_sibling()?;
        if jsonc.full.is_file() {
            return handle_opencode_jsonc(&jsonc, install);
        }
    }
    let Some(existing_text) = existing else {
        if !install {
            return Ok((target.display.clone(), Outcome::NotPresent));
        }
        let doc = json!({ "mcp": { "servers": { SERVER_KEY: canonical_opencode_entry() } } });
        let rendered = JsonStyle::default_style().render(&doc)?;
        if !dry_run {
            write_config(&target.full, &rendered)?;
        }
        return Ok((target.display.clone(), Outcome::Created));
    };
    let style = JsonStyle::detect(&existing_text);
    let mut map = parse_json_object(&target.full, &existing_text)?;
    let before = style.render(&Value::Object(map.clone()))?;
    validate_opencode_structure(&target.full, &map)?;
    if !force && inspect_opencode_value(&Value::Object(map.clone())) == McpState::Edited {
        return Ok((target.display.clone(), Outcome::Kept));
    }
    if install {
        upsert_opencode_entry(&mut map);
    } else if !remove_opencode_entry(&mut map) {
        return Ok((target.display.clone(), Outcome::NotPresent));
    } else if map.is_empty() {
        return remove_empty_file(&target.full, dry_run).map(|o| (target.display.clone(), o));
    }
    let after = style.render(&Value::Object(map))?;
    if after == before {
        return Ok((target.display.clone(), Outcome::Unchanged));
    }
    if !dry_run {
        write_config(&target.full, &after)?;
    }
    Ok((target.display.clone(), Outcome::Updated))
}

fn handle_opencode_jsonc(jsonc: &TargetPath, install: bool) -> Result<(String, Outcome), String> {
    let text = read_optional(&jsonc.full)?.unwrap_or_default();
    let stripped = strip_jsonc(&text);
    let state = serde_json::from_str::<Value>(&stripped)
        .map_or(McpState::Edited, |val| inspect_opencode_value(&val));
    if install && state == McpState::Current {
        return Ok((jsonc.display.clone(), Outcome::Unchanged));
    }
    if !install && state == McpState::Absent {
        return Ok((jsonc.display.clone(), Outcome::NotPresent));
    }
    let action = if install {
        "Add `\"cargo-fallow\": { \"type\": \"local\", \"command\": [\"cargo-fallow\", \"mcp\"] }` under `mcp.servers` by hand, or pass `--without mcp`."
    } else {
        "Remove `cargo-fallow` from `mcp.servers` by hand, or pass `--without mcp`."
    };
    Err(format!(
        "cargo-fallow does not edit {} to preserve comments. {action}",
        jsonc.display
    ))
}

fn validate_opencode_structure(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    if let Some(mcp) = map.get("mcp") {
        let Some(mcp_obj) = mcp.as_object() else {
            return Err(format!(
                "{} has a `mcp` value that is not an object. Fix the file, then run the command again.",
                path.display()
            ));
        };
        if mcp_obj.get("servers").is_some_and(|s| !s.is_object()) {
            return Err(format!(
                "{} has a `mcp.servers` value that is not an object. Fix the file, then run the command again.",
                path.display()
            ));
        }
    }
    Ok(())
}

fn upsert_opencode_entry(map: &mut Map<String, Value>) {
    let mcp = map
        .entry("mcp".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(mcp_obj) = mcp.as_object_mut() {
        // Migrate any legacy v1 entry to v2 `mcp.servers.cargo-fallow`.
        mcp_obj.shift_remove(SERVER_KEY);
        let servers = mcp_obj
            .entry("servers".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(servers_obj) = servers.as_object_mut() {
            servers_obj.insert(SERVER_KEY.to_owned(), canonical_opencode_entry());
        }
    }
}

fn remove_opencode_entry(map: &mut Map<String, Value>) -> bool {
    let Some(mcp_obj) = map.get_mut("mcp").and_then(Value::as_object_mut) else {
        return false;
    };
    let removed_v1 = mcp_obj.shift_remove(SERVER_KEY).is_some();
    let removed_v2 = mcp_obj
        .get_mut("servers")
        .and_then(Value::as_object_mut)
        .is_some_and(|servers| servers.shift_remove(SERVER_KEY).is_some());
    if !removed_v1 && !removed_v2 {
        return false;
    }
    if mcp_obj
        .get("servers")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        mcp_obj.shift_remove("servers");
    }
    if mcp_obj.is_empty() {
        map.shift_remove("mcp");
    }
    true
}

fn classify_codex_entry(entry: &Item) -> McpState {
    let Some(table) = entry.as_table_like() else {
        return McpState::Edited;
    };
    if table
        .iter()
        .any(|(key, _)| !matches!(key, "command" | "args"))
    {
        return McpState::Edited;
    }
    let Some(command) = table.get("command").and_then(Item::as_str) else {
        return McpState::Edited;
    };
    let Some(args) = table.get("args").and_then(Item::as_array).and_then(|arr| {
        arr.iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
    }) else {
        return McpState::Edited;
    };
    match classify_managed_command(command, &args) {
        Some(true) => McpState::Current,
        Some(false) => McpState::Outdated,
        None => McpState::Edited,
    }
}

fn inspect_codex_toml(path: &Path) -> McpState {
    let Ok(Some(text)) = read_optional(path) else {
        return McpState::Absent;
    };
    if text.trim().is_empty() {
        return McpState::Absent;
    }
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return McpState::Edited;
    };
    let Some(servers) = doc.get("mcp_servers") else {
        return McpState::Absent;
    };
    let Some(table) = servers.as_table_like() else {
        return McpState::Edited;
    };
    table
        .get(SERVER_KEY)
        .map_or(McpState::Absent, classify_codex_entry)
}

fn parse_codex_toml(path: &Path, text: &str) -> Result<DocumentMut, String> {
    let doc: DocumentMut = text.parse().map_err(|_| {
        format!(
            "{} is not valid TOML. Fix the file, then run the command again.",
            path.display()
        )
    })?;
    if doc
        .get("mcp_servers")
        .is_some_and(|s| s.as_table_like().is_none())
    {
        return Err(format!(
            "{} has a `mcp_servers` value that is not a table. Fix the file, then run the command again.",
            path.display()
        ));
    }
    Ok(doc)
}

fn merge_codex_toml(
    path: &Path,
    install: bool,
    force: bool,
    dry_run: bool,
) -> Result<Outcome, String> {
    let existing = read_optional(path)?;
    let existed = existing.is_some();
    if !existed && !install {
        return Ok(Outcome::NotPresent);
    }
    let before = existing.unwrap_or_default();
    let mut doc = parse_codex_toml(path, &before)?;
    let current_state = doc
        .get("mcp_servers")
        .and_then(|s| s.get(SERVER_KEY))
        .map(classify_codex_entry);
    if !force && current_state == Some(McpState::Edited) {
        return Ok(Outcome::Kept);
    }
    if install {
        if current_state == Some(McpState::Current) {
            return Ok(Outcome::Unchanged);
        }
        upsert_codex_entry(&mut doc);
    } else if !remove_codex_entry(&mut doc) {
        return Ok(Outcome::NotPresent);
    } else if doc.to_string().trim().is_empty() {
        return remove_empty_file(path, dry_run);
    }
    let after = doc.to_string();
    if existed && after == before {
        return Ok(Outcome::Unchanged);
    }
    if !dry_run {
        write_config(path, &after)?;
    }
    Ok(if existed {
        Outcome::Updated
    } else {
        Outcome::Created
    })
}

fn upsert_codex_entry(doc: &mut DocumentMut) {
    let servers = doc.entry("mcp_servers").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    if let Some(table) = servers.as_table_like_mut() {
        let mut entry = Table::new();
        entry.insert("command", toml_edit::value(COMMAND));
        let mut args = Array::new();
        args.push(ARG_MCP);
        entry.insert("args", toml_edit::value(args));
        table.insert(SERVER_KEY, Item::Table(entry));
    }
}

fn extract_comment_lines(decor: &toml_edit::Decor) -> String {
    let mut kept = String::new();
    for raw in [decor.prefix(), decor.suffix()]
        .into_iter()
        .flatten()
        .filter_map(toml_edit::RawString::as_str)
    {
        for line in raw.lines() {
            if line.trim_start().starts_with('#') {
                kept.push_str(line);
                kept.push('\n');
            }
        }
    }
    kept
}

fn remove_codex_entry(doc: &mut DocumentMut) -> bool {
    let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else {
        return false;
    };
    let Some(removed_entry) = servers.remove(SERVER_KEY) else {
        return false;
    };
    let mut saved_comments = removed_entry
        .as_table()
        .map_or_default(|t| extract_comment_lines(t.decor()));
    if servers.is_empty() {
        let keep_explicit = doc
            .get("mcp_servers")
            .and_then(Item::as_table)
            .is_some_and(|t| !t.is_implicit() && !extract_comment_lines(t.decor()).is_empty());
        if !keep_explicit
            && let Some(removed_servers) = doc.remove("mcp_servers")
            && let Some(t) = removed_servers.as_table()
        {
            let server_comments = extract_comment_lines(t.decor());
            saved_comments = format!("{server_comments}{saved_comments}");
        }
    }
    if !saved_comments.is_empty() {
        let existing = doc.decor().prefix().and_then(toml_edit::RawString::as_str);
        let merged = match existing {
            Some(prefix) => format!("{prefix}{saved_comments}"),
            None => saved_comments,
        };
        doc.decor_mut().set_prefix(merged);
    }
    true
}

/// Strips `//` and `/* ... */` comments and trailing commas from JSONC for read-only inspection.
fn strip_jsonc(input: &str) -> String {
    strip_trailing_commas(&strip_jsonc_comments(input))
}

/// Copies a JSON string literal starting at `start` into `out` and returns the next byte index.
fn copy_json_string(input: &str, start: usize, out: &mut String) -> usize {
    let mut i = start + 1;
    out.push('"');
    while let Some(ch) = input[i..].chars().next() {
        out.push(ch);
        i += ch.len_utf8();
        if ch == '\\'
            && let Some(next) = input[i..].chars().next()
        {
            out.push(next);
            i += next.len_utf8();
        } else if ch == '"' {
            break;
        }
    }
    i
}

fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(ch) = input[i..].chars().next() {
        let rest = &input[i..];
        if ch == '"' {
            i = copy_json_string(input, i, &mut out);
        } else if rest.starts_with("//") {
            i = rest.find('\n').map_or(input.len(), |offset| i + offset);
        } else if let Some(after) = rest.strip_prefix("/*") {
            i = after
                .find("*/")
                .map_or(input.len(), |offset| i + 2 + offset + 2);
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn strip_trailing_commas(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(ch) = input[i..].chars().next() {
        if ch == '"' {
            i = copy_json_string(input, i, &mut out);
            continue;
        }
        let len = ch.len_utf8();
        let trailing = ch == ','
            && matches!(
                input[i + len..].trim_start().as_bytes().first().copied(),
                Some(b'}' | b']')
            );
        if !trailing {
            out.push(ch);
        }
        i += len;
    }
    out
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly")]
mod tests {
    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().expect("create temporary directory")
    }

    fn target(dir: &Path, rel: &str) -> TargetPath {
        TargetPath::new(dir.to_path_buf(), rel, rel.to_owned()).expect("target")
    }

    #[test]
    fn json_mcp_install_preserves_fallow_and_other_servers() {
        let dir = temp();
        let t = target(dir.path(), ".mcp.json");
        let existing = r#"{
    "mcpServers": {
        "fallow": {
            "command": "fallow-mcp",
            "args": []
        }
    }
}
"#;
        fs::write(&t.full, existing).expect("write existing .mcp.json");

        assert_eq!(
            install(&t, AgentHarness::Claude, false, false),
            Ok((".mcp.json".to_owned(), Outcome::Updated))
        );
        assert_eq!(
            status_for(&t, AgentHarness::Claude),
            (".mcp.json".to_owned(), McpState::Current)
        );
        assert_eq!(
            install(&t, AgentHarness::Claude, false, false),
            Ok((".mcp.json".to_owned(), Outcome::Unchanged))
        );

        let text = fs::read_to_string(&t.full).expect("read .mcp.json");
        assert!(
            text.contains("    \"mcpServers\""),
            "keeps 4-space indent: {text}"
        );
        let parsed: Value = serde_json::from_str(&text).expect("parse json");
        assert_eq!(parsed["mcpServers"]["fallow"]["command"], "fallow-mcp");
        assert_eq!(
            parsed["mcpServers"]["cargo-fallow"],
            canonical_stdio_entry()
        );

        assert_eq!(
            uninstall(&t, AgentHarness::Claude, false, false),
            Ok((".mcp.json".to_owned(), Outcome::Updated))
        );
        assert_eq!(
            status_for(&t, AgentHarness::Claude),
            (".mcp.json".to_owned(), McpState::Absent)
        );
        let after: Value =
            serde_json::from_str(&fs::read_to_string(&t.full).expect("read")).expect("parse");
        assert!(after["mcpServers"].get("cargo-fallow").is_none());
        assert_eq!(after["mcpServers"]["fallow"]["command"], "fallow-mcp");
    }

    #[test]
    fn duplicate_json_keys_and_large_integers_are_refused() {
        let dir = temp();
        let t = target(dir.path(), ".mcp.json");
        let dup = r#"{"mcpServers":{"fallow":{"command":"fallow-mcp","args":[]}},"mcpServers":{"cargo-fallow":{"type":"stdio","command":"cargo-fallow","args":["mcp"]}}}"#;
        fs::write(&t.full, dup).expect("write dup");
        assert!(uninstall(&t, AgentHarness::Claude, false, false).is_err());
        assert!(t.full.is_file(), "duplicate-key file must not be deleted");

        let big_int = r#"{"big":12345678901234567890123,"mcpServers":{}}"#;
        fs::write(&t.full, big_int).expect("write big int");
        assert!(install(&t, AgentHarness::Claude, false, false).is_err());
        assert_eq!(fs::read_to_string(&t.full).ok().as_deref(), Some(big_int));
    }

    #[test]
    fn pinned_executable_path_is_treated_as_edited() {
        let dir = temp();
        let t = target(dir.path(), ".mcp.json");
        let pinned = r#"{
  "mcpServers": {
    "cargo-fallow": {
      "type": "stdio",
      "command": "/opt/pinned/cargo-fallow",
      "args": ["mcp"]
    }
  }
}
"#;
        fs::write(&t.full, pinned).expect("write pinned .mcp.json");
        assert_eq!(status_for(&t, AgentHarness::Claude).1, McpState::Edited);
        assert_eq!(
            install(&t, AgentHarness::Claude, false, false),
            Ok((".mcp.json".to_owned(), Outcome::Kept))
        );
        assert_eq!(
            uninstall(&t, AgentHarness::Claude, false, false),
            Ok((".mcp.json".to_owned(), Outcome::Kept))
        );
        assert_eq!(fs::read_to_string(&t.full).ok().as_deref(), Some(pinned));
    }

    #[test]
    fn codex_toml_preserves_explicit_tables_and_comments_across_install_and_uninstall() {
        let dir = temp();
        let t = target(dir.path(), ".codex/config.toml");
        fs::create_dir_all(t.full.parent().expect("parent")).expect("mkdir");
        let existing = "# preserve header\n[mcp_servers] # keep\n\n[mcp_servers.fallow]\ncommand = \"fallow-mcp\"\nargs = []\n";
        fs::write(&t.full, existing).expect("write config.toml");

        assert_eq!(
            install(&t, AgentHarness::Codex, false, false),
            Ok((".codex/config.toml".to_owned(), Outcome::Updated))
        );
        let text = fs::read_to_string(&t.full).expect("read config.toml");
        assert!(text.contains("# preserve header"), "{text}");
        assert!(text.contains("[mcp_servers] # keep"), "{text}");
        assert!(text.contains("[mcp_servers.cargo-fallow]"), "{text}");

        // Reinstall on a current entry with comments leaves it untouched.
        let with_comment = text.replace(
            "[mcp_servers.cargo-fallow]",
            "# entry note\n[mcp_servers.cargo-fallow]",
        );
        fs::write(&t.full, &with_comment).expect("write commented");
        assert_eq!(
            install(&t, AgentHarness::Codex, false, false),
            Ok((".codex/config.toml".to_owned(), Outcome::Unchanged))
        );
        assert_eq!(
            fs::read_to_string(&t.full).ok().as_deref(),
            Some(with_comment.as_str())
        );

        // Uninstall preserves a file that still has a header comment.
        let header_only = "# keep header\n\n[mcp_servers.cargo-fallow]\ncommand = \"cargo-fallow\"\nargs = [\"mcp\"]\n";
        fs::write(&t.full, header_only).expect("write header_only");
        assert_eq!(
            uninstall(&t, AgentHarness::Codex, false, false),
            Ok((".codex/config.toml".to_owned(), Outcome::Updated))
        );
        let after = fs::read_to_string(&t.full).expect("file stays with header comment");
        assert!(after.contains("# keep header"), "{after}");
        assert!(!after.contains("cargo-fallow"), "{after}");
    }

    #[test]
    fn opencode_migrates_v1_to_v2_and_reports_jsonc_path() {
        let dir = temp();
        let t = target(dir.path(), "opencode.json");
        let legacy = r#"{
  "mcp": {
    "cargo-fallow": {
      "type": "local",
      "command": ["cargo-fallow", "mcp"],
      "enabled": true
    }
  }
}
"#;
        fs::write(&t.full, legacy).expect("write opencode.json");
        assert_eq!(
            status_for(&t, AgentHarness::Opencode),
            ("opencode.json".to_owned(), McpState::Outdated)
        );
        assert_eq!(
            install(&t, AgentHarness::Opencode, false, false),
            Ok(("opencode.json".to_owned(), Outcome::Updated))
        );
        assert_eq!(
            uninstall(&t, AgentHarness::Opencode, false, false),
            Ok(("opencode.json".to_owned(), Outcome::Removed))
        );
        assert!(!t.full.exists());

        let jsonc_path = dir.path().join("opencode.jsonc");
        fs::write(
            &jsonc_path,
            "{\n  // comment\n  \"mcp\": { \"servers\": { \"cargo-fallow\": { \"type\": \"local\", \"command\": [\"cargo-fallow\", \"mcp\"] } } }\n}\n",
        )
        .expect("write jsonc");
        assert_eq!(
            status_for(&t, AgentHarness::Opencode),
            ("opencode.jsonc".to_owned(), McpState::Current)
        );
        assert_eq!(
            install(&t, AgentHarness::Opencode, false, false),
            Ok(("opencode.jsonc".to_owned(), Outcome::Unchanged))
        );
    }
}
