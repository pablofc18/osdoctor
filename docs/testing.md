# Testing

## The local gate

Run all of these before every push; CI runs the same commands and fails on any warning:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features libsystemd,libalpm -- -D warnings
cargo test
cargo test --features libsystemd,libalpm
```

The feature build needs libsystemd and libalpm installed, which every Arch system has.

## CI

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) runs on pushes to `main` and on every pull request, with read-only permissions:

| Job | Runs on | What it proves |
| --- | --- | --- |
| `build-and-test` | Ubuntu | fmt, clippy, release build, tests and a smoke run of the default build |
| `build-sdbus` | Ubuntu with `libsystemd-dev` | the `libsystemd` feature lints, builds, links libsystemd and passes the tests |
| `build-alpm` | `archlinux:latest` container | the `libalpm` feature lints, builds, links libalpm and passes the tests |
| `build-combined` | `archlinux:latest` container | both features together, as [`packaging/PKGBUILD`](../packaging/PKGBUILD) builds them: lints, builds, links libsystemd and libalpm, passes the tests and runs the smoke run |
| `build-msrv` | `archlinux:latest` container, Rust 1.85.0 | the declared `rust-version`: the default build and the both-features build compile with `cargo +1.85.0 build --locked` |
| `advisories` | `archlinux:latest` container | no crate in `Cargo.lock` has a known vulnerability in the RustSec database (`cargo audit`); yanked and unmaintained crates only print a warning |

The default and combined jobs also validate actual release-binary reports and check listings against the version 1 JSON Schemas. Generated selections check registry membership, one row per selected check, group and key order, totals, severity, optional fields, strict exit codes and empty-scan exit 3. The other smoke runs only check that `scan` runs and produces valid JSON.

The `advisories` job can start failing without a commit here, when an advisory is published. Update the crate with `cargo update -p <crate>`. When no fixed version exists and the maintainer decides the advisory does not affect osdoctor, list its ID under `[advisories] ignore` in `.cargo/audit.toml`, with the reason in a comment. To run the check locally, install the `cargo-audit` package and run `cargo audit`.

[`.github/dependabot.yml`](../.github/dependabot.yml) proposes updates of the crates and the actions every week, one pull request each. [`decisions.md`](decisions.md) says why the actions are pinned and the containers are not.

## Where tests live

- Unit tests sit next to the code in `#[cfg(test)] mod tests`.
- [`tests/cli.rs`](../tests/cli.rs) runs the real binary for exit codes, usage errors and config handling.
- [`tests/json_contract.rs`](../tests/json_contract.rs) checks the real listing against the registry. [`tests/json_schema_contract.py`](../tests/json_schema_contract.py) validates real CLI JSON and generated selections; it needs Python 3 and the `jsonschema` package (Draft 2020-12 support). Run `python3 tests/json_schema_contract.py target/release/osdoctor` after building each release variant.
- [`tests/json_golden.rs`](../tests/json_golden.rs) and [`tests/text_golden.rs`](../tests/text_golden.rs) compare the renderers with [`examples/`](../examples/) ([`output.md`](output.md)).

## Isolation from the host

Tests must pass on any machine, with or without Hyprland, Waybar, pacman or a session bus, and must never read the developer's real config.

- For package-query verification, run on Linux with Bubblewrap and user namespaces.
  Expose only disposable pacman data through an outer namespace. A runner that cannot
  start the read-only sandbox verifies the warning instead of making an unprotected query.
- [`tests/cli.rs`](../tests/cli.rs) starts the binary through `bin()`, which points `HOME` and `XDG_CONFIG_HOME` at a missing directory; `bin_in(dir)` gives a test its own config home.
- Unit tests that set or read environment variables hold `crate::ENV_MUTEX`, because concurrent `set_var` and `getenv` is undefined behavior.
- Fixtures go in fresh temp directories (`crate::unique_dir`, `TempDir` in [`tests/cli.rs`](../tests/cli.rs)) that the test removes.
- A test about a host-dependent check asserts the contract that holds on every host (for example a lower bound on Desktop rows), never this machine's state.

## Rules

- A flaky test is a bug to fix now, whatever change exposed it.
- A bug fix starts by reproducing the bug the way a user meets it (for example a fake `systemctl` that sleeps on `PATH`), then adds a test that fails before the fix.
- Weakening, skipping or deleting an existing test needs the maintainer's approval.
