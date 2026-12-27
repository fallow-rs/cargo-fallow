//! The shared source file cache for one run.
//!
//! Each `(path, edition)` pair is read from disk and loaded one time, even when
//! several threads ask for the same file at once.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use crate::modules::{ModuleDecl, TargetRoot, Visit, children};
use crate::parse::{Edition, ParseOutcome};
use crate::work::{self, Work};

/// The most threads of one parse pool.
pub const MAX_WORKERS: usize = 8;

/// Why the set has no data for a file.
#[derive(Debug, Clone)]
pub enum Failure {
    /// The read failed. A missing file and a file without access have different effects.
    Read(Arc<io::Error>),
    /// The bounded parse gave no tree.
    Parse(ParseOutcome),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Read(Arc::new(error))
    }
}

/// Makes the data of one file from its path, its edition and its text.
pub type Loader<T> = Box<dyn Fn(&str, Edition, &str) -> Result<T, ParseOutcome> + Send + Sync>;

type Slot<T> = Arc<OnceLock<Arc<Result<T, Failure>>>>;

/// The files of one run: one read and one load for each path and edition.
pub struct SourceSet<T> {
    root: PathBuf,
    loader: Loader<T>,
    entries: Mutex<BTreeMap<(String, Edition), Slot<T>>>,
}

impl<T> SourceSet<T> {
    /// Creates an empty source set rooted at `root`.
    pub fn new(root: &Path, loader: Loader<T>) -> Self {
        Self {
            root: root.to_path_buf(),
            loader,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// The data of one file. The first call for a key reads and loads the
    /// file. A call on another thread for the same key waits for that load.
    pub fn get(&self, path: &str, edition: Edition) -> Arc<Result<T, Failure>> {
        let slot = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                entries
                    .entry((path.to_owned(), edition))
                    .or_insert_with(|| Arc::new(OnceLock::new())),
            )
        };
        Arc::clone(slot.get_or_init(|| Arc::new(self.load(path, edition))))
    }

    /// Returns the loaded data of `path` in any edition when the set already
    /// loaded it with no failure. Starts no read or parse.
    pub fn loaded(&self, path: &str) -> Option<Arc<Result<T, Failure>>> {
        let slots: Vec<Slot<T>> = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .range((path.to_owned(), Edition::Edition2015)..)
                .take_while(|((entry_path, _), _)| entry_path == path)
                .map(|(_, slot)| Arc::clone(slot))
                .collect()
        };
        for slot in slots {
            if let Some(entry) = slot.get()
                && entry.is_ok()
            {
                return Some(Arc::clone(entry));
            }
        }
        None
    }

    /// Calls `visit` on every loaded `Ok` entry in the set.
    pub fn for_each_loaded(&self, visit: impl Fn(&T)) {
        let slots: Vec<Slot<T>> = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.values().map(Arc::clone).collect()
        };
        for slot in slots {
            if let Some(entry) = slot.get()
                && let Ok(data) = entry.as_ref()
            {
                visit(data);
            }
        }
    }

    fn load(&self, path: &str, edition: Edition) -> Result<T, Failure> {
        work::count(Work::FilesRead);
        let source = fs::read_to_string(self.root.join(path))?;
        (self.loader)(path, edition, &source).map_err(Failure::Parse)
    }
}

struct WarmState {
    queue: Vec<Visit>,
    seen: BTreeSet<(String, Edition, bool)>,
    active: usize,
}

impl<T: Send + Sync> SourceSet<T> {
    /// Loads the module trees reachable from `roots` on parallel threads.
    pub fn warm(
        &self,
        roots: &[TargetRoot],
        modules: impl Fn(&Visit, &T) -> Vec<ModuleDecl> + Sync,
    ) {
        warm_with(&self.root, roots, &|visit| {
            let entry = self.get(&visit.path, visit.edition);
            entry
                .as_ref()
                .as_ref()
                .map_or_else(|_| Vec::new(), |data| modules(visit, data))
        });
    }
}

/// Non-generic body of [`SourceSet::warm`], so the binary compiles the thread
/// pool and module walk one time.
fn warm_with(
    root: &Path,
    roots: &[TargetRoot],
    modules: &(dyn Fn(&Visit) -> Vec<ModuleDecl> + Sync),
) {
    if roots.is_empty() {
        return;
    }
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_WORKERS);
    let queue: Vec<Visit> = roots
        .iter()
        .map(|root| Visit {
            path: root.path.clone(),
            edition: root.edition,
            is_root: true,
            is_mod_rs: true,
            under_cfg: false,
            cfg_off: false,
            module_path: Vec::new(),
            test_only: root.test_only,
        })
        .collect();
    let state = Mutex::new(WarmState {
        queue,
        seen: BTreeSet::new(),
        active: 0,
    });
    let ready = Condvar::new();
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| warm_worker(root, &state, &ready, modules));
        }
    });
}

