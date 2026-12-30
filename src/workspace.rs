//! The workspace model, built from `cargo metadata`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use cargo_metadata::semver::Version;
use cargo_metadata::{
    Dependency, DependencyKind, Metadata, MetadataCommand, Package, Target as CargoTarget,
    TargetKind,
};
use serde::Serialize;
use serde_json::Value;

use crate::error::{CliError, ErrorCode};
use crate::parse::Edition;

/// The workspace that one run analyzes.
#[derive(Debug, Clone)]
pub struct Workspace {
    /// The absolute workspace root. It is not part of the report.
    pub root: Utf8PathBuf,
    /// The absolute target folder. It is not part of the report.
    pub target_dir: Utf8PathBuf,
    /// The members, sorted by name.
    pub members: Vec<Member>,
    /// The `[workspace.metadata]` table of the root manifest, or `null`. It is
    /// not part of the report.
    pub metadata: serde_json::Value,
}

/// One workspace member.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Member {
    /// The package name.
    pub name: String,
    /// The package version.
    pub version: String,
    /// The `Cargo.toml` path, relative to the workspace root.
    pub manifest_path: String,
    /// The targets, sorted by kind and then by name.
    pub targets: Vec<Target>,
    /// The direct dependencies in Cargo's declaration order, one link per entry.
    /// They are not part of the report.
    #[serde(skip)]
    pub links: Vec<Link>,
    /// The names of the features of the package. They are not part of the report.
    #[serde(skip)]
    pub features: Vec<String>,
    /// True when a registry can publish the package: `publish` is not `false`
    /// in its manifest. It is not part of the report.
    #[serde(skip)]
    pub published: bool,
    /// True for a package of a consumer workspace, for example `fuzz/`. Its
    /// code counts as a use, and it gets no finding. It is not part of the
    /// report.
    #[serde(skip)]
    pub consumer: bool,
}

/// The section of `Cargo.toml` that declares a dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// `[dependencies]`.
    Normal,
    /// `[dev-dependencies]`.
    Dev,
    /// `[build-dependencies]`.
    Build,
}

/// One direct dependency of a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The package name of the dependency.
    pub package: String,
    /// True when this declaration points to a workspace member.
    pub workspace: bool,
    /// The `package = "..."` rename: the key in `Cargo.toml`, when it differs
    /// from the package name.
    pub rename: Option<String>,
    /// The section of the dependency.
    pub kind: LinkKind,
    /// The `cfg` or target triple of a `[target.'...'.dependencies]` table.
    pub platform: Option<String>,
    /// True for an optional dependency, which a feature enables.
    pub optional: bool,
}

/// One target of a member.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Target {
    /// The target name.
    pub name: String,
    /// The target kinds, for example `lib`, `bin` or `test`.
    pub kind: Vec<String>,
    /// The root source file, relative to the workspace root.
    pub src_path: String,
    /// The Rust edition of the target.
    pub edition: String,
    /// The features that the target needs. They are not part of the report.
    #[serde(skip)]
    pub required_features: Vec<String>,
    /// True when rustdoc tests the documentation of the target. It is not part
    /// of the report.
    #[serde(skip)]
    pub doctest: bool,
}

/// Reads the workspace. Cargo does not resolve dependencies, does not use the
/// network and does not write `Cargo.lock`. `cargo_flags` go to
/// `cargo metadata`, for example `--offline`.
pub fn load(manifest_path: Option<&Path>, cargo_flags: &[String]) -> Result<Workspace, CliError> {
    let metadata = metadata(manifest_path, false, cargo_flags)?;
    keep_inputs(&metadata)?;
    Ok(model(&metadata))
}

/// Reads the workspace and resolves the dependencies with all features on.
/// Cargo can use the network. `cargo_flags` go to both `cargo metadata`
/// calls, the `--no-deps` call and the resolve, for example `--offline`.
/// `Cargo.lock` stays as it was before the call, see [`keep_lock`]. The raw
/// metadata has the library names and the `links` keys of the dependencies.
pub fn load_resolved(
    manifest_path: Option<&Path>,
    cargo_flags: &[String],
) -> Result<(Workspace, cargo_metadata::Metadata), CliError> {
    let root = metadata(manifest_path, false, cargo_flags)?.workspace_root;
    let metadata = keep_lock(root.as_std_path(), cargo_flags, |flags| {
        metadata(manifest_path, true, flags)
    })??;
    keep_inputs(&metadata)?;
    Ok((model(&metadata), metadata))
}

