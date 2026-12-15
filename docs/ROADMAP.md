# Roadmap

my-drive is a Linux app (ARCHITECTURE §1). Each milestone ends with something that runs. A
milestone is done when it works on Linux, on GNOME and KDE Plasma at least, its tests pass in CI,
and this file says so.

## Phase 1: OneDrive, a synced folder

| # | Milestone | Done when |
| --- | --- | --- |
| M0 | **Skeleton** (done 2026-12-15) | Cargo workspace builds; `my-drived` owns its D-Bus name and is started by D-Bus activation or by hand; `my-drive` opens a Qt Quick window through `cxx-qt` and shows the daemon's version over D-Bus; CI runs fmt, clippy and tests |
| M1 | **Sign-in** | add and remove OneDrive accounts (personal, work, school); refresh token in the Secret Service; quota shown; the window is a single instance (it owns `io.github.dogusp.MyDrive`) and remembers its size and maximised state (DESIGN §4.1); the window and CLI check who owns the daemon's name before sending anything (ARCHITECTURE §4) |
| M2 | **Folder tree** | the account's remote folders read from Graph, kept in the state database and served over the daemon's D-Bus interface as the tree selective sync will use; `my-drive-cli folders` prints it; QuickXorHash implemented and tested; live tests against the test accounts passed. No file browser in the app: browsing files is the file manager's job |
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
- **File manager integration** (phase 4 or later): sync status emblems and "Share link" in
  Nautilus, Dolphin and others need one plug-in per file manager, which the "no desktop
  dependencies" rule forbids today. A decision for the owner if users ask for it.

## Things the owner has to do by hand

- Register this app's own Entra app registration (multi-tenant and personal accounts, public client,
  redirect `http://127.0.0.1`, or `http://localhost` if Entra refuses it, public client flows
  allowed for the device code flow) and put its client id in the source.
- Work and school sign-in: by Microsoft's default, users may not consent to an unverified
  multi-tenant app, and `Files.ReadWrite.All` often needs an administrator's consent even for a
  verified one. Publisher verification needs a Microsoft AI Cloud Partner Program account, which as
  far as we know is open only to organisations with a verified domain, so it may not be possible
  for this project. Until then work and school users need their administrator's consent or their
  own client id (ARCHITECTURE §5).
- Create OneDrive test accounts (one personal, one work or school) for the integration tests.