fn warm_worker(
    root: &Path,
    state: &Mutex<WarmState>,
    ready: &Condvar,
    modules: &(dyn Fn(&Visit) -> Vec<ModuleDecl> + Sync),
) {
    while let Some(visit) = next_visit(state, ready) {
        let mut active = ActiveGuard {
            state,
            ready,
            pending: Vec::new(),
        };
        let decls = modules(&visit);
        // The walk reports errors. The cache needs only the files it can load.
        active.pending = children(root, &visit, &decls)
            .filter_map(Result::ok)
            .collect();
    }
}

struct ActiveGuard<'a> {
    state: &'a Mutex<WarmState>,
    ready: &'a Condvar,
    pending: Vec<Visit>,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.queue.append(&mut self.pending);
        guard.active -= 1;
        drop(guard);
        self.ready.notify_all();
    }
}

fn next_visit(state: &Mutex<WarmState>, ready: &Condvar) -> Option<Visit> {
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        while let Some(visit) = guard.queue.pop() {
            let key = (visit.path.clone(), visit.edition, visit.is_mod_rs);
            if guard.seen.insert(key) {
                guard.active += 1;
                return Some(visit);
            }
        }
        if guard.active == 0 {
            return None;
        }
        guard = ready
            .wait(guard)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// The number of first lines that can hold a generator header.
const GENERATED_HEADER_LINES: usize = 10;

/// True when one of the first lines is a generator header line:
/// `AUTOGENERATED FILE. DO NOT EDIT.` or `Generated from|by <x>. Do not edit.`
/// after a comment opener. A comment that only names the words does not match.
pub fn is_generated(text: &str) -> bool {
    text.split('\n')
        .take(GENERATED_HEADER_LINES)
        .any(is_generated_header)
}

/// True when a comment in the first lines states that the file is
/// `@generated`, the marker that code generators for Rust write. A comment that
/// only mentions the marker does not match.
pub fn has_generated_marker(text: &str) -> bool {
    text.split('\n')
        .take(GENERATED_HEADER_LINES)
        .any(is_marker_line)
}

/// True when the line is a comment in one of the forms that code generators
/// write. A `///` comment does not match, because it documents one item and not
/// the file.
fn is_marker_line(line: &str) -> bool {
    let line = line.trim();
    if line.starts_with("///") {
        return false;
    }
    let Some((opener, text)) = ["//!", "//", "/*!", "/**", "/*", "*"]
        .iter()
        .find_map(|opener| Some((*opener, line.strip_prefix(opener)?)))
    else {
        return false;
    };
    let text = text.strip_suffix("*/").unwrap_or(text).to_ascii_lowercase();
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(at) = words
        .iter()
        .position(|word| word.trim_end_matches(['.', ',', ':', ';', '!']) == "@generated")
    else {
        return false;
    };
    let (marker, tail) = (words[at], &words[at + 1..]);
    match &words[..at] {
        // The marker alone in a `//!` comment can be the end of a sentence that
        // started on the line before.
        [] => names_origin(tail) || (opener != "//!" && (tail.is_empty() || marker.ends_with('.'))),
        ["automatically"] => names_origin(tail) || tail.contains(&"for"),
        ["`seaorm`", "entity,"] => names_origin(tail),
        [subject @ .., "is" | "was"]
        | [subject @ .., "is" | "was", "automatically"]
        | [subject @ .., "has", "been"] => {
            matches!(subject, ["this"] | ["this", _] | ["this", _, _])
        }
        _ => false,
    }
}

/// True when the words after the marker name the generator, the signature or
/// the order not to edit the file.
fn names_origin(tail: &[&str]) -> bool {
    match tail {
        ["by" | "from" | "automatically", ..] | ["do", "not", "edit" | "modify", ..] => true,
        ["-" | "--" | "file" | "file," | "file.", rest @ ..] => names_origin(rest),
        [word, ..] => word.starts_with("signedsource<<"),
        [] => false,
    }
}

fn is_generated_header(line: &str) -> bool {
    let line = line.trim();
    let rest = if let Some(block) = line.strip_prefix("/*") {
        block.trim_start_matches('*')
    } else if let Some(rest) = ["//", "*", "#"]
        .iter()
        .find_map(|opener| line.strip_prefix(opener))
    {
        rest
    } else {
        return false;
    };
    let rest = rest.trim();
    let rest = rest.strip_suffix("*/").map_or(rest, str::trim_end);
    if rest == "AUTOGENERATED FILE. DO NOT EDIT." {
        return true;
    }
    let Some(tail) = rest
        .strip_prefix("Generated from ")
        .or_else(|| rest.strip_prefix("Generated by "))
    else {
        return false;
    };
    tail.strip_suffix(". Do not edit.")
        .is_some_and(|source| source.chars().next().is_some_and(|c| !c.is_whitespace()))
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test fails loudly when its setup does not work"
)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::*;

    #[test]
    fn two_gets_load_the_file_one_time() {
        let dir = tempfile::tempdir().expect("create tempdir");
        fs::write(dir.path().join("lib.rs"), "pub fn f() {}\n").expect("write file");
        let loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loads);
        let set = SourceSet::new(
            dir.path(),
            Box::new(move |_, _, text| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(text.len())
            }),
        );

        let first = set.get("lib.rs", Edition::Edition2024);
        let second = set.get("lib.rs", Edition::Edition2024);

        assert_eq!(loads.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(*first.as_ref().as_ref().expect("load succeeded"), 14);
    }

    #[test]
    fn eight_threads_asking_for_one_key_load_it_one_time() {
        let dir = tempfile::tempdir().expect("create tempdir");
        fs::write(dir.path().join("lib.rs"), "pub fn f() {}\n").expect("write file");
        let loads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&loads);
        let set = SourceSet::new(
            dir.path(),
            Box::new(move |_, _, text| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(text.to_owned())
            }),
        );
        let barrier = Barrier::new(8);

        let results: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = std::iter::repeat_with(|| {
                scope.spawn(|| {
                    barrier.wait();
                    set.get("lib.rs", Edition::Edition2024)
                })
            })
            .take(8)
            .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread finished"))
                .collect()
        });

        assert_eq!(loads.load(Ordering::Relaxed), 1);
        for result in &results[1..] {
            assert!(Arc::ptr_eq(&results[0], result));
        }
    }

    #[test]
    fn generated_header_needs_the_exact_line_in_the_first_ten_lines() {
        assert!(is_generated(
            "// AUTOGENERATED FILE. DO NOT EDIT.\nfn a() {}\n"
        ));
        assert!(is_generated("/* Generated by build.rs. Do not edit. */\n"));
        assert!(is_generated(
            "//! x\n// Generated from schema.json. Do not edit.\n"
        ));
        assert!(!is_generated(
            "// This file is not generated. Do not edit it by hand.\n"
        ));
        assert!(!is_generated("// Generated by . Do not edit.\n"));
        assert!(!is_generated("//* AUTOGENERATED FILE. DO NOT EDIT.\n"));
        assert!(!is_generated("/// AUTOGENERATED FILE. DO NOT EDIT.\n"));
        assert!(is_generated("/** AUTOGENERATED FILE. DO NOT EDIT. */\n"));
        let late = format!("{}// AUTOGENERATED FILE. DO NOT EDIT.\n", "\n".repeat(10));
        assert!(!is_generated(&late));
    }

    #[test]
    fn the_generated_marker_must_be_in_a_comment_in_the_first_lines() {
        assert!(has_generated_marker(
            "// This file is @generated by x.\nfn a() {}\n"
        ));
        assert!(!has_generated_marker("const A: &str = \"@generated\";\n"));
        let late = format!("{}// @generated\n", "\n".repeat(10));
        assert!(!has_generated_marker(&late));
    }

    #[test]
    fn the_generated_marker_matches_the_headers_of_code_generators() {
        for header in [
            "// @generated",
            "//@generated",
            "// @generated by build.rs - do not edit by hand",
            "// @generated automatically by Diesel CLI.",
            "// @generated SignedSource<<0123456789abcdef>>",
            "// @generated file -- do not edit",
            "// This file is @generated. Please do not edit.",
            "// this is @generated file",
            "//  THIS FILE WAS @generated AUTOMATICALLY. DO NOT MODIFY.",
            "// Automatically @generated Rust bindings for a C++ target:",
            "// @generated - do not edit",
            "/* @generated */",
            "/* @generated by a tool*/",
            "/** @generated SignedSource<<0123456789abcdef>> */",
            "/*\n * Copyright\n *\n * @generated SignedSource<<0123456789abcdef>>\n */",
            "//! @generated by `cargo xtask codegen`. Do not edit by hand.",
            "//! @generated file, do not edit by hand",
            "//! `SeaORM` Entity, @generated by sea-orm-codegen 1.1.0",
            "//! This module is automatically @generated by an xtask. Do not edit.",
        ] {
            assert!(has_generated_marker(&format!("{header}\n")), "{header}");
        }
    }

    #[test]
    fn a_comment_that_only_mentions_the_generated_marker_does_not_match() {
        for comment in [
            "//! generator header or an `@generated` comment are not checked.",
            "//! `@generated` files are not checked.",
            "//! Skips each file with an @generated comment.",
            "/// @generated",
            "/// This item is @generated by a macro.",
            "// `@generated` is the marker of code generators.",
            "// This file is not @generated",
            "// This file is NOT @generated and codegen must not overwrite it.",
            "// This file isn't @generated by a tool.",
            "// Not @generated.",
            "// Tools ignore files that contain \"@generated\".",
            "// @generated files can have exports that no code uses.",
            "// @generated is not used in this file.",
            "// @generated, @manual and @vendored are markers.",
            "// automatically @generated files are not checked.",
            "// Example: @generated",
            "// Example: @generated by a tool",
            "//! Supported markers: @generated, @manual",
            "//! @generated",
            "//! @generated file.",
            "// This check skips a file that is @generated by a tool.",
            "// @generated-mods-begin",
            "// @generated:start",
            "/* Skips an @generated file. */",
        ] {
            assert!(!has_generated_marker(&format!("{comment}\n")), "{comment}");
        }
    }
}
