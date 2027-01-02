//! The journal of one run: one JSON line for each mutant with a result.
//!
//! A stopped run leaves the journal, and the next run with the same source and
//! the same options reads it and runs only the other mutants. Each line is
//! written to the file immediately. Data syncs run in batches, at batch
//! boundaries, and before exit.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::console;
use crate::mutation::cache::parts_hash;
use crate::mutation::engine::CachedTree;
use crate::mutation::report::{MutantRow, StopReason};
use crate::mutation::run::Options;
use crate::mutation::status::{Status, Tier};

/// One line of the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    id: String,
    tier: Tier,
    status: Status,
    reason: Option<String>,
    killed_by: Option<String>,
    /// Each killer of a `--kill-matrix` run. A journal from before the field has
    /// none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    killers: Vec<String>,
    retried: bool,
    duration_ms: u64,
    tests_run: u64,
    doctests_run: u64,
    no_line_data: bool,
}

impl Entry {
    fn of(row: &MutantRow) -> Self {
        Self {
            id: row.id.clone(),
            tier: row.tier,
            status: row.status,
            reason: row.reason.clone(),
            killed_by: row.killed_by.clone(),
            killers: row.killers.clone(),
            retried: row.retried,
            duration_ms: row.duration_ms,
            tests_run: row.tests_run,
            doctests_run: row.doctests_run,
            no_line_data: row.no_line_data,
        }
    }

    /// A `runtime_error` can come from the state of the machine, for example a
    /// guard kill at low memory, so that mutant runs again. `pending` and
    /// `excluded` have no test result.
    const fn is_final(&self) -> bool {
        !matches!(
            self.status,
            Status::RuntimeError | Status::Pending | Status::Excluded
        )
    }
}

/// The number of records written before an automatic data sync.
const SYNC_EVERY_RECORDS: usize = 16;
/// The longest time between automatic data syncs.
const SYNC_EVERY: Duration = Duration::from_secs(2);

struct JournalWriter {
    file: File,
    unsynced: usize,
    last_sync: Instant,
}

impl JournalWriter {
    fn sync(&mut self) -> io::Result<()> {
        if self.unsynced == 0 {
            return Ok(());
        }
        self.file.sync_data()?;
        self.unsynced = 0;
        self.last_sync = Instant::now();
        Ok(())
    }
}

/// An open journal.
pub struct Journal {
    path: PathBuf,
    writer: Mutex<JournalWriter>,
    done: BTreeMap<String, Entry>,
}

/// The hash key of the journal for this source tree and these options. The pattern
/// names each option, so a new option does not compile until it has its place here: in
/// the key when it can change a status, and else with `_`.
pub fn key(tree_key: u64, options: &Options) -> u64 {
    let Options {
        test_workspace,
        tier,
        no_schema,
        doctests,
        retry,
        selection,
        timeout,
        memory_limit_mib,
        low_memory_percent,
        kill_matrix,
        typecheck,
        // These options select what runs, where it runs or what the report shows.
        manifest_path: _,
        cargo_flags: _,
        package: _,
        work_dir: _,
        target_cache: _,
        jobs: _,
        build_jobs: _,
        memory_guard: _,
        time_budget: _,
        max_mutants: _,
        keep: _,
        weight: _,
        from_report: _,
        cache: _,
        no_run: _,
        keep_work_dir: _,
        files: _,
        exclude: _,
        only_ids: _,
        verdicts: _,
        in_diff: _,
        gates: _,
        inspect: _,
        no_build: _,
        list: _,
        show_skipped: _,
        format: _,
        quiet: _,
    } = options;
    let setup = format!(
        "{tree_key}|{test_workspace}|{tier:?}|{no_schema}|{doctests}|{retry}|{selection}|\
         {timeout:?}|{memory_limit_mib}|{low_memory_percent}|{kill_matrix}|{typecheck:?}"
    );
    parts_hash(&[&setup])
}

impl Journal {
    /// Opens the journal of this source and these options. A journal that does not
    /// open only costs time after a stop, so the run continues without it.
    pub fn open_for(cached: Option<&CachedTree>, options: &Options) -> Option<Self> {
        if !options.only_ids.is_empty() {
            return None;
        }
        let cached = cached?;
        let path = cached.cache.journal_path(key(cached.key, options));
        match Self::open(&path) {
            Ok(journal) => Some(journal),
            Err(err) => {
                console::warn(&format!("cannot open the journal: {err}"));
                None
            }
        }
    }

