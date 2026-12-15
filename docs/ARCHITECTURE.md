# Architecture

This is the plan the code will follow. When the code and this file disagree, one of them is wrong:
fix it in the same change.

## 1. Goals that shape every decision

1. **Never lose a file.** A sync client that deletes the wrong thing is worse than none. Every rule
   below gives way to this one.
2. **Linux, and only Linux** (the owner's decision, 2026-12-15). Windows and macOS have their
   providers' own clients; Linux has no official client. my-drive is built for Linux alone, and
   for all of it: any distribution, any desktop (GNOME, KDE Plasma, Xfce, Cinnamon, tiling window
   managers) and sessions without a desktop (§8, "Secrets", says what those need).
3. **The same product on every desktop.** The app draws its own controls; nothing depends on KDE,
   GNOME or any desktop's style. Only freedesktop standards and portals are used.
4. **Native, light and quiet.** It runs in the background all day: low memory, no CPU at rest,
   no busy polling. With the window closed, Qt is not loaded at all (§4).
5. **Free, open, private.** GPL-3.0-or-later, no server of ours, no telemetry.

## 2. Languages and the boundaries

| Layer | Language | Owns |
| --- | --- | --- |
| Core | **Rust** (edition 2024, stable toolchain) | accounts, sign-in, provider clients, the sync engine, the state database, every rule |
| Daemon | **Rust** | runs the core in the background, serves it over D-Bus, the tray icon; no Qt |
| Window | **Rust with `cxx-qt`** + **QML** (Qt Quick) | a D-Bus client of the daemon: Qt models fed from it, drawing and input |
| CLI | **Rust** | a D-Bus client of the daemon, for terminals and headless machines |
| Files on demand | **Rust** (FUSE) | showing remote files in the local file system, phase 3 (§7) |

**The boundary rules:** QML never decides anything; the core never knows about pixels; the window
and the CLI never touch the state database or a provider: everything goes through the daemon.

## 3. Repository layout (planned)

```
Cargo.toml                 workspace
crates/
  drive-model/             plain types: Account, Item (file/folder), ItemId, Revision, Hash… (no I/O)
  auth/                    OAuth 2.0 (code + PKCE, loopback redirect; device code for headless), token refresh, Secret Service
  remote/                  the Remote trait every provider implements (§5)
  onedrive/                Microsoft Graph drive client
  gdrive/                  Google Drive API v3 client (phase 2)
  local/                   the local side: scanning, inotify watching, hashing
  state/                   SQLite: the last synced state of every item on both sides
  sync/                    the sync engine: compare, plan, execute, conflicts (§6)
  desktop/                 freedesktop integration: trash, notifications, portals, the tray icon, inhibit, network (§8)
  ipc/                     the D-Bus interface (zbus): types and proxies shared by daemon, window and CLI
  core/                    the engine host: accounts, scheduling, commands in, events out
  vfs/                     FUSE file system (fuser), phase 3
daemon/                    my-drived: main.rs, the D-Bus service, wiring the tray icon from desktop/
app/                       my-drive: the window
  src/                     main.rs, the cxx-qt bridge (D-Bus → Qt models)
  qml/                     accounts, status, activity, conflicts, settings, our controls
  resources/               bundled fonts and icons
cli/                       my-drive-cli
packaging/
  flatpak/                 io.github.dogusp.MyDrive (sync-folder mode)
  rpm/ deb/                native packages (needed for files on demand, §9)
  systemd/                 the user unit for the daemon
  dbus/                    the D-Bus activation file
docs/
```

Folder names are short; Cargo package names carry the project's prefix (`my-drive-core`,
`my-drive-sync`…), so none clashes with a crate of the standard library such as `core`.

## 4. Processes, threads and data flow

**Two processes** (decided 2026-12-15): the daemon `my-drived` runs the engine; the window
`my-drive` is started only when the user wants to look at something and exits when closed.

