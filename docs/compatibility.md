# Compatibility and release proof

[Tracking issue](https://github.com/chrysaor/revgate/issues/136) · [Command contracts](usage.md) · [Schemas](../schema) · [Test layers](testing.md)

## v0.11.x compatibility

Keep the default v0.6 and v0.7 compare paths and their field meanings. The release number is independent of the schema versions below. A stable public Rust API and a v1 deprecation window remain open decisions. Pin crate consumers to an exact version. [Security fixes](../SECURITY.md#supported-versions) go to the latest release.

Document planned removals in the changelog. Upgrade readers before producers, retain original evidence and compare both readers on the same inputs. Stop promotion on an unsupported version or inconsistent verdict. Roll back the binary, policy and inputs together if compatibility checks fail.

| Surface | Contract and upgrade rule |
| --- | --- |
| CLI | Pin the executable, flags, feature set and explicit JSON output. Keep stderr and human rendering outside machine parsing. Compare defaults, SQL, parameters, text and JSON have [goldens](../tests/golden.rs). |
| Exit codes | Compare 0 pass, 1 regression, 2 arguments, 3 inconclusive, 4 query failure, 5 report I/O. Other commands also use 6 trace missing, 7 cluster failure and 8 incomplete send. Only an evaluated pass with exit 0 and complete mandatory evidence authorizes promotion. |
| JSON | Select the explicit schema for compare, doctor, revisions, send or trace v1. Validate field types and recognized statuses. Reject missing required fields and unknown versions. |
| Policy v1 | Opt-in. Retain the resolved policy fingerprint, route overrides and required/advisory roles. Validation alone cannot pass a rollout. |
| Pipeline v2 | Pin the independent plan, source inventory, closed window and response/completion records. A v2 snapshot starts with its window, profile, route, revision and ns unit. Preserve the original header and events. Recapture after incompatible changes. Capture success is a receipt. |
| Action | Pin a reviewed commit and its version/checksum pair. Treat action execution, compare exit code and status separately. Verify the downloaded executable. The v0.11.2 tag selects 0.11.1. Pin the post-release Action commit for 0.11.2. The v0.11.1 tag selects 0.11.0. Pin the post-release Action commit for 0.11.1 to reject overflowing metric totals. The v0.11.0 tag selects 0.9.0. The v0.9.0 tag selects 0.8.0. [The guarded Action](https://github.com/chrysaor/revgate/commit/9ffc275db38e702033750018c13e5fab25849412) selects 0.9.0 and checks success reports. |
| MCP | Use initialized 2025-11-25 sessions or the stateless 2026-07-28 metadata protocol. Negotiate again on restart. Discover tools and their schemas. Reject errors and unsupported revisions. |

## Evidence and permissions

| Tested path | Versions and scope | Access |
| --- | --- | --- |
| [kind journeys](../scripts/verify-kind) | Kubernetes 1.35.8 and 1.37.0, existing Job and Deployment | Compare needs no Kubernetes token with explicit revisions. For discovery grant scoped Deployment get and ReplicaSet list. Reserve Deployment update for gate on the intended resource. |
| [Controller results](../scripts/verify-results) | Kubernetes 1.36.4, Argo Rollouts 1.10.2, Flagger 1.45.0, synthetic results with real Service requests | Isolate the publisher and controller credentials. See [trust boundary](rollouts.md#trust-boundary). |
| [Trace stores](../scripts/verify) | IMBH 0.9.0, ClickHouse 26.10.12.13, Collector 0.165.0, Tempo 3.1.1 | Limit IMBH to query, ClickHouse to SELECT on telemetry and Tempo to search and trace reads. |
| [Counters](../scripts/check-profiles.py) | Prometheus 3.5.0, Thanos 0.39.2, VictoriaMetrics cluster 1.122.0 and Mimir 2.17.0. [Fixed windows](../tests/prometheus.rs) replay Prometheus and ClickHouse fixtures. | Restrict queries to the intended tenant and telemetry series. Require independent completeness and reject partial responses. |

For offline inputs grant read-only access to specific files. Separate the snapshot writer. Keep secrets out of reports. None of these tests certifies another deployment, distribution or version.

## Upgrade and rollback

Run `scripts/check-upgrade.sh` on Linux x86_64, Linux arm64 or macOS arm64. The [matrix](../.github/workflows/compatibility.yml) installs pinned archives via the Action installer, runs four goldens per step and replays identical requests through three local HTTP adapters. Compare the old executable, current default and candidate against frozen evidence. Restore the previous binary, policy and compatible inputs together if any result changes unexpectedly. Never reuse a promotion receipt. Block release for any unresolved promotion-safety regression.

On macOS arm64 a process-cold run against 200 local spans gave the following results. Subsequent timings cover 30 fresh CLI processes. Disk caches were left intact. Peak RSS is the child-process high water mark through the pass cases. These numbers exclude installation, backend ingestion and cluster startup.

| Archive | First verdict ms | Median ms | p95 ms | Peak bytes |
| --- | ---: | ---: | ---: | ---: |
| 0.6.0 | 4.36 | 3.13 | 3.24 | 5,292,032 |
| 0.7.0 | 4.71 | 3.17 | 3.40 | 5,521,408 |
| 0.8.0 | 4.73 | 3.28 | 3.73 | 5,701,632 |
| 0.7.0 rollback | 5.13 | 3.34 | 4.07 | 5,505,024 |

The [replay check](../scripts/check-compat.py) enforces generous shared-runner ceilings of 2 s first verdict, 500 ms p95 and 128 MiB peak. It also checks regression, missing samples and malformed evidence. Run it against a release build with `python3 -I scripts/check-compat.py target/release/revgate`.

## Release integrity

1. Require green checks and a reviewed release commit. Tag that exact commit. Run the package check in a clean checkout. The [crate verifier](../scripts/check-crate.py) compares VCS identity, manifest, lockfile, source and schemas.
2. The [tag workflow](../.github/workflows/release.yml) stages a draft. Each target verifies its archive checksum and replay, inventories Cargo.lock in SPDX and verifies GitHub attestations for the repository, workflow, tag and source digest before upload. The lock inventory includes optional and development dependencies. It cannot identify exactly which packages were linked. Require all targets before publication.
3. Download each asset and verify its checksum, provenance and SPDX binding again using the workflow commands. Publish the crate from the same clean tag checkout. Compare the registry checksum with the downloaded crate, then run `python3 -I scripts/check-crate.py path/to/revgate-VERSION.crate VERSION` at that commit. Update Action pins in a reviewed PR and rerun the install matrix.

Historical v0.8.0 has checksums and no attached SBOM. The registry archive SHA-256 is `dcb906b39f5d94072ffe58f5af6814369683c061eeea8eb3d9cd0e6a9bf1d616`. Its VCS commit `c49b74d` and squash tag commit `5b2afd0` share tree `21028861bb75675fe916216c70f32ff7e33d135c`. This historical comparison does not satisfy the new exact-commit requirement. [The v0.9.0 release](https://github.com/chrysaor/revgate/actions/runs/50977284373) passed archive provenance and SPDX verification for all three targets. The downloaded registry crate matched the index checksum and tag commit `658551ca5e63f050e53e6d658cb8cad5dbf09300`.

[The v0.11.0 release](https://github.com/chrysaor/revgate/actions/runs/51148684994) verified the archives and SPDX attestations for all three targets. The registry package matched tag commit `c2f4a6ad0246ddf7cc4ebb5bd1f725d5023d4d56` and index SHA-256 `cd75f4f4d873b9ace34a7eaff4c94070f68b29aef82040a83ff1cf15eca90b39`.

[The v0.11.1 release](https://github.com/chrysaor/revgate/actions/runs/51244729360) verified all three archives and SPDX attestations. The registry package matched tag commit `f5f4304a4a3797adbe6fa33020b5b898bfbc3c01` and index SHA-256 `1960ff0b9fa83508385cf19dce295a36e132ff6357b734a08a9c5b563acae0c0`.

[The v0.11.2 release](https://github.com/chrysaor/revgate/actions/runs/51406653903) verified all three archives and SPDX attestations. The registry package matched tag commit `75f81094e47a927b1d852971a0d991ec4c655937` and index SHA-256 `f77daa81108d22cf944637bf110476d96328cd8e93c1a9525fb16f6d628ea321`.
