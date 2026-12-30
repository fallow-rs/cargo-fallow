#!/usr/bin/env python3
"""Scan committed source and local agent-instruction files for hidden unicode.

Two defense-in-depth modes share this scanner:

  --mode committed   The tracked or staged text surface. Any hidden or bidi
                     code point exits 1. Wired into hk.pkl pre-commit
                     (--staged) and the CI Typos job.

  --mode agent       The local agent-instruction allowlist, including untracked
                     and gitignored files (AGENTS.md, CLAUDE.md, .cursorrules,
                     .agents/**, .claude/**, .codex/**, .cursor/**,
                     **/*.mcp.json). Wired into Claude Code SessionStart.
                     Hidden or bidi code points exit 1; shell-exec keyword
                     shapes on untracked files print warnings only (exit 0).

Exit code: 0 on clean scan, 1 on a hidden code point hit, 2 on a usage or
git read error. Uses only the Python standard library.
"""

from __future__ import annotations

import argparse
import fnmatch
import os
import re
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

# Zero-width and bidirectional-override code points. They have no legitimate
# use in source or instruction text. A leading U+FEFF (BOM) is accepted; a
# mid-file one is a hit. U+200D (zero-width joiner) is allowed only inside an
# emoji sequence.
BLOCK_CODEPOINTS = {
    0x200B,  # zero-width space
    0x200C,  # zero-width non-joiner
    0x2060,  # word joiner
    0x202A,  # left-to-right embedding
    0x202B,  # right-to-left embedding
    0x202C,  # pop directional formatting
    0x202D,  # left-to-right override
    0x202E,  # right-to-left override
    0x2066,  # left-to-right isolate
    0x2067,  # right-to-left isolate
    0x2068,  # first strong isolate
    0x2069,  # pop directional isolate
}
ZWJ = 0x200D
BOM = 0xFEFF

COMMITTED_EXTS = {
    ".md", ".rs", ".js", ".mjs", ".cjs", ".py", ".sh",
    ".json", ".yml", ".yaml", ".toml", ".pkl",
}

AGENT_GLOBS = [
    "AGENTS.md",
    "CLAUDE.md",
    ".cursorrules",
    ".agents/**/*",
    ".claude/**/*",
    ".codex/**/*",
    ".cursor/**/*",
    "**/*.mcp.json",
]
AGENT_SKIP_DIRS = {"node_modules", "target", ".git", "dist", ".next"}
AGENT_SKIP_PATHS = {REPO_ROOT / ".claude" / "worktrees"}

# Advisory shell-exec injection shapes scanned on untracked agent files only.
KEYWORD_PATTERNS = [
    (
        "network piped to shell",
        re.compile(r"(curl|wget|Invoke-WebRequest|iwr)\b[^\n]*\|\s*(?:bash|sh)\b", re.IGNORECASE),
    ),
    (
        "base64-decode piped to shell",
        re.compile(r"base64\s+(-d|-D|--decode)\b[^\n]*\|\s*(?:bash|sh)\b", re.IGNORECASE),
    ),
    ("inline eval", re.compile(r"\beval\s*[\(\"']")),
    (
        "inline code execution flag",
        re.compile(r"\b(node|deno|bun)\s+-e\b|\bpython3?\s+-c\b|\b(ruby|perl)\s+-e\b"),
    ),
    (
        "credential term near outbound call",
        re.compile(
            r"(AWS_SECRET|API[_-]?KEY|PRIVATE[_ ]KEY|SECRET[_ ]?KEY|seed phrase|mnemonic|wallet)"
            r"[^\n]*(curl|wget|fetch|https?://)",
            re.IGNORECASE,
        ),
    ),
]


def is_emoji_ish(cp: int) -> bool:
    """Return True for a code point that can neighbor a ZWJ inside an emoji sequence."""
    return (
        0x1F000 <= cp <= 0x1FAFF
        or 0x2600 <= cp <= 0x27BF
        or 0x2300 <= cp <= 0x23FF
        or cp == 0xFE0F
        or 0x1F3FB <= cp <= 0x1F3FF
        or 0x1F1E6 <= cp <= 0x1F1FF
        or cp in (0x2640, 0x2642, 0x2695, 0x2696, 0x2708, 0x2764)
    )


