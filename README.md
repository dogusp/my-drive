# my-drive

A native, cross-platform cloud drive client written in **Rust** with a **Qt Quick** interface:
OneDrive, Google Drive and more in one app, the same on every Linux distribution and desktop, on
Windows and on macOS. Free and open source for good.

> **Status: planning.** There is no code yet. The plan is written down in
> [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/ROADMAP.md](docs/ROADMAP.md).

## What it will be

- **OneDrive first** (personal, work and school), then **Google Drive**, then more providers.
- **A synced folder** for each account, with selective sync: choose which folders come down.
- **Files on demand** later: every file is listed, and its content comes down when you open it, the
  way OneDrive does on Windows and iCloud does on macOS.
- **Your files are safe.** Nothing is ever deleted for good by the sync: deletions go to the
  provider's recycle bin and the system's trash, and a conflict always keeps both copies.
- **The same product everywhere.** It draws its own interface and does not take the look of the
  desktop it runs on.

## Principles

- **Free and open source, forever.** GPL-3.0-or-later. No paid tier, no paid features, no ads.
- **No server of ours.** The app talks to your cloud provider directly. No account with us, no
  telemetry, no analytics.
- **Your sign-in stays with your system**: tokens in the operating system's credential store, never
  in our files or logs.

## Technology

Rust (core: accounts, provider clients, the sync engine, the local state) · Qt 6 Qt Quick (interface,
drawn by our own controls) · `cxx-qt` (the bridge) · SQLite (the sync state) · per-platform file
system layers for files on demand (FUSE on Linux, the Cloud Files API on Windows, File Provider on
macOS). Packages: Flatpak and native packages on Linux, an installer on Windows, an app bundle on macOS.

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).
