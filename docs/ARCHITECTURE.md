# Architecture

This is the plan the code will follow. When the code and this file disagree, one of them is wrong:
fix it in the same change.

## 1. Goals that shape every decision

1. **Never lose a file.** A sync client that deletes the wrong thing is worse than none. Every rule
   below gives way to this one.
2. **The same product everywhere.** Linux (any distribution, any desktop), Windows, macOS. The app
   draws its own controls; nothing depends on KDE, GNOME or any desktop's style.
3. **Native, light and quiet.** It runs in the background all day: low memory, no CPU at rest,
   no busy polling.
4. **Free, open, private.** GPL-3.0-or-later, no server of ours, no telemetry.

## 2. Languages and the one boundary

| Layer | Language | Owns |
| --- | --- | --- |
| Core | **Rust** (edition 2024, stable toolchain) | accounts, sign-in, provider clients, the sync engine, the state database, every rule |
| Bridge | **Rust with `cxx-qt`** | Qt objects and list models that expose the core to QML, nothing else |
| Interface | **QML** (Qt Quick) | drawing and input only |
| Platform file layers | **Rust**; **Swift** for the macOS File Provider extension | showing remote files in the local file system (§7) |

**The boundary rule:** QML never decides anything; the core never knows about pixels.

## 3. Repository layout (planned)

```
Cargo.toml                 workspace
crates/
  drive-model/             plain types: Account, Item (file/folder), ItemId, Revision, Hash… (no I/O)
  auth/                    OAuth 2.0 (code + PKCE, loopback redirect), token refresh, OS credential store
  remote/                  the Remote trait every provider implements (§5)
  onedrive/                Microsoft Graph drive client
  gdrive/                  Google Drive API v3 client (phase 2)
  local/                   the local side: scanning, watching (notify), hashing, trash
  state/                   SQLite: the last synced state of every item on both sides
  sync/                    the sync engine: compare, plan, execute, conflicts (§6)
  vfs-linux/               FUSE file system (fuser), phase 3
  vfs-windows/             Cloud Files API (windows crate), phase 3
  core/                    the facade the bridge talks to: commands in, events out
app/
  src/                     main.rs, cxx-qt bridge, background running, autostart
  qml/                     the interface: accounts, status, activity, conflicts, settings, our controls
  resources/
macos/FileProvider/        the File Provider extension (Swift, calls the core over a C ABI), phase 3
packaging/
  flatpak/                 io.github.dogusp.MyDrive (sync-folder mode)
  linux/                   .rpm and .deb (needed for files on demand, §8)
  windows/
  macos/
docs/
```

## 4. Threads and data flow

Qt's main thread draws; a Tokio runtime does all I/O; commands go in, events come
out over a channel, delivered to the Qt thread with `qt_thread().queue`. The engine runs whether or
not a window is open; closing the window does not stop syncing.

## 5. Providers

Every provider implements one `Remote` trait: list a folder, get changes since a cursor, download
(ranged), upload (simple and resumable), create folder, move/rename, trash, and report its hash type
and quota. The engine knows nothing provider-specific.

**OneDrive (phase 1), through Microsoft Graph**
- Sign-in: Microsoft identity platform v2, authority `common` (personal, work and school accounts),
  authorisation code with PKCE as a public client (no client secret), the system browser and a
  loopback redirect (`http://localhost:<random port>`); the refresh token in the OS credential store.
  Scopes: `offline_access`, `User.Read`, `Files.ReadWrite.All` (own files and files shared with
  you). SharePoint document libraries need `Sites.ReadWrite.All`, which many organisations reserve
  for administrator approval, so they come later and only when asked for.
- Changes: `GET /me/drive/root/delta`, keeping the delta link per account. Personal and work
  drives differ in details (deleted items, what a delta page carries); both are tested.
- Uploads: simple `PUT` for small files, an **upload session** for large ones (chunks a multiple of
  320 KiB), resumed after a restart.
- Hash: **QuickXorHash**, the one hash every OneDrive type reports; implemented in `onedrive/`.
- Throttling: obey `Retry-After` on `429`/`503`; back off, never hammer.
- No push (webhooks need a public server); delta is polled, faster while local changes are pending.

