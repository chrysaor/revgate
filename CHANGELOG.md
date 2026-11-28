# Changelog

This file lists the notable changes in each release. The format follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the version numbers follow [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Added

- `compare` reads SERVER spans of two revisions from IMBH and returns `pass`, `regression`, or `inconclusive` with exit codes 0, 1, and 3.
- `schema compare` prints the JSON Schema of the `compare` output.
- `scripts/verify-imbh.sh` checks `compare` against a real `imbhd` 0.9.0.