- **Why:** at rest the daemon is a small Rust process; Qt (tens of megabytes) is loaded only while
  a window is open. The same daemon serves machines without a desktop, the CLI talks to it the same
  way the window does, and a crash in the interface never stops a sync.
- **IPC:** the D-Bus session bus through `zbus` (pure Rust). The daemon owns
  `io.github.dogusp.MyDrive.Daemon`; the application id `io.github.dogusp.MyDrive` belongs to the
  window, which uses it to stay single-instance (starting the app again raises the open window).
  The interface lives in `crates/ipc`: commands as methods, state as properties, events as signals.
  It carries file names, states and progress, **never tokens, pre-authenticated URLs or file
  contents**. Every argument is untrusted input: paths are confined to the sync roots and checked
  in the daemon.
- **Who may call:** the session bus is no boundary against the user's own unsandboxed programs, but
  sandboxed ones are kept out. The daemon identifies each caller with `GetConnectionCredentials`
  (the process fd or pid, then its `/proc/<pid>/root/.flatpak-info`), the way portals do, and
  refuses sandboxed callers other than our own app id. The methods that can hand data out or
  remove the safety net (approving a stopped mass deletion, adding an account or a sync root,
  changing the client id, later creating share links) are accepted only from our own window and
  CLI. The sign-in browser is opened by the daemon; the window never opens a URL or path it
  received without showing it first.
- **One daemon per user:** owning the bus name is the lock. The window starts the daemon through
  D-Bus activation when it is not running; the activation file names
  `SystemdService=my-drived.service`, so being activated and starting at login run the same unit.
- **Threads:** the daemon is a Tokio runtime. In the window, Qt's main thread draws; a Tokio thread
  holds the D-Bus proxy and delivers its signals to the Qt thread with `qt_thread().queue`.

## 5. Providers

Every provider implements one `Remote` trait: list a folder, get changes since a cursor, download
(ranged), upload (simple and resumable), create folder, move/rename, trash, and report its hash type
and quota. The engine knows nothing provider-specific.

**OneDrive (phase 1), through Microsoft Graph**
- Sign-in: Microsoft identity platform v2, authority `common` (personal, work and school accounts),
  authorisation code with PKCE as a public client (no client secret), the system browser and a
  loopback redirect. The refresh token goes to the Secret Service (§8).
  - PKCE with `S256` and a fresh `state`, compared before the code is used.
  - The listener binds `127.0.0.1` only (never `0.0.0.0`) on a random port, accepts one matching
    request, then closes; it times out. The redirect is registered as `http://127.0.0.1` (RFC 8252
    §8.3) if Entra accepts it, otherwise `http://localhost`, and the listener binds `127.0.0.1`
    either way. The reply page is static, loads nothing, and shows any error text escaped.
  - Without a browser on the machine (the CLI): first a flow that keeps PKCE (the CLI prints the
    sign-in address, the user signs in on another device and pastes the final redirect address
    back), then the device code flow. Device codes are what phishing campaigns abuse and many
    tenants block them, so the CLI only starts one itself and prints the verification address only
    after checking its host is Microsoft's.
  - Authorisation codes, verifiers and tokens are never logged.
  Scopes: `offline_access`, `User.Read`, `Files.ReadWrite.All` (own files and files shared with
  you). SharePoint document libraries need `Sites.ReadWrite.All`, which many organisations reserve
  for administrator approval, so they come later and only when asked for.
- Changes: `GET /me/drive/root/delta`, keeping the delta link per account. Personal and work
  drives differ in details (deleted items, what a delta page carries); both are tested.
- Uploads: simple `PUT` for small files, an **upload session** for large ones (chunks a multiple of
  320 KiB), resumed after a restart. An upload session's `uploadUrl` and a download URL are
  pre-authenticated, so they are secrets: never logged; `uploadUrl` is kept only in the state
  database and deleted when the session ends; download URLs are never stored.
- Hash: **QuickXorHash**, the one hash every OneDrive type reports; implemented in `onedrive/`.
- Throttling: obey `Retry-After` on `429`/`503`; back off, never hammer.
- No push (webhooks need a public server); delta is polled, faster while local changes are pending.

