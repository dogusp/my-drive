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
  log/                     logging for daemon, window and CLI: the filter and the escaping, capped formatter (§12)
  core/                    the engine host: accounts, scheduling, commands in, events out
  vfs/                     FUSE file system (fuser), phase 3
  test-bus/                for tests only: a private D-Bus session bus (its own dbus-daemon, activatable services)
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
  It is served at `/io/github/dogusp/MyDrive/Daemon` as `io.github.dogusp.MyDrive.Daemon1`; the
  trailing number is its major version, and a change that breaks clients becomes `Daemon2`, served
  beside it. M0 has one member, the constant property `Version`. The daemon's own errors use only
  names under `io.github.dogusp.MyDrive.Error.`; clients read every `org.freedesktop.DBus.Error.*`
  reply as coming from the bus (zbus keeps no sender for those), so the daemon never sends one
  itself, and a test of the interface enforces it.
  It carries file names, states and progress, **never tokens, pre-authenticated URLs or file
  contents**. Every argument is untrusted input: paths are confined to the sync roots and checked
  in the daemon.
- **Who may call:** the session bus is no boundary against the user's own unsandboxed programs, but
  sandboxed ones are kept out. The daemon identifies each caller with `GetConnectionCredentials`,
  through its `ProcessFD` (a pidfd) only, never a bare pid. Natively, a caller counts as unsandboxed
  only when it shares the daemon's pid, mount and user namespaces, has no `/.flatpak-info` and runs
  under no confining security label (such as a `snap.*` AppArmor profile); everything else is
  refused, including a CLI run inside toolbox or distrobox, which gets a clear message to run it on
  the host. In the Flatpak every `flatpak run` has its own pid namespace, so our window and CLI
  cannot be recognised by pid: at start the daemon writes a random 128-bit token, mode 0600, to
  `$XDG_RUNTIME_DIR/app/io.github.dogusp.MyDrive/`, which only our app's sandboxes and the host can
  read. The token itself never crosses the bus: once per connection the window or CLI calls
  `Hello(caller_nonce)`, the daemon answers with its own nonce and HMAC-SHA256(token, "daemon" ‖
  both nonces ‖ both unique names), which the caller checks, and the caller then calls
  `Prove(HMAC-SHA256(token, "caller" ‖ the same))`, which marks that connection as ours. Both sides
  learn that the other holds the token, and whoever owns the name learns nothing it can replay. The bus proxy is the first boundary there (other apps cannot see our name
  without `--talk-name`); apps with `--socket=session-bus` that cannot present the token are
  refused. "Own window and CLI" means, natively, that the caller's executable is one of our
  installed binaries, and in the Flatpak a connection that presented the token: a guard against
  mistakes and against other sandboxed apps, not against the user's own unsandboxed programs, which
  can run our CLI. The methods that can hand data out or remove files or the safety net (approving a
  stopped mass deletion, changing the safety limits, adding an account or a sync root, moving or
  rebinding a sync root, excluding folders, resolving a conflict by keeping one copy, signing in
  again, changing the client id, removing an account, preparing diagnostics, listing what is only on
  OneDrive, changing the skipped-file patterns, opening a file, renaming an account, quitting, later
  creating share links) are accepted only from our own window and CLI; `docs/DESIGN.md` marks each
  method's callers. Signals and property changes reach every listener on the bus, so the caller
  check cannot cover them: signals that carry own-only data are sent only to our own connections,
  and own-only properties are read through calls and announce a change by name only, never with
  their values. A change waiting in an Undo window is held, released, committed or cancelled only by
  the bus connection that made it; change ids are random 128-bit values. Every argument is bounded:
  lists and pages have a maximum length, ids are checked for shape and for belonging to the caller's
  account, choices are enums, names are trimmed and have no control or bidirectional characters,
  paths are UTF-8 and at most `PATH_MAX`. The sign-in browser is opened by the daemon through the
  OpenURI portal, never as its own child process (that would inherit the unit's sandbox and die with
  the daemon); the window never opens a URL or path it received without showing it first.
