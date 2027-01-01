//! Self-contained, tamper-evident fix plans for `fix --dry-run` and `fix --plan`.
//!
//! A preview run records each target file's pre-edit `xxh3` content digest and
//! the ordered edits, then seals the plan with an `xxh3` digest. A replay run
//! verifies the plan digest, rejects path traversal or symlink escapes outside
//! the workspace root, and checks that every target file still has its exact
//! preview bytes before writing anything.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use xxhash_rust::xxh3::Xxh3;

use super::{deps, visibility};
use crate::deps::report::{Rule as DepRule, SkippedPackage};
use crate::error::{CliError, ErrorCode};
use crate::fsio;
use crate::visibility::FindingKind;
use crate::visibility::report::{CHANGE_ACTION, Range};

/// The version of the serialized fix plan format.
pub const PLAN_SCHEMA_VERSION: u32 = 1;

/// Maximum plan file size accepted on read (64 MiB).
const MAX_PLAN_BYTES: u64 = 64 * 1024 * 1024;

/// Domain tag mixed into the plan digest.
const DIGEST_DOMAIN: &[u8] = b"cargo-fallow-fix-plan-v1\0";

/// Help message for any invalid or stale fix plan.
const PLAN_HELP: &str = "No file changed. Run `cargo fallow fix --dry-run --format json` again \
                         and review the new plan.";

/// A self-contained, tamper-evident fix plan produced by `fix --dry-run` and
/// replayed by `fix --plan <PATH>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixPlan {
    /// The version of the fix plan format.
    pub schema_version: u32,
    /// The xxh3-128 hex digest over the plan version, target files, and edits.
    pub digest: String,
    /// Each target file with its pre-edit content digest.
    pub files: Vec<PlanFile>,
    /// The ordered edits to apply.
    pub edits: Vec<PlanEdit>,
    /// The number of preview findings left for a person.
    #[serde(default)]
    pub skipped: usize,
    /// The packages that the `deps` check did not judge during preview.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_packages: Vec<SkippedPackage>,
}

/// One target file pinned by a fix plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanFile {
    /// Path relative to the workspace root, with `/` separators.
    pub path: String,
    /// The xxh3-128 hex digest of the file bytes at preview time.
    pub xxh3: String,
}

/// One planned edit stored inside a [`FixPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "group", rename_all = "kebab-case")]
pub enum PlanEdit {
    /// A `Cargo.toml` dependency edit.
    Dependency(PlanDependencyEdit),
    /// A visibility keyword edit in a Rust source file.
    Visibility(PlanVisibilityEdit),
}

/// A serialized dependency edit inside a [`FixPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanDependencyEdit {
    /// Action type: `remove-dependency` or `move-to-dev-dependencies`.
    pub kind: String,
    /// The `deps` rule that produced the edit.
    pub rule: DepRule,
    /// The package name. A workspace entry has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// Path to `Cargo.toml`, relative to the workspace root.
    pub path: String,
    /// The dependency table name.
    pub section: String,
    /// The platform of a `[target.<platform>.*]` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// The dependency key in `Cargo.toml`.
    pub dependency: String,
    /// The one-based line of the entry before the edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// True when the edit requires `cargo check` before and after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guarded: bool,
    /// Crate name in Rust source for guarded edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_name: Option<String>,
    /// Human-readable description of the edit.
    pub description: String,
}

/// A serialized visibility edit inside a [`FixPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanVisibilityEdit {
    /// Always `change-visibility`.
    pub kind: String,
    /// The visibility rule label.
    pub rule: String,
    /// The package of the item.
    pub package: String,
    /// The item path.
    pub item: String,
    /// Path to the `.rs` file, relative to the workspace root.
    pub path: String,
    /// One-based start line of the visibility keyword.
    pub line: u32,
    /// One-based start column of the visibility keyword, in characters.
    pub column: u32,
    /// One-based end line of the visibility keyword.
    pub end_line: u32,
    /// One-based end column of the visibility keyword, in characters.
    pub end_column: u32,
    /// The written keyword before the edit.
    pub from: String,
    /// The replacement keyword. Empty removes the keyword.
    pub to: String,
    /// The item kind label.
    pub item_kind: String,
    /// Human-readable description of the edit.
    pub description: String,
}

