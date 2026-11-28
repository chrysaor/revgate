# Output schema

`revgate schema compare` prints the JSON Schema of the object that `compare` writes. Every object that `compare` writes has exactly the fields that the schema requires for its status.

## Sub-features

- `schema-compare` prints the bytes of `schema/compare.v1.json`.
- `schema-shapes` gives `pass` and `regression` a `delta_pp`, gives `inconclusive` a `reason` and no `delta_pp`, and gives `query_failed` only an `error`.

## How to get to it (user POV)

- Run `revgate schema compare`.

## Driving it with scripts/verify

Preconditions:

- `target/debug/revgate` is built.

- **Schema text.** Run `scripts/verify journeys`. The line `PASS  schema-compare` appears.
- **Shapes against the real server.** Run `scripts/verify journeys`, then read `stdout.json` in the directories `compare-pass`, `compare-inconclusive`, and `compare-regression` under the evidence path that the command prints. Compare the keys of each object with the `required` list of the matching branch in `schema/compare.v1.json`.
- **Shapes in the tests.** Run `cargo test --test compare`. The tests compare the keys of every output with the schema.

## Gotchas

- A change to a field changes `schema/compare.v1.json`, `docs/design.md`, and the README example together.
- `schema_version` rises only when a field or a status changes meaning.
