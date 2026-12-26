//! The probe and the removal loop for the schema build.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use super::{BUILD_LIMIT, Engine, SchemaStage, summarize};
use crate::mutation::id::id_text;
use crate::mutation::removal::{
    Build, LoopResult, Removal, RoundRecord, render_all, run_loop, site_mutants,
};
use crate::mutation::report::{RemovedMutant, SchemaInfo, SchemaStatus};
use crate::mutation::schema::Mode;
use crate::mutation::schema_build::{Probed, SchemaWriter};
use crate::mutation::target_cache::BuildKind;
use crate::mutation::testrun::TestTree;

impl Engine<'_> {
    pub(super) fn schema_stage(
        &self,
        package: &Path,
        candidates: usize,
    ) -> io::Result<SchemaStage<'_>> {
        let source_bytes = self.files.iter().map(|file| file.original.len()).sum();
        let mut info = SchemaInfo {
            status: SchemaStatus::NoSites,
            source_bytes,
            schema_bytes: source_bytes,
            candidates,
            kept: candidates,
            probe_verified: true,
            ..SchemaInfo::default()
        };
        if candidates == 0 {
            return Ok(SchemaStage {
                info,
                ..SchemaStage::default()
            });
        }
        if self.options.test_workspace {
            // The probe also builds the members that depend on the package.
            let packages = self.target_state.package_and_dependents();
            self.target_state
                .switch(BuildKind::Schema, &packages, "clean-for-schema")?;
        } else {
            self.target_state
                .switch_package(BuildKind::Schema, "clean-for-schema")?;
        }
        let mut writer = SchemaWriter::new(self.files, &self.dirs.schema);
        let tree = self.tree(package, &self.dirs.target);
        let start = site_mutants(self.files).collect();
        // Probe first so Cargo can reuse the last successful build for the baseline.
        let mut probed = self.probe_schema(package, &mut writer, &start)?;
        let (result, bytes) = self.removal_loop(&mut writer, tree, start, "round")?;
        info.schema_bytes = bytes;
        info.round_log.clone_from(&result.log);
        info.last_errors = summarize(&result.last_errors);
        info.kept = result.kept.len();
        info.kept_under_cfg = self.count_under_cfg(&result.kept);
        info.removed = result
            .removed
            .iter()
            .map(|removal| self.removed_row(removal))
            .collect();
        let removed = result
            .removed
            .iter()
            .map(|removal| (removal.id, removal.message.clone()))
            .collect();
        let Some(rounds) = result.rounds else {
            info.status = SchemaStatus::NeverCompiled;
            info.rounds = -1;
            return Ok(SchemaStage {
                info,
                removed,
                never_compiled: true,
                ..SchemaStage::default()
            });
        };
        info.status = SchemaStatus::Compiled;
        info.rounds = i64::from(rounds);
        // The last probe pass checks unread sites without the switches it already found.
        // If a removed switch was still present, it could hide a nested site.
        for removal in &result.removed {
            if !probed.verified || !probed.read.remove(&removal.id) {
                probed = self.probe_schema(package, &mut writer, &result.kept)?;
                writer.write(&render_all(self.files, &result.kept, Mode::Schema))?;
                break;
            }
        }
        info.kept_compile_checked = probed.read.len();
        info.probe_verified = probed.verified;
        Ok(SchemaStage {
            info,
            writer: Some(writer),
            unread: probed.unread(&result.kept),
            kept: result.kept,
            read: probed.read,
            removed,
            never_compiled: false,
        })
    }

    fn probe_schema(
        &self,
        package: &Path,
        writer: &mut SchemaWriter<'_>,
        ids: &BTreeSet<u64>,
    ) -> io::Result<Probed> {
        self.probe(package, "probe", ids, |left| {
            writer
                .write(&render_all(self.files, left, Mode::Probe))
                .map(|_| ())
        })
    }

    /// Writes a schema with only the mutants in `start`, and removes each mutant that
    /// breaks the build of the workspace. Returns the mutants of the final schema, or
    /// no mutant when that schema never compiled.
    ///
    /// A member can enable a feature of the package. The build of the package does not
    /// read the code of that feature, so its removal loop cannot find these mutants.
    pub(super) fn workspace_schema(
        &self,
        stage: &mut SchemaStage<'_>,
        tree: TestTree<'_>,
        start: BTreeSet<u64>,
    ) -> io::Result<BTreeSet<u64>> {
        let Some(writer) = &mut stage.writer else {
            return Ok(BTreeSet::new());
        };
        let (result, _) = self.removal_loop(writer, tree, start, "workspace-round")?;
        let info = &mut stage.info;
        // The rounds of the package build come first in the report.
        let before = u32::try_from(info.round_log.len()).unwrap_or(u32::MAX);
        info.rounds += i64::try_from(result.log.len()).unwrap_or(i64::MAX);
        info.round_log
            .extend(result.log.iter().map(|record| RoundRecord {
                round: before + record.round,
                ..record.clone()
            }));
        info.last_errors = summarize(&result.last_errors);
        for removal in &result.removed {
            stage.kept.remove(&removal.id);
            stage.read.remove(&removal.id);
            info.removed.push(RemovedMutant {
                round: before + removal.round,
                ..self.removed_row(removal)
            });
        }
        info.kept = stage.kept.len();
        info.kept_under_cfg = self.count_under_cfg(&stage.kept);
        info.kept_compile_checked = stage.read.len();
        Ok(if result.rounds.is_some() {
            result.kept
        } else {
            BTreeSet::new()
        })
    }

    fn count_under_cfg(&self, kept: &BTreeSet<u64>) -> usize {
        self.files
            .iter()
            .flat_map(|file| {
                file.found
                    .sites
                    .iter()
                    .filter(|site| file.under_cfg || site.under_cfg)
            })
            .flat_map(|site| &site.mutants)
            .filter(|mutant| kept.contains(&mutant.id))
            .count()
    }

    fn removed_row(&self, removal: &Removal) -> RemovedMutant {
        let found = self.files.iter().find_map(|file| {
            file.found.sites.iter().find_map(|site| {
                site.mutants
                    .iter()
                    .find(|mutant| mutant.id == removal.id)
                    .map(|mutant| (file, site, mutant))
            })
        });
        RemovedMutant {
            id: id_text(removal.id),
            file: found.map_or_default(|(file, _, _)| file.path.clone()),
            line: found.map_or(0, |(file, site, _)| {
                file.original[..site.report_range().start]
                    .matches('\n')
                    .count()
                    + 1
            }),
            replacement: found.map_or_default(|(_, _, mutant)| {
                mutant
                    .text
                    .clone()
                    .unwrap_or_else(|| mutant.replacement.to_owned())
            }),
            round: removal.round,
            how: removal.how,
            code: removal.code.clone(),
            message: removal.message.clone(),
        }
    }

    /// Runs the removal loop on `tree` from the mutants in `start`. Also returns the
    /// size of the last schema.
    fn removal_loop(
        &self,
        writer: &mut SchemaWriter<'_>,
        tree: TestTree<'_>,
        start: BTreeSet<u64>,
        label: &str,
    ) -> io::Result<(LoopResult, usize)> {
        let mut round = 0_u32;
        let mut size = 0;
        let mut failed = None;
        let result = run_loop(self.files, start, |rendered| {
            round += 1;
            let compiled = writer.write(rendered).and_then(|bytes| {
                size = bytes;
                self.compile_within(tree, &format!("{label}-{round:02}"), BUILD_LIMIT, &[])
            });
            compiled.unwrap_or_else(|err| {
                failed = Some(err);
                Build::default()
            })
        });
        failed.map_or(Ok((result, size)), Err)
    }
}
