//! The build of the schema: the removal loop and the probe of the kept mutants.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use super::{Engine, SchemaStage, summarize};
use crate::mutation::id::id_text;
use crate::mutation::removal::{Build, LoopResult, Removal, render_all, run_loop};
use crate::mutation::report::{RemovedMutant, SchemaInfo, SchemaStatus};
use crate::mutation::schema::Mode;
use crate::mutation::schema_build::{SchemaWriter, read_by_build};
use crate::mutation::target_cache::BuildKind;

impl Engine<'_> {
    pub(super) fn schema_stage(
        &self,
        package: &Path,
        candidates: usize,
    ) -> io::Result<SchemaStage> {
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
        self.target_state
            .switch_package(BuildKind::Schema, "clean-for-schema")?;
        let mut writer = SchemaWriter::new(self.files, &self.dirs.schema);
        let result = self.removal_loop(&mut writer, package, &mut info)?;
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
        let probed = read_by_build(&result.kept, |left| {
            writer.write(&render_all(self.files, left, Mode::Probe))?;
            self.compile(package, &self.dirs.target, "probe")
        })?;
        writer.write(&render_all(self.files, &result.kept, Mode::Schema))?;
        info.kept_compile_checked = probed.read.len();
        info.probe_verified = probed.verified;
        let unread: BTreeSet<u64> = if probed.verified {
            result.kept.difference(&probed.read).copied().collect()
        } else {
            BTreeSet::new()
        };
        Ok(SchemaStage {
            info,
            unread,
            removed,
            never_compiled: false,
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

    fn removal_loop(
        &self,
        writer: &mut SchemaWriter<'_>,
        package: &Path,
        info: &mut SchemaInfo,
    ) -> io::Result<LoopResult> {
        let mut round = 0_u32;
        let mut failed = None;
        let result = run_loop(self.files, |rendered| {
            round += 1;
            let compiled = writer.write(rendered).and_then(|bytes| {
                info.schema_bytes = bytes;
                self.compile(package, &self.dirs.target, &format!("round-{round:02}"))
            });
            compiled.unwrap_or_else(|err| {
                failed = Some(err);
                Build::default()
            })
        });
        failed.map_or(Ok(result), Err)
    }
}