/// Runs Cargo through `run` with `cargo_flags` and keeps `Cargo.lock` as it is.
///
/// The first run has `--locked`, so Cargo does not write the file, and a
/// `cargo update` at the same moment stays. A run without the flag follows when
/// the lock file is missing or the first run fails. The text of the error does
/// not decide this, because it can change with the version of Cargo. The second
/// run removes a new lock file and writes back the old bytes of a changed one.
pub fn keep_lock<T, E>(
    root: &Path,
    cargo_flags: &[String],
    run: impl Fn(&[String]) -> Result<T, E>,
) -> Result<Result<T, E>, CliError> {
    if cargo_flags
        .iter()
        .any(|flag| flag == LOCKED || flag == "--frozen")
    {
        return Ok(run(cargo_flags));
    }
    let path = root.join(LOCK_FILE);
    if path.exists() {
        let mut locked = cargo_flags.to_vec();
        locked.push(LOCKED.to_owned());
        let result = run(&locked);
        if result.is_ok() {
            return Ok(result);
        }
    }
    let lock = LockGuard::new(path)?;
    let result = run(cargo_flags);
    lock.restore()?;
    Ok(result)
}

/// The flag that stops Cargo from a write of the lock file.
const LOCKED: &str = "--locked";

/// The name of the lock file in the workspace root.
const LOCK_FILE: &str = "Cargo.lock";

/// The bytes of the lock file before a call that can write it.
struct LockGuard {
    path: PathBuf,
    before: Option<Vec<u8>>,
    restored: bool,
}

impl LockGuard {
    fn new(path: PathBuf) -> Result<Self, CliError> {
        let before = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(lock_error("read", &path, &err)),
        };
        Ok(Self {
            path,
            before,
            restored: false,
        })
    }

    /// Puts the lock file back in its state before the call.
    fn restore(mut self) -> Result<(), CliError> {
        self.restored = true;
        self.restore_inner()
    }

    fn restore_inner(&self) -> Result<(), CliError> {
        let after = match fs::read(&self.path) {
            Ok(bytes) => Some(bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(lock_error("read", &self.path, &err)),
        };
        if after == self.before {
            return Ok(());
        }
        match &self.before {
            Some(bytes) => match crate::fsio::write_atomic(&self.path, bytes) {
                // A read-only folder can still contain a writable lock file.
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    fs::write(&self.path, bytes)
                }
                result => result,
            }
            .map_err(|err| lock_error("restore", &self.path, &err)),
            None => match fs::remove_file(&self.path) {
                // Another run can remove the new lock file first.
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                removed => removed.map_err(|err| lock_error("remove", &self.path, &err)),
            },
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self.restore_inner();
        }
    }
}

fn lock_error(action: &str, path: &Path, err: &io::Error) -> CliError {
    CliError::new(
        ErrorCode::MetadataFailed,
        format!("cannot {action} `{}`: {err}", path.display()),
    )
}

/// Runs `cargo metadata`. `resolve` is `None` for a run without the
/// dependencies, or the extra flags for a run that resolves them with all
/// features on.
fn metadata(
    manifest_path: Option<&Path>,
    resolve: bool,
    cargo_flags: &[String],
) -> Result<cargo_metadata::Metadata, CliError> {
    let mut command = MetadataCommand::new();
    // An escape code before `error` hides the cause of a failed run.
    command.env("CARGO_TERM_COLOR", "never");
    if resolve {
        command.features(cargo_metadata::CargoOpt::AllFeatures);
    } else {
        command.no_deps();
    }
    command.other_options(cargo_flags.to_vec());
    if let Some(path) = manifest_path {
        check_manifest(path)?;
        command.manifest_path(path);
    }
    run_metadata(&command).map_err(|err| metadata_error(&err, resolve))
}

/// Runs a configured Cargo metadata command and counts the process.
pub fn run_metadata(
    command: &MetadataCommand,
) -> Result<cargo_metadata::Metadata, cargo_metadata::Error> {
    crate::work::count(crate::work::Work::CargoSpawns);
    #[expect(
        clippy::disallowed_methods,
        reason = "the workspace loader is the one module that spawns a process: `cargo metadata`"
    )]
    command.exec()
}

/// The folders of the first workspace that the run read.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub root: Arc<Path>,
    pub target_dir: PathBuf,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

fn lock_loaded() -> MutexGuard<'static, Option<Loaded>> {
    LOADED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folders of the first workspace that the run read, or `None` before the
/// first read. The GitHub formats rebase each path from its root to the
/// repository root.
pub fn loaded() -> Option<Loaded> {
    lock_loaded().clone()
}

/// Starts the next run of a long session. Its workspace can have other
/// folders, and an equal root gets a new pointer.
pub fn forget_loaded() {
    *lock_loaded() = None;
}

/// The files that the user told the run to write.
#[derive(Debug, Default)]
pub struct Outputs {
    /// The report files, the snapshot and the test map.
    pub files: Vec<PathBuf>,
    /// The file of `--save-baseline`. It can replace the configured baseline.
    pub baseline: Option<PathBuf>,
    /// The files of the input flags, which no output can replace.
    pub inputs: Vec<PathBuf>,
}

static OUTPUTS: Mutex<Outputs> = Mutex::new(Outputs {
    files: Vec::new(),
    baseline: None,
    inputs: Vec::new(),
});

