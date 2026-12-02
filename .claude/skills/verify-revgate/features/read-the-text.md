# Read the text output

A person who runs `revgate compare`, `revisions`, `doctor`, `trace`, or `send` at a terminal gets the report as text: the status first, tables of the values, and the next commands filled with the values of the run. A pipe still gets JSON. `--output text` and `--output json`, or `REVGATE_OUTPUT`, choose one. The text shows only values that the JSON holds, and the exit code is the same.

## Sub-features

- `text-compare-pass`, `text-compare-regression`, `text-compare-inconclusive`, and `text-compare-query-failed` show every value of the `compare` report, and the next command of the regression and the inconclusive verdict runs.
- `clickhouse-text-compare-regression` shows the same values from ClickHouse, with `--store clickhouse --clickhouse-url` in the next command and no password anywhere in the evidence.
- `text-revisions` fills the next `compare` with the last two revisions and the smaller count, and that command runs. `text-revisions-none` suggests `doctor`.
- `text-doctor-failed` names each failed check, what to fix, and its trace IDs, and its next `trace` runs. `text-doctor-ok` suggests `revisions`.
- `text-trace-hostile`, `text-trace-truncated`, and `text-trace-not-found` draw the tree of a trace, say when the view was cut, and replace every hidden character in the text that the app wrote.
- `text-send` and `text-send-unreachable` show the counts, the statuses of each revision, the evidence, and the error.
- `terminal-compare-regression` and `terminal-trace-hostile` run on a pseudo-terminal without `--output`: the status word is colored, `NO_COLOR=1` and `TERM=dumb` remove the color, the stderr progress lines come first, and `--output json` still writes JSON.

## How to get to it (user POV)

- Run any of the five commands in a terminal, or add `--output text` to write the text into a pipe or a file without color.
- Add `--output markdown` to get the same text in a code fence under the status in bold. `cargo test markdown` holds it: the fence is never closed by a value, and the text inside equals `--output text`.

## Driving it with scripts/verify

Preconditions:

- `scripts/verify launch` printed its ready lines, and `python3` is on the path.

- **Against the real servers.** Run `scripts/verify journeys`. Each `text-` and `terminal-` line reads `PASS`. Each journey directory holds `json/` and `text/` with the files of each run, `text/stdout.txt` with the text, and `check.txt` with one line per value that `scripts/check-text.py` compared. A `terminal-` journey has its own `check.txt` and adds `terminal-color.txt`, `terminal-no-color.txt`, and `terminal-dumb.txt` to the directory of its `text-` journey, whose `text/` it compares with.
- **By hand.** Run `target/debug/revgate compare ... --imbh-url http://127.0.0.1:14319` in a terminal, then the same command with `| cat`. The first shows text, the second JSON.
- **In the tests.** Run `cargo test -- text:: terminal::`.

## Gotchas

- `schema` ignores the terminal and always prints JSON.
- A next command repeats only values from the command line. Run it in the same shell, so the `REVGATE_*` variables that the first command read reach it too.
- A `--clickhouse-url` next command needs the ClickHouse user and password in the environment, so `scripts/check-text.py` runs only the next commands of the `imbhd` journeys.