**Google Drive (phase 2), Drive API v3**
- Changes: `changes.getStartPageToken` and `changes.list`.
- Uploads: resumable uploads. Hashes: `md5Checksum` / `sha256Checksum` for binary files.
- Google Docs, Sheets and Slides have no file content: they appear as small link files that open
  in the browser (optionally exported copies). A link file is a `.desktop` entry of `Type=Link`
  with only `URL=` (never `Exec`), not executable, its URL built by us from a validated file id,
  never copied from metadata.
- Scope: full `drive` access is a *restricted scope* (Google's verification and a yearly security
  assessment for a public app); `drive.file` is not restricted but only sees files the app created
  or the user picked. A decision for the owner (ROADMAP). Google's device flow allows only narrow
  scopes, so headless Google sign-in is decided with it.
- Google's installed-app clients come with a `client_secret` that Google documents as not
  confidential; how that meets the "no client secret" rule is decided before phase 2 (ROADMAP).

**The user's own client id** (decided 2026-12-15): an advanced setting per provider lets the user
sign in with an app registration of their own instead of the built-in one, the way rclone does.
Only the client id is configurable; the authority, token and API endpoints stay the provider's
fixed `https` addresses.
It works around tenants that require administrator consent for our app and Google's limits on
unverified apps, and costs the project nothing. A Google app the user creates for this must be
published ("In production", unverified is enough): one left in "Testing" gets refresh tokens that
expire after seven days; the settings page says so.

**Transport:** all traffic is HTTPS through `rustls` with the system's root store
(`rustls-platform-verifier`, so corporate proxies with their own root work), with no switch that
turns verification off. `Authorization` is never sent after a redirect to another host (download
URLs live on other hosts). The only plain HTTP is the loopback sign-in listener.

**Later:** Dropbox, Box, Nextcloud/WebDAV, others, each as one more `Remote`.

## 6. The sync engine

- **Three trees:** the local tree, the remote tree and the **base**, the state both had at the
  last successful sync, kept in SQLite. Every decision compares each side with the base, never the
  two sides with each other, so a change and a deletion are always told apart.
- **Identity:** remote items by the provider's item id. Local files by (file system id, inode,
  birth time):
  - the file system id is `statfs`'s `f_fsid`, derived from the file system's UUID (and the
    subvolume on Btrfs), never `st_dev`, which Btrfs subvolumes and device mapper renumber between
    boots;
  - the birth time (`statx` `STATX_BTIME`, on ext4, Btrfs and XFS) tells a reused inode from the
    old file: an inode with a new birth time is a new file. Where the file system gives no birth
    time, a reused inode is treated as a new file whenever its old path is gone, never as a move;
  - **an editor's save by rename** (write a temporary file, rename it over the original: vim, gedit,
    LibreOffice) gives the same path a new inode; it is an edit of that path, not a delete plus an
    upload, so OneDrive keeps the file's version history;
  - **hard links** share one inode; each path is its own file, and a shared inode never counts as
    a move while any of its paths still exists.
- **Plan, then act:** each cycle builds a plan (downloads, uploads, moves, deletes, conflicts),
  checks it against safety limits, then executes it step by step, recording each step so a crash
  or power cut resumes cleanly.
- **Safety limits:** if one cycle would delete more than a threshold (a share of the files or a
  fixed count), it stops and asks the user. A remote folder that suddenly looks empty is treated as a
  fault, not a mass deletion; so is a local sync folder that vanished (an unmounted disk).
- **Deletes are never final:** remote deletions go to the provider's recycle bin; local deletions
  go to the trash (§8). When moving to the trash fails (no usable trash directory on that mount,
  the Trash portal refuses), the file stays where it is and the user is told; it is never unlinked.