/// Sets the files that the next run writes. Each read of a workspace checks
/// them, so a command cannot start its work with an output that is an input.
pub fn set_outputs(outputs: Outputs) {
    *OUTPUTS.lock().unwrap_or_else(PoisonError::into_inner) = outputs;
}

/// Refuses an output that is a manifest, the lock file, a target file or the
/// configured baseline of the workspace. Each of them can be a link, so the
/// name of the output does not decide this.
fn keep_inputs(metadata: &Metadata) -> Result<(), CliError> {
    let outputs = OUTPUTS.lock().unwrap_or_else(PoisonError::into_inner);
    if outputs.files.is_empty() && outputs.baseline.is_none() {
        return Ok(());
    }
    let root = metadata.workspace_root.as_std_path();
    let mut inputs = outputs.inputs.clone();
    inputs.extend([root.join("Cargo.toml"), root.join(LOCK_FILE)]);
    for package in metadata.packages.iter().filter(|p| p.source.is_none()) {
        inputs.push(package.manifest_path.clone().into());
        inputs.extend(package.targets.iter().map(|t| t.src_path.clone().into()));
        let folders = package.dependencies.iter().filter_map(|d| d.path.as_ref());
        inputs.extend(folders.map(|folder| folder.join("Cargo.toml").into()));
    }
    if let Some(path) = &outputs.baseline {
        check_output(path, &inputs)?;
    }
    inputs.extend(outputs.baseline.clone());
    let baseline = metadata.workspace_metadata.pointer("/fallow/baseline");
    inputs.extend(baseline.and_then(Value::as_str).map(|path| root.join(path)));
    outputs
        .files
        .iter()
        .try_for_each(|path| check_output(path, &inputs))
}

/// Checks the outputs of a command that reads no workspace, against the
/// workspaces of the current folder and of the folder of each output. A folder
/// with no workspace, or with one that Cargo cannot read, has no check.
pub fn check_outputs_nearby() -> Result<(), CliError> {
    let files = OUTPUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .files
        .clone();
    if files.is_empty() {
        return Ok(());
    }
    let files = files.iter().filter_map(|path| crate::fsio::resolve(path));
    let mut folders: BTreeSet<PathBuf> = files
        .filter_map(|file| file.parent().map(Path::to_path_buf))
        .collect();
    folders.extend(crate::fsio::resolve(Path::new(".")));
    for folder in folders {
        let mut command = MetadataCommand::new();
        // This check is no reason to download a toolchain.
        command.env("RUSTUP_AUTO_INSTALL", "0");
        command.no_deps().current_dir(folder);
        if let Ok(metadata) = run_metadata(&command) {
            keep_inputs(&metadata)?;
        }
    }
    Ok(())
}

/// Refuses the output `path` when it has the name of a source file, or when it
/// is one of `inputs` through a link or another spelling. A device such as
/// `/dev/null` has no content to lose, so two flags can name it.
pub fn check_output(path: &Path, inputs: &[impl AsRef<Path>]) -> Result<(), CliError> {
    let refuse = |text: &str| {
        Err(CliError::new(
            ErrorCode::InvalidArgument,
            format!("{} {text}", path.display()),
        ))
    };
    if path.metadata().is_ok_and(|meta| !meta.is_file()) {
        return Ok(());
    }
    let real = crate::fsio::resolve(path);
    if is_source(path) || real.as_deref().is_some_and(is_source) {
        return refuse("is a source file of the project");
    }
    let is_input = |input: &Path| crate::fsio::resolve(input) == real;
    if real.is_some() && inputs.iter().any(|input| is_input(input.as_ref())) {
        return refuse(
            "is an input or another output of the run. Use distinct paths for the input and output files",
        );
    }
    Ok(())
}

/// True for the name of a file that Cargo or the Rust compiler reads.
fn is_source(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name == "Cargo.toml" || name == LOCK_FILE || name.as_encoded_bytes().ends_with(b".rs")
    })
}

/// The absolute target folder without `.`, `..` and links, in the form of the
/// paths under `root`. Cargo keeps the dots of a relative setting, and the
/// folder does not always exist. When a link has no target, the place is not
/// known and the path stays as it is.
pub fn target_dir(root: &Path, setting: &Path) -> PathBuf {
    let Some(folder) = crate::fsio::resolve(setting) else {
        return setting.to_path_buf();
    };
    let inside = crate::fsio::canonical(root)
        .ok()
        .and_then(|real| Some(root.join(folder.strip_prefix(real).ok()?)));
    inside.unwrap_or(folder)
}

/// The map of the `pairs`. Each other iterator type compiles its own copy of the
/// sort behind `collect`, so the callers share this function.
pub fn text_map(pairs: &mut dyn Iterator<Item = (String, String)>) -> BTreeMap<String, String> {
    pairs.collect()
}

/// Sorts the members by name and then by manifest path.
pub fn sort_members(members: &mut [Member]) {
    members.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.manifest_path.cmp(&b.manifest_path))
    });
}

