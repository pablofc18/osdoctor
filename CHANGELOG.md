# Changelog

All notable changes to osdoctor are listed here, newest first.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Until 1.0, check IDs, the JSON schema and exit codes stay stable
([docs/output.md](docs/output.md)).

## [Unreleased]

### Added

- CI fails when a crate in `Cargo.lock` has a known vulnerability, and
  Dependabot proposes updates every week.

### Changed

- Release tags (`v*`) can no longer be moved or deleted.
- Invisible and text-reordering Unicode characters are shown as `?` in the text
  report and escaped as `\uXXXX` in JSON.
- `hyprland-binds` is retired and reports SKIP: programs run by Hyprland binds
  are no longer checked. Hyprland 0.57 and newer read only `hyprland.lua`, which
  osdoctor does not run, and on older versions the check could report OK without
  having read every sourced file. The check ID stays valid. A scan whose only
  warning was a missing bind command now exits 0.
- `waybar-scripts` also reads `~/.config/waybar`, `~/waybar` and
  `/etc/xdg/waybar`, as Waybar does. With no Waybar config of your own it was
  SKIP; it now checks the packaged default, whose media player module runs a
  script that the package does not install, so it can report FAIL.

### Fixed

- A filesystem that stops answering no longer stalls a scan: every path access
  has a deadline, the scan has an overall limit, and the affected check warns.
- The service, audio and portal checks report SKIP again, not WARN, when there is
  no user session with systemd 257 or newer, or in a session that is not in
  English. Tools now run in the `C.UTF-8` locale.
- `boot-disk-space` no longer mounts `/boot` when it is an automount that is not
  mounted: it reports SKIP and leaves it unmounted.
- `waybar-scripts` reads the config file Waybar loads: `config` wins over
  `config.jsonc`, and `WAYBAR_CONFIG_DIR` is searched first.
- `waybar-scripts` looks up relative script paths in the home directory, where
  Waybar normally starts, and no longer in the Waybar config directory.
- `waybar-scripts` accepts the `\xNN` escapes Waybar accepts.
- `waybar-scripts` no longer reports an existing script as missing when its path
  is quoted, holds an escaped space or uses a `${NAME:-default}` value.
- `waybar-scripts` no longer reports an existing script as missing when its
  command holds a newline.
- `waybar-scripts` reads a config or included file that starts with a UTF-8 byte
  order mark, as Waybar does.

## [0.2.2] - 2026-12-21

### Added

- CI validates the checks and report JSON against versioned JSON Schemas.
- The release workflow prepares a draft GitHub Release from the matching
  changelog section after validating the tag and main CI.

### Fixed

- Waybar configuration parsing now handles JSONC escapes and includes, avoiding
  false diagnostics for valid configurations using those features.
- Package checks now honor pacman's configured database path instead of
  assuming the default database location.

## [0.2.1] - 2026-12-19

### Fixed

- Missing or invalid `MemAvailable` now reports unknown memory as WARN instead
  of OK with zero available. A scan can consequently exit 1, or 2 with `--strict`.
- A scan that runs no checks now exits 3 with a usage error, rather than
  reporting an empty successful scan.
- Unexpected failures from `systemctl` and `hyprctl` queries now report WARN
  instead of SKIP, including the failed-units, portal and Hyprland checks.
  Warnings exit 1, or 2 with `--strict`.

## [0.2.0] - 2026-12-16

### Added

- Nine new checks, 22 in all:
  - System: `kernel-modules-match` (WARN when a reboot is likely pending after a
    kernel upgrade), `boot-disk-space` (WARN and FAIL on a separate `/boot`),
    `recent-coredumps` (crashes in the last 24 hours, via `coredumpctl`) and
    `time-sync` (clock synchronization, via `adjtimex(2)`).
  - Services: `audio-stack` (PipeWire and WirePlumber user services).
  - Packages: `pacnew-files` (`.pacnew` and `.pacsave` files under `/etc`) and
    `last-system-upgrade` (WARN after 30 days).
  - Desktop: `hyprland-config-errors` (the errors `hyprctl configerrors`
    reports) and `xdg-portal` (the portal services, and under Hyprland a WARN
    when no installed portal offers a file chooser).
- `osdoctor checks` lists every check ID with its group and description;
  `osdoctor checks --json` prints the same list as JSON.
