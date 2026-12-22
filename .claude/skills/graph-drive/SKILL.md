---
name: graph-drive
description: Microsoft Graph for OneDrive in my-drive (and notes for Google Drive): sign-in, scopes, delta, downloads, uploads, hashes, throttling, errors. Read before writing or changing any provider call.
---

# Microsoft Graph: OneDrive

The contract is Microsoft's documentation (https://learn.microsoft.com/graph/api/resources/onedrive);
ARCHITECTURE §5 has the design. Check the documentation page of every endpoint you use.

## Sign-in
Authority `https://login.microsoftonline.com/common/oauth2/v2.0/`, authorisation code + PKCE,
public client, loopback redirect; the device code flow for the CLI without a browser. Scopes:
`openid profile offline_access User.Read Files.ReadWrite.All` (`openid` for the ID token's `tid`,
`profile` for its `oid`; `SCOPES` in `crates/onedrive`). The client id is ours by default or the
user's own (an advanced setting, ARCHITECTURE §5); both go through the same code. Throttling is
per account and per sign-in attempt; a `Retry-After` longer than five minutes is returned to the
caller as `Throttled`, never slept on.

## Reading the drive (ARCHITECTURE §5, "Reading the drive")
- `Graph::delta_page(drive, DeltaFrom::Start | Link)` = `GET /drives/{drive-id}/root/delta`;
  `Graph::children_page(drive, ChildrenFrom::Root | Folder | Link)` = `…/children`. Always
  `/drives/{drive-id}` (the bound drive), never `/me/drive`; ids percent-encoded as one segment.
- `$select` only the fields used, `$top=200`; Graph keeps the query in its links. Follow
  `@odata.nextLink` to the page with `@odata.deltaLink`, store each page with its link; links
  are followed only on `https://graph.microsoft.com/v1.0/` and never logged.
- Pages are capped (8 MiB, 5,000 items) and taken whole or refused whole (`InvalidResponse`):
  never drop one item, since an unlisted item looks deleted after a full enumeration. Refused only
  for an invalid id, a root of another drive, a page that ends with two roots or the root deleted,
  or bad links; `Store::recover` with `Failure::PageRefused` is the way on. A present item
  whose name or parent cannot be used, and any item of another drive, is `ItemChange::Unusable`:
  listed, reported, never synced, and it must not stop the others. A facet counts only when it is
  an object (`"deleted": false` deletes nothing). Unknown fields are ignored; malformed optional fields and a
  deleted item's bad parent are absent; the root's name and parent are not checked.
- Deleted items have the `deleted` facet: work drives leave out the name, personal drives the
  size; both leave out `cTag`, and delta never has `parentReference.path`. Match by item id,
  never by name. The same id can appear twice: the last one counts.
- An expired cursor is `DeltaAnswer::Resync(ApplyDifferences | UploadDifferences |
  Unspecified)` (`410 Gone` or a resync code anywhere in the `innerError` chain): start a full
  enumeration and compare it with the base; it never deletes anything locally by itself. Asked for
  at `DeltaFrom::Start` it is `Error::Provider`, for later.
- `DeltaAnswer::LinkRefused` (`400`/`404` to a stored link, a stored link off Graph, a page that
  names itself as the next). Every failure of the feed goes to `Store::recover` with the cursor
  that failed; it says where to go on, or to give up for now. Only a `404` to
  `DeltaFrom::Start` means the drive is gone. `Store::apply_delta_page` stops a sequence that
  brings nothing new (`Error::Endless`), with the same way out.
- Error bodies are read to 64 KiB; a larger one counts as empty and the status still counts.
  No compression and no redirects.
- Known from public reports, not checked live (ARCHITECTURE §5, "Checked live"): Personal Vault in
  children but not in delta, added shared folders missing from delta, root ids that change,
  uploads of names like `v1.0.0` that create something else (check the returned name and parent).
  Not known at all: whether delta lists a restored folder alone or with what is in it; the state
  database then asks for a full enumeration (`Applied::relisting`).
- `remoteItem` items (shared folders added to the drive, shortcuts) are `ItemKind::Shortcut`:
  shown, never entered or synced before phase 4. No `Prefer` headers are sent.
- Fixtures: `tests/fixtures/delta-*`, `children-*` (`__GRAPH__` is the Graph base); tests in
  `tests/drive_items.rs`; fuzz target `drive_items`; live tests `live_delta_enumerates_the_whole_drive`,
  `live_root_children_agree_with_delta` and `live_added_shared_folders_with_and_without_the_header`.

## Content
- One item (2026-12-22): `Graph::item(&DriveId, &ItemId) -> Result<ItemAnswer, Error>`, `ItemAnswer::{Present,
  Unusable, Gone(GoneProof)}`. `Gone` only for a `404` with exactly `itemNotFound`, then a
  successful read of the drive's root (Graph has the same code for a missing drive), then the same `404` again; or a real
  `deleted` facet. Every other failure is an error: delete nothing. Unknown until live: a locked
  Personal Vault, a permission taken away. Never ask it about the root.
