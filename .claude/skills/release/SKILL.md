---
name: release
description: How my-drive is versioned, built in CI and released: GitHub Actions, Flatpak, .rpm and .deb, changelog, tags. Linux only. Read before changing CI or cutting a release.
---

# CI and releases

## CI (`.github/workflows/ci.yml`)
- Triggers: every push and pull request.
- Linux only. Two build jobs, each running `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test --workspace`:
  - a Debian 13 container with the distribution's own Qt 6.8, the oldest we support;
  - a current Fedora container with the distribution's own Qt, the newest.
- `cargo deny check` (advisories, licences: all GPL-3.0 compatible, bans).
- A Flatpak build.
- Cache cargo and Qt downloads. CI must be green; a red CI is fixed before anything else.

## Who releases
Only the owner decides when a release goes out, after testing the build on real accounts. Without
their word: no `vX.Y.Z` tag, no GitHub release, nothing published. Everything else in this file can
be prepared in advance.

## Versions
- Semantic Versioning, one version for the workspace. `CHANGELOG.md` in Keep a Changelog form:
  user-facing words, `Unreleased` on top.
- Release: move `Unreleased` under the new version and date, bump `Cargo.toml`, commit
  "Release X.Y.Z: <headline>", tag `vX.Y.Z`, push, create the GitHub release with that changelog
  section as notes, attach the packages and their SHA-256 checksums.

## Packages
- Flatpak (`packaging/flatpak/`, KDE runtime), submitted to Flathub at the first release.
- `.rpm` (built in the Fedora container) and `.deb` (built in the Debian 13 container, against the
  system Qt) with the systemd user unit and the D-Bus
  activation file; the only packages with files on demand (FUSE).