- `osdoctor scan --only ID,ID` runs only the named checks. It may be repeated
  and combines with `--strict`, `--explain` and `--json`. An unknown ID, an
  empty ID or an ID from another group than the command runs is a usage error
  (exit 3).
- Configuration thresholds `boot_warn_mb`, `boot_fail_mb` and
  `upgrade_warn_days`.
- Contributors get [CONTRIBUTING.md](CONTRIBUTING.md), and vulnerabilities can
  be reported privately; see [SECURITY.md](SECURITY.md).

### Changed

- Every subprocess has a 5 second limit. A `systemctl` that does not answer is a
  WARN that names the scope.
- The Hyprland bind check and the Waybar script check now add one row each,
  however many items are missing, and list the items in the detail:
  - `hyprland-binds`: `! 1 Hyprland bind command not found`, with the programs
    in the detail. Before, each missing command had its own row, reading
    `Hyprland bind references missing command: <name>`.
  - `waybar-scripts`: `✗ 1 Waybar script not found`, with the paths in the
    detail. Before, each missing script had its own row, reading
    `Waybar config references missing script: <path>`.
- `hyprland-binds` is SKIP when `$XDG_CONFIG_HOME/hypr/hyprland.lua` exists.
  Hyprland loads that file instead of `hyprland.conf`, and osdoctor does not run
  Lua, so the check does not read the config Hyprland uses.
- `wayland-session` is SKIP ("Not in a graphical session") when
  `XDG_SESSION_TYPE` is unset or `tty` and none of `WAYLAND_DISPLAY`, `DISPLAY`
  and `HYPRLAND_INSTANCE_SIGNATURE` is set, as in cron, over SSH or in a timer.
- `pacman-lock` and `pacman-log` are SKIP ("pacman not available") when pacman is
  not installed.
- `orphan-packages` is WARN, not SKIP, when pacman fails or does not answer
  within 5 seconds. The WARN reads `Could not query orphan packages: pacman did
  not respond within 5s`, or shows pacman's error line as the detail.
- Long detail lines wrap at 80 columns in the text report, with the usual
  indent. Lines the check breaks itself are kept (#30).
- A config that is not a regular file (a directory, FIFO or socket) or is larger
  than 1 MiB is an error (exit 3). `help`, `version` and `checks` never read the
  config.
- A command-line argument that is not valid UTF-8 is a usage error (exit 3).
- `--only` that leaves no check to run exits 3 with a note on stderr and nothing
  on stdout.
- The text report and stderr replace control characters in messages and detail
  lines with `?`, keeping line breaks, so a config error or an unknown `--only`
  ID can no longer print terminal escape sequences. JSON output escapes DEL and
  the C1 control range as `\u00XX`; its parsed text is unchanged.
- The `libsystemd` build queries failed units over D-Bus with the same 5 second
  limit. A bus that connects but does not answer is a WARN ("did not respond"),
  and is not retried with `systemctl`.

### Fixed

- A stuck session bus held the failed-units check for about 90 seconds and then
  reported SKIP with status OK and exit 0. It is now a WARN after 5 seconds.
- The pacman checks follow the status rules in the man page: an unavailable tool
  is SKIP, and a tool that fails or does not answer is WARN.
- The hyprctl timeout and config-error explanations name `hyprctl configerrors`
  and say that Hyprland reloads its config when a file is saved, unless
  `misc:disable_autoreload` is set.

### Build and packaging

- CI builds, lints, tests and smoke-runs the `libsystemd` and `libalpm` features
  together on Arch Linux, as the package builds them.
- CI checks the declared minimum, Rust 1.85.0, for the default and combined
  builds.

## [0.1.0] - 2026-11-16

The first release: a read-only command that diagnoses an Arch Linux desktop.

- Thirteen checks in four groups: System (kernel version, root disk space,
  `/tmp`, memory), Services (failed system and user units), Packages (pacman
  lock, pacman log, orphan packages) and Desktop (Wayland session, Hyprland
  socket, Hyprland bind commands, Waybar scripts).
- `osdoctor scan` with the group commands `system`, `services`, `packages` and
  `desktop`, and the modes `--json`, `--explain`, `--strict` and `--config`.
- An optional TOML configuration file for thresholds and per-check modes.
- Optional `libsystemd` (failed units over D-Bus) and `libalpm` (orphan packages)
  builds.
- A man page, `osdoctor(1)`.
