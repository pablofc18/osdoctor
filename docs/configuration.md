# Configuration

The file format and every key are documented for users in the README ("Configuration") and in [`man/osdoctor.1`](../man/osdoctor.1); [`examples/config.toml`](../examples/config.toml) is the sample, and a test parses it so it cannot rot.
This page is how [`src/config.rs`](../src/config.rs) behaves.

## Finding the file

- `--config PATH` reads exactly that file; a missing file is an error. `--config` given twice is a usage error.
- Otherwise `$XDG_CONFIG_HOME/osdoctor/config.toml`, falling back to `~/.config/osdoctor/config.toml`. Only a file that does not exist means defaults; a directory, a permission error or invalid UTF-8 is an error.
- The file must be a regular file or a character device (`/dev/null`): a directory, FIFO, socket or other file type is refused without being opened, so a FIFO cannot hang the run. This includes anonymous pipes: `--config <(...)` and `--config /dev/stdin` fed by a pipe are refused. At most 1 MiB is read; a larger file is an error (a real config is a few hundred bytes).
- `--config /dev/null` forces the defaults.
- `help`, `version` and `checks` never read the config.

## Validation

- Unknown tables and keys are rejected through serde's `deny_unknown_fields`.
- Check IDs under `[checks]` must be in the `CHECKS` registry.
- A fail threshold must not exceed its warn threshold; `0` disables a level; the arithmetic saturates.
- Errors start with the file path and name the line when it is known: `osdoctor: <path>: <reason> at line N` (TOML syntax errors use the toml crate's own message, which shows the line). They go to stderr, the exit code is 3, and nothing is written to stdout.

## Order of application

1. `off` in `[checks]`: the check does not run and is not reported.
2. `--only`: only the named checks run; a check the config turns off stays off. Each such check is named on stderr (`osdoctor: check "ID" is turned off in <path> and is not run`); when none of the named checks is left to run, the exit code is 3 and nothing is written to stdout.
3. The checks run with the configured thresholds.
4. `warn` and `fail` modes rewrite results that are already WARN or FAIL. OK and SKIP rows are never changed, and the explanation stays the same.
5. `--strict` is applied last, to the exit code only: under it a WARN exits 2. It does not change the JSON `status`.

A group whose checks are all off disappears from the report. If the selected group command or full scan runs no checks, it exits 3 with an explanation on stderr and nothing on stdout. A check that runs and returns SKIP is still a result.
