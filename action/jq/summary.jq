# The job summary in Markdown for one cargo-fallow run.
#
# Input: the JSON report or the JSON error document. Arguments: $command (the
# command that ran), $exit_code, $max (the most findings to list), $prefix
# (see annotations.jq) and $sarif (the SARIF log in an array, or an empty
# array).

def cell: tostring | gsub("[\r\n]+"; " ") | gsub("\\|"; "\\|");
def number: if type == "number" and . == floor then floor else . end;
def yes_no: if . then "yes" else "no" end;
def plural($n; $word): "\($n) \($word)\(if $n == 1 then "" else "s" end)";
def percent: . * 10 | round / 10 | tostring + "%";

def gate_rows:
  (.gate_outcomes // {}) | to_entries | sort_by(.key)[]
  | "| `\(.key)` | \(.value.status) | \(.value.enforced | yes_no) | \(.value.observed // "" | number | cell) |";

def mutants_line:
  .summary as $s
  | "Mutation score \($s.score | percent): \($s.killed) killed, \($s.survived) survived, \($s.no_coverage) no coverage, \($s.timeout) timeout, \($s.pending) pending.";

# A code span in a table cell. A backtick would end the span, so it becomes
# a quote. Each backslash doubles before `cell` escapes `|`, so `\|` cannot end
# the cell. An empty or a null value gives an empty cell.
def code_cell: gsub("\\\\"; "\\\\") | cell;
def code: (. // "" | tostring) as $text | if $text == "" then "" else "`\($text | gsub("`"; "'") | code_cell)`" end;

# The text of a message in a table cell. The tool writes a name between two
# backticks. When the backticks form such pairs, only the text outside them is
# escaped. Else each backtick becomes a quote, and all the text is escaped.
def plain:
  gsub("&"; "&amp;") | gsub("<"; "&lt;") | gsub(">"; "&gt;") | gsub("(?<c>[\\\\*_~#\\[\\]])"; "\\\(.c)");
def prose:
  tostring
  | (split("`")) as $parts
  | if contains("``") or ($parts | length) % 2 == 0 then gsub("`"; "'") | plain | cell
    else [$parts | to_entries[] | if .key % 2 == 1 then (.value | code_cell) else (.value | plain | cell) end] | join("`") end;

# The path of a SARIF uri. cargo-fallow percent-encodes each UTF-8 byte that a
# URI cannot hold, so the bytes of one run of escapes give the characters.
def hex_digit: if . >= 97 then . - 87 elif . >= 65 then . - 55 else . - 48 end;
def bytes_of: [ltrimstr("%") | split("%")[] | explode | map(hex_digit) | .[0] * 16 + .[1]];
def utf8_of:
  reduce .[] as $byte ({text: [], code: 0, left: 0};
    if $byte < 128 then .text += [$byte] | .left = 0
    elif $byte >= 240 then .code = $byte - 240 | .left = 3
    elif $byte >= 224 then .code = $byte - 224 | .left = 2
    elif $byte >= 192 then .code = $byte - 192 | .left = 1
    else .code = .code * 64 + $byte - 128 | .left -= 1
      | if .left == 0 then .text += [.code] else . end
    end)
  | .text | implode;
def path_of: gsub("(?<run>(?:%[0-9A-Fa-f]{2})+)"; .run | bytes_of | utf8_of);

def api_rows:
  [.findings[]? | select(.change != "added" and .change != "crate-added")] as $rows
  | ($rows[0:20]) as $shown
  | if ($rows | length) == 0 then empty
    else
      "",
      "#### API changes\(if ($rows | length) > ($shown | length) then " (\($shown | length) of \($rows | length))" else "" end)",
      "",
      "| Crate | Change | Path | Before -> after |",
      "| --- | --- | --- | --- |",
      ($shown[]
        | "| \(.crate // "" | cell) | \(.change // "" | cell) | \(.path | code) | \(.before | code) -> \(.after | code) |")
    end;

# The verdict of an audit, with the same words as `--format github-summary`.
def audit_line:
  ([.findings[]? | select(.introduced == false)] | length) as $inherited
  | ((.total_issues // 0) - $inherited) as $counted
  | "Verdict: \(.verdict). " + (if .attribution.gate == "all" then "\($counted) in the changed files."
      else "\($counted) introduced, \($inherited) inherited." end);

# The results of an audit: the findings that count come first, and each
# inherited finding has a mark.
def audit_results:
  sort_by({"error": 0, "warning": 1}[.level // "warning"] // 2)
  | map(if .baselineState == "unchanged" then .message.text += " (inherited)" else . end);

def findings($results):
  ($results | length) as $total
  | ($results[0:($max | tonumber)]) as $shown
  | if $total == 0 then empty
    else
      "",
      "#### Findings\(if $total > ($shown | length) then " (\($shown | length) of \($total))" else "" end)",
      "",
      "| Location | Rule | Message |",
      "| --- | --- | --- |",
      ($shown[]
        | (.locations[0].physicalLocation // {}) as $where
        | "| \("\($prefix)\($where.artifactLocation.uri // "" | path_of)\(if $where.region.startLine then ":\($where.region.startLine)" else "" end)" | code) | \(.ruleId | code) | \(.message.text // "" | prose) |")
    end;

if .error == true then
  (if ($command == "" or $command == "combined") then "### cargo fallow" else "### cargo fallow \($command)" end),
  "",
  "The run failed with exit code \($exit_code): \(.message | prose)",
  "",
  "- Code: `\(.code // "" | cell)`",
  (if .help then "- Help: \(.help | prose)" else empty end)
else
  .kind as $kind
  | ((.kind // $command) as $title | if ($title == "" or $title == "combined") then "### cargo fallow" else "### cargo fallow \($title)" end),
  "",
  "\(plural(.total_issues // 0; "issue")), exit code \($exit_code).",
  (if (.kind == "mutation" or .kind == "mutants") and .summary.score != null then "", mutants_line else empty end),
  (if .kind == "api" then "", "\(.summary.added // 0) added, \(.summary.removed // 0) removed, \(.summary.changed // 0) changed against \(.summary.base // "the base" | cell)." else empty end),
  (if .kind == "audit" then "", audit_line else empty end),
  "",
  "| Gate | Status | Enforced | Observed |",
  "| --- | --- | --- | --- |",
  gate_rows,
  if .kind == "api" then api_rows
  else findings([$sarif[0].runs[]?.results[]?] | if $kind == "audit" then audit_results else . end) end
end
