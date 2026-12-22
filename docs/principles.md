# Principles

These are the standing rules behind osdoctor.
A change that breaks one of them needs an explicit decision from the maintainer first, recorded in [`decisions.md`](decisions.md).

## What osdoctor promises

- **Read-only.** osdoctor inspects state and never changes it: no repairs, no "fix" mode, no writes outside its own stdout and stderr.
- **No root needed.** Every check works as a normal user; a check that cannot see something without root reports SKIP or a clear WARN, it never asks for privileges.
- **Safe to paste.** Nothing osdoctor prints tells the user to run a command, and explanations never embed data read from the system or the user's files (unit names, paths, config contents), so a crafted name cannot end up in text someone copies into a terminal or a bug report.
- **Never hangs.** A diagnostic tool must report a hung `systemctl`, `pacman` or `hyprctl`, not hang with it: every tool response has a time and size limit ([`src/util/exec.rs`](../src/util/exec.rs)), and every filesystem read, probe and `PATH` lookup has a deadline, within one limit for the whole scan ([`src/util/fs.rs`](../src/util/fs.rs)).
- **Zero configuration.** With no config file the behavior is the documented default; the config only tunes, it is never required.
- **Scriptable and stable.** Check IDs, the JSON schema and the exit codes are a public interface for scripts and CI.
- **Graceful on other setups.** On a host without Hyprland, Waybar, pacman or a user bus, the checks that do not apply SKIP; they never FAIL for the absence of an optional component.

## How the project is built

- **Security comes before convenience.** When an implementation shortcut weakens a promise above, take the longer path.
- **Prefer reliable, standard libraries over hand-written parsers**, but add a crate only for a real need; keeping the dependency list short is a value, not a goal in itself ([`decisions.md`](decisions.md)).
- **Silent mistakes are bugs.** A config typo, an unreadable config, an unknown check ID or a scan that saw nothing is reported, never treated as "all good".
- **Both build flavors behave the same.** The default build and the `libsystemd`/`libalpm` builds produce the same wording; only how the data is fetched differs ([`backends.md`](backends.md)).
- **Quality over development cost.** Prefer simplicity, robustness and long-term maintainability when choosing between designs.
