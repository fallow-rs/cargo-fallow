#!/usr/bin/env bash
set -euo pipefail

# Put a `cargo-fallow` binary on the PATH of the job.
#
# Methods (input `install`):
#   path     use the `cargo-fallow` that is on the PATH already.
#   release  download the binary of a GitHub release, and check its Ed25519
#            signature and its SHA-256.
#   cargo    run `cargo install cargo-fallow` from crates.io.
#   source   run `cargo install --path` on the source of the action ref.
#   auto     path, then release, then source.
#
# Required env: INPUT_INSTALL, and ACTION_PATH or GITHUB_ACTION_PATH (the
#   source of the action ref)
# Optional env: INPUT_VERSION, RUNNER_OS, RUNNER_ARCH, RUNNER_TEMP,
#   GITHUB_PATH, GITHUB_OUTPUT, CARGO_FALLOW_RELEASE_URL,
#   CARGO_FALLOW_DRY_RUN (1: print the install commands and do not run them)

: "${ACTION_PATH:=${GITHUB_ACTION_PATH:?the action path is unknown}}"
: "${INPUT_VERSION:=}" "${RUNNER_OS:=}" "${RUNNER_ARCH:=}"
: "${RUNNER_TEMP:=${TMPDIR:-/tmp}}" "${GITHUB_PATH:=/dev/null}"
: "${GITHUB_OUTPUT:=/dev/stdout}" "${CARGO_FALLOW_DRY_RUN:=0}"
: "${CARGO_FALLOW_RELEASE_URL:=https://github.com/fallow-rs/cargo-fallow/releases/download}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_ROOT="${RUNNER_TEMP}/cargo-fallow-install"
BIN_DIR="${INSTALL_ROOT}/bin"

fail() {
  echo "::error::$1"
  exit 1
}

run() {
  if [ "$CARGO_FALLOW_DRY_RUN" = "1" ]; then
    echo "DRY RUN: $*"
    return 0
  fi
  "$@"
}

# The version of the action ref: the first `version` line of Cargo.toml.
action_version() {
  awk -F '"' '/^version[[:space:]]*=/ { print $2; exit }' "${ACTION_PATH}/Cargo.toml" 2>/dev/null || true
}

# Set VERSION to the version to install. `0.0.0` is the version of a source
# tree that was never released, so it has no release binary and no crates.io
# package. The function runs in the main shell, so `fail` stops the script.
resolve_version() {
  local version="${INPUT_VERSION#v}"
  if [ -z "$version" ]; then
    version="$(action_version)"
  fi
  if [ -n "$version" ] && ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]]; then
    fail "Invalid 'version' input: ${INPUT_VERSION}. Use a version such as 0.1.0."
  fi
  if [ "$version" = "0.0.0" ]; then
    version=""
  fi
  VERSION="$version"
}

target_triple() {
  case "${RUNNER_OS}/${RUNNER_ARCH}" in
    Linux/X64) echo "x86_64-unknown-linux-musl" ;;
    Linux/ARM64) echo "aarch64-unknown-linux-musl" ;;
    macOS/ARM64) echo "aarch64-apple-darwin" ;;
    macOS/X64) echo "x86_64-apple-darwin" ;;
    Windows/X64) echo "x86_64-pc-windows-msvc" ;;
    *) return 1 ;;
  esac
}

# The hash comes from stdin: for a file name with a backslash, as on Windows,
# sha256sum puts a backslash before the hash.
sha256_of() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum < "$1" | awk '{ print $1 }'
  else
    shasum -a 256 < "$1" | awk '{ print $1 }'
  fi
}

# Unpack the zip file `$2` in the folder `$1`. Git Bash on a Windows runner can
# have no `unzip`. The `tar.exe` of Windows also reads zip files.
unpack_zip() {
  if command -v unzip > /dev/null 2>&1; then
    (cd "$1" && unzip -q -o "$2")
  else
    (cd "$1" && "${SYSTEMROOT:-C:\\Windows}/System32/tar.exe" -xf "$2")
  fi
}

