//! Scanners for CI workflows, shell scripts, Makefiles, justfiles, `hk.pkl`
//! and git hooks that detect repeated sequential `cargo fallow` invocations.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use rustc_hash::FxHashSet;

use super::{DoctorCheck, DoctorCheckStatus, DoctorRemediation, DoctorWarning};
use crate::diff::git_line;
use crate::hooks::install::display;

/// Maximum file size scanned by `doctor` (1 MiB).
const MAX_SCAN_BYTES: u64 = 1024 * 1024;

/// Maximum prefix read when sniffing a shell shebang.
const SHEBANG_PREFIX_BYTES: usize = 256;

/// Cap on tracked shell branch paths so deeply nested scripts stay bounded.
const MAX_BRANCH_PATHS: usize = 16;

/// Static analysis subcommands that bare `cargo fallow` runs in one pass.
const MERGEABLE_SUBCOMMANDS: [&str; 12] = [
    "dead-code",
    "duplication",
    "health",
    "architecture",
    "check",
    "deps",
    "files",
    "visibility",
    "boundaries",
    "size",
    "complexity",
    "dupes",
];

/// Flags whose value is the next shell token, not a positional subcommand.
const OTHER_VALUE_FLAGS: [&str; 17] = [
    "--skip",
    "--skip-analyses",
    "--only-rules",
    "--skip-rules",
    "--since",
    "--min-commits",
    "--trend-from",
    "--kind",
    "--mode",
    "--min-tokens",
    "--min-lines",
    "--min-occurrences",
    "--threshold",
    "--coverage",
    "--coverage-root",
    "--max-cyclomatic",
    "--max-cognitive",
];

/// Compatibility key for merging two `cargo fallow` invocations into one pass.
/// Two calls with different keys target different workspaces, scopes or output
/// formats and cannot be combined into one `cargo fallow check`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
struct MergeKey {
    manifest_path: Option<String>,
    working_directory: Option<String>,
    packages: Vec<String>,
    changed_since: Option<String>,
    base: Option<String>,
    baseline: Option<String>,
    format: Option<String>,
    condition: Option<String>,
}

/// One mergeable `cargo fallow` invocation found in a scanned file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    line: usize,
    command: String,
    key: MergeKey,
}

/// Shared state across scanned files in one `doctor` run.
struct ScanContext<'a> {
    display_root: &'a Path,
    seen: FxHashSet<PathBuf>,
    scanned: usize,
    warnings: &'a mut Vec<DoctorWarning>,
}

impl ScanContext<'_> {
    fn scan_paths(&mut self, paths: &[PathBuf], scanner: fn(&str, &str, &mut Vec<DoctorWarning>)) {
        for path in paths {
            let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if !self.seen.insert(canonical) {
                continue;
            }
            if let Some(text) = read_bounded_file(path) {
                self.scanned += 1;
                scanner(&display(self.display_root, path), &text, self.warnings);
            }
        }
    }

    fn scan_named(
        &mut self,
        scan_root: &Path,
        names: &[&str],
        scanner: fn(&str, &str, &mut Vec<DoctorWarning>),
    ) {
        let paths: Vec<PathBuf> = names
            .iter()
            .map(|name| scan_root.join(name))
            .filter(|path| is_regular_file(path))
            .collect();
        self.scan_paths(&paths, scanner);
    }

    fn scan_root(&mut self, scan_root: &Path) {
        self.scan_paths(&workflow_files(scan_root), scan_github_workflow);
        self.scan_paths(&script_files(scan_root), scan_shell_script);
        self.scan_named(
            scan_root,
            &["Makefile", "makefile", "GNUmakefile"],
            scan_makefile,
        );
        self.scan_named(
            scan_root,
            &["justfile", "Justfile", ".justfile"],
            scan_justfile,
        );
        self.scan_named(scan_root, &["hk.pkl"], scan_hk_pkl);
        self.scan_paths(&git_hook_files(scan_root), scan_shell_script);
    }
}

/// Scans CI workflows, scripts, build files and hooks for repeated sequential
/// `cargo fallow` analysis invocations.
pub fn check_sequential_invocations(
    install_root: &Path,
    workspace_root: &Path,
    checks: &mut Vec<DoctorCheck>,
    warnings: &mut Vec<DoctorWarning>,
) {
    let before = warnings.len();
    let mut ctx = ScanContext {
        display_root: install_root,
        seen: FxHashSet::default(),
        scanned: 0,
        warnings,
    };
    ctx.scan_root(install_root);
    if workspace_root != install_root {
        ctx.scan_root(workspace_root);
    }
    let scanned = ctx.scanned;
    let found = ctx.warnings.len() - before;
    checks.push(DoctorCheck {
        name: "sequential-invocations",
        status: if found > 0 {
            DoctorCheckStatus::Warn
        } else {
            DoctorCheckStatus::Ok
        },
        message: if found > 0 {
            format!(
                "found {found} sequential cargo-fallow invocation group(s) across {scanned} file(s)"
            )
        } else {
            format!("no sequential cargo-fallow invocations found across {scanned} scanned file(s)")
        },
        remediation: (found > 0)
            .then(|| DoctorRemediation::read_only("cargo fallow --format json --quiet")),
    });
}

/// True when `path` resolves to a regular file within the scan size limit.
/// FIFOs, sockets, device nodes and directories return `false`.
fn is_regular_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_SCAN_BYTES)
}

/// Reads a regular file up to `MAX_SCAN_BYTES` as UTF-8, skipping special files.
fn read_bounded_file(path: &Path) -> Option<String> {
    if !is_regular_file(path) {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_SCAN_BYTES).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Lists `.github/workflows/*.{yml,yaml}` in sorted order.
fn workflow_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join(".github").join("workflows");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            is_regular_file(path)
                && matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("yml" | "yaml")
                )
        })
        .collect();
    files.sort();
    files
}

/// Lists shell scripts under `scripts/` in sorted order.
fn script_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("scripts");
    let mut files = Vec::new();
    collect_scripts(&dir, &mut files);
    files.sort();
    files
}

