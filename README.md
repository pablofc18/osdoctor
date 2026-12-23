<h1 align="center">osdoctor</h1>

<p align="center"><strong>Linux desktop health checks for Arch/Hyprland systems.</strong></p>

<p align="center">
  <a href="https://github.com/pablofc18/osdoctor/actions/workflows/ci.yml?query=branch%3Amain"><img src="https://github.com/pablofc18/osdoctor/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <img src="https://img.shields.io/badge/Rust-2021-orange" alt="Rust">
  <img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT">
</p>

`osdoctor` is a small, read-only command-line utility written in Rust that
diagnoses common problems on Arch Linux desktops - especially Hyprland and
Omarchy-style setups. It inspects the system, the package manager, systemd
services, and your desktop session, then prints a clean, grouped report (or
JSON) with a meaningful exit code you can use in scripts.

> osdoctor was first written in C. The C implementation is no longer
> maintained; its final state is preserved at the
> [`c-final`](https://github.com/pablofc18/osdoctor/tree/c-final) tag.

---

## Example

```console
$ osdoctor scan
System
  ✓ Kernel detected: 7.0.9-arch2-1
      Linux 7.0.9-arch2-1 #1 SMP PREEMPT_DYNAMIC Fri, 22 May 2026 19:25:09 +0000
  ✓ Kernel modules match running kernel
  ✓ Root filesystem has 403 GB free
  ✓ Boot partition has 1736 MB free
  ✓ /tmp is writable
  ✓ Memory: 26792 MB available of 31956 MB
  ✓ No crashes in the last 24 hours
  ✓ System clock is synchronized

Services
  ✓ No failed system services
  ✓ No failed user services
  ✓ PipeWire and WirePlumber are running

Packages
  ✓ pacman database is unlocked
  ✓ pacman log exists
  ✓ No orphan packages
  ! 1 pending .pacnew/.pacsave file
      /etc/pacman.conf.pacnew
  ✓ Last full system upgrade 5 days ago

Desktop
  ✓ Wayland session detected
  ✓ Hyprland socket detected
  ✓ No Hyprland config errors
  - Hyprland Lua config: bind commands not checked
      ~/.config/hypr/hyprland.lua
  ✗ 1 Waybar script not found
      ~/.config/waybar/scripts/battery
  ✓ xdg-desktop-portal and its Hyprland backend are ready

Summary
  Status: FAIL
  Checks: 19 ok, 1 warning, 1 failure, 1 skipped
```

Output is colorized when writing to a terminal, and plain when piped or when
`NO_COLOR` is set. See [`examples/`](examples/) for full text and JSON samples.

---

## Features

- **Zero configuration** - run `osdoctor scan` and get an answer.
- **Read-only and safe** - no system changes, no root required for normal scans.
- **Grouped checks** across four domains: System, Services, Packages, Desktop.
- **Four status levels:** `OK`, `WARN`, `FAIL`, `SKIP` (skipped when a check
  doesn't apply to your environment).
- **Script-friendly:** stable exit codes and `--json` output.
- **`--explain`:** a short, fixed explanation under every warning and failure
  (meaning, likely cause, what to check). Never commands; nothing is run.
- **`--strict` mode** to treat warnings as failures in CI.
- **Optional configuration:** a TOML file tunes thresholds and per-check
  modes (see [Configuration](#configuration)).
- **Small and dependency-light:** Rust std + POSIX, with `libc`, `serde`, and
  `toml` as the only crates (optionally libsystemd and libalpm for the service
  and package checks - see [Build options](#build-options)).

### Checks

`osdoctor checks` prints this list from the binary itself.

| Group    | ID                        | What it checks                                                        |
|----------|---------------------------|-----------------------------------------------------------------------|
| System   | `kernel-version`          | Kernel release via `uname(2)`                                         |
| System   | `kernel-modules-match`    | `/usr/lib/modules` has the running kernel (WARN = reboot likely pending after a kernel upgrade; SKIP when there are no modules to check) |
| System   | `root-disk-space`         | Free space on `/` (WARN < 10 GB, FAIL < 2 GB)                         |
| System   | `boot-disk-space`         | Free space on `/boot` (WARN < 300 MB, FAIL < 100 MB; SKIP when `/boot` is missing, on the root filesystem, or an automount that is not mounted, since a scan does not mount it) |
| System   | `tmp-writable`            | `/tmp` is writable                                                   |
| System   | `memory-info`             | `/proc/meminfo` (WARN when < 10% available or `MemAvailable` is missing or invalid) |
| System   | `recent-coredumps`        | Crashes in the last 24 hours visible to your user, via `coredumpctl` (WARN lists the programs; SKIP without `coredumpctl`) |
| System   | `time-sync`               | The kernel reports the system clock synchronized by NTP, via `adjtimex(2)`, the same reading `timedatectl` shows; when it is not, WARN says whether `systemd-timesyncd`, `chronyd`, `ntpd` or `openntpd` is running, via `systemctl show` |
| Services | `failed-system-services`  | Failed system units, via sd-bus or `systemctl --failed`              |
| Services | `failed-user-services`    | Failed user units, via sd-bus or `systemctl --user --failed` (SKIP without a user session) |
| Services | `audio-stack`             | PipeWire, WirePlumber and, when installed, pipewire-pulse user services are running or waiting on their socket, via `systemctl --user show` (WARN lists the units that are not; SKIP without a user session or PipeWire) |
| Packages | `pacman-lock`             | `/var/lib/pacman/db.lck` present → FAIL (SKIP without pacman)        |
| Packages | `pacman-log`              | `/var/log/pacman.log` exists and is readable (SKIP without pacman)   |
| Packages | `orphan-packages`         | Orphans via libalpm or `pacman -Qdtq` in a read-only sandbox (WARN if the query or sandbox fails; SKIP if no backend is installed) |
| Packages | `pacnew-files`            | `*.pacnew` / `*.pacsave` files under `/etc` (WARN = configs awaiting review; unreadable directories are skipped; SKIP without pacman) |
| Packages | `last-system-upgrade`     | Days since the last `starting full system upgrade` in the last 4 MiB of `/var/log/pacman.log` (WARN after 30 days; SKIP without pacman or a readable log) |
| Desktop  | `wayland-session`         | `XDG_SESSION_TYPE=wayland` (WARN when unset or another type; SKIP when unset or `tty` and no `WAYLAND_DISPLAY`, `DISPLAY` or `HYPRLAND_INSTANCE_SIGNATURE` is set) |
| Desktop  | `hyprland-socket`         | Hyprland IPC path is a Unix socket (does not test responsiveness; SKIP when not running Hyprland)          |
| Desktop  | `hyprland-config-errors`  | `hyprctl configerrors` reports no errors (FAIL lists them; SKIP when Hyprland or `hyprctl` is not available) |
| Desktop  | `hyprland-binds`          | Retired: reports SKIP, because bind commands are not checked. Hyprland 0.57 and newer read only `hyprland.lua`, a program osdoctor does not run. The ID stays valid for `--only` and the configuration |
| Desktop  | `waybar-scripts`          | Local scripts in Waybar command fields (`exec`, `exec-*`, `on-*`) exist; reads the file Waybar loads (`config` before `config.jsonc`, in `$WAYBAR_CONFIG_DIR`, the user's config directories, then `/etc/xdg/waybar`) and follows ordered includes and string escapes without running commands; relative paths are looked up in the home directory, where Waybar normally starts (one FAIL row lists missing scripts; incomplete scans WARN; SKIP without a Waybar config) |
| Desktop  | `xdg-portal`              | `xdg-desktop-portal`, and `xdg-desktop-portal-hyprland` under Hyprland, are installed and have not failed or been skipped, via `systemctl --user show`; a portal not started yet is fine, D-Bus starts it on demand; under Hyprland it also WARNs when no `*.portal` file in `/usr/share/xdg-desktop-portal/portals` lists `FileChooser`, since the Hyprland backend offers no file dialogs (`portals.conf` preferences are not modelled) (SKIP outside a graphical session, without a user session, or without the portal outside Hyprland) |

---

## Installation

### Arch Linux

[`packaging/PKGBUILD`](packaging/PKGBUILD) builds the latest release from its
source tarball (verified by checksum), with both native backends (libsystemd
and libalpm), and installs the binary, man page, license, and an example
config:

```sh
git clone https://github.com/pablofc18/osdoctor.git
cd osdoctor/packaging
makepkg -si
```

An [AUR package](https://github.com/pablofc18/osdoctor/issues/9) is planned.

### From source

Requires a Rust toolchain (stable, **Rust ≥ 1.85**) with `cargo`.

```sh
cargo build --release
sudo install -Dm755 target/release/osdoctor /usr/local/bin/osdoctor
sudo install -Dm644 man/osdoctor.1 /usr/local/share/man/man1/osdoctor.1
```

### Build options

By default the build links only libc and the service checks shell out to
`systemctl`. To query failed units directly over D-Bus instead (faster, with no
subprocess or text parsing for them), enable the `libsystemd` feature:

```sh
cargo build --release --features libsystemd
```

This needs libsystemd (`libsystemd-dev` on Debian/Ubuntu; `systemd-libs` on
Arch). The sd-bus backend is tried first and falls back to `systemctl` at
runtime if the system bus is unavailable, so a binary built this way still
behaves sensibly on hosts without a reachable bus. A bus that connects but
does not answer within 5 seconds is reported as a warning ("did not respond"),
as with `systemctl`, and is not retried with it.

Unexpected `systemctl` or `hyprctl` query failures in the failed-unit, audio,
portal and Hyprland config checks report WARN with bounded, sanitized diagnostic
text. With no failures, warnings make the scan exit 1, or 2 with `--strict`.
Missing tools and confirmed unavailable sessions remain SKIP.

The audio-stack and xdg-portal checks run `systemctl --user show` in both builds,
and time-sync runs the system-scope `systemctl show` in both builds, only when the
clock is not synchronized. The sd-bus backend covers only the failed-unit queries.

For the orphan-package check, you can likewise read the local pacman database
directly via libalpm instead of shelling out to `pacman -Qdtq`:

```sh
cargo build --release --features libalpm
```

This needs libalpm (provided by `pacman` on Arch). The libalpm backend uses
`pacman-conf` to resolve pacman's configured database path, and falls back to
`pacman -Qdtq` if configuration resolution or the database query fails. The two
features are independent and can be combined: `--features libsystemd,libalpm`.

Both orphan-query paths need Bubblewrap at `/usr/bin/bwrap`, working user
namespaces, and Linux 5.11 or newer. Without the sandbox, the check reports WARN and
makes no query. This does not affect the other checks.

Each tool response has a five-second deadline and a shared 1 MiB stdout and
stderr limit. A check [warns when a tool exceeds that limit](examples/limited-tool-output.txt)
instead of parsing a partial response. Diagnostic file reads have per-file
byte limits and a five-second deadline.

---

## Usage

```sh
osdoctor scan                # run all checks
osdoctor scan --json         # machine-readable output
osdoctor scan --explain      # explain each warning and failure
osdoctor scan --strict       # warnings count as failures for the exit code
osdoctor system              # only system checks
osdoctor services            # only service checks
osdoctor packages            # only package checks
osdoctor desktop             # only desktop/session checks
osdoctor checks              # list every check ID with its group and description
osdoctor scan --only ID,ID   # run only these checks
osdoctor scan --config PATH  # read configuration from PATH
osdoctor version
osdoctor help
```

`--only` takes a comma-separated list of check IDs and may be repeated. It
combines with every other option: a check the config turns `off` stays off
(stderr says so for each one named), and when none of the named checks is left
to run it is a usage error (exit 3, nothing on stdout). The modes, `--strict`,
`--explain` and `--json` apply to the checks that run. An unknown or empty ID is
a usage error (exit 3), and so is an ID from another group than the command
runs (`osdoctor system --only waybar-scripts`). An argument that is not valid
UTF-8 is a usage error too.
`osdoctor checks --json` prints the list as
`{"checks": [{"id": ..., "group": ..., "description": ...}]}`.

With `--explain`, each warning and failure gets a `?` line with a fixed
explanation (wrapped at 80 columns):

```
Packages
  ✗ pacman database is locked (db.lck present)
      ? A package manager is running right now, or pacman crashed or was
        interrupted and left its lock file /var/lib/pacman/db.lck behind. If no
        pacman, yay or other package manager is running, the lock is stale and
        can be removed as root. Never remove it while one is running.
```

---

## Configuration

osdoctor works with no configuration. To tune it, create
`$XDG_CONFIG_HOME/osdoctor/config.toml` (default `~/.config/osdoctor/config.toml`),
or pass `--config PATH`. Every key is optional. A sample is in
[`examples/config.toml`](examples/config.toml):

```toml
# ~/.config/osdoctor/config.toml - every key is optional.

[thresholds]
disk_warn_gb = 10          # WARN when / has less free space than this
disk_fail_gb = 2           # FAIL when / has less free space than this
boot_warn_mb = 300         # WARN when a separate /boot has less free space than this
boot_fail_mb = 100         # FAIL when a separate /boot has less free space than this
memory_warn_percent = 10   # WARN when less than this % of memory is available
upgrade_warn_days = 30     # WARN when the last full system upgrade is older than this many days

[checks]
# <check-id> = "off" | "warn" | "fail"
#   off   the check does not run and is not reported
#   warn  a WARN or FAIL result from this check is reported as WARN
#   fail  a WARN or FAIL result from this check is reported as FAIL
waybar-scripts = "warn"
# pacman-log = "off"
```

Rules:

- `[thresholds]` set the limits used by the root and boot disk space, memory
  and last system upgrade checks. A threshold of `0` disables that level, and
  a fail limit must not exceed its warn limit. The boot limits only apply when
  `/boot` is a separate filesystem and is mounted.
- `[checks]` maps a check ID (see [Checks](#checks), or run `osdoctor checks`)
  to a mode. `warn` and
  `fail` only affect results that are already WARN or FAIL; OK and SKIP rows are
  never changed. `off` hides the check and skips running it.
- A missing default config file means defaults. A missing `--config` file, a
  syntax error, an unknown key or check ID, or an invalid value is an error:
  `osdoctor: <message>` on stderr and exit code 3, with nothing on stdout.
- If a group command or full scan runs no checks, it exits 3, explains the
  problem on stderr, and writes nothing to stdout. A check that runs and
  reports SKIP still counts as a result.
- `--strict` is applied after the modes, so `warn` rows still fail under it.
- A config that is not a regular file (a directory, a FIFO or a socket) or is
  larger than 1 MiB is an error too.
- `--config /dev/null` forces the defaults even if a default config file exists.
- `help`, `version` and `checks` never read the config.

---

## Exit codes

| Code | Meaning                                                        |
|------|----------------------------------------------------------------|
| `0`  | All checks passed (no warnings, no failures)                   |
| `1`  | One or more warnings, no failures                              |
| `2`  | One or more failures (or any warning under `--strict`)         |
| `3`  | Invalid usage, no checks run, or an internal/tooling error      |

A missing or invalid `MemAvailable` produces a warning instead of reporting zero
available memory. This can make a scan exit with `1`, or `2` with `--strict`,
when no more severe result is present.

Example use in a script:

```sh
if ! osdoctor scan --strict --json > /tmp/health.json; then
    echo "System health degraded" >&2
fi
```

---

## JSON output schema

`osdoctor <command> --json` prints a single object:

```json
{
  "status": "fail",
  "summary": { "ok": 14, "warn": 1, "fail": 1, "skip": 0 },
  "groups": [
    {
      "name": "System",
      "checks": [
        {
          "id": "root-disk-space",
          "status": "ok",
          "message": "Root filesystem has 403 GB free"
        }
      ]
    }
  ]
}
```

- `status` - overall status, the worst present (`fail` > `warn` > `ok`).
  Not affected by `--strict` (only the exit code is).
- `summary` - counts per status level.
- `groups[].name` - the group label (`System`, `Services`, `Packages`, `Desktop`).
- `groups[].checks[]` - individual results:
  - `id` - stable machine-readable identifier (see the checks table).
  - `status` - `ok` | `warn` | `fail` | `skip`.
  - `message` - short human-readable summary.
  - `detail` - optional extra context; only present when non-empty.
  - `explain` - fixed explanation of the problem; present only with
    `--explain`, and only on `warn`/`fail` checks.

A complete sample is in [`examples/sample-output.json`](examples/sample-output.json). Machine-readable JSON Schema
(Draft 2020-12) is available for [reports](schemas/report-v1.schema.json) and
[`checks --json` listings](schemas/checks-v1.schema.json). The schemas describe
the current version 1 contract and permit additional optional properties.
Ordering, cross-field totals and exit codes are documented here and checked
separately; JSON Schema alone does not enforce them.

---

## Development

```sh
cargo build            # build (debug)
cargo build --release  # optimized build
cargo build --features libsystemd  # with the sd-bus service backend
cargo build --features libalpm     # with the libalpm orphan backend
cargo test             # run unit + integration tests
cargo fmt              # format
cargo clippy           # lint
```

Contributors start with [CONTRIBUTING.md](CONTRIBUTING.md), which covers the
build, the local gate and the pull request format. To report a vulnerability
privately, see [SECURITY.md](SECURITY.md).

The code is a small multi-module Rust crate:

```
src/model.rs            core result/summary types
src/cli.rs              argument parsing and dispatch
src/config.rs           config file parsing and validation
src/output/             text and JSON renderers
src/checks/             one module per check group (system, services, packages, desktop)
src/checks/coredumps.rs recent crashes, via coredumpctl
src/checks/timesync.rs  clock synchronization, via adjtimex(2)
src/checks/desktop/     desktop checks: session, Hyprland, Waybar and the portal
src/util/               exec, fs, and string helpers
tests/                  integration tests (JSON + text goldens against examples/, CLI)
```

The crate dependencies are `libc`, `serde`, and `toml`. `libc` covers the
handful of syscalls std does not expose (`uname`, `statfs`, `statvfs`, `access`, `adjtimex`);
`serde` and `toml` parse the config file (`src/config.rs`). The optional
`libsystemd` and `libalpm` features link those system libraries through small
hand-written FFI modules (`src/checks/services_sdbus.rs`,
`src/checks/packages_alpm.rs`).

---

## Safety

- **Read-only by design.** osdoctor inspects state; it never modifies it.
- **No destructive actions** and no automatic "repairs".
- **No root required** for normal scans.
- Some checks **skip** themselves cleanly when they don't apply (e.g. no
  Hyprland session, no pacman, no systemd user bus).
- Commands are run with fixed, hard-coded argument lists - no user-controlled
  input is ever passed to a shell.
- **Bounded.** A file, directory or `PATH` entry that does not answer within 5
  seconds (a dead network or FUSE mount) is reported as WARN, and all waiting in
  one scan ends after 60 seconds.
- **No hidden text.** Control characters and invisible or text-reordering
  Unicode characters are shown as `?` in the text report and as `\uXXXX` escapes
  in JSON, where they parse to the same text (some check details already hold
  `?` instead). Accents and emoji are unchanged.

---

## License

[MIT](LICENSE) © 2026 pablofc18