- **One daemon per user:** owning the bus name is the lock. Another unsandboxed program of the same
  user could own the name first; D-Bus cannot defend against that, so a daemon that finds the name
  taken logs who owns it (unique name, pid, cgroup) to make a squatter visible. The daemon serves
  its object first, then asks for the name without queueing and without allowing replacement, so no
  other program can take it over; a second daemon exits with status 3 ("already running", never
  retried), a failure is status 1, a wrong command line status 2. Connecting to the bus and claiming
  the name are bounded (25 s, the bus's own activation timeout; exit 1 when it runs out), every
  method call has the same limit, and `SIGTERM` or `SIGINT` stop the daemon at any point, start-up
  included. `SIGTERM` and `SIGINT` release the name and exit 0; so does the end of the session bus.
  The window starts the daemon through D-Bus activation once, when the window itself starts; after
  the user quits, or the daemon stops while the window is open, the window does not start it again
  until the user asks (`docs/DESIGN.md` §4.5) and leaves that page by itself when the name has an
  owner again. The activation file names `SystemdService=my-drived.service`, so being activated and
  starting at login run the same unit.
- **Trusting the name's owner:** before the window or the CLI sends the daemon anything (a sign-in,
  `ReportView`, any method), it makes sure the owner of the bus name is our daemon, and from then on
  sends every call to that owner's checked unique name, never to the well-known name, checking again
  when `NameOwnerChanged` says the owner changed. Natively the daemon is not dumpable (§12), so its
  `/proc/<pid>/exe`, namespaces and root cannot be read even by the same user; the check asks the
  user's systemd manager instead, with the owner's `ProcessFD` from `GetConnectionCredentials`:
  `GetUnitByPIDFD` (systemd 253 and later) must name `my-drived.service` with `Transient=no`, and
  its `FragmentPath` and every one of its `DropInPaths` must be root-owned files in the system's
  unit folders (`/usr/lib/systemd/user`, `/usr/local/lib/systemd/user`, `/etc/systemd/user`), so
  neither a unit nor a drop-in the user or another program wrote can replace what runs. Every
  failure to read, every `EACCES` or `ENOENT`, and a session without a systemd user manager mean
  "not ours": the check fails closed, and the window and the CLI then show the daemon's status but
  refuse to sign in or send anything else, and say why. In the Flatpak the window cannot see another
  sandbox's cgroup or processes, so the token proves the owner instead: the handshake above is
  mutual, and the daemon's answer to the window's nonce shows it holds the token, which only our
  app's sandboxes can read. What this defends against: the bus proxy already keeps filtered apps
  away from our name, and a program that can own it anyway (an unsandboxed one, or an app with
  `--socket=session-bus` or write access to home) can also read the token and the user's files, so
  it is out of scope; the check catches stray programs that happen to own the name and makes sure
  nothing secret goes to them. A squatter gets nothing but the read-only version, which the window
  shows only if it looks like a version. The daemon's own checks of its callers (above) fail closed
  the same way: a caller that made itself non-dumpable, so its namespaces or `/.flatpak-info` cannot
  be read, is not treated as ours.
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
  - The listener binds loopback only (never `0.0.0.0` or `::`) on a random port, accepts one matching
    request, then closes; it times out. Matching means a `GET` on the exact redirect path with
    the exact `state`; anything else, an error reply included, is ignored without ending the
    attempt. The sign-in address is put on the clipboard only on request and marked secret for
    clipboard managers. The redirect is registered as `http://localhost` (2026-12-15),
    `http://127.0.0.1` (RFC 8252 §8.3) is added if Entra accepts it, and the listener binds only
    loopback addresses: `127.0.0.1`, and `::1` too while the address is `localhost`. The reply page is static, loads nothing, and shows any error text escaped.
  - Without a browser on the machine (the CLI): first a flow that keeps PKCE (the CLI prints the
    sign-in address, the user signs in on another device and pastes the final redirect address
    back), then the device code flow. Device codes are what phishing campaigns abuse and many
    tenants block them, so the CLI only starts one itself and prints the verification address only
    after checking its host is Microsoft's.
  - Authorisation codes, verifiers and tokens are never logged.
  - When an organisation requires administrator consent, the request the user can copy holds an
    address the daemon builds from fixed parts (`https://login.microsoftonline.com/{tenant}/adminconsent?client_id={id}`,
    both validated GUIDs), never one taken from Microsoft's error text; the organisation's name
    comes only from a structured field.
  - **Signing in again is for the same account** (2026-12-15): after a sign-out by Microsoft, a
    changed client id or any re-authentication, the daemon compares the new identity (the Graph
    `/me` user id and, for work and school accounts, the tenant id, plus the `/me/drive` id and
    `driveType`; one canonical form, stored at the first sign-in) with the stored one. The other
    account's tokens are discarded and zeroised, never stored. A different account is
    refused and the old sign-in kept: a folder bound to one drive must never be compared with
    another drive, whose items would all look deleted.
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

