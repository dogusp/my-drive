# Roadmap

my-drive is a Linux app (ARCHITECTURE §1). Each milestone ends with something that runs. A
milestone is done when it works on Linux, on GNOME and KDE Plasma at least, its tests pass in CI,
and this file says so.

## Phase 1: OneDrive, a synced folder

| # | Milestone | Done when |
| --- | --- | --- |
| M0 | **Skeleton** (done 2026-12-15) | Cargo workspace builds; `my-drived` owns its D-Bus name and is started by D-Bus activation or by hand; `my-drive` opens a Qt Quick window through `cxx-qt` and shows the daemon's version over D-Bus; CI runs fmt, clippy and tests |
| M1 | **Sign-in** | add and remove OneDrive accounts (personal, work, school); refresh token in the Secret Service; quota shown; the window is a single instance (it owns `io.github.dogusp.MyDrive`) and remembers its size and maximised state (DESIGN §4.1); the window and CLI check who owns the daemon's name before sending anything (ARCHITECTURE §4) |
| M2 | **Folder tree** (built 2026-12-22, waiting for live tests) | the account's remote folders read from Graph, kept in the state database and served over the daemon's D-Bus interface as the tree selective sync will use; `my-drive-cli folders` prints it; QuickXorHash implemented and tested; live tests against the test accounts passed. No file browser in the app: browsing files is the file manager's job |
| M3 | **Download sync** | one-way: the remote tree mirrored into a local folder, with the state database, atomic writes and resume after a restart |
| M4 | **Two-way sync** | local changes watched (inotify, with scans behind it) and uploaded (upload sessions for large files); renames and moves on both sides; deletes to recycle bin and trash; conflicts keep both; the safety limits; names Linux allows and OneDrive does not reported |
| M5 | **Selective sync** | choose which folders come down; unchecking one removes the local copy (to the trash) and stops syncing it |
| M6 | **Background** | the daemon starts with the session (systemd user unit, Background portal), the tray icon where the desktop has one, pause and resume, notifications when needed, metered network and sleep handled; the CLI with device code sign-in for sessions without a desktop; "Save diagnostics" |
| R1 | **Release 0.1** | Flatpak on Flathub, .rpm and .deb; a guide to what is and is not safe yet |

