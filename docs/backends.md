# Native backends

Two cargo features replace a subprocess with a direct library call.
Both are off by default, independent, and combinable (`--features libsystemd,libalpm`).

| Feature | Module | Replaces | Links |
| --- | --- | --- | --- |
| `libsystemd` | [`src/checks/services_sdbus.rs`](../src/checks/services_sdbus.rs) | `systemctl [--user] --failed` | libsystemd (sd-bus, `ListUnitsFiltered` on the manager) |
| `libalpm` | [`src/checks/packages_alpm.rs`](../src/checks/packages_alpm.rs) | `pacman -Qdtq` | libalpm from pacman (local database, install reason and reverse dependencies) |

## Rules

- **The native backend is tried first and falls back to the CLI tool only on a hard error** (bus unreachable, configuration cannot be resolved, or database cannot be opened). A successful native answer is never second-guessed by the CLI. The package backend uses `pacman-conf` to resolve pacman's root and database path, including configuration includes; if it cannot resolve them, it falls back to `pacman -Qdtq`.
- **Both package query paths share a read-only Bubblewrap worker and one five-second deadline.** The worker verifies that its mounts are read-only, or that the kernel denies it the way to them, and that it did not inherit extra file handles before querying. If Bubblewrap or the needed Linux namespaces are unavailable, the check warns and neither backend runs.
- **A native query is bounded like a subprocess.** The sd-bus query runs on a worker thread that owns every handle, and the caller waits at most `DEFAULT_TIMEOUT` (5 s) per scope. A timeout is reported as `TimedOut` (WARN, "did not respond"), never retried with the CLI, so a scope never costs more than the 5 s budget. A stuck bus with a healthy manager therefore gives WARN in the `libsystemd` build, where the default build can still answer through the manager's private socket: one of two cases where the status depends on how the binary was built. The other is a missing session bus with a running user manager: the `libsystemd` build reports SKIP, while `systemctl --user` still answers through the manager's private socket. sd-bus cannot be bounded from inside: its handshake waits up to 90 s and its call timeout starts only after connecting.
- **Both backends return the same `Query` and share `emit`**, so wording and statuses for equivalent data do not depend on how the binary was built (the sd-bus exceptions are above). A change to one backend's semantics changes the other in the same change.
- **The FFI is hand-written and minimal**: only the functions used are declared, every handle is owned by a struct with `Drop`, and every `unsafe` block carries a `SAFETY` comment.
- The modules are compiled only with their feature (`#[cfg(feature = ...)]` in [`checks/mod.rs`](../src/checks/mod.rs)), so the default build links only libc.

## Where they are built

- CI builds, lints and tests each feature in its own job and asserts with `ldd` that the binary really links the library ([`testing.md`](testing.md)).
- `libalpm` is exercised in an `archlinux` container because the Ubuntu runner has no pacman.
- A `build-combined` job builds, lints, tests and smoke-runs both features together in an `archlinux` container, and asserts with `ldd` that the binary links both libraries.
- A `build-msrv` job builds the default and the both-features builds with Rust 1.85.0, the `rust-version` in `Cargo.toml`.
- [`packaging/PKGBUILD`](../packaging/PKGBUILD) enables both features for build and check.
