#!/usr/bin/env bash
# Self-test for scripts/scan-hidden-unicode.py. The test runs the scanner on a
# fixture tree and checks the exit codes.
# Run: bash scripts/test-scan-hidden-unicode.sh
set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCAN="$SCRIPT_DIR/scan-hidden-unicode.py"
FIX="$(mktemp -d)"
trap 'rm -rf "$FIX"' EXIT

pass=0
fail=0
check() { # description, expected_exit, actual_exit
  if [ "$2" = "$3" ]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "FAIL: $1 (expected exit $2, got $3)"; fi
}

# Build a throwaway git repo so committed mode (git ls-files) has a surface.
cd "$FIX"
git init -q
git config user.email t@example.com; git config user.name t; git config commit.gpgsign false
mkdir -p scripts
cp "$SCAN" scripts/scan-hidden-unicode.py

printf 'clean ascii\n' > clean.md
git add -A && git commit -qm init

# 1. committed mode, clean tree -> exit 0
python3 scripts/scan-hidden-unicode.py --mode committed >/dev/null 2>&1
check "committed clean" 0 $?

# 2. zero-width injected into a tracked file -> exit 1
printf 'hidden\xe2\x80\x8bzwsp\n' > zwsp.md
git add zwsp.md
python3 scripts/scan-hidden-unicode.py --mode committed >/dev/null 2>&1
check "committed zero-width blocks" 1 $?
git rm -q --cached zwsp.md >/dev/null 2>&1; rm -f zwsp.md

# 3. bidi override injected -> exit 1
printf 'bidi\xe2\x80\xaeoverride\n' > bidi.md
git add bidi.md
python3 scripts/scan-hidden-unicode.py --mode committed >/dev/null 2>&1
check "committed bidi blocks" 1 $?
git rm -q --cached bidi.md >/dev/null 2>&1; rm -f bidi.md

# 4. family-emoji ZWJ in a tracked file -> exit 0 (allowlisted)
printf 'family \xf0\x9f\x91\xa8\xe2\x80\x8d\xf0\x9f\x91\xa9\xe2\x80\x8d\xf0\x9f\x91\xa7 ok\n' > emoji.md
git add emoji.md
python3 scripts/scan-hidden-unicode.py --mode committed >/dev/null 2>&1
check "committed family-emoji allowed" 0 $?
git rm -q --cached emoji.md >/dev/null 2>&1; rm -f emoji.md

# 5. unknown mode -> exit 2 (fallow has an agent mode; this port has none)
python3 scripts/scan-hidden-unicode.py --mode agent >/dev/null 2>&1
check "unknown mode is a usage error" 2 $?
python3 scripts/scan-hidden-unicode.py --mode committed --stage >/dev/null 2>&1
check "an unknown flag is a usage error" 2 $?
python3 scripts/scan-hidden-unicode.py --mode=committed --mode wrong >/dev/null 2>&1
check "an invalid second mode is a usage error" 2 $?

# 6. staged zero-width with clean working tree -> exit 1 (must scan index blob)
printf 'hidden\xe2\x80\x8bzwsp\n' > partial.md
git add partial.md
printf 'clean working tree\n' > partial.md
err="$(python3 scripts/scan-hidden-unicode.py --mode committed --staged 2>&1 >/dev/null)"
rc=$?
check "staged zero-width blocks even when working tree is clean" 1 "$rc"
case "$err" in
  *"partial.md:1:7: hidden code point"*) pass=$((pass + 1)) ;;
  *) fail=$((fail + 1)); echo "FAIL: staged zero-width stderr missing hit ($err)" ;;
esac
git rm -q -f --cached partial.md >/dev/null 2>&1; rm -f partial.md

# 7. staged zero-width with deleted working tree file -> exit 1
printf 'hidden\xe2\x80\x8bzwsp\n' > removed.md
git add removed.md
rm -f removed.md
err="$(python3 scripts/scan-hidden-unicode.py --mode committed --staged 2>&1 >/dev/null)"
rc=$?
check "staged zero-width blocks even when working tree file is deleted" 1 "$rc"
case "$err" in
  *"removed.md:1:7: hidden code point"*) pass=$((pass + 1)) ;;
  *) fail=$((fail + 1)); echo "FAIL: deleted worktree stderr missing hit ($err)" ;;
esac
git rm -q -f --cached removed.md >/dev/null 2>&1

# 8. staged clean with zero-width only in working tree -> exit 0
printf 'clean staged\n' > unstaged.md
git add unstaged.md
printf 'hidden\xe2\x80\x8bzwsp\n' > unstaged.md
python3 scripts/scan-hidden-unicode.py --mode committed --staged >/dev/null 2>&1
check "staged clean passes when zero-width is unstaged" 0 $?
git rm -q -f --cached unstaged.md >/dev/null 2>&1; rm -f unstaged.md

# 9. staged file with leading stage-like prefix and non-ASCII name -> exit 1
printf 'hidden\xe2\x80\x8bzwsp\n' > '0:stage.md'
printf 'hidden\xe2\x80\x8bzwsp\n' > 'café.md'
git add -- '0:stage.md' 'café.md'
err="$(python3 scripts/scan-hidden-unicode.py --mode committed --staged 2>&1 >/dev/null)"
rc=$?
check "staged special filenames block" 1 "$rc"
case "$err" in
  *"0:stage.md:1:7: hidden code point"*"café.md:1:7: hidden code point"*|*"café.md:1:7: hidden code point"*"0:stage.md:1:7: hidden code point"*) pass=$((pass + 1)) ;;
  *) fail=$((fail + 1)); echo "FAIL: special filenames stderr missing hits ($err)" ;;
esac
git rm -q -f --cached -- '0:stage.md' 'café.md' >/dev/null 2>&1; rm -f -- '0:stage.md' 'café.md'

echo "scan-hidden-unicode self-test: $pass passed, $fail failed"
[ "$fail" = 0 ]