**M0, done 2026-12-15.** CI is green on Debian 13 (Qt 6.8) and Fedora 45 (Qt 6.12). The window ran on
KDE Plasma 6.8 (Wayland and X11, the owner's machine) and, through `tools/desktop-tests`, on GNOME
Shell 51 and KWin 6.8 with real key events, light and dark, plus systemd with dbus-broker
(activation through the unit, failed start, restart rules). On the owner's own Plasma 6.8 session
the open window followed a live light/dark switch and a change of the general font size (the
container's portal cannot show either). Still to check by hand, none of which holds M0: a screen
reader (Orca) on the connection pages, and X11 on GNOME.

**M1, in progress; waiting for live tests.** The provider half is built (2026-12-15):
`crates/onedrive` signs in with PKCE through the browser and a loopback listener and with a device
code, refreshes and rotates tokens, and reads the account's canonical identity and quota
(ARCHITECTURE §5, "The sign-in code"); its unit, property and fake-server tests pass and its two
fuzz targets ran. The code review's and the security review's findings are fixed, each with a
regression test (2026-12-15; ARCHITECTURE §5 notes each correction). Its live tests
(`crates/onedrive/tests/live.rs`) are written and wait for the test accounts; they also have to
confirm what `/me/drive` answers for a work user without a OneDrive. M1 is not done before they
pass, the daemon, the window and the Secret Service store are wired, and the app ran on GNOME and
KDE Plasma.

The owner check is built (2026-12-15): the window checks with systemd that the owner of the
daemon's name is the installed `my-drived.service` before it sends anything, sends every call to
that checked owner only, checks again when the owner changes, and shows DESIGN §4.5's "Not our
service" page with the reason when the check fails (ARCHITECTURE §4, "Trusting the name's
owner"). Tested with unit, property and private-bus tests against a fake systemd, and in the
systemd container against the real one (35 checks: the packaged unit passes; a daemon started by
hand, a transient unit, a user's drop-in, a user's copy of the unit, a process moved into the
unit's cgroup and a user manager the system's systemd does not vouch for are refused). Both
reviews' findings are fixed, each with a regression test. Still to come
in M1: the dialog for calls the daemon refuses with `NotAllowed`; the
daemon's own checks of its callers are built (below); the Flatpak handshake comes with the
Flatpak.

The platform half is built (2026-12-15): `crates/secrets` keeps refresh tokens in the Secret
Service only, over an encrypted session, and tells the daemon apart every state DESIGN shows (no
store, no keyring, locked, unlock dismissed, timed out); `crates/desktop` opens the sign-in address
through the OpenURI portal, or `xdg-open` when no portal answers (ARCHITECTURE §4, §8). Tested
against real GNOME Keyring (48.0 on Debian 13, 51.1 on Fedora 45), a fake Secret Service for what
GNOME Keyring cannot show, and the real portal under GNOME Shell and KWin; both reviews' findings
are fixed. KWallet and KeePassXC are still to be tried by hand.

The daemon half is built (2026-12-15, reviewed; waiting for live tests): the daemon runs the
core (`crates/core`) behind the M1 interface (ARCHITECTURE §4, "The interface in M1"): accounts
kept in `$XDG_STATE_HOME/my-drive/accounts.json` (never a token), sign-in with the store made
ready first and every failure mapped to DESIGN §7.3's codes, signing in again as the same account
only, each account's identity checked before its token is used, rotated tokens stored per account,
the storage refreshed as DESIGN §5.5 says, sign-out with `refuse` and `defer` and a deletion queue
that survives restarts; and the daemon's own checks of its callers (own-only calls refused with
`NotAllowed` for other programs). Tested with unit and property tests, crash tests of the account
file, integration tests against a real GNOME Keyring and a fake Microsoft on private buses, and in
the systemd container (39 checks: under the unit's sandbox the core answers, reaches the Secret
Service and refuses `BeginSignIn` from `busctl`). The code and security reviews' findings are
fixed, each with a test (2026-12-15): a keyring that is not open is never taken for one without
the sign-in, every answer that ends a session signs the account out with its own reason, work the
user did not start never prompts, a rotated token is stored only after its session's identity
check, sign-out cannot race a rotation or a sign-in again, the account file refuses unknown
fields and keeps what it drops, a newer account file exits with status 4 (not restarted), and
`CheckNow` cannot make the daemon ask Microsoft or the store in a loop. A second review's
findings are fixed too, each with a test (2026-12-22, ARCHITECTURE §4 and §8): a sign-out that
finds nothing keeps the deletion queued, one undeletable sign-in holds up no other, several
changes of client id cut short lose none of the ids, files set aside are few and kept a month, and
the window can ask for an account's problem (`AccountProblem`). A third review's too (2026-12-22):
a store's prompt accepted after the sign-out leaves no sign-in behind, no queued deletion ends by
age or clock, the user's own work never waits behind a background prompt, error details are
tidied wherever they are built, and the call that starts the daemon is never lost on a busy
machine. Still to come in M1: the window's pages on this
interface, the live tests against the test accounts, and the app on GNOME and KDE Plasma.

**M2, built, waiting for live tests.** QuickXorHash is implemented and tested (2026-12-15, ARCHITECTURE §5):
`crates/onedrive` hashes content in pieces of any size and files through a bounded buffer, and
reads and writes Graph's `quickXorHash` text. It agrees with a port of Microsoft's reference C#,
a naive bit-by-bit implementation and rclone's 70 published vectors; our own vectors (around the
20-byte width and the 160-byte period, 1 MiB, and a 5 GiB stream whose length passes 32 bits) are
pinned from the two slow implementations; property tests and the `quickxor` fuzz target split
the content every way. In a release build on the owner's machine it hashes about 30 GB/s from
memory and 14 to 23 GB/s from a file in the page cache, so reading the file, not the hash, sets
the pace. Still to check live: Graph's `quickXorHash` for files on the test accounts against
ours, which needs the first content call (download or upload), so it waits for the test accounts
and that call.

