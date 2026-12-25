#!/bin/sh
# Print one hint line for a tool that a git hook step did not find.
# hk.pkl calls this script. mise.toml pins the version of each tool, and the
# Quality gates section in CONTRIBUTING.md names the tools.
tool="$1"
echo "${tool} not found; install ${tool} (see the Quality gates section in CONTRIBUTING.md)" >&2