# Download, check and unpack one release archive. The names are those of
# .github/workflows/release.yml. Returns 1 when the release has no binary for
# this runner, so `auto` can try the next method. A bad or missing signature,
# a checksum mismatch or a binary of another version stops the job.
install_release() {
  local version="$1" target asset url expected actual binary found
  if [ -z "$version" ]; then
    echo "The action ref has no released version, so it has no release binary."
    return 1
  fi
  if ! target="$(target_triple)"; then
    echo "No release binary for runner ${RUNNER_OS}/${RUNNER_ARCH}."
    return 1
  fi
  asset="cargo-fallow-${version}-${target}.tar.gz"
  if [ "$RUNNER_OS" = "Windows" ]; then
    asset="cargo-fallow-${version}-${target}.zip"
  fi
  url="${CARGO_FALLOW_RELEASE_URL}/v${version}/${asset}"
  if [ "$CARGO_FALLOW_DRY_RUN" = "1" ]; then
    echo "DRY RUN: download ${url} and check ${url}.sig and ${url}.sha256"
    return 0
  fi
  if ! command -v node > /dev/null 2>&1; then
    echo "The runner has no node, so the action cannot check the signature of the release binary."
    return 1
  fi
  # The exit trap also runs after this function returns. Keep the install status if cleanup fails.
  work="$(mktemp -d "${RUNNER_TEMP}/cargo-fallow-release.XXXXXX")" || fail "Could not create the download folder."
  trap 'rm -rf -- "$work" || true' EXIT
  # Only HTTPS, also after a redirect. `file` serves the local release of the tests.
  if ! curl -fsSL --proto '=https,file' --proto-redir '=https' --tlsv1.2 --retry 3 \
    -o "${work}/${asset}" "$url" \
    || ! curl -fsSL --proto '=https,file' --proto-redir '=https' --tlsv1.2 --retry 3 \
      -o "${work}/${asset}.sha256" "${url}.sha256"; then
    echo "No release asset at ${url}."
    return 1
  fi
  if ! curl -fsSL --proto '=https,file' --proto-redir '=https' --tlsv1.2 --retry 3 \
    -o "${work}/${asset}.sig" "${url}.sig"; then
    fail "The release has no signature ${asset}.sig, so the action does not install ${asset}."
  fi
  if ! node "${SCRIPT_DIR}/verify-signature.mjs" "${work}/${asset}" "${work}/${asset}.sig"; then
    fail "The Ed25519 signature of ${asset} is not valid. The action does not install it."
  fi
  expected="$(awk '{ print $1; exit }' "${work}/${asset}.sha256")"
  actual="$(sha256_of "${work}/${asset}")"
  if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    fail "The SHA-256 of ${asset} is ${actual}, but the release lists ${expected:-nothing}."
  fi
  mkdir -p "$BIN_DIR" || fail "Could not make ${BIN_DIR}."
  case "$asset" in
    *.zip) unpack_zip "$work" "$asset" ;;
    *) tar -xzf "${work}/${asset}" -C "$work" ;;
  esac || fail "Could not unpack ${asset}."
  binary="$(find "$work" -type f \( -name cargo-fallow -o -name cargo-fallow.exe \) | head -n 1)"
  if [ -z "$binary" ]; then
    fail "The archive ${asset} has no cargo-fallow binary."
  fi
  # The function runs in a condition, so `set -e` is off here.
  cp "$binary" "$BIN_DIR/" || fail "Could not copy ${binary} to ${BIN_DIR}."
  chmod +x "$BIN_DIR/$(basename "$binary")" || fail "Could not make the binary executable."
  # The signature does not name the version. An older signed archive must not
  # replace the requested version.
  found="$("$BIN_DIR/$(basename "$binary")" --version 2> /dev/null | awk '{ print $2; exit }')"
  if [ "$found" != "$version" ]; then
    rm -f "$BIN_DIR/$(basename "$binary")"
    fail "The binary in ${asset} has version ${found:-unknown}, not ${version}."
  fi
  return 0
}

install_cargo() {
  local version="$1"
  if [ -n "$version" ]; then
    run cargo install --locked --root "$INSTALL_ROOT" --version "$version" cargo-fallow
  else
    run cargo install --locked --root "$INSTALL_ROOT" cargo-fallow
  fi
}

install_source() {
  if [ -n "$INPUT_VERSION" ]; then
    echo "::notice::install: source builds the action ref, so the 'version' input has no effect."
  fi
  run cargo install --locked --root "$INSTALL_ROOT" --path "$ACTION_PATH"
}

# True when cargo-fallow is on the PATH and, with a version input, has that
# version.
path_binary_fits() {
  local found
  command -v cargo-fallow > /dev/null 2>&1 || return 1
  [ -n "$INPUT_VERSION" ] || return 0
  found="$(cargo-fallow --version 2> /dev/null | awk '{ print $2; exit }')"
  if [ "$found" = "${INPUT_VERSION#v}" ]; then
    return 0
  fi
  echo "The cargo-fallow on the PATH has version ${found:-unknown}, not ${INPUT_VERSION#v}."
  return 1
}

main() {
  local method="$INPUT_INSTALL" version used
  resolve_version
  version="$VERSION"
  case "$method" in
    path)
      command -v cargo-fallow > /dev/null 2>&1 \
        || fail "install: path needs cargo-fallow on the PATH, but the PATH has no cargo-fallow."
      used="path"
      ;;
    release)
      install_release "$version" || fail "install: release found no binary. Use install: source or install: cargo."
      used="release"
      ;;
    cargo)
      install_cargo "$version"
      used="cargo"
      ;;
    source)
      install_source
      used="source"
      ;;
    auto)
      if path_binary_fits; then
        used="path"
      elif install_release "$version"; then
        used="release"
      else
        echo "Building cargo-fallow from the source of the action ref."
        install_source
        used="source"
      fi
      ;;
    *)
      fail "Invalid 'install' input: ${method}. Use auto, path, release, cargo or source."
      ;;
  esac

  if [ "$used" != "path" ]; then
    echo "$BIN_DIR" >> "$GITHUB_PATH"
    export PATH="${BIN_DIR}:${PATH}"
  fi
  echo "method=${used}" >> "$GITHUB_OUTPUT"
  if [ "$CARGO_FALLOW_DRY_RUN" != "1" ]; then
    echo "cargo-fallow: $(cargo-fallow --version) (install: ${used})"
  fi
}

main