**The built-in OneDrive client id** (registered 2026-12-15 by the owner): `ad35f57e-d23f-4a68-a1fb-42d6b1c559c8`,
a Microsoft Entra app registration for all Microsoft account users (personal, work and school), with
no client secret, one "Mobile and desktop applications" redirect URI `http://localhost` (Entra
accepts any port on a loopback redirect, so the daemon listens on a free port of its own) and public
client flows allowed for the device code flow. A client id is not a secret: every desktop client
ships its own. Checked against Microsoft's device code endpoint the same day: it issues a code for
`common`, `consumers` and `organizations`, so the registration exists, accepts every account type and
allows public client flows. The redirect is checked only by a real sign-in: the authorize endpoint
shows its sign-in page even for an unknown client id or an unregistered redirect and reports those
only after the user signs in. Whether `http://127.0.0.1` can be registered next to `http://localhost`
is settled in M1 with the test accounts; until then the listener answers on both loopback addresses
a browser may pick for `localhost` (`127.0.0.1` and `::1`). Work and school users still meet
Microsoft's consent rule for unverified multi-tenant apps (ROADMAP).

**The user's own client id** (decided 2026-12-15): an advanced setting per account lets the user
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
- **Safety limits:** if one cycle would delete more than a threshold (a share of the files in the
  sync root, 30 % by default, or a fixed count, 500), it stops and asks the user. The user may
  change both, within 1–90 % and 1–10,000 files, never turn them off. A remote folder that
  suddenly looks empty is treated as a fault, not a mass deletion; so is a local sync folder that
  vanished (an unmounted disk). These two rules cannot be changed.
- **Rebinding a sync root** (a missing folder located again, or downloaded again): a folder is the
  same root only when its (file system id, inode, birth time) matches the stored one. Any other
  folder starts a fresh local base and is merged: nothing is deleted on either side, and files that
  differ become conflicts with both kept. Moving a root is one `renameat2(RENAME_NOREPLACE)` to a
  path that does not exist; across file systems or Btrfs subvolumes (`EXDEV`) it is refused.
- **Excluding a folder** (selective sync) removes only local items whose remote copy matches,
  checked by hash right before trashing; anything that exists only on this computer (skipped
  names, links, failed uploads) stays where it is and is reported. Unuploaded changes are uploaded
  first.
- **Undo windows:** a change the user can undo (for example excluding folders, resolving a conflict,
  removing a pattern, restoring the default safety limits) is held by the daemon until its grace
  period ends; it is cancelled, never committed, when the connection that made it drops, the daemon
  stops or the account signs out. A grace period of zero applies the change at once: the CLI uses
  it, since it exits right after the call.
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
  after the hash matches. Replacing a file keeps its local permission bits (OneDrive has none)
  except setuid, setgid and sticky, which are always cleared; a new file is created 0666 and a new
  folder 0777, both masked by the umask, never executable; a new sync root itself is created 0700.
  Temporary files are named in a pattern no synced name can take (it is always skipped, and a remote
  name matching it cannot sync); they are recorded in the state database, and only recorded ones
  whose identity still matches are ever unlinked: they are ours, never the user's.
- **Ignoring is never a deletion:** a newly skipped pattern takes the matching items out of the
  base on both sides and deletes nothing anywhere; removing a pattern makes them sync again. Items
  that come back with no base are matched by hash: identical files are linked again without a
  copy, and only real differences become conflicts.
  Patterns are at most 1,024 bytes each and 1,000 in all, match in linear time (`globset`) and are
  written through a TOML serialiser.
- **Approvals name what was shown:** a safety stop's file set is frozen when it is raised, and it
  carries an id that changes only when that set or the limits change; approving it covers only the
  listed items, and deletions that arrive later wait for the next cycle and are checked against
  the limits again. A conflict carries a generation (local identity, size, mtime, remote
  eTag), checked again when its Undo window ends.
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
inside `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME` (font, shader
and program caches are read back and handed to libraries and drivers), `~/.local/bin`, `~/.ssh`,
`~/.gnupg`, `~/.var`, a trash directory or the app's own data; and when it overlaps another root.
Otherwise a shared folder could deliver an autostart entry, a systemd unit or a shell start-up file,
which runs at the next login. For the same reason a root may not be, or lie inside, any hidden
folder of `$HOME` (`~/.bashrc.d`, editor plug-in and browser profile folders run code without an
exec bit), `~/bin` or a folder on the user's login `$PATH` (from systemd's user environment, not the
sandbox's; empty, relative, `/` and `$HOME` entries ignored), nor contain one. Outside home a root
is refused under `/tmp`, `/var/tmp` and `/dev/shm`, when the user does not own it, and when any
parent is writable by another user (a root-owned sticky folder excepted). The app's own files never
live inside a root. A folder is checked when chosen, and the check returns a token bound to its
identity; adding, moving or rebinding a root takes that token, checks everything again, and opens
the folder with `O_DIRECTORY | O_NOFOLLOW` before comparing its identity.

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
The daemon's unit sets `NoNewPrivileges=yes`, which stops the setuid `fusermount3`, so how the
mount is made is designed with phase 3.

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
| Open a file, show it in its folder | the OpenURI portal's `OpenFile` / `OpenDirectory`, passing an fd opened inside the sync root | the same |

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
  `>`) only when the server announces `body-markup`; summaries are plain text and length-capped.
  Control characters (C0, C1, DEL), bidirectional overrides and isolates (U+202A–U+202E,
  U+2066–U+2069) and the line and paragraph separators (U+2028, U+2029) are shown escaped in the
  window and notifications; ordinary marks (LRM, RLM, ALM) are left alone there (logs escape
  more, §12). Every name placed
  inside a sentence is escaped first and then wrapped in an isolate. A notification's action is
  accepted only from the notification server or the portal, and only for one the daemon sent.
