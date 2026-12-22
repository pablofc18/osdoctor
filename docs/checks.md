# Checks

The list of checks, their groups and one-line descriptions is the `CHECKS` registry in [`src/checks/mod.rs`](../src/checks/mod.rs); `osdoctor checks` prints it.
The README's checks table is the user-facing version, with thresholds and SKIP conditions.

## How a check reports

A check appends exactly one `CheckResult` per run, unless it is turned off or not selected, in which case it appends nothing.

| Status | Meaning | Constructor |
| --- | --- | --- |
| OK | The thing looked at is healthy | `CheckResult::new` |
| SKIP | The check does not apply on this host (no Hyprland, no pacman, no user session), or it is retired and its ID kept (`hyprland-binds`) | `CheckResult::new` |
| WARN | Something deserves attention but the system works | `CheckResult::problem` |
| FAIL | Something is broken | `CheckResult::problem` |

- `message` is one short line; `detail` is optional extra context, built with the bounded `Detail` accumulator or capped lists, and wrapped by the text renderer.
- A tool that cannot be found is SKIP. A tool that times out is WARN. A tool that fails in an unexpected way is WARN with what is known, never "no problems found".
- A scan that could not read its input (for example a Waybar include) must not report OK.
- A path that did not answer in time is WARN (`unanswered_result`), never "not found" or SKIP.
- Every distinct WARN/FAIL situation has its own explanation: what it means, the likely cause and what to look at, in one to three plain English sentences, ASCII only, with any risky action stated with its safety condition first.

## Adding or changing a check

A check ID is public: scripts, configs and `--only` use it. Never rename or remove one without the maintainer's approval.

Adding a check touches all of these in the same change:

1. The check function in its group module, gated on `cfg.enabled(id)`, with an explanation for each WARN/FAIL situation.
2. An entry in `CHECKS` ([`src/checks/mod.rs`](../src/checks/mod.rs)), in report order, one argument per line. Update the array length and the per-group row counts asserted in `run_all_emits_four_groups_in_order`.
3. Unit tests that drive every situation, including that each WARN/FAIL carries an explanation. Use fixtures in temp dirs and fake environments, never the host's real state.
4. A new threshold goes in `[thresholds]` in [`src/config.rs`](../src/config.rs) with its validation, in [`examples/config.toml`](../examples/config.toml) (a test parses it), and in the README and man page configuration sections.
5. [`tests/common/mod.rs`](../tests/common/mod.rs) sample results, [`examples/sample-output.txt`](../examples/sample-output.txt) and [`examples/sample-output.json`](../examples/sample-output.json) (the golden tests compare them byte for byte), and the README example output.
6. The README checks table, the README example, and the man page [`man/osdoctor.1`](../man/osdoctor.1). No test checks the README or the man page against the registry, so this is on the author.

A check never needs root, never writes anything, runs subprocesses only through `run_capture` with a fixed argument list, and caps everything it reads from user files.
