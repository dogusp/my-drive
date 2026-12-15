# my-drive

The owner's own cloud drive client **for Linux, and only Linux**: Rust core, Qt Quick interface, the
same product on every distribution and desktop. Windows and macOS have their providers' own clients;
Linux is the one left without, and that is the gap this project fills. OneDrive first, then Google
Drive, then more. It stands on its own: no code is shared with the owner's other projects.

Read `docs/ARCHITECTURE.md` and `docs/ROADMAP.md` before any work: they are the plan.

## Hard rules

- **Never lose a file.** Every change to the sync engine is judged by this first (ARCHITECTURE §6):
  deletes go to recycle bins and trash, conflicts keep both copies, mass deletions stop and ask,
  writes are atomic. A change to the engine comes with tests that try to break it.
- **Everything is written in English**: code, comments, file names, docs, commit messages.
- **Free and open source, forever** (the owner's rule, 2026-12-14): GPL-3.0-or-later. No paid tier,
  no paid features, no ads, no telemetry, no server of ours. Never add anything that phones home.
- **Linux only** (the owner's rule, 2026-12-15). No Windows or macOS code, packages, CI jobs or
  plans; nothing in the design gives way for them.
- **The same product on every desktop.** No dependency on KDE, GNOME or any desktop: no Kirigami, no
  desktop styles, no KDE Frameworks, no KIO or GVfs plug-ins. Our own controls draw everything; fonts
  are bundled. Only freedesktop standards and portals (notifications, Secret Service, trash,
  background, light/dark preference). The daemon and the CLI also run without a desktop.
- **The boundary.** All logic and state live in Rust (`crates/`), run by the daemon; QML only draws
  and reports input. The window and the CLI reach the core only through the daemon's D-Bus interface.
- **Secrets.** Refresh tokens only in the Secret Service; never in files, logs, test fixtures or
  commits. The app is a public client and has no client secret.
- **The repository is public** (github.com/dogusp/my-drive). Nothing private goes in: no real files,
  account names, tenant ids of real organisations, host names, IPs or credentials. Check the diff
  before every commit. The commit email is the GitHub noreply address (set in this repo's config).
- **Decisions are recorded**: each one with its date in the list below and its reasoning in the
  docs (see "How to work").
- **No shortcuts** (the owner's rule, 2026-12-15). Nothing is solved the quick way: no stub left
  behind, no workaround in place of the cause, no test skipped, weakened or left for later. Every
  change comes with its complete tests (unit, integration, property and fuzz where they apply), and
  every change that touches a provider, sign-in or the sync engine runs the **live tests** against the
  test accounts before it counts as done. Until the test accounts exist, such a milestone is marked
  "waiting for live tests" in ROADMAP, never done.
- **Verification is real.** Something works only after it ran; say which desktops it ran on. Never
  test sync against a real account holding real files.

## How to work (the owner's standing instructions, 2026-12-14)

- **Do not ask; decide and continue.** Every decision, technical or visual, is taken by industry
  standards and by what is easiest for the user, written down with its reason (`docs/DESIGN.md` for
  the interface, ARCHITECTURE or this file for the rest) and the work goes on. The owner reviews
  afterwards. Only what truly needs the owner's own hands (an account in their name, a payment, a
  registration in their Microsoft or Google account) is listed under "Things the owner has to do by
  hand" in ROADMAP; everything else continues meanwhile, with fixtures and fakes where needed.
- **End to end, industry standard.** A milestone is built through every layer (core, bridge,
  interface, tests, docs, CI) to production quality, not as a prototype: typed errors, no panics in
  library code, documented public APIs, accessible and keyboard-operable interface, light and dark.
- **Tests always run.** Unit, integration (recorded fixtures), property and fuzz tests, live tests
  against the test accounts when they exist, and running the app on GNOME and KDE Plasma. Before every
  commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`. The `testing` skill has the details. Report real results only.
- **Work as a team of agents.** Plan the milestone, then hand independent parts to the agents in
  `.claude/agents/` in parallel: `rust-core`, `provider-api`, `sync-engine`, `platform-integration`
  for the core, `qml-ui` for the interface after `ux-designer` has decided how it works,
  `test-engineer` after every change, `code-reviewer` and `security-reviewer` on every diff before
  it is committed, `release-engineer` for CI and packages. Fix what the reviewers find before
  committing.
- **Skills** in `.claude/skills/`: `cxx-qt-bridge`, `qml-controls`, `testing`, `release`,
  `graph-drive`, `sync-safety`. Read the relevant one before working in its area.
- **Commit and push to `main` without asking**: the owner's standing approval for this repository
  (2026-12-14). Small commits, each passing the checks above; no AI attribution trailers in commit
  messages. CI must stay green; a red CI is fixed first.
- **Never release on your own.** No version tag, no GitHub release, no package published
  (Flathub, .rpm, .deb) until the owner has tested the build on real accounts and says to release
  (the owner's rule, 2026-12-14). Until then, prepare everything a release needs (changelog,
  packaging, CI) and stop there.

## Working conventions

- Development and testing happen on the owner's Fedora machine (2026-12-15). The app runs on
  GNOME and KDE Plasma before a milestone is done; CI builds on Debian 13 and Fedora.
- Small, tested steps that follow the roadmap's milestones; mark a milestone done in ROADMAP.md in
  the change that finishes it.
- **Self-contained.** This project shares no code with the owner's other projects (`my-mail`,
  `my-kde`): its backend and its interface are its own. No shared crates or QML modules; what looks
  similar elsewhere is written here again, the way this project needs it.

## Design decisions

- **Rust + Qt Quick, `cxx-qt` bridge** (2026-12-14): one look of our own, identical on every
  desktop; Qt is a library here, not KDE, and brings Wayland, AT-SPI accessibility and input methods.
- **Linux only** (2026-12-15, the owner): Windows and macOS left the plan (ARCHITECTURE §1).
- **Two processes** (2026-12-15): the daemon `my-drived` (no Qt) and the window `my-drive`, over
  D-Bus with `zbus`; plus `my-drive-cli` for headless machines (ARCHITECTURE §4).
- **The user's own client id** as an advanced setting per provider (2026-12-15, ARCHITECTURE §5).
- **Minimum Qt 6.8** (2026-12-15), the oldest we build against: native packages need Debian 13+,
  Ubuntu 25.04+ or a current Fedora/openSUSE; older releases use the Flatpak (ARCHITECTURE §9).
- **Local identity by (file system id, inode, birth time)** (2026-12-15), never `st_dev`
  (ARCHITECTURE §6).
- **Tokens: the Secret Service only**, not the Secret portal (2026-12-15); a server with nobody
  logged in waits for the owner's decision (ARCHITECTURE §8, ROADMAP).
- **Name: `my-drive`** (2026-12-14), a technical name.
- **OneDrive first, as a synced folder** (2026-12-14); files on demand in phase 3, through FUSE.
- **Packaging** (2026-12-14, Linux only since 2026-12-15): Flatpak for sync-folder mode, with the
  permissions listed in ARCHITECTURE §9; .rpm and .deb for files on demand (FUSE is not allowed in
  Flatpak's sandbox).
- **The look**: to be decided by `ux-designer` by industry standards and ease of use, before the
  first screen is built.
