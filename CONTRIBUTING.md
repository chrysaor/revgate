# Contributing to revgate

This guide covers the rules every change follows and the commands that check them. [docs/design.md](docs/design.md) covers what the CLI does, and [docs/architecture.md](docs/architecture.md) covers how the code is organized.

## Before you start

If something is unclear, open an issue and ask. A question is welcome before any code. So is a report that `compare` returned a wrong verdict, even without a fix.

The most useful contribution right now is a report of how `compare` judges a real service, especially one with a collector or a sampler between the app and IMBH.

## Check a change

Run one command before you send a pull request:

```sh
scripts/check.sh
```

The script runs `cargo fmt --check`, the comment check, the architecture check, `cargo clippy`, and `cargo test`, for the crate, the offline companion in `report` and the sample app in `examples/checkout`. It also lints the crate without its default `tls` feature and runs the test of that build. It runs `scripts/check-action.py`, the tests of the GitHub Action in `action.yml`, which need Python 3, `curl`, and `tar`. CI runs the same script on Linux and macOS, and checks that the crate builds with Rust 1.95.

Start a change with a test that fails, and see it fail before you change the code. [docs/testing.md](docs/testing.md) says where the test goes.

Then check that the tests notice a change in the code. It needs cargo-mutants 27.1.0, which `cargo install cargo-mutants --version 27.1.0 --locked` installs:

```sh
scripts/mutants.sh
```

The script must report zero missed mutants. CI selects changed lines for ordinary source PRs and main pushes and runs the full suite nightly and before releases as described in [Mutation tests](docs/testing.md#mutation-tests).

A new dependency must pass `cargo deny check`, which `cargo install cargo-deny --version 0.20.2 --locked` installs. `deny.toml` lists the allowed licenses.

For a change to the SQL, to row parsing, or to TLS, also run the check against a real `imbhd`. It needs Docker, Python 3, and `openssl`:

```sh
scripts/verify all
```

For a change to the sample app, to `deploy/kind/`, or to anything about revisions and rollouts, run the reproduction test on kind. It needs Docker, Python 3, and kind v0.33.0, and no `kubectl` on the host. It creates a cluster named `revgate-kind`, runs the journeys, and deletes the cluster:

```sh
REVGATE_KIND_K8S=1.37.0 scripts/verify-kind all
REVGATE_KIND_K8S=1.35.8 scripts/verify-kind all
```

CI runs both.

For a change to the Java agent example or Collector enrichment, run `scripts/verify-kind collector` separately. The **Java and Collector integration** workflow also supports manual runs. The default Rust rollout jobs do not build Spring Boot.

## Rules

- Everything in the repository is English: code, docs, commit messages, and pull request text.
- A comment informs and never excuses. Write no `TODO`, no "for now", no "workaround", and no note about what someone could add later. When code needs an excuse, change the code. The only comments are `///` and `//!` documentation in `src/` that state a fact, such as the help text of a flag. Reasons go in `docs/` or in the commit message.
- The code has a functional core and an imperative shell. `src/domain.rs`, `src/verdict.rs`, and `src/report.rs` do no I/O and import no shell module. `scripts/check-architecture.sh` enforces this.
- Arguments are parsed and validated once, in `src/cli.rs`. Code past that point trusts its types.
- Every verdict rule is a pure function with a unit test.
- A test asserts what a user of the CLI can observe: the JSON object, the exit code, and the request that `imbhd` receives.
- A change to the output of `compare` updates `schema/compare.v1.json` and `docs/design.md` in the same pull request. A change to the meaning of a field or a status raises `schema_version`.
- A new dependency needs a reason in the pull request. The CLI is synchronous and does not use an async runtime.

## Commits and pull requests

- Write the title as `type(scope): subject`, such as `fix(verdict): count a repeated span once`.
- Keep a pull request to one purpose. Fill in the pull request template.
- Add a line to `CHANGELOG.md` when a user can see the change.

## Work with an AI agent

The maintainer builds this project with [pstack](https://github.com/cursor/plugins/tree/main/pstack), a set of engineering skills for Cursor and Claude Code. You do not need pstack to contribute.

- `CLAUDE.md` holds the project rules that an agent loads.
- `.claude/skills/verify-revgate/` tells an agent how to drive the CLI against a real `imbhd` and what counts as proof.
- `.claude/settings.json` registers the pstack plugin for Claude Code. Claude Code asks before it installs the plugin.
- With pstack installed, start a task with `/pstack:poteto-mode`.

You are responsible for a change that an agent wrote. Read the diff and run `scripts/check.sh` before you send it.

## License of contributions

The project is licensed `MIT OR Apache-2.0`. A contribution that you submit is licensed the same way, as the README states.

## Releasing

Only a maintainer releases.

1. Set the version in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and move the Unreleased section of `CHANGELOG.md` under the version and the date.
2. Review the tests of the release, as [Test review before a release](docs/testing.md#test-review-before-a-release) describes. Fix each defect it finds in the same pull request or in one that merges first, and write the result in the description of the release pull request.
3. Merge that change, then push the tag `v<version>` on `main`.
4. The `release` workflow requires a successful full mutation run on the tag, checks that the tag matches the crate version, creates the GitHub release, and attaches one archive and its SHA-256 for each of `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin`.
5. Run `cargo publish --locked`. crates.io never removes a published version, so do this last.
6. Add the SHA-256 of each archive to the table in `action/install.sh`, set the default `version` of `action.yml` to the release, and check each hash against the `.sha256` file of the release and the hash that the build log of the `release` workflow printed. Until that change merges, the action installs the release before.

Start the `release` workflow by hand to build the archives without a release.