fn collect_scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if ft.is_dir() {
            let name = entry.file_name();
            if name != ".git" && name != "node_modules" {
                collect_scripts(&path, out);
            }
        } else if is_regular_file(&path) && is_shell_script(&path) {
            out.push(path);
        }
    }
}

/// True when `path` has a shell extension or a shell shebang in its first bytes.
fn is_shell_script(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        return matches!(ext, "sh" | "bash" | "zsh");
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; SHEBANG_PREFIX_BYTES];
    let Ok(n) = file.take(SHEBANG_PREFIX_BYTES as u64).read(&mut buf) else {
        return false;
    };
    let first_line = buf[..n].split(|&b| b == b'\n').next().unwrap_or_default();
    let Ok(line) = std::str::from_utf8(first_line) else {
        return false;
    };
    line.starts_with("#!") && (line.contains("sh") || line.contains("bash") || line.contains("zsh"))
}

/// Lists non-sample regular files in the git hooks directory.
fn git_hook_files(root: &Path) -> Vec<PathBuf> {
    let hooks_dir = root.join(
        git_line(root, &["rev-parse", "--git-path", "hooks"])
            .unwrap_or_else(|_| ".git/hooks".to_owned()),
    );
    let Ok(entries) = fs::read_dir(hooks_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            is_regular_file(path) && path.extension().and_then(|ext| ext.to_str()) != Some("sample")
        })
        .collect();
    files.sort();
    files
}

/// Emits `sequential-invocations` warnings for each compatible `MergeKey` group
/// with 2 or more invocations.
fn emit_sequential_warning(
    path: &str,
    scope: Option<&str>,
    invocations: &[Invocation],
    warnings: &mut Vec<DoctorWarning>,
) {
    let mut groups: BTreeMap<MergeKey, Vec<&Invocation>> = BTreeMap::new();
    for inv in invocations {
        groups.entry(inv.key.clone()).or_default().push(inv);
    }
    for group in groups.into_values() {
        if group.len() < 2 {
            continue;
        }
        let commands: Vec<String> = group.iter().map(|inv| inv.command.clone()).collect();
        let line = group.first().map(|inv| inv.line);
        let where_text = scope.map_or_else(|| format!("`{path}`"), |s| format!("`{path}` ({s})"));
        warnings.push(DoctorWarning {
            code: "sequential-invocations",
            path: path.to_owned(),
            line,
            scope: scope.map(str::to_owned),
            message: format!(
                "{where_text} runs {} `cargo fallow` analysis commands in sequence ({})",
                commands.len(),
                commands.join(", ")
            ),
            commands,
            suggestion: "Replace sequential subcommands with one `cargo fallow` \
                         (or `cargo fallow --changed-since <ref>` for pull requests) \
                         so workspace metadata and source files are parsed once."
                .to_owned(),
            remediation: Some(DoctorRemediation::read_only(
                "cargo fallow --format json --quiet",
            )),
        });
    }
}

/// Emits warnings when at least one execution path contains 2 or more
/// compatible invocations.
fn emit_path_warnings(
    path: &str,
    scope: Option<&str>,
    paths: &[Vec<Invocation>],
    warnings: &mut Vec<DoctorWarning>,
) {
    let mut best: BTreeMap<MergeKey, Vec<Invocation>> = BTreeMap::new();
    for exec_path in paths {
        let mut by_key: BTreeMap<MergeKey, Vec<Invocation>> = BTreeMap::new();
        for inv in exec_path {
            by_key.entry(inv.key.clone()).or_default().push(inv.clone());
        }
        for (key, group) in by_key {
            if group.len() < 2 {
                continue;
            }
            let replace = best
                .get(&key)
                .is_none_or(|existing| group.len() > existing.len());
            if replace {
                best.insert(key, group);
            }
        }
    }
    let merged: Vec<Invocation> = best.into_values().flatten().collect();
    emit_sequential_warning(path, scope, &merged, warnings);
}

/// One YAML step being accumulated inside a GitHub Actions job.
#[derive(Default)]
struct StepState {
    step_indent: usize,
    uses_line: Option<usize>,
    is_cargo_fallow: bool,
    condition: Option<String>,
    in_with: bool,
    with_indent: usize,
    with_fields: BTreeMap<String, String>,
    run_invocations: Vec<Invocation>,
}

impl StepState {
    fn new(step_indent: usize) -> Self {
        Self {
            step_indent,
            ..Self::default()
        }
    }

    fn flush_into(self, job_invocations: &mut Vec<Invocation>) {
        let cond = self.condition.clone();
        for mut inv in self.run_invocations {
            inv.key.condition.clone_from(&cond);
            job_invocations.push(inv);
        }
        if !self.is_cargo_fallow || self.with_fields.contains_key("save-baseline") {
            return;
        }
        let cmd = self
            .with_fields
            .get("command")
            .map_or("check", String::as_str)
            .trim();
        let mut tokens = vec!["cargo".to_owned(), "fallow".to_owned(), cmd.to_owned()];
        if let Some(args) = self.with_fields.get("args") {
            tokens.extend(tokenize_shell_simple(args));
        }
        if let Some((label, mut key)) = classify_tokens(&tokens) {
            apply_action_with_fields(&self.with_fields, &mut key);
            key.condition = cond;
            job_invocations.push(Invocation {
                line: self.uses_line.unwrap_or(1),
                command: label,
                key,
            });
        }
    }
}