    /// Opens the journal and reads the results of an earlier run. A line with
    /// another shape does not count.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = fs::read_to_string(path).unwrap_or_default();
        let done = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
            .filter(Entry::is_final)
            .map(|entry| (entry.id.clone(), entry))
            .collect();
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        let unsynced = if !text.is_empty() && !text.ends_with('\n') {
            // The torn line of a crash must not swallow the next line.
            file.write_all(b"\n")?;
            1
        } else {
            0
        };
        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(JournalWriter {
                file,
                unsynced,
                last_sync: Instant::now(),
            }),
            done,
        })
    }

    /// Writes the result of an earlier run into `row`. Returns false when the
    /// journal has no result for this mutant in this tier.
    pub fn restore(&self, row: &mut MutantRow) -> bool {
        let found = self.done.get(&row.id);
        let Some(entry) = found.filter(|entry| entry.tier == row.tier) else {
            return false;
        };
        row.status = entry.status;
        row.reason.clone_from(&entry.reason);
        row.killed_by.clone_from(&entry.killed_by);
        row.killers.clone_from(&entry.killers);
        row.retried = entry.retried;
        row.duration_ms = entry.duration_ms;
        row.tests_run = entry.tests_run;
        row.doctests_run = entry.doctests_run;
        row.no_line_data = entry.no_line_data;
        true
    }

    /// Adds the result of one mutant. A failed write only costs time after a
    /// stop, so it gives a warning and the run continues.
    pub fn record(&self, row: &MutantRow) {
        if let Err(err) = self.try_record(row) {
            console::warn(&format!("cannot write the journal: {err}"));
        }
    }

    fn try_record(&self, row: &MutantRow) -> io::Result<()> {
        let mut line = serde_json::to_vec(&Entry::of(row))?;
        line.push(b'\n');
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        writer.file.write_all(&line)?;
        writer.unsynced += 1;
        let result =
            if writer.unsynced >= SYNC_EVERY_RECORDS || writer.last_sync.elapsed() >= SYNC_EVERY {
                writer.sync()
            } else {
                Ok(())
            };
        drop(writer);
        result
    }

    /// Syncs any buffered journal writes to disk.
    pub fn flush(&self) {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(err) = writer.sync() {
            console::warn(&format!("cannot sync the journal: {err}"));
        }
    }

    /// Removes the journal after a complete run: no stop, and a result for each
    /// mutant. A stop in the workspace stage leaves no mutant `pending`, but the
    /// next run still needs the results of the package tests. A failed removal
    /// only makes the next run read old results of this same source.
    pub fn finish(&self, stopped_by: Option<StopReason>, rows: &[MutantRow]) {
        if stopped_by.is_none() && rows.iter().all(|row| row.status != Status::Pending) {
            let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
            writer.unsynced = 0;
            drop(writer);
            let _ = fs::remove_file(&self.path);
        } else {
            self.flush();
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writer.sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, tier: Tier) -> MutantRow {
        MutantRow {
            id: id.to_owned(),
            tier,
            operator: "o",
            file: "f".to_owned(),
            item: String::new(),
            line: 1,
            column: 1,
            original: String::new(),
            replacement: String::new(),
            status: Status::Pending,
            reason: None,
            killed_by: None,
            killers: Vec::new(),
            retried: false,
            removed_from_schema: false,
            under_cfg: false,
            duration_ms: 0,
            tests_run: 0,
            doctests_run: 0,
            no_line_data: false,
            accepted: false,
            covering: None,
            covering_tests: Vec::new(),
            verdict: None,
            actions: Vec::new(),
        }
    }

    fn open(path: &Path) -> Journal {
        let Ok(journal) = Journal::open(path) else {
            panic!("the journal opens");
        };
        journal
    }

    fn path() -> (tempfile::TempDir, PathBuf) {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("a temporary directory");
        };
        let path = dir.path().join("sub/journal.jsonl");
        (dir, path)
    }

    #[test]
    fn a_result_comes_back_in_the_next_run() {
        let (_dir, path) = path();
        let mut done = row("a", Tier::Schema);
        done.status = Status::Killed;
        done.killed_by = Some("t".to_owned());
        done.killers = vec!["t".to_owned(), "u".to_owned()];
        done.tests_run = 3;
        open(&path).record(&done);
        let journal = open(&path);
        let mut restored = row("a", Tier::Schema);
        assert!(journal.restore(&mut restored));
        assert_eq!(restored.status, Status::Killed);
        assert_eq!(restored.killed_by.as_deref(), Some("t"));
        assert_eq!(restored.killers, ["t", "u"]);
        assert_eq!(restored.tests_run, 3);
        assert!(!journal.restore(&mut row("b", Tier::Schema)));

        // A resumed undecided mutant has no covering list, so the matrix falls
        // back to incomplete rather than dropping doubt.
        let mut timed_out = row("c", Tier::Schema);
        timed_out.status = Status::Timeout;
        timed_out.covering = Some(vec!["t".to_owned()]);
        open(&path).record(&timed_out);
        let journal = open(&path);
        let mut restored_timeout = row("c", Tier::Schema);
        assert!(journal.restore(&mut restored_timeout));
        assert_eq!(restored_timeout.status, Status::Timeout);
        assert_eq!(restored_timeout.covering, None);
    }

    #[test]
    fn another_tier_and_a_runtime_error_run_again() {
        let (_dir, path) = path();
        let journal = open(&path);
        let mut killed = row("a", Tier::Schema);
        killed.status = Status::Killed;
        journal.record(&killed);
        let mut error = row("b", Tier::Schema);
        error.status = Status::RuntimeError;
        journal.record(&error);
        let mut excluded = row("c", Tier::Schema);
        excluded.status = Status::Excluded;
        journal.record(&excluded);
        let journal = open(&path);
        assert!(!journal.restore(&mut row("a", Tier::Rebuild)));
        assert!(!journal.restore(&mut row("b", Tier::Schema)));
        assert!(!journal.restore(&mut row("c", Tier::Schema)));
    }

    #[test]
    fn a_torn_line_counts_as_no_result_and_does_not_swallow_the_next_one() {
        let (_dir, path) = path();
        let mut done = row("a", Tier::Schema);
        done.status = Status::Survived;
        open(&path).record(&done);
        let Ok(text) = fs::read_to_string(&path) else {
            panic!("read the journal");
        };
        let Ok(()) = fs::write(&path, format!("{text}{{\"id\":\"torn")) else {
            panic!("write the journal");
        };
        let mut next = row("b", Tier::Schema);
        next.status = Status::Timeout;
        open(&path).record(&next);
        let journal = open(&path);
        assert!(journal.restore(&mut row("a", Tier::Schema)));
        assert!(journal.restore(&mut row("b", Tier::Schema)));
    }

    #[test]
    fn only_a_complete_run_removes_the_file() {
        let (_dir, path) = path();
        let journal = open(&path);
        let mut survived = row("a", Tier::Schema);
        survived.status = Status::Survived;
        let pending = row("b", Tier::Schema);
        journal.finish(None, &[survived.clone(), pending]);
        assert!(path.exists(), "a mutant has no result");
        // A stop in the workspace stage leaves no mutant pending.
        for reason in [StopReason::TimeBudget, StopReason::LowMemory] {
            journal.finish(Some(reason), std::slice::from_ref(&survived));
            assert!(path.exists(), "{reason:?}");
        }
        journal.finish(None, &[survived]);
        assert!(!path.exists());
    }

    #[test]
    fn kill_matrix_uses_its_own_journal_key() {
        let base = Options {
            manifest_path: None,
            cargo_flags: Vec::new(),
            package: None,
            work_dir: None,
            target_cache: None,
            tier: crate::mutation::run::TierChoice::All,
            jobs: 1,
            build_jobs: 1,
            memory_limit_mib: 4096,
            low_memory_percent: 25,
            memory_guard: true,
            timeout: None,
            time_budget: None,
            max_mutants: None,
            retry: true,
            kill_matrix: false,
            keep: Vec::new(),
            weight: None,
            from_report: None,
            doctests: true,
            no_schema: false,
            selection: true,
            cache: true,
            no_run: false,
            keep_work_dir: false,
            test_workspace: false,
            files: Vec::new(),
            exclude: Vec::new(),
            only_ids: Vec::new(),
            verdicts: None,
            in_diff: None,
            gates: crate::mutation::report::GateFlags::default(),
            inspect: None,
            no_build: false,
            list: false,
            show_skipped: false,
            typecheck: None,
            format: crate::format::Format::Human,
            quiet: false,
        };
        let matrix = Options {
            kill_matrix: true,
            ..base.clone()
        };
        assert_ne!(key(42, &base), key(42, &matrix));
        assert_eq!(key(42, &base), key(42, &base));
    }

    #[test]
    fn flush_persists_buffered_records() {
        let (_dir, path) = path();
        let journal = open(&path);
        let mut done = row("a", Tier::Schema);
        done.status = Status::Killed;
        journal.record(&done);
        journal.flush();
        let reopened = open(&path);
        let mut restored = row("a", Tier::Schema);
        assert!(reopened.restore(&mut restored));
        assert_eq!(restored.status, Status::Killed);
    }
}
