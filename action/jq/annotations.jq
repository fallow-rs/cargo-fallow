# Workflow commands for the results of a cargo-fallow SARIF log.
#
# Input: a SARIF 2.1.0 log. Arguments: $max (the most lines to write) and
# $prefix (the path from the repository root to the workspace root, with a
# trailing `/`, or an empty string).
#
# The SARIF log is the one location contract that each command shares, so
# one filter serves each command.

def data_escape: gsub("%"; "%25") | gsub("\r"; "%0D") | gsub("\n"; "%0A");
def property_escape: data_escape | gsub(":"; "%3A") | gsub(","; "%2C");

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

# GitHub shows a limited number of annotations of each level for a step, so
# the errors come first.
def rank: {"error": 0, "warning": 1}[.level // "warning"] // 2;

def command_of($level):
  if $level == "error" then "error"
  elif $level == "warning" then "warning"
  else "notice"
  end;

[.runs[]?.results[]?]
| sort_by(rank)
| .[0:($max | tonumber)][]
| (.locations[0].physicalLocation // {}) as $where
| ($where.region // {}) as $region
| [
    (if $where.artifactLocation.uri then "file=" + (($prefix + ($where.artifactLocation.uri | path_of)) | property_escape) else empty end),
    (if $region.startLine then "line=\($region.startLine)" else empty end),
    (if $region.startColumn then "col=\($region.startColumn)" else empty end),
    (if $region.endLine then "endLine=\($region.endLine)" else empty end),
    ("title=" + ("cargo-fallow " + (.ruleId // "finding") | property_escape))
  ] as $properties
| "::\(command_of(.level // "warning")) \($properties | join(","))::\(.message.text // "" | data_escape)"