fn apply_action_with_fields(fields: &BTreeMap<String, String>, key: &mut MergeKey) {
    if let Some(v) = fields.get("manifest-path")
        && !v.is_empty()
    {
        key.manifest_path = Some(v.clone());
    }
    if let Some(v) = fields.get("working-directory")
        && !v.is_empty()
        && v != "."
    {
        key.working_directory = Some(v.clone());
    }
    if let Some(v) = fields.get("changed-since")
        && !v.is_empty()
    {
        key.changed_since = Some(v.clone());
    } else if fields
        .get("auto-changed-since")
        .is_some_and(|v| v == "true")
    {
        key.changed_since = Some("<auto>".to_owned());
    }
    if let Some(v) = fields.get("base")
        && !v.is_empty()
    {
        key.base = Some(v.clone());
    }
    if let Some(v) = fields.get("baseline")
        && !v.is_empty()
    {
        key.baseline = Some(v.clone());
    }
    if let Some(v) = fields.get("format")
        && !v.is_empty()
    {
        key.format = Some(v.clone());
    }
}

/// Stateful line scanner for a GitHub Actions workflow YAML file.
struct WorkflowScanner<'a> {
    path: &'a str,
    in_jobs: bool,
    job_indent: Option<usize>,
    current_job: Option<String>,
    invocations: Vec<Invocation>,
    current_step: Option<StepState>,
}

impl<'a> WorkflowScanner<'a> {
    fn new(path: &'a str) -> Self {
        Self {
            path,
            in_jobs: false,
            job_indent: None,
            current_job: None,
            invocations: Vec::new(),
            current_step: None,
        }
    }

    fn flush_step(&mut self) {
        if let Some(step) = self.current_step.take() {
            step.flush_into(&mut self.invocations);
        }
    }

    fn flush_job(&mut self, warnings: &mut Vec<DoctorWarning>) {
        self.flush_step();
        if let Some(job) = self.current_job.take() {
            let scope = format!("job: {job}");
            emit_sequential_warning(self.path, Some(&scope), &self.invocations, warnings);
        }
        self.invocations.clear();
    }

    fn handle_top_level(&mut self, stripped: &str, warnings: &mut Vec<DoctorWarning>) {
        self.flush_job(warnings);
        self.in_jobs = stripped == "jobs:" || stripped.starts_with("jobs: ");
        self.job_indent = None;
    }

    fn handle_job_header(
        &mut self,
        indent: usize,
        stripped: &str,
        warnings: &mut Vec<DoctorWarning>,
    ) {
        if let Some(name) = yaml_mapping_key(stripped) {
            self.flush_job(warnings);
            self.job_indent = Some(indent);
            self.current_job = Some(name.to_owned());
        }
    }

    fn handle_step_line(&mut self, lines: &[&str], idx: &mut usize, indent: usize, stripped: &str) {
        let after_dash = stripped.strip_prefix("- ").map(str::trim_start);
        if after_dash.is_some() {
            let starts_new = self
                .current_step
                .as_ref()
                .is_none_or(|step| indent <= step.step_indent);
            if starts_new {
                self.flush_step();
                self.current_step = Some(StepState::new(indent));
            }
        } else if self
            .current_step
            .as_ref()
            .is_some_and(|step| indent <= step.step_indent)
        {
            self.flush_step();
        }

        let content = after_dash.unwrap_or(stripped);
        let key_indent = if after_dash.is_some() {
            indent + 2
        } else {
            indent
        };

        if let Some(run_val) = yaml_scalar_value(content, "run") {
            let found = consume_yaml_run(lines, idx, key_indent, run_val);
            if let Some(step) = self.current_step.as_mut() {
                step.run_invocations.extend(found);
            } else {
                self.invocations.extend(found);
            }
            return;
        }
        if let Some(step) = self.current_step.as_mut() {
            feed_step_line(step, *idx + 1, key_indent, content);
        }
        *idx += 1;
    }
}

fn feed_step_line(step: &mut StepState, line_no: usize, indent: usize, content: &str) {
    if step.in_with && indent <= step.with_indent {
        step.in_with = false;
    }
    if step.in_with {
        if let Some((k, v)) = yaml_key_value(content) {
            step.with_fields
                .insert(k.to_owned(), unquote_yaml(v).to_owned());
        }
        return;
    }
    if let Some(uses_val) = yaml_scalar_value(content, "uses") {
        if is_cargo_fallow_action(unquote_yaml(uses_val)) {
            step.is_cargo_fallow = true;
            step.uses_line = Some(line_no);
        }
    } else if let Some(if_val) = yaml_scalar_value(content, "if") {
        step.condition = Some(unquote_yaml(if_val).to_owned());
    } else if let Some(with_val) = yaml_scalar_value(content, "with") {
        if with_val.is_empty() {
            step.in_with = true;
            step.with_indent = indent;
        } else if let Some(flow) = with_val.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            parse_yaml_flow_map(flow, &mut step.with_fields);
        }
    }
}

fn parse_yaml_flow_map(flow: &str, out: &mut BTreeMap<String, String>) {
    for entry in flow.split(',') {
        if let Some((k, v)) = yaml_key_value(entry.trim()) {
            out.insert(k.to_owned(), unquote_yaml(v).to_owned());
        }
    }
}

fn consume_yaml_run(
    lines: &[&str],
    idx: &mut usize,
    key_indent: usize,
    run_val: &str,
) -> Vec<Invocation> {
    if !is_yaml_block_scalar(run_val) {
        let paths = scan_shell_paths(unquote_yaml(run_val), *idx + 1);
        *idx += 1;
        return best_path_invocations(&paths);
    }
    let mut block = String::new();
    let start_line = *idx + 2;
    *idx += 1;
    while *idx < lines.len() {
        let next = lines[*idx];
        if !next.trim().is_empty() && leading_spaces(next) <= key_indent {
            break;
        }
        block.push_str(next);
        block.push('\n');
        *idx += 1;
    }
    let paths = scan_shell_paths(&block, start_line);
    best_path_invocations(&paths)
}

fn best_path_invocations(paths: &[Vec<Invocation>]) -> Vec<Invocation> {
    let mut best: BTreeMap<MergeKey, Vec<Invocation>> = BTreeMap::new();
    for exec_path in paths {
        let mut by_key: BTreeMap<MergeKey, Vec<Invocation>> = BTreeMap::new();
        for inv in exec_path {
            by_key.entry(inv.key.clone()).or_default().push(inv.clone());
        }
        for (key, group) in by_key {
            let replace = best
                .get(&key)
                .is_none_or(|existing| group.len() > existing.len());
            if replace {
                best.insert(key, group);
            }
        }
    }
    best.into_values().flatten().collect()
}

