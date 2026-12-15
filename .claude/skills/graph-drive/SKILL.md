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

## Changes
- `GET /me/drive/root/delta`, follow `@odata.nextLink` to the end, keep `@odata.deltaLink`.
- An item with a `deleted` facet is gone remotely; personal and work drives report deletions
  differently (work drives may omit names): match by item id, never by name.
- An expired cursor (`410 Gone`, resync required) means a full re-enumeration compared against the
  base tree; it never deletes anything locally by itself.

## Content
- Download: `GET /me/drive/items/{id}/content` (follows a redirect to a pre-authenticated URL);
  ranged requests for resume.
- Upload: small files with `PUT /me/drive/items/{parent-id}:/{name}:/content`; large ones with
  `createUploadSession`, chunks a multiple of 320 KiB, resumable after restart.
- Conflicts on upload: `@microsoft.graph.conflictBehavior` = `fail`, then the engine decides.
- Hash: `quickXorHash` (implemented and tested in `crates/onedrive`).

## Limits and errors
`429`/`503`: wait `Retry-After`, back off with jitter, cap concurrency per account; `401`: refresh
once, then ask the user to sign in again; typed errors, never raw JSON to the user.

## Google Drive (phase 2)
Drive API v3: `changes.getStartPageToken` / `changes.list`, resumable uploads, `md5Checksum`;
Google Docs, Sheets and Slides have no content and appear as link files.
