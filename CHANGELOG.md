# Changelog

This file lists the notable changes in each release. The format follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the version numbers follow [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).

## Unreleased

### Added

- `compare` reads SERVER spans of two revisions from IMBH and returns `pass`, `regression`, or `inconclusive` with exit codes 0, 1, and 3.
- `schema compare` prints the JSON Schema of the `compare` output.
- `scripts/verify all` checks `compare` against a real `imbhd` 0.9.0.
- `examples/checkout` is a sample app that records the spans `compare` reads with the OpenTelemetry Rust SDK, and `deploy/kind/demo.yaml` deploys it with `imbhd`.
- `scripts/verify-kind all` runs the reproduction test on kind with Kubernetes 1.37.0 or 1.35.8: pass, regression, inconclusive, and a paused rollout with a resent span.

### Fixed

- `compare` ends within `--timeout`. It used to poll for the whole timeout, so starting and exiting the process came on top of it. Polling now stops a tenth of the timeout, at most 250 ms, before the end.
