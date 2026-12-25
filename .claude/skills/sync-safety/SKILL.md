---
name: sync-safety
description: The invariants of my-drive's sync engine and how to prove a change keeps them. Read before any change to crates/sync, crates/state or crates/local.
---

# Sync safety

## Invariants (must hold after every change)
1. **No content is lost.** Every version of a file that existed on either side after the last
   successful sync still exists somewhere: in place, as a conflict copy, in the provider's recycle
   bin or in the system trash.
2. **Deletes are never final.** The engine never unlinks a user's file and never calls a permanent
   delete on the provider. When the trash refuses a file, it stays where it is and the user is told.
   Right before replacing or trashing, the target is checked again against the base; a file
   changed since the scan turns the step into a conflict, never into a loss.
3. **Compare with the base.** Decisions compare each side with the last synced state, never the two
   sides directly. Unknown base means "both changed": keep both.
4. **Identity by id.** Remote items by provider id, local files by (file system id, inode, birth
   time) as ARCHITECTURE §6 says; renames and moves are renames and moves, and an editor's save by
   rename is an edit.
5. **Mass changes stop.** A plan deleting more than the safety threshold (deletions not proven yet
   count), or a side that suddenly looks empty, pauses and asks the user instead of acting. Moves do
   not count: they lose nothing (ARCHITECTURE §6).
6. **Atomic and resumable.** Downloads land in a temporary file and are renamed after the hash
   matches; every plan step is recorded before it runs; a crash at any point resumes or rolls back.
7. **Convergence.** With no new changes, a second sync cycle plans nothing.
8. **Inside the root, always.** Every file operation is relative to the sync root's fd and resolves
   no symbolic link; no remote name can reach outside the root; a sync root never sits in or over
   configuration, autostart or key folders (ARCHITECTURE §6).
9. **One root, one drive.** A sync root is compared only with the drive it was bound to: signing in
   again as another account is refused, and a folder whose identity does not match the stored root
   starts a fresh base and is merged (nothing deleted, differences kept as conflicts).
10. **Excluding a folder removes only what OneDrive has.** It trashes a local item only when its
    remote copy matches by hash, checked right before; local-only items stay and are reported. A
    change waiting in an Undo window is cancelled, never committed, when the connection that made
    it drops, the daemon stops or the account signs out; a grace period of zero applies at once.
11. **Ignoring is never a deletion.** A newly skipped item leaves the base on both sides; nothing is
    deleted anywhere. Items that come back when the pattern is removed are matched by hash, so
    identical files are linked again without conflict copies. The engine unlinks only its own
    recorded temporary files whose identity still matches.
12. **Approvals cover what was shown.** Approving a safety stop covers only the items listed under
    its id; resolving a conflict is checked against its generation when the Undo window ends.

## How to prove it
- A scripted scenario test for each behaviour, against the in-memory fake remote and a temporary
  folder: edit vs. edit, edit vs. delete, rename vs. edit, move into a deleted folder, case-only
  rename, names one side forbids, offline edits, a crash between every two plan steps; and what
  Linux allows and providers do not (names that are not UTF-8, names differing only in case,
  OneDrive's forbidden names and characters, symbolic links, FIFOs) and the reverse (remote names
  over 255 bytes, paths over `PATH_MAX`); an inotify queue overflow; a reused inode; hard links; an
  editor's save by rename; a reboot that renumbers devices; a trash that refuses; the sync folder
  unmounted; a save between the scan and a replacement or a trashing; a folder swapped for a
  symbolic link before a write; remote names `.`, `..`, empty or holding `/`; signing in again as
  another account; a missing root located as a different folder (an old backup) or downloaded
  again while the disk is unmounted; excluding a folder that holds skipped, linked or unuploaded
  files; an Undo window interrupted by a quit or a sign-out; moving a root across Btrfs
  subvolumes; a pattern added that matches synced files; a remote file named like our temporary
  files; a pattern removed again over thousands of identical files (no conflict copies); a safety
  stop that grows between showing and approving; a conflict copy edited during its
  Undo window; a chosen folder swapped between the check and its use.
- Property tests: random operations on both sides, then sync, then check invariants 1, 2 and 7.
  Agents write them and run nothing; the main session runs them in the build, and with
  `PROPTEST_CASES=10000` at the end of the milestone (`CLAUDE.md`, "Write first, build once").
- Never test against an account that holds real files.