/// The edits reconstructed from a verified [`FixPlan`].
pub(super) struct ReplayEdits {
    /// Dependency edits in plan order.
    pub deps: Vec<deps::Edit>,
    /// Visibility edits in plan order.
    pub visibility: Vec<visibility::Edit>,
    /// Preview findings left for a person.
    pub skipped: usize,
    /// Packages skipped during preview.
    pub skipped_packages: Vec<SkippedPackage>,
}

/// Builds a sealed [`FixPlan`] from planned edits and the current files on disk.
pub(super) fn build(
    root: &Path,
    dep_edits: &[deps::Edit],
    vis_edits: &[visibility::Edit],
    skipped: usize,
    skipped_packages: &[SkippedPackage],
) -> Result<FixPlan, CliError> {
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    for edit in dep_edits {
        paths.insert(&edit.manifest_path);
    }
    for edit in vis_edits {
        paths.insert(&edit.path);
    }

    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let full = root.join(path);
        let bytes = fs::read(&full).map_err(|err| {
            CliError::new(
                ErrorCode::FixFailed,
                format!("cannot read `{path}` while building fix plan: {err}"),
            )
            .with_help("No file changed.")
        })?;
        files.push(PlanFile {
            path: path.to_owned(),
            xxh3: hash_bytes(&bytes),
        });
    }

    let mut edits = Vec::with_capacity(dep_edits.len() + vis_edits.len());
    for edit in dep_edits {
        edits.push(PlanEdit::Dependency(PlanDependencyEdit {
            kind: edit.kind.to_owned(),
            rule: edit.rule,
            package: edit.package.clone(),
            path: edit.manifest_path.clone(),
            section: edit.section.clone(),
            platform: edit.platform.clone(),
            dependency: edit.dependency.clone(),
            line: edit.line,
            guarded: edit.guarded,
            code_name: edit.code_name.clone(),
            description: format!(
                "{}: `{}` in `[{}]`",
                edit.kind, edit.dependency, edit.section
            ),
        }));
    }
    for edit in vis_edits {
        let target = if edit.to.is_empty() {
            "private"
        } else {
            &edit.to
        };
        edits.push(PlanEdit::Visibility(PlanVisibilityEdit {
            kind: edit.kind.to_owned(),
            rule: edit.rule.to_owned(),
            package: edit.package.clone(),
            item: edit.item.clone(),
            path: edit.path.clone(),
            line: edit.range.line,
            column: edit.range.column,
            end_line: edit.range.end_line,
            end_column: edit.range.end_column,
            from: edit.from.clone(),
            to: edit.to.clone(),
            item_kind: edit.item_kind.to_owned(),
            description: format!(
                "{}: `{}` from `{}` to `{target}`",
                edit.kind, edit.item, edit.from
            ),
        }));
    }

    let digest = compute_digest(
        PLAN_SCHEMA_VERSION,
        &files,
        &edits,
        skipped,
        skipped_packages,
    );
    Ok(FixPlan {
        schema_version: PLAN_SCHEMA_VERSION,
        digest,
        files,
        edits,
        skipped,
        skipped_packages: skipped_packages.to_vec(),
    })
}

/// Reads, parses, and verifies a saved fix plan against the workspace on disk.
pub(super) fn load_and_verify(plan_path: &Path, root: &Path) -> Result<ReplayEdits, CliError> {
    let raw = fsio::read_bounded(plan_path, MAX_PLAN_BYTES).map_err(|err| {
        invalid_plan(&format!(
            "cannot read fix plan `{}`: {err}",
            plan_path.display()
        ))
    })?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let plan = parse_plan(text)?;
    verify_integrity(&plan)?;
    verify_files_on_disk(&plan, root)?;
    reconstruct_edits(&plan)
}

/// Parses either a full `fix --dry-run --format json` document or a bare `FixPlan`.
fn parse_plan(text: &str) -> Result<FixPlan, CliError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|err| invalid_plan(&format!("fix plan is not valid JSON: {err}")))?;
    let obj = value
        .as_object()
        .ok_or_else(|| invalid_plan("fix plan must be a JSON object"))?;

    if let Some(plan_value) = obj.get("plan") {
        if obj.get("kind").and_then(Value::as_str) != Some("fix") {
            return Err(invalid_plan(
                "fix plan wrapper must have `kind: \"fix\"` from `fix --dry-run --format json`",
            ));
        }
        let plan: FixPlan = serde_json::from_value(plan_value.clone())
            .map_err(|err| invalid_plan(&format!("fix plan has an invalid shape: {err}")))?;
        if let Some(outer_digest) = obj.get("plan_digest") {
            let outer = outer_digest
                .as_str()
                .ok_or_else(|| invalid_plan("`plan_digest` must be a string"))?;
            if outer != plan.digest {
                return Err(invalid_plan(
                    "fix plan `plan_digest` does not match `plan.digest`",
                ));
            }
        }
        Ok(plan)
    } else {
        serde_json::from_value(value)
            .map_err(|err| invalid_plan(&format!("fix plan has an invalid shape: {err}")))
    }
}