- **Check again right before acting:** between the scan and a step the user may save the file. So
  right before replacing or trashing, the target is checked again through its folder's fd against
  the base (file system id, inode, birth time, size, mtime); if it changed, the step becomes a
  conflict. A replacement uses `renameat2(RENAME_EXCHANGE)`, and the file swapped out is compared
  with the base and kept as the conflict copy if it differs; a new file uses `RENAME_NOREPLACE`.
- **Conflicts keep both:** when both sides changed, the remote version keeps the name and the local
  one is renamed with "(conflict, <device>, <date>)", and the user is told.
- **Atomic writes:** downloads go to a temporary file in the same folder and are renamed into place
  after the hash matches. Replacing a file keeps its local permission bits (OneDrive has none); a
  new file is created 0666 and a new folder 0777, both masked by the umask, never executable.
- **Symlink-safe file operations:** every operation is relative to an open fd of the sync root
  (`openat2` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS`, `renameat2`, `unlinkat`); temporary
  files are created with `O_CREAT | O_EXCL | O_NOFOLLOW`. A folder swapped for a symbolic link
  between the scan and a write cannot send the write outside the root. Local paths are built by
  joining checked single components under the root, never from a remote path string.
- **Ignored files:** temporary and lock files of common editors, and a user-editable ignore list.
- **Names one side cannot hold** are reported, never silently changed or dropped:
  - from Linux to the provider: names that are not valid UTF-8; names that differ only in case
    (Linux keeps both, OneDrive cannot); what OneDrive forbids, from Microsoft's "Restrictions and
    limitations in OneDrive and SharePoint" (checked against that page when implemented): the
    characters `" * : < > ? / \ |`, leading or trailing spaces, reserved names such as `CON`,
    `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, `.lock`, `desktop.ini`, names starting
    with `~$`, `_vti_` in a name;
  - from the provider to Linux: a name that is empty, `.` or `..`, or contains `/` (Google Drive
    allows it) or NUL; a name longer than 255 bytes in UTF-8 (OneDrive counts 255 UTF-16 units, so
    CJK names overflow); a path longer than `PATH_MAX`;
  - symbolic links (not followed, not uploaded), sockets, FIFOs and device files (skipped).

### Where a sync root may be

A sync root is refused when it is `$HOME` itself or one of its parents; when it contains or lies
inside `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_STATE_HOME`, `~/.local/bin`, `~/.ssh`, `~/.gnupg`,
`~/.var`, a trash directory or the app's own data; and when it overlaps another root. Otherwise a
shared folder could deliver an autostart entry, a systemd unit or a shell start-up file, which runs
at the next login. The app's own files never live inside a root.

### Watching the local side

- `inotify` (through `notify`) watches every folder of a sync root. Linux limits the watches and
  the inotify instances per user (`fs.inotify.max_user_watches`, `max_user_instances`); when a
  limit is reached the root falls back to periodic scans and the user is told how to raise it, in
  one sentence they can copy.
- A new folder is scanned once its own watch is in place, so files created in between are not missed.
- inotify can drop events (queue overflow): an overflow triggers a full scan of that root, and every
  root is scanned in full at start and periodically anyway. Events speed sync up; scans make it right.
- A sync folder on a network or FUSE file system (NFS, SMB, sshfs, rclone mount) or on a removable
  disk without stable inodes (FAT, exFAT) is refused with an explanation: changes made elsewhere
  are invisible to inotify, and identity by inode does not hold.

## 7. Files on demand (phase 3)

The sync engine stays the same; only how files appear locally changes. A **FUSE** file system
(`fuser` crate) lists folders from the state database and fetches file content on first read into
a cache; "always keep on this device" and "free up space" work per file and folder. FUSE is not
allowed in Flatpak's sandbox, so this mode ships in the native packages (§9). The file system is
mounted without `allow_other` or `allow_root`, with `default_permissions`; the cache folder is 0700.

## 8. Living on the Linux desktop (`crates/desktop`)

Everything goes through freedesktop standards, and through the portal when running in Flatpak:

| Need | Native packages | Flatpak |
| --- | --- | --- |
| Trash | freedesktop Trash spec (`$XDG_DATA_HOME/Trash`, `$topdir/.Trash-$uid` on other mounts) | Trash portal |
| Secrets | Secret Service (GNOME Keyring, KWallet, KeePassXC…) | the same, over the bus (`--talk-name=org.freedesktop.secrets`), not the Secret portal |
| Start at login | the systemd user unit `my-drived.service`, enabled from the settings | Background portal |
| Notifications | `org.freedesktop.Notifications` | Notification portal |
| Metered network | NetworkManager | Network Monitor portal |
| Sleep | logind: an inhibitor while a transfer must finish, `PrepareForSleep` to know about resume | Inhibit portal; logind on the system bus for resume |
| Tray icon | StatusNotifierItem, registered under the daemon's unique bus name | the same (`--talk-name=org.kde.StatusNotifierWatcher`) |
| Light/dark | the Settings portal (`color-scheme`) | the same |

- **Trash directories on other mounts** follow the Trash spec strictly: `$topdir/.Trash` only if it
  is a real directory with the sticky bit and not a symbolic link; `$topdir/.Trash-$uid` only if
  the user owns it, its mode is 0700 and it is not a symbolic link. Otherwise trashing fails and the
  file stays (§6), so another user of a shared disk cannot collect our deleted files.
- On a metered network large transfers pause (a setting); after resume from sleep the engine asks
  for the delta and scans.
- **Secrets, the only store** (the owner's rule): refresh tokens live in the Secret Service and
  nowhere else. Not the Secret portal either: it keeps an encrypted keyring file in the app's data
  folder, and "never in files" holds without exceptions.
  - **The trade-off, accepted:** in Flatpak, `--talk-name=org.freedesktop.secrets` lets the app
    reach the whole unlocked keyring, not only its own items, where the Secret portal would isolate
    it. The code searches only items with our schema attribute, talks to the Secret Service over an
    encrypted (Diffie-Hellman) session, and forces the secrets crate to its D-Bus backend (some,
    such as `oo7`, pick the portal-backed file inside a sandbox on their own; checked when
    implemented).
  - **No Secret Service** (some tiling setups, a machine without a desktop): sign-in stops with a
    clear message naming the packages that provide one. A session without a desktop works when a
    Secret Service runs in it and is unlocked, for example GNOME Keyring unlocked by PAM at an SSH
    login, or KeePassXC. A server that syncs with nobody logged in is not supported yet: it needs
    a second store (such as `systemd-creds`), which is the owner's decision (ROADMAP).
  - **Locked keyring** (the daemon started before the user unlocked it): the daemon waits for the
    collection's `Locked` property to change and then continues; it never asks the user to sign in
    again because of it.
- **The tray icon** is a StatusNotifierItem from the daemon. KDE Plasma, Xfce, Cinnamon, most
  window-manager bars and Ubuntu's GNOME show it; stock GNOME does not. So the tray is a shortcut,
  never the only way in: the window, opened from the application menu or by starting the app again,
  shows everything, and notifications speak only when something needs the user.

## 9. Packaging

| Package | Mode | Notes |
| --- | --- | --- |
| **Flatpak** `io.github.dogusp.MyDrive` on Flathub | sync folders | Qt from the current KDE runtime branch (a library, not the desktop) |
| **.rpm** (Fedora, openSUSE) and **.deb** (Debian, Ubuntu) | sync folders and files on demand | the systemd user unit, the D-Bus activation file; FUSE |

**Flatpak permissions** (`finish-args`), each with its reason:

| Permission | Why |
| --- | --- |
| `--share=network` | talking to the provider |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc`, `--device=dri` | the window |
| `--filesystem=home` | sync folders are picked anywhere in home, and portal document paths cannot be watched with inotify; a folder outside home needs `flatpak override`, and the app says so. Write access to home also reaches autostart and shell start-up files: the sync root rules (§6) keep remote content out of them |
| `--talk-name=org.freedesktop.secrets` | the refresh token in the user's Secret Service (§8) |
| `--talk-name=org.kde.StatusNotifierWatcher` | the tray icon; the item registers under its unique bus name, so no wildcard `--own-name` |
| `--system-talk-name=org.freedesktop.login1` | `PrepareForSleep`, to scan after resume |

Notifications, background running, trash, metered network and the light/dark preference go through
portals and need no permission. Flathub's linter is run on this list before the first submission.

**Qt:** 6.8 is the oldest Qt we build against. Native packages therefore need Debian 13 or newer,
Ubuntu 25.04 or newer, or a current Fedora or openSUSE; older releases (Ubuntu 24.04 ships Qt 6.4)
use the Flatpak.

## 10. The interface

Our own controls on Qt Quick's Basic style, one `Theme` singleton with light and dark tokens,
bundled fonts, keyboard-first, accessible (AT-SPI through Qt). Screens: accounts, status (up to
date / syncing / paused / needs attention), recent activity, conflicts, selective sync, settings.
A notification when something needs the user; silence otherwise.

- **Language: English only** (the owner's decision, 2026-12-15): the interface, notifications,
  the CLI and every message are in English; no translations and no language setting. The core
  returns typed errors; the window turns them into words.
- **Text from content is plain text:** file, folder, account and sharer names and server messages
  are always shown as `Text.PlainText` (our label control's default), so a name that looks like
  HTML cannot load an image from the network. The QML engine gets a network access manager that
  refuses every request: the window only talks D-Bus. Notification bodies are escaped (`&`, `<`,
  `>`). Control characters and bidirectional overrides are shown escaped in the window,
  notifications and logs.
- **Diagnostics:** "Save diagnostics" writes an archive the user can attach to a bug report, built
  from an allow-list of fields: version, distribution, desktop, settings and recent logs. Account
  e-mail addresses and display names, tenant and drive ids, host names, the device name, the user's
  name in `/home/<user>` paths, sync root paths and file names are replaced by placeholders unless
  the user ticks a box. The archive is shown to the user before it is saved; nothing is ever sent
  by the app.
- **The CLI** covers what a headless machine needs: sign in (device code), status, pause and resume,
  selective sync, conflicts.

## 11. Quality

- `cargo fmt`, `cargo clippy -D warnings`, `cargo test` in CI: a Debian 13 container with its own
  Qt 6.8 (the oldest we support) and a current Fedora container with its own Qt (the newest).
- The engine is tested against an **in-memory fake `Remote`** and a temporary local folder:
  scripted scenarios (rename on one side while editing on the other, offline edits, crashes in the
  middle of a plan, inotify overflow, names one side cannot hold, a reboot that renumbers devices,
  an editor's save by rename, a reused inode, hard links, a failing trash, a save between the scan
  and a replacement or a trashing, a folder swapped for a symbolic link before a write, a refused
  sync root) and
  **property-based tests** (`proptest`) that apply random changes to both sides and check that a
  sync converges and never loses content.
- Provider clients are tested with recorded responses (`wiremock`); an opt-in integration test runs
  against real test accounts, never in public CI.
- The app runs on GNOME and KDE Plasma before a milestone is done; others (a tiling window manager,
  a headless session) before a release.
- Logs (`tracing`) never contain tokens or file contents; file names only at debug level.

## 12. Secrets in memory, logs and files

- The daemon calls `prctl(PR_SET_DUMPABLE, 0)` at start; the systemd user unit sets `LimitCORE=0`
  and `NoNewPrivileges=yes`. A crash leaves no core dump holding a token for systemd-coredump or
  ABRT to keep or upload.
- Tokens are held in zeroising, redacting types (`secrecy`), so `{:?}` cannot print them.
- Third-party crates log at `info` at most, whatever level the user picks: zbus message bodies and
  HTTP headers never reach our logs.
- The state database and the logs are created 0600 under `$XDG_STATE_HOME`; the cache 0700.