**Google Drive (phase 2), Drive API v3**
- Changes: `changes.getStartPageToken` and `changes.list`.
- Uploads: resumable uploads. Hashes: `md5Checksum` / `sha256Checksum` for binary files.
- Google Docs, Sheets and Slides have no file content: they appear as small link files that open
  in the browser (optionally exported copies).
- Scope: full `drive` access is a *restricted scope* (Google's verification and a yearly security
  assessment for a public app); `drive.file` is not restricted but only sees files the app created
  or the user picked. A decision for the owner (ROADMAP).

**Later:** Dropbox, Box, Nextcloud/WebDAV, others, each as one more `Remote`.

## 6. The sync engine

- **Three trees:** the local tree, the remote tree and the **base**, the state both had at the
  last successful sync, kept in SQLite. Every decision compares each side with the base, never the
  two sides with each other, so a change and a deletion are always told apart.
- **Identity:** items are matched by the provider's item id and, locally, by the file's inode /
  file id, so a rename or move is a rename, not a delete plus an upload.
- **Plan, then act:** each cycle builds a plan (downloads, uploads, moves, deletes, conflicts),
  checks it against safety limits, then executes it step by step, recording each step so a crash
  or power cut resumes cleanly.
- **Safety limits:** if one cycle would delete more than a threshold (a share of the files or a
  fixed count), it stops and asks the user. A remote folder that suddenly looks empty is treated as a
  fault, not a mass deletion.
- **Deletes are never final:** remote deletions go to the provider's recycle bin; local deletions
  go to the system trash (freedesktop trash spec, the Windows Recycle Bin, the macOS Trash).
- **Conflicts keep both:** when both sides changed, the remote version keeps the name and the local
  one is renamed with "(conflict, <device>, <date>)", and the user is told.
- **Atomic writes:** downloads go to a temporary file in the same folder and are renamed into place
  after the hash matches.
- **Ignored files:** temporary and lock files of common editors, and a user-editable ignore list.
- **Names:** characters and names one side forbids (Windows reserved names, `:` on OneDrive, case
  clashes) are reported, never silently changed.

## 7. Files on demand (phase 3)

The sync engine stays the same; only how files appear locally changes:

| Platform | Mechanism |
| --- | --- |
| Linux | a **FUSE** file system (`fuser` crate): folders listed from the state database, file content fetched on first read and cached |
| Windows | the **Cloud Files API**: placeholders in Explorer, hydration on open, the same cloud status icons OneDrive uses |
| macOS | a **File Provider** extension (Swift; the core reached over a C ABI) |

## 8. Packaging and running in the background

| Platform | Package | Notes |
| --- | --- | --- |
| Linux | **Flatpak** `io.github.dogusp.MyDrive` on Flathub, sync-folder mode | access only to the sync folders the user picks; background running through the Background portal |
| Linux | **.rpm and .deb** | needed for files on demand: Flatpak's sandbox does not allow FUSE |
| Windows | an installer | autostart entry; Cloud Files registration in phase 3 |
| macOS | an app bundle in a `.dmg` | login item; File Provider needs a signed app (see ROADMAP, open decisions) |

## 9. The interface

Our own controls on Qt Quick's Basic style, one
`Theme` singleton with light and dark tokens, bundled fonts, keyboard-first, accessible. Screens:
accounts, status (up to date / syncing / paused / needs attention), recent activity, conflicts,
selective sync, settings. A notification when something needs the user; silence otherwise.

## 10. Quality

- `cargo fmt`, `cargo clippy -D warnings`, `cargo test` on Linux, Windows and macOS in CI.
- The engine is tested against an **in-memory fake `Remote`** and a temporary local folder:
  scripted scenarios (rename on one side while editing on the other, offline edits, crashes in the
  middle of a plan) and **property-based tests** (`proptest`) that apply random changes to both sides
  and check that a sync converges and never loses content.
- Provider clients are tested with recorded responses (`wiremock`); an opt-in integration test runs
  against real test accounts, never in public CI.
- Logs (`tracing`) never contain tokens or file contents; file names only at debug level.
