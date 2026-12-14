# Project agent memory

This file holds only what neither the code nor `docs/` says.
Everything else is in them: read them instead of expecting it here.

## What this project is

osdoctor is a small, read-only Rust CLI that diagnoses Arch Linux desktops (Hyprland, Omarchy-style setups).
It is a solo-maintainer project heading toward a public release (AUR, outside contributors), so every public surface is written for people who never read the code.

## Where to look

- Before any change, read and follow [`docs/workflow.md`](docs/workflow.md).
- For how the project works, its rules and its decisions, start at the index [`docs/README.md`](docs/README.md) and open the page for the area you touch.
- For what the program actually does, the code is the truth; for what users are told, the [`README.md`](README.md) and [`man/osdoctor.1`](man/osdoctor.1).

## Rules found nowhere else

- Commit or push only when the maintainer asks.
- Raise a security risk as soon as you see it, without waiting to be asked.

## Maintaining this file

A line belongs here only if neither the code nor a page under `docs/` can say it.
Anything about how the project works goes in its page in `docs/`, not here.
