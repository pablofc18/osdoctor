# Release and packaging

## Versioning

- The version lives only in [`Cargo.toml`](../Cargo.toml); `model::VERSION` reads it at build time, so `osdoctor version` cannot drift.
- The man page header (`.TH` line in [`man/osdoctor.1`](../man/osdoctor.1)) carries the version and date and is updated by hand.
- Releases are tags `vX.Y.Z` on `main`. `c-final` is the frozen C implementation, not a release.
- A `v*` tag cannot be moved or deleted, not even by an administrator: the "Protect release tags" ruleset on GitHub blocks it, because the PKGBUILD downloads the tarball of the tag. Check the commit before pushing the tag; a wrong tag needs a new version number.
- Until 1.0 the project still treats check IDs, the JSON schema and exit codes as stable ([`output.md`](output.md)).

## Cutting a release

1. Bump `version` in [`Cargo.toml`](../Cargo.toml), refresh [`Cargo.lock`](../Cargo.lock) (`cargo build`), and update the man page header.
2. Merge that through a pull request with CI green, wait for the main CI workflow run to succeed, then create and push the stable tag `vX.Y.Z` on the exact merge commit in `main`.
3. The separate [release-draft workflow](../.github/workflows/release-draft.yml) checks that the tag matches `Cargo.toml`, its exact commit is on `main`, and the latest main CI workflow run for that commit succeeded. It then creates or updates one draft GitHub Release from the matching `CHANGELOG.md` section. If the tag was pushed before CI finished, rerun the workflow after CI succeeds. A published Release is never changed; invalid tags and commits stop before the write job.
4. Review the draft and publish it manually when ready. The workflow does not attach binaries or update packaging.
5. In [`packaging/PKGBUILD`](../packaging/PKGBUILD), set `pkgver`, reset `pkgrel=1`, and pin `sha256sums` to the GitHub tarball of the tag (`updpkgsums` inside [`packaging/`](../packaging/)).
6. Regenerate [`packaging/.SRCINFO`](../packaging/.SRCINFO) with `makepkg --printsrcinfo > .SRCINFO` and verify with `makepkg -si`.
7. Merge the packaging change in its own pull request.

The checksum can only be pinned after the tag exists, which is why packaging is a separate step.

## The PKGBUILD

- Builds the release tarball, never the working tree, with `--locked`/`--frozen` and `--features libsystemd,libalpm` for both `build()` and `check()`.
- Follows the Arch Rust package guidelines (`cargo fetch` in `prepare()`, `RUSTUP_TOOLCHAIN=stable`, `CARGO_TARGET_DIR=target`).
- Installs the binary, the man page, the license, the README and [`examples/config.toml`](../examples/config.toml).
- `makepkg` output under [`packaging/`](../packaging/) is git-ignored.

## AUR

An AUR package is planned (issue #9) and does not exist yet.
