# Output

The schemas are documented for users in the README ("JSON output schema", "Exit codes"); this page is what must stay stable and how it is guarded.

## The public interface

These are relied on by scripts and must not change without a deliberate, announced decision:

- check IDs and group names;
- the JSON layout: 2-space indent, key order `status`, `summary`, `groups`, then `name` and `checks`, then `id`, `status`, `message`, `detail`, `explain`; `detail` only when non-empty; `explain` only with `--explain` and only on WARN/FAIL rows;
- the `osdoctor checks --json` shape `{"checks": [{"id", "group", "description"}]}`;
- exit codes: 0 clean, 1 warnings, 2 failures (or any warning under `--strict`), 3 usage or internal error;
- the JSON `status` is the worst status present and ignores `--strict`.

Adding a new optional JSON key is compatible; renaming, reordering or removing one is not.

## Text report

- Color only when stdout is a terminal and `NO_COLOR` is unset; `render_text` takes color as a parameter so it is testable.
- Details and explanations wrap at 80 columns with a 6-space indent; a word longer than the line stays whole, and line breaks inside a detail are kept.
- Status symbols are `✓`, `!`, `✗`, `-`.

## Writers

- `output::write_stdout` is the only stdout writer. A closed pipe is success; any other write error is exit 3.
- `output::write_stderr` is the only stderr writer; errors are `osdoctor: <message>`.
- On a config or usage error nothing is written to stdout, so `--json` consumers never parse a partial report.

## Golden files

[`examples/sample-output.json`](../examples/sample-output.json) and [`examples/sample-output.txt`](../examples/sample-output.txt) are both documentation and test fixtures: [`tests/json_golden.rs`](../tests/json_golden.rs) and [`tests/text_golden.rs`](../tests/text_golden.rs) render the results in [`tests/common/mod.rs`](../tests/common/mod.rs) and compare byte for byte.
A wording or layout change updates all three in the same change, and the README example with them.