fn model(metadata: &cargo_metadata::Metadata) -> Workspace {
    let root = metadata.workspace_root.clone();
    lock_loaded().get_or_insert_with(|| Loaded {
        root: Arc::from(root.as_std_path()),
        target_dir: target_dir(root.as_std_path(), metadata.target_directory.as_std_path()),
    });
    let mut members = members(&metadata.workspace_packages(), Origin::Workspace(metadata));
    sort_members(&mut members);
    Workspace {
        root,
        target_dir: metadata.target_directory.clone(),
        members,
        metadata: metadata.workspace_metadata.clone(),
    }
}

fn check_manifest(path: &Path) -> Result<(), CliError> {
    if path.is_file() {
        return Ok(());
    }
    Err(CliError::new(
        ErrorCode::ManifestNotFound,
        format!("the manifest `{}` does not exist", path.display()),
    )
    .with_help("Pass the path to a Cargo.toml file with --manifest-path."))
}

fn metadata_error(err: &cargo_metadata::Error, resolve: bool) -> CliError {
    let message = match err {
        cargo_metadata::Error::CargoMetadata { stderr } => {
            first_cargo_error(stderr).unwrap_or_else(|| err.to_string())
        }
        _ => err.to_string(),
    };
    CliError::new(
        ErrorCode::MetadataFailed,
        format!("cargo metadata failed: {message}"),
    )
    .with_help(if resolve {
        "The command resolves the dependencies with all features on, so a feature \
         that needs an unavailable dependency fails it. Run `cargo metadata \
         --all-features --format-version 1` in the workspace to see the full error."
    } else {
        "Run `cargo metadata --no-deps` in the workspace to see the full error."
    })
}

/// The first error line of the cargo stderr, with its location when cargo
/// prints one on the next line. Cargo and rustup can print progress and warnings
/// before the error. The first line counts when no line starts with `error`.
fn first_cargo_error(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.iter().position(|line| line.starts_with("error"));
    let mut lines = lines.into_iter().skip(start.unwrap_or(0));
    let first = lines.next()?;
    let message = first.strip_prefix("error: ").unwrap_or(first);
    let location = lines.next().and_then(|line| line.strip_prefix("--> "));
    Some(location.map_or_else(
        || message.to_owned(),
        |location| format!("{message} ({location})"),
    ))
}