/// Scans a GitHub Actions workflow YAML file, grouping invocations by job.
fn scan_github_workflow(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let lines: Vec<&str> = text.lines().collect();
    let mut scanner = WorkflowScanner::new(path);
    let mut idx = 0;

    while idx < lines.len() {
        let raw = lines[idx];
        let stripped = strip_yaml_comment(raw).trim();
        if stripped.is_empty() {
            idx += 1;
            continue;
        }
        let indent = leading_spaces(raw);

        if indent == 0 {
            scanner.handle_top_level(stripped, warnings);
            idx += 1;
        } else if !scanner.in_jobs {
            idx += 1;
        } else if scanner.job_indent.is_none() || Some(indent) == scanner.job_indent {
            scanner.handle_job_header(indent, stripped, warnings);
            idx += 1;
        } else if scanner.current_job.is_some() {
            scanner.handle_step_line(&lines, &mut idx, indent, stripped);
        } else {
            idx += 1;
        }
    }

    scanner.flush_job(warnings);
}

/// Strips an unquoted `# ...` comment from a YAML line.
fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut prev_space = true;

    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            prev_space = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            prev_space = false;
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' if prev_space => return &line[..idx],
            _ => {}
        }
        prev_space = ch.is_whitespace();
    }
    line
}

fn is_cargo_fallow_action(uses: &str) -> bool {
    let name = uses.split('@').next().unwrap_or(uses);
    name.eq_ignore_ascii_case("fallow-rs/cargo-fallow")
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn yaml_mapping_key(stripped: &str) -> Option<&str> {
    let raw_key = stripped.strip_suffix(':')?.trim();
    let key = unquote_yaml(raw_key);
    if !key.is_empty() && !raw_key.starts_with('-') {
        Some(key)
    } else {
        None
    }
}

fn yaml_key_value(content: &str) -> Option<(&str, &str)> {
    let colon = content.find(':')?;
    let key = unquote_yaml(content[..colon].trim());
    let rest = &content[colon + 1..];
    if !key.is_empty() && (rest.is_empty() || rest.starts_with([' ', '\t'])) {
        Some((key, rest.trim()))
    } else {
        None
    }
}

fn yaml_scalar_value<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let (k, v) = yaml_key_value(content)?;
    (k == key).then_some(v)
}

fn is_yaml_block_scalar(value: &str) -> bool {
    matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

fn unquote_yaml(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('\'') && value.ends_with('\''))
            || (value.starts_with('"') && value.ends_with('"')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

/// Scans a standalone shell script or git hook as one scope, respecting
/// exclusive `if`/`else`/`case` branches.
fn scan_shell_script(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let paths = scan_shell_paths(text, 1);
    emit_path_warnings(path, None, &paths, warnings);
}

fn flush_scoped(
    path: &str,
    prefix: &str,
    current: &mut Option<String>,
    invocations: &mut Vec<Invocation>,
    warnings: &mut Vec<DoctorWarning>,
) {
    if let Some(prev) = current.take() {
        let scope = format!("{prefix}: {prev}");
        emit_sequential_warning(path, Some(&scope), invocations, warnings);
    }
    invocations.clear();
}

/// Scans a Makefile, grouping invocations by target.
fn scan_makefile(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let mut current: Option<String> = None;
    let mut invocations: Vec<Invocation> = Vec::new();
    let mut pending: Option<(usize, String)> = None;

    for (idx, raw) in text.lines().enumerate() {
        if let Some(recipe) = raw.strip_prefix('\t') {
            if current.is_some() {
                let cleaned = recipe.trim_start_matches(['@', '-', '+', ' ', '\t']);
                push_flat_continued(&mut pending, idx + 1, cleaned, &mut invocations);
            }
            continue;
        }
        flush_flat_continued(&mut pending, &mut invocations);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(target) = makefile_target(raw) {
            flush_scoped(path, "target", &mut current, &mut invocations, warnings);
            current = Some(target.to_owned());
        } else if !raw.starts_with(' ') {
            flush_scoped(path, "target", &mut current, &mut invocations, warnings);
        }
    }
    flush_flat_continued(&mut pending, &mut invocations);
    flush_scoped(path, "target", &mut current, &mut invocations, warnings);
}

fn makefile_target(line: &str) -> Option<&str> {
    if line.starts_with([' ', '\t', '#', '.']) {
        return None;
    }
    let colon = line.find(':')?;
    let before = line[..colon].trim();
    let after = &line[colon + 1..];
    if before.is_empty() || before.contains('=') || after.starts_with('=') {
        return None;
    }
    Some(before)
}

/// Scans a justfile, grouping invocations by recipe.
fn scan_justfile(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let mut current: Option<String> = None;
    let mut invocations: Vec<Invocation> = Vec::new();
    let mut pending: Option<(usize, String)> = None;

    for (idx, raw) in text.lines().enumerate() {
        if raw.starts_with([' ', '\t']) {
            if current.is_some() {
                let cleaned = raw.trim_start().trim_start_matches(['@', '-']).trim_start();
                push_flat_continued(&mut pending, idx + 1, cleaned, &mut invocations);
            }
            continue;
        }
        flush_flat_continued(&mut pending, &mut invocations);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        flush_scoped(path, "recipe", &mut current, &mut invocations, warnings);
        current = justfile_recipe(trimmed).map(str::to_owned);
    }
    flush_flat_continued(&mut pending, &mut invocations);
    flush_scoped(path, "recipe", &mut current, &mut invocations, warnings);
}

fn justfile_recipe(trimmed: &str) -> Option<&str> {
    if trimmed.contains(":=")
        || trimmed.starts_with("alias ")
        || trimmed.starts_with("set ")
        || trimmed.starts_with("export ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("mod ")
    {
        return None;
    }
    let colon = trimmed.find(':')?;
    let head = trimmed[..colon].trim().trim_start_matches('@');
    let name = head.split_whitespace().next()?;
    if name.is_empty() { None } else { Some(name) }
}

/// Stateful line scanner for `hk.pkl`.
struct PklScanner<'a> {
    path: &'a str,
    brace_depth: usize,
    hooks_depth: Option<usize>,
    current_hook: Option<(String, usize)>,
    invocations: Vec<Invocation>,
}

impl<'a> PklScanner<'a> {
    fn new(path: &'a str) -> Self {
        Self {
            path,
            brace_depth: 0,
            hooks_depth: None,
            current_hook: None,
            invocations: Vec::new(),
        }
    }

    fn flush_hook(&mut self, warnings: &mut Vec<DoctorWarning>) {
        if let Some((prev, _)) = self.current_hook.take() {
            let scope = format!("hook: {prev}");
            emit_sequential_warning(self.path, Some(&scope), &self.invocations, warnings);
            self.invocations.clear();
        }
    }

    fn open_scope(&mut self, trimmed: &str, warnings: &mut Vec<DoctorWarning>) {
        if self.hooks_depth.is_none() && (trimmed == "hooks {" || trimmed.starts_with("hooks {")) {
            self.hooks_depth = Some(self.brace_depth + 1);
        } else if self.hooks_depth == Some(self.brace_depth)
            && let Some(hook_name) = pkl_bracket_key(trimmed)
        {
            self.flush_hook(warnings);
            self.current_hook = Some((hook_name.to_owned(), self.brace_depth + 1));
        }
    }

    fn close_scopes(&mut self, warnings: &mut Vec<DoctorWarning>) {
        if let Some((_, depth)) = self.current_hook
            && self.brace_depth < depth
        {
            self.flush_hook(warnings);
        }
        if let Some(depth) = self.hooks_depth
            && self.brace_depth < depth
        {
            self.hooks_depth = None;
        }
    }
}

/// Scans `hk.pkl`, grouping invocations by hook block (such as `pre-commit`,
/// `pre-push`).
fn scan_hk_pkl(path: &str, text: &str, warnings: &mut Vec<DoctorWarning>) {
    let cleaned = strip_pkl_comments(text);
    let mut scanner = PklScanner::new(path);

    for (idx, line) in cleaned.lines().enumerate() {
        let trimmed = line.trim();
        scanner.open_scope(trimmed, warnings);
        if scanner.current_hook.is_some()
            && let Some(cmd) = pkl_check_string(trimmed)
        {
            let paths = scan_shell_paths(&cmd, idx + 1);
            scanner.invocations.extend(best_path_invocations(&paths));
        }
        update_pkl_braces(line, &mut scanner.brace_depth);
        scanner.close_scopes(warnings);
    }
    scanner.flush_hook(warnings);
}

/// Strips `//` and `/* ... */` comments from Pkl text while keeping line
/// numbers and string contents intact.
fn strip_pkl_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i = skip_to_newline(bytes, i + 2);
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i + 2, &mut out);
        } else if bytes[i] == b'"' {
            i = copy_pkl_string(text, i, &mut out);
        } else {
            let ch = text[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn skip_to_newline(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            return i + 2;
        }
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        i += 1;
    }
    i
}

