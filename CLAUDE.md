# my-drive

The owner's own cloud drive client: **Rust core, Qt Quick interface, the same product on every
platform** (any Linux distribution and desktop, Windows, macOS). OneDrive first, then Google Drive,
then more. A sister project, `my-mail` (a mail client), is built the same way in its own repository,
and `my-kde` is the owner's KDE theme.

Read `docs/ARCHITECTURE.md` and `docs/ROADMAP.md` before any work: they are the plan.

## Hard rules

- **Never lose a file.** Every change to the sync engine is judged by this first (ARCHITECTURE §6):
  deletes go to recycle bins and trash, conflicts keep both copies, mass deletions stop and ask,
  writes are atomic. A change to the engine comes with tests that try to break it.
- **Everything is written in English**: code, comments, file names, docs, commit messages.
- **Free and open source, forever** (the owner's rule, 2026-12-14): GPL-3.0-or-later. No paid tier,
  no paid features, no ads, no telemetry, no server of ours. Never add anything that phones home.
- **The same product everywhere.** No dependency on KDE, GNOME or any desktop: no Kirigami, no
  desktop styles, no KDE Frameworks, no KIO or GVfs plug-ins. Our own controls draw everything; fonts
  are bundled. On Linux only freedesktop standards and portals (notifications, Secret Service, trash,
  background, light/dark preference).
- **The boundary.** All logic and state live in Rust (`crates/`); QML only draws and reports input.
  The macOS File Provider extension is the one Swift part (phase 3).
- **Secrets.** Refresh tokens only in the OS credential store; never in files, logs, test fixtures or
  commits. The app is a public client and has no client secret.
- **The repository is public** (github.com/dogusp/my-drive). Nothing private goes in: no real files,
  account names, tenant ids of real organisations, host names, IPs or credentials. Check the diff
  before every commit. The commit email is the GitHub noreply address (set in this repo's config).
- **Visual decisions belong to the owner**: propose options (a design canvas), never settle the look
  alone. Record each decision with its date below.
- **Verification is real.** Something works only after it ran; say which platforms it ran on. Never
  test sync against a real account holding real files.

## Working conventions

- Development happens on Windows; Linux is tested in a Fedora VM. Build and run on both.
- Small, tested steps that follow the roadmap's milestones; mark a milestone done in ROADMAP.md in
  the change that finishes it.
- Code shared with `my-mail` (sign-in, the Graph client, the controls and the theme) is written to
  be extracted into a shared crate and QML module later: no drive-specific names in it.

## Design decisions

- **Rust + Qt Quick, `cxx-qt` bridge** (2026-12-14), the same stack as `my-mail`.
- **Name: `my-drive`** (2026-12-14), a technical name in the family of `my-kde` and `my-mail`.
- **OneDrive first, as a synced folder** (2026-12-14); files on demand in phase 3, through each
  platform's own mechanism.
- **Packaging** (2026-12-14): Flatpak for sync-folder mode, native Linux packages for files on demand
  (FUSE is not allowed in Flatpak's sandbox), an installer on Windows, an app bundle on macOS.
- **The look**: not drawn yet.