/// A consumer can depend on the main workspace or on another consumer.
#[derive(Clone, Copy)]
enum Origin<'a> {
    Workspace(&'a Metadata),
    Consumers(&'a Workspace),
}

fn members(packages: &[&Package], origin: Origin<'_>) -> Vec<Member> {
    let root = match origin {
        Origin::Workspace(metadata) => &metadata.workspace_root,
        Origin::Consumers(workspace) => &workspace.root,
    };
    packages
        .iter()
        .map(|package| {
            let links = package
                .dependencies
                .iter()
                .map(|dependency| {
                    let local = targets_member(origin, packages, package, dependency);
                    link_of(dependency, local)
                })
                .collect();
            member(root, package, links, matches!(origin, Origin::Consumers(_)))
        })
        .collect()
}

/// Cargo can select a registry package even when the member has the same version.
/// Without a resolve, a compatible requirement can refer to a local `[patch]`.
fn targets_member(
    origin: Origin<'_>,
    packages: &[&Package],
    package: &Package,
    dependency: &Dependency,
) -> bool {
    let Some(other) = packages
        .iter()
        .find(|other| other.name.as_str() == dependency.name)
    else {
        return matches!(origin, Origin::Consumers(workspace) if targets_parent(workspace, dependency));
    };
    if let Origin::Workspace(metadata) = origin
        && let Some(resolved) = resolved_packages(metadata, package, dependency)
    {
        return resolved.iter().any(|target| target.id == other.id);
    }
    match &dependency.path {
        Some(path) => matches_folder(path, &other.manifest_path),
        None => matches_version(dependency, &other.version),
    }
}

/// A consumer can depend on a member outside its own workspace.
fn targets_parent(workspace: &Workspace, dependency: &Dependency) -> bool {
    workspace.members.iter().any(|other| {
        other.name == dependency.name
            && match &dependency.path {
                Some(path) => matches_folder(path, &workspace.root.join(&other.manifest_path)),
                None => Version::parse(&other.version)
                    .is_ok_and(|version| matches_version(dependency, &version)),
            }
    })
}

/// A consumer can use a symlink to the member folder.
fn matches_folder(path: &Utf8Path, manifest: &Utf8Path) -> bool {
    let Some(folder) = manifest.parent() else {
        return false;
    };
    path == folder
        || matches!((path.canonicalize(), folder.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Cargo reports `*` for a Git dependency without a version. Unlike a registry
/// wildcard, that declaration can select a prerelease through `[patch]`.
fn matches_version(dependency: &Dependency, version: &Version) -> bool {
    dependency.req.matches(version)
        || (dependency.req.comparators.is_empty()
            && dependency
                .source
                .as_ref()
                .is_some_and(|source| source.repr.starts_with("git+")))
}

/// The crate name of a target name.
pub fn crate_name(target: &str) -> String {
    target.replace('-', "_")
}

/// True for a target that gives a crate name to other crates.
pub fn is_library(target: &cargo_metadata::Target) -> bool {
    target.kind.iter().any(|kind| {
        matches!(
            kind,
            TargetKind::Lib
                | TargetKind::RLib
                | TargetKind::DyLib
                | TargetKind::CDyLib
                | TargetKind::StaticLib
                | TargetKind::ProcMacro
        )
    })
}

/// The library name in Rust code, before a dependency rename.
pub fn lib_name(package: &Package) -> Option<String> {
    package
        .targets
        .iter()
        .find(|target| is_library(target))
        .map(|target| crate_name(&target.name))
}

/// Cargo groups the edges by library name or alias, then by kind and platform.
/// A package can use different versions of the same dependency under different names.
pub fn resolved_packages<'a>(
    metadata: &'a Metadata,
    package: &Package,
    dependency: &Dependency,
) -> Option<Vec<&'a Package>> {
    let node = metadata
        .resolve
        .as_ref()?
        .nodes
        .iter()
        .find(|node| node.id == package.id)?;
    let found: Vec<_> = metadata
        .packages
        .iter()
        .filter(|target| target.name.as_str() == dependency.name)
        .filter(|target| {
            let name = dependency
                .rename
                .as_deref()
                .map_or_else(|| lib_name(target), |rename| Some(crate_name(rename)));
            node.deps.iter().any(|edge| {
                edge.pkg == target.id
                    && Some(&edge.name) == name.as_ref()
                    && edge.dep_kinds.iter().any(|kind| {
                        kind.kind == dependency.kind && kind.target == dependency.target
                    })
            })
        })
        .collect();
    (!found.is_empty()).then_some(found)
}

fn member(root: &Utf8Path, package: &Package, links: Vec<Link>, consumer: bool) -> Member {
    let mut targets: Vec<Target> = package
        .targets
        .iter()
        .map(|target| target_of(root, target))
        .collect();
    targets.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    Member {
        name: package.name.to_string(),
        version: package.version.to_string(),
        manifest_path: relative_path(root, &package.manifest_path),
        targets,
        links,
        features: package.features.keys().cloned().collect(),
        published: is_published(package),
        consumer,
    }
}

/// Cargo only lists the workspace packages with `--no-deps`.
pub fn consumer_packages(
    manifest: &Path,
    cargo_flags: &[String],
) -> Result<Vec<Package>, CliError> {
    Ok(metadata(Some(manifest), false, cargo_flags)?.packages)
}

/// Resolve the links after all consumer packages have joined the graph.
pub fn consumer_members(workspace: &Workspace, packages: &[Package]) -> Vec<Member> {
    let packages: Vec<_> = packages.iter().collect();
    members(&packages, Origin::Consumers(workspace))
}

/// True for a package that a registry can publish: `publish` is not `false`
/// and not an empty list in its manifest.
pub fn is_published(package: &Package) -> bool {
    package
        .publish
        .as_ref()
        .is_none_or(|registries| !registries.is_empty())
}

fn link_of(dependency: &Dependency, workspace: bool) -> Link {
    Link {
        package: dependency.name.clone(),
        workspace,
        rename: dependency.rename.clone(),
        kind: match dependency.kind {
            DependencyKind::Development => LinkKind::Dev,
            DependencyKind::Build => LinkKind::Build,
            _ => LinkKind::Normal,
        },
        platform: dependency.target.as_ref().map(ToString::to_string),
        optional: dependency.optional,
    }
}

fn target_of(root: &Utf8Path, target: &CargoTarget) -> Target {
    Target {
        name: target.name.clone(),
        kind: target.kind.iter().map(ToString::to_string).collect(),
        src_path: relative_path(root, &target.src_path),
        edition: target.edition.as_str().to_owned(),
        required_features: target.required_features.clone(),
        doctest: target.doctest,
    }
}

/// The path relative to `root`, with `/` separators. A path outside `root`
/// stays absolute, with `/` separators.
pub fn relative_path(root: &Utf8Path, path: &Utf8Path) -> String {
    path.strip_prefix(root).map_or_else(
        |_| path.as_str().replace(std::path::MAIN_SEPARATOR, "/"),
        |relative| {
            relative
                .components()
                .map(|part| part.as_str())
                .collect::<Vec<_>>()
                .join("/")
        },
    )
}

/// The absolute path of a relative report path.
pub fn absolute_path(root: &Utf8Path, relative: &str) -> PathBuf {
    root.join(relative).into_std_path_buf()
}

/// Runs `cargo check --workspace --all-targets` with `flags`, for example
/// `--offline`, and with `--all-features` when `all_features` is true.
/// It uses the JSON message format.
/// Returns the compiler warnings of a passing build, or the compiler errors
/// of a failing build.
pub fn cargo_check(
    manifest_path: Option<&Path>,
    root: &Path,
    flags: &[String],
    all_features: bool,
) -> Result<Vec<Diagnostic>, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    #[expect(
        clippy::disallowed_methods,
        reason = "the workspace loader is the one module that spawns cargo: `cargo check` after `fix`"
    )]
    let mut command = std::process::Command::new(cargo);
    // A relative `--manifest-path` names a file from the current folder, the
    // same as for `cargo metadata`, so only a run without it starts at the root.
    if manifest_path.is_none() {
        command.current_dir(root);
    }
    command
        .args([
            "check",
            "--workspace",
            "--all-targets",
            "--quiet",
            "--message-format",
            "json",
        ])
        .args(flags);
    // `--all-features` is a flag of `check`, so it comes after the command.
    if all_features {
        command.arg("--all-features");
    }
    if let Some(path) = manifest_path {
        command.arg("--manifest-path").arg(path);
    }
    crate::work::count(crate::work::Work::CargoSpawns);
    let output = command
        .output()
        .map_err(|err| format!("cannot run `cargo check`: {err}"))?;
    let diagnostics = diagnostics(&String::from_utf8_lossy(&output.stdout));
    if output.status.success() {
        return Ok(diagnostics
            .into_iter()
            .filter(|diagnostic| !diagnostic.error)
            .collect());
    }
    let mut errors: Vec<String> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.error)
        .map(Diagnostic::line)
        .collect();
    if errors.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        errors = stderr
            .lines()
            .filter(|line| line.starts_with("error") || line.contains(": error"))
            .map(str::to_owned)
            .collect();
    }
    Err(if errors.is_empty() {
        format!("`cargo check` failed with {}", output.status)
    } else {
        errors.join("\n")
    })
}

