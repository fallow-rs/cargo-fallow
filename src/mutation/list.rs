//! The two modes of `mutants` that compile nothing and run no test: `--list` and
//! `--inspect <id> --no-build`. Both read the coverage map only from the cache.

use crate::error::CliError;
use crate::mutation::coverage::CoverageMap;
use crate::mutation::engine::{Engine, FoundRewrites, Stages, sort_rows};
use crate::mutation::plan::{Planned, rebuild_mutants, schema_mutants};
use crate::mutation::report::{Baseline, MapSource, MutantRow, RebuildInfo, SchemaInfo};
use crate::mutation::rewrites::FileRewrites;
use crate::mutation::selection::Selector;
use crate::mutation::status::Tier;

impl Engine<'_> {
    /// The map of this source from the cache, or `None`. The key of the map comes
    /// from the scratch copy, so the caller copies the source tree first. This reads
    /// files and asks `rustc` for its version, and it compiles nothing.
    pub fn cached_map(&self) -> Result<Option<CoverageMap>, CliError> {
        if !self.options.cache || !self.options.selection {
            return Ok(None);
        }
        let package = self.dirs.scratch.join(&self.package_dir);
        Ok(self
            .open_cache(&package)?
            .and_then(|cached| cached.cache.read_map(cached.key)))
    }

    /// The mutants that the schema build holds. With `--no-schema` there is none.
    pub(super) fn schema_tier_mutants(&self) -> Vec<Planned> {
        if self.options.no_schema {
            return Vec::new();
        }
        let mut planned = self.schema_operator_mutants();
        retain_only_ids(&self.options.only_ids, &mut planned);
        planned
    }

    /// The mutants that start as rebuilds. With `--no-schema`, the mutants of the
    /// schema operators come first.
    pub(super) fn rebuild_tier_mutants(&self, rewrites: &[FileRewrites]) -> Vec<Planned> {
        let mut planned = Vec::new();
        if self.options.no_schema {
            planned = self.schema_operator_mutants();
            for mutant in &mut planned {
                mutant.row.tier = Tier::Rebuild;
            }
        }
        if self.options.tier.has_rebuild() {
            planned.extend(rebuild_mutants(self.files, rewrites));
        }
        retain_only_ids(&self.options.only_ids, &mut planned);
        planned
    }

    fn schema_operator_mutants(&self) -> Vec<Planned> {
        if self.options.tier.has_schema() {
            schema_mutants(self.files)
        } else {
            Vec::new()
        }
    }

    /// Each mutant of this run with the status `pending`, or `excluded` when
    /// `--exclude` names its id, in the order of a report. A rebuild mutant is a
    /// candidate: a run can find that no build reads it. A map in the cache fills
    /// only the selection part.
    pub fn list(&self) -> Result<(Vec<MutantRow>, Stages), CliError> {
        let FoundRewrites {
            files: rewrites,
            outside_diff: rewrites_outside_diff,
            skipped,
        } = self.find_rewrites();
        let mut rows: Vec<MutantRow> = self
            .schema_tier_mutants()
            .into_iter()
            .chain(self.rebuild_tier_mutants(&rewrites))
            .map(|planned| {
                let mut row = planned.row;
                crate::mutation::report::exclude(&self.options.exclude, &mut row);
                row
            })
            .collect();
        sort_rows(&mut rows);
        let in_schema = rows.iter().filter(|row| row.tier == Tier::Schema).count();
        let selector = self.cached_map()?.map(Selector::new);
        let source = if selector.is_some() {
            MapSource::Cached
        } else {
            MapSource::None
        };
        let selection = self.selection_info(source, 0, selector.as_ref(), 0, &rows);
        let stages = Stages {
            baseline: Baseline::default(),
            schema: SchemaInfo {
                candidates: in_schema,
                ..SchemaInfo::default()
            },
            rebuild: RebuildInfo {
                candidates: rows.len() - in_schema,
                unknown_return_types: rewrites.iter().map(|file| file.unknown_return_types).sum(),
                probe_verified: false,
            },
            stopped_by: None,
            doctests: false,
            selection,
            rewrites_outside_diff,
            skipped,
            workspace: None,
            typecheck: None,
        };
        Ok((rows, stages))
    }
}

