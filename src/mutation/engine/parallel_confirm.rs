//! Parallel schema batches with deferred isolated kill confirmation.

use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{Done, Engine, Job, MutantRun, NO_TEST_BUT_DOCTESTS, Pass, RunState, TierRun};
use crate::mutation::id::id_text;
use crate::mutation::report::{MutantRow, StopReason};
use crate::mutation::selection::Picked;
use crate::mutation::status::{Status, Verdict, merge_retry};
use crate::mutation::workers::run_workers;

/// The result of evaluating one schema mutant in the parallel pass.
enum ParallelEval {
    Done(Done),
    Confirm {
        elapsed: Duration,
        kind: ConfirmKind,
    },
}

/// The output of one worker in a parallel schema batch.
enum ParallelResult {
    Finished(MutantRow),
    PendingConfirm(PendingConfirm),
}

/// A mutant that failed a test during the parallel pass and waits for isolated confirmation.
struct PendingConfirm {
    job_index: usize,
    picked: Picked,
    elapsed: Duration,
    kind: ConfirmKind,
}

enum ConfirmKind {
    FirstKill { first: Pass },
    RetryKill { first_done: Done, retry: Pass },
}

/// The number of schema mutants per parallel batch before serial confirmation.
fn schema_batch_size(jobs: usize) -> usize {
    (jobs * 4).max(8)
}