/// Verifies schema version, digest integrity, and file-table completeness.
fn verify_integrity(plan: &FixPlan) -> Result<(), CliError> {
    if plan.schema_version != PLAN_SCHEMA_VERSION {
        return Err(invalid_plan(&format!(
            "unsupported fix plan schema version {} (expected {PLAN_SCHEMA_VERSION})",
            plan.schema_version
        )));
    }
    let expected = compute_digest(
        plan.schema_version,
        &plan.files,
        &plan.edits,
        plan.skipped,
        &plan.skipped_packages,
    );
    if plan.digest != expected {
        return Err(invalid_plan(
            "fix plan digest mismatch: the plan file was modified or corrupted",
        ));
    }

    let mut listed = BTreeSet::new();
    for file in &plan.files {
        validate_relative_path(&file.path)?;
        if !listed.insert(file.path.as_str()) {
            return Err(invalid_plan(&format!(
                "fix plan lists `{}` more than once",
                file.path
            )));
        }
    }
    for edit in &plan.edits {
        let path = edit_path(edit);
        validate_relative_path(path)?;
        if !listed.contains(path) {
            return Err(invalid_plan(&format!(
                "fix plan edit references `{path}`, which is missing from `plan.files`"
            )));
        }
    }
    Ok(())
}

/// Verifies that every target file stays inside `root` and matches its preview digest.
fn verify_files_on_disk(plan: &FixPlan, root: &Path) -> Result<(), CliError> {
    let canonical_root = fsio::canonical(root).map_err(|err| {
        invalid_plan(&format!(
            "cannot resolve workspace root `{}`: {err}",
            root.display()
        ))
    })?;

    for file in &plan.files {
        let full = root.join(&file.path);
        let canonical_target = fsio::canonical(&full).map_err(|err| {
            invalid_plan(&format!(
                "target file `{}` is missing or unreadable: {err}",
                file.path
            ))
        })?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(invalid_plan(&format!(
                "target file `{}` escapes the workspace root",
                file.path
            )));
        }
        let meta = fs::metadata(&canonical_target).map_err(|err| {
            invalid_plan(&format!(
                "cannot inspect target file `{}`: {err}",
                file.path
            ))
        })?;
        if !meta.is_file() {
            return Err(invalid_plan(&format!(
                "target path `{}` is not a regular file",
                file.path
            )));
        }
        let bytes = fs::read(&canonical_target).map_err(|err| {
            invalid_plan(&format!("cannot read target file `{}`: {err}", file.path))
        })?;
        let actual = hash_bytes(&bytes);
        if actual != file.xxh3 {
            return Err(invalid_plan(&format!(
                "target file `{}` changed since the fix plan was created",
                file.path
            )));
        }
    }
    Ok(())
}

