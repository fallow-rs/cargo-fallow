#!/usr/bin/env bash
set -euo pipefail

# Run one cargo-fallow command and write the report files and step outputs.
#
# The JSON run is the main run: its exit code is the verdict of the action.
# The step itself exits 0 after a run, so the summary, annotation and upload
# steps can read the reports. The `gate` step applies the exit code later.
# Only an invalid input stops this step.
#
# Static commands run again for a requested SARIF log and human report.
# `mutation` runs the tests of each mutant, so it runs once: the SARIF log comes
# from action/jq/mutants-sarif.jq. The JSON run of `audit` also writes its SARIF log.
#
# On a pull request, `audit` also writes a comment and a review to files. The
# action does not post them.
#
# Required env: ACTION_JQ_DIR
# Optional env: INPUT_COMMAND (empty or combined for bare `cargo fallow`),
#   INPUT_WORKING_DIRECTORY, INPUT_MANIFEST_PATH, INPUT_FORMAT,
#   INPUT_REPORT_ONLY, INPUT_FINDINGS_GATE, INPUT_FAIL_ON_FINDINGS, INPUT_ARGS,
#   INPUT_BASE, INPUT_ARTIFACTS_DIR, INPUT_PACKAGE, INPUT_MAX_MUTANTS,
#   INPUT_TIME_BUDGET, INPUT_JOBS, INPUT_TIMEOUT, INPUT_CHANGED_SINCE,
#   INPUT_AUTO_CHANGED_SINCE, INPUT_BASELINE, INPUT_SAVE_BASELINE,
#   INPUT_SARIF_OUTPUT, INPUT_ANNOTATIONS, INPUT_UPLOAD_SARIF,
#   PR_BASE_SHA, PUSH_BEFORE_SHA, FALLOW_AUDIT_BASE (audit reads it),
#   PR_HEAD_SHA, DEFAULT_BRANCH, GITHUB_REF, GITHUB_EVENT_NAME, GITHUB_WORKSPACE, GITHUB_OUTPUT, RUNNER_TEMP,
#   CARGO_FALLOW_BIN

: "${INPUT_COMMAND:=}" "${INPUT_WORKING_DIRECTORY:=.}" "${INPUT_MANIFEST_PATH:=}" "${INPUT_FORMAT:=human}"
: "${INPUT_REPORT_ONLY:=false}" "${INPUT_FINDINGS_GATE:=true}" "${INPUT_FAIL_ON_FINDINGS:=false}"
: "${INPUT_ARGS:=}" "${INPUT_BASE:=}"
: "${INPUT_CHANGED_SINCE:=}" "${INPUT_AUTO_CHANGED_SINCE:=false}" "${INPUT_BASELINE:=}"
: "${INPUT_SAVE_BASELINE:=}"
: "${INPUT_SARIF_OUTPUT:=always}" "${INPUT_ANNOTATIONS:=true}" "${INPUT_UPLOAD_SARIF:=false}"
: "${INPUT_ARTIFACTS_DIR:=}" "${INPUT_PACKAGE:=}" "${INPUT_MAX_MUTANTS:=}"
: "${INPUT_TIME_BUDGET:=}" "${INPUT_JOBS:=}" "${INPUT_TIMEOUT:=}" "${PR_BASE_SHA:=}" "${PUSH_BEFORE_SHA:=}"
: "${FALLOW_AUDIT_BASE:=}" "${DEFAULT_BRANCH:=}" "${GITHUB_REF:=}" "${GITHUB_EVENT_NAME:=}" "${PR_HEAD_SHA:=}"
: "${GITHUB_WORKSPACE:=$PWD}" "${GITHUB_OUTPUT:=/dev/stdout}"
: "${RUNNER_TEMP:=${TMPDIR:-/tmp}}" "${CARGO_FALLOW_BIN:=cargo-fallow}"

fail() {
  echo "::error::$1"
  exit 1
}

validate_command() {
  case "$1" in
    "" | combined | dead-code | duplication | architecture | health | mutation | api | audit) return 0 ;;
    *) return 1 ;;
  esac
}

check_boolean() {
  case "$2" in
    true | false) ;;
    *) fail "Invalid '$1' input: $2. Use true or false." ;;
  esac
}