fn copy_pkl_string(text: &str, mut i: usize, out: &mut String) -> usize {
    out.push('"');
    i += 1;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
        if ch == '\\' && i < text.len() {
            let next = text[i..].chars().next().unwrap_or('\0');
            out.push(next);
            i += next.len_utf8();
        } else if ch == '"' {
            break;
        }
    }
    i
}

fn pkl_bracket_key(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("[\"")?;
    let end = rest.find("\"]")?;
    let after = rest[end + 2..].trim();
    if after.starts_with('{') {
        Some(&rest[..end])
    } else {
        None
    }
}

fn pkl_check_string(trimmed: &str) -> Option<String> {
    let bytes = trimmed.as_bytes();
    let mut start = 0;
    while let Some(offset) = trimmed[start..].find("check") {
        let pos = start + offset;
        let after = &trimmed[pos + "check".len()..];
        if is_pkl_ident_boundary(bytes, pos)
            && let Some(rhs) = after.trim_start().strip_prefix('=')
            && let Some(rest) = rhs.trim_start().strip_prefix('"')
        {
            return read_double_quoted(rest);
        }
        start = pos + "check".len();
    }
    None
}

fn is_pkl_ident_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || (!bytes[pos - 1].is_ascii_alphanumeric() && !matches!(bytes[pos - 1], b'_' | b'-'))
}

fn read_double_quoted(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    other => other,
                });
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn update_pkl_braces(line: &str, depth: &mut usize) {
    let mut in_string = false;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if in_string {
            if ch == '\\' {
                let _ = chars.next();
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => *depth += 1,
            '}' => *depth = depth.saturating_sub(1),
            _ => {}
        }
    }
}

/// One active `if`/`elif`/`else`/`fi` or `case`/`;;`/`esac` branch frame.
struct BranchFrame {
    entry_paths: Vec<Vec<Invocation>>,
    finished_arms: Vec<Vec<Invocation>>,
    has_else: bool,
}

/// Tracks exclusive shell branches so `if ... else ... fi` arms are not
/// treated as sequential invocations.
struct ShellPathTracker {
    active: Vec<Vec<Invocation>>,
    frames: Vec<BranchFrame>,
}

impl ShellPathTracker {
    fn new() -> Self {
        Self {
            active: vec![Vec::new()],
            frames: Vec::new(),
        }
    }

    fn push_invocation(&mut self, inv: &Invocation) {
        for path in &mut self.active {
            path.push(inv.clone());
        }
    }

    fn enter_branch(&mut self) {
        self.frames.push(BranchFrame {
            entry_paths: self.active.clone(),
            finished_arms: Vec::new(),
            has_else: false,
        });
    }