/// Converts verified [`PlanEdit`] entries back into typed `deps` and `visibility` edits.
fn reconstruct_edits(plan: &FixPlan) -> Result<ReplayEdits, CliError> {
    let mut dep_edits = Vec::new();
    let mut vis_edits = Vec::new();
    for edit in &plan.edits {
        match edit {
            PlanEdit::Dependency(dep) => {
                let kind = dep_kind_static(&dep.kind)?;
                dep_edits.push(deps::Edit {
                    kind,
                    rule: dep.rule,
                    package: dep.package.clone(),
                    manifest_path: dep.path.clone(),
                    section: dep.section.clone(),
                    platform: dep.platform.clone(),
                    dependency: dep.dependency.clone(),
                    line: dep.line,
                    applied: false,
                    guarded: dep.guarded,
                    skip_reason: None,
                    diagnostic: None,
                    code_name: dep.code_name.clone(),
                });
            }
            PlanEdit::Visibility(vis) => {
                if vis.kind != CHANGE_ACTION {
                    return Err(invalid_plan(&format!(
                        "unsupported visibility edit kind `{}`",
                        vis.kind
                    )));
                }
                let rule = FindingKind::from_label(&vis.rule)
                    .map(FindingKind::label)
                    .ok_or_else(|| {
                        invalid_plan(&format!("unknown visibility rule `{}`", vis.rule))
                    })?;
                let item_kind = item_kind_static(&vis.item_kind)?;
                vis_edits.push(visibility::Edit {
                    kind: CHANGE_ACTION,
                    rule,
                    package: vis.package.clone(),
                    item: vis.item.clone(),
                    path: vis.path.clone(),
                    line: vis.line,
                    column: vis.column,
                    from: vis.from.clone(),
                    to: vis.to.clone(),
                    item_kind,
                    applied: false,
                    skip_reason: None,
                    diagnostic: None,
                    range: Range {
                        line: vis.line,
                        column: vis.column,
                        end_line: vis.end_line,
                        end_column: vis.end_column,
                    },
                });
            }
        }
    }
    Ok(ReplayEdits {
        deps: dep_edits,
        visibility: vis_edits,
        skipped: plan.skipped,
        skipped_packages: plan.skipped_packages.clone(),
    })
}

/// Rejects absolute paths, backslashes, empty paths, and parent-directory traversal.
fn validate_relative_path(path: &str) -> Result<(), CliError> {
    if path.is_empty() || path.contains('\\') || path.contains('\0') {
        return Err(invalid_plan(&format!("invalid plan path `{path}`")));
    }
    let parsed = Path::new(path);
    if parsed.is_absolute() {
        return Err(invalid_plan(&format!(
            "plan path `{path}` must be relative to the workspace root"
        )));
    }
    for component in parsed.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(invalid_plan(&format!(
                    "plan path `{path}` contains a disallowed path component"
                )));
            }
        }
    }
    Ok(())
}

fn edit_path(edit: &PlanEdit) -> &str {
    match edit {
        PlanEdit::Dependency(dep) => &dep.path,
        PlanEdit::Visibility(vis) => &vis.path,
    }
}

fn dep_kind_static(kind: &str) -> Result<&'static str, CliError> {
    match kind {
        "remove-dependency" => Ok("remove-dependency"),
        "move-to-dev-dependencies" => Ok("move-to-dev-dependencies"),
        _ => Err(invalid_plan(&format!(
            "unsupported dependency edit kind `{kind}`"
        ))),
    }
}

fn item_kind_static(kind: &str) -> Result<&'static str, CliError> {
    match kind {
        "module" => Ok("module"),
        "function" => Ok("function"),
        "method" => Ok("method"),
        "associated_const" => Ok("associated_const"),
        "associated_type" => Ok("associated_type"),
        "struct" => Ok("struct"),
        "enum" => Ok("enum"),
        "union" => Ok("union"),
        "trait" => Ok("trait"),
        "type_alias" => Ok("type_alias"),
        "const" => Ok("const"),
        "static" => Ok("static"),
        "field" => Ok("field"),
        "variant" => Ok("variant"),
        "reexport" => Ok("reexport"),
        "macro" => Ok("macro"),
        "impl" => Ok("impl"),
        _ => Err(invalid_plan(&format!(
            "unknown visibility item kind `{kind}`"
        ))),
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
}

fn compute_digest(
    schema_version: u32,
    files: &[PlanFile],
    edits: &[PlanEdit],
    skipped: usize,
    skipped_packages: &[SkippedPackage],
) -> String {
    let mut hasher = Xxh3::new();
    hasher.update(DIGEST_DOMAIN);
    hasher.update(&schema_version.to_le_bytes());

    let sorted_files: BTreeMap<&str, &str> = files
        .iter()
        .map(|file| (file.path.as_str(), file.xxh3.as_str()))
        .collect();
    hash_u64(&mut hasher, sorted_files.len() as u64);
    for (path, xxh3) in sorted_files {
        hash_str(&mut hasher, path);
        hash_str(&mut hasher, xxh3);
    }

    hash_u64(&mut hasher, edits.len() as u64);
    for edit in edits {
        hash_edit(&mut hasher, edit);
    }

    hash_u64(&mut hasher, skipped as u64);
    hash_u64(&mut hasher, skipped_packages.len() as u64);
    for pkg in skipped_packages {
        hash_str(&mut hasher, &pkg.package);
        hash_str(&mut hasher, &pkg.reason);
    }

    format!("{:032x}", hasher.digest128())
}

