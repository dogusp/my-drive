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
  local/                   the only code that touches the user's files: checking a sync root, scanning, hashing, writing, moving, trashing (§6)
  watch/                   inotify over a whole sync folder: tells the engine where to look again, never what happened (§6)
  state/                   SQLite, one file per account: the remote tree and its delta link, selective-sync exclusions, sync roots and the base (§6)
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
  The window claims it before Qt starts, without queueing, and serves the freedesktop
  `org.freedesktop.Application` interface at `/io/github/dogusp/MyDrive` (2026-12-15): a second
  start finds the name taken, **checks the holder** with the daemon's own caller rules
  (`CallerPolicy` in `crates/ipc`: same user, a pidfd from the bus, same security label, same
  pid, mount and user namespaces, no `/.flatpak-info`) plus the same executable file (device and
  inode of `/proc/<pid>/exe` and `/proc/self/exe`), then calls `Activate` on the checked unique
  name with its launch ids (the activation token and the startup id, each only when 1 to 512
  bytes of printable ASCII) and exits with status 0 before loading Qt. A holder that is not this
  program gets nothing and is logged with its pid and control group: a launch token lets whoever
  holds it take the focus (2026-12-15, the security review). With no answer within one 5-second
  deadline for the whole claim, an error, a holder that is not ours, or no session bus, the start
  opens its own window. The ids leave the environment while `main` still has one thread (checked
  in `/proc/self/task`), and reach the compositor as values, never through the environment again
  (DESIGN §4.1). `Activate` changes nothing but the window's visibility and focus, so it needs no
  caller check; it is coalesced (one showing queued at a time, token-less requests at most once a
  second), answered only once the window has taken the request to show itself, and refused once
  the window is closing (as is a request it had not yet taken), and the name is given up as soon
  as the event loop ends, so a start at that moment opens its own window. `SIGTERM` and `SIGINT` close the
  window through the same path. `Open` and `ActivateAction` answer "not supported". The desktop
  entry has no `DBusActivatable`: the bus never starts the window. In the Flatpak the holder
  cannot be proven from the host's `/proc`; there the second start proves it with a key in the
  app-private runtime folder and an HMAC challenge (recorded 2026-12-15, built with the Flatpak;
  DESIGN §4.1).
  The interface lives in `crates/ipc`: commands as methods, state as properties, events as signals.
  It is served at `/io/github/dogusp/MyDrive/Daemon` as `io.github.dogusp.MyDrive.Daemon1`; the
  trailing number is its major version, and a change that breaks clients becomes `Daemon2`, served
  beside it. M1's members are below ("The interface in M1"), with the table of signatures in
  `crates/ipc/src/lib.rs`. The daemon's own errors use only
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
  retried), a failure is status 1, a wrong command line status 2, an account file of a newer
  format status 4 (never retried either: only a newer my-drive can read it, and the daemon never
  overwrites it; 2026-12-15). Connecting to the bus and claiming
  the name are bounded (25 s, the bus's own activation timeout; exit 1 when it runs out), every
  method call has the same limit, and `SIGTERM` or `SIGINT` stop the daemon at any point, start-up
  included. The name is asked for only once a call to the daemon's own connection was answered
  (2026-12-22): zbus begins to take calls in the background and never answers one that comes
  before, and the call that started the daemon comes the moment it has the name. `SIGTERM` and
  `SIGINT` release the name and exit 0; so does the end of the session bus.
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
    - read what the daemon tells the window and the CLI (2026-12-15). Being "ours" and receiving a
      unicast signal give no secrecy from a program of the same user: it can start the installed
      `my-drive` or `my-drive-cli` itself and steer it (a fork and `exec` of our binary with its
      own arguments, or `ptrace` on it, since our clients stay dumpable), or watch the whole bus
      (`BecomeMonitor` is allowed to any connection of the bus's own user). So nothing the daemon
      sends is a secret: no token ever crosses the interface, and the sign-in address carries only
      the PKCE challenge, never the verifier.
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
- **The interface in M1** (decided 2026-12-15). Still `Daemon1`: every change since M0 adds
  members, keys and values, which a client reads as `Unknown` when it does not know them. Records
  are `a{sv}` and choices snake-case strings (`crates/ipc/src/types.rs`). Constant properties
  `Version`, `Providers` (`a(ss)`) and `RedirectUri`; methods for any admitted caller:
  `ListAccounts`, `AccountStatus`, `AccountStorage`, `AccountDetails`, `CheckNow`,
  `CheckSecretStore`, `UnlockKeyring`; methods for our own window and CLI only:
  `AccountProblem` (2026-12-22), `BeginSignIn`,
  `CancelSignIn`, `SignInAddress`, `ReauthenticateAccount`, `SetClientId`, `RenameAccount`,
  `SignOut`, `CancelSignOut`, `ReportView`; signals `AccountsChanged()` and `AccountChanged(s)`
  to everyone (names only), `SignInProgress(s, s, a{sv})` and `SignOutProgress(s, s, a{sv})` to
  the connection that started the operation only (a unicast signal, which reaches it without a
  match rule; the client subscribes before it starts). Errors: `NotAllowed`, `UnknownAccount`,
  `UnknownSignIn`, `UnknownSignOut`, `InvalidArgument`, `Busy`, `TooManyAccounts`,
  `TooManySignIns`, `Failed`. The two "too many" errors (2026-12-22) replace a `Busy` the window
  could only tell apart by counting accounts itself; `Busy` now always means that this very
  account is signing in or out already. Where this differs
  from DESIGN §15.8, and why:
  - `Accounts`, `AccountStatus(account)`, `AccountStorage(account)` and `AccountDetails(account)`
    are **methods**, not properties: a property takes no argument, D-Bus gives no caller check or
    error name of ours on `Get`, and a changed property's value reaches every listener (the rule
    above). `ListAccounts` with `AccountsChanged` and `AccountChanged(account)` is DESIGN's
    "invalidation only", by name.
  - `SignOut` returns an operation id and ends in `SignOutProgress(id, "finished", {result,
    reason?, details?})`, with a `waiting_for_keyring` step before: unlocking a keyring waits for
    the user, longer than the 25-second limit of a method call. `CancelSignOut(id)` is DESIGN's
    Cancel while the keyring is asked; it leaves the account as it was.
  - `AccountStatus` carries the account's `email` (for "Sign in as {email}") instead of DESIGN's
    `detail_values`, and nothing of transfers yet (no sync in M1); `AccountDetails` is
    `{client_id, builtin_client_id}` for the client id row; `already_added` names the account in
    `account_id`.
  - `signed_out` has a reason for every cause (2026-12-15, after review): `ended` (Microsoft ended
    the sign-in), `account_mismatch`, `missing` (the store answers but holds no sign-in; never
    written to the file, as it may come back with its keyring), `admin_consent_required`,
    `blocked_by_policy`, `permissions_not_granted` and `client_refused` (Microsoft refuses the
    app registration: a user's own client id deleted, `invalid_client`, `unauthorized_client`,
    or another lasting client error to a refresh).
  - `AccountProblem(account)` (2026-12-22) answers `a{sv}`: `details`, the text behind **Show
    details** (first line "my-drive error: {code}"), `organisation`, and `admin_consent_address`
    for `admin_consent_required` only, each left out when there is none. The details of a
    signed-out reason come from the account file, those of a password store state (and of
    `missing`) are made anew each time the store is asked. Own-only, as Microsoft's messages may
    name people and tenants; `AccountChanged` is sent when the answer changes.
  - `ListAccounts` fails with `Failed` like every other call when the core could not start: an
    empty list would say "no accounts".
  - Not built yet: `Quitting` (with `Quit`, M6) and the Flatpak handshake (`Hello`, `Prove`).
- **The folder tree on the interface** (M2, decided 2026-12-22). Signatures in the member table of
  `crates/ipc/src/lib.rs`, records in `types.rs`; still `Daemon1`.

  | Member | Callers | What |
  | --- | --- | --- |
  | `FolderTreeStatus(account)` | any | `complete` (one listing was read whole), `up_to_date`, `reading`, `checked_at`, `problem` with `retry_at`, `notice` with `notice_at`, `revision` |
  | `FolderTreeSummary(account)` | own | folders, files and bytes, and what of them is kept; the number of items that can't be synced |
  | `ListRemoteFolders(account, folder, after_name, after_id, limit)` | own | one level: at most 500 subfolders with what each holds, and `more`; `""` is the top level |
  | `FindRemoteFolder(account, path)` | own | the folder at a path, one name per level: `found`, `not_found`, `not_a_folder`, `ambiguous` |
  | `ListUnusableItems(account, after_id, limit)` | own | items that can't be synced, each with its reason |
  | `Selection(account)`, `SetSelection(account, excluded)` | own | the excluded folders' ids, at most 10,000, replaced as a whole |
  | `DismissTreeNotice(account)` | own | the user has seen the notice |
  | `FolderTreeChanged(account)` | signal to all | the tree, its status or the selection changed |

  - **Any or own.** Names, sizes and the choice of folders describe a person's private files, so
    every call that carries them is own-only, as is what changes anything. The status and the signal
    say how the reading goes and nothing about the drive, so any program of the user may have them,
    like `AccountStatus`. DESIGN §8.8 marked `Selection` "any"; ids of the folders a person leaves
    out are as private as the folders, so it is own.
  - **Bounds.** Every reply is a page or a fixed record; ids, names, path levels and list lengths
    are checked before the core sees them. Paging goes by the last name and id, not by a number, so
    a folder added meanwhile neither repeats nor hides another.
  - **Errors:** `UnknownFolder`, and `TreeNotReady` while nothing of the drive was read. A read that
    meets a long write (on a network disk one holds readers for seconds) answers `Busy`, for the
    client to ask again; the status comes from memory and always answers. After a change of the
    selection while the tree is not settled, which can last hours (offline, the feed's rest),
    `FolderTreeSummary` leaves out what is kept until it can be worked out again.
  - `SetSelection` only stores the choice. It has no grace and no pending change yet: nothing is
    synced, so nothing can be removed by it. M5 adds both before any folder follows it (§6).
- **The folder tree in M2** (`crates/core`: `tree`, `feed`, `folders`, `databases`; 2026-12-22).
  - **One loop per account** opens the account's state database at once, so the tree can be read
    offline and signed out, and asks Microsoft only through a session whose identity check passed.
    It fetches at the store's cursor and applies each page before it asks for the next; a stop at
    any step (sign-out, sign-in again, shutdown) loses at most a page, which is read again. The
    database's calls run off the runtime's threads.
  - **How often:** every 5 minutes, and at once on `CheckNow`. Graph has no push to a program
    without a public address, an empty change request is one small call, and five minutes is also
    the default of `abraunegg/onedrive`. A throttled answer waits Microsoft's time, whatever
    the user presses; other failures wait one minute, doubling to 30.
  - **Failures.** Only what is wrong with the change feed itself (a refused link, a resync, a page
    refused, a chain without an end) goes to the store's ladder (§6); being offline, throttled or
    answered with a server error never does, so trouble on the way never lists a drive again. When
    the ladder gives up, or the store says the drive asks for a whole listing again and again, the loop
    rests 6 hours and says so (`changes_unreadable`, `listed_too_often`); `CheckNow` ends the rest,
    at most every 5 minutes. Neither showing the account in the window nor signing in again ends it,
    and the time Microsoft gave holds for the account whatever loop it was given to: it is looked at
    before every request. Rests are kept in memory, not across a restart. A `404` for the drive
    is `drive_not_found` and has the account's identity checked; nothing is deleted.
  - **Questions** (2026-12-22). What the drive left out is asked for by id (§6, "Silence is not a
    deletion") by the same loop, once the changes are read to their end: so no page is applied
    meanwhile. At most 2,000 items, four at a time, their answers recorded in one call; then the
    changes are read again, and so on until there are no questions, at most 50 times in a round. An item
    without an answer (a `403`, a server error, an answer that cannot be used) rests alone, 1
    minute doubling to 30; eight in a row are the drive's trouble and end the round, as being
    offline, throttled or signed out does, with the answers there are recorded.
  - **A replaced drive** is written into the account file (`replaced_drives`) with the new one, and its
    tree and excluded folders are removed from the database once that file is written: a daemon
    that starts with the old drive again still needs them. A drive with a folder stays.
  - **Totals** come from the store's outline, worked out in the background once per revision and
    kept. While a listing is under way the sums would be of a mixture, so the last ones are shown,
    and none before the first listing is whole or after a start in the middle of a change
    (`contents` is left out). They are my-drive's own
    sums of the files it lists, not the folder sizes the provider states.
  - **The database's identity.** The account file keeps the `DatabaseId` last used. A database that
    was `Replaced`, `Lost` or `Exchanged` (§6) is written there as a notice, with its time, before
    anything is read into it, and stays until `DismissTreeNotice`: the excluded folders were in it.
    A database of a newer my-drive (`database_newer`) is left alone. One that cannot be opened again
    after damage is shown as `database` and tried again with the doubling wait.
  - **Removing an account** writes the database's deletion into the account file in the same write
    that removes the record; the file is deleted after the loop has let go of it, and again at the
    next start if the daemon stopped in between. Only databases queued like this are deleted: one
    without an account is left where it is, as the account file may have been set aside. A sign-out
    that is refused takes its mark out of the account file again, and tries until that is written:
    the next start would otherwise finish it.
- **The command line** (`cli/`, `my-drive-cli`, M2, 2026-12-22) checks the owner of the daemon's name
  exactly as the window does and holds no state. `accounts` and `folders [ACCOUNT] [PATH] [--depth
  N]`, both with `--json`; the account may be left out when there is one. Text escapes names as the
  log does (`crates/log`, `escape`), JSON writes the same characters as `\uXXXX`, which reads back
  unchanged. Notes and errors go to standard error. Exit status: 0 done, 1 failed, 2 usage, 3 the
  daemon cannot be reached or is not ours, 4 no such account or folder, 5 nothing read yet; they
  never change meaning. It asks again after `Busy` for about ten seconds. No shell completions yet.
- **How the daemon checks its callers** (built with M1, 2026-12-15; `crates/ipc`,
  `CallerPolicy`). Each method call is judged before its arguments are used (zbus decodes them
  as it dispatches; the method reads none before the check, and they are bounded by the bus's
  message limit): a call without a sender (a peer-to-peer connection) is refused; then `GetConnectionCredentials` from the bus:
  the caller's uid must be the daemon's, its security label the daemon's own (read once from the
  bus; any difference, a label on one side only included, is refused, so a `snap.*` AppArmor
  profile or another SELinux domain is out), and a `ProcessFD` is required. From the pidfd, in
  `spawn_blocking`: the pid (`/proc/self/fdinfo`), the caller's pid, mount and user namespaces
  (`/proc/<pid>/ns/*`, compared with the daemon's own), the absence of `/proc/<pid>/root/.flatpak-info`
  and the executable (`/proc/<pid>/exe`, not ending in " (deleted)"); then the pidfd's pid is read
  again, and a process gone in between is refused. Any read that fails refuses the call, so a
  caller that made itself non-dumpable (its `/proc` entries unreadable) cannot call at all; the
  window and the CLI therefore stay dumpable (only the daemon turns dumping off, §12). A caller
  in another namespace is told to run it on the host. A caller that passes is "ours" when its
  executable is `my-drive` or `my-drive-cli` in the daemon's own folder (`/proc/self/exe`'s
  folder), and "another program of the user" otherwise, which may make only the "any" calls.
  Refusals are logged with the caller's unique name, never its arguments: the first of each
  caller at info, later ones at debug (the daemon remembers up to 4,096 refused names, then starts
  again), and at most ten at info in ten minutes for all callers together (2026-12-22): a program
  that connects anew for every call has a new name each time, and must not fill the journal
  either. Reading the properties
  (`Version`, `RedirectUri`, `Providers`) is not checked: they are constants of the installed
  program, the same for every caller. A caller that leaves the bus while its call starts a
  sign-in or reports a view is found out when the call returns (`NameHasOwner`, answered in order
  with the bus's own `NameOwnerChanged`), and what the call started is cancelled at once, as for
  a caller that leaves later. Tests run the
  rule against a real bus, the test binary standing for our program and a hard-linked copy of it
  for another; the namespace rule was checked by hand with `unshare` (user, and user with pid
  namespaces: both refused with the message), since CI's containers cannot make namespaces.
- **The tray's menu takes any caller, Quit included** (2026-12-22). The menu is drawn by the
  desktop's panel, any program that speaks the tray's protocol, so there is no executable to check,
  and which program owns the watcher's name says nothing: it is not always the one that draws. What
  another program gains is little: it can open the window or a sync folder, pause, resume and quit,
  the last of which any unsandboxed program of the user can do with a signal. None of them signs
  out, deletes, or tells anything about files, and the user sees that my-drive stopped. The tray is
  on a bus connection of its own (§8), which serves nothing else; the daemon's own `Quit` stays
  for the window and the CLI only.
- **The core in M1** (`crates/core`, decided 2026-12-15). The daemon claims its name first and
  only then starts the core, so a second daemon that finds the name taken has read and written
  nothing; calls that come in between wait for the start. It stops the core (five seconds at
  most) before it gives the name up.
  - **The account file**, `$XDG_STATE_HOME/my-drive/accounts.json` (`~/.local/state/my-drive/`),
    beside the window's `window.toml`: what the daemon keeps of each account between runs, never a
    token. JSON (`"version": 3`), because it is a handful of records written whole; what is on the
    drives is in the state databases (§6), one per account. Per account: a random 128-bit id (never reused), the provider, the name, the
    canonical identity (§5), the client id, why it is signed out (the reasons above but
    `missing`) with the details Microsoft gave, the last storage figure with its time; and the
    queue of sign-ins to delete from the password store. An account and a queue entry also carry
    the password store's prompts that may still save a sign-in for it (**Signing out** below).
    Version 2 (2026-12-22) added the details, the prompts and a list of client ids (below); a
    version 1 file is converted as it is read (no details, no prompts). Version 3 (2026-12-22, M2)
    added each account's `database_id`, `tree_notice` and `replaced_drives` and the queue `pending_database_deletions`
    ("The folder tree in M2" below); a version 2 file is read as it is. The details of every
    error, kept or only shown, are tidied where they are built (`crates/core/src/details.rs`,
    2026-12-22), as Microsoft's message in them is text from outside: control characters and those
    that hide themselves or turn the direction of text are taken out (line breaks stay); the
    secrets the daemon holds at that moment are replaced by "[removed]" wherever they appear whole
    (a sign-in's `state` and tokens; for an account's check its refresh token, the newest one it
    rotated to, and the access token), and so is every unbroken run that looks like one, 64 or
    more characters a token could be made of or 43 or more of the base64url alphabet, the length
    of our `state` and PKCE verifier (Microsoft's ids are 36 characters); and they are cut to 4
    KiB. The authorisation code and the verifier never leave `crates/onedrive`, so the daemon
    cannot compare them: a code shorter than those runs would not be recognised. The folder is made 0700 and must be ours and not a link; the file is
    0600, at most 16 MiB, opened without following links and without blocking (a FIFO in its
    place is refused, not waited on), and written atomically (a new file in the same folder with
    `O_EXCL`, synced, renamed over the old one, the folder synced; a test kills a writer at
    random moments and finds a whole file every time). Every new field or value raises `version`,
    so a file with something this build does not know was not written by my-drive:
    unknown fields are refused, not carried along (2026-12-15, after review). A file that cannot
    be read (not JSON, an unknown field at the top, more than 1,000 accounts) is moved aside
    (`accounts.json.set-aside-<time>`) and the daemon starts without accounts; when only some
    records break a rule (unreadable, an unknown field, a duplicate or malformed id, an unknown
    provider), they are dropped and the original is kept under that name too before the cleaned
    file replaces it. The sign-in of a dropped record is left in the password store, never
    queued for deletion: the record may be a newer my-drive's. Of the files set aside
    (2026-12-22) the newest five are kept, each for 30 days at most, as they hold the accounts'
    e-mail addresses (looked at when the daemon starts and once a day; one dated in the future by a
    wrong clock counts from when it is first seen), a file whose very bytes are kept already is not kept
    twice (a daemon that stops before it writes the cleaned file would add one at every start),
    and when the original cannot be kept, as a copy or, on a full disk, as a second name for it,
    the daemon does not start: it never overwrites a file it could not read. It does not start
    either when, after setting the original aside, it cannot write the cleaned file. An older
    format and a change cut short lose nothing by not being written (the next start does them
    again), so on a full disk the daemon logs that and goes on (2026-12-22). The deletion queue
    takes no new **Remove anyway** at 10,000 entries (2026-12-22; before, it gave up the oldest,
    whose sign-in then stayed in the store with nothing that remembered it): that sign-out ends
    in `failed` and changes nothing, and `BeginSignIn` for a new account answers `Failed`. What
    is queued without asking (an addition cut short, a sign-out that found nothing) has room
    above that. A file of a newer version stops the daemon with exit status 4, which the unit
    does not restart, and is left alone. The parser is total and has a fuzz target
    (`crates/core/fuzz`, `account_file`): any bytes, and whatever it reads reads back as itself
    once written again; the largest file allowed reads in well under a second (a test).
  - **Changes cut short.** An account being added is written with `"pending": "adding"` before
    its token is stored and loses the mark after; one being signed out is marked `signing_out`
    before its token is deleted. At start a marked record is dropped and its token queued for
    deletion, so a crash never leaves half an account or one the user removed. A change of client
    id writes the new id with the old one among `other_client_ids` before the new token is stored;
    if the daemon stops in between, or the store is cut short (cancelled, no answer), the stored
    token may be for either. A list (2026-12-22), because a second change may be cut short before
    the first is settled, and the token may then be for any of the three; at 16 a further change
    is refused. The next check tries the current id and, when Microsoft's answer stops the session
    (any of the reasons above but another account's sign-in), each of the others, and keeps the
    one that works; when none does, the account keeps the id it had and the answer that one got.
  - **Each account's task** loads its token, builds its session and checks the account: it renews
    the access token when due, then reads the identity and compares it with the stored one before
    anything else (§5, §12); another account's tokens sign it out with `account_mismatch`, kept
    in the file, and nothing of them is used or stored; the same person with a new drive is
    taken, and logged (no folder exists in M1); then the storage (DESIGN §5.5: at start, every 30
    minutes, after a sign-in, when the window starts showing the account and the figure is older
    than five minutes, and on `CheckNow`). Every answer that stops the session (the session's own
    rule: `sign_in_again`, another account, admin consent, a policy, a missing permission, any
    other OAuth client error to a refresh) signs the account out with its reason, kept in the
    file, and drops the session: nothing more is asked of Microsoft until the user signs in again
    (2026-12-15, after review). Failures wait one minute, doubling to 30; a throttled answer waits
    Microsoft's time, never less than that doubling wait. `CheckNow` and `ReportView` go through
    one gate (2026-12-22; `ReportView` had none): together they wake the task at most once in 30
    seconds, counted from the last check and from the last wake-up, whatever the account's
    state, and never before the time a throttled answer gave. A refresh token Microsoft rotates
    is stored by the account's writer, and only once that session's identity check passed: a
    personal account's ID token cannot name the account, so until then the token is held in
    memory, and dropped when the check fails (2026-12-15). The newest only, one store at a time
    per account (a lock per account shared with sign-in, sign-out and the deletion queue),
    waiting for an unlock when the keyring is locked; signing out or signing in again stops the
    writer first, an account being added or signed out starts no task, and the writer checks
    under the account's lock that the account is not being signed out, which the sign-out holds
    until the record is gone: no old token is written after a new one or after a deletion. A
    check cut short by the end of its task no longer reads as running (`checking`, 2026-12-22).
  - **Background work never prompts** (2026-12-15, after review). The account's task waits for a
    locked keyring instead of unlocking it; the writer and the deletion queue store and delete
    with `SecretStore::store_without_prompt` and `delete_without_prompt`, which hand a prompt the
    store asks for back to it unshown (`Prompt.Dismiss` before `Prompt.Prompt`). The account then
    reads "keyring locked", and the work waits for the user's next own dealing with the store
    (**Unlock** in the window, a sign-in or sign-out that reached it); only then is the prompt
    shown, once. Whatever the user starts with the store meanwhile (a sign-in, a sign-out, an
    unlock) makes the background work let go of a prompt it has open first, and none opens until
    that is done (2026-12-22): one prompt is waited for at a time, and the user must never wait
    behind one they did not ask for. A store that shows no keyring, no default one or does not answer is watched for
    changes (its signals, a service starting, quitting or replaced) and tried again at once,
    with the doubling wait as a bound. Since 2026-12-22 one watch runs as long as the core
    (`SecretStore::watch`), and each try notes where it stood before it asks the store, so a
    change that comes between the answer and the wait is not missed; an account whose sign-in is
    `missing` waits for changes in the same way, and is searched once more after the store said
    its keyring is open, as it may have opened just after the first search; and a store that
    answers "locked" while it says it is unlocked is asked again after the doubling wait, never
    in a loop.
  - **Signing in** follows DESIGN §7.3: the store is made ready before any browser opens (unlock,
    or create the keyring); the browser is opened through the portal and, when none opens, the
    address waits for **Copy sign-in address**; the identity is read; a new account already added
    is refused, and a sign-in again must be the same account (§5). Four sign-ins at most run at
    once, one per account; each is bound to the connection that started it, which alone sees its
    progress and address, and is cancelled when that connection leaves the bus.
  - **Signing out** deletes the token, then the record (`refuse`), or removes the record at once
    and queues the deletion (`defer`, **Remove anyway**). A deletion that finds nothing while the
    store shows no keyring at all is not taken for done (2026-12-15, after review): the keyring
    holding the sign-in may be closed (KeePassXC with its database closed, a GNOME keyring file
    that is not there), so `SecretStore::read` and `delete` answer `NoKeyring` then, the sign-out
    asks the store to open a keyring as it does to unlock one (`waiting_for_keyring`), and a
    queued deletion stays queued. Should the user create a new keyring at that prompt instead,
    a sign-in kept in a keyring the store no longer opens cannot be reached by any program; it
    stays there. A deletion that finds nothing while the default keyring is open is no proof
    either (2026-12-22): the sign-in may be in another keyring that is closed (KeePassXC with a
    second database open, a KWallet wallet), and the store does not say so. The account is then
    removed as asked, the result is `ok`, and the sign-in joins the queue. The user is not told: there
    is nothing for them to do, and most often the sign-in is simply gone.
    **When an entry ends** (2026-12-22): only when its sign-in was found and deleted while no
    prompt could save another. Age ends none. Microsoft's table of 90 days covers its
    organisations' accounts and has no row for personal ones
    (<https://learn.microsoft.com/entra/identity-platform/refresh-tokens#token-lifetime>), and its
    page for apps like this one says their refresh tokens have no specified lifetime
    (<https://learn.microsoft.com/entra/identity-platform/v2-oauth2-auth-code-flow>), so no time
    makes a hidden sign-in harmless; a limit of our own would lose track of one that works, and
    would depend on the computer's clock. An entry kept for good costs a line in the file and a
    search now and then, and the queue is bounded.
    **Prompts left open** (2026-12-22): my-drive never closes a prompt the store showed (§8), so one
    left behind by a cancelled sign-in again, by the sign-out itself, by a rotated sign-in or by the
    daemon stopping can still be accepted, and the store then saves the sign-in after the account
    was signed out. So each prompt to save a sign-in is counted on the account, by the bus's id and
    the store's unique name there, and written to the file before it is shown; it is taken off when
    the store says it was answered. A sign-out with one left queues the sign-in even when it found
    and deleted one, and the entry outlives its deletions until the store that showed the prompt
    has left the bus, at the latest at the end of the session; the next sign-in found then ends
    it. An account being added needs none of this: the first sign-in found is its only one. The queue lives in the account file and is
    worked through whenever the store answers (at start, after an unlock, when a keyring or a
    Secret Service appears, when an entry is added), without ever prompting by itself. Every pass
    tries every entry (2026-12-22), so one that cannot be deleted holds up no other; a prompt left
    open is let go of when an entry is added or the user starts something with the store. Nothing is revoked at Microsoft: a public client has no
    per-app revocation, and revoking the user's sessions would sign them out everywhere.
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
  - **What the loopback redirect cannot prevent** (2026-12-15, after review). Any local program can
    connect to the listener, and one that learns the `state` (it is in the sign-in address, which
    a program of the same user can read: the browser's command line, the clipboard on request)
    can send its own authorisation code first; RFC 8252 §8.3 accepts this residual risk for
    native apps. PKCE stops it from using *our* code, but not from making us redeem *its* code,
    which signs us in to the attacker's account, not to the user's. Its consequence would be the
    user's files uploaded to someone else's OneDrive. So: **no file is uploaded for an account
    before the user has seen and confirmed "Signed in as {email}"** in the folder step (DESIGN
    §7.4), which is mandatory; the daemon enforces it when sync comes (M3): an account whose
    confirmation is not recorded in the account file syncs nothing, and the confirmation is
    recorded only through the window's or CLI's own call, after the identity check of that
    session.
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
- Changes: `GET /drives/{drive-id}/root/delta`, keeping the delta link per account. Personal and
  work drives differ in details (deleted items, what a delta page carries); both are tested.
  "Reading the drive" below has the decisions.
- Uploads: an **upload session** for every file that is not empty (parts a multiple of 320 KiB),
  resumed after a restart; "Writing to the drive" below says why small ones too. An upload session's `uploadUrl` and a download URL are
  pre-authenticated, so they are secrets: never logged; `uploadUrl` is kept only in the state
  database and deleted when the session ends; download URLs are never stored.
- Hash: **QuickXorHash** (`hashes.quickXorHash`), the only hash Microsoft guarantees on both
  personal and work or school drives (Graph's `hashes` resource; `sha256Hash` "isn't supported",
  `sha1Hash` and `crc32Hash` only "if available"). Even it is documented "if available": a file
  without one has an unknown hash, never a matching or a different one. Implemented in
  `onedrive/` (`QuickXorHasher`, `QuickXorHash`, 2026-12-15). Microsoft defines it on the
  QuickXorHash snippet page on learn.microsoft.com, by pseudo-code and a reference C#; the two
  agree (the pseudo-code's block read as a 160-bit number, its length bytes landing where the
  C# puts them), and where the prose is loose the C# decides: byte `k` of the content XORed
  into a 160-bit vector at bit `11·k mod 160`, wrapping; the length as 64-bit little-endian
  XORed into the last 8 bytes; the 20 bytes in standard base64 with padding. Because bytes 160
  apart land on the same bits, ours folds the content into 160 one-byte columns as it streams
  (wide XORs the compiler vectorises, no `unsafe`) and places the columns once at the end, so
  any split of the content gives the same hash. A file is read through a 128 KiB buffer; the
  call blocks, so async callers run it off the runtime's threads. Microsoft publishes no test
  vectors, so it is checked against a port of Microsoft's C#, a naive bit-by-bit
  implementation from the definition, the published vectors of rclone's Go port of Microsoft's
  C# (used against OneDrive since 2018), vectors of our own past 4 GiB, property tests and a
  fuzz target. The port and rclone's vectors are MIT-licensed test material, never installed
  (`packaging/README.md`). Hashes are compared as bytes; only Graph's canonical text parses.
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
  there is one. The secrets a token request sent (the authorisation code, the PKCE verifier, the
  device code, the refresh token) are taken out of that answer where it is parsed, plain or
  encoded, before its text is cut (decided 2026-12-22): an answer may quote them, and nothing
  outside `crates/onedrive` knows the first three to look for.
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

**Reading the drive** (`crates/onedrive`, decided 2026-12-15 with M2). Graph's contract as read
that day from Microsoft's pages: [driveItem: delta](https://learn.microsoft.com/graph/api/driveitem-delta),
[list children](https://learn.microsoft.com/graph/api/driveitem-list-children),
[driveItem](https://learn.microsoft.com/graph/api/resources/driveitem),
[itemReference](https://learn.microsoft.com/graph/api/resources/itemreference),
[remoteItem](https://learn.microsoft.com/graph/api/resources/remoteitem),
[hashes](https://learn.microsoft.com/graph/api/resources/hashes),
[fileSystemInfo](https://learn.microsoft.com/graph/api/resources/filesysteminfo),
[best practices for scanning](https://learn.microsoft.com/onedrive/developer/rest-api/concepts/scan-guidance)
and the [OneDrive error codes](https://learn.microsoft.com/onedrive/developer/rest-api/concepts/errors).
- **Addresses.** `GET /drives/{drive-id}/root/delta`, `/drives/{drive-id}/root/children` and
  `/drives/{drive-id}/items/{item-id}/children`, never `/me/drive/…`: every request names the
  drive the account was bound to, so after an organisation replaces a user's OneDrive the old
  drive's requests fail instead of quietly reading another drive (§6, one root, one drive). Each
  id is percent-encoded as one path segment (only ASCII letters, digits and `-._~!` stay as
  they are, so `/`, `%`, `?`, `#`, `:` and `\` cannot add a segment, a query or Graph's
  `:path:` syntax), ids are 1 to 512 bytes of visible ASCII and never `.` or `..`, and the
  address built is checked to be on Graph exactly as built.
- **What is asked for.** `$select=id,name,size,eTag,cTag,lastModifiedDateTime,fileSystemInfo,
  parentReference,file,folder,package,remoteItem,root,deleted` and `$top=200` (children's
  documented default page size; delta documents `$select` and `$top`). Graph carries the query
  into the links it returns (the scanning guide's example shows `$select` in a `deltaLink`).
  `fileSystemInfo.lastModifiedDateTime` is the time the uploading client gave the file (the one
  to give the local copy); `lastModifiedDateTime` is the service's.
- **Links.** `@odata.nextLink` and `@odata.deltaLink` are followed only when they are `https` on
  `graph.microsoft.com` (no other port, no user name, no fragment) under `/v1.0/`: checked when
  a page is read and again before the access token goes with one, since stored links come back
  from the state database. At most 16 KiB of visible ASCII; never logged (`Debug` prints the
  length), since the link is the account's position in its change feed. A delta page must carry
  exactly one of the two (the documented shape); neither or both refuses it.
- **A page is taken whole or refused whole.** Its body is capped at 8 MiB (a `Content-Length`
  over it is refused unread) and it holds at most 5,000 items, counted while it is parsed, so a
  hostile server can make a page fail but not make us allocate without bound; JSON nesting is
  bounded by serde_json's recursion limit, and nothing read is indexed or unwrapped. Unknown
  fields are ignored, and an optional field that is missing, `null` or of another type counts as
  absent (a size, a time, a tag). An item is never dropped on its own: once a full enumeration
  ends, the state database marks what it did not list as missing, so a dropped item would look
  deleted. A page is refused (`InvalidResponse`, nothing of it is used, the item's id logged but
  never its name) only when no reading of it is safe: an item id that is not valid, a root of
  another drive, a page after which the drive has two roots or its root is deleted (judged by each
  item's last entry, since 2026-12-22: "deleted" and then "there" is there), or links that break
  the rules above. Names `.` and `..` and names over 255 bytes are kept and left to the local side
  to report (§6). **A facet counts only when it is an object** (decided 2026-12-22): `"deleted":
  false`, `0` or text says nothing, so it deletes nothing, makes no item the root and no file a
  folder. An item left without a facet is `Unknown`: kept, never synced.
- **An unusable item does not stop the others** (decided 2026-12-22; before, it refused its page,
  and since Graph would send the same page again the whole account stood still for ever, against
  §6's rule that such names are reported). A present item whose name cannot be used (missing,
  empty, over 2,048 bytes, holding `/` or NUL; OneDrive's 400 UTF-16 units of path are at most
  1,200 bytes) or whose parent cannot (missing, not an id, itself), and any item, deleted ones
  included, whose `parentReference.driveId` is another drive (personal ids compared in their
  canonical form; what is said there may be about something else), is `ItemChange::Unusable`, with
  its id, the reason, its parent when that is known, and its raw name only to be shown. It counts
  as listed, so it never looks deleted; it is reported and never synced (§6, "Unusable items").
  A deleted item's bad name or parent counts as absent, since deleted items are matched by id.
  The root needs neither: its name is only shown (`root` when it has none that can be used) and
  its parent is dropped.
- **The hash** is `Known`, `Missing` or `Malformed` (`FileHash`); only `Known` compares, the
  other two are an unknown hash. A malformed one is logged at `warn` with the item's id (never
  its name), since Graph documents the hash as "if available", not as another text (decided
  2026-12-15 with the QuickXorHash review).
- **Personal and work drives** (the delta page's tables): delta never carries
  `parentReference.path` ("track items by id"); on work drives created and modified items have
  no `cTag`, and deleted items no `cTag` and no name; on personal drives deleted items have no
  `cTag` and no size. The root is in the first enumeration on both; a work drive's root carries a
  `parentReference` naming only its drive, which the parser checks and drops (the root has no
  parent). The same id may appear more than once in a sequence; every entry is handed on in
  Graph's order and the last one counts. Graph's note that a folder is deleted locally "only if
  it is empty after syncing all the changes" is the engine's rule too (§6).
- **Expired links and resyncs.** Graph answers `410 Gone` when it cannot give the changes since a
  link, with `resyncChangesApplyDifferences` or `resyncChangesUploadDifferences` (the OneDrive
  error list also spells them `resyncApplyDifferences`, `resyncUploadDifferences`, and has
  `resyncRequired`), at the top or in any `innerError` (read 16 deep at most). Each becomes a
  typed `DeltaAnswer::Resync(ApplyDifferences | UploadDifferences | Unspecified)`, never an
  error and never an empty page; any resync code under another status counts too, and a `410`
  without a known code is `Unspecified`, handled as `UploadDifferences`, the more careful one.
  The `Location` header's fresh link is not followed: a new enumeration from our own address is
  the same "fresh enumeration from scratch", with our `$select` and `$top`, and one fewer
  address taken from outside. What the engine does with it (§6): a full enumeration compared
  with the base, never a deletion because of the resync alone; items it does not list become
  missing in the state database and fall under the safety limits. `ApplyDifferences` lets the
  server's version win, deletions included (to the trash, within the limits), for items whose
  local copy still matches the base; `UploadDifferences` and `Unspecified` upload again local
  items the server did not list, and files that differ keep both copies.
- **A link that Graph refuses** (decided 2026-12-22). Public issue reports describe delta links
  answered with `400` ([#1408](https://github.com/OneDrive/onedrive-api-docs/issues/1408)) and next
  links answered with `404` ([#1476](https://github.com/OneDrive/onedrive-api-docs/issues/1476)) on
  personal drives; we have not seen either ourselves. Asking again would fail for ever, and taking
  the `404` for a drive that is gone would be worse. So a `400` or `404` to a stored link, a
  stored link that is not on Graph, and a page that names its own link as the next one are the
  typed `DeltaAnswer::LinkRefused`; a resync code in the answer counts first. The state database's
  `recover` (§6) says where to go on. Only a `404` to a request from our own address
  (`DeltaFrom::Start`) means that the drive is not there; and a `410` or a resync code to it is an
  error (`Provider`), tried again later like any other, since a resync would only ask for the same.
- **A refused page** (decided 2026-12-22) would come back the same for ever if it were only asked
  for again. The caller hands `InvalidResponse` from `delta_page`, and `InvalidPage` from the state
  database, to `recover` as `Failure::PageRefused`: the sequence again, then a full enumeration,
  then the account stops with a report. Nothing of the page is used and nothing is deleted.
- **Sequences that never end** (decided 2026-12-22). Reports describe next links that bring the
  same items again and again, each time with a new link
  ([#1424](https://github.com/OneDrive/onedrive-api-docs/issues/1424),
  [#1620](https://github.com/OneDrive/onedrive-api-docs/issues/1620); not seen by us). A next link
  equal to the one requested is refused at once, and the state database stops a sequence after 100
  pages in a row that list no item it had not listed (§6).
- **Error answers** (decided 2026-12-22) are read to 64 KiB (Graph's are a few hundred bytes) and
  parsed once. A larger one counts as empty and its status still counts, so a `410` is a resync
  whatever its body holds.
- **Redirects** are not followed: a `302` is Graph's answer, so the access token never goes to
  another host.
- **Compression is off** (recorded 2026-12-22): the HTTP client is built without decoders and sends
  no `Accept-Encoding`, so the caps count the bytes that are parsed. Turning it on would save
  traffic on first enumerations, and needs a cap on the decoded bytes as they come out of the
  decoder, not only on what arrives, and a test with a decompression bomb.
- **Headers.** No `Prefer` header is sent. `hierarchicalsharing` and `deltashowsharingchanges`
  are about sharing information, which we do not ask for; `deltashowsharingchanges` needs
  `deltashowremovedasdeleted` and `deltatraversepermissiongaps` and, to be processed correctly,
  `Sites.FullControl.All`; all of them are for permission scanning on work drives, where a
  user's own drive has no permission gaps. They come back with shared folders (phase 4), where
  losing access to an item matters. `deltaExcludeParent` is not sent: the parents keep each page's
  tree whole. `token=latest` is not used: Graph says a full local copy must start with a full
  delta enumeration.
- **`Prefer: Include-Feature=AddToOneDrive` is not sent either** (decided 2026-12-22). A public
  report ([#1891](https://github.com/OneDrive/onedrive-api-docs/issues/1891), open) says that since
  2025 personal drives leave the shared folders a user added out of delta and children, with or
  without this header. Shortcuts are only shown before phase 4, so one that is missing costs a line
  in the folder tree and never a file: a shortcut has no base, so its absence deletes nothing.
  Depending on a header that is reported not to help would only be another difference to test.
  A live test compares delta with and without it and fails if they differ, which reopens this
  decision; phase 4 has to settle it.
- **Personal Vault** (recorded 2026-12-22, from reports, not checked by us): the vault's folder may
  appear in the root's children, without any facet we know, while delta does not list it. It is
  then `ItemKind::Unknown` in a listing and absent from the tree, and is never entered or synced.
  Its name stays taken: a local item in the root with the vault's name (which depends on the
  account's language) would collide on upload with a remote item we do not know. The upload fails
  (`conflictBehavior` = `fail`) and the local item is reported as a name the remote side holds;
  it is never renamed, merged or deleted (M4).
- **Children** are for looking at one folder now; the tree comes from delta only (Graph: paging
  children is not guaranteed to return every item while the folder changes). Deleted items in a
  listing are left out.
- **Shared items** (`remoteItem`: a folder someone shared that the user added to their OneDrive,
  or a work drive's shortcut to a library) are `ItemKind::Shortcut` with their target's drive,
  id and kind. Decided for M2 to M6: shown in the folder tree for what they are, never as an
  empty folder or a file, and never entered, downloaded, uploaded into or deleted; syncing them
  is phase 4 ("OneDrive shared folders"). Their content lives in another drive and is not in this
  drive's delta, so a folder in their place would hold nothing and would later look as if
  everything in it had been deleted; and writing into someone else's folder needs its own design
  (their drive's delta, permissions that can be withdrawn). A local item with a shortcut's name
  is reported as a name the remote side holds, never merged into it. Packages (`package`, such as
  a OneNote notebook) are shown as one item and not synced, the same way.
- **Errors.** Any other Graph error is `Provider` with its status and code (`404` on delta means
  the drive is not there, on children that the folder is not), never an empty page. Throttling,
  retries, the four-request limit and the `401` refresh are the session's, as for every Graph
  call.
- **Checked live** (waiting for the test accounts, ROADMAP M2): that personal drives honour
  `$select` and `$top` in delta, accept `/drives/{id}` with the canonical (lowercase, padded) id,
  and write `parentReference.driveId` in a form the canonical comparison matches; that children
  and delta give the same item the same id byte for byte; that no `quickXorHash` is malformed;
  and the shapes of deleted items on both drive types. The fixtures change if Graph differs.
  Added 2026-12-22, each known only from the reports linked above: whether the Personal Vault is in
  children and not in delta, and with which facets; whether delta lists added shared folders, with
  and without the header; what an old or damaged delta link and next link are answered with;
  whether a sequence ever repeats itself; and whether a personal drive's root id changes
  ([#1890](https://github.com/OneDrive/onedrive-api-docs/issues/1890)). The last three cannot be
  provoked at will: the fake server covers them, and the live runs log them if they happen.
  And one that no report settles: **what delta lists when a folder is restored from the recycle
  bin**, on both drive types: the folder alone or everything in it, and whether an item deleted
  before the folder stays away. The state database takes either (§6, "What comes back"). To check
  with it: a folder this database never saw (deleted before the first enumeration, restored after)
  that is listed alone cannot be told from a new, empty one; if Graph does that, its
  `folder.childCount` has to be compared. And a file deleted at one poll, then its folder deleted
  and all of it restored before the next: whether that poll lists the file, since it stays deleted
  here if only the folder is listed (§6, "What comes back").
- **For uploads (M4), recorded 2026-12-22:** a report
  ([#1934](https://github.com/OneDrive/onedrive-api-docs/issues/1934), not checked by us) says that
  uploading a file named like `v1.0.0` by path to a personal drive answers `201` but creates
  `_api/v2.0.0`, with another name and parent. So an upload is recorded as done only when the
  returned item has the name and the parent that were asked for; anything else (`Misplaced`) is to
  be reported, the wrong item is left where it is, and the local file still counts as not uploaded.
  The live tests upload such names.

**One item by id** (`crates/onedrive`, `Graph::item`, decided 2026-12-22), for what delta merely left
out (§6, "Silence is not a deletion"). Contract:
[driveItem: get](https://learn.microsoft.com/graph/api/driveitem-get),
[Graph errors](https://learn.microsoft.com/graph/errors) and the
[OneDrive error codes](https://learn.microsoft.com/onedrive/developer/rest-api/concepts/errors), read
that day.
- **The request** is `GET /drives/{drive-id}/items/{item-id}` with delta's `$select`, not
  `/me/drive/…`, for the reason above ("Addresses"): after a user's OneDrive was replaced,
  `/me/drive` is another drive, in which every item of the old one is missing.
- **`Gone` is said on proof alone**, since a local copy goes to the trash because of it. Graph has one
  code, `itemNotFound` ("the resource could not be found"), for an item and for a drive that is
  not there. So proof is a `404` whose code is exactly `itemNotFound`, with no inner code that says
  anything else, **then** the drive's root read successfully and shown to be this drive's, **and
  then** the same `itemNotFound` for the item once more: a drive that was away for the first request
  alone looks like a missing item otherwise. When the last answer has the item, it is there. A
  `404` with another code, an empty, unreadable or oversized body, a `410` (documented only as
  "no longer available at the server"), `400`, `403`, throttling, being offline, and an answer
  about another item are errors, and delete nothing. The error pages say to rely on codes and
  never on messages, so the message is not looked at. The two further requests are made only for
  items that are missing.
- **An item that comes back with the `deleted` facet is `Gone` too** (`GoneProof::Deleted`): it is
  Graph's positive statement about this id, the one delta makes and the engine already acts on. As
  in delta only an object counts, and one said of another drive's item is `Unusable`. Graph
  documents deleted items here only with `includeDeletedItems=true`, which is not sent.
- **Not known until it is seen live:** what Graph answers for an item inside a locked Personal Vault,
  and for one whose permission was taken away. Were either an `itemNotFound` while the root can be
  read, `Gone` would be said of an item that exists. Until then the engine must not take the
  Vault's items for deleted.
- **Unusable items and shortcuts are there**, as in delta. Ids are matched without regard to letter
  case.

**Downloads** (`crates/onedrive`, `Graph::download` and `PartialFile`, decided 2026-12-22 with M3). Contract:
[download driveItem content](https://learn.microsoft.com/graph/api/driveitem-get-content), the
[driveItem](https://learn.microsoft.com/graph/api/resources/driveitem) and
[hashes](https://learn.microsoft.com/graph/api/resources/hashes) resources and the
[OneDrive error codes](https://learn.microsoft.com/onedrive/developer/rest-api/concepts/errors), read
that day.
- **Two forms of the answer.** `GET /drives/{drive-id}/items/{item-id}/content` with the access token
  answers `302` with a pre-authenticated address on another host, valid "for a limited time". That
  address is asked without `Authorization`; it is never logged, stored or part of an error. **From
  1 April 2027** work and school drives give no redirect: the content comes from Graph itself, in
  the one request with the same token
  ([Microsoft's announcement of 2026-10-08](https://devblogs.microsoft.com/microsoft365dev/pre-authenticated-tempauth-urls-are-retiring-move-to-microsoft-entra-id-tokens-before-april-1-2027/);
  a tenant can switch it on earlier). Both forms are taken, whichever comes, and a `200` or `206` from
  Graph goes through the same rules as the host's. The token goes to Graph alone, never to where a
  redirect points. `Range` goes to `/content` only once Graph has answered with content itself,
  since the page forbids it for redirects; so after a restart the first answer is dropped at its
  head and asked for again with the range.
- **The rule for the address:** absolute, `https` on port 443, a public DNS name (no IP address, no
  single label, no `localhost`, `.local`, `.internal`, `.home.arpa`, `.lan`, `.home`, `.corp`,
  `.test`), no user name, password or
  fragment, at most 16 KiB. **There is no list of allowed hosts:** Microsoft names none in the
  contract (its example is on `files.1drv.com`; `sharepoint.com` and
  `microsoftpersonalcontent.com` are in use too), so a list would stop every download the day a
  host is added, and would protect little: the address comes from Graph over TLS, which
  gives the hash as well, nothing secret of ours goes to the host, its certificate must be valid
  for its name, and the bytes are checked. The host's own redirects are not followed: an expired
  address may lead to a sign-in page.
- **Which version.** The caller names the version it wants (size, hash, tags from delta) and gets
  that one or an error. With a size and a hash the bytes prove themselves, and no further request
  is made. Without a hash the item is read before and after, and its `cTag` (else `eTag`) must stay
  the same. Two versions are the same content when their sizes agree and the first of hash, `cTag`
  and `eTag` that both have is equal.
- **Going on after a break** is a `Range` request to where the content comes from. Its answer is joined
  to what is there only when `Content-Range` begins at the byte asked for with the file's size as the total, and the host's `ETag` is not another one; without a
  hash to settle it at the end, only when both answers have the same strong `ETag`. In every other
  case (the page says a range may be ignored) the whole content is asked for, its start compared
  with what is written, and only the rest written. So no answer has to be trusted for a resume,
  and a server without ranges only costs time. A range nobody asked for is a failed try.
- **What is written belongs to a version.** `Partial` keeps the one it was fetched as; for another
  version its bytes are compared with the source before they count, and are `PartialUnusable` when
  they are not its start. It is used up once the download is done.
- **After a restart** the caller reads its temporary file back through the hasher. With a hash, the
  range follows and the end proves everything; without one, the file's bytes are always compared
  with the source first, since a power cut can leave zeros in a file of the right length.
- **The end.** Size and QuickXorHash must be Graph's. When there is no usable hash the answer says
  `SizeOnlyHashMissing` or `SizeOnlyHashMalformed`, never "checked". A wrong hash is `PartialUnusable`
  (start again, at most `MAX_RESTARTS` times) unless everything came in one unbroken answer with a
  length: a connection that broke once must not make a healthy file look refused. One unbroken
  answer is judged by the next rule.
- **Files served otherwise than described** (`Checked::AsServed`, decided 2026-12-22). For some files
  Graph serves other bytes than its size and hash say, always the same ones: protected files, some
  SharePoint and old `.doc` files, Live Photos (`.heic`, of which only the still picture is sent;
  [rclone's notes](https://rclone.org/onedrive/)). Refusing them would leave healthy files
  unavailable for ever. They are accepted only when **all** of this holds, otherwise `ContentDiffers`:
  - the bytes came in one unbroken `200` with a `Content-Length`, received in full, nothing joined;
  - a second full fetch from a fresh address, hashed and not written, has the same length and hash;
  - the item, read before and after that second fetch, is the version wanted, with the same `cTag`
    (which it must have), size and hash;
  - its `lastModifiedDateTime` is there and at least an hour before the `Date` header of Graph's
    answer that gave it. A content host behind Graph sends the version **before**, twice the same,
    while the item already describes the new one; an hour is our choice, Microsoft names no limit.
    This machine's clock is never used; without a readable `Date` nothing is accepted;
  - the hash is not that of the bytes the caller holds of another version (`RemoteFile::held`): that
    is the old version again;
  - it is not empty when Graph's size is not, and not `text/html` unless the item is HTML by its type
    or name: that is what a fault looks like.

  Such a file is **not** hash-checked, and nothing may say that it is: a server that damages it the
  same way twice would not be noticed, nor would a host more than an hour behind when the caller holds
  no earlier version. To be seen live: whether a client that sets a file's times can move
  `lastModifiedDateTime` into the past, which would defeat the hour. `ContentDiffers::try_later` is
  true when waiting may help (changed less than an hour ago, or not known; the held bytes sent
  again; a change seen in between), false when only a change of the item can. A size that differs is asked for once more before any of
  this. The ordinary Office files of SharePoint are mostly another matter: they are changed
  **after an upload**, and then size and hash describe what is served.
- **The engine's duties for `AsServed`:** keep Graph's description and the served size and hash apart
  in the base; compare the local file with the served hash, the remote item with the description;
  never upload because those two differ; make a local edit a conflict copy, since an upload would
  replace what we never saw; when a folder is excluded, do not count such a file as proven to be in
  the cloud; tell the user, and for `.heic` that only the still picture is sent. When a new version of a
  file is fetched, give the hash of the bytes held of the old one as `RemoteFile::held` (after
  `AsServed` the **served** hash); leave it out when the same version is fetched again. For
  `ContentDiffers`: leave what is there and never upload over it; with `try_later` try again in an
  hour, then ever more rarely, and report the file if it stays so; without, report it and try again
  when the item changes.
- **Errors.** `400`, `401`, `403`, `404`, `410` and redirects from the host mean an expired address
  (the status is not documented): a fresh one is asked for, twice in a row at most. `429`, `503`
  and `509` wait as Graph's do and hold back the account's other requests; `408`, `500`, `502`,
  `504`, broken, short and silent answers (60 seconds without a byte; a whole transfer has no
  limit, from Graph neither) back off, never without a pause. Four tries in a row without a new byte end the call, and the partial is kept.
  Another length than the file's is refused before a byte is written, tried once more with a fresh
  address, then judged as above. `malwareDetected`, an item that is not a file, and a `403` of
  Graph's are `Refused`. A `404` for the content is `Gone` only with the proof above.
- **Limits.** Four transfers per account, counted apart from the four Graph requests, so long
  transfers cannot hold up delta; the limit is the session's, whoever starts them. Memory does not
  depend on the file's size. Less than 180 KiB in three minutes (writing, waits asked for, and waiting
  for a request slot or a new token not counted) ends the call as `Interrupted`, the partial kept: a host that sends a byte now and then
  is never silent and never done.
- **The caller's side.** `PartialFile` takes a plain `std::fs::File` and does it: reads it back after a
  restart, empties it and moves to its start when it cannot go on, and compares its length with
  `Downloaded::size`. Syncing and renaming stay the caller's. One version is started again at most
  three times (`MAX_RESTARTS`, for the engine to count); then the file is reported.
- **Checked live** (waiting for the test accounts): that our hash is Graph's for real files, the
  hosts on both drive types against the rule, which form each drive type answers with, which files
  are `AsServed`, ranges and whether `ETag` is strong, whether delta
  and the item have the same tags, and what a missing item and a missing drive are answered with
  (`live_downloads_match_graphs_hash_and_resume`, `live_one_item_is_there_or_gone`). Not covered by
  a live test: the status of an expired address and the answer for malware.

**Writing to the drive** (`crates/onedrive`, `Graph::{create_folder, relocate, set_modified, recycle,
start_upload, continue_upload, cancel_upload, upload_small}`, decided 2026-12-22 for M4). Contract,
read that day: driveItem
[createUploadSession](https://learn.microsoft.com/graph/api/driveitem-createuploadsession),
[put content](https://learn.microsoft.com/graph/api/driveitem-put-content),
[create folder](https://learn.microsoft.com/graph/api/driveitem-post-children),
[update](https://learn.microsoft.com/graph/api/driveitem-update),
[move](https://learn.microsoft.com/graph/api/driveitem-move),
[delete](https://learn.microsoft.com/graph/api/driveitem-delete) and the
[OneDrive error codes](https://learn.microsoft.com/onedrive/developer/rest-api/concepts/errors).
- **No blind write.** What is new is sent with `conflictBehavior=fail` (the default for a `PUT` is
  `replace`, so it is always said); what exists is changed only with `If-Match`: the `cTag` for
  content, when we know it, because public reports show the `eTag` moving by itself shortly after an
  upload ([#800](https://github.com/OneDrive/onedrive-api-docs/issues/800)); the `eTag` for a name, a
  place, a time and a delete. A weak tag (`W/"…"`) counts as none: it never matches in `If-Match`
  (RFC 9110 §13.1.1). When a session is refused although the item still has the content we knew
  (size and QuickXorHash), it is asked for once more with the `eTag` just read.
- **Every non-empty file goes through an upload session**, small ones too. Graph documents
  `If-Match`, the conflict behaviour and the file's time for the session, and documents neither of
  the first two for `PUT …/content`. `upload_small` (`PUT`, up to Graph's 250 MB) is for empty files,
  which no session takes, and for a session whose address cannot be used. It sends both conditions
  anyway, reads the file while it sends it, and holds back the last 64 KiB until the connection took
  everything before them, the content's hash is right and the drive has been looked at again;
  otherwise it breaks the request off, and a request without its promised length makes no file.
  **Its window is larger than a session's** (2026-12-22): "took" means the HTTP library and the
  kernel's socket buffer, not the server. What waits there (some 400 KiB in the library over
  HTTP/1.1, 1 MiB over HTTP/2; up to the third value of `net.ipv4.tcp_wmem`, usually 4 MiB, in the
  socket) goes out after the look, before the last bytes: moments on a fast connection, a minute or
  more on a very slow one. The pieces of the last 2 MiB are 64 KiB each, so that no large one adds
  to it. A change made elsewhere in that time could be replaced if the service does not honour
  `If-Match` here, which the live tests ask; the replaced version stays in the version history.
- **Parts** are 10 MiB (32 × 320 KiB; Graph allows less than 60 MiB): what is held in memory and
  what a broken connection sends again; half as large after a part timed out, down to 320 KiB,
  within one call of `continue_upload` only: the next call begins with 10 MiB again. Where a
  restarted upload goes on is the server's to say (`nextExpectedRanges`). An account sends at most
  four parts at a time, apart from its four slots for other Graph requests. Every answer with a new
  `expirationDateTime` moves the record's `expires`, so a long upload keeps its live session.
- **The request that makes the file goes out right after a look at the drive.** For new content the
  item is read once more, because Graph does not say that `If-Match` is checked again at the end.
  The place in the queue is taken before that look; nothing waits or repeats after it, and a `429` or
  `503` means looking again (corrected 2026-12-22 after review: it could be 20 minutes old). It is a
  last part of 320 KiB at most, and on work and school drives (`deferCommit`) an empty `POST` after
  it. **What remains:** a change made elsewhere during that one short request could be replaced;
  OneDrive then keeps it in the file's version history.
- **`deferCommit` on personal drives is not used** (2026-12-22). Graph's page says the empty `POST` is
  "currently only supported on OneDrive for Business and SharePoint", and for personal drives points
  to a `PUT` with `@microsoft.graph.sourceUrl` (its example 7, "handle upload errors"). The strongest
  reason against it is its address: the **parent's path** with the file's name in the body, and no
  form by the item's id, so after a rename elsewhere the content could go to another file. The page
  also does not say whether `If-Match` is compared with the parent or with the file. Compared with the
  parent, the file's tag would most likely not match, and the commit would fail safely; but the call
  needs `conflictBehavior=replace`, so we want to have seen it. The live test
  `live_a_deferred_session_makes_no_file_before_its_commit` asks the service; until then personal
  drives keep the short last part. A new file needs neither: the page documents that a name taken
  meanwhile stops the last part.
- **One session, one content** (2026-12-22, after review). The address is stored with an
  `UploadRecord`: drive, target, size and hash, the hash of the beginning the server has, and the hash
  up to the end of the part on its way, stored before that part goes out. A session goes on only when
  the server stands at one of those two places and the local file has that beginning; otherwise it is
  ended and the upload starts again (`StartAgain`). The same end comes when a part is answered `416`
  (the server holds what this run did not send), and when the file changed between two tries to send
  the same part, since the first one may still arrive. The session object is changed by the call and
  cannot be copied, so no old state of it is used twice. Within a run the hash is of the bytes that were
  sent, not of what the file holds by then. So neither a file saved during its upload
  (`LocalChanged`) nor another file can become a mix.
- **Ends that are not the end.** `Locked` and `QuotaFull` keep the session (`UploadEnd::Later`: keep the
  address, continue later). When every byte was sent and the server then fails or wants nothing more,
  the drive is asked four times with back-off before the session is given up.
- **Lost answers.** A write is never sent again by itself after its answer was lost: the drive is
  asked what it shows. Nothing is marked on the server; each operation is recognised by its own
  condition: the same call with the same parameters does the work, finds it done (`AlreadyThere`,
  `AlreadyGone`), or finds something else and refuses. So the engine records the operation before it
  sends it (place and name or id, the known version, size and hash) and after a crash makes the same
  call again. A file that somebody else gave the same name and the same content counts as ours, which
  loses nothing.
- **Answers are checked:** id, folder, name, and size and hash. `Misplaced` is an item that is not what
  was asked for (the `v1.0.0` report above); it is left alone and is not recorded as uploaded.
- **`Altered` is a finished upload** (corrected 2026-12-22 after review; SharePoint writes into Office
  files, [#935](https://github.com/OneDrive/onedrive-api-docs/issues/935)). The engine records it as
  synced: **the returned item is the remote side of the base, the file that was sent (its size and
  hash) is the local side**, and nothing is transferred until one side differs from what is recorded
  for it. The base therefore holds two contents for such a file. Treated as a failure it would end in
  a new conflict copy with every cycle. It is said only of the version the upload itself made: from
  the server's own answer, or from the item read again while it still has a tag of that answer. Other
  content found by reading again is somebody's later edit, and is `Changed` or `NameTaken`. Where no
  answer has a hash the sizes have to do, but never for an item that no longer has a tag the answer
  gave: that is not known to be ours.
- **A rename, a move or a time says nothing about content.** `Relocated::Done` and `AlreadyThere` mean
  that the item holds the known version's content. `OtherContent` means that this is not known:
  record the name and folder, never the content; it is a change made in the drive.
- **Moving onto a taken name:** Graph documents the refusal for new items, not for `PATCH`, so the
  destination is looked up first, and again after every wait: like the last part, the `PATCH` has its
  turn (two at a time for an account, apart from the other slots) since before the looks, and is
  never repeated without them. The live test `live_a_rename_onto_a_taken_name_is_refused_by_the_service`
  asks the service.
- **Deleting is `DELETE` with `If-Match`**, which Graph documents as moving to the recycle bin; the
  crate has no call for `permanentDelete`. Recycling a folder takes everything in it, and a
  folder's tags are not known to change with all of that, so the engine looks at the folder's content
  first (§6). Gone is said on `Graph::item`'s proof alone. `ParentGone` deletes
  nothing: a root whose id changed gives it too, so the engine reads the drive's changes first.
- **The upload address is a right to write without signing in** (`UploadUrl`). It is sent no access
  token (Graph's page: it may cause a `401`; the one exception is below), never logged, and no error holds it or its host's text. It is stored only in the
  state database (0600, `secure_delete`), with its upload, before the first part is sent; it is
  deleted when the upload ends in any way or the expiry Graph gave has passed. Each use checks it:
  `https`, no port, no user name, and a host under `1drv.com`, `onedrive.com`,
  `microsoftpersonalcontent.com` or `sharepoint.com`. A list, unlike for downloads, because the
  user's files go there; an unknown host gets nothing (`NoSession`), and small files still
  go through Graph.
- **A token for SharePoint's upload addresses** (2026-12-22, waiting for live tests;
  `src/sharepoint.rs`). Microsoft
  [announced on 2026-10-08](https://devblogs.microsoft.com/microsoft365dev/pre-authenticated-tempauth-urls-are-retiring-move-to-microsoft-entra-id-tokens-before-april-1-2027/)
  that from 1 April 2027 SharePoint's addresses carry no `tempauth`, and every part then needs an Entra
  token whose audience is the address's host. An administrator can switch the old way off
  [today](https://learn.microsoft.com/powershell/module/microsoft.online.sharepoint.powershell/set-spotenantpreauthsettings).
  - **When:** only for an address without `tempauth`, or one that answered `401`. An address that opens by
    itself still gets no token, so nothing changes where uploads work today.
  - **Where to:** `https`, no port, exactly one label under `sharepoint.com`, and neither the drive nor
    the account a personal one. The token is asked for that host by name and kept under it, so
    another host never gets it; redirects are not followed. Not the national clouds: we do not sign in
    to them.
  - **How:** the account's refresh token, asked for `https://{host}/MyFiles.Write`.
    [Microsoft's page](https://learn.microsoft.com/entra/identity-platform/refresh-tokens) says one is
    not tied to a resource. The answer takes the same path as any refresh: under the same lock, the ID
    token must name the account, and a rotated refresh token is handed over before it is used. The
    access token is in memory only, renewed before it expires and once after a `401`, and gone when
    the session stops. The request that makes the file gets its token before the look at the drive; after
    a `401` it looks again.
  - **Refused:** `Error::UploadPermission` says what is in the way: not agreed to, an administrator's
    approval, not in the app registration, or blocked by the organisation. It never ends the sign-in; an
    answer that could mean the whole sign-in ended (`invalid_grant`) is settled by a refresh for Graph. It is
    remembered for an hour or until `refresh_now`. Files up to 250 MB still go through Graph in one
    request (`NoSession`); a larger one returns the error, unless its address had a `tempauth` that only
    aged: a new session opens again (`NoSession`). Which refusal Microsoft gives for a permission that is
    not registered is not documented; it may be the one for "not agreed to".
  - The sign-in does not ask for the permission yet (ROADMAP, M4).
- **Names** (`check_name`, `path_fits`): what OneDrive refuses and Linux allows, from Microsoft's
  [restrictions page](https://support.microsoft.com/office/restrictions-and-limitations-in-onedrive-and-sharepoint-64883a5d-228e-48f5-b3d2-eb39e07630fa),
  each with a reason to show; refused before anything is sent. The 400 characters
  for a whole path are from the
  [SharePoint limits](https://learn.microsoft.com/office365/servicedescriptions/sharepoint-online-service-description/sharepoint-online-limits).
  `forms` is refused at the root of a library, that is directly in a work or school drive's root
  (`check_name_at_library_root`): the caller knows where the root is. The service's own refusal is typed too.
- **Times:** only `lastModifiedDateTime` is sent; Linux's birth time is not the document's.
- **Checked live** (`crates/onedrive/tests/live/writing.rs`, waiting for the test accounts): that both
  tags are accepted by each call; that `PUT …/content` honours the two conditions Graph does not
  document; whether making a session moves the tags and whether its end checks `If-Match`; what commits a
  deferred session; whether a `PATCH` onto a taken name is refused; names like
  `v1.0.0`; that our hash is the service's.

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
  - **XFS and F2FS** put the device number in `f_fsid` (found and checked on 2026-12-22: `fd10`
    became `fd70` when the disk came back as another device), so there it can change with a restart.
    Nothing on another file system is ever entered, so the id only matters for the root itself: on
    those two its marker (below) stands in for it, and every identity carries the id recorded when
    the root was bound;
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
- **Safety limits:** if a cycle, with what was deleted in the 24 hours before it, would delete more
  than a threshold (a share of the files in the sync root, 30 % by default, or a fixed count, 500), it
  stops and asks the user. The user may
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

### The plan

`crates/sync` (`my-drive-sync`, decided and built 2026-12-22) is the planner: pure code without I/O
that takes the three trees and gives a plan. The executor is M3's and M4's. The case table
(`crates/sync/tests/cases.txt`) has the plan for every pair of changes; these are the rules behind it.

- **What is one item.** On the drive the id decides. Here a file's **place** comes before its identity,
  so an editor that saves by renaming and keeps the old file as a backup has edited the file; a
  folder's **identity** comes before its place. What is left on both sides at one place becomes one
  item, by content for files. Without birth times nothing is taken for a move.
- **A change wins over a deletion:** an edit, a rename or a move brings the item back on the other
  side, also a move of the folder it is in. Name and folder are two changes: each comes from the side
  that made it, from the drive when both did. Two folders moved into each other follow the drive.
- **A folder goes only when everything in it goes.** The plan lists what it expects inside. A file last
  synced in it that lives elsewhere now is moved out first; one that is held back or not answered for
  keeps the folder. So does what does not sync (a link, a skipped file, a package on the drive): the
  folder then stays here and is reported, or comes back here when it was deleted here.
- **Only proof deletes.** On the drive: this very item listed as deleted, or a `404` when asked by id;
  for one that is merely not listed the plan asks. Here: absent from a scan in which **every** folder was
  read completely, since what is missing in one folder may have been moved to one that was not
  read. A folder on the root's own file system that is too deep to be read therefore holds back every
  deletion. A link, another disk or a skipped item in its place is no deletion either: the base forgets
  the item. Whatever cannot be told (two items synced with one file, or without birth times a
  file whose number is elsewhere while the drive has not answered) is forgotten, not deleted. Of
  hard links whose names are gone, each item takes a name nobody has, and only what is left over was
  deleted.
- **The limits count deleted files,** not moves and not folders, on each side by itself:
  - what this plan deletes, and what it would once the drive or a hash answers. Those are asked about
    first, so a mass deletion cannot pass bit by bit;
  - what my-drive deleted there in the **last 24 hours** (`Lately`, from the state database). A folder
    emptied slowly, or a feed that tells it in pages, comes as many small plans, each below the limit.
    A day holds the whole of such an event, a night and its morning too; a longer one would add up
    ordinary tidying until it stops people.
    The share is taken of the files there were before those deletions. The user's answer to a stop
    begins the count anew;
  - copies that leave because somebody moved them on the drive into a folder that is not synced here.
    A folder the **user** excluded does not count: that was the choice itself.

  A stop withholds the **whole** plan. A drive folder with nothing in it stops the plan whatever was
  approved, and only "bring back" is offered.
- **Excluded folders** give up only what is in them **here**. A file or folder the user moved out of one
  is moved out on the drive too, with its edits (in download-only it stays and is reported), and one
  that was moved out on the drive is followed here.
- **Content.** A missing hash is unknown: both versions are fetched and compared, and only a
  difference makes a conflict copy. A file that is unreadable or being written waits. Files the drive
  serves otherwise than it describes (§5, `AsServed`) have two hashes in the base; the local file is
  compared with the one served, the remote item with the one described. An edit of such a file here
  becomes a conflict copy, and excluding its folder leaves it here. A file SharePoint changed after
  we sent it is a remote change: one download, then rest. After a resync that uploads differences it is
  a conflict copy, because then nothing tells which side is older.
- **Names.** When two items want one name, the drive's keeps it and the other gets the conflict name,
  then ", 2" and so on. When a side cannot hold a name, or could not tell it from another's (case),
  the item stays where it is on both sides and is reported; its content still syncs. A name held by
  an item that may be gone or not is asked about, and by one that is held back it is reported. A
  conflict name fits the path limit, and an item that has one for the wanted name keeps it: a new one
  with every plan would never end. A swap goes through a name of ours, "(moving 1)", written into the
  base before it is given.
- **Order.** Steps that do not wait for each other (`Step::after`) may run in any order. A folder moves
  only after the steps whose paths go through it. A place is recorded only after its folder's, and
  only after the item that had it was forgotten, so at every moment the base is a tree with one item at
  a place. What one side could not follow is moved on neither.
- **Download-only** (M3) uses the same rules without any step on the drive. What was moved here keeps
  its place when the drive's name for it is taken here, and what is in the way is reported.
- **A plan is never resumed.** After a crash, or a step that found something else, the next plan is made
  from what is there. What was done but not recorded looks as if both sides had made the same change,
  which only needs recording. Five things are therefore written **before** a step acts:
  - for a conflict, that the base forgets the item: both versions count as new, and both stay;
  - for an upload over an item, and for a download when the synced file is still here under another
    name, which file the item is now (`Adopt`). It never forgets the item: a step that then fails
    leaves everything as it was. An upload also gives up the old content's hash, for once it has begun,
    whoever puts the old content back made a new version;
  - a name of ours;
  - the mark that my-drive itself is deleting an item on one side. Without it, a file brought back after
    such a crash would be deleted a second time. A step that did nothing takes it back;
  - a temporary file.

  When the database cannot be written the plan ends.
- **Checks belong to the step** (`Step::checks`), and the executor makes them right before it acts.
- **Tests:** a simulation with a small disk and drive (a feed that leaves things out, moves during a
  listing, new ids, a lost database, disks without birth times, hard links, unreadable and too deep
  folders, refused steps, crashes at every point of a step) runs the steps in any order they allow. It
  checks after each that no content is lost, that nothing is deleted that the other side still has and
  that the base is a tree, counts the deletions for itself, and sees at the end that both sides agree
  or that every difference was reported. Faults planted on purpose show that it notices them. It runs as a property test and as a fuzz target.
- **Measured** (2026-12-22, release build, 500,000 items, a busy desktop): a plan takes 0.7 to 1.9 s and
  60 to 230 MiB besides the trees; the trees themselves take 380 to 680 MiB. They are only held while
  planning, but that is too much for a small machine: ROADMAP, M4.

### The engine

`crates/engine` (`my-drive-engine`, begun 2026-12-22 with M3) joins the pieces and syncs one folder. It
knows no Qt and no D-Bus; the daemon hosts it through `crates/core`.

- **One thread for each root, and only that thread** touches the user's files and the base, so the order
  of writes below is the order of the code and a root has one cycle at a time. Requests to the drive
  run on the daemon's runtime and report back by message. Every wait of the thread is a wait for a
  message, and every request is given up when it should stop; a scan and a hash look for that between
  two items. After a stop everything it owned is back or recorded. Of a plan's steps only downloads (four)
  and questions to the drive run beside each other; what changes the folder is done one after the other.
- **The cycle:** the tree is settled (else wait for the feed) → open the root → finish what a crash
  left → answer the drive's open questions → scan → plan → answer the plan's questions and plan again
  → stops are shown → steps → close the root. A cycle that did something is followed by another, until
  one plans nothing. One that only found checks failing waits 1 s, then twice as long, at most a
  minute. The next comes with new changes of the feed, a report of the watcher, a request, or an hour
  later. Every cycle scans the whole folder: for M3, where nothing here is urgent, that is enough.
- **The change feed stays the core's.** Both use the one `Store`; the feed waits while the engine asks
  the drive about items (`Database::feed_turn`), or its answers would be out of date.

**The order of writes.** Each line is on the disk before the next begins. A crash after any of them
leaves the old or the new state. The journal is a small SQLite file of the engine's own, one for each
root, beside the account's database; one that cannot be read is set aside, which costs a download:

| # | Written | A crash after it |
| --- | --- | --- |
| 1 | the marker's round, then the database's (once, before a cycle's first change) | the root is unfinished: what the next whole scan does not find is forgotten by the base, so it comes again and is not taken for deleted; then the round ends |
| 2 | journal: a temporary name, its folder, what it is for | nothing there, or an empty file, which is removed |
| 3 | the empty file, then its identity in the journal | the download goes on from what is there |
| 4 | the content, read back and compared; journal: size, time, hash and the base item to come | the finished file is checked again and used, not fetched again |
| 5 | the base forgets the item, or gets which file it is now (`Adopt`), where the plan says so | both versions count as new, or the file at the place is the item: nothing is taken for an older version of the other |
| 6 | the rename, or the exchange | `SyncRoot::recover` says which; the base item of 4 is recorded |
| 7 | the replaced file to the trash, or beside the new one | as after 6, or done |
| 8 | the base item | the journal's line is only closed |
| 9 | the journal's line goes | done |
| 10 | the marker's round, then the database's | as 1 |

A folder is made and then recorded, a move is done and then recorded, and a removal is marked, done and
recorded; cut short in between, the next plan finds both sides agreeing (or the mark) and records it.
A removal is counted in the transaction that records it (`Store::recent_deletions`) when the plan says
so, also when a crash came in between; every answer to a stop begins the count anew. A place that would
make the base's folders a loop is not recorded, and the item is forgotten: the next plan finds it again.
An interim name and its mark are in the base before the move. When the database or the journal cannot
be written the cycle ends at once.

**While my-drive only downloads (M3)** nothing on the drive is ever changed, and what was done here
stays:

| Here | On the drive | What happens |
| --- | --- | --- |
| new | – | stays, not uploaded |
| edited | as synced | stays as it is |
| edited | edited | both kept: the drive's version gets the name, yours the conflict name |
| edited | deleted | stays, no longer synced |
| as synced | edited | replaced; the old version is in the trash |
| as synced | deleted | to the trash, within the safety limits |
| deleted | as synced | stays deleted here |
| deleted | edited | comes back: the change is newer than what was deleted |
| renamed or moved | edited | the new content comes to where the file is now |
| renamed or moved | renamed or moved | follows the drive |
| renamed or moved | deleted | stays, no longer synced |

Deletions made here in M3 are in the base as such. **M4 must not take them for new ones:** a base made
while only downloading is merged afresh when two-way sync begins.

**Checks.** `LocalAsScanned`, `LocalFree` and `LocalHoldsOnly` are made by the calls of `crates/local`,
with the state the scan saw or an earlier step left. `RemoteAsSeen` for a file's content is the
download's own proof; for names and folders it is what the feed last told, read right before: these steps
change only this computer, so a newer name costs one more move and never a file. `RemoteGone` is a
request to the drive, right before the trash. A step whose kind of check the engine does not know is not
done.

**What waits and what fails.** Offline, throttled and Microsoft's errors end the cycle, keep what was
downloaded, and wait: the time asked for, else 5 s doubling to 5 minutes. A full disk ends it and is looked
at again each minute. A file in use, or one that OneDrive is not ready to give (`try_later`: an hour,
doubling to a day), waits alone. When the drive no longer has a version its feed listed, the feed is asked
for and has 5 minutes to tell; asked for in vain again, the file is reported and waits like one that failed.
A file refused, or started again `MAX_RESTARTS` times, is reported and not asked for again before it changes
there. Without a usable trash the steps that need one wait, and the others go on.

**A stop keeps its number** while everything it shows would still be deleted; what comes later is
not in it. An answer names that number, holds for the files it shows, and is kept until a plan is
empty. It is not stored: after a restart the user is asked again about what is left.

**Kept over restarts,** beside the database: the journal of temporary files, and the issues with the
time each began and is tried again.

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

### The user's files

`crates/local` (`my-drive-local`, built with M3, decided 2026-12-22) is the only code that touches
them. Every operation is told what it expects, does nothing when the disk shows something else
(`Changed`: look and plan again), and only ever deletes our own temporary files and trash records.

- **The root is known by its identity, its disk and a marker.** Binding a folder writes
  `.my-drive-root` in it, a small text file with a random 128-bit number and a round, which the
  state database keeps too. Without it a folder that was emptied looks like one whose files were all
  deleted. `SyncRoot::open` tells `Missing`, `Replaced` (the empty folder a disk is mounted on, a
  restored copy, another disk's UUID), `Unmarked` (emptied), `OtherMarker`, `Older`, `Newer` and
  `OthersWrite` apart, and in none of them is anything deleted. The marker is written whole under
  another name and renamed, so it is never half there and never overwrites a file, not even one of
  the user's hard-linked to its name; one that is not ours stays. Binding also tries
  `RENAME_NOREPLACE` and `RENAME_EXCHANGE` on two empty files of ours. An open root keeps its disk
  from being unmounted, so the engine opens it for a cycle and closes it after.
- **A copy of the disk is not the root.** On XFS and F2FS nothing in `f_fsid` tells a copy from the
  original, and its inodes and birth times are equal. So the record holds the file system's UUID
  (`FS_IOC_GETFSUUID`, Linux 6.9; `XFS_IOC_FSGEOMETRY` on XFS before), and a clone, which has the
  same UUID, is told by the round: `begin_cycle` raises it in the marker, then the database stores
  it, before the first change of each cycle, and `end_cycle` again after the base's last one. A
  folder that is behind the database is an older copy, one more than a round ahead means the
  database is one; both need a fresh base. One round ahead is a crash between the two writes. A
  round is odd while a cycle is under way. A root found so (`is_unfinished`) may be a clone made in
  the middle of the cycle that crashed, with the same round and without what was synced after it: in
  its whole next cycle nothing counts as absent, and what is missing is brought back. The price is
  that a file the user deleted between the crash and that cycle comes back once. A copied folder
  has the original's marker, which the database refuses; when the user wants it all the same,
  `bind_copy` gives it a marker of its own, unless it is the original itself. A Btrfs snapshot is a
  copy too: its file system id is another. A marker whose round my-drive cannot have reached (2^48)
  is replaced when the folder is bound.
- **Which file systems:** ext2 to ext4, Btrfs, XFS, F2FS, bcachefs and ZFS. Any other is refused, an
  unknown one too: network, FUSE and system ones as "network or virtual", tmpfs as a temporary
  folder, FAT, exFAT, NTFS, OverlayFS and eCryptfs as unsuitable.
- **Checking a folder** compares places by device and inode as well as by path, so a link or a bind
  mount to `~/.config` is `~/.config`. The default XDG folders count beside those the environment
  names. What a hidden name in home, or any name in a folder of settings, leads to is refused like
  the name itself, with all above and below it: `~/.mozilla` may be a link to another disk,
  `~/.bashrc` one into a folder of dotfiles (a link to home or above it says nothing and is passed
  over). The root itself may not be writable for others, checked again each time it is opened, since
  what they put there would go into the account; a folder above it neither. A group's permission is
  accepted only when nobody else is in that group (most distributions give each user a group of
  their own; `root`'s counts as private while only system accounts are in it); access lists are
  read. Where the lists of users cannot be read no group counts as private, and in a Flatpak, whose
  lists are its own, only one with the user's number. In a sandbox that maps only the user, `root`
  and other users look the same, so a folder above the root that belongs to either is taken for
  `root`'s there; its permissions still count. The check token holds the names still to be created,
  all of them made 0700.
- **Never outside:** `openat2` with `RESOLVE_BENEATH`, `NO_SYMLINKS`, `NO_MAGICLINKS` and `NO_XDEV`;
  otherwise the path is walked name by name with `O_NOFOLLOW`, which gives the same guarantee. The
  second way is not only for old kernels: systemd's `RestrictSUIDSGID=`, which our unit sets, blocks
  `openat2`, because a filter cannot read its arguments. The tests run both.
- **Another file system or Btrfs subvolume below the root** is reported and not entered: a snapshot
  folder must not be uploaded, and nothing can be renamed across.
- **A scan never says "absent".** It tells what is there and how well each folder was read:
  `Complete`, `Changed` (its times moved while it was read, so names may be missing) or
  `Unreadable`. Even when all are complete, an item moved from a folder not read yet into one read
  already was told nowhere. So every folder is looked at once more after the last was read: when
  none changed, there was a moment at which the disk was as it was told. In a tree somebody works in
  that would hardly ever be so; `scan_again` reads only the folders that changed once more, up to
  ten times, looks at those first afterwards, and tells what replaces what was told. Memory is
  bounded but for a small record for each folder and 8 bytes for each item: one buffer, one open
  folder, and about 8,192 names of subfolders in all; a folder with more is read again for the rest.
  File times can be equal for two changes within one tick of the kernel's clock (10 ms), so a folder
  or file changed less than 20 ms ago is read after that time has passed.
- **Only `SyncRoot::absent` concludes that something is gone**, and a deletion at the provider
  requires the `Absent` it gives. It takes what the base has and a scan did not tell at its path,
  each with path and identity, and wants: a scan of the whole root, in which nothing changed
  meanwhile and everything was read; the root there before and after, and its last cycle finished;
  the same item told nowhere else, or it was moved (other hard links that are still in their places
  are counted by the caller); and the system's own answer at the path, which also covers a damaged
  ext4 folder whose names are left out without an error. Nothing may be there, or certainly another
  file or folder, which `Absent::instead` tells. That is not always a deletion: a file in a file's
  place is how most editors save, and only the plan says what it means. An identity that is not
  clear, a link or a special file proves nothing. `still_absent` asks once more right before the
  deletion, and says no when something else is there than before.
- **Only what my-drive read or wrote goes into the base.** A state a scan gave may hold an edit
  nobody has read; stored as synced, it would never be uploaded. So the base takes a `Synced`, which
  only `crates/local` makes: from a file read from beginning to end while it stayed the same (for a
  file edited here it is stored only after the provider has confirmed the upload), or
  from a download as it was sealed (its size and time after its content was checked), never as it is
  found after it got its name. A file edited in between is then different from its base, and the
  next scan finds the edit. `accept` in `trash_folder` runs twice over everything.
- **A download** is written as `.my-drive-tmp-<32 hex digits>` beside its file, 0600 until it is
  placed, so a private file's new content is never open to others. It is read back and compared with
  the announced hash, gets its time, is synced and sealed; the sealed record goes into the database,
  then it is renamed and its folder synced. A new file gets the permissions a nameless file
  (`O_TMPFILE`) gets in that folder, which includes the umask and default access lists. A
  replacement keeps the old file's permissions, group, access list and `user.` attributes (tags);
  when the group or list cannot be kept, only the user keeps permissions, since whom the group kept
  out would count as others. A download leaves a hundredth of the disk free, at most 1 GiB; when it
  cannot (`NoSpace`), syncing pauses and says so.
- **The replaced file goes to the trash.** After the exchange it is under the temporary name, and it
  is the user's, not ours: unchanged, it goes to the trash as an item deleted from its old path;
  changed in the last moment, open in a program, or when the trash does not take it, it becomes a
  copy beside the new file; `trash_displaced` refuses what is not certainly as expected. It is not
  simply deleted, because a program may still write to it, and that must land somewhere. The cost is
  a trash that grows with each change made elsewhere; `Trashed::bytes` lets the window show how much
  my-drive put there. The exchange is never undone (it was at first: undone, then a crash, then the
  clean-up of temporary files deleted an edit): a file that was ever under a user's name is never
  unlinked, and a sealed temporary file only while its size and time are the sealed ones.
- **A file a program has open for writing is left for the next cycle** (`InUse`), or what the
  program saves next would land in the trash unnoticed. A read lease (`F_SETLEASE`) tells, and keeps
  new writers waiting during the exchange or the move; one that waited has the old file, which then
  becomes the conflict copy. The lease's signal is set to `SIGURG`, which is ignored; the usual
  `SIGIO` would end the daemon. Where no lease can be had (a file of another user, one that cannot
  be read) a program that has the file open is not noticed, and what it saves late is in the trash.
  Leases and UUIDs have no safe interface in any crate: `src/sys.rs` is the only unsafe code, and
  the crate denies it elsewhere.
- **After a crash,** the recorded name, identity and seal of the temporary file say which state it
  is in (`SyncRoot::recover`): not placed, exchanged, placed, or placed and then edited. `NotFound`
  proves nothing: the user may have renamed the folder, with the old file in it under the temporary
  name. The record stays open; when a scan meets the name anywhere, `found_temp` continues from
  there, and only a scan of the whole root that does not meet it closes the record
  (`Scanned::closes`). A temporary file whose identity was not recorded yet is still empty, and only
  an empty one is removed. One that holds something and has no record may be a user's file: it is
  reported.
- **Trash:** the item's record is written and synced first, then one rename that replaces nothing.
  Afterwards the item is compared again, and put back when it was changed in between. A folder goes
  as one item, after everything in it was accepted, and is read once more in the trash. Nothing is
  copied to another disk's trash, since that would mean deleting the original. A shared `.Trash` is
  used only when it is `root`'s or the user's; in a sandbox, where `root` shows as nobody, only the
  user's, and otherwise `.Trash-<uid>`. A Btrfs subvolume that
  is not mounted by itself has no trash it can use, so nothing in a root there can be removed.
- **Names:** Linux keeps names apart that a provider may take for one (upper and lower case, composed
  and decomposed letters); `Name::clash_key` finds them and the engine reports them, neither is
  renamed. Names are never normalised. At the top of a root `.Trash`, `.Trash-<number>` and
  `lost+found` belong to the system. A path with its root is at most 4,095 bytes. A name may hold
  characters that turn the direction of the text; it is kept, and making them visible is the job of
  the window and the CLI.
- **Hard links:** each name is its own file. Replacing one leaves the others with the old content.
  **Sparse files** are read as the zeros they show and come back without holes. **Links, sockets,
  FIFOs and devices** are reported, never opened.
- **F2FS gives birth times only when it was made with `inode_crtime`** (seen without on 2026-12-22):
  there the rule for file systems without them holds (above, "Identity").
- **Memory maps:** the first write to a page through a map moves the file's time, every later one
  nothing at all until the page was written to the disk, and writing it back moves nothing either. A
  later scan therefore would not see such an edit. So a file is written to the disk (`fsync`) before
  its state is taken and its content read: from then on the next write to any page shows. It cannot
  work on tmpfs, where no root is.
- **Tests:** another program's edit, a crash and a failure at every single step of replacing,
  placing, renaming and trashing, an edit between a crash and the next start, and a change at every
  step of a scan, judged over all folders; a writer killed at random moments; memory maps; a scan
  against a plain walk (property test). The same tests run on ext4, XFS, Btrfs, F2FS and tmpfs in
  `tools/local-tests/run.sh`, a virtual machine that needs no root and adds a full disk, disks
  mounted inside a root, a disk that comes back as another device or as a copy, a damaged ext4
  folder, and power cuts: the machine is killed while it writes, and after the next start the file
  is whole and no version that was there is lost.

### Watching the local side

`crates/watch` (`my-drive-watch`, decided and built 2026-12-22) watches; it depends on no other
crate of ours. It only says **where to look again**, never what happened: a report too many costs
a look, and whatever it is not sure of becomes a wider place, up to "scan everything".

- **inotify directly, through `rustix`**, not the `notify` crate: watching through descriptors,
  recognising a moved folder by its watch, and falling back on a limit all need the watch numbers
  that `notify` hides, and it adds watches by path, following what is there. No new dependency.
- **Watch, then list, the same open folder** (through `/proc/self/fd`), so nothing created in
  between is missed. Folders are opened below the root with `openat2` (`BENEATH`, `NO_SYMLINKS`,
  `NO_XDEV`): links, loops and other mounts are not followed; Btrfs subvolumes are. Before a
  folder's content is trusted its watch number proves that the path still leads to it.
- **The disk is asked, not the event**: a folder's event makes the watcher look at that name now. A
  moved folder keeps its watches and is reported whole at its new place; one that left the root
  loses them. Nothing is reported about a name because of its kind of event, only that it changed.
- **Mounts** inside the root give no inotify event; `/proc/self/mountinfo` is polled for them. No
  descriptor inside the root stays open between events, so its disk can be unmounted.
- **The root gone** (unmounted, deleted, moved, replaced) ends the watcher with that reason; the
  root's identity is checked before every report. It is a fault, never a deletion. Running out of
  descriptors or memory says nothing about the root: the watcher leaves the events in the queue and
  tries again a second later. A mistake inside the watcher ends it with a reason too, never silently.
- **An overflow** of the kernel's queue makes a new walk over all folders and then a full scan. The
  engine still scans every root at start and periodically: writes through a memory map, through a
  hard link outside the root or by another machine never reach inotify. Events speed sync up;
  scans make it right.
- **Hard links:** a write is told only under the name it was made through, so when a file that is, or
  was in the base, at a reported place or below it has other names (the same identity), the engine
  looks at those too, and a file named as open is open under all its names.
- **Limits.** `fs.inotify.max_user_watches` and `max_user_instances` are per user. When one is
  reached the watcher gives **all** its watches back, so editors and other programs are not left
  without, asks for a full scan every 5 minutes, and tries again when the limit was raised or after
  an hour. It reports the limit, its value, the folders of this root and a value that is enough,
  for the one sentence the user can copy.
- **Folders without permission** are named (at most 1,000) and watched once permissions change. A
  folder the disk does not list to the end is named with them and tried again every 5 minutes; what
  was found in it is watched. With more than 1,000, a change of permissions makes a new walk at most
  every 5 minutes.
- **When a report comes:** after 1 s without a change, at the latest 10 s after the first (60 s
  while folders are still being added), everything together, so both ends of a move are in one
  report. While moves never pause, a report may fall between the two halves of one; the first half
  is then left for the next report, so it does not look like a deletion.
- **Files being written:** one created or written to and not closed since is named as open in every
  report until it is closed, deleted or its folder leaves. While it is written to it must not be
  uploaded, and it is reported every 60 s; once nobody wrote to it for 10 s it is reported as
  **settled** and may be uploaded as it is, still open. So nothing is held back for ever: a program
  may keep a file open for days, and one changed with `truncate(2)` by its path is never closed at
  all. Should a program write on after such a pause, the file is uploaded again. Files opened
  before they could be seen (at start, in a new or moved-in folder, under a skipped name, after an
  overflow) cannot be known; for 10 s the reports say so (`more_open`), and the engine then treats files changed in the
  last 10 s as open and looks again itself. inotify does not say who closed a file: of two programs
  writing to one, the first to finish closes it.
- **Bounded:** memory only for folders (about 130 bytes each), at most 1,000 changed names per folder
  and 20,000 places before they become "this folder" and "everything", one undelivered report into
  which later changes are merged, no wake-up while nothing changes. Measured on Btrfs: 50,000
  folders with 450,000 files 5 MiB and 4 to 6 s until watched, 500,000 folders with as many files 65 MiB
  and 30 s (the kernel's own memory for watches comes on top, about 1 KiB each).
- **Our own writes are marked, never left out.** Before an operation the engine announces what the
  name will be: nothing, or a file's inode, birth time, size and modification time, read from the
  finished temporary file **before** the rename; when the operation fails it withdraws that. The
  next report that covers the name spends the announcement whatever it finds, and marks the name
  `own` if the disk shows exactly what was announced. Kept for longer, an announcement would speak
  for the user: a download put in the trash and taken back is the same file with the same times.
  **The engine's rule: it leaves a name alone only when the disk equals its base as it is now.** The
  mark is a reason to make that comparison cheaply, never to do without it: it does not say that
  nobody else touched the name meanwhile, and the check right before acting stays. Filtering by
  time ("ignore this path for a second") was rejected: it hides a save made in that second.
- A sync folder on a network or FUSE file system (NFS, SMB, sshfs, rclone mount) or on a removable
  disk without stable inodes (FAT, exFAT) is refused with an explanation: changes made elsewhere
  are invisible to inotify, and identity by inode does not hold.

### The state database

`crates/state` (`my-drive-state`, built with M2, decided 2026-12-15) keeps, for each account, the
remote tree as the provider last described it (item id, parent id, name, kind, size, content
hash, `eTag`, `cTag`, modified time, and whether it exists) with the drive's delta link, the
selective-sync exclusions, the sync roots (each with its folder's identity, the number in its
marker file, the UUID of its disk and the round, which `Store::record_round` moves on by one at a
time and no other way) and the base with each local file's identity. M3 and M4 add the plan journal, the
temporary files and the upload sessions to it.

- **Version 1 changes in place until the first release** (decided 2026-12-22), with its pinned
  fingerprint: nobody has a database to keep, and migrations between versions that nobody ever ran
  would be code to carry for ever. From the first release on, each change is a migration. A
  database made by a build in between is deleted by hand.
- **The base keeps two descriptions of a file's content apart** (2026-12-22): size and hash as the
  provider describes them, compared with the remote file only, and size and hash of the content
  here (`local_size`, `local_hash`), compared with the local file only. They differ for a file that
  is served otherwise than described (§5), which would else look edited on every scan.
- **A step is recorded whole** (2026-12-22). `Store::update_base` takes everything a step of the plan
  changes (`BaseUpdate`: forget, another id, the place, the facts, what is gone) in one
  transaction, so a crash leaves the base before the step or after it. What a step writes down
  before it acts is a call of its own: `forget` alone, `mark_interim` for a name given for a moment,
  with who was given it here, and `mark_removing` for everything a deletion will take. A recorded
  place takes the first mark away, recorded facts the second; a place alone keeps `removing`, since
  forgetting it too early could delete and keeping it too long only brings a file back. An item
  the base does not have is recorded only with a place and facts: with less it stays unknown, which
  is new and never deleted. `replace_root_id` gives the binding and what is in it the drive
  folder's new id; `rebind_root` binds a root to another folder and empties its base in the same
  transaction, so the old base can never be held against the new folder. Tested against a model
  with every step stopped by a crash or a full disk, and with a writer killed in between. The
  planner's types are its own (`crates/sync`); the engine converts them.
- **Deletions add up over time** (2026-12-22, from the planner's review). A limit on one plan is
  walked around by deleting in portions, so the transaction that removes base items also counts the
  files among them, for the root, the side and the time (`recent_deletion`); the planner is given
  the sum since the start of its window (`Store::recent_deletions`). The user's answer to a stop
  begins the count anew (`clear_deletions`), and what they agreed to delete is not counted
  (`BaseUpdate::deleted` is left out). A clock that is put back leaves times in the future, which
  count as recent. A count is forgotten only when it is 30 days old *and* 1,000 later ones exist,
  so a clock that is wrong for a while loses none. **Limit:** a clock put forward looks like time
  that passed, and the window ends early; the limit on each plan holds all the same.
- **The base has no loops** (2026-12-22, from the planner's review): writing an item looks whether
  it is now in itself, however deep, in the same transaction, and refuses (`InvalidBase`). Only the
  item written can close a loop, so none is ever stored, and a walk of the base needs no bound. The
  engine that meets the refusal forgets the item, which makes it new and never deleted.
- **An upload session's address is a secret** (whoever has it can write the file) and gets a table
  of its own when the executor is built, not a column of the base: a row lives from the session's
  start until the upload ends or the session expires, and is then deleted. `secure_delete` is on,
  so the database file does not keep it; the write-ahead log does until its next checkpoint, in a
  folder only the user can read. It is redacted in every log and error, like a delta link.

- **SQLite, through `rusqlite`, with the SQLite that `libsqlite3-sys` bundles** (3.55.0 today).
  SQLite is what sync clients use for this (OneDrive's and Nextcloud's own clients, abraunegg's
  `onedrive`): transactions that survive a power cut, recursive queries for tree walks, and a
  file the user's tools can open. Bundled rather than the system's, so every distribution and the
  Flatpak run the one library, with the one set of options, that the crash and corruption tests
  ran against, and building needs no `-dev` package. Distributions whose policy forbids bundled
  copies (Fedora, Debian) build with `LIBSQLITE3_SYS_USE_PKG_CONFIG=1`, which links their own
  library instead: checked on 2026-12-15 with Fedora 45's SQLite 3.54.1, against which every test
  of the crate passes. `Store::open` refuses a library older than 3.45.3, the oldest
  `libsqlite3-sys` builds against. A key-value store (`redb`, `sled`) would need the tree walks
  written by hand; a JSON file cannot apply a page of a million-item drive atomically.
- **One file per account**, `$XDG_STATE_HOME/my-drive/state/<account id>.sqlite3`, with SQLite's
  `-wal` and `-shm` beside it: damage, a lock or the removal of one account's database touches no
  other, and accounts never wait for each other's writes. The account list therefore stays in the
  core's `accounts.json` (§4, "The account file"); each database records the account it belongs
  to and is refused (`OtherAccount`, left as it is) when opened for another. The folder is made
  0700 and the files 0600 whatever the umask, and put back when found wider; the folder and the
  file must be the user's own and are never followed through a symbolic link (`O_NOFOLLOW`,
  `SQLITE_OPEN_NOFOLLOW`); a link, a folder, a FIFO or another user's file is refused untouched.
  The way to the folder may hold links, since `~/.local/state` moved to another disk is common
  (decided 2026-12-22): it is resolved once, the folder that holds ours must belong to the user or
  root and not be writable by everybody (unless sticky), everything after goes through the opened
  folder, and SQLite's own open, which takes a path, is checked to have led to the same file.
- **One process at a time** (decided 2026-12-22): an open database holds an exclusive `flock` on
  `<account id>.lock` until it is closed or its process ends; a second one gets `Error::InUse` and
  changes nothing. The daemon's bus name alone did not do it: two session buses of one user share
  one home folder. **On a file system of another machine** (NFS, SMB, FUSE, Ceph, AFS, 9p, by
  `statfs`) the write-ahead log is not used, since its index is memory shared within one machine:
  the rollback journal is, which is as safe, only without readers beside a writer: they wait for
  each other, up to 30 seconds instead of five, since the longest write measured took 6.7. Refusing
  would have shut out networked home folders. The lock is as good there as the file system's.
- **Renaming where the kernel cannot check** (2026-12-22). NFS, Ceph, 9p, eCryptfs and FUSE refuse
  `RENAME_NOREPLACE`, and an account could never open there. The file then gets its new name by a
  hard link, which never replaces a file either, and loses the old one; a crash between the two
  leaves both names on one file, and the next open undoes or finishes it. Where there are no hard
  links either, the name is looked at first and then renamed to, which is safe because the folder
  is the user's alone and the account is locked. Tested at every step both ways, and on a real
  sshfs mount with hard links and without; on NFS, Ceph, 9p and eCryptfs not yet.
- **Removing an account** is `Store::delete`: under the lock, the copies set aside, the database
  with SQLite's files, and the lock file last, since all of them hold names of the user's files.
  Deleting what is not there succeeds, so it is called again until it does. The account inside the
  file is checked first, as at opening: another account's or another program's file stays, with
  everything beside it, and the core stops trying (it would never end). A file that cannot be read is deleted (decided 2026-12-22): it is under the
  account's name, and keeping it would keep the names of the user's files after they asked for
  them to go, with nothing in the app left to remove it.
- **Each connection:** the write-ahead log, so the daemon answers D-Bus calls from a read-only
  connection (`Store::reader`) while the engine writes; `synchronous = FULL`, because every plan
  step is recorded before it runs and that record must survive a power cut (with the log,
  `NORMAL` can lose the last commits); foreign keys on, every table `STRICT`; defensive mode, no
  double-quoted strings, an untrusted schema, `cell_size_check`; `secure_delete`, so a removed
  row (an upload address, M4) is overwritten; a five-second busy wait; the log cut back to 32 MiB
  after a checkpoint.
- **Schema and migrations:** `PRAGMA application_id` marks the file as ours (`MyDr`) and
  `user_version` is the schema version. Each migration runs in one `IMMEDIATE` transaction with
  its version bump, so a crash leaves the version before or after it; a released migration is
  never edited (a test pins each one's fingerprint), a change is a new one. A database of a newer
  version is refused and left as it is (`Newer`), like the account file.
- **Creating, and the final name:** a new database is built as `<name>.new` with a rollback journal,
  synced, renamed into place with `RENAME_NOREPLACE`, and the folder synced, so the final name only
  ever holds a whole, initialised database; a `.new` left by a crash is removed at the next open,
  and nothing else ever is. SQLite files left without their database (`-wal`, `-shm`, `-journal`)
  are renamed aside as `.orphaned-<time>` before a new database takes the name: a log of another
  database would be replayed into it. Each database gets a random 128-bit id at creation
  (`DatabaseId`); the core keeps the last one it used for each account and gives it to
  `Store::open`, which then says `Lost` or `Exchanged` instead of passing for a new account's. A log
  without its database says `Lost` too.
- **Damage is set aside, never reset in silence.** Every open runs `PRAGMA integrity_check` and
  `foreign_key_check` (a few seconds once per start on a very large drive). Only SQLite's own
  verdict (`SQLITE_CORRUPT`, `SQLITE_NOTADB`), a failed check, a file under the final name that
  holds no my-drive data (an empty or truncated file), or a record it cannot read makes a file
  unreadable; it is then renamed, with its `-wal`, `-shm` and `-journal`, to
  `<name>.unreadable-<time>` (a number added rather than replace anything, and never earlier than
  the copies there are, whatever the clock says), a new database is made that records it replaced
  one (`Origin::ReplacedUnreadable`, kept across restarts), and the caller is told
  (`OpenEvent::Replaced`) to tell the user. Every other failure (I/O, a lock held past the busy
  wait, a full disk, permissions, a newer version, another program's or account's file) is an error
  that leaves its content as it was. **No step can lose that record** (decided 2026-12-22):
  exclusions and sync roots are nowhere else, so an account must never look new after a crash or on
  a full disk. The new database, with what it replaces written in it, is built and synced first;
  then the old one is renamed aside, then the new one into place. A full disk stops it before
  anything moved, and a database that is missing while a copy lies beside it was replaced, whatever
  moment the crash came at. Tests stop it at every step both ways. The checks run with SQLite's
  checkpoint at close turned off, which would otherwise delete the log of the file to be set aside.
  At most five copies are kept. The first to go are those that can be read far enough to show that
  they hold no choice of the user's, as a database made in place of another often does; of those
  that cannot be read the oldest stays, the one the user had when it began, and of those that show
  choices the newest (2026-12-22). An empty new database can never look like "everything was
  deleted": its base is empty, so no local file looks deleted (sync-safety, invariant 3: unknown
  base means both changed), and its remote tree is incomplete until a full enumeration ends
  (`TreeStatus::settled`), before which the engine plans nothing. Damage found while running
  (`SQLITE_CORRUPT`, or a value that breaks its type's rule) is `Error::Corrupt`: the account stops,
  and the next open checks the file and sets it aside if it is.
- **What this program could not read back is damage too** (2026-12-22). An id with a space in it or
  a text that is not UTF-8 passed SQLite's check at open and then failed at each use, for ever. Every
  rule that reading applies is now a `CHECK` of the schema, which `integrity_check` verifies, and
  every text is read once at open: the file is set aside there, like any damaged one.
- **The change feed, one page at a time:** each delta page is applied with its link in one
  `IMMEDIATE` transaction, all of it or nothing; a test kills a writer at random moments,
  mostly inside a page's transaction, and every time the database opens unharmed with the tree
  of exactly the pages its cursor names. The cursor is the next link while a sequence runs (so a
  long first enumeration resumes after a restart), the delta link at rest, or the start of a full
  enumeration; a page is applied only with the cursor it was fetched with (`StaleCursor`), so a
  page fetched before a restart or a resync can never land after it. The cursor carries the attempt
  it belongs to and only the database makes one (since 2026-12-22): a page fetched from the start,
  or with a delta link that is still the drive's, is refused too once the attempt is another. The
  old tree stays whole until a full enumeration ends. Each attempt at a sequence has
  a generation of its own (it goes up when a sequence completes or restarts and when a full
  enumeration begins), and every item carries the generation that last listed it, so a
  sequence's last page knows exactly what the sequence listed, and nothing listed only by an
  abandoned attempt counts. When a full enumeration completes, what it did not list becomes
  `missing`, never deleted by us: the engine compares it with the base under the safety limits.
  Why the resync happened (Graph's `resyncChangesApplyDifferences` or
  `resyncChangesUploadDifferences`; a `410 Gone` that does not say counts as the second, the
  more careful) is recorded with it and kept through the enumeration, restarts and crashes until
  the engine has compared the result with its base (`clear_resync`, refused while the
  enumeration runs); a second resync before that keeps the more careful kind. The same item may
  come more than once in a sequence, in one page or across pages: each entry is applied in
  order, so its last entry is what it is.
- **The engine plans only against a settled tree** (decided 2026-12-22). `TreePhase` is `First`
  (no enumeration has completed), `Resync`, `Changing` or `Settled`, and only `Settled` is what a
  completed sequence left. It is stored, because a restart hid it: after some pages of changes
  were applied and the sequence was restarted, the cursor was back at the delta link and the tree
  looked at rest, while a folder could show as deleted whose contents had been moved out of it
  first. An item that was created and deleted again, and that only an abandoned attempt listed,
  can stay in the tree until the next full enumeration: a `404` for it means it is gone, never
  that something was lost.
- **Silence is not a deletion** (decided 2026-12-22, corrected the same day). Two absences are our
  conclusion, not the drive's word: what went with a deleted folder (`WentWithFolder`) and what a
  full enumeration did not list (`Missing`). A drive that leaves an item out by mistake, or moves
  it while it is being listed, would have had it trashed. The first answer to that was to wait for
  one more sequence of changes. It proved nothing: a sequence lists what changed, so it is silent
  about an unchanged item however often it runs. Now both are **questions**, and only the drive can
  answer them: the daemon asks for the item by its id, and only proof that it is gone counts, which
  is a `404` that the provider's code has checked (§5, "One item by id"), never the bare status. A
  `403`, throttling, an error or no network is no answer.
  `SettledTree::fate` is what the engine asks: `Present`, `Gone` (the drive said so, in its feed or
  asked), `Ask` with the question, `Wait` (nothing may be done now) or `Unknown` (never listed,
  which is no deletion). A folder reported deleted
  waits until everything known in it is answered for (`held`), since trashing it trashes that. The
  cost is a request for each such item, and a second one as proof when it is gone, after a folder
  is deleted on a personal drive: bounded by what was in it, and paid once. `$batch` would put
  twenty into one call; the provider does not do that yet.
- **What was in a folder goes with it, however its end is learned** (2026-12-22, two cases found by
  the property test). A full enumeration can miss a folder and still list what is in it. When the
  folder above is then deleted, or the drive answers `404` for the missed one, nobody ever says what
  became of the items inside: they stayed there without a path for good. Both now go on through
  folders that were gone already, and what they find becomes a question, never a deletion. So
  answers can bring new questions (`Answered::questions`): the daemon reads them again until there
  are none.
- **An answer that comes late is not used** (2026-12-22, found in review). Asked, the drive says
  `404`; then a sequence lists a folder that was new or restored, with the item in it; recorded only
  now, the `404` would look newer than the folder, and the living file would be trashed. So a
  question holds the last sequence that listed anything (`listed_in`), and `record_answers` counts
  every answer to an older one as `outdated`, "it is there" as well as `404`: the item stays a
  question. Sequences that list nothing do not count. **For the daemon:** the change feed waits
  while it asks: read all questions, ask, record all the answers in one call, and only then apply
  the next page, or a busy drive would make every answer too old. One call, because each call that
  finds a folder there after all costs one full listing: folder by folder that is one each.
- **A deletion can go out of date** (2026-12-22, both cases found by the property test). An item
  reported deleted may be restored while the change feed is given up, and the enumeration after it
  may miss it. And an item may be moved into a folder nobody here saw, deleted and restored with it:
  the folder then arrives alone and looks like any new one. So `fate` asks again about a deletion
  from before the last full enumeration, or from before a sequence that listed a folder for the
  first time (`doubted_before`). `questions` lists of these only the folders that hold something the
  drive did list: there can be years of the others, and only those the base still has matter.
- **A root whose place another took is never gone and never asked about** (2026-12-22): its fate is
  `Wait`. A `404` for it would be true, and would send the whole sync folder to the trash. It is
  remembered for good (`was_root`), whatever facets the provider gives it later.
- **A folder that is there after all** may hold more that was left out, new items among it, so the
  drive is listed in full because of it; so it is for an item in a folder that nobody listed. Once
  for each item (`vouched`), or one that is left out of every listing would have the drive listed
  for ever.
- **Item ids are compared without regard to letter case** (2026-12-22). Graph writes a personal
  drive's ids in either case and takes either, so a delta that wrote a known id otherwise made a
  second item of it, and an answer that did never closed its question. The columns are `COLLATE
  NOCASE` and `ItemId` compares the same way. The first spelling of an id is kept and is the only
  one the database hands out, parents and the base included (a base id can come first, from the
  answer to an upload; it follows once the change feed lists the item), so the planner may compare
  what it reads byte for byte. Google's ids do tell the cases apart, but are long and random: two
  that differ in nothing else will not meet.
- **A drive that was replaced** is removed with `Store::remove_drive`, tree and exclusions, once no
  folder is bound to it. Its key is never given again, so a page or an answer still under way for
  it cannot reach the drive that took its place.
- **`Gone` speaks of where things are now, not of where they were at the last sync.** A folder can
  be gone while a file last synced in it lives in another folder: moved out, and then the folder
  deleted. **For the engine:** before a folder goes to the trash, everything the base has in it
  (`base_children`, all the way down) gets its own fate; what lives elsewhere is moved there first,
  what waits keeps the folder where it is, and only what is gone too goes with it.
- **Planning needs the settled tree's own type** (decided 2026-12-22): `Tree::settled(|tree| …)`
  checks and reads in one transaction and gives a `SettledTree`, which nothing else can make;
  otherwise it is `Error::NotSettled`. A check made before the reads could be out of date by then.
- **What comes back** (decided 2026-12-22). A folder restored from the recycle bin may be listed
  alone, and it was then shown empty for good. Bringing back all that went with it would be a
  guess: something deleted before the folder would return as an item that answers `404`, and
  something moved into it just before may be known only from a tombstone that does not say where it
  was (the property test found both). So when a sequence of changes brings back a folder that was
  gone before it, the drive is listed in full (`Applied::relisting`), unsettled until that ends.
  It costs a full enumeration for a rare event, and it counts on the ladder below: with a provider
  that does this in every sequence, the fourth waits as long as after giving up. A folder reported
  deleted and there within one sequence was there before, and is not one that came back. **Open:** a
  folder deleted and restored between two polls is listed like any folder that changed, since Graph
  has no sign for "restored". An earlier deletion in it then stays `Gone` though it came back.
  Doubting every deletion whenever any folder is listed would close that, but Graph lists the
  folders above everything that changes, so each poll would ask again about all deletions that wait
  for the user's yes. The live check on restored folders (§5) shows whether it can happen.
- **Contradictions are held back** (decided 2026-12-22): the provider lists an item in a folder it
  deleted, or in one it never listed. The item has no path and is reported (`FolderGone`,
  `FolderUnknown`), and every folder above it that is gone is `held`, looked for at the end of each
  sequence that listed anything.
- **One way out of every failure** (decided 2026-12-22). `Store::recover(drive, cursor, failure)`
  takes the cursor that failed (another one is `StaleCursor`: a late answer must not move the feed)
  and why: a refused link or a sequence without an end (`Error::Endless`: the next link is the one
  the page came from, or 100 pages in a row listed nothing new), a resync, a refused page, another
  root. A refused next link or page tries the sequence again, twice, then lists everything; a
  refused delta link, a resync or another root lists everything at once, as `UploadDifferences`
  unless the provider said otherwise. After three failures without a completed sequence of *changes*
  it gives up: the account stops with a report and tries again much later or when asked, as it does
  at once when the start itself is refused. One count for all of them, resyncs and folders that come
  back included, because one fault can show as each in turn; a full enumeration does not clear it,
  or a drive whose delta links never work would be listed at every check. It is stored, so
  restarting the program does not start it again. Nothing on it deletes an item.
- **A root with a new id** (decided 2026-12-22). A report
  ([#1890](https://github.com/OneDrive/onedrive-api-docs/issues/1890), open, not seen by us)
  describes personal drives whose root id changed. A full enumeration takes it in: the new root
  takes the place of one this attempt has not listed, which becomes missing; two roots in one
  attempt are still refused, and a change sequence that lists another root is `Error::RootReplaced`,
  answered with a resync as `UploadDifferences`. Every item may have a new id with it. **For the
  engine (M3, M4):** then everything in the base is missing and everything in the drive is new,
  though nothing changed. So after a resync, missing items are matched with new ones by path and
  hash and their base is carried over before anything is planned; nothing is deleted locally or
  remotely on the strength of a missing id, and the safety limits count what is left. The exclusions
  and `sync_root.remote_folder_id` are ids too: they are carried over by path, and a sync root whose
  remote folder is missing stops and is bound again, never taken for an emptied folder.
- **Unusable items** (decided 2026-12-22; §5 says which they are) are kept with a kind that names
  the reason. They are listed, so never missing. Neither an unusable item nor anything below an
  unusable folder has a path: no name we could give the folder would be the user's, and its children
  must not appear anywhere else. They are left out of listings, lookups and totals, and
  `Outline::held_back` reports each with how many items it holds back (`Tree::describe` adds its
  name and its parent's path, for as many as are shown). An item without a usable parent forgets its
  last one, so deleting the folder it was last seen in does not delete it; a tombstone of its own
  does. A personal drive that deletes the folder and does not mention the item therefore leaves it
  reported, held back, until the next full enumeration: too long rather than deleted on a guess (the
  property test pins exactly which items). **For the engine:** an item with a base that is present
  without a path is neither deleted nor changed: its local copy stays as it is, its uploads wait,
  and it is reported until the provider describes it again.
- **One state per read** (decided 2026-12-22): each method of `Tree` reads in one transaction, and
  `Tree::consistent` puts several reads on one state, so a listing answered while a page is applied
  never mixes two revisions. A folder's file sizes are added in floating point (exact to 8 PiB) and
  rounded, and totals stop at the largest number: SQLite's integer `sum` fails when it overflows,
  so two absurd sizes would have made every listing of the drive fail.
- **Deletions and the tree's shape:** a deleted item stays as a tombstone that keeps its last known
  name, parent and content (work drives leave the name out). Personal drives report only a deleted
  folder, not what was in it, and Graph promises no order within a sequence: the folder's tombstone
  can come pages before the entry that moved a subfolder out of it first. So a tombstone deletes
  nothing below it at once; when the sequence's last page is applied, what is still present below a
  folder the sequence reported deleted went with it, except what the sequence listed itself (moved
  out, or listed as present there) and what is below that. Until then those items are present
  without a path, like a child whose parent has not arrived. (The first version deleted below a
  tombstone at once; the property test found the order that lost a moved folder's contents,
  2026-12-15.) An item restored from the recycle bin comes back by its id. Parents have no foreign
  key: within a sequence a child may arrive before its parent and a move may briefly close a loop.
  So every walk is bounded (2048 levels, the most a path within `PATH_MAX` can have) and only items
  joined to the root through present items have a path; after a completed sequence of a consistent
  drive the only others are the unusable items and what is below them. A page that breaks a rule
  (two roots, an item given as usable that is its own parent or has none, a size beyond any file) is
  refused whole. A drive's root is never lost: a page that ends with it deleted or listed as another
  kind, and the last page of a full enumeration that did not list it, are refused too (the fuzz
  target checks that no accepted page ever loses the root); taking them would leave every item
  without a path. Names are stored as the provider sent them, two siblings of one name included (a
  path lookup then answers `Ambiguous`, never a guess). `lookup_any_case` is for paths a person
  types: byte for byte first, then ignoring upper and lower case as OneDrive does, `Ambiguous` when
  several match (2026-12-22). The local side decides what Linux can hold (above, "Names one side
  cannot hold").
- **The folder tree for selective sync:** a level is a folder's subfolders, whether each has
  subfolders of its own, and the files directly in it ("Files outside folders" at the root). What
  everything below a folder adds up to is separate (decided 2026-12-22): `Tree::outline` works out
  every folder's totals, the summary and what is held back in one pass over an index, and the daemon
  keeps it while the drive's `revision` is the same (each page and each change of the exclusions
  moves it). Before, a level summed everything below it by a recursive query whose plan read the
  whole drive for every folder: at 500,000 items it did not end in five minutes. Now every query
  that walks the tree names its index after a `CROSS JOIN`, since SQLite without statistics chooses
  wrongly and `ANALYZE` would have to be kept up; tests check each query's plan. **Measured**
  (2026-12-22, release build, 500,000 items in 50,000 folders, a busy desktop): two levels 0.5 ms,
  the outline 0.13 s, a sequence with one change 46 ms, an empty one 0.2 ms, the first enumeration's
  2,501 pages 3.2 s, a full enumeration that lists only the root 1.5 s
  (`MY_DRIVE_STATE_LARGE=500000`, `tests/large.rs`). The tree's summary also counts what is kept
  (not under an excluded folder). Packages (Graph's `package` facet, such as `OneNote` notebooks),
  shortcuts to another drive's folder (the `remoteItem` facet, "Add to my files"; their content is
  not in this drive's change feed) and items with no facet this version knows are kept with a path,
  so a page stays whole, but are neither files nor folders there. Exclusions are stored by folder
  id, so a rename or a move keeps them; only present folders other than the root can be excluded, or
  ones excluded already whatever became of them since (2026-12-22: a folder that cannot be used for
  now must not stop the user from changing the others), and a list with any other id is refused
  whole. Storing them removes nothing: that is the engine's, under "Excluding a folder" above.
- **Sync roots and the base** (kept now, used from M3): a root is a local folder bound to a drive
  folder, with its path as bytes and its identity, unique per drive folder and per path. A base
  item is what both sides had at its last sync: the remote id, parent, name, kind, size, hash,
  tags and time, and the local identity, size and modification time. Base items are found by
  id, by parent and by local identity; a hard link's paths share an identity, and the same inode
  with another birth time is another file.
- **The boundary with the provider:** `my-drive-state` has its own types (`DeltaPage`,
  `DeltaItem`, `RemoteEntry`, `Tombstone`, `ItemKind`, `ResyncKind`) and does not depend on
  `my-drive-onedrive`, nor the provider on it: the database serves Google Drive in phase 2 with
  the same tables, and the provider crate stays free of SQLite. The engine (`crates/sync`) maps
  one to the other, field by field, and the mapping cannot fail: the provider's ids and links
  are checked against the same limits (1 to 512 bytes of visible ASCII; links up to 16 KiB), and
  what is wrong with a name or a parent is a value of its own on both sides (`Unusable`). A
  shortcut (`remoteItem`) and an item with no known facet keep kinds of their own, shown but
  never entered or synced; a tombstone of unknown kind has no kind (it keeps the last known
  one); a missing or malformed hash is no hash (unknown, never equal or different); a folder's
  child count is not kept (counts come from the tree). The provider checks a link's host
  before it sends the account's token to it.
- **Blocking:** every call blocks; the daemon runs the account's `Store` on a thread of its own or
  in `spawn_blocking`, and answers D-Bus calls from a `Reader`. One `Store` per account at a time:
  the daemon's bus name is the lock.
- **Tests:** scripted scenarios against a database in a temporary folder; property tests against
  a model drive (random creates, renames, moves, edits, deletions, restores, resyncs with and
  without new ids, items that become unusable, and attempts abandoned part way, sent in
  random order and random pages, with or without the children of a deleted folder), checking
  that the database holds exactly the model's tree, that page by page equals all at once, and
  that the readers keep their rules mid-sequence; the crash test above; corruption, permission and
  migration tests; and the `delta_sequence` fuzz target (`crates/state/fuzz`).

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
| Sleep | logind on the system bus: `PrepareForSleep`, and a delay inhibitor while transfers run | the same (`--system-talk-name=org.freedesktop.login1`) |
| Tray icon | StatusNotifierItem, registered under the daemon's unique bus name | the same (`--talk-name=org.kde.StatusNotifierWatcher`) |
| Light/dark | the Settings portal (`color-scheme`) | the same |
| Open a folder, show a file in its folder | the OpenURI portal's `OpenFile` / `OpenDirectory`, passing an fd opened inside the sync root; without a portal `org.freedesktop.FileManager1` | the portal only |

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
  - **What each error becomes** (`SecretStore` errors to the daemon's results; DESIGN §5.2,
    §7.3, §9.4, §9.7; updated 2026-12-15 with M1). Signing in: `Locked` is the
    `waiting_for_keyring` step and an unlock, then `keyring_still_locked` if it stays locked;
    `NoKeyring` is the `creating_keyring` step when the store has no keyring at all
    (`no_keyring_open` when the user closes its window) and `no_default_keyring` when it has
    keyrings but no default; `Dismissed` is `keyring_still_locked`; `Cancelled` is `aborted`;
    every other error is `no_secret_store` with a reason: `not_running` (`NoService`),
    `no_encryption` (`EncryptionUnsupported`) or `not_answering` (the rest, the cause in the
    details). `SignOut(refuse)` answers `ok` (also when the open default
    keyring holds no sign-in for the account, or a prompt left open may save one later: it is then
    queued, §4), `keyring_still_locked` (also when the store shows
    no keyring and the user does not open or create one), `no_secret_store{reason}` (`not_running`
    or `not_answering`: a deletion opens no encrypted session, so `no_encryption` never comes),
    `no_default_keyring` (the store has keyrings but no default), `cancelled`, or `failed` with
    details when the account file cannot be written (the account stays as it was);
    `SignOut(defer)` queues the deletion for every store error, and is `failed` when the queue is
    full (§4). An account's task makes the same
    errors its state (`keyring_locked`, `no_default_keyring`, `secret_store_missing{reason}`);
    `PromptNeeded`, which only the calls that never prompt return, is `keyring_locked` until the
    user deals with the store; a store that answers but holds no sign-in is
    `signed_out{missing}`. The full table is in `crates/secrets/src/error.rs`.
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
    a time, DESIGN §4.5) or waits until something else unlocks it. Only what the user started
    asks: a sign-in, a sign-out, **Unlock**; work the user did not start (storing a rotated
    sign-in, the deletion queue) uses the calls that never prompt (`store_without_prompt`,
    `delete_without_prompt`: a prompt the service asks for is handed back unshown,
    `PromptNeeded`) and waits for the user (§4, "Background work never prompts"). A service that answers
    `Unlock` with no prompt while things stay locked (it unlocks in a window of its own) is
    waited for like any other unlock; `Dismissed` means only that the service said the prompt
    was dismissed, and a prompt that ends without that while something is still locked is
    `Locked`. A prompt the service showed is never dismissed (`Prompt.Dismiss`), not even when
    the wait is cancelled: GNOME Keyring before 51 aborts
    when an unlock prompt is dismissed ("Fix crash when prompt is dismissed [!110, #37]" in
    its 51.0 NEWS; Debian 13 ships 48.0, Fedora 45 51.1), which would take down the user's whole
    keyring, and the service's version is not visible over D-Bus (inside Flatpak not even which
    service it is). The dialog stays for the user to answer or close, and what they answer still
    applies; with GNOME Keyring a second request queues behind it (tested), other services may
    show a second dialog. What a left prompt may still save is remembered (§4, "Prompts left
    open"). `Prompt.Dismiss` is sent in one case only, checked on 2026-12-22: to
    hand back a prompt that was never shown, when `CreateItem` or `Item.Delete` answers a call
    that may not prompt with one, the deletions that tidy up after a store included; otherwise the service would keep the prompt and the change
    waiting in it. GNOME Keyring never gets that message from us: it answers those two calls at
    once or with `IsLocked`, never with a prompt, by its source and by a test run against 48.0 (in
    a Debian 13 container) and 51.1 in every state my-drive meets (unlocked, locked, no keyring,
    a dialog open). As a further check, a `Dismiss` sent by hand to unshown prompts of 48.0
    left it running.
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
- **The background services** (`crates/desktop`, decided 2026-12-22 with M6). Rules they share:
  - **A missing service is a state, not a failure** (`Unavailable`: missing, not answering, refused,
    nonsense, bus closed). Each service is followed by the owner of its name, so one that comes late
    or starts again is used without restarting my-drive. A missing service is waited for, not
    polled. One that is there and fails is asked again, after 5 seconds doubling to 5 minutes, also
    when it says that it lacks the object or the method: it may still be starting. The one
    exception is the network portal in the Flatpak, which the bus starts when it is called: it is
    asked again on the same schedule while it is missing.
  - **Every call ends** (10 or 20 seconds), and every signal is checked for its sender: it counts
    only from the present owner of the name, since any program may send a signal straight to us.
    Signals are read by tasks that never wait and drop what does not fit, because zbus stops the
    whole connection for one full queue. Dropping a service's handle ends it.
  - **Notifications**: one task speaks to the server, so replacing and withdrawing keep their order.
    The numbers of a server that quit are thrown away (they could name another program's
    notification) and nothing is shown again by itself: the user may have closed it. The portal
    keeps our own keys, so those stay valid. At most 64 are kept on the screen; the oldest goes.
    The daemon withdraws all before it quits, because nothing would answer their buttons.
  - **The tray has a bus connection of its own**: the standard has no way to take an icon back but
    to leave the bus, and this lets the setting turn it off while the daemon runs. Menu numbers are
    never used twice, so a click that crosses a change does what the user saw, or nothing. The
    standard has no bold text, so the menu's header is two lines that cannot be pressed. At most 20
    folders are listed, then "More folders in my-drive…". Changes are announced at most four times
    a second. The icon is never `Passive`, which trays hide.
  - **Tray icons** are symbolic SVGs (`crates/desktop/icons`), named after the application id so
    that Flatpak exports them; the packages install them in `hicolor/symbolic/apps`. The desktop
    colours them to match its panel. The same shapes go along as grey pixels for a tray that does
    not find the names.
  - **Metered network**: `NetworkManager`'s guess that a network is metered (a phone's hotspot)
    counts. A system without `NetworkManager` is "unknown": my-drive tries its transfers.
  - **Sleep**: logind in the Flatpak too, not the Inhibit portal, which can only keep the computer
    awake, and my-drive never does that. The inhibitor is of the kind that delays, held only while
    the engine holds a `SleepHold`; the daemon has 4 seconds to pause its transfers (logind's own
    limit is 5 by default).
  - **Start at login**: `EnableUnitFiles` and `DisableUnitFiles` on `my-drived.service`, read back
    afterwards, never forced; a masked unit and one enabled for all users are told apart. The
    running daemon is not touched. A unit enabled only until the next start of the computer
    (`enabled-runtime`) counts as off. The Background portal tells no state, so the daemon stores
    what it last granted. **The portal cannot take back its question**: `Close` waits for the same
    lock as the open dialog (xdg-desktop-portal 1.22), so the user's "Allow" counts however late it
    comes. After 5 minutes the setting says that nobody answered, and my-drive keeps listening until
    the answer comes or the portal quits (`Autostart::granted`). When the user took away the
    permission to run in the background, the portal refuses to turn it off as well and leaves its
    entry, so the stored state stays on and the setting says so. A system without a systemd
    user manager has no start at login yet.
  - **Folders and files**: only folders are opened; a file is shown in its folder, never opened,
    because opening could run it. The portal refuses a descriptor of `O_PATH` with `O_NOFOLLOW`
    and, from the Flatpak, any that could write, so what the engine opened is opened again for
    reading only, through the descriptor, and compared by device and inode. For a link, a pipe, a
    device or an unreadable file, the folder it is in is opened.
  - **No battery saver**: DESIGN asks for none.
  - **Tests** run fakes of every service on private buses (`crates/desktop/tests`): restarts, late
    and missing services, silence, wrong types, strangers' signals, floods.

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
| `--system-talk-name=org.freedesktop.login1` | `PrepareForSleep`, to scan after resume, and the delay inhibitor that lets transfers pause first (§8) |

Notifications, background running, trash, metered network and the light/dark preference go through
portals and need no permission. Flathub's linter is run on this list before the first submission.

**How the packages are made** (2026-12-22; the files and the steps are in `packaging/README.md`):

- **Three native packages**: `my-drive-daemon` (the service, its unit and activation file, no Qt),
  `my-drive` (the window) and `my-drive-cli` (the command line, no Qt). The last two need the
  first in exactly their own version. Someone with a desktop installs `my-drive` and gets what it
  needs; a server installs `my-drive-cli` and gets no Qt.
- **Built for** Fedora 45, openSUSE Tumbleweed, Debian 13 and Ubuntu 26.04 LTS, each in its own
  container against its own Qt. A `.deb` fits only the release it was built for, so its version
  names it (`-1~debian13`). Debian 13's Rust is older than our minimum: there the compiler comes
  from trixie-backports, everything else from the release.
- **One build for all**: every package runs `packaging/build-programs.sh` and
  `packaging/install.sh` on the same source archive and the same archive of vendored crates,
  without a network, with the distribution's own hardening flags. GCC's LTO is off (the window is
  linked with lld, which cannot read GCC's LTO objects); Rust's is on.
- **One version**, `[workspace.package] version` in `Cargo.toml`; the packages' versions are
  derived from it (`0.1.0-dev` becomes `0.1.0~dev`, which sorts before `0.1.0`), and a check in CI
  compares it with `Cargo.lock`, `CHANGELOG.md`, the AppStream releases and a release's tag.
- **An upgrade restarts a running daemon**, a removal stops it; neither touches the user's files,
  and installing enables the unit for nobody ("Start at login" is each user's choice).
- **The Flatpak exports an activation file**, without `SystemdService=`: the host's session bus
  then starts the daemon in the app's sandbox when the window asks for it. This needs no
  permission. The Background portal stays the way to start it at login (M6).
- **The Flatpak does not work yet** (2026-12-22): it builds, its programs start and the bus starts
  the daemon, but inside a sandbox the window cannot check the daemon through systemd and refuses
  it. That needs the `Hello`/`Prove` handshake (§4), not a wider permission.
- **CI builds, checks, installs, upgrades and removes every package** on each push and publishes
  none of them. The release workflow makes a draft only, and only the owner can start it.

**Qt:** 6.8 is the oldest Qt we build against. Native packages therefore need Debian 13 or newer,
Ubuntu 25.04 or newer, or a current Fedora or openSUSE; older releases (Ubuntu 24.04 ships Qt 6.4)
use the Flatpak.

**The window is tied to its Qt minor version** (2026-12-15, the code review). The window reaches
the compositor and the X server through Qt's QPA interface (`qpa/qplatformnativeinterface.h`,
DESIGN §4.1), which Qt keeps stable only within a minor version, and it calls virtual functions
of it. A native package is therefore built against one Qt and runs only with that Qt, exactly as
every distribution handles programs that use Qt's private API:

- **Fedora and openSUSE** (changed 2026-12-22): at least the Qt built against and below the next
  minor, for Qt Gui and for the QML modules: `(qt6-qtbase-gui >= 6.12.1 with qt6-qtbase-gui <
  6.13~)` (openSUSE: `libQt6Gui6`, `qt6-declarative-imports`). Until 2026-12-22 this said the exact
  patch version, as Fedora's guideline asks of its own packages, which Fedora rebuilds with every
  Qt update. Nobody rebuilds ours that way: an exact pin would hold back each Qt patch release,
  security fixes included, on every machine with my-drive. The interface we use is stable within a
  minor version, so that is what is pinned. A new Qt minor needs a new build.
- **Debian and Ubuntu**: `Depends: qt6-base-private-abi (= <the Qt version built against>)`, the
  virtual package Qt's core library provides for this (Debian 13: `libqt6core6t64` provides
  `qt6-base-private-abi (= 6.8.2)`, checked in a `debian:trixie` container on 2026-12-15); a Qt
  transition rebuilds it.
- **Flatpak**: nothing to do: the runtime pins Qt, and a runtime update is a new build.

The build also refuses a Qt Gui without Wayland or X11 support (`QT_CONFIG(wayland)`,
`QT_CONFIG(xcb)`); Debian 13's and Fedora's Qt have both (Debian 13 checked in the same container:
`QT_FEATURE_wayland 1`, `QT_FEATURE_xcb 1`).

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
- The state database is created 0600 in a 0700 folder under `$XDG_STATE_HOME` (§6, "The state
  database"); the cache 0700.
