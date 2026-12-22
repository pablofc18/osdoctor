# Output

The schemas are documented for users in the README ("JSON output schema", "Exit codes"); this page is what must stay stable and how it is guarded.

## The public interface

These are relied on by scripts and must not change without a deliberate, announced decision:

- check IDs and group names;
- the JSON escaping: `json_escape` keeps the short escapes `\n`, `\r`, `\t`, `\b` and `\f` and writes every other C0 control, DEL and C1 (U+0080 to U+009F) as `\u00XX`, so the output stays valid and parses to the same text but holds no raw control byte; invisible and text-reordering characters are written as `\uXXXX` too (a surrogate pair above U+FFFF);
- the JSON layout: 2-space indent, key order `status`, `summary`, `groups`, then `name` and `checks`, then `id`, `status`, `message`, `detail`, `explain`; `detail` only when non-empty; `explain` only with `--explain` and only on WARN/FAIL rows;
- the `osdoctor checks --json` shape `{"checks": [{"id", "group", "description"}]}`;
- exit codes: 0 clean, 1 warnings, 2 failures (or any warning under `--strict`), 3 usage, no checks run, or internal error (an argument that is not valid UTF-8 is a usage error, never a panic);
- the JSON `status` is the worst status present and ignores `--strict`.

Adding a new optional JSON key is compatible; renaming, reordering or removing one is not. The version 1 JSON Schema documents for [reports](../schemas/report-v1.schema.json) and [listings](../schemas/checks-v1.schema.json) allow additional properties. They describe the shape of actual CLI output, not ordering or cross-field invariants. A scan that runs no checks has no report and exits 3.

## Text report

- Color only when stdout is a terminal and `NO_COLOR` is unset; `render_text` takes color as a parameter so it is testable.
- Details and explanations wrap at 80 columns with a 6-space indent; a word longer than the line stays whole, and line breaks inside a detail are kept.
- Each row's message and each line of its detail pass through `util::strings::printable` in `render_text`: every control character (C0, DEL and C1) and every invisible or text-reordering character becomes `?`, so text from a config, a file name or a program cannot send a terminal escape such as OSC 52 or read differently from what it holds ([`decisions.md`](decisions.md) has the emoji exceptions). The line breaks a check put in a detail are kept. Explanations are fixed text and are not filtered.
- Status symbols are `✓`, `!`, `✗`, `-`.

## Writers

- `output::write_stdout` is the only stdout writer. A closed pipe is success; any other write error is exit 3.
- `output::write_stderr` is the only stderr writer; errors are `osdoctor: <message>`. It filters each line through `printable` too, because messages echo config text and arguments; the line breaks stay.
- On a config or usage error, or when no checks run, nothing is written to stdout, so `--json` consumers never parse a partial report. A SKIP row is a check result and does not trigger the empty-scan error.

## Golden files

[`examples/sample-output.json`](../examples/sample-output.json) and [`examples/sample-output.txt`](../examples/sample-output.txt) are both documentation and test fixtures: [`tests/json_golden.rs`](../tests/json_golden.rs) and [`tests/text_golden.rs`](../tests/text_golden.rs) render the results in [`tests/common/mod.rs`](../tests/common/mod.rs) and compare byte for byte.
A wording or layout change updates all three in the same change, and the README example with them.