fn hash_edit(hasher: &mut Xxh3, edit: &PlanEdit) {
    match edit {
        PlanEdit::Dependency(dep) => {
            hash_str(hasher, "dependency");
            hash_str(hasher, &dep.kind);
            hash_str(hasher, dep_rule_name(dep.rule));
            hash_opt_str(hasher, dep.package.as_deref());
            hash_str(hasher, &dep.path);
            hash_str(hasher, &dep.section);
            hash_opt_str(hasher, dep.platform.as_deref());
            hash_str(hasher, &dep.dependency);
            hash_opt_u32(hasher, dep.line);
            hasher.update(&[u8::from(dep.guarded)]);
            hash_opt_str(hasher, dep.code_name.as_deref());
            hash_str(hasher, &dep.description);
        }
        PlanEdit::Visibility(vis) => {
            hash_str(hasher, "visibility");
            hash_str(hasher, &vis.kind);
            hash_str(hasher, &vis.rule);
            hash_str(hasher, &vis.package);
            hash_str(hasher, &vis.item);
            hash_str(hasher, &vis.path);
            hasher.update(&vis.line.to_le_bytes());
            hasher.update(&vis.column.to_le_bytes());
            hasher.update(&vis.end_line.to_le_bytes());
            hasher.update(&vis.end_column.to_le_bytes());
            hash_str(hasher, &vis.from);
            hash_str(hasher, &vis.to);
            hash_str(hasher, &vis.item_kind);
            hash_str(hasher, &vis.description);
        }
    }
}

const fn dep_rule_name(rule: DepRule) -> &'static str {
    match rule {
        DepRule::UnusedDependency => "unused-dependency",
        DepRule::UnusedDevDependency => "unused-dev-dependency",
        DepRule::UnusedBuildDependency => "unused-build-dependency",
        DepRule::UnusedWorkspaceDependency => "unused-workspace-dependency",
        DepRule::MisplacedDependency => "misplaced-dependency",
        DepRule::UnusedOptionalDependency => "unused-optional-dependency",
        DepRule::FeatureOnlyDependency => "feature-only-dependency",
        DepRule::RedundantIgnore => "redundant-ignore",
        DepRule::UnusedFeature => "unused-feature",
        DepRule::FeatureUnificationDrift => "feature-unification-drift",
    }
}

fn hash_u64(hasher: &mut Xxh3, value: u64) {
    hasher.update(&value.to_le_bytes());
}

fn hash_str(hasher: &mut Xxh3, value: &str) {
    hash_u64(hasher, value.len() as u64);
    hasher.update(value.as_bytes());
}

fn hash_opt_str(hasher: &mut Xxh3, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update(&[1]);
            hash_str(hasher, text);
        }
        None => hasher.update(&[0]),
    }
}

fn hash_opt_u32(hasher: &mut Xxh3, value: Option<u32>) {
    match value {
        Some(num) => {
            hasher.update(&[1]);
            hasher.update(&num.to_le_bytes());
        }
        None => hasher.update(&[0]),
    }
}

fn invalid_plan(message: &str) -> CliError {
    CliError::new(ErrorCode::InvalidArgument, message).with_help(PLAN_HELP)
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when fixture setup fails"
)]
mod tests {
    use super::*;

    fn sample_vis_edit(path: &str) -> visibility::Edit {
        visibility::Edit {
            kind: CHANGE_ACTION,
            rule: "unnecessary-public",
            package: "app".to_owned(),
            item: "app::helper".to_owned(),
            path: path.to_owned(),
            line: 1,
            column: 1,
            from: "pub".to_owned(),
            to: "pub(crate)".to_owned(),
            item_kind: "function",
            applied: false,
            skip_reason: None,
            diagnostic: None,
            range: Range {
                line: 1,
                column: 1,
                end_line: 1,
                end_column: 4,
            },
        }
    }

    #[test]
    fn build_and_verify_round_trip_accepts_bare_and_wrapped_plans() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        fs::write(dir.path().join("src/lib.rs"), "pub fn helper() {}\n").expect("write");

