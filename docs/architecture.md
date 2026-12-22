# Architecture

osdoctor is one crate with a library ([`src/lib.rs`](../src/lib.rs)) and a thin binary ([`src/main.rs`](../src/main.rs)) that calls `cli::run_os` and exits with its code.
The library exists so the integration tests under [`tests/`](../tests/) can call the renderers directly.

## Modules

| Module | Owns |
| --- | --- |
| [`model.rs`](../src/model.rs) | `CheckStatus`, `CheckResult`, `Summary`, `summarize`, `exit_code`, `overall_status`, `VERSION` (from Cargo) |
| [`cli.rs`](../src/cli.rs) | argument parsing, the usage text, command dispatch, the exit code |
| [`config.rs`](../src/config.rs) | loading, validating and applying the TOML config |
| [`checks/mod.rs`](../src/checks/mod.rs) | the `CHECKS` registry and the group runners in report order |
| [`checks/system.rs`](../src/checks/system.rs) | kernel, modules, root and `/boot` space, `/tmp`, memory; syscalls and `/proc` only, never a subprocess |
| [`checks/coredumps.rs`](../src/checks/coredumps.rs) | recent crashes for the System group through `coredumpctl`, kept apart so `system.rs` never runs a subprocess |
| [`checks/timesync.rs`](../src/checks/timesync.rs) | clock synchronization for the System group: the kernel's reading through `adjtimex(2)`, and only when the clock is not synchronized the time sync services through `systemctl show`; never systemd-timedated |
| [`checks/services.rs`](../src/checks/services.rs) | failed system and user units through `systemctl`, and the PipeWire audio units through `systemctl --user show`; `services_sdbus.rs` is the optional sd-bus backend for the failed units |
| [`checks/packages.rs`](../src/checks/packages.rs) | pacman lock, log, orphans, `.pacnew`/`.pacsave`, days since the last full upgrade from the end of `pacman.log`; `packages_alpm.rs` is the optional libalpm backend |
| [`checks/desktop/`](../src/checks/desktop/) | `mod.rs`: Wayland, Hyprland socket and `hyprctl configerrors`; `hypr.rs`: exec binds through `source =` includes; `waybar.rs`: scripts in Waybar command fields; `portal.rs`: the portal units through `systemctl --user show`, never the portals themselves |
| [`output/`](../src/output/) | `text.rs` and `json.rs` renderers, and the only functions that write to stdout and stderr |
| [`util/exec.rs`](../src/util/exec.rs) | the one way to run a subprocess: no shell, stdin `/dev/null`, capture limit, deadline, process-group kill |
| [`util/fs.rs`](../src/util/fs.rs) | access predicates, PATH lookup, `~` and XDG resolution, byte-bounded file reads, glob; every call that touches a path runs under a deadline |
| [`util/shell.rs`](../src/util/shell.rs) | static inspection of `sh -c` strings: which program a command line would launch |
| [`util/strings.rs`](../src/util/strings.rs) | JSON escaping, the filter `printable` for control and invisible characters, `$VAR` expansion, the bounded `Detail` accumulator, capped unique lists |

## One run

1. `cli::run_os` rejects an argument that is not valid UTF-8 (the program path excepted) with exit 3, then `cli::run` parses the arguments. `help`, `version` and `checks` return before the config is read, so they work even when the config is broken.
2. `--only` IDs are validated against the registry and against the command's group.
3. `Config::load` reads the explicit `--config` path or the default XDG path; any error ends the run with exit 3 and nothing on stdout.
   Then each `--only` ID the config turns `off` is named on stderr, and when all of them are off the run ends with exit 3 and nothing on stdout.
4. The group runner appends results to one `Vec<CheckResult>`. Each check first asks `cfg.enabled(id)`, so an `off` or unselected check never runs.
5. `Config::apply_overrides` rewrites WARN/FAIL statuses by mode.
6. The text or JSON renderer prints the report, and `exit_code(summary, strict)` becomes the process exit code.

## Invariants

- **Results of a group are contiguous and groups come in registry order** (System, Services, Packages, Desktop). Both renderers rely on it to print group headers; tests in [`checks/mod.rs`](../src/checks/mod.rs) pin it.
- **Every emitted ID is in `CHECKS` with the same group**, and the registry is the single source for `osdoctor checks`, `--only` validation and config validation.
- **`CheckResult::new` is for OK and SKIP only; `CheckResult::problem` is for WARN and FAIL and requires a non-empty ASCII explanation.** Debug assertions enforce both.
- **`id` and `group` are `&'static str`**: they are always literals.
- **Only [`output/`](../src/output/) writes to stdout or stderr.** `write_stdout` treats a closed pipe as success (`osdoctor scan | head -1`) and never panics; a check never prints.
- **Tool responses go through `util::exec`** with fixed arguments, without a shell. The orphan worker executes the fixed pacman query inside the same read-only filesystem view used for libalpm.
- **Diagnostic content reads are bounded.** Hyprland and Waybar config reads are capped at 1 MiB, include depth at 32, detail text at 1024 bytes, listed items at fixed caps. Hyprland variable expansion is capped at 64 KiB per value and 4 MiB per scan; reaching a cap stops that scan as incomplete.
- **Every call that touches a path is bounded** (reads, `access`, `stat`, `statvfs`, `canonicalize`, directory listings, globs, `PATH` lookup): 5 seconds each and 60 seconds for the whole scan. A path or `PATH` entry that did not answer is not asked again. New checks use [`util/fs.rs`](../src/util/fs.rs), never `std::fs` or libc directly on a path. Reads run four at a time and other probes sixteen; a timed-out kernel operation retains its slot until it exits.

## Backend seams

Failed-unit queries in services and orphan packages fetch data through a seam: a backend returns a typed `Query` (status, count, detail) and one shared `emit` function turns it into a `CheckResult`.
The CLI backend and the native backend therefore cannot drift in wording ([`backends.md`](backends.md)).
The audio-stack, xdg-portal and time-sync checks have no seam: they read `systemctl show` directly in both builds.

## Desktop scanners

`hypr.rs` and `waybar.rs` reproduce how Hyprland and Waybar actually run commands, so a reported "missing" program is really missing:

- Hyprland: `source =` includes resolve `~`, `$VAR`/`${VAR}`, Hyprland `$name = value` variables, paths relative to the including file, and globs, with cycle detection on canonical paths. An include that does not answer, or an expansion limit, makes the result "incomplete", never OK. Only `exec`/`execr` dispatchers are checked; the `d` flag (`bindd`) adds a description field before the dispatcher. Relative commands resolve against the home directory, Hyprland's working directory.
- Waybar: reads the file Waybar loads (`config`, else `config.jsonc`, in the first directory of its search order that has one), decodes JSONC strings, and merges includes in first-defined order for each bar before checking local script command fields. Traversal stops at 32 include levels, 64 files or 4 MiB total, and detects repeated paths on the active chain; each file is limited to 1 MiB. An incomplete scan warns, or marks a missing-script failure incomplete. Shell substitutions and include glob patterns are not evaluated. Relative scripts and includes resolve against the home directory ([`decisions.md`](decisions.md)). Installed programs on PATH and URLs are ignored; commands are never executed.
- Both use `util::shell::command_word`, which skips `NAME=value` prefixes and refuses to guess through shell builtins and syntax.