    fn next_arm(&mut self, is_else: bool) {
        if let Some(frame) = self.frames.last_mut() {
            frame.finished_arms.append(&mut self.active);
            if is_else {
                frame.has_else = true;
            }
            self.active.clone_from(&frame.entry_paths);
        }
    }

    fn exit_branch(&mut self) {
        if let Some(mut frame) = self.frames.pop() {
            frame.finished_arms.append(&mut self.active);
            if !frame.has_else {
                frame.finished_arms.extend(frame.entry_paths);
            }
            frame.finished_arms.truncate(MAX_BRANCH_PATHS);
            self.active = if frame.finished_arms.is_empty() {
                vec![Vec::new()]
            } else {
                frame.finished_arms
            };
        }
    }

    fn finish(mut self) -> Vec<Vec<Invocation>> {
        while !self.frames.is_empty() {
            self.exit_branch();
        }
        self.active
    }
}

/// Scans shell text starting at `start_line`, returning per-branch execution
/// paths while handling comments, continuations, heredocs and branches.
fn scan_shell_paths(text: &str, start_line: usize) -> Vec<Vec<Invocation>> {
    let mut tracker = ShellPathTracker::new();
    let mut heredoc_end: Option<String> = None;
    let mut pending: Option<(usize, String)> = None;

    for (offset, raw) in text.lines().enumerate() {
        let line_no = start_line + offset;
        if let Some(delim) = &heredoc_end {
            if raw.trim() == delim {
                heredoc_end = None;
            }
            continue;
        }
        let trimmed = raw.trim();
        if pending.is_none() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(delim) = detect_heredoc_delimiter(trimmed) {
            heredoc_end = Some(delim);
        }
        push_tracked_continued(&mut pending, line_no, trimmed, &mut tracker);
    }
    if let Some((start, buf)) = pending.take() {
        feed_shell_statement(start, &buf, &mut tracker);
    }
    tracker.finish()
}

fn push_tracked_continued(
    pending: &mut Option<(usize, String)>,
    line_no: usize,
    trimmed: &str,
    tracker: &mut ShellPathTracker,
) {
    if let Some((start, mut buf)) = pending.take() {
        buf.push(' ');
        if let Some(rest) = trimmed.strip_suffix('\\') {
            buf.push_str(rest.trim_end());
            *pending = Some((start, buf));
        } else {
            buf.push_str(trimmed);
            feed_shell_statement(start, &buf, tracker);
        }
        return;
    }
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    if let Some(rest) = trimmed.strip_suffix('\\') {
        *pending = Some((line_no, rest.trim_end().to_owned()));
    } else {
        feed_shell_statement(line_no, trimmed, tracker);
    }
}

fn push_flat_continued(
    pending: &mut Option<(usize, String)>,
    line_no: usize,
    trimmed: &str,
    out: &mut Vec<Invocation>,
) {
    if let Some((start, mut buf)) = pending.take() {
        buf.push(' ');
        if let Some(rest) = trimmed.strip_suffix('\\') {
            buf.push_str(rest.trim_end());
            *pending = Some((start, buf));
        } else {
            buf.push_str(trimmed);
            scan_flat_statement(start, &buf, out);
        }
        return;
    }
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    if let Some(rest) = trimmed.strip_suffix('\\') {
        *pending = Some((line_no, rest.trim_end().to_owned()));
    } else {
        scan_flat_statement(line_no, trimmed, out);
    }
}

fn flush_flat_continued(pending: &mut Option<(usize, String)>, out: &mut Vec<Invocation>) {
    if let Some((start, buf)) = pending.take() {
        scan_flat_statement(start, &buf, out);
    }
}

fn detect_heredoc_delimiter(line: &str) -> Option<String> {
    if line.contains("$((") {
        return None;
    }
    let pos = line.find("<<")?;
    let rest = &line[pos + 2..];
    if rest.starts_with('<') {
        return None;
    }
    let rest = rest.strip_prefix('-').unwrap_or(rest).trim_start();
    let delim: String = rest
        .trim_start_matches(['\'', '"'])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if delim.is_empty() || delim.bytes().all(|b| b.is_ascii_digit()) {
        None
    } else {
        Some(delim)
    }
}

fn feed_shell_statement(line_no: usize, statement: &str, tracker: &mut ShellPathTracker) {
    for tokens in split_shell_commands(statement) {
        if tokens.is_empty() {
            continue;
        }
        match tokens[0].as_str() {
            "if" | "case" => tracker.enter_branch(),
            "elif" => tracker.next_arm(false),
            "else" => tracker.next_arm(true),
            "fi" | "esac" => {
                tracker.exit_branch();
                continue;
            }
            _ => {}
        }
        if tokens.last().map(String::as_str) == Some(";;") {
            let trimmed = &tokens[..tokens.len() - 1];
            if let Some((label, key)) = classify_tokens(trimmed) {
                tracker.push_invocation(&Invocation {
                    line: line_no,
                    command: label,
                    key,
                });
            }
            tracker.next_arm(false);
            continue;
        }
        if let Some((label, key)) = classify_tokens(&tokens) {
            tracker.push_invocation(&Invocation {
                line: line_no,
                command: label,
                key,
            });
        }
    }
}

fn scan_flat_statement(line_no: usize, statement: &str, out: &mut Vec<Invocation>) {
    for tokens in split_shell_commands(statement) {
        if let Some((label, key)) = classify_tokens(&tokens) {
            out.push(Invocation {
                line: line_no,
                command: label,
                key,
            });
        }
    }
}

