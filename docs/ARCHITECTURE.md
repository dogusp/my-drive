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
  auth/                    provider-neutral sign-in pieces, when Google Drive needs them (phase 2; §5, "The sign-in code")
  remote/                  the Remote trait every provider implements (§5)
  onedrive/                Microsoft Graph drive client and Microsoft sign-in (code + PKCE, loopback redirect, device code, refresh)
  gdrive/                  Google Drive API v3 client (phase 2)
  local/                   the local side: scanning, inotify watching, hashing
  state/                   SQLite: the last synced state of every item on both sides
  sync/                    the sync engine: compare, plan, execute, conflicts (§6)
  desktop/                 freedesktop integration: trash, notifications, portals (the sign-in browser), the tray icon, inhibit, network (§8)
  secrets/                 refresh tokens in the Secret Service: our own client of its D-Bus API (§8)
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
  learn that the other holds the token, and whoever owns the name learns nothing it can replay.
  The bus proxy is the first boundary there (other apps cannot see our name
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
  OpenURI portal, or where there is none through `xdg-open` in a transient systemd unit of its own
  (§8), never as its own plain child process (that would inherit the unit's sandbox and die with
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
  `GetUnitByPIDFD` (systemd 253 and later) must name `my-drived.service`, not transient, active,
  with the owner as its main process, and its `FragmentPath` and every one of its `DropInPaths`
  must be root-owned files in the system's unit folders (`/usr/lib/systemd/user`,
  `/usr/local/lib/systemd/user`, `/etc/systemd/user`). A unit file or drop-in the user wrote is
  therefore refused; what a program of the same user can still do is listed under "Out of scope"
  below. Every failure to read, every `EACCES` or `ENOENT`, and a session without a systemd user
  manager mean "not ours": the check fails closed, and the window then sends the owner nothing and
  says why (`docs/DESIGN.md` §4.5). In the Flatpak the window cannot see another sandbox's cgroup or
  processes, so the token proves the owner instead: the handshake above is mutual, and the daemon's
  answer to the window's nonce shows it holds the token, which only our app's sandboxes can read.
  What this defends against: the bus proxy already keeps filtered apps away from our name, and a
  program that can own it anyway (an unsandboxed one, or an app with `--socket=session-bus` or
  write access to home) can also read the token and the user's files, so it is out of scope; the
  check catches stray programs that happen to own the name and makes sure nothing secret goes to
  them. The daemon's own checks of its callers (above) fail closed the same way: a caller that made
  itself non-dumpable, so its namespaces or `/.flatpak-info` cannot be read, is not treated as ours.

  **How it is built** (`crates/ipc`, `OwnerCheck`; decided 2026-12-15 with M1, hardened the same
  day after the security and code reviews):
  - **Nothing reaches an unchecked owner, not even `Version`.** Starting the daemon is
    `StartServiceByName`, which only the bus answers; then the check; then the version read,
    addressed to the checked unique name. A squatter receives no call at all. When the bus answers
    `ServiceUnknown`, `NameHasOwner` and `ListActivatableNames` decide: an owner is a daemon started
    without a service file (dbus-daemon looks for the file first), an activatable name means the
    start failed (dbus-broker's answer for a unit that failed), anything else nothing installed. A
    start that failed while the name has an owner by then says nothing of that owner (the bus alone
    answered), so the owner is checked and read like any other. `DaemonClient` is the one way to
    call the daemon: `clippy.toml` refuses `DaemonProxy::new` and `DaemonProxy::builder` outside
    `DaemonClient::proxy`, and the tests of the interface itself mark each use.
  - **The user manager is believed only once the system vouches for it.** The session bus lets any
    program of the user own `org.freedesktop.systemd1` where systemd does not, so its answers are
    not taken on the name alone. The check resolves the name's owner (`GetNameOwner`), takes its
    credentials (our own uid, a `ProcessFD` required) and the pid of that pidfd (the `Pid:` line of
    `/proc/self/fdinfo/<fd>`); then, on the **system** bus, where only root may own
    `org.freedesktop.systemd1`, it requires that name's owner to run as uid 0, asks it
    `GetUnitByPIDFD` with the session manager's pidfd, and requires `user@<uid>.service` whose
    `MainPID` is that pid. Every question goes to the checked unique names, with `NO_AUTO_START`,
    never to the well-known name; the vouched-for manager is kept with the checked owner and asked
    again only when it changes. systemd is asked on the session bus, not on its private socket:
    activation through `SystemdService=` already needs a bus that systemd runs with, and the manager
    answering there is the one that started the unit.
  - **The unit must be running the owner.** `ActiveState` must be `active` (while it is
    `activating`, which a `Type=dbus` unit is until the bus has seen its name taken, the check asks
    again every 50 ms within its bound), and the unit's `MainPID` must be the owner's pid. Being in
    the unit's cgroup is not enough: a program of the same user can write its pid to the unit's
    `cgroup.procs`.
  - **Bounds.** The whole check has 5 seconds (`OwnerCheck::check`; when they run out the window
    says "my-drive couldn't check it"); the version read that follows has the window's own limit
    (10 seconds). `connect` and `connect_on` are bounded as a whole to 25 seconds, the bus's own
    activation timeout.
  - **Errors, each a reason the window names** (DESIGN §4.5): no `ProcessFD`, another user, no unit
    for the process (`NoUnitForPID`), another unit, a transient one, a unit not active, an owner
    that is not the unit's main process, no unit file, the unit gone while asked, an untrusted file
    (with its path), no systemd manager on the bus, a manager the system does not vouch for, the
    system bus unreachable, systemd too old (`UnknownMethod` for `GetUnitByPIDFD`), the check out of
    time, any other systemd error. A process gone while asked (`UnixProcessIdUnknown`,
    `NoSuchProcess`) means the daemon is not running. Every other failure, the bus's own included,
    is "Not our service" with "my-drive couldn't check it", never "isn't answering": the owner was
    asked nothing. The checked owner is kept per connection by its unique name, which a bus never
    gives out twice, and carries the bus's id (`GetId`, the server GUID): `check` and
    `DaemonClient::new` refuse an owner checked on another bus.
  - **What "root-owned file in the folders" means.** The path systemd names must be absolute and
    lexically normal (no `.`, `..` or doubled `/`) and lie inside one of the three folders. It is
    then walked from `/`, one component at a time with `lstat`, following symbolic links (at most
    40) and judging every step: each folder, link and the file itself owned by root, and no folder
    or file writable by group or others, except a folder with the sticky bit (as NixOS's
    `/nix/store`, whose entries only their owner can change). The walk must end on a regular file
    it judged; a link that ends on a folder (`/`, `.`, `..`) is refused. A link's own mode is never
    used (Linux ignores it). The walk runs in `spawn_blocking`; any I/O error is a refusal. A user's
    own `~/.config/systemd/user/my-drived.service` or `my-drived.service.d/` is therefore refused,
    by design: a drop-in the user can write changes `ExecStart=`. Overrides go in
    `/etc/systemd/user/my-drived.service.d/`.
  - **Out of scope: programs of the same user.** The check makes sure the owner is the unit the
    system installed, as systemd describes it now; it does not make the user's own account
    trustworthy. A program running unsandboxed as the user can still:
    - write a drop-in to `~/.config/systemd/user/my-drived.service.d/`, `systemctl --user
      daemon-reload`, start the unit, then remove the drop-in and reload again: the running process
      came from the drop-in, but `DropInPaths` no longer names it. Comparing the unit's
      `ExecMainStartTimestamp` with the manager's last reload would catch this; it is a possible
      later hardening, not built now.
    - move its own process into the unit's cgroup (`cgroup.procs`): closed, since the owner must be
      the unit's `MainPID`.
    - change the manager's environment (`systemctl --user set-environment`, `environment.d`), and so
      what runs inside the trusted unit (`LD_PRELOAD`, `PATH`).
    The check also does not look at `ExecStart=`: a root-owned unit file is trusted as root wrote
    it, wherever it points. DEVELOPMENT.md's recipe for running the build tree's daemon as the
    checked unit relies on that, and is a development-only setup removed afterwards.
  - **Consequences.** A distribution without systemd, or a session without a systemd user manager
    (a container, a hand-started `dbus-run-session`), is refused for now (the check fails closed):
    the window shows "This session has no systemd user manager, so my-drive can't check it." The
    `.rpm` and `.deb` install the unit to `/usr/lib/systemd/user` (packaging/README.md); an install
    by hand under `/usr/local` uses `/usr/local/lib/systemd/user`.
  - **Without a systemd user manager: a proposed fallback** (2026-12-15, from the security review,
    not adopted). Accept an owner that runs as our uid, has a `ProcessFD`, whose `NSpid:` in its
    fdinfo has a single entry (so it is in our pid namespace, not in a sandbox's), and that carries
    no confining snap or AppArmor label; the window would say that a weaker check was used. It is
    adopted only after it has been proven against a real Flatpak squatter started with
    `--own-name=io.github.dogusp.MyDrive`: the open question is which process and pid namespace
    `xdg-dbus-proxy` makes the bus report for such an owner. ROADMAP lists it under "Decisions still
    to make".
  - **For development only** (decided 2026-12-15): a daemon run from the build tree
    (`target/debug/my-drived`, by hand or by the build-tree activation file in DEVELOPMENT.md) is
    refused like any other, because it is not the installed unit. A window or CLI built with
    **both** debug assertions and the non-default cargo feature `dev-unchecked-daemon`, and started
    with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1` (exactly `1`), skips the check, logs a warning that it
    did, and pins to whoever owns the name. Two locks, because packagers can turn debug assertions
    on in a release build; without either, there is no code for the bypass, and a program that sees
    the variable logs that it ignores it and checks as always (CI runs the owner check's tests in
    release with the feature on, and fails when a shipped program's normal build enables it). The
    variable is read once from the process's own environment at start: only whoever starts the
    program can set it, and nothing on the bus can change it later.
  - **Tests** use a fake systemd on their private buses (`my-drive-test-bus`'s `FakeSystemd`, with a
    unit folder the test owns) and a second private bus standing in for the system bus, whose fake
    system manager vouches for the first; never the bypass. The constructors that trust a test's
    folders and buses (`OwnerCheck::systemd_trusting`, `OwnerCheck::with_timeout`,
    `UnitFiles::trusting`, `SystemBus::at`) exist only with the `test-support` feature, which only
    dev-dependencies enable. The real path (the session and system buses, the real managers) is run
    in the systemd desktop test (`tools/desktop-tests`).
  - **The Flatpak handshake** (`Hello`/`Prove` above) is not built yet; it lands with the Flatpak
    (ROADMAP), when its open details are settled: the token file's name, the nonce length, the
    exact, length-prefixed byte layout of each HMAC input, the D-Bus signatures and error names,
    how the window knows it runs sandboxed, and the `hmac` and `sha2` crates it needs.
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

**The sign-in code** (`crates/onedrive`, decided 2026-12-15 with M1):
- **Where it lives.** Microsoft sign-in is in `crates/onedrive` with the Graph client, not in a
  separate `auth/` crate: everything in it is Microsoft's (the authority, the `AADSTS` codes, the
  ID token's `tid`, the device code hosts). The parts that are not (PKCE, the loopback listener,
  the secret types) move to `crates/auth` when Google Drive needs them; until then a crate with
  one user would only add an interface to keep stable. The crate has no Qt, D-Bus or Secret
  Service: the daemon opens the browser, stores the refresh token and compares identities.
- **Scopes:** `openid profile offline_access User.Read Files.ReadWrite.All`. `openid` gives the
  ID token, whose `tid` tells a personal account (Microsoft's consumer tenant
  `9188040d-6c67-4c5b-b112-36a304b66dad`) from a work or school one and gives the organisation's
  tenant id from a structured field; `profile` makes Microsoft put the user's object id (`oid`)
  in it (corrected 2026-12-15 after review: without `profile` the claim may be missing). `oid` is
  required and compared for work and school accounts; a personal account's ID token may leave it
  out, and its identity is then Graph's `/me` alone. The ID token comes straight from the token
  endpoint over TLS in answer to our own request, so its signature is not checked (OpenID Connect
  Core §3.1.3.7); its audience, issuer and tenant are. The granted scopes are checked when the
  token answer carries `scope` (Microsoft's v2 endpoint always sends it): a token that lacks
  `User.Read` or `Files.ReadWrite.All` is refused at sign-in rather than failing on every later
  call, and at a refresh it stops the session (only a new sign-in asks for consent again). An
  answer without `scope` is accepted as granting what was asked (RFC 6749 §5.1: `scope` may be
  left out when it equals the request); a missing permission then shows as Graph's `403` on the
  first call that needs it.
- **The loopback listener** binds `127.0.0.1` on a free port and `::1` on the same one; when
  `::1` has that port taken by someone else, another port is tried (16 times), because a browser
  that resolves `localhost` to `::1` would hand the code to that program; without IPv6 on the
  machine `127.0.0.1` alone is used. It answers only a `GET /` whose `Host` names it and whose
  `state` matches, with a `code` or an `error`; a request has 10 seconds and 8 KiB for its head.
  The redirect counts the moment its request is read and checked, before the reply page is
  written, and that connection is never closed to make room (corrected 2026-12-15 after the
  security review, which showed a flood of connections could close it first). 32 connections at
  most are served; a new one closes the oldest still sending its request, then the oldest
  answering an ignored one, so idle connections cannot lock the browser out. Its pages follow DESIGN §7.3, with a `Content-Security-Policy` that
  allows only the hash of the page's own style (stricter than `'unsafe-inline'`).
- **What the browser's error says:** the redirect carries only `error` and `error_description`,
  so the `AADSTS` number is read from the very start of the description (`AADSTS65001:`) and used
  only to pick the error row; the token endpoint's structured `error_codes` are used where they
  exist. Organisation approval: `90094`, `90095`, `900941`, and never for a personal account (no
  organisation to approve anything); blocked by policy: `50097`, `50105`, `53000`–`53004`,
  `530003`, `530032`. `65001` ("not consented") is not an administrator's matter: a user who may
  consent is asked again by signing in, so at a refresh it is "sign in again" and elsewhere
  Microsoft's error as it is (corrected 2026-12-15 after review). The tenant id and organisation
  name are never taken from text: on a first sign-in Microsoft gives neither; at a refresh the
  tenant comes from the session's account and the name from the stored identity (Graph's
  `organization.displayName`). Every error has a stable code (`Error::code`) for the D-Bus
  interface and logs, and a "Show details" text (`Error::details_text`), Microsoft's answer when
  there is one.
- **Device codes:** the verification address is accepted only as exactly one of Microsoft's
  known addresses, host and path: `https://microsoft.com/devicelogin` and `/link` (with or
  without `www.`), `https://login.microsoftonline.com/common/oauth2/deviceauth` and the same on
  `login.microsoft.com`; no user name, port, query or fragment (tightened 2026-12-15 after the
  security review: the address is shown for the user to type, and any other path on a Microsoft
  host could be an open redirect). Microsoft's `message` text is never shown. A poll that cannot
  connect (nothing was sent) is skipped and polling goes on until the code expires; errors of
  the device code request itself are classified on their own.
- **Identity, canonical form:** personal user ids and personal drive ids lowercase and padded
  to 16 digits (Graph returns the same personal id in either case and sometimes without its
  leading zero); work user ids (GUIDs) lowercase; work drive ids (`b!…`) kept exactly. A work
  account's Graph user must be the ID token's `oid`, and the drive type must match the account
  kind (`personal`, `business`). The same user with another drive (an organisation that
  recreated the user's OneDrive) is its own error, `DriveReplaced`, not "different account";
  either way nothing syncs. The organisation's name is only shown: any failure reading it (other
  than "sign in again") leaves it out instead of failing the identity. Quota is kept raw.
- **No OneDrive:** `/me/drive` answering `404` is "No OneDrive" for every account; for a work
  or school account so are `403` with Graph's code `accessDenied` (the organisation gives the
  user no OneDrive) and `400` with Graph's code `BadRequest` (no SharePoint Online licence: our
  request is fixed and valid, so a `400` cannot be about it). They are told apart by status and
  `error.code`, never by the message (decided 2026-12-15). Microsoft does not document these
  answers for this case: the live tests with the work test account must confirm them, and the
  fixtures change if they differ.
