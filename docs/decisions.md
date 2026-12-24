# Decision record

Each entry states a decision that is in force, why it was made, and the alternatives rejected.
Replace an entry when a decision changes; git history keeps the old one.

## Rust, not C

osdoctor was first written in C23.
It was ported to Rust with full behavioral parity (same IDs, wording, JSON bytes and exit codes) and the C sources were removed.
The final C state is the `c-final` tag; it is not maintained and receives no fixes.

## Dependencies

- `libc` covers the few syscalls std does not expose: `uname`, `statfs`, `statvfs`, `access`, `kill`, `adjtimex`.
- `serde` and `toml` parse the config file. A hand-written TOML subset parser was rejected: valid TOML outside the subset would be refused, and it is code to maintain forever. This moved the MSRV to 1.85.
- No CLI crate (`clap`) and no JSON crate: argument parsing and the JSON writer are small, hand-written and pinned by tests, and the JSON layout must stay byte-for-byte stable.
- No subprocess crate (`wait-timeout`, `duct`) and no async runtime: none of them kills a whole process group, so `killpg` would be hand-written anyway, and the subprocess layer is the most security-sensitive point of the tool.
- A new crate needs a need std and the existing crates cannot meet, and is discussed before it is added.

## CI inputs and known vulnerabilities

- Actions are pinned to a full commit SHA, with the version in a comment, because the owner of an action can move its tags. Dependabot proposes the new SHA.
- The `archlinux:latest` containers stay unpinned on purpose: they test against what Arch ships today.
- The advisory check is `cargo audit` rather than `cargo deny`: it needs no policy file, and osdoctor has no use for license or ban rules. It comes from the Arch repositories, so CI trusts no extra third-party action.
- The advisory job is not a required check: an advisory published overnight must not block an unrelated merge. Dependabot alerts report advisories between CI runs.

## Optional native backends

`libsystemd` (sd-bus) and `libalpm` are opt-in cargo features with hand-written FFI, not crates such as `zbus` or `alpm-rs`.
The default build links only libc, so it builds and runs anywhere; the Arch package enables both because the libraries are always present there.
Each backend falls back to the CLI tool at runtime on a hard error ([`backends.md`](backends.md)).

## Config file

- An invalid config is an error: osdoctor runs nothing, prints the file, line and reason on stderr, and exits 3. A typo that silently does nothing is the failure mode this avoids.
- Modes (`off`, `warn`, `fail`) are keyed by check ID only. Per-group toggles, per-message overrides and changing OK or SKIP rows are out of scope.
- There is no `osdoctor config` command and osdoctor never writes or generates a config file.

## Explanations (`--explain`)

- Explanation only, never a command line. Prose may name fixed paths and tools as things to look at.
- The text is set where the result is created, as `explain: &'static str`; the type guarantees at compile time that it cannot interpolate runtime data. A central table keyed by situation was rejected because tags and texts drift.
- One text per situation, describing the situation and never the severity, because config modes and `--strict` can change the severity without changing the text.
- English and ASCII only; translations and external text files are out of scope.

## Subprocess timeouts

Subprocess capture uses one five-second deadline (`DEFAULT_TIMEOUT`) and a combined 1 MiB cap for the two output pipes. Capture errors, timeouts and excess output discard both streams and stop the process group. A check warns rather than treating an incomplete tool response as valid.

## Filesystem deadlines

A network or FUSE mount that stops answering blocks any call that touches it, not only reads. Each such call runs on a worker thread with a five-second deadline, the path is remembered so it costs that once, and one 60-second limit covers the whole scan. The deadline cannot free a thread the kernel holds in uninterruptible sleep; a supervising process for every scan was not judged worth that case.

## Automounts

- `boot-disk-space` never mounts `/boot`. When it is an automount with nothing mounted on it, the check reports SKIP. systemd sets up such an automount by itself on UEFI systems that have no `/boot` entry in `fstab`.
- `/boot` is opened with `O_PATH`, and its type and free space are read from that descriptor. `statvfs` on the path would mount it.
- Mounting it, to read the free space on every scan, was rejected: a scan must not change what it inspects. The cost is that low space on an unmounted `/boot` is not reported.
- WARN was rejected: an idle automount is a normal state.

## Invisible characters in reports

