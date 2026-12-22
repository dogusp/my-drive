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
- Download: `GET /me/drive/items/{id}/content` (follows a redirect to a pre-authenticated URL);
  ranged requests for resume.
- Upload: small files with `PUT /me/drive/items/{parent-id}:/{name}:/content`; large ones with
  `createUploadSession`, chunks a multiple of 320 KiB, resumable after restart.
- Conflicts on upload: `@microsoft.graph.conflictBehavior` = `fail`, then the engine decides.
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
