# Contributing to osdoctor

Thanks for helping. osdoctor is a small, read-only Rust command-line tool that
diagnoses Arch Linux desktops. This page covers the practical steps. The
project's rules and decisions live in [`docs/`](docs/README.md).

- For a bug or a small fix, open a pull request directly.
- For a new check, a behavior change or anything larger, open an issue first so
  the approach can be agreed before you write code.
- For a security problem, do not open a public issue. See [SECURITY.md](SECURITY.md).

## Build

You need a Rust toolchain (stable, **Rust 1.85 or newer**) with `cargo`.

```sh
cargo build --release
```

The optional backends are separate feature builds. They link libsystemd and
libalpm, which every Arch system has (`systemd-libs` and `pacman`):

```sh
cargo build --release --features libsystemd
cargo build --release --features libalpm
```

See [`docs/backends.md`](docs/backends.md) for what each feature changes.

## The local gate

Run these before every push. CI runs the same commands and fails on any warning:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features libsystemd,libalpm -- -D warnings
cargo test
cargo test --features libsystemd,libalpm
```

[`docs/testing.md`](docs/testing.md) explains the CI jobs and how tests stay
isolated from the host. Tests must pass on a machine without Hyprland, Waybar,
pacman or a session bus, and must never read your real configuration.

## Branches and commit messages

- Name a branch `type/short-name`, where the type is one of `checks`, `cli`,
  `fix`, `docs` or `packaging`, for example `fix/sanitize-terminal-output`.
  Do not work on `main`.
- Write each commit subject as `type(scope): summary`, for example
  `fix(desktop): skip hyprland-binds without a session`. Use the type that
  describes the change: `feat`, `fix`, `docs`, `test`, `refactor`, `perf` or
  `chore`.
- Do not rewrite commits that are already pushed to a pull request.

## Tests

- A test you add or change must fail against the behavior it guards, and then
  pass. Show both runs in the pull request.
- Run a new or changed test 10 times in a row, with no retries
  (`cargo test <name>`). A test that fails intermittently is a bug to fix, not
  a flake to rerun.
- Do not weaken, skip or delete an existing test without asking the maintainer
  first, in an issue or the pull request.

## Changes a person sees

When a change alters a check, its output, an option or the configuration, update
the README, the man page ([`man/osdoctor.1`](man/osdoctor.1)) and the examples
in [`examples/`](examples/) in the same pull request. The rules for checks are
in [`docs/checks.md`](docs/checks.md); the output contract is in
[`docs/output.md`](docs/output.md).

## Pull requests

Before you open a pull request:

1. Bring your branch up to date with `main` and resolve any overlap.
2. Read the whole diff once. Remove anything the change does not need.
3. Run the local gate after your last edit.

Use the [pull request template](.github/pull_request_template.md). Its
sections are **Intent**, **What changed**, **Verified**, **Risk** and
**Not done**. Start the description with `Closes #N` when an issue exists.
Put the commands you ran and their output under **Verified**. Evidence belongs
in the description, never in a commit.

## Where the rules are

The [docs index](docs/README.md) lists every page. The ones most contributors
need:

- [`docs/principles.md`](docs/principles.md): what osdoctor promises, such as
  read-only, never hanging and safe to paste.
- [`docs/decisions.md`](docs/decisions.md): the decisions already made and why.
- [`docs/checks.md`](docs/checks.md): how a check is written and reports its status.
- [`docs/workflow.md`](docs/workflow.md): how a change goes from an idea to a merged pull request.