/// The arguments of `cargo tree` after the scope.
const TREE_ARGS: [&str; 6] = [
    "--edges",
    "normal,build",
    "--prefix",
    "none",
    "--format",
    "{p} [{f}]",
];

/// Runs `cargo tree` with the scope arguments, for example `--workspace`, and
/// the arguments of the `feature-unification-drift` rule. Returns the output,
/// or the first error line of cargo. Callers wrap one or more calls in
/// [`keep_lock`] so `Cargo.lock` stays as it was before the run.
pub fn cargo_tree(
    manifest_path: Option<&Path>,
    root: &Path,
    flags: &[String],
    scope: &[&str],
) -> Result<String, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    #[expect(
        clippy::disallowed_methods,
        reason = "the workspace loader is the one module that spawns cargo: `cargo tree` for the feature drift rule"
    )]
    let mut command = std::process::Command::new(cargo);
    if manifest_path.is_none() {
        command.current_dir(root);
    }
    command.arg("tree").args(scope).args(TREE_ARGS).args(flags);
    if let Some(path) = manifest_path {
        command.arg("--manifest-path").arg(path);
    }
    crate::work::count(crate::work::Work::CargoSpawns);
    let output = command
        .output()
        .map_err(|err| format!("cannot run `cargo tree`: {err}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .find(|line| line.starts_with("error"))
        .map_or_else(
            || format!("`cargo tree` failed with {}", output.status),
            str::to_owned,
        ))
}

/// The longest time that one `rustfmt` run can take.
const RUSTFMT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Formats Rust source text with `rustfmt` through stdin, so the run does not
/// follow `mod` declarations to other files. `rustfmt` reads its config from
/// `folder` and the folders above it. Returns `None` when `rustfmt` is not
/// available or cannot format the text.
pub fn rustfmt(text: &str, edition: &str, folder: &Path) -> Option<String> {
    use std::io::Write as _;

    let program = std::env::var_os("RUSTFMT").unwrap_or_else(|| "rustfmt".into());
    #[expect(
        clippy::disallowed_methods,
        reason = "`fix` formats the files that it changed, when the files were formatted before"
    )]
    let mut child = std::process::Command::new(program)
        .args(["--edition", edition, "--emit", "stdout"])
        .current_dir(folder)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?;
    let input = text.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut stdout, &mut out).map(|_| out)
    });
    // A `rustfmt` that does not end, for example a toolchain shim that waits
    // for a download, does not hold the run.
    let deadline = std::time::Instant::now() + RUSTFMT_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    writer.join().ok()?.ok()?;
    let out = reader.join().ok()?.ok()?;
    if !status.success() {
        return None;
    }
    String::from_utf8(out).ok()
}

/// The parser edition for the edition name in the Cargo metadata. A name that
/// this version of the parser does not know gets its newest edition.
pub fn parse_edition(name: &str) -> Edition {
    match name {
        "2015" => Edition::Edition2015,
        "2018" => Edition::Edition2018,
        "2021" => Edition::Edition2021,
        "2024" => Edition::Edition2024,
        _ => Edition::CURRENT,
    }
}