/// Splits a shell line into simple command token lists on unquoted `&&`, `||`,
/// `;`, `|`, `&`, keeping `;;` as a case-arm terminator and stopping at an
/// unquoted `#` comment.
fn split_shell_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut current_cmd: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' => read_quoted_token(&mut chars, ch, &mut token),
            '#' if token.is_empty() => break,
            ';' if chars.peek() == Some(&';') => {
                let _ = chars.next();
                push_token(&mut current_cmd, &mut token);
                current_cmd.push(";;".to_owned());
                finish_command(&mut commands, &mut current_cmd, &mut token);
            }
            ';' | '|' | '&' => {
                consume_double_op(ch, &mut chars);
                finish_command(&mut commands, &mut current_cmd, &mut token);
            }
            c if c.is_whitespace() => push_token(&mut current_cmd, &mut token),
            '\\' => token.extend(chars.next()),
            _ => token.push(ch),
        }
    }
    finish_command(&mut commands, &mut current_cmd, &mut token);
    commands
}

fn push_token(current_cmd: &mut Vec<String>, token: &mut String) {
    if !token.is_empty() {
        current_cmd.push(std::mem::take(token));
    }
}

fn consume_double_op(ch: char, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    if matches!(ch, '|' | '&') && chars.peek() == Some(&ch) {
        let _ = chars.next();
    }
}

fn finish_command(
    commands: &mut Vec<Vec<String>>,
    current_cmd: &mut Vec<String>,
    token: &mut String,
) {
    push_token(current_cmd, token);
    if !current_cmd.is_empty() {
        commands.push(std::mem::take(current_cmd));
    }
}

fn read_quoted_token(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: char,
    out: &mut String,
) {
    while let Some(ch) = chars.next() {
        if ch == quote {
            return;
        }
        if quote == '"'
            && ch == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
        } else {
            out.push(ch);
        }
    }
}

fn tokenize_shell_simple(text: &str) -> Vec<String> {
    split_shell_commands(text).into_iter().flatten().collect()
}

/// Returns the mergeable command label and `MergeKey` if `tokens` invokes
/// `cargo fallow` or `cargo-fallow` with an analysis subcommand that `check`
/// can run in one pass.
fn classify_tokens(tokens: &[String]) -> Option<(String, MergeKey)> {
    let mut idx = skip_shell_prefixes(tokens);
    let head = tokens.get(idx)?.as_str();

    if head == "cargo" {
        idx += 1;
        if tokens.get(idx).is_some_and(|t| t.starts_with('+')) {
            idx += 1;
        }
        if tokens.get(idx).map(String::as_str) != Some("fallow") {
            return None;
        }
        idx += 1;
    } else if is_cargo_fallow_bin(head) {
        idx += 1;
        if tokens.get(idx).map(String::as_str) == Some("fallow") {
            idx += 1;
        }
    } else {
        return None;
    }

    classify_fallow_args(&tokens[idx..])
}