        let plan =
            build(dir.path(), &[], &[sample_vis_edit("src/lib.rs")], 2, &[]).expect("build plan");
        assert_eq!(plan.schema_version, PLAN_SCHEMA_VERSION);
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.edits.len(), 1);
        assert_eq!(plan.skipped, 2);

        let bare_path = dir.path().join("bare.json");
        fs::write(
            &bare_path,
            serde_json::to_string_pretty(&plan).expect("serialize bare"),
        )
        .expect("write bare");
        let loaded = load_and_verify(&bare_path, dir.path()).expect("verify bare");
        assert!(loaded.deps.is_empty());
        assert_eq!(loaded.visibility.len(), 1);
        assert_eq!(loaded.skipped, 2);

        let wrapped_path = dir.path().join("wrapped.json");
        let wrapped = serde_json::json!({
            "kind": "fix",
            "plan_digest": plan.digest,
            "plan": plan,
        });
        fs::write(
            &wrapped_path,
            serde_json::to_string_pretty(&wrapped).expect("serialize wrapped"),
        )
        .expect("write wrapped");
        let loaded = load_and_verify(&wrapped_path, dir.path()).expect("verify wrapped");
        assert_eq!(loaded.visibility.len(), 1);
    }

    #[test]
    fn tampered_plan_digest_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        fs::write(dir.path().join("src/lib.rs"), "pub fn helper() {}\n").expect("write");

        let mut plan =
            build(dir.path(), &[], &[sample_vis_edit("src/lib.rs")], 0, &[]).expect("build");
        if let PlanEdit::Visibility(vis) = &mut plan.edits[0] {
            vis.to = String::new();
        }
        let path = dir.path().join("tampered.json");
        fs::write(&path, serde_json::to_string(&plan).expect("serialize")).expect("write");

        let err = load_and_verify(&path, dir.path())
            .err()
            .expect("reject tampered plan");
        assert!(err.message.contains("digest mismatch"), "{}", err.message);
    }

    #[test]
    fn stale_file_on_disk_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        let target = dir.path().join("src/lib.rs");
        fs::write(&target, "pub fn helper() {}\n").expect("write");

        let plan = build(dir.path(), &[], &[sample_vis_edit("src/lib.rs")], 0, &[]).expect("build");
        let plan_path = dir.path().join("plan.json");
        fs::write(&plan_path, serde_json::to_string(&plan).expect("serialize")).expect("write");

        fs::write(&target, "pub fn helper() { let _ = 1; }\n").expect("modify target");
        let err = load_and_verify(&plan_path, dir.path())
            .err()
            .expect("reject stale file");
        assert!(
            err.message.contains("src/lib.rs") && err.message.contains("changed"),
            "{}",
            err.message
        );
    }

    #[test]
    fn path_traversal_is_rejected() {
        for bad in [
            "../outside.rs",
            "/etc/passwd",
            "src\\lib.rs",
            "./src/lib.rs",
        ] {
            assert!(
                validate_relative_path(bad).is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escaping_workspace_root_is_rejected() {
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.rs");
        fs::write(&secret, "pub fn secret() {}\n").expect("write secret");

        let root = tempfile::tempdir().expect("root");
        fs::create_dir_all(root.path().join("src")).expect("mkdir");
        let link = root.path().join("src/escape.rs");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");

        let plan = build(
            root.path(),
            &[],
            &[sample_vis_edit("src/escape.rs")],
            0,
            &[],
        )
        .expect("build");
        let plan_path = root.path().join("plan.json");
        fs::write(&plan_path, serde_json::to_string(&plan).expect("serialize")).expect("write");

        let err = load_and_verify(&plan_path, root.path())
            .err()
            .expect("reject symlink escape");
        assert!(
            err.message.contains("escapes the workspace root"),
            "{}",
            err.message
        );
    }

    #[test]
    fn empty_plan_verifies_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plan = build(dir.path(), &[], &[], 0, &[]).expect("build empty");
        assert!(plan.files.is_empty());
        assert!(plan.edits.is_empty());

        let plan_path = dir.path().join("empty.json");
        fs::write(&plan_path, serde_json::to_string(&plan).expect("serialize")).expect("write");
        let loaded = load_and_verify(&plan_path, dir.path()).expect("verify empty");
        assert!(loaded.deps.is_empty());
        assert!(loaded.visibility.is_empty());
    }
}