- Download (2026-12-22, ARCHITECTURE §5, "Downloads"): `PartialFile::open(std::fs::File)`, then
  `download(&graph, RemoteFile, progress, cancel)`; below it `Graph::download` with a `Partial` and any writer.
  `GET /drives/{drive-id}/items/{id}/content` gives a `302`, or the content itself (work and school drives from
  2027-04-01): both are taken. A redirect's address gets no `Authorization` and is never logged or
  stored; `https` on a public DNS name, no host list. `Range` goes there, and to `/content` only in the
  second form.
- Never join a range that does not prove its place: wrong `Content-Range`, another `ETag`, or no hash
  and no strong tag means asking for the whole content and comparing its start.
- `Ok` says what was checked (`Checked`). `Checked::AsServed` is a file Graph serves otherwise
  than it describes, twice the same (protected files, Live Photos): not hash-checked, and with duties
  for the engine (ARCHITECTURE). It needs a last change at least an hour
  before Graph's `Date`, and a hash other than `RemoteFile::held` (what we hold of an older version): a lagging
  host sends the old one. `ContentDiffers`: never write into place, never upload over it; `try_later`
  says whether to wait or to report.
  After an error only `can_continue()` decides; at most `MAX_RESTARTS` new starts for one version.
- Tests: `tests/downloads.rs` (with `tests/content_host`, a fake that cuts, stalls and lies; the property test runs the
  caller's whole protocol), `tests/item.rs`, fuzz target `download_answers`, live tests
  `live_downloads_match_graphs_hash_and_resume` and `live_one_item_is_there_or_gone`.
- Writing (2026-12-22, ARCHITECTURE §5, "Writing to the drive"): new things with
  `conflictBehavior=fail` (a `PUT`'s default is `replace`), everything else with `If-Match` (`cTag` for
  content, `eTag` for the rest), deletes with `DELETE` only (recycle bin), never `permanentDelete`.
- Never repeat a write whose answer was lost: make the same `Graph` call again, which looks first and
  answers `AlreadyThere`/`AlreadyGone`. Record the operation before sending it. `Err` means not known
  to be done; `Written::Refused(WriteRefusal)` is for the engine to act on.
- Upload: `start_upload`, store the `UploadUrl` with its `UploadRecord`, `continue_upload` (also after a
  restart; store the record again each time it is reported, before returning). `StartAgain`: forget the
  address. `Later` (locked, full): keep it. Every non-empty file; `upload_small` (up to 250 MB) only for
  empty files and after `NoSession`. A part answered `416` ends the session; never go on from where
  such a server says it stands. No `Authorization` to the address, which is a secret and goes to
  Microsoft's hosts only. The one exception: a work drive's `*.sharepoint.com` address without
  `tempauth`, or after its `401`, gets that host's own token (`src/sharepoint.rs`, `Graph::session_key`;
  `MyFiles.Write`, from the same refresh token, in memory only). Never Graph's token, never another host.
  `Error::UploadPermission` never ends the session. Every request to a session goes through
  `ask_session`, but the one that makes the file. Tests: `tests/sharepoint.rs`.
- The request that makes a file goes out through `http::send_once`, right after a look at the item and
  with the queue's permit held since before it. Never put a wait or a retry between the two. A rename's
  `PATCH` (`write_once`) follows the same rule after its look at the name. Work
  drives commit with an empty `POST` (`deferCommit`); personal drives do not, ARCHITECTURE says why.
- `Done`, `AlreadyThere` and `Altered` count as uploaded; `Misplaced` does not. For `Altered` the base
  gets the returned item as its remote side and the sent file as its local side. `Relocated::OtherContent`:
  record name and folder, never the content.
- `check_name` / `path_fits`: the names OneDrive refuses. Tests: `tests/writing.rs` with the stateful
  `tests/fake_drive` (loses answers, crashes, edits meanwhile), `tests/log_privacy_writing.rs`, fuzz
  target `upload_answers`, live tests `writing::…` in `tests/live/writing.rs`, in one folder of their own.
- Hash: `quickXorHash`, the only hash guaranteed on every drive type, and even it "if
  available": a missing hash is unknown, never equal or different. On items it is `FileHash`
  (`Known`, `Missing`, `Malformed`; only `Known` compares, a malformed one is logged with the
  id). `QuickXorHasher` / `QuickXorHash` in `crates/onedrive` (`src/quickxor.rs`); parse Graph's text with
  `QuickXorHash::parse`, hash files with `QuickXorHash::of_reader` inside `spawn_blocking`.
  Microsoft's reference C# is the definition; `tests/quickxor.rs` says how it is checked.

## Limits and errors
`429`/`503`: wait `Retry-After`, back off with jitter, cap concurrency per account; `401`: refresh
once, then ask the user to sign in again; typed errors, never raw JSON to the user.

## Google Drive (phase 2)
Drive API v3: `changes.getStartPageToken` / `changes.list`, resumable uploads, `md5Checksum`;
Google Docs, Sheets and Slides have no content and appear as link files.
