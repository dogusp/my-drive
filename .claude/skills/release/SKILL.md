---
name: release
description: How my-drive is versioned, built in CI and released: GitHub Actions, Flatpak, .rpm and .deb, changelog, tags. Linux only. Read before changing CI or cutting a release.
---

# CI and releases

## CI (`.github/workflows/ci.yml`)
- Triggers: every push and pull request; a newer run on the same ref cancels the older one.
  `permissions: contents: read`, checkout without persisted credentials.
- Linux only. Two build jobs, each running `cargo fmt --all --check`,
  `cargo clippy --locked --workspace --all-targets -- -D warnings`,
  `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps` and
  `cargo test --locked --workspace` with `QT_QPA_PLATFORM=offscreen` (CI has
  no screen; on the owner's machine these tests are visible, `CLAUDE.md`). Packages are installed as
  root; everything after that runs as an unprivileged user `ci` (the job's default shell is
  `setpriv … {0}`, root steps say `shell: bash`), because tests of process and file ownership
  (PR_SET_DUMPABLE, /proc) prove nothing as root. Both jobs install `dbus-daemon`: the bus tests
  fail, never skip, without it.
  - `debian-13`: a `debian:trixie` container with the distribution's own Qt 6.8, the oldest we
    support; it also runs `cargo +<rust-version> check --locked --workspace --all-targets` with
    the minimum Rust read from `rust-version` in `Cargo.toml`;
  - `fedora`: a container of the current numbered Fedora release (`fedora:45` today) with the
    distribution's own Qt, the newest. A number, not `latest`, so the base never moves under us
    overnight; **bump it when a Fedora release comes out (April and October)**, in its own commit,
    together with the `packaging` job's image and its security threshold (below).
  - Rust stable through rustup, with clippy and rustfmt.
  - `lld` in both: cxx-qt's build script (`qt-build-utils`) links Qt programs with lld, gold or
    mold, because GNU ld.bfd, the default linker, fails on them. lld rather than gold because
    gold is deprecated upstream (binutils 2.44) and lld is packaged everywhere we build.
- `deny`: `cargo deny --locked check` with `deny.toml` (advisories incl. unmaintained and yanked,
  licences all GPL-3.0-or-later compatible, bans, crates.io only). cargo-deny is the release
  binary pinned by version and SHA-256 in the workflow.
- `licenses`: the generator's tests, then `python3 -I packaging/licenses/generate.py --check`,
  which regenerates `THIRD-PARTY-LICENSES` from `Cargo.lock` and fails with the difference when
  the committed file is out of date. cargo-about is the release binary pinned by version and
  SHA-256 in the workflow, and the same version as `CARGO_ABOUT_VERSION` in the script, which
  refuses any other: bump both together.
- `packaging`: the files packages install, in the same pinned Fedora container as `fedora`
  (bumped with it), as the unprivileged user `ci`; no Rust. The tools exit 0 on warnings, so a
  step fails on any output. What each check does and how to run it by hand:
  `packaging/README.md`, "Checking the files".
  - `desktop-file-validate --warn-kde` on the desktop entry;
  - the SVG icons: `xmllint --noout`, no `href`, `<image`, `data:`, `<script`,
    `<foreignObject`, `@import`, external `url(` or `on…=` handler, the documented `viewBox`
    sizes, and `rsvg-convert` renders each at the hicolor sizes;
  - `systemd-analyze --user verify` on a copy of the unit whose only change is `ExecStart=`
    pointing at a stand-in executable (building the daemon in this job would add a toolchain and a
    full build to prove a path the package creates; the build jobs prove it builds), plus checks
    that the real `ExecStart=` is `/usr/bin/my-drived` and `Slice=` is a slice systemd ships;
  - `systemd-analyze --user security --offline=yes --threshold=61`: the unit's exposure score on
    Fedora 45 (6.1) as a regression guard. **Re-measure it when the Fedora image is bumped**, lower
    it when hardening is added, never raise it without a reason in the unit file;
  - the names agree: unit `BusName=` = activation `Name=` = `BUS_NAME` in `crates/ipc`, the
    activation file named after it, `SystemdService=` = the unit's file name, `Exec=` =
    `ExecStart=` = `/usr/bin/<daemon binary>`, and the desktop file, its `Icon=` and the icons
    named after `APP_ID` (`app/src/lib.rs`), its `Exec=` the window's binary.
  - the workflow scripts: the tests of `.github/scripts/shellcheck_workflows.py`, then the script
    itself, which shellchecks every `run:` script of every workflow with its effective shell
    (step `shell:`, else job, else workflow `defaults`, else GitHub's `bash`) and reports findings
    at the workflow's line and column. It exists because actionlint skips the `setpriv` steps
    (below). A shell that is not bash or sh fails it until the script is taught that shell.
    shellcheck is the upstream release binary pinned by version and SHA-256 (the digest GitHub
    lists for the asset), not Fedora's package; PyYAML comes from Fedora (`python3-pyyaml`).
    A finding is fixed, or disabled with `# shellcheck disable=SCxxxx` and a reason on the line
    above it in the script.
  - `shellcheck` on the scripts of `packaging/`.
- `packages` (`packages.yml`, also called by the release workflow): `packaging/run.sh` for Fedora,
  openSUSE, Debian 13, Ubuntu 26.04 and the Flatpak, side by side: built offline from one set of
  sources, linted, installed, upgraded and removed in containers. It keeps no package: only the
  release workflow asks for that. The same script runs locally; what it does and the files it
  uses are in `packaging/README.md`.
- `hooks`: the tests of `.claude/hooks`.
- Every third-party action pinned to a full commit SHA with its version in a comment;
  `.github/dependabot.yml` proposes updates once a month. Tools a step downloads are pinned by
  version and SHA-256.
- Cache: cargo registry and `target/` per job (`Swatinem/rust-cache`), written only from `main`.
  Qt comes from the distribution's packages, so there is no Qt download to cache.
- CI must be green; a red CI is fixed before anything else. The main session checks workflow changes
  locally (agents run nothing) with
  `actionlint` (with `shellcheck` on the path) and
  `python3 -I .github/scripts/shellcheck_workflows.py` before pushing. actionlint runs shellcheck
  only on steps whose shell it recognises (`shell: bash`); it skips the steps that run under the
  jobs' `setpriv …` default shell (checked with a planted unquoted variable, 2026-12-15: actionlint
  passed it, the script failed it at the right line and column). CI's `packaging` job runs the
  script, so a step cannot slip through.

## Who releases
Only the owner decides when a release goes out, after testing the build on real accounts. Without
their word: no `vX.Y.Z` tag, no GitHub release, nothing published. Everything else in this file can
be prepared in advance.

## Versions
- Semantic Versioning, one version for the workspace. `CHANGELOG.md` in Keep a Changelog form:
  user-facing words, `Unreleased` on top.
- The version stands in `Cargo.toml` only; `packaging/package.py check` compares everything that
  repeats it, and `package.py bump X.Y.Z` writes it everywhere, dates the changelog and lists the
  release in the AppStream metainfo.
- Release: the steps are in `packaging/README.md`, "Releasing". `.github/workflows/release.yml` builds
  the packages of the tag and makes a **draft** GitHub release with the changelog section as
  notes and the SHA-256 checksums. It starts only by hand, by the owner, on a tag, and only once
  the owner has set the repository variable `RELEASES_ENABLED`. Never set it, start it or tag for
  them.

## Third-party licences
- Our programs statically link Rust crates under MIT, Apache-2.0, BSD, ISC, Zlib, Unicode and
  other licences that require their notices to travel with the binary, and the window bundles
  Inter (OFL-1.1) and Lucide (ISC). `THIRD-PARTY-LICENSES` at the top of the repository holds all
  of them: what is built into `my-drive` and `my-drived` (normal and build dependencies, proc
  macros included; dev-dependencies and the test-only crates excluded), each with its licence's
  full text. How to regenerate it: docs/DEVELOPMENT.md, "Third-party licences".
- **Committed, and checked by CI, not generated at package build time** (2026-12-15). Reasons:
  - Package builds are offline and use only the distribution's or the runtime's tools: the
    Flatpak builds in Flathub's sandbox from vendored sources, Fedora and Debian builders have
    no cargo-about. A committed file is simply installed; generating it would mean building
    cargo-about inside every package build.
  - Review: a change to `Cargo.lock` shows, in the same diff, which notices it adds, removes or
    changes, so a new licence or a new copyright holder is seen before it ships.
  - The window shows the same file on its About page (DESIGN §9.5) and can embed it at build
    time without any tool.
  The cost, a file to regenerate with every `Cargo.lock` change, is carried by CI's `licenses`
  job, which fails with the difference when it is forgotten.
- Generation is reproducible: `cargo fetch --locked`, then cargo-about offline (`--frozen`), so
  the output depends only on `Cargo.lock`, the crates' files, `about.toml` and the pinned
  cargo-about, never on ClearlyDefined or any other network service.
- `about.toml` accepts exactly the licences of `deny.toml`; when one is added to or removed from
  `deny.toml`, the same change goes into `about.toml`.
- Every package installs `LICENSE` and `THIRD-PARTY-LICENSES` together (`packaging/README.md`).

## Packages
- Flatpak (`packaging/flatpak/`, KDE runtime), submitted to Flathub at the first release.
- `.rpm` (`packaging/rpm/`: Fedora, openSUSE) and `.deb` (`packaging/debian/`: Debian 13, Ubuntu
  26.04), each built against its system's own Qt: `my-drive-daemon` (with the systemd user unit
  and the D-Bus activation file), `my-drive` and `my-drive-cli`; the only packages with files on
  demand (FUSE, phase 3).