The state database is built (2026-12-15, ARCHITECTURE §6, "The state database"): `crates/state`
keeps each account's remote tree in SQLite, applies Graph's delta page by page, each page with its
link in one transaction, handles restarts and resyncs (recording why a resync happened until the
engine has reconciled it), serves the folder tree selective sync shows (subfolders with what each
holds, lookups by id and path, the summary) and stores the exclusions, with the sync roots and base
tables M3 and M4 build on. An unreadable database is set aside, never deleted or silently reset.
Tested with scripted scenarios, property tests against a model drive (10,000 cases; they found a
deleted folder's tombstone arriving before a move out of it, now handled), a writer killed at
random moments, corruption, permission and migration tests, and the `delta_sequence` fuzz target.
The daemon applies Graph's delta to it (below); the live tests are still to come.

The provider side of the folder tree is built (2026-12-15, waiting for live tests; ARCHITECTURE
§5, "Reading the drive"): `crates/onedrive` reads the drive's delta and a folder's children page
by page from `/drives/{drive-id}`, with `$select` and `$top`, into typed items (id, name, parent,
kind with the file's hash, a folder's child count, packages and shortcuts to shared items, size,
tags and times), follows only Graph's own paging links, and turns an expired delta link into a
typed resync (apply or upload differences), never an empty drive. Pages are capped and taken
whole or refused whole; ids, names and drives are checked. Tested with unit and property tests
(paging assembly, every address on Graph, the timestamp reader against an independent day count),
hand-written fixtures of both drive types against the fake server (paging, changes, deleted items
of each shape, the three resyncs, throttling, the `401` refresh, links off Graph, escaped ids,
refused pages), and the `drive_items` fuzz target. Its live tests
(`live_delta_enumerates_the_whole_drive`, `live_root_children_agree_with_delta`) are written and
wait for the test accounts; they also settle what ARCHITECTURE §5 lists under "Checked live".
The daemon reads them into the state database (below).

Both were reviewed again and hardened on 2026-12-22 (ARCHITECTURE §5 and §6, the points of that
date), waiting for live tests: an item with an unusable name or parent is reported and no longer
stops the account; a refused link, a sequence that never ends and a changed root id each have a
way out that deletes nothing; error answers are capped and never hide their status; the tree says
when it is settled, which an abandoned change sequence had hidden; absurd sizes no longer break the
listings; and every read sees one state. **Live checks added:** a shared folder added by hand to
the personal test account, listed with and without `Prefer: Include-Feature=AddToOneDrive`
(`live_added_shared_folders_with_and_without_the_header`); a Personal Vault in the same account,
which `live_root_children_agree_with_delta` allows and counts.

A review the same day found that not ready; its findings are fixed, each with a test, and wait for
the live tests too: walks of the tree no longer read the whole drive for each folder; an unreadable
database can be replaced without the loss ever going unnoticed; what the provider only left out is
not acted on before the drive, asked for the item by its id, says that it is gone; a folder that
comes back is listed in full; one ladder leads out of every failure of the change feed; the engine
can plan only through `SettledTree`; one process works on a database at a time, and
`Store::delete` removes an account's.
**For the core and the daemon:** keep each account's `DatabaseId` and give it to `Store::open`; tell
the user about `Replaced`, `Lost` and `Exchanged`; call `Store::delete` when an account is removed;
keep the `Outline` by revision and work it out off the D-Bus thread; ask the drive about
`SettledTree::questions` by id and give what it says to `Store::record_answers`, all of it in one
call, with the change feed waiting meanwhile, and again until there are no questions left; call
`Store::remove_drive` for a drive that was replaced and has no folder. All of it is done
(2026-12-22, `crates/core`, ARCHITECTURE §4, "The folder tree in M2"). **Live
check added:** what delta lists when a folder is restored from the recycle bin, on both drive types.

The daemon and the command line are built (2026-12-22, waiting for live tests; ARCHITECTURE §4, "The
folder tree in M2"): `crates/core` runs the change feed of every account into its state database,
with the way out of each failure, rests, sign-out and shutdown at any step, and the databases'
identities in the account file (format 3); the tree, its totals, the items that can't be synced
and the excluded folders are on D-Bus; `my-drive-cli accounts` and `folders` print them, in text
or JSON. Tested against a fake Microsoft (paging, resync, refused pages, restart in mid-sequence,
sign-out during a fetch, databases lost, replaced and newer, large folders) and the CLI as a
program on a private bus. **Still to do before the first release:** the window's wording for the
new states; a rest after a given-up feed ends with a
restart; shell completions.

**M3, begun: downloads** (2026-12-22, waiting for live tests; ARCHITECTURE §5, "Downloads" and "One
item by id"): `crates/onedrive` fetches a file's content with resume, checked by size and
QuickXorHash, and asks for one item by id with proof when it is gone. It takes content from a redirect
and from Graph itself, which work and school drives change to **on 1 April 2027**; the second form is
tested against a fake only. **Still to do:** the engine's duties for files served otherwise than
described and its limit of restarts; to be seen live, what Graph answers for an item in a locked
Personal Vault and for one whose permission was taken away. The live tests need a few files
in each test account (an Office file and a Live Photo among them), and the id of one deleted by
hand in `MY_DRIVE_LIVE_DELETED_ITEM`.

**M4, begun: the provider's writing side** (2026-12-22, waiting for live tests; ARCHITECTURE §5,
"Writing to the drive"): `crates/onedrive` creates folders, uploads with sessions that go on after a
restart, renames, moves, sets times and deletes to the recycle bin, each only for the version we
knew and each safe to repeat after a lost answer; and checks names against OneDrive's rules. One
review the same day; its findings are fixed, each with a test. **Still to do:** the engine; the upload
address and its `UploadRecord` in the state database; the base's two contents for a file the service
altered.

**M4, a job of its own: a SharePoint token for uploads, before 1 April 2027** (built in
`crates/onedrive` 2026-12-22, waiting for live tests and for the owner's step below; ARCHITECTURE §5, "A
token for SharePoint's upload addresses"). Until both are done, an organisation whose addresses carry no
`tempauth` gets files up to 250 MB only; larger ones are an error that says why.
- **What the owner does:** in the Entra admin centre, App registrations, my-drive, API permissions, Add a
  permission, SharePoint, Delegated permissions, `MyFiles.Write`, Add. Note what the column "Admin consent
  required" says for it. Nothing else, and nobody who is signed in notices: a registration only lists
  what may be asked for.
- **What works then without a change in the code:** organisations whose administrator approves
  my-drive for everyone; its uploads get their token from the sign-in they have.
- **What then changes in the code:** somebody has to ask the user, which only a page of Microsoft's can. The
  sign-in gets one more scope, `https://{host}/MyFiles.Write`, for work and school accounts only. A first
  sign-in knows neither the kind of account nor the host, so it is a second step: after
  `upload_consent_missing` the core offers it, with the host from the drive's `webUrl`, as a sign-in as the
  same account (`/authorize` takes scopes of several resources; the code is exchanged for Graph's as
  now). With it come the texts for the four `upload_…` codes in DESIGN. When the column says "Yes",
  users cannot agree themselves, and the step is the administrator's approval page instead.
- **People with a client id of their own** add the same permission to their registration.
- **Not verified,** no page of Microsoft's says it: that upload sessions accept `MyFiles.Write` (the
  [file picker page](https://learn.microsoft.com/onedrive/developer/controls/file-pickers/) lists it for
  writing to a user's OneDrive; sites may want `AllSites.Write`); whether it needs an administrator;
  whether personal drives change too (the announcement does not name them; they get no token); and, by
  running it, that one refresh token serves both resources (one page says so, the
  [code flow's](https://learn.microsoft.com/entra/identity-platform/v2-oauth2-auth-code-flow) table asks for
  a subset of the first request's scopes). The
  live test `live_an_upload_address_without_tempauth_opens_with_sharepoints_token` answers the first and the last with
  today's service, by taking `tempauth` out of an address.

**M3, begun: the user's files** (2026-12-22, waiting for live tests with the engine; ARCHITECTURE §6,
"The user's files"): `crates/local` checks a sync root, scans it, and writes, moves and trashes in it, each
step only when the disk still shows what was expected. Two reviews, for lost files and for security;
their findings are fixed, each with a test. Run on ext4, XFS, Btrfs, F2FS and tmpfs in a virtual machine,
with full and failing disks and power cuts (`tools/local-tests/run.sh`, not part of CI). **Still to do:**
moving a sync root, and the Trash portal for the Flatpak.

The watcher for M4 is built (2026-12-22; ARCHITECTURE §6, "Watching the local side"): `crates/watch`
tells the engine where to look again. Tested with scenarios, property tests on a real folder, a real
queue overflow, limits and lost permissions simulated, and real mounts in a user namespace. The
engine uses it to know when to look; its live tests come with the engine's.

**M3 and M4, begun: the planner** (2026-12-22, waiting for live tests with the engine; ARCHITECTURE §6,
"The plan"): `crates/sync` compares the three trees and gives the steps, the checks each makes right
before it acts, the questions, the safety stops and the reports. A table of cases and a simulation with
crashes and stale observations test it. **Still to do:** the steps
that change the drive (M4, in the engine); less memory for the trees, 440 to 680 MiB at 500,000 items.

**M3, begun: the engine** (2026-12-22, waiting for live tests; ARCHITECTURE §6, "The engine"):
`crates/engine` runs the plans of one root, download only: cycles on a thread of its own, recovery,
resumed downloads, waiting, issues, safety stops, and one value with everything there is to show.
Tested on a real folder and a real database, with a crash, a failure and a refusal at every step, with
random courses on both sides, and over HTTP against the fake Graph. **Still to do:** the daemon has to
host it (`crates/core`: the feed takes `Database::feed_turn`); for M4 the steps that change the drive, a base made while only downloading merged
afresh, and scans of the reported folders alone.

**Recorded for M3 and M4** (ARCHITECTURE §5 and §6): plan only against a settled tree and act on an
absence only when `fate` says `Gone`, and look at everything the base has in a folder before it goes
to the trash; after a resync
match missing and new items by path and hash before planning, and carry exclusions and sync roots
over by path; hold back unusable items and what is below them, never delete them; check the name
and parent an upload returns, with live uploads of names like `v1.0.0`; report a local name that
collides with the Personal Vault.

## Phase 2: Google Drive

Drive API v3 as a second `Remote`; Google Docs, Sheets and Slides as link files; several accounts
of different providers side by side.

## Phase 3: files on demand

A FUSE file system in the native packages. "Always keep on this device" and "free up space" per
file and folder.

## Phase 4: more

OneDrive shared folders and SharePoint libraries, Dropbox, Box, Nextcloud/WebDAV; sharing links from
the app.

## Decisions still to make

Taken in the project by industry standards and ease of use, recorded in `docs/DESIGN.md`, without
waiting for the owner (CLAUDE.md, "How to work"), except where money or the owner's accounts are
involved.

- **Google's scope** (phase 2): full `drive` (restricted: verification and a yearly security
  assessment) or `drive.file` (no assessment, but the app only sees files it created or the user
  picked). Users can always bring their own client id (ARCHITECTURE §5).
- **Google's installed-app client secret** (before phase 2): Google's desktop OAuth clients send a
  `client_secret` with the token request even with PKCE, and Google documents it as not
  confidential. Shipping it means wording the "no client secret" rule as "no confidential secret".
  GitHub's secret scanning recognises these (`GOCSPX-…`) and push protection blocks them on this
  public repository, so the decision also says how: a recorded bypass with its reason, or injected
  at build time. Either way it never appears in logs.
- **Servers with nobody logged in**: syncing there needs a second token store besides the Secret
  Service (for example `systemd-creds`, sealed with TPM2 or the host key), which the "Secret Service
  only" rule forbids today (ARCHITECTURE §8).
- **The owner check without a systemd user manager** (before M6/R1, with the Flatpak): a
  distribution without systemd, or a session without its user manager, is refused today (the check
  fails closed). The security review proposed a weaker check there (same uid, a `ProcessFD`, a
  single `NSpid` entry, no confining snap or AppArmor label, and the window saying a weaker check
  was used); it is adopted only once it has been proven against a real Flatpak squatter started
  with `--own-name` (ARCHITECTURE §4, "Without a systemd user manager").
- **File manager integration** (phase 4 or later): sync status emblems and "Share link" in
  Nautilus, Dolphin and others need one plug-in per file manager, which the "no desktop
  dependencies" rule forbids today. A decision for the owner if users ask for it.

## A visible screen for the tests

To do before the next build (the owner's rule, 2026-12-25; `CLAUDE.md`, "On the computer's own screen").
With `MY_DRIVE_TEST_SCREEN=visible` every test that opens the window shows it on the desktop, isolated as
before; without it, as in CI, all stays hidden. Hidden today, each to obey the switch:

- `app/qml-tests/tests/qml.rs` (`-platform offscreen`), `app/tests/window.rs`, `qt_messages.rs` and
  `single_instance.rs` (`QT_QPA_PLATFORM=offscreen`): one nested compositor as a window on the desktop, so
  that their focus, keys and sizes don't depend on the owner's other windows.
- `tools/desktop-tests`: KWin (`--virtual`), GNOME Shell (`--headless`), X11 (Xvfb) and the systemd
  checks (`offscreen`) in containers. They need the desktop's Wayland socket and nothing else of the
  session. How GNOME Shell and the X server are shown nested is to be checked at their source.
- `packaging/tests/installed_checks.py` and `flatpak_checks.py` (`offscreen`).

## Small points to close before the first release

Findings of the reviews that lose no file, leak nothing and crash nothing (CLAUDE.md, "Check what
changed, once"). They are closed together before the first release.

- **A late prompt of a cancelled sign-in** (2026-12-22): the store's prompt for a sign-in with
  another client id, accepted long after the user cancelled, can overwrite a newer stored sign-in.
  The account then shows as signed out; signing in again repairs it.
- **A stall seen once** (2026-12-22): a window took over 30 s to start in one of 20 loaded test runs
  and never again in thousands. The cause is unknown; the test now records the threads' state.
- **`ListRemoteFolders` waits for the totals** (2026-12-22), once after each change of the tree: 0.13 s
  measured at 500,000 items, longer on a slow disk. It could answer the names at once and the sizes
  when they are ready.
- **State databases without an account** (2026-12-22): when the account file is unreadable and set
  aside, its accounts' databases stay in the state folder for good; delete them once the copy set
  aside has gone, never before.
- **Autostart asked, then the daemon quit** (2026-12-22): a later "Allow" is not learned, so the stored
  value says off while the autostart entry exists. When the daemon is wired: store "asked, not
  answered" and don't show it as a certain "off" (`crates/desktop/src/autostart.rs`).
- **A portal replaced during a call** (2026-12-22): the answer is waited for until the limit, since the
  successor never gives it; answer `TimedOut` when the owner changed (`portal.rs`).
- **Back-off of the tray and the network** (2026-12-22) is not reset for a new owner of the name, so its
  second try can take up to 5 minutes (`tray/mod.rs`, `network.rs`).
- **The window's account screens** (2026-12-22, `app/`):
  - "my-drive" can break at its hyphen in titles and texts ("my-" / "drive's").
  - In a short window the row that **Advanced** opens in Settings can be below the edge; Tab or
    scrolling brings it into view, but it does not scroll by itself.
  - At 640×480 a toast briefly covers part of the Storage card.
  - An account that is not read yet has no header buttons, so F6 finds nothing on its page.
  - A storage read without an answer leaves the Storage card out, without a word.
  - After `AccountStatus` from a daemon of another version (`Unsupported`), the header has no state.
  - `app/tests/support/late_object_server.rs` repeats code of `crates/ipc/tests/start_race.rs`; move
    it to `crates/test-bus`.

## Things the owner has to do by hand

- ~~Register this app's own Entra app registration~~: done 2026-12-15, client id
  `ad35f57e-d23f-4a68-a1fb-42d6b1c559c8`, redirect `http://localhost`, public client flows allowed
  (ARCHITECTURE §5). It is in the source as `BUILTIN_CLIENT_ID` (`crates/onedrive`).
- Work and school sign-in: by Microsoft's default, users may not consent to an unverified
  multi-tenant app, and `Files.ReadWrite.All` often needs an administrator's consent even for a
  verified one. Publisher verification needs a Microsoft AI Cloud Partner Program account, which as
  far as we know is open only to organisations with a verified domain, so it may not be possible
  for this project. Until then work and school users need their administrator's consent or their
  own client id (ARCHITECTURE §5).
- Create OneDrive test accounts (one personal, one work or school) for the integration tests.
- Before the first release (`packaging/README.md`, "Releasing"): make the GitHub environment
  `release`, protect the `v*` tags and set the variable `RELEASES_ENABLED`; decide whether .rpm and
  .deb also come from a repository that updates them (COPR, openSUSE Build Service, a PPA), which
  needs an account and a signing key in your name; submit the Flatpak to Flathub.