/// One compiler message from `cargo check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// True for an error, false for a warning.
    pub error: bool,
    /// The lint or error code, for example `private_interfaces` or `E0603`.
    pub code: String,
    /// The message.
    pub message: String,
    /// The file of the primary span.
    pub file: String,
    /// The one-based line of the primary span.
    pub line: u64,
    /// The one-based column of the primary span.
    pub column: u64,
    /// The file, the first line and the last line of each span. A warning
    /// that names no item, for example "multiple fields are never read",
    /// marks each item with a span.
    pub spans: Vec<(String, u64, u64)>,
}

impl Diagnostic {
    /// The message as one line in the short format of the compiler.
    pub fn line(&self) -> String {
        let level = if self.error { "error" } else { "warning" };
        let code = if self.code.is_empty() {
            String::new()
        } else {
            format!("[{}]", self.code)
        };
        if self.file.is_empty() {
            return format!("{level}{code}: {}", self.message);
        }
        format!(
            "{}:{}:{}: {level}{code}: {}",
            self.file, self.line, self.column, self.message
        )
    }
}

/// The compiler messages in the JSON output of `cargo check`. A line that is
/// not a compiler message is skipped.
pub fn diagnostics(stdout: &str) -> Vec<Diagnostic> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value["reason"] == "compiler-message")
        .filter_map(|value| {
            let message = &value["message"];
            let level = message["level"].as_str()?;
            if level != "warning" && level != "error" {
                return None;
            }
            let all = message["spans"].as_array().map_or_default(Vec::as_slice);
            let span = all
                .iter()
                .find(|span| span["is_primary"] == true)
                .or_else(|| all.first())
                .cloned()
                .unwrap_or(Value::Null);
            let spans = all
                .iter()
                .filter_map(|span| {
                    let start = span["line_start"].as_u64()?;
                    Some((
                        span["file_name"].as_str()?.to_owned(),
                        start,
                        span["line_end"].as_u64().unwrap_or(start),
                    ))
                })
                .collect();
            Some(Diagnostic {
                error: level == "error",
                code: message["code"]["code"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                message: message["message"].as_str().unwrap_or_default().to_owned(),
                file: span["file_name"].as_str().unwrap_or_default().to_owned(),
                line: span["line_start"].as_u64().unwrap_or(0),
                column: span["column_start"].as_u64().unwrap_or(0),
                spans,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io_error(err: CliError) -> io::Error {
        io::Error::other(err.message)
    }

    #[test]
    fn a_git_patch_without_a_version_can_select_a_prerelease() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let manifest = dir.path().join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [workspace]\nmembers = [\"shared\"]\n\
             [dependencies]\nshared = \"*\"\n\
             preview = { package = \"shared\", git = \"https://example.com/shared\" }\n\
             [patch.\"https://example.com/shared\"]\nshared = { path = \"shared\" }\n",
        )?;
        fs::create_dir_all(dir.path().join("shared/src"))?;
        fs::create_dir(dir.path().join("src"))?;
        fs::write(dir.path().join("src/lib.rs"), "")?;
        fs::write(dir.path().join("shared/src/lib.rs"), "")?;
        fs::write(
            dir.path().join("shared/Cargo.toml"),
            "[package]\nname = \"shared\"\nversion = \"0.2.0-dev\"\nedition = \"2024\"\n",
        )?;
        let workspace = load(Some(&manifest), &["--offline".into()]).map_err(io_error)?;
        let links = &workspace.members[0].links;
        assert!(
            links
                .iter()
                .any(|link| link.rename.is_some() && link.workspace)
        );
        assert!(
            links
                .iter()
                .any(|link| link.rename.is_none() && !link.workspace)
        );
        Ok(())
    }

    fn changed_lock(path: &Path) -> io::Result<LockGuard> {
        fs::write(path, b"old")?;
        let guard = LockGuard::new(path.to_owned()).map_err(io_error)?;
        fs::write(path, b"new")?;
        Ok(guard)
    }

    #[test]
    fn a_restore_replaces_the_lock_file_through_a_rename() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(LOCK_FILE);
        let guard = changed_lock(&path)?;
        let seen = dir.path().join("seen");
        fs::hard_link(&path, &seen)?;

        guard.restore().map_err(io_error)?;
        assert_eq!(fs::read(path)?, b"old");
        assert_eq!(fs::read(seen)?, b"new");
        Ok(())
    }

    /// Unix only: Windows has no file mode.
    #[cfg(unix)]
    #[test]
    fn a_restore_works_in_a_folder_without_write_permission() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join(LOCK_FILE);
        let guard = changed_lock(&path)?;
        let permissions = fs::metadata(dir.path())?.permissions();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555))?;
        let result = guard.restore();
        fs::set_permissions(dir.path(), permissions)?;

        result.map_err(io_error)?;
        assert_eq!(fs::read(path)?, b"old");
        Ok(())
    }

    /// Unix only: a symlink on Windows needs a privilege.
    #[cfg(unix)]
    #[test]
    fn a_restore_keeps_a_link_and_an_unchanged_file() -> io::Result<()> {
        use std::os::unix::fs::{MetadataExt as _, symlink};

        let dir = tempfile::tempdir()?;
        let path = dir.path().join(LOCK_FILE);
        let target = dir.path().join("target");
        symlink(&target, &path)?;
        changed_lock(&path)?.restore().map_err(io_error)?;
        assert_eq!(fs::read_link(&path)?, target);
        assert_eq!(fs::read(&target)?, b"old");

        fs::rename(target, &path)?;
        let inode = fs::metadata(&path)?.ino();
        let guard = LockGuard::new(path.clone()).map_err(io_error)?;
        guard.restore().map_err(io_error)?;
        assert_eq!(fs::metadata(path)?.ino(), inode);
        Ok(())
    }

    #[test]
    fn cargo_error_keeps_its_location() {
        let stderr = "error: unclosed table, expected `]`\n --> /w/Cargo.toml:1:9\n  |\n";
        assert_eq!(
            first_cargo_error(stderr).as_deref(),
            Some("unclosed table, expected `]` (/w/Cargo.toml:1:9)")
        );
        assert_eq!(first_cargo_error("\n\n"), None);
        assert_eq!(
            first_cargo_error(
                "info: syncing channel updates\n    Updating crates.io index\n\
                 error: no matching package\n"
            )
            .as_deref(),
            Some("no matching package")
        );
        assert_eq!(
            first_cargo_error("error: no members\nCaused by:\n").as_deref(),
            Some("no members")
        );
    }

    #[test]
    fn path_inside_root_becomes_relative() {
        let root = Utf8Path::new("/work/repo");
        let path = Utf8Path::new("/work/repo/crates/a/src/lib.rs");
        assert_eq!(relative_path(root, path), "crates/a/src/lib.rs");
        assert_eq!(
            relative_path(root, Utf8Path::new("/work/repo/Cargo.toml")),
            "Cargo.toml"
        );
    }

    #[test]
    fn path_outside_root_stays_absolute() {
        let root = Utf8Path::new("/work/repo");
        assert_eq!(
            relative_path(root, Utf8Path::new("/other/x/lib.rs")),
            "/other/x/lib.rs"
        );
    }

    #[test]
    fn prefix_match_needs_a_whole_component() {
        let root = Utf8Path::new("/work/repo");
        assert_eq!(
            relative_path(root, Utf8Path::new("/work/repo-b/lib.rs")),
            "/work/repo-b/lib.rs"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_separators_become_slashes() {
        let root = Utf8Path::new(r"C:\work\repo");
        assert_eq!(
            relative_path(root, Utf8Path::new(r"C:\work\repo\crates\a\lib.rs")),
            "crates/a/lib.rs"
        );
    }

    #[test]
    fn edition_names_map_to_the_parser_editions() {
        assert_eq!(parse_edition("2015"), Edition::Edition2015);
        assert_eq!(parse_edition("2018"), Edition::Edition2018);
        assert_eq!(parse_edition("2021"), Edition::Edition2021);
        assert_eq!(parse_edition("2024"), Edition::Edition2024);
        assert_eq!(parse_edition("2099"), Edition::CURRENT);
    }

    #[test]
    fn a_compiler_message_line_gives_a_diagnostic() {
        let stdout = "{\"reason\":\"compiler-artifact\"}\n\
            {\"reason\":\"compiler-message\",\"message\":{\"level\":\"warning\",\"message\":\"m\",\
            \"code\":{\"code\":\"private_interfaces\"},\"spans\":[{\"file_name\":\"a.rs\",\
            \"line_start\":3,\"column_start\":5,\"is_primary\":true}]}}\nnot json\n";
        let found = diagnostics(stdout);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line(), "a.rs:3:5: warning[private_interfaces]: m");
    }

    #[test]
    fn a_message_without_a_file_has_no_place() {
        let message = Diagnostic {
            error: true,
            code: String::new(),
            message: "aborting".to_owned(),
            file: String::new(),
            line: 0,
            column: 1,
            spans: Vec::new(),
        };
        assert_eq!(message.line(), "error: aborting");
    }

    #[test]
    fn each_span_of_a_message_gives_its_lines() {
        let stdout = "{\"reason\":\"compiler-message\",\"message\":{\"level\":\"warning\",\
            \"message\":\"multiple fields are never read\",\"code\":{\"code\":\"dead_code\"},\
            \"spans\":[{\"file_name\":\"a.rs\",\"line_start\":3,\"line_end\":3,\"column_start\":5,\
            \"is_primary\":true},{\"file_name\":\"a.rs\",\"line_start\":7,\"column_start\":1}]}}\n";
        let found = diagnostics(stdout);
        assert_eq!(
            found[0].spans,
            [("a.rs".to_owned(), 3, 3), ("a.rs".to_owned(), 7, 7)]
        );
    }
}