def codepoint_hits(text: str) -> list[tuple[int, int, str]]:
    """Return (line, col, label) for each disallowed code point in `text`."""
    hits: list[tuple[int, int, str]] = []
    line = 1
    col = 1
    for i, ch in enumerate(text):
        cp = ord(ch)
        if cp == 0x0A:
            line += 1
            col = 1
            continue
        if cp in BLOCK_CODEPOINTS:
            is_bidi = 0x202A <= cp <= 0x202E or 0x2066 <= cp <= 0x2069
            hits.append((line, col, f"U+{cp:04X} {'bidi-override' if is_bidi else 'zero-width'}"))
        elif cp == BOM and i != 0:
            hits.append((line, col, "U+FEFF byte-order-mark mid-file"))
        elif cp == ZWJ:
            prev_cp = ord(text[i - 1]) if i > 0 else 0
            next_cp = ord(text[i + 1]) if i + 1 < len(text) else 0
            if not (is_emoji_ish(prev_cp) and is_emoji_ish(next_cp)):
                hits.append((line, col, "U+200D zero-width-joiner outside an emoji sequence"))
        col += 1
    return hits


class GitReadError(RuntimeError):
    """Raised when git cannot read a staged blob."""


def display_path(rel: str) -> str:
    """Return a printable UTF-8 path string without raising on surrogate escapes."""
    return os.fsencode(rel).decode("utf-8", errors="replace")


def decode_text(data: bytes) -> str | None:
    """Return UTF-8 text from `data`, or None for binary or non-UTF-8 bytes."""
    if b"\x00" in data[:4096]:
        return None
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return None


def read_text(path: Path) -> str | None:
    """Return the UTF-8 text of `path`, or None for a binary or unreadable file."""
    try:
        data = path.read_bytes()
    except (OSError, ValueError):
        return None
    return decode_text(data)


def read_staged_blob(oid: str, rel: str) -> str | None:
    """Return the UTF-8 text of staged blob `oid`, or None for binary or non-UTF-8 bytes."""
    proc = subprocess.run(
        ["git", "cat-file", "blob", oid],
        cwd=REPO_ROOT,
        capture_output=True,
    )
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", errors="replace").strip()
        raise GitReadError(f"error: {display_path(rel)}: failed to read staged blob: {detail}")
    return decode_text(proc.stdout)