fn retain_only_ids(only_ids: &[String], planned: &mut Vec<Planned>) {
    if !only_ids.is_empty() {
        planned.retain(|mutant| only_ids.iter().any(|id| id == &mutant.row.id));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use crate::format::Format;
    use crate::mutation::coverage::CoverageMap;
    use crate::mutation::engine::Engine;
    use crate::mutation::files::CrateFile;
    use crate::mutation::guard::Guard;
    use crate::mutation::report::{GateFlags, MapSource};
    use crate::mutation::run::{Options, TierChoice};
    use crate::mutation::selection::Selector;
    use crate::mutation::sites::find_sites;
    use crate::mutation::workdir::WorkDirs;
    use crate::parse::Edition;

    fn crate_file(path: &str, source: &str) -> CrateFile {
        let Ok(found) = find_sites(source, Edition::Edition2021, path) else {
            panic!("the source must parse");
        };
        CrateFile {
            path: path.to_owned(),
            original: source.to_owned(),
            edition: Edition::Edition2021,
            found,
            is_root: false,
            under_cfg: false,
        }
    }

    fn options_of_one_file(file: &str) -> Options {
        Options {
            manifest_path: None,
            cargo_flags: Vec::new(),
            package: None,
            work_dir: None,
            target_cache: None,
            tier: TierChoice::All,
            jobs: 1,
            build_jobs: 1,
            memory_limit_mib: 0,
            low_memory_percent: 0,
            memory_guard: false,
            timeout: None,
            time_budget: None,
            max_mutants: None,
            retry: true,
            kill_matrix: true,
            keep: Vec::new(),
            weight: None,
            from_report: None,
            doctests: false,
            no_schema: false,
            selection: true,
            cache: true,
            no_run: false,
            keep_work_dir: false,
            test_workspace: false,
            files: vec![file.to_owned()],
            exclude: Vec::new(),
            only_ids: Vec::new(),
            verdicts: None,
            in_diff: None,
            gates: GateFlags::default(),
            inspect: None,
            no_build: false,
            list: true,
            show_skipped: false,
            typecheck: None,
            format: Format::Json,
            quiet: true,
        }
    }

    #[test]
    fn narrow_file_scope_limits_own_lines_with_a_cached_full_map() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let Ok(dirs) = WorkDirs::create(None, None, false, dir.path()) else {
            panic!("create work dirs");
        };
        let files = [
            crate_file("src/a.rs", "fn a() -> u8 {\n    1\n}\n"),
            crate_file("src/b.rs", "fn b() -> u8 {\n    2\n}\n"),
        ];
        let Ok(map) = serde_json::from_str::<CoverageMap>(
            r#"{
                "format": 2,
                "tests": ["p::p$one", "p::p$two"],
                "unmapped": [],
                "fail_alone": [],
                "files": {
                    "src/a.rs": {"known": [[1, 2]], "hits": {"0": [[1, 2]], "1": [[1, 1]]}},
                    "src/b.rs": {"known": [[1, 2]], "hits": {"0": [[1, 2]]}}
                }
            }"#,
        ) else {
            panic!("valid map json");
        };
        let selector = Selector::new(map);
        let guard = Guard::disabled();
        let mut options = options_of_one_file("src/a.rs");
        let selection = |opts: &Options| {
            let engine = Engine {
                options: opts,
                guard: &guard,
                dirs: &dirs,
                package_dir: PathBuf::new(),
                files: &files,
                start: Instant::now(),
                target_dir: dir.path().to_path_buf(),
                package: "p".to_owned(),
                changed: None,
                select: Vec::new(),
                target_state: crate::mutation::target_cache::TargetState::new(
                    &dirs,
                    &opts.cargo_flags,
                    &guard,
                    crate::mutation::target_cache::WorkspaceTarget {
                        root: dir.path().to_path_buf(),
                        members: vec!["p".to_owned()],
                        dependents: Vec::new(),
                        package: "p".to_owned(),
                    },
                ),
            };
            engine.selection_info(MapSource::Cached, 0, Some(&selector), 0, &[])
        };
        let narrowed = selection(&options);
        assert_eq!(
            narrowed.own_lines,
            [("p::p one".to_owned(), 1), ("p::p two".to_owned(), 0)].into()
        );
        options.files.clear();
        let full = selection(&options);
        assert_eq!(
            full.own_lines,
            [("p::p one".to_owned(), 3), ("p::p two".to_owned(), 0)].into()
        );
    }

    #[test]
    fn rebuild_only_logical_site_follows_tier_selection() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let Ok(dirs) = WorkDirs::create(None, None, false, dir.path()) else {
            panic!("create work dirs");
        };
        let source = "pub fn f(x: bool, s: &str) -> bool {\n    x && s.contains(\"a\nb\")\n}\n";
        let files = [crate_file("src/lib.rs", source)];
        let guard = Guard::disabled();
        let check = |tier: TierChoice| {
            let mut opts = options_of_one_file("src/lib.rs");
            opts.tier = tier;
            opts.cache = false;
            let engine = Engine {
                options: &opts,
                guard: &guard,
                dirs: &dirs,
                package_dir: PathBuf::new(),
                files: &files,
                start: Instant::now(),
                target_dir: dir.path().to_path_buf(),
                package: "p".to_owned(),
                changed: None,
                select: Vec::new(),
                target_state: crate::mutation::target_cache::TargetState::new(
                    &dirs,
                    &opts.cargo_flags,
                    &guard,
                    crate::mutation::target_cache::WorkspaceTarget {
                        root: dir.path().to_path_buf(),
                        members: vec!["p".to_owned()],
                        dependents: Vec::new(),
                        package: "p".to_owned(),
                    },
                ),
            };
            let found = engine.find_rewrites();
            let has = engine.has_mutant(&found.files);
            let Ok((rows, _)) = engine.list() else {
                panic!("list succeeds");
            };
            (has, rows)
        };
        let (schema_has, schema_rows) = check(TierChoice::Schema);
        assert!(!schema_has);
        assert!(schema_rows.is_empty(), "{schema_rows:?}");

        let (rebuild_has, rebuild_rows) = check(TierChoice::Rebuild);
        assert!(rebuild_has);
        assert!(
            rebuild_rows
                .iter()
                .any(|row| row.operator == "logical-operator" && row.tier == super::Tier::Rebuild),
            "{rebuild_rows:?}"
        );
    }
}
