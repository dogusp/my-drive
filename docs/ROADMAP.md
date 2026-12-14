# Roadmap

Each milestone ends with something that runs. A milestone is done when it works on Linux and
Windows (macOS as soon as CI covers it), its tests pass in CI, and this file says so.

## Phase 1: OneDrive, a synced folder

| # | Milestone | Done when |
| --- | --- | --- |
| M0 | **Skeleton** | Cargo workspace and `app/` build; a Qt Quick window opens from Rust through `cxx-qt` on Linux, Windows and macOS; CI runs fmt, clippy and tests on all three |
| M1 | **Sign-in** | add and remove OneDrive accounts (personal, work, school); refresh token in the OS credential store; quota shown |
| M2 | **Browse** | the account's files listed in the app from Graph, no sync yet; QuickXorHash implemented and tested |
| M3 | **Download sync** | one-way: the remote tree mirrored into a local folder, with the state database, atomic writes and resume after a restart |
| M4 | **Two-way sync** | local changes watched and uploaded (upload sessions for large files); renames and moves on both sides; deletes to recycle bin and trash; conflicts keep both; the safety limits |
| M5 | **Selective sync** | choose which folders come down; unchecking one removes the local copy (to the trash) and stops syncing it |
| M6 | **Background** | runs without a window, starts with the session (Background portal, Windows autostart, macOS login item), pause and resume, a status window and notifications when needed |
| R1 | **Release 0.1** | Flatpak on Flathub, Windows installer, macOS bundle; a guide to what is and is not safe yet |

## Phase 2: Google Drive

Drive API v3 as a second `Remote`; Google Docs, Sheets and Slides as link files; several accounts
of different providers side by side.

## Phase 3: files on demand

FUSE on Linux (native packages), the Cloud Files API on Windows, a File Provider extension on macOS.
"Always keep on this device" and "free up space" per file and folder.

## Phase 4: more

OneDrive shared folders and SharePoint libraries, Dropbox, Box, Nextcloud/WebDAV; sharing links from
the app.

## Open decisions (the owner's)

- **The look** of the app's windows: not drawn yet. Nothing visual is built before the owner picks.
- **Google's scope** (phase 2): full `drive` (restricted: verification and a yearly security
  assessment) or `drive.file` (no assessment, but the app only sees files it created or the user
  picked).
- **macOS signing**: Apple's developer account costs money every year, and the File Provider
  extension needs a signed app. Without it phase 3 on macOS waits. The project stays free either way.

## Things the owner has to do by hand

- Register the Entra app (the same registration as `my-mail` can serve both, or one each) and put
  its client id in the source.
- Create OneDrive test accounts (one personal, one work or school) for the integration tests.
