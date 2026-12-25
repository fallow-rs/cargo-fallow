# Put $prefix in front of each artifact path of a SARIF log.
#
# cargo-fallow writes each path relative to the workspace root. Code scanning
# reads a relative path from the repository root, so a workspace in a
# subfolder needs the path of that folder in front. The uri of the log is
# already percent-encoded, so only the prefix gets the encoding.

# A path as a SARIF uri: each byte outside the unreserved set is
# percent-encoded, and each `/` stays.
def uri_of: split("/") | map(@uri) | join("/");

(.. | objects | select(.artifactLocation.uri? | type == "string") | .artifactLocation.uri) |= (($prefix | uri_of) + .)
