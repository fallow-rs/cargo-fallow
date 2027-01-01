//! Warm in-process parse session for the MCP worker thread.
//!
//! Each tool call runs through [`run`], which activates
//! [`crate::runner::retained::run_session`] so unchanged Rust files reuse
//! their parsed syntax trees across consecutive calls. File content hashes
//! invalidate stale entries immediately when a file changes on disk.

use crate::runner::retained::{self, Stats};

/// Executes one MCP tool call inside the warm parse session.
pub fn run<T>(action: impl FnOnce() -> T) -> T {
    retained::run_session(action)
}

/// Returns the retained parse cache hit and miss counts of the latest call.
#[cfg(test)]
fn last_stats() -> Stats {
    retained::stats()
}

/// Kept for type parity when `last_stats` is compiled out in non-test builds.
#[cfg(not(test))]
const _: fn() -> Stats = retained::stats;

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test fails loudly on setup errors")]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::runner::{self, CheckName, spec::RunSpec};

    fn write_file(root: &Path, rel: &str, text: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent folder");
        }
        fs::write(full, text).expect("write file");
    }

    fn run_visibility_analysis(manifest: &Path) {
        let mut spec = RunSpec::new("dead-code", vec![CheckName::Visibility]);
        spec.manifest_path = Some(manifest.to_path_buf());
        spec.cargo_flags = vec!["--offline".to_owned()];
        spec.quiet = true;
        let _ = runner::run(&spec).expect("run analysis");
    }

    #[test]
    fn consecutive_calls_reuse_parses_and_invalidate_on_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write_file(
            root,
            "Cargo.toml",
            "[package]\nname = \"warm_demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n",
        );
        write_file(
            root,
            "src/lib.rs",
            "mod helper;\npub fn run() { helper::work(); }\n",
        );
        write_file(root, "src/helper.rs", "pub(crate) fn work() {}\n");
        let manifest = root.join("Cargo.toml");

        let _ = crate::console::capture(|| run(|| run_visibility_analysis(&manifest)));
        let first = last_stats();
        assert!(
            first.misses >= 2,
            "first call parses workspace files: {first:?}"
        );

        let _ = crate::console::capture(|| run(|| run_visibility_analysis(&manifest)));
        let second = last_stats();
        assert!(
            second.hits >= 2 && second.misses == 0,
            "second call reuses all unchanged files: {second:?}"
        );

        // An intermediate call that reads no Rust files keeps the cache warm.
        run(|| {});
        let _ = crate::console::capture(|| run(|| run_visibility_analysis(&manifest)));
        let third = last_stats();
        assert!(
            third.hits >= 2 && third.misses == 0,
            "intermediate non-parse call preserves warm cache: {third:?}"
        );

        // Editing one file invalidates only that file.
        write_file(
            root,
            "src/helper.rs",
            "pub(crate) fn work() { let _ = 1 + 1; }\n",
        );
        let _ = crate::console::capture(|| run(|| run_visibility_analysis(&manifest)));
        let fourth = last_stats();
        assert_eq!(
            fourth.misses, 1,
            "editing one file re-parses only that file: {fourth:?}"
        );
        assert!(
            fourth.hits >= 1,
            "unchanged files still hit the cache: {fourth:?}"
        );
    }
}
