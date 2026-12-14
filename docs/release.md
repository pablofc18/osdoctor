# Release and packaging

## Versioning

- The version lives only in [`Cargo.toml`](../Cargo.toml); `model::VERSION` reads it at build time, so `osdoctor version` cannot drift.
- The man page header (`.TH` line in [`man/osdoctor.1`](../man/osdoctor.1)) carries the version and date and is updated by hand.
- Releases are tags `vX.Y.Z` on `main`. `c-final` is the frozen C implementation, not a release.
- Until 1.0 the project still treats check IDs, the JSON schema and exit codes as stable ([`output.md`](output.md)).

## Cutting a release

1. Bump `version` in [`Cargo.toml`](../Cargo.toml), refresh [`Cargo.lock`](../Cargo.lock) (`cargo build`), and update the man page header.
2. Merge that through a pull request with CI green, then tag the merge commit `vX.Y.Z` and push the tag.
3. In [`packaging/PKGBUILD`](../packaging/PKGBUILD), set `pkgver`, reset `pkgrel=1`, and pin `sha256sums` to the GitHub tarball of the tag (`updpkgsums` inside [`packaging/`](../packaging/)).
4. Regenerate [`packaging/.SRCINFO`](../packaging/.SRCINFO) with `makepkg --printsrcinfo > .SRCINFO` and verify with `makepkg -si`.
5. Merge the packaging change in its own pull request.

The checksum can only be pinned after the tag exists, which is why packaging is a separate step.

## The PKGBUILD

- Builds the release tarball, never the working tree, with `--locked`/`--frozen` and `--features libsystemd,libalpm` for both `build()` and `check()`.
- Follows the Arch Rust package guidelines (`cargo fetch` in `prepare()`, `RUSTUP_TOOLCHAIN=stable`, `CARGO_TARGET_DIR=target`).
- Installs the binary, the man page, the license, the README and [`examples/config.toml`](../examples/config.toml).
- `makepkg` output under [`packaging/`](../packaging/) is git-ignored.

## AUR

An AUR package is planned (issue #9) and does not exist yet.
