### Added

- Each GitHub release has a CycloneDX SBOM for each target,
  `cargo-fallow-<version>-<target>.cdx.json`, with a build provenance
  attestation.

### Fixed

- The GitHub Action installs the release binary on Windows runners. Before, the
  checksum check and the unpack step failed there.
