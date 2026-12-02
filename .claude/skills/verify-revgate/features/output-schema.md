# Output schema

`revgate schema compare` and `revgate schema revisions` print the JSON Schema of the object that each command writes. Every object that a command writes has exactly the fields that its schema requires for its status.

## Sub-features

- `schema-compare` prints the bytes of `schema/compare.v1.json`.
- `schema-revisions` prints the bytes of `schema/revisions.v1.json`.
- `schema-shapes` gives `pass` and `regression` a `delta_pp`, gives `inconclusive` a `reason` and no `delta_pp`, and gives `query_failed` only an `error`.

## How to get to it (user POV)

- Run `revgate schema compare` or `revgate schema revisions`.

## Driving it with scripts/verify

Preconditions:

- `target/debug/revgate` is built.

- **Schema text.** Run `scripts/verify journeys`. The lines `PASS  schema-compare` and `PASS  schema-revisions` appear.
- **Shapes against the real server.** Run `scripts/verify journeys`, then read `stdout.json` in the directories `compare-pass`, `compare-inconclusive`, and `compare-regression` under the evidence path that the command prints. Compare the keys of each object with the `required` list of the matching branch in `schema/compare.v1.json`.
- **Shapes in the tests.** Run `cargo test --test compare --test revisions`. The tests check every output against its schema.

## Gotchas

- A change to a field changes `schema/compare.v1.json`, `docs/design.md`, and the examples in `README.md` and `docs/usage.md` together.
- `schema_version` rises only when a field or a status changes meaning.