check_number() {
  if [ -n "$2" ] && ! [[ "$2" =~ ^[1-9][0-9]*$ ]]; then
    fail "Invalid '$1' input: $2. Use a positive whole number."
  fi
}

# The path in the form of the runner. On Windows, git bash gives `/d/a/...`,
# and a step that is not bash (for example upload-sarif) needs `D:/a/...`.
native_path() {
  if [ -n "$1" ] && command -v cygpath > /dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s' "$1"
  fi
}

# Write `name=value` to the step outputs. A value never holds a line break.
output() {
  printf '%s=%s\n' "$1" "${2//[$'\r\n']/ }" >> "$GITHUB_OUTPUT"
}

# The path from the repository root to the workspace root, with a trailing
# `/`. Empty when the workspace root is the repository root or is outside it.
path_prefix() {
  local manifest root workspace
  if [ -n "$INPUT_MANIFEST_PATH" ]; then
    manifest="$(cargo locate-project --workspace --message-format plain --manifest-path "$INPUT_MANIFEST_PATH" 2> /dev/null)" || return 0
  else
    manifest="$(cargo locate-project --workspace --message-format plain 2> /dev/null)" || return 0
  fi
  # On Windows, Cargo gives `D:\a\repo\Cargo.toml`. `dirname` reads only `/`.
  manifest="${manifest//\\//}"
  root="$(cd "$(dirname "$manifest")" && pwd -P)" || return 0
  workspace="$(cd "$GITHUB_WORKSPACE" && pwd -P)" || return 0
  case "$root" in
    "$workspace") ;;
    "$workspace"/*) printf '%s/' "${root#"$workspace"/}" ;;
    *) echo "::warning::The workspace root ${root} is outside the repository, so annotation paths can be wrong." >&2 ;;
  esac
}

COMMAND="$INPUT_COMMAND"
validate_command "$COMMAND" \
  || fail "Invalid 'command' input: ${COMMAND}. Use combined (or empty), dead-code, duplication, architecture, health, mutation, api or audit."
DISPLAY_COMMAND="${COMMAND:-combined}"
case "$INPUT_FORMAT" in
  human | json | sarif) ;;
  *) fail "Invalid 'format' input: ${INPUT_FORMAT}. Use human, json or sarif." ;;
esac
check_boolean report-only "$INPUT_REPORT_ONLY"
check_boolean findings-gate "$INPUT_FINDINGS_GATE"
check_boolean fail-on-findings "$INPUT_FAIL_ON_FINDINGS"
check_boolean annotations "$INPUT_ANNOTATIONS"
check_boolean sarif "$INPUT_UPLOAD_SARIF"
case "$INPUT_SARIF_OUTPUT" in
  always | when-needed) ;;
  *) fail "Invalid 'sarif-output' input: ${INPUT_SARIF_OUTPUT}. Use always or when-needed." ;;
esac
check_number max-mutants "$INPUT_MAX_MUTANTS"
check_number time-budget "$INPUT_TIME_BUDGET"
check_number jobs "$INPUT_JOBS"
check_number timeout "$INPUT_TIMEOUT"

# `read -a` splits on white space and does no glob or command expansion, so
# a value such as `$(id)` stays one literal argument. `-d ''` reads past a line
# break, and then `read` returns 1 at the end of the input.
EXTRA=()
if [ -n "$INPUT_ARGS" ]; then
  read -r -d '' -a EXTRA <<< "$INPUT_ARGS" || true
fi
for arg in "${EXTRA[@]+"${EXTRA[@]}"}"; do
  case "$arg" in
    --format | --format=* | -f | --quiet | -q)
      fail "The 'args' input cannot hold ${arg}: the action sets it. Use the 'format' input."
      ;;
  esac
done
if [ "$COMMAND" = "audit" ]; then
  for arg in "${EXTRA[@]+"${EXTRA[@]}"}"; do
    case "$arg" in
      --brief | --decisions)
        fail "The 'args' input cannot hold ${arg}: its output has no verdict for the gate. Run cargo fallow audit ${arg} in a step of its own."
        ;;
      --sarif-file | --sarif-file=*)
        fail "The 'args' input cannot hold ${arg}: the action sets it for an audit. Use the sarif output."
        ;;
    esac
  done
  if [ -n "${INPUT_BASELINE}${INPUT_SAVE_BASELINE}" ]; then
    fail "command: audit takes no baseline and no save-baseline input, because the base commit takes the place of a baseline."
  fi
fi

ARGS=()
if [ -n "$COMMAND" ] && [ "$COMMAND" != "combined" ]; then
  ARGS+=("$COMMAND")
fi
if [ -n "$INPUT_MANIFEST_PATH" ]; then
  ARGS+=(--manifest-path "$INPUT_MANIFEST_PATH")
fi
has_gate_flag=false
for arg in "${EXTRA[@]+"${EXTRA[@]}"}"; do
  case "$arg" in
    --report-only | --no-findings-gate | --fail-on-findings) has_gate_flag=true ;;
  esac
done
if [ "$has_gate_flag" = "false" ]; then
  if [ "$INPUT_REPORT_ONLY" = "true" ]; then
    ARGS+=(--report-only)
  elif [ "$INPUT_FAIL_ON_FINDINGS" = "true" ]; then
    ARGS+=(--fail-on-findings)
  elif [ "$INPUT_FINDINGS_GATE" = "false" ]; then
    ARGS+=(--no-findings-gate)
  fi
fi

# The commit that `base: auto` compares with: the base commit of a pull
# request, else the commit before a push. A push of a new branch or tag has the
# zero commit. A shallow checkout can miss the commit, so the script fetches
# it. With no usable commit, the run has no base. Each message goes to stderr,
# because the caller reads the commit from stdout.
#
# A command whose gate needs the base (combined, health, mutation, audit) fails the step
# when it cannot read the commit, because without a base the growth or
# in-diff gate passes without a check. A run with no pull request base and no
# push, or a push of a new branch, has no base to read: that stays a notice.
ZERO_SHA="0000000000000000000000000000000000000000"
BASE_LEVEL=notice
BASE_END="The run compares with no base."
case "$DISPLAY_COMMAND" in
  combined | health | mutation | audit)
    BASE_LEVEL=error
    BASE_END="The step fails, because ${DISPLAY_COMMAND} needs the base. To compare with a branch instead, set base to a ref, for example origin/main."
    ;;
esac
NO_BASE_END="The run compares with no base."
if [ "$DISPLAY_COMMAND" = "audit" ]; then
  NO_BASE_END="The audit then finds a base itself, for example origin/main."
fi
is_shallow() {
  [ "$(git -C "$1" rev-parse --is-shallow-repository 2> /dev/null)" = "true" ]
}
has_commit() {
  git -C "$INPUT_WORKING_DIRECTORY" cat-file -e "${1}^{commit}" 2> /dev/null
}
usable_commit() {
  local sha="$1" level="${2:-notice}" end="${3:-The run compares with no base.}"
  if ! [[ "$sha" =~ ^[0-9a-f]{40}([0-9a-f]{24})?$ ]]; then
    echo "::${level}::base: auto got '${sha}', which is not a commit SHA. ${end}" >&2
    return 1
  fi
  if ! git -C "$INPUT_WORKING_DIRECTORY" rev-parse --git-dir > /dev/null 2>&1 || has_commit "$sha"; then
    return 0
  fi
  # An audit needs the merge base, so a complete clone stays complete.
  local depth=(--depth=1)
  if [ "$DISPLAY_COMMAND" = "audit" ] && ! is_shallow "$INPUT_WORKING_DIRECTORY"; then
    depth=()
  fi
  GIT_TERMINAL_PROMPT=0 git -C "$INPUT_WORKING_DIRECTORY" fetch --no-tags --quiet ${depth[@]+"${depth[@]}"} \
    origin -- "$sha" > /dev/null 2>&1 || true
  if has_commit "$sha"; then
    return 0
  fi
  echo "::${level}::base: auto cannot read the commit ${sha}. Use fetch-depth: 0 in actions/checkout. After a force push, the old commit can be gone. ${end}" >&2
  return 1
}
auto_base() {
  local sha="$PR_BASE_SHA"
  if [ -z "$sha" ]; then
    sha="$PUSH_BEFORE_SHA"
  fi
  if [ -z "$sha" ]; then
    echo "::notice::base: auto found no pull request base and no push. ${NO_BASE_END}" >&2
    return 0
  fi
  # The commit before a push to a pull request branch already has the findings of
  # the earlier pushes, so an audit against it can pass with those findings.
  if [ "$DISPLAY_COMMAND" = "audit" ] && [ -z "$PR_BASE_SHA" ] \
    && [ "$GITHUB_REF" != "refs/heads/${DEFAULT_BRANCH}" ]; then
    if [ -n "$DEFAULT_BRANCH" ]; then
      # The full name: git reads a tag or a branch `origin/main` before the short name.
      printf 'refs/remotes/origin/%s' "$DEFAULT_BRANCH"
    else
      echo "::notice::base: auto found no default branch in the event. ${NO_BASE_END}" >&2
    fi
    return 0
  fi
  if [ "$sha" = "$ZERO_SHA" ]; then
    echo "::notice::base: auto found no commit before the push: the push made a new branch or tag. ${NO_BASE_END}" >&2
    return 0
  fi
  if usable_commit "$sha" "$BASE_LEVEL" "$BASE_END"; then
    printf '%s' "$sha"
    return 0
  fi
  [ "$BASE_LEVEL" = notice ]
}

BASE="$INPUT_BASE"
# An audit with no base in the inputs, the arguments or the environment uses the
# base of the event. The own choice of the command is the default branch, which
# is wrong for a pull request on another branch and for a push to that branch.
if [ "$DISPLAY_COMMAND" = "audit" ] && [ -z "${BASE}${INPUT_CHANGED_SINCE}${FALLOW_AUDIT_BASE}" ]; then
  BASE=auto
  for arg in "${EXTRA[@]+"${EXTRA[@]}"}"; do
    case "$arg" in
      --base | --base=* | --changed-since | --changed-since=*) BASE="" ;;
    esac
  done
fi
if [ "$BASE" = "auto" ]; then
  if [ -n "$INPUT_SAVE_BASELINE" ]; then
    echo "::notice::base: auto skipped because save-baseline captures the whole workspace." >&2
    BASE=""
  elif ! BASE="$(auto_base)"; then
    exit 1
  fi
fi
# The scope inputs of the static commands. `mutants` takes the base input.
CHANGED_SINCE="$INPUT_CHANGED_SINCE"
check_boolean auto-changed-since "$INPUT_AUTO_CHANGED_SINCE"
if [ -z "$CHANGED_SINCE" ] && [ "$INPUT_AUTO_CHANGED_SINCE" = "true" ]; then
  if [ -n "$PR_BASE_SHA" ]; then
    if usable_commit "$PR_BASE_SHA"; then
      CHANGED_SINCE="$PR_BASE_SHA"
    fi
  else
    echo "::notice::auto-changed-since applies to pull requests. The run reports each finding."
  fi
fi
SCOPE_ARGS=()
[ -z "$CHANGED_SINCE" ] || SCOPE_ARGS+=(--changed-since "$CHANGED_SINCE")
[ -z "$INPUT_BASELINE" ] || SCOPE_ARGS+=(--baseline "$INPUT_BASELINE")
[ -z "$INPUT_SAVE_BASELINE" ] || SCOPE_ARGS+=(--save-baseline "$INPUT_SAVE_BASELINE")
if [ "${#SCOPE_ARGS[@]}" -gt 0 ]; then
  if [ "$DISPLAY_COMMAND" = "mutation" ]; then
    echo "::warning::The changed-since and baseline inputs apply to the static commands. The mutation run ignores them; use base."
  else
    ARGS+=("${SCOPE_ARGS[@]}")
  fi
fi

if [ -n "$BASE" ]; then
  case "$DISPLAY_COMMAND" in
    combined | health | api | audit)
      if [ -n "$CHANGED_SINCE" ]; then
        if [ "$INPUT_BASE" != "auto" ] && [ "$BASE" != "$CHANGED_SINCE" ]; then
          fail "base (${BASE}) and changed-since (${CHANGED_SINCE}) cannot differ because --base is an alias of --changed-since."
        fi
      else
        ARGS+=(--base "$BASE")
      fi
      ;;
    mutation) ARGS+=(--in-diff "$BASE") ;;
    *) echo "::warning::The 'base' input applies only to combined, health, api, audit and mutation. The ${DISPLAY_COMMAND} run ignores it." ;;
  esac
elif [ "$DISPLAY_COMMAND" = "api" ] && [ -z "$CHANGED_SINCE" ]; then
  fail "command: api needs the base input, for example base: auto or base: origin/main. Use fetch-depth: 0 in actions/checkout."
fi

MUTATION_INPUTS="${INPUT_PACKAGE}${INPUT_MAX_MUTANTS}${INPUT_TIME_BUDGET}${INPUT_JOBS}${INPUT_TIMEOUT}"
if [ "$DISPLAY_COMMAND" = "mutation" ]; then
  [ -z "$INPUT_PACKAGE" ] || ARGS+=(--package "$INPUT_PACKAGE")
  [ -z "$INPUT_MAX_MUTANTS" ] || ARGS+=(--max-mutants "$INPUT_MAX_MUTANTS")
  [ -z "$INPUT_TIME_BUDGET" ] || ARGS+=(--time-budget "$INPUT_TIME_BUDGET")
  [ -z "$INPUT_JOBS" ] || ARGS+=(--jobs "$INPUT_JOBS")
  [ -z "$INPUT_TIMEOUT" ] || ARGS+=(--timeout "$INPUT_TIMEOUT")
elif [ -n "$MUTATION_INPUTS" ]; then
  echo "::warning::The mutation-* inputs apply only to command: mutation. The ${DISPLAY_COMMAND} run ignores them."
fi
ARGS+=("${EXTRA[@]+"${EXTRA[@]}"}")

# Each step gets its own folder, so a second step in the job does not replace
# the files that the outputs of the first step name.
if [ -n "$INPUT_ARTIFACTS_DIR" ]; then
  OUT_DIR="$INPUT_ARTIFACTS_DIR"
  mkdir -p "$OUT_DIR"
else
  mkdir -p "$RUNNER_TEMP"
  OUT_DIR="$(mktemp -d "${RUNNER_TEMP}/cargo-fallow.XXXXXX")"
fi
OUT_DIR="$(cd "$OUT_DIR" && pwd -P)"
RESULTS="${OUT_DIR}/cargo-fallow-results.json"
SARIF="${OUT_DIR}/cargo-fallow-results.sarif"
HUMAN="${OUT_DIR}/cargo-fallow-report.txt"
PR_COMMENT="${OUT_DIR}/cargo-fallow-pr-comment.md"
REVIEW="${OUT_DIR}/cargo-fallow-review.json"
STDERR_LOG="${OUT_DIR}/cargo-fallow-stderr.log"

cd "$INPUT_WORKING_DIRECTORY" || fail "The working-directory ${INPUT_WORKING_DIRECTORY} does not exist."

if [ "$DISPLAY_COMMAND" = "audit" ] && ! "$CARGO_FALLOW_BIN" audit --help > /dev/null 2>&1; then
  found="$("$CARGO_FALLOW_BIN" --version 2> /dev/null || true)"
  fail "The installed ${found:-cargo-fallow} has no audit command. Set the version input to a release after 0.8.0, or use install: source."
fi
# The checkout can be another commit than the pull request: the base branch on
# pull_request_target, or the `ref` input of actions/checkout. An audit then finds
# no change and passes. The head commit and the merge commit both have the head
# of the pull request in their history.
MANIFEST_DIR="$(dirname "${INPUT_MANIFEST_PATH:-./Cargo.toml}")"
SHALLOW_ERROR="The checkout is shallow, and an audit needs the history up to the base commit. Set fetch-depth: 0 in actions/checkout."
HEAD_UNKNOWN=false
if [ "$DISPLAY_COMMAND" = "audit" ] && [ -n "$PR_HEAD_SHA" ] \
  && git -C "$MANIFEST_DIR" rev-parse --git-dir > /dev/null 2>&1 \
  && ! git -C "$MANIFEST_DIR" merge-base --is-ancestor "$PR_HEAD_SHA" HEAD 2> /dev/null; then
  if [ "$GITHUB_EVENT_NAME" != "pull_request_target" ] && is_shallow "$MANIFEST_DIR"; then
    # The history can end before the head, so only the run can tell.
    HEAD_UNKNOWN=true
  else
    fail "The checkout does not have the head commit ${PR_HEAD_SHA} of the pull request, so an audit has nothing to judge. Run command: audit on the pull_request event, with no ref in actions/checkout or with the head commit as ref."
  fi
fi

if [ "${#ARGS[@]}" -gt 0 ]; then
  echo "Running: cargo fallow ${ARGS[*]} --format json"
else
  echo "Running: cargo fallow --format json"
fi
JSON_ARGS=()
if [ "$DISPLAY_COMMAND" = "audit" ]; then
  # The folder can have the log of an earlier run.
  rm -f "$SARIF"
  JSON_ARGS=(--sarif-file "$(native_path "$SARIF")")
fi
# stdout goes to the report file and stderr goes through `tee`, so the log
# shows the progress lines while the run is busy.
set +e
"$CARGO_FALLOW_BIN" ${ARGS[@]+"${ARGS[@]}"} --format json ${JSON_ARGS[@]+"${JSON_ARGS[@]}"} 2>&1 > "$RESULTS" | tee "$STDERR_LOG" >&2
EXIT_CODE="${PIPESTATUS[0]}"
set -e

if ! jq -e 'type == "object"' "$RESULTS" > /dev/null 2>&1; then
  echo "::error::cargo fallow ${DISPLAY_COMMAND} exited with ${EXIT_CODE} and wrote no JSON report. ${STDERR_LOG} holds its stderr."
  jq -n --arg message "cargo fallow wrote no JSON report" --argjson code "$EXIT_CODE" \
    '{error: true, message: $message, exit_code: $code, code: "ACTION_NO_REPORT"}' > "$RESULTS"
  [ "$EXIT_CODE" -ne 0 ] || EXIT_CODE=2
fi
if jq -e '.error == true' "$RESULTS" > /dev/null; then
  echo "::error::cargo fallow ${DISPLAY_COMMAND}: $(jq -r '.message // "unknown error"' "$RESULTS" | tr '\r\n' '  ')"
  # An error document is an execution error, whatever the exit code says.
  if [ "$EXIT_CODE" -lt 2 ]; then
    EXIT_CODE=2
  fi
  if [ "$DISPLAY_COMMAND" = "audit" ] && is_shallow "$MANIFEST_DIR"; then
    echo "::error::${SHALLOW_ERROR}"
  fi
fi

# A report with no verdict, or a failed gate with exit code 0, must not pass the
# job. A gate that is not enforced can fail with exit code 0.
if [ "$DISPLAY_COMMAND" = "audit" ] && ! jq -e '.error == true' "$RESULTS" > /dev/null; then
  jq -e '.kind == "audit" and (.verdict | IN("pass", "warn", "fail"))' "$RESULTS" > /dev/null \
    || fail "cargo fallow audit exited with ${EXIT_CODE}, but its report has no audit verdict. ${RESULTS} holds the report."
  [ "$HEAD_UNKNOWN" = "false" ] || fail "$SHALLOW_ERROR"
  if [ "$EXIT_CODE" -eq 0 ] \
    && jq -e '.verdict == "fail" and .gate_outcomes["audit-verdict"].enforced != false' "$RESULTS" > /dev/null; then
    fail "cargo fallow audit exited with 0, but its verdict is fail. ${RESULTS} holds the report."
  fi
fi

# The other forms. Their exit code is not the verdict, but exit code 2 means
# that the form is missing.
PREFIX="$(path_prefix)"
WROTE_SARIF=false
if jq -e '.error == true' "$RESULTS" > /dev/null; then
  :
elif [ "$INPUT_SARIF_OUTPUT" = "when-needed" ] && [ "$DISPLAY_COMMAND" = "combined" ] \
  && [ "$INPUT_FORMAT" != "sarif" ] && [ "$INPUT_ANNOTATIONS" = "false" ] \
  && [ "$INPUT_UPLOAD_SARIF" = "false" ] && [ "$EXIT_CODE" -eq 0 ] \
  && jq -e '
    .schema_version == 1 and (.kind == "combined" or .kind == "check") and .total_issues == 0
    and ((.stale_suppressions // []) == []) and ((.findings // []) == [])
    and (.gate_outcomes | type == "object" and length > 0
      and all(.[]; .status == "pass" or .status == "skipped"))
  ' "$RESULTS" > /dev/null 2>&1; then
  # Zero issues alone does not exclude warnings or non-enforced gate failures.
  :
elif [ "$DISPLAY_COMMAND" = "mutation" ]; then
  jq -f "${ACTION_JQ_DIR}/mutants-sarif.jq" "$RESULTS" > "$SARIF"
  WROTE_SARIF=true
elif [ "$DISPLAY_COMMAND" = "audit" ]; then
  if [ -f "$SARIF" ] && jq -e '.runs' "$SARIF" > /dev/null 2>&1; then
    WROTE_SARIF=true
  else
    echo "::warning::The audit wrote no SARIF log, so the action has none for annotations and upload."
  fi
else
  set +e
  "$CARGO_FALLOW_BIN" ${ARGS[@]+"${ARGS[@]}"} --format sarif --quiet > "$SARIF" 2>> "$STDERR_LOG"
  sarif_exit=$?
  set -e
  if [ "$sarif_exit" -le 1 ] && jq -e '.runs' "$SARIF" > /dev/null 2>&1; then
    WROTE_SARIF=true
  else
    echo "::warning::The SARIF run exited with ${sarif_exit}. The action has no SARIF log for annotations and upload."
  fi
fi
if [ "$WROTE_SARIF" = "true" ] && [ -n "$PREFIX" ]; then
  jq --arg prefix "$PREFIX" -f "${ACTION_JQ_DIR}/sarif-prefix.jq" "$SARIF" > "${SARIF}.tmp"
  mv "${SARIF}.tmp" "$SARIF"
fi

REPORT="$RESULTS"
case "$INPUT_FORMAT" in
  sarif)
    REPORT=""
    [ "$WROTE_SARIF" = "false" ] || REPORT="$SARIF"
    ;;
  human)
    if [ "$DISPLAY_COMMAND" = "mutation" ]; then
      echo "The mutation run has no second human run. The progress lines above and the job summary show its result."
    elif ! jq -e '.error == true' "$RESULTS" > /dev/null; then
      set +e
      "$CARGO_FALLOW_BIN" ${ARGS[@]+"${ARGS[@]}"} --format human --quiet > "$HUMAN" 2>> "$STDERR_LOG"
      set -e
      cat "$HUMAN"
      REPORT="$HUMAN"
    fi
    ;;
esac

# Write the form `$1` of an audit to the file `$2`, and its path to the output
# `$3`. The form is an extra, so a failure gives a warning and an empty output.
audit_form() {
  local status=0
  "$CARGO_FALLOW_BIN" ${ARGS[@]+"${ARGS[@]}"} --format "$1" --quiet > "$2" 2>> "$STDERR_LOG" || status=$?
  if [ "$status" -le 1 ] && [ -s "$2" ]; then
    output "$3" "$(native_path "$2")"
  else
    rm -f "$2"
    echo "::warning::The ${1} run exited with ${status}, so the ${3} output is empty."
  fi
}
if [ "$DISPLAY_COMMAND" = "audit" ] && [ -n "$PR_BASE_SHA" ] && ! jq -e '.error == true' "$RESULTS" > /dev/null; then
  audit_form pr-comment-github "$PR_COMMENT" pr-comment
  audit_form review-github "$REVIEW" review
fi

output exit-code "$EXIT_CODE"
output results "$(native_path "$RESULTS")"
output report "$(native_path "$REPORT")"
if [ "$WROTE_SARIF" = "true" ]; then
  output sarif "$(native_path "$SARIF")"
else
  output sarif ""
fi
output path-prefix "$PREFIX"
# jq on Windows ends each line with CRLF. An output value must not keep the CR.
jq -r -f "${ACTION_JQ_DIR}/gates.jq" "$RESULTS" | tr -d '\r' >> "$GITHUB_OUTPUT"