- **Refresh:** a `Session` renews the access token five minutes before it expires (halfway for
  short lifetimes), refreshes once on `401` (concurrent `401`s share one refresh), and hands each
  rotated refresh token to the caller before using it. The tokens of a sign-in carry the client
  that got them, so a session cannot be built with another client; a stored refresh token is
  used only with the client id stored with it (otherwise "sign in again"). Every refresh's ID
  token must name the session's account (tenant, and `oid` when both sides have one); one that
  names another account is refused (`AccountMismatch`) and its tokens are not used or stored.
  For a personal account the ID token can only show the consumer tenant, so the daemon reads the
  identity from Graph and compares it with the stored one on every start, before any sync. A
  refresh answer that asking again cannot change (`invalid_grant`, `interaction_required`,
  admin consent, policy, `invalid_client` and the other OAuth client errors, missing scopes, an
  account mismatch) stops the session: later calls return the same error without asking
  Microsoft again. Offline and throttled refreshes are tried again (decided 2026-12-15 after
  review).
- **Throttling:** `429` and `503` wait `Retry-After` (seconds or an HTTP date, capped at a day),
  but at least the back-off step and at least a second, so `Retry-After: 0` cannot make a tight
  loop; without it they back off with full jitter (1 s doubling to 32 s); `500`, `502`, `504` and
  connection errors of reads back off too; four attempts at most. A wait of up to five minutes
  applies to every request of the same account; a longer one is returned at once as `Throttled`
  for the caller to schedule, and the account's other requests wait five minutes at most, never
  the whole of it (corrected 2026-12-15 after the security review: a `Retry-After` of years used to
  freeze every later call). Throttling is per account (Graph and the token endpoint each) and per
  sign-in attempt, so one account's `429` never holds up another account's refresh or a new
  sign-in. At most four Graph requests per account are in flight. `POST`s are never repeated after
  a transport error (a code works once). Each request has 60 seconds to finish; file transfers
  (M3) set their own limits.