fn skip_shell_prefixes(tokens: &[String]) -> usize {
    let mut idx = 0;
    while let Some(tok) = tokens.get(idx) {
        if is_env_assignment(tok)
            || matches!(
                tok.as_str(),
                "if" | "then"
                    | "elif"
                    | "else"
                    | "do"
                    | "!"
                    | "nice"
                    | "env"
                    | "time"
                    | "command"
                    | "exec"
            )
        {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

fn is_cargo_fallow_bin(token: &str) -> bool {
    if token.contains('$') {
        return false;
    }
    let name = token.rsplit(['/', '\\']).next().unwrap_or(token);
    name == "cargo-fallow" || name == "cargo-fallow.exe"
}

fn is_non_mergeable_flag(arg: &str) -> bool {
    matches!(
        arg,
        "--help"
            | "-h"
            | "--version"
            | "-v"
            | "-V"
            | "--trace"
            | "--trace-dependency"
            | "--precise"
            | "--save-baseline"
            | "--save-snapshot"
    ) || arg.starts_with("--trace=")
        || arg.starts_with("--trace-dependency=")
        || arg.starts_with("--save-baseline=")
        || arg.starts_with("--save-snapshot=")
}

/// Parses one key-affecting flag (`--flag val` or `--flag=val`). Returns the
/// number of extra tokens consumed (0 or 1), or `None` if not a key flag.
fn consume_key_flag(args: &[String], pos: usize, key: &mut MergeKey) -> Option<usize> {
    let arg = args[pos].as_str();
    let (flag, val, extra) = if let Some((f, v)) = arg.split_once('=') {
        (f, Some(v), 0)
    } else {
        (arg, args.get(pos + 1).map(String::as_str), 1)
    };
    let val = val?;
    match flag {
        "--manifest-path" => key.manifest_path = Some(val.to_owned()),
        "-p" | "--package" => key.packages.push(val.to_owned()),
        "--changed-since" | "--base" => key.changed_since = Some(val.to_owned()),
        "--baseline" => key.baseline = Some(val.to_owned()),
        "-f" | "--format" => key.format = Some(val.to_owned()),
        _ => return None,
    }
    Some(extra)
}

/// Classifies the arguments after `cargo fallow` / `cargo-fallow`.
fn classify_fallow_args(args: &[String]) -> Option<(String, MergeKey)> {
    if args.iter().any(|arg| is_non_mergeable_flag(arg)) {
        return None;
    }
    let mut subcommand: Option<&str> = None;
    let mut only_val: Option<&str> = None;
    let mut key = MergeKey::default();
    let mut pos = 0;

    while pos < args.len() {
        let arg = args[pos].as_str();
        if let Some(rest) = arg
            .strip_prefix("--only-analyses=")
            .or_else(|| arg.strip_prefix("--only="))
        {
            only_val = Some(rest);
        } else if matches!(arg, "--only-analyses" | "--only") {
            only_val = args.get(pos + 1).map(String::as_str);
            pos += 1;
        } else if let Some(extra) = consume_key_flag(args, pos, &mut key) {
            pos += extra;
        } else if OTHER_VALUE_FLAGS.contains(&arg) {
            pos += 1;
        } else if !arg.starts_with('-') && subcommand.is_none() {
            subcommand = Some(arg);
        }
        pos += 1;
    }

    key.packages.sort();
    let sub = subcommand.unwrap_or("combined");
    if sub != "combined" && !MERGEABLE_SUBCOMMANDS.contains(&sub) {
        return None;
    }
    let label = if matches!(sub, "combined" | "check")
        && let Some(only) = only_val
    {
        format!("{sub} --only-analyses {only}")
    } else {
        sub.to_owned()
    };
    Some((label, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_mergeable_and_non_mergeable_commands() {
        let parse = |line: &str| {
            let cmds = split_shell_commands(line);
            cmds.iter()
                .filter_map(|t| classify_tokens(t).map(|(label, _)| label))
                .collect::<Vec<_>>()
        };
        assert_eq!(parse("cargo fallow"), vec!["combined"]);
        assert_eq!(parse("cargo fallow check --fail-on-issues"), vec!["check"]);
        for line in [
            "cargo fallow --trend-from old.json",
            "cargo fallow --skip-analyses duplication",
            "cargo fallow --hotspots --since 90d",
            "cargo fallow --hotspots --min-commits 4",
            "cargo fallow --coverage file.lcov --coverage-root src",
        ] {
            assert_eq!(parse(line), vec!["combined"], "{line}");
        }
        assert_eq!(
            parse("cargo fallow --only-analyses dead-code,health"),
            vec!["combined --only-analyses dead-code,health"]
        );
        assert_eq!(
            parse(
                "cargo fallow dead-code && cargo fallow architecture && cargo fallow duplication"
            ),
            vec!["dead-code", "architecture", "duplication"]
        );
        assert_eq!(
            parse("RUSTFLAGS=-Dwarnings nice cargo fallow boundaries"),
            vec!["boundaries"]
        );
        assert_eq!(parse("cargo-fallow fallow files"), vec!["files"]);
        assert!(parse("cargo fallow explain unused-dependency").is_empty());
        assert!(parse("cargo fallow fix --dry-run").is_empty());
        assert!(parse("cargo fallow init --write").is_empty());
        assert!(parse("cargo fallow hooks status").is_empty());
        assert!(parse("cargo fallow mutants --in-diff main").is_empty());
        assert!(parse("cargo fallow tests select").is_empty());
        assert!(parse("cargo fallow visibility --precise").is_empty());
        assert!(parse("cargo fallow deps --trace serde").is_empty());
        assert!(parse("cargo fallow check --save-baseline b.json").is_empty());
        assert!(parse("cargo fallow check --save-snapshot s.json").is_empty());
        assert!(parse("cargo fallow --version").is_empty());
        assert!(parse("echo \"cargo fallow deps\"").is_empty());
        assert!(parse("# cargo fallow deps && cargo fallow files").is_empty());
    }

    #[test]
    fn workflow_scanner_handles_comments_quotes_flow_with_and_exclusive_if() {
        let yaml = "\
name: CI
on: [push, pull_request]
jobs:
  first: # trailing comment
    runs-on: ubuntu-latest
    steps:
      - with: # inputs before uses
          command: deps # inline comment
        uses: fallow-rs/cargo-fallow@v0
      - uses: fallow-rs/cargo-fallow@v0
        with: {command: visibility}
  \"second\":
    runs-on: ubuntu-latest
    steps:
      - if: github.event_name == 'pull_request'
        run: cargo fallow check --changed-since origin/main --fail-on-issues
      - if: github.event_name == 'push'
        run: cargo fallow check --fail-on-issues
  third:
    runs-on: ubuntu-latest
    steps:
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: mutants # full
      - uses: fallow-rs/cargo-fallow@v0
        with:
          command: mutants # second
";
        let mut warnings = Vec::new();
        scan_github_workflow(".github/workflows/ci.yml", yaml, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("job: first"));
        assert_eq!(warnings[0].commands, vec!["deps", "visibility"]);
    }

    #[test]
    fn shell_if_else_branches_are_not_reported_as_sequential() {
        let script = "\
#!/bin/sh
if [ \"$GITHUB_EVENT_NAME\" = \"pull_request\" ]; then
  cargo fallow check --changed-since origin/main --fail-on-issues
else
  cargo fallow check --fail-on-issues
fi
";
        let mut warnings = Vec::new();
        scan_shell_script("scripts/ci.sh", script, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn non_mergeable_check_scopes_do_not_warn() {
        let script = "\
#!/bin/sh
cargo fallow check --manifest-path a/Cargo.toml
cargo fallow check --manifest-path b/Cargo.toml
cargo fallow check -p core
cargo fallow check -p cli
cargo fallow check --save-baseline b.json
cargo fallow check --baseline b.json --fail-on-issues
";
        let mut warnings = Vec::new();
        scan_shell_script("scripts/multi.sh", script, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn makefile_and_justfile_scope_by_target_or_recipe() {
        let makefile = "\
lint:
\tcargo fallow deps
\tcargo fallow files

check:
\tcargo fallow check --fail-on-issues
";
        let mut warnings = Vec::new();
        scan_makefile("Makefile", makefile, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("target: lint"));

        let justfile = "\
lint:
    cargo fallow check --only deps
    cargo fallow check --only dupes

check:
    cargo fallow check
";
        let mut just_warnings = Vec::new();
        scan_justfile("justfile", justfile, &mut just_warnings);
        assert_eq!(just_warnings.len(), 1, "{just_warnings:?}");
        assert_eq!(just_warnings[0].scope.as_deref(), Some("recipe: lint"));
    }

    #[test]
    fn hk_pkl_ignores_comments_and_scopes_by_hook() {
        let pkl = r#"
// cargo fallow deps && cargo fallow files
hooks {
  ["pre-commit"] {
    steps {
      ["a"] { check = "cargo fallow deps" }
      ["b"] { check = "cargo fallow visibility" }
    }
  }
  ["pre-push"] {
    steps {
      ["c"] { check = "cargo fallow check --fail-on-issues" }
    }
  }
}
"#;
        let mut warnings = Vec::new();
        scan_hk_pkl("hk.pkl", pkl, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].scope.as_deref(), Some("hook: pre-commit"));
        assert_eq!(warnings[0].commands, vec!["deps", "visibility"]);
    }
}