Control characters and invisible or text-reordering characters never reach a report unmarked, so what a person reads or pastes is what the data holds. Variation selectors stay. A zero width joiner stays only between two pictographs, and tag characters only in the flags of England, Scotland and Wales; anywhere else they are hidden text. The zero width non-joiner is marked, although some scripts write with it.

## Read-only package queries

Both orphan backends run in the same Bubblewrap worker. A read-only filesystem view protects the database without depending on the write behavior of a particular version of the package tools. If that view cannot be established, the query is not run. Bubblewrap leaves a mount writable when the user cannot reach it, such as a running container under `/var/lib/docker`; the worker, which holds no capabilities, accepts such a mount only when the kernel denies it the path. Any other writable mount stops the query.

## Checks of user services

- They read each unit's state with `systemctl --user show` and a fixed property list, in both builds; the sd-bus backend covers only the failed-unit queries.
- They never call the service itself: a D-Bus call to a portal or to PipeWire would start it, and a scan must not change what it inspects. Under Hyprland the `*.portal` files in `/usr/share/xdg-desktop-portal/portals` are read (bounded in count and size) to see whether any backend offers FileChooser; the portal is never called, and `portals.conf` preferences are not modelled.
- A unit that is inactive because its socket or D-Bus name starts it on first use counts as ready, not as a problem.

## Clock synchronization (time-sync)

- The clock state is the kernel's reading through `adjtimex(2)` with no modes set: synchronized while the maximum error is under 16 seconds, the kernel's own limit and the one systemd-timedated uses for `NTPSynchronized`, so osdoctor and `timedatectl` agree.
- systemd-timedated is never asked, over sd-bus or through `timedatectl`: either call starts the service, and a scan must not start services. The `libsystemd` backend is therefore not used for this check.
- Only when the clock is not synchronized, `systemctl show` reads the state of a fixed list of time sync services (systemd-timesyncd, chronyd, ntpd, openntpd) to tell a service that has not synchronized yet from no service at all.

## Hyprland bind commands (hyprland-binds) are not checked

- The scanner of `hyprland.conf` is retired. Hyprland 0.55 and 0.56 read that file only when there is no `$XDG_CONFIG_HOME/hypr/hyprland.lua`, and 0.57 reads only `hyprland.lua` and creates one when it is absent, so on an up-to-date system the scanner had nothing to judge.
- Keeping it for Hyprland 0.56 and older was rejected: it meant maintaining a parser for a format Hyprland dropped, and an include it could not read ended in a wrong OK (issue #74). People on those versions no longer get the warning about missing programs.
- `hyprland-binds` stays, because check IDs are public. It reports SKIP whichever config exists, and WARN only when the config path does not answer in time.
- Lua is a program, so the commands it binds cannot be read statically; osdoctor never runs it.
- `hyprctl binds -j` shows only a Lua reference for `exec_cmd` binds, not the command, so it cannot replace the scan.
- `hyprctl eval` would run code inside the compositor, which a read-only scan must not do.

## Waybar's files

- The reference is Waybar's own code: `Config::findConfigPath` and `CONFIG_DIRS` for the order of files and directories, `util/json.hpp` for how strings are read. `/etc/xdg/waybar` is part of that order, so without a config of the user the packaged default is checked. `./resources/`, which only exists in Waybar's source tree, is left out.
- Waybar runs its commands in the directory it was started in, which osdoctor cannot know. Relative paths are looked up in the home directory, where Hyprland and the systemd user manager start their programs, and the texts say so. Not judging them was rejected: a script that only exists in the config directory would then pass, although Waybar cannot start it.
- `\x` escapes are read as Waybar rewrites them. Raw control characters inside a string stay unreadable: jsoncpp, Waybar's parser, has refused them since 1.9.7, so Waybar does not load such a config either.
- One UTF-8 byte order mark at the start of a file is skipped, as jsoncpp does. A second one, or one after a space, is an error in both.

## Parked: external check plugins (issue #5)

A design exists (drop-in executables in `$XDG_CONFIG_HOME/osdoctor/checks.d/`, opt-in, never as root, ownership and permission checks like ssh's `authorized_keys`, ID from the file name, `status<TAB>message[<TAB>detail]` output, 5 s timeout, 64 KiB output cap, control characters stripped).
It is parked: the maintainer was not convinced the feature is needed.
Do not implement plugins, or anything that executes user-supplied code, without the maintainer reopening it.

## Planned

- An AUR package (issue #9). Until then [`packaging/PKGBUILD`](../packaging/PKGBUILD) is the Arch install path.