- **TLS:** rustls with the aws-lc-rs provider (rustls's default, with post-quantum hybrid key
  exchange; rustls 0.23.48 deprecated its *ring* provider for lacking it) and
  `rustls-platform-verifier`; redirects are not followed; proxies come from the environment.
- **Test addresses, never in a shipped program:** the fake server's addresses can be given only
  through a `test-endpoints` feature that this crate's own dev-dependency enables. Cargo does not
  carry dev-dependency features into normal builds; test builds of the whole workspace do unify
  them (once the daemon depends on this crate, its test binaries have the feature too, which ships
  nothing). CI fails when a normal build of `my-drived` or `my-drive` enables it (`cargo tree`), and
  it accepts only plain HTTP to `127.0.0.1`, `::1` or `localhost`. An earlier `compile_error!` for
  builds without debug assertions was removed (2026-12-15): it broke `cargo test --release` and the
  distributions' `%check`, which build tests in release mode.
- **Secrets in memory:** tokens, codes, verifiers and device codes are `secrecy` types (zeroised,
  redacted `Debug`), copied in at their exact size with the string they came from wiped; request bodies and the `Authorization` header are handed to the HTTP client
  in buffers wiped when it drops them; response bodies are read into zeroising buffers capped at
  1 MiB. Buffers inside hyper and rustls are beyond our reach.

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
    encrypted (Diffie-Hellman) session, and speaks only the D-Bus API (our own client, below;
    crates such as `oo7` pick a portal-backed file inside a sandbox on their own).
  - **No Secret Service** (some tiling setups, a machine without a desktop): sign-in stops with a
    clear message naming the packages that provide one. A session without a desktop works when a
    Secret Service runs in it and is unlocked, for example GNOME Keyring unlocked by PAM at an SSH
    login, or KeePassXC. A server that syncs with nobody logged in is not supported yet: it needs
    a second store (such as `systemd-creds`), which is the owner's decision (ROADMAP).
  - **Locked keyring** (the daemon started before the user unlocked it): the daemon waits for the
    collection's `Locked` property to change and then continues; it never asks the user to sign in
    again because of it. "Locked" covers what each service shows of it (decided 2026-12-15, after
    review): GNOME Keyring lists a locked keyring's items as locked, and of a keyring it loaded
    from disk locked it shows only hashed attributes and a generic schema; KeePassXC shows nothing
    of a locked database; the spec and KWallet allow single items to be locked. So a search that
    finds nothing unlocked while the default collection is locked, or while an item that may be
    ours is locked, answers `Locked`, never "no token" (which would send the user to sign in
    again). A locked item counts as possibly ours unless its `application` or `account` attribute
    is readable and different. Only the default collection is checked, not every collection:
    asking to unlock keyrings my-drive never wrote to would prompt the user for nothing.
    `unlock` targets the default collection and those locked items, `wait_until_unlocked` waits
    for both, and both look again every 30 seconds for services that announce nothing.
  - **No keyring at all** (GNOME Keyring before its first login keyring, KWallet without a
    wallet): `unlock` asks the service to create the default one (`CreateCollection` with the
    `default` alias), as libsecret does, which shows the service's own window. Only when the
    service has no collection besides the session's in-memory one (`ReadAlias("session")`):
    a service with keyrings but none set as default (a user who removed the alias, KeePassXC
    sharing databases without a default) is `NoDefaultKeyring`, and my-drive does not create a
    second database next to the user's; the window asks them to choose a default in their
    password manager. A KeePassXC that exposes no database at all looks the same as an empty
    GNOME Keyring over D-Bus; it gets the creation request, and KeePassXC answers it with its own
    dialog.
  - **The client** (`crates/secrets`, decided 2026-12-15 with M1): our own client of the Secret
    Service D-Bus API on the workspace's zbus 6 and the RustCrypto primitives, not a crate.
    `oo7` 0.7 needs Rust 1.95 (we build with 1.89) and always brings its portal-backed file
    keyring, which the rule above forbids; `secret-service` 6 panics in library code when the
    random number generator fails, keeps the session key and decrypted secrets in ordinary memory,
    uses a big-number library that is not constant-time for the key exchange, and cannot stop
    waiting for a prompt. The protocol is small, and the tests prove our client against a real
    GNOME Keyring (below).
  - **Encrypted sessions only:** `dh-ietf1024-sha256-aes128-cbc-pkcs7` (the spec's one
    algorithm, offered by GNOME Keyring, KWallet's `ksecretd`, KeePassXC and oo7): Diffie-Hellman
    over the 1024-bit MODP group of RFC 2409 with a constant-time exponentiation, HKDF-SHA256 to an
    AES-128 key, a fresh random IV per secret. A service that offers only `plain` is refused
    (`EncryptionUnsupported`), never used: the session bus is shared with every program of the
    user, and some bus monitors record message bodies. A session is opened for each operation and
    closed after it; the key, the shared value and every plaintext are zeroised.
  - **Items:** in the default collection (`ReadAlias("default")`), labelled for people
    ("my-drive: OneDrive sign-in for {email}", DESIGN §9.4) and found by the attributes
    `xdg:schema` = `io.github.dogusp.MyDrive.RefreshToken`, `application` = `my-drive`, `account`
    = the account key; the token is only ever the secret, never an attribute. Every found item's
    attributes are checked again (another program's item is never read, replaced or deleted), and
    deleting needs only the account key, so a sign-out postponed while the store was unreachable
    ("Remove anyway", DESIGN §9.4) is carried out later without the token; the queue for that is
    the daemon's. After storing, the item is read back in the same session and compared (in
    constant time) with the token; one that does not hold it is deleted and the call fails. An
    item another program deletes between our search and our next call is treated as gone
    (`NoSuchObject`, `UnknownObject`, `UnknownInterface` or `UnknownMethod`): skipped when
    reading, counted as deleted when deleting. Of several copies (a crash between two stores)
    the newest by `Modified` is read, equal times going by the item's number, and a store
    removes the others.
  - **What the daemon must do with the store:** store and delete for one account one after the
    other, never at once, and drop a store still pending (a refresh that rotated the token) for
    an account being signed out. After every token it loads and every refresh, compare the
    identity the provider reports (tenant id, user's object id, drive id; §5) with the one
    recorded for the account: on a mismatch it refuses the token, syncs nothing and asks the
    user to sign in again (see "Who else can reach the tokens" below).
  - **What each error becomes** (`SecretStore` errors to the daemon's results; DESIGN §7.3,
    §9.4, §9.7): `Locked`, `NoKeyring`, `Dismissed` and a cancelled `delete` whose items are
    still there are `KeyringStillLocked` for `SignOut(refuse)`, and the sign-in step's "Unlock
    your keyring" / "The keyring is still locked"; `NoService`, `ServiceVanished`, `TimedOut`,
    `BusClosed`, `Refused`, `Protocol`, `Crypto` and `Bus` are `NoSecretStore` (the cause
    logged); `EncryptionUnsupported` is `NoSecretStore` with its own sentence (DESIGN has no row
    for it yet); `SignOut(defer)` queues the deletion for every error. The full table is in
    `crates/secrets/src/error.rs`.
  - **Who else can reach the tokens** (recorded 2026-12-15, after review): the Secret Service
    has no access control between programs of the same user. Any program in the session can
    read our items from an unlocked keyring, plant an item with our attributes, or, where no
    Secret Service runs, claim `org.freedesktop.secrets` itself and receive the token when we
    store it. This is the standard's trust model (the user's session is one security domain)
    and no client can change it; my-drive does not pretend otherwise. What it does: secrets
    travel only encrypted, the store never sends a secret to a name it did not just open a
    session with, and the daemon checks the identity behind every token it loads (above), so
    a planted token cannot make it sync another account into the user's folders.
  - **Prompts:** reading never prompts; a locked keyring is reported (`Locked`) and the daemon
    either asks the service to unlock it (`Unlock`, the service shows its own dialog; one prompt at
    a time, DESIGN §4.5) or waits until something else unlocks it. A service that answers
    `Unlock` with no prompt while things stay locked (it unlocks in a window of its own) is
    waited for like any other unlock; `Dismissed` means only that the service said the prompt
    was dismissed, and a prompt that ends without that while something is still locked is
    `Locked`. Cancelling a wait never sends `Prompt.Dismiss`: GNOME Keyring before 51 aborts
    when an unlock prompt is dismissed ("Fix crash when prompt is dismissed [!110, #37]" in
    its 51.0 NEWS; Debian 13 ships 48.0, Fedora 45 51.1), which would take down the user's whole
    keyring, and the service's version is not visible over D-Bus (inside Flatpak not even which
    service it is). The dialog stays for the user to answer or close, and what they answer still
    applies; with GNOME Keyring a second request queues behind it (tested), other services may
    show a second dialog.
  - **Cancelling and time limits:** every operation that can wait for the user takes a cancel
    future, which the daemon always passes (the user's Cancel, shutdown); it stops the whole
    operation wherever it is, releases the one-prompt lock and closes the session, also when the
    operation's future is just dropped. Every single call to the service or the bus is limited
    to 25 seconds (`TimedOut`), so a service that hangs cannot hold the daemon; waits for the
    user have no limit but the cancel. Our own bus connection closing (`BusClosed`) is told
    from the service quitting or being replaced (`ServiceVanished`).
  - **Tests** run a real GNOME Keyring (`gnome-keyring-daemon --components=secrets`) on a private
    bus with a throw-away home folder, and a fake gcr system prompter in place of the desktop's
    password dialog (`crates/test-bus`, `keyring`); they never reach the user's bus or keyrings.
    Both CI jobs install `gnome-keyring`; without it the tests fail and name the package. They
    ran against GNOME Keyring 48.0 (Debian 13, in a container) and 51.1 (Fedora 45). What GNOME
    Keyring cannot be made to show (KeePassXC's hidden locked database, items locked one by one,
    unlocking without a prompt, prompts to create or delete an item, items deleted by another
    program between two calls, a service without encrypted sessions, invalid public keys,
    replies of the wrong shape, calls never answered) runs against a programmable fake Secret
    Service on the private bus (`crates/secrets/tests/support`), whose key exchange is written
    again from the spec rather than borrowed from the client.
- **The sign-in browser** (`crates/desktop`, `Browser`, decided 2026-12-15 with M1): the daemon
  opens the sign-in address through the OpenURI portal (`OpenURI` with `ask` false and a
  `handle_token`, waiting for the request's `Response`), which works inside and outside Flatpak
  and lets the desktop pick the browser and focus it. Where no portal answers (window-manager
  sessions without `xdg-desktop-portal`, a portal without an OpenURI backend, a portal error), it
  runs `xdg-open`, the freedesktop way of opening a URL, as a transient systemd user unit of its
  own (`app-io.github.dogusp.MyDrive-xdg\x2dopen@<random>.service` in `app.slice`, `Type=exec`,
  `ExitType=cgroup`): outside the daemon's sandbox and alive after the daemon exits, as the
  browser must be. Without a systemd user manager (the daemon run by hand) it is a child in its
  own process group. A user who closes the portal's chooser (`Response` 1) has answered, so
  nothing else is tried; neither after a portal that took the request and did not answer in a
  minute, nor after one that quit holding it (`NoReply`): a second browser would only surprise.
  A portal call that does not return within 20 seconds never reached a chooser, so the fallback
  runs. Inside Flatpak there is no fallback: `xdg-open` there is a front for the same portal.
  Every way it can fail is one typed result (`NotOpened`), which the window turns into
  "my-drive couldn't open a browser" with the address to copy (DESIGN §7.3). Decided after
  review (2026-12-15):
  - **Only the authorize endpoint:** `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize`
    with `common`, `organizations`, `consumers` or a GUID as the tenant, and only the characters
    RFC 3986 allows in a path and query (percent escapes well formed), never `$`. Logs never show
    the query.
  - **The response is the portal's:** the subscription to `Request.Response` is made before the
    call and is not tied to a path (a portal older than `handle_token` picks its own and may
    respond before its reply is read); a response counts only when it comes from the portal's
    unique name that answered the call and on the request path it returned, so another program
    cannot end the sign-in with a fake "closed".
  - **The unit:** the command line goes as `ExecStartEx` with the `no-env-expand` flag, so
    systemd passes every argument as it is (checked on systemd 262: `ExecStart` set over D-Bus
    expands `${NAME}`, a word that is `$NAME`, and `$$`; specifiers like `%h` are not expanded
    in either). A manager without `ExecStartEx` (systemd before 243, older than any distribution
    we support) refuses the property, and then `ExecStart` is used, which is safe because the
    address can hold no `$`. The daemon's `DISPLAY` and `WAYLAND_DISPLAY` go with it as
    `Environment=` (some sessions do not import them into the user manager; the manager sets
    `XDG_RUNTIME_DIR` itself). `AddRef` keeps the unit and its exit status until the daemon has
    read it and calls `Unref`; `CollectMode=inactive-or-failed` then removes it, failed or not,
    so nothing is left in `systemctl --user --failed`. Ran on systemd 262 in a container:
    success, exit 3, a program that cannot execute (203) and one still running after the grace
    all reported, no unit left after any of them.
  - **Tested** against fake portals and a fake systemd manager on a private bus (the fake
    expands `ExecStart` as systemd does, so a regression shows), and with the real
    `xdg-desktop-portal` 1.22.1 under GNOME Shell and under KWin in throw-away containers.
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
- Tokens are held in zeroising, redacting types (`secrecy`), so `{:?}` cannot print them. The
  Secret Service client also wipes the session's private exponent, the shared value in each form
  it holds it, the HKDF input and state, the AES key and every plaintext buffer it fills; copies
  the arithmetic and cipher crates make in registers or on their stack are beyond its reach.
- Other programs of the same user are inside the trust boundary of the Secret Service: they can
  read an unlocked keyring, plant items, or claim `org.freedesktop.secrets` where no service runs
  (§8, "Who else can reach the tokens"). The daemon therefore checks the identity behind every
  token it loads or refreshes against the one recorded for the account, and refuses a mismatch.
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
