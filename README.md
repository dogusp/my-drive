# my-drive

A native cloud drive client **for Linux**, written in **Rust** with a **Qt Quick** interface:
OneDrive, Google Drive and more in one app, the same on every distribution and every desktop.
Free and open source for good.

> **Status: early development (milestone M0, the skeleton).** Nothing syncs yet. The plan is
> written down in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
> [docs/ROADMAP.md](docs/ROADMAP.md); how to build and test is in
> [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Why

Windows and macOS users get their cloud provider's own client. Linux users get a command-line
tool, a paid app, or a file manager that can browse the cloud but not keep a folder in sync.
my-drive is the client Linux has been missing: a real app, free, for every provider.

## What it will be

- **OneDrive first** (personal, work and school), then **Google Drive**, then more providers.
- **A synced folder** for each account, with selective sync: choose which folders come down.
- **Files on demand** later: every file is listed, and its content comes down when you open it.
- **Your files are safe.** Nothing is ever deleted for good by the sync: deletions go to the
  provider's recycle bin and your trash, and a conflict always keeps both copies.
- **Every desktop.** GNOME, KDE Plasma, Xfce, Cinnamon, tiling window managers; a small background
  service, and a command-line tool for sessions without a desktop.

## Principles

- **Free and open source, forever.** GPL-3.0-or-later. No paid tier, no paid features, no ads.
- **No server of ours.** The app talks to your cloud provider directly. No account with us, no
  telemetry, no analytics.
- **Your sign-in stays with your system**: tokens in your keyring (the Secret Service), never in
  our files or logs.

## Technology

Rust (core: accounts, provider clients, the sync engine, the local state, a D-Bus background
service) · Qt 6 Qt Quick (the window, drawn by our own controls) · `cxx-qt` (the bridge) · SQLite
(the sync state) · freedesktop standards and portals · FUSE for files on demand. Packages: Flatpak,
.rpm and .deb.

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE). The notices of the crates, fonts and icons built into
the programs are in [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES).