def staged_surface() -> list[tuple[str, str]]:
    """Return (rel_path, blob_oid) pairs for staged text blobs."""
    try:
        out = subprocess.run(
            [
                "git",
                "diff",
                "--cached",
                "--raw",
                "-z",
                "--no-abbrev",
                "--no-renames",
                "--diff-filter=ACMRT",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as exc:
        raise GitReadError(f"error: failed to list staged files: {exc}") from exc
    fields = out.split(b"\0")
    entries: list[tuple[str, str]] = []
    index = 0
    while index < len(fields) and fields[index]:
        header = fields[index].decode("ascii").lstrip(":")
        parts = header.split()
        if len(parts) < 5:
            break
        _, new_mode, _, new_oid, status = parts[:5]
        if status.startswith(("R", "C")):
            rel = os.fsdecode(fields[index + 2])
            index += 3
        else:
            rel = os.fsdecode(fields[index + 1])
            index += 2
        if new_mode == "160000":
            continue
        if Path(rel).suffix in COMMITTED_EXTS:
            entries.append((rel, new_oid))
    return entries


def git_tracked_paths() -> list[str]:
    """Return repository-relative paths of all git-tracked files."""
    try:
        out = subprocess.run(
            ["git", "ls-files", "-z"],
            cwd=REPO_ROOT,
            capture_output=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as exc:
        raise GitReadError(f"error: failed to list tracked files: {exc}") from exc
    return [os.fsdecode(entry) for entry in out.split(b"\0") if entry]


def tracked_surface() -> list[str]:
    """Return repository-relative paths of tracked text files."""
    return [
        rel
        for rel in git_tracked_paths()
        if Path(rel).suffix in COMMITTED_EXTS and (REPO_ROOT / rel).is_file()
    ]


def walk_pruned(base: Path) -> Iterator[Path]:
    """Yield files under `base` without descending into build or worktree dirs."""
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames[:] = [
            name
            for name in dirnames
            if name not in AGENT_SKIP_DIRS and Path(dirpath) / name not in AGENT_SKIP_PATHS
        ]
        for name in filenames:
            yield Path(dirpath) / name


def agent_surface() -> list[Path]:
    """Return sorted paths matching AGENT_GLOBS without descending into skipped dirs."""
    seen: set[Path] = set()
    for pattern in AGENT_GLOBS:
        if "**/" in pattern:
            prefix, _, tail = pattern.partition("**/")
            base = REPO_ROOT / prefix if prefix else REPO_ROOT
            if not base.is_dir():
                continue
            for path in walk_pruned(base):
                if fnmatch.fnmatch(path.name, tail) and path.is_file():
                    seen.add(path)
            continue
        for path in REPO_ROOT.glob(pattern):
            if path.is_file():
                seen.add(path)
    return sorted(seen)


def rel_posix(path: Path) -> str:
    return display_path(path.relative_to(REPO_ROOT).as_posix())


def scan_committed(staged_only: bool) -> int:
    """Print each committed-surface hit and return the exit code."""
    errors = 0
    try:
        items = (
            [(rel, read_staged_blob(oid, rel)) for rel, oid in staged_surface()]
            if staged_only
            else [(rel, read_text(REPO_ROOT / rel)) for rel in tracked_surface()]
        )
    except GitReadError as exc:
        print(str(exc), file=sys.stderr)
        return 2
    for rel, text in items:
        if text is None:
            continue
        shown = display_path(rel)
        for line, col, label in codepoint_hits(text):
            errors += 1
            print(f"error: {shown}:{line}:{col}: hidden code point ({label})", file=sys.stderr)
    if errors:
        print(
            f"\n{errors} hidden code point(s) found. Remove them from the source.\n"
            "The scanner accepts a zero-width joiner inside an emoji sequence.",
            file=sys.stderr,
        )
    return 1 if errors else 0


def scan_agent() -> int:
    """Scan local agent-instruction files for hidden code points and shell-exec shapes."""
    codepoint_errors = 0
    keyword_warnings: list[str] = []
    # Keyword-soup warnings cover only untracked or gitignored files that never
    # pass PR review. Codepoint scanning still covers every file in the surface.
    try:
        tracked = {(REPO_ROOT / rel).resolve() for rel in git_tracked_paths()}
    except GitReadError as exc:
        print(str(exc), file=sys.stderr)
        return 2
    for path in agent_surface():
        text = read_text(path)
        if text is None:
            continue
        shown = rel_posix(path)
        for line, col, label in codepoint_hits(text):
            codepoint_errors += 1
            print(f"error: {shown}:{line}:{col}: hidden code point ({label})", file=sys.stderr)
        if path.resolve() in tracked:
            continue
        for lineno, src_line in enumerate(text.splitlines(), start=1):
            for label, pattern in KEYWORD_PATTERNS:
                if pattern.search(src_line):
                    keyword_warnings.append(f"{shown}:{lineno}: {label}")

    if codepoint_errors or keyword_warnings:
        print("\ncargo-fallow agent-file guard: review the items below.", file=sys.stderr)
        if codepoint_errors:
            print(
                f"  {codepoint_errors} hidden code point(s) in agent-instruction files (above).",
                file=sys.stderr,
            )
        for warning in keyword_warnings:
            print(f"  warn (shell-exec shape): {warning}", file=sys.stderr)
        print(
            "  Agent-instruction files are untrusted by default. Inspect the flagged file(s).",
            file=sys.stderr,
        )
    return 1 if codepoint_errors else 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--mode", required=True, choices=["committed", "agent"])
    parser.add_argument("--staged", action="store_true")
    args = parser.parse_args(argv)
    if args.mode == "agent":
        if args.staged:
            parser.error("--staged is valid only with --mode committed")
        return scan_agent()
    return scan_committed(args.staged)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