- **Opening files from the cloud:** through the OpenURI portal with an fd. Executables, scripts,
  `.desktop` files, AppImages, `.flatpakref`/`.flatpakrepo` and anything with an exec bit are never
  opened, only shown in their folder. Without the portal, "show in folder" uses
  `org.freedesktop.FileManager1.ShowItems`, `xdg-open` is used on a sync root only and never
  through a shell, and single files are not opened.
- **Diagnostics:** "Save diagnostics" writes an archive the user can attach to a bug report, built
  from an allow-list of fields: version, distribution, desktop, settings and recent logs. Account
  e-mail addresses and display names, sync root paths, file and folder names are replaced by
  placeholders unless the user ticks a box; item, tenant and drive ids, host names, the device
  name and the user's name in `/home/<user>` paths are always replaced. Free-text server messages,
  skipped-file patterns and conflict copy names count as names. Never included: environment
  variables, the machine id, the state database (it holds pre-authenticated upload URLs) and
  anything from the keyring. After redaction by field, a final pass removes anything shaped like a
  token (`eyJ…`), `code=`/`state=` values, `tempauth` and SharePoint or OneDrive content URLs; a
  test plants a fake token in every source and checks the archive. The archive is shown to the
  user before it is saved; nothing is ever sent by the app.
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
  sync root, signing in again as another account, a missing root located as a different folder or
  downloaded again while its disk is unmounted, excluding a folder that holds files only on this
  computer, an Undo window interrupted by a quit or a sign-out, a move across Btrfs subvolumes, a
  pattern added that matches synced files and removed again, a remote file named like our
  temporary files, a safety stop that grows before it is approved, a conflict copy edited during
  its Undo window, a folder swapped between its check and its use) and
  **property-based tests** (`proptest`) that apply random changes to both sides and check that a
  sync converges and never loses content.
- Provider clients are tested with recorded responses (`wiremock`); an opt-in integration test runs
  against real test accounts, never in public CI.
- The app runs on GNOME and KDE Plasma before a milestone is done; others (a tiling window manager,
  a headless session) before a release.
- Logs (`tracing`) never contain tokens or file contents; file names only at debug level.

## 12. Secrets in memory, logs and files

- The daemon calls `prctl(PR_SET_DUMPABLE, 0)` at start; the systemd user unit sets `LimitCORE=0`
  and `NoNewPrivileges=yes`, with a system call filter (`@system-service`), restricted address
  families and W^X memory; namespace-based options are left out because user units cannot rely on
  unprivileged user namespaces (`packaging/systemd/my-drived.service` gives each reason). A crash
  leaves no core dump holding a token for systemd-coredump or
  ABRT to keep or upload.
- Tokens are held in zeroising, redacting types (`secrecy`), so `{:?}` cannot print them.
- Logging is one shared crate, `crates/log`, used by the daemon, the window and the CLI. Logs go
  to standard error only, which the journal collects under systemd; there is no log file.
  Third-party crates log at `info` at most (spans at `warn`), whatever level the user picks (`MY_DRIVE_LOG`, a level
  or `tracing` directives, `info` by default; the cap is applied after the user's directives, so
  `zbus=trace` cannot raise it, and a test proves it): zbus message bodies and HTTP headers never
  reach our logs. The log formatter itself escapes every value it writes, the message and every
  field, ours or a third-party crate's: C0 and C1 controls (line breaks included), DEL, the
  line and paragraph separators, every invisible format character (Unicode category Cf and
  default-ignorable code points, bidirectional marks included), enclosing marks, and a combining
  mark that starts a value or follows three others (so marks cannot cover our quotes or the text
  beside them), so one event is always one line
  and text from outside cannot forge a journal entry, a field, or hide itself. Field values are
  quoted, a `"` is escaped in the message too, a backslash is doubled, outside text goes in
  fields and never in the format string, and each value (4 KiB) and line (16 KiB) is capped well under journald's
  line limit, whose split would start a new entry. When stderr is the journal,
  each line starts with its syslog priority (`<3>`, `<4>`, `<6>`, `<7>`), so `journalctl -p err`
  finds errors.
- The state database is created 0600 under `$XDG_STATE_HOME`; the cache 0700.