impl Engine<'_> {
    /// Runs schema jobs in parallel batches, confirming kills serially after each
    /// batch so sibling workers never block on one another.
    pub(super) fn run_schema_batched(
        &self,
        jobs: &[Job],
        setup: &TierRun<'_>,
        state: RunState<'_>,
        rows: &mut [MutantRow],
    ) -> io::Result<Option<StopReason>> {
        let batch_size = schema_batch_size(self.options.jobs);
        for batch in jobs.chunks(batch_size) {
            let batch_stop = self.run_schema_batch(batch, setup, state, rows)?;
            if let Some(journal) = state.journal {
                journal.flush();
            }
            if batch_stop.is_some() {
                return Ok(batch_stop);
            }
        }
        Ok(None)
    }

    fn run_schema_batch(
        &self,
        batch: &[Job],
        setup: &TierRun<'_>,
        state: RunState<'_>,
        rows: &mut [MutantRow],
    ) -> io::Result<Option<StopReason>> {
        let start_rows: &[MutantRow] = rows;
        let stop: Mutex<Option<StopReason>> = Mutex::new(None);
        let mut results = run_workers(batch.len(), self.options.jobs, |index| {
            let job = &batch[index];
            if let Some(reason) = self.stop_reason() {
                *stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
                return Ok(None);
            }
            let picked = self.pick(state, setup, job);
            let label = id_text(job.planned.id);
            match self.evaluate_parallel(setup, Some(job.planned.id), &label, &picked)? {
                ParallelEval::Done(done) => {
                    let row = self.finished_row(&start_rows[job.row], done, &picked, setup, state);
                    Ok(Some(ParallelResult::Finished(row)))
                }
                ParallelEval::Confirm { elapsed, kind } => {
                    Ok(Some(ParallelResult::PendingConfirm(PendingConfirm {
                        job_index: index,
                        picked,
                        elapsed,
                        kind,
                    })))
                }
            }
        })?;
        results.sort_by_key(|(index, _)| *index);
        let mut pending_confirms = Vec::new();
        for (index, result) in results {
            match result {
                ParallelResult::Finished(row) => rows[batch[index].row] = row,
                ParallelResult::PendingConfirm(pending) => pending_confirms.push(pending),
            }
        }
        let mut stopped = stop.into_inner().unwrap_or_else(PoisonError::into_inner);
        // Do not start more test processes or wait a second MEMORY_WAIT after a low-memory stop.
        if stopped != Some(StopReason::LowMemory) {
            for pending in pending_confirms {
                if let Some(reason) = self.wait_for_memory() {
                    stopped = Some(reason);
                    break;
                }
                let job = &batch[pending.job_index];
                let label = id_text(job.planned.id);
                let run = MutantRun {
                    setup,
                    mutant: Some(job.planned.id),
                    label: &label,
                    picked: &pending.picked,
                };
                let done = self.finish_confirm(run, state, pending.elapsed, pending.kind)?;
                rows[job.row] =
                    self.finished_row(&rows[job.row], done, &pending.picked, setup, state);
            }
        }
        Ok(stopped)
    }

    /// Evaluates one schema mutant in the parallel pass without running `confirm_kill`.
    fn evaluate_parallel(
        &self,
        setup: &TierRun<'_>,
        mutant: Option<u64>,
        label: &str,
        picked: &Picked,
    ) -> io::Result<ParallelEval> {
        if picked.empty && !setup.doctests {
            return Ok(ParallelEval::Done(Done::no_test()));
        }
        let start = Instant::now();
        let limit = self.nextest_limit(setup, picked);
        let run = MutantRun {
            setup,
            mutant,
            label,
            picked,
        };
        let first = self.one_pass(run, 1, false)?;
        let mut done = Done {
            elapsed: start.elapsed(),
            tests_run: first.tests_run,
            doctests_run: first.doctests_run,
            ..Done::of(first.verdict.clone())
        };
        if done.verdict.status == Status::Killed {
            return Ok(ParallelEval::Confirm {
                elapsed: done.elapsed,
                kind: ConfirmKind::FirstKill { first },
            });
        }
        if self.retry_wanted(setup, picked, limit, &done) {
            let factor = if done.verdict.status == Status::Timeout {
                2
            } else {
                1
            };
            let retry = self.one_pass(run, factor, false)?;
            done.elapsed = start.elapsed();
            if retry.verdict.status == Status::Killed {
                return Ok(ParallelEval::Confirm {
                    elapsed: done.elapsed,
                    kind: ConfirmKind::RetryKill {
                        first_done: done,
                        retry,
                    },
                });
            }
            let second = Done {
                tests_run: retry.tests_run,
                doctests_run: retry.doctests_run,
                ..Done::of(retry.verdict)
            };
            done.verdict = merge_retry(done.verdict.clone(), second.verdict, false);
            done.retried = true;
            done.tests_run += second.tests_run;
            done.doctests_run += second.doctests_run;
        }
        if picked.empty && done.verdict.status == Status::Survived {
            done.verdict = Verdict::with_reason(Status::NoCoverage, NO_TEST_BUT_DOCTESTS);
        }
        Ok(ParallelEval::Done(done))
    }

    /// Runs the isolated confirmation for a deferred kill and produces its final result.
    fn finish_confirm(
        &self,
        run: MutantRun<'_>,
        state: RunState<'_>,
        elapsed: Duration,
        kind: ConfirmKind,
    ) -> io::Result<Done> {
        let confirm_start = Instant::now();
        let mut done = match kind {
            ConfirmKind::FirstKill { first } => {
                let mut done = Done {
                    elapsed,
                    tests_run: first.tests_run,
                    doctests_run: first.doctests_run,
                    ..Done::of(first.verdict.clone())
                };
                self.confirm_kill(run, state, &first, &mut done)?;
                done
            }
            ConfirmKind::RetryKill {
                mut first_done,
                retry,
            } => {
                let mut second = Done {
                    tests_run: retry.tests_run,
                    doctests_run: retry.doctests_run,
                    ..Done::of(retry.verdict.clone())
                };
                self.confirm_kill(run, state, &retry, &mut second)?;
                first_done.verdict = merge_retry(first_done.verdict.clone(), second.verdict, true);
                first_done.retried = true;
                first_done.tests_run += second.tests_run;
                first_done.doctests_run += second.doctests_run;
                first_done
            }
        };
        done.elapsed += confirm_start.elapsed();
        if run.picked.empty && done.verdict.status == Status::Survived {
            done.verdict = Verdict::with_reason(Status::NoCoverage, NO_TEST_BUT_DOCTESTS);
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_size_scales_with_jobs_with_a_floor() {
        assert_eq!(schema_batch_size(1), 8);
        assert_eq!(schema_batch_size(2), 8);
        assert_eq!(schema_batch_size(4), 16);
        assert_eq!(schema_batch_size(8), 32);
    }
}
