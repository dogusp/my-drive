---
name: release
description: How my-drive is versioned, built in CI and released: GitHub Actions, Flatpak, Windows installer, macOS bundle, changelog, tags. Read before changing CI or cutting a release.
---

# CI and releases

## CI (`.github/workflows/ci.yml`)
- Triggers: every push and pull request.
- Jobs on `ubuntu-latest`, `windows-latest`, `macos-latest`: install Qt (pinned version) and Rust,
  then `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test --workspace`.
- `cargo deny check` (advisories, licences: all GPL-3.0 compatible, bans) on Linux.
- A Flatpak build on Linux.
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
- Linux: Flatpak (`packaging/flatpak/`), submitted to Flathub at the first release.
- Windows: an `.msi` installer.
- macOS: an app bundle in a `.dmg` (unsigned until the signing decision in ROADMAP).
