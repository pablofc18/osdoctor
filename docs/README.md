# The docs index

This folder explains how osdoctor is built, checked and decided, for contributors and agents.
The user-facing documentation is the top-level [`README.md`](../README.md) and the man page [`man/osdoctor.1`](../man/osdoctor.1); these pages do not repeat it.

Each page describes how the project works now, in the present tense.
Records of what happened (plans, measurements, investigation notes) are never committed: plans live in the locally excluded `.plans/` ([`workflow.md`](workflow.md)), evidence goes in the pull request, and git history keeps how a rule got here.
Every page under [`docs/`](./) is listed below with a line on what it owns; [`tests/docs_index.rs`](../tests/docs_index.rs) fails when a page is missing from this list or a listed page does not exist.

## The project and its rules

- [`principles.md`](principles.md): what osdoctor promises (read-only, safe, scriptable) and the standing rules every change keeps.
- [`decisions.md`](decisions.md): the decision record: why Rust, the dependency policy, the CI inputs, the config parser, explanations, timeouts, the checks of user services, clock synchronization, and what is parked.
- [`workflow.md`](workflow.md): how a change goes from an ask to a merged pull request: the plan, delivery checks, the pre-PR steps, care levels and the report.

## How it is built

- [`architecture.md`](architecture.md): the modules, the flow of one run, the invariants between layers and the backend seams.
- [`checks.md`](checks.md): the check registry, how a check reports and chooses a status, and the full checklist for adding or changing a check.
- [`configuration.md`](configuration.md): how the config file is found, validated and applied, and the order of `off`, `--only`, modes and `--strict`.
- [`output.md`](output.md): the text and JSON contracts, what is stable, the golden files and the stdout/stderr rules.
- [`backends.md`](backends.md): the optional `libsystemd` and `libalpm` features, their FFI modules and the fallback rule.

## How it is checked and shipped

- [`testing.md`](testing.md): the local gate, the CI jobs, how tests stay isolated from the host, and the golden-file workflow.
- [`release.md`](release.md): versioning, tagging, the GitHub Release draft workflow, the PKGBUILD and `.SRCINFO`, and the planned AUR package.
