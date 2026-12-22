# Fixtures

Answers of Microsoft's endpoints, written by hand from Microsoft's documented formats (Microsoft
identity platform: authorization code flow, device code flow, refresh, error responses; Microsoft
Graph: `user`, `drive`, `quota`, `organization`, error responses). No value in them came from a real
account: every id, name, address and token is a placeholder (`example.com`, `contoso.example`,
`11111111-2222-3333-4444-555555555555`, `fake-…`). The real constants are
`9188040d-6c67-4c5b-b112-36a304b66dad`, Microsoft's documented tenant of all personal accounts,
which no organisation owns, and my-drive's own public client id (`BUILTIN_CLIENT_ID`), which is in
the source anyway.

Personal ids are written the way Graph writes them at its least tidy (`me-personal.json` and
`drive-personal.json`: uppercase and without the leading zero), so the tests check that they are
put into canonical form.

`graph-error-403.json` (`accessDenied`) and `graph-error-400-no-licence.json` (`BadRequest`) are
what `/me/drive` is expected to answer for a work or school user without a OneDrive and for an
organisation without a SharePoint licence. Microsoft does not document either answer for this
case: the live tests against the work test account must confirm them, and these files change if
they differ.

`__ID_TOKEN__` is replaced by the tests with an ID token for the test's client id and tenant
(`tests/common/mod.rs`): its audience must be the client id, so it cannot be fixed here.

When the live tests run against the test accounts (`tests/live.rs`), compare these shapes with
what Microsoft sends and update them, scrubbed, when they differ.

`quickxor/rclone-vectors.txt` holds QuickXorHash test vectors from rclone: random content and
the hash rclone's Go port of Microsoft's C#, used against OneDrive since 2018, gives it.
Microsoft publishes the reference code but no vectors. The file is under rclone's MIT licence,
whose text its header carries word for word with the source file and commit. Nothing in it came
from an account.

`delta-*.json` and `children-*.json` are delta and children pages written from the shapes on
Microsoft's pages for `driveItem: delta`, `list children`, `driveItem`, `itemReference`,
`remoteItem` and the OneDrive error codes (read 2026-12-15), with the differences those pages
document: no `parentReference.path` in delta; on the work drive no `cTag` in delta and deleted
items without a name; on the personal drive deleted items without size or `cTag`. Personal ids
are `A1B2C3D4E5F6A7B!1nn` (the drive id at its least tidy, as above), work ids
`01AAAAAAAA…`, hashes valid base64 of made-up bytes, names invented. `__GRAPH__` is replaced
with the Graph base the test talks to (the fake server, or `https://graph.microsoft.com/v1.0/`),
so the paging links point at it. `delta-resync-*.json` are the `410 Gone` answers: Microsoft
documents the codes, not the whole body, so they follow Graph's general error shape with the
code in `innerError`; the parser looks for the codes anywhere in the chain. A copy of the
delta and children pages with the links on Graph seeds the `drive_items` fuzz target
(`../../fuzz/seeds/drive_items/`); regenerate it when these change.

`item-*.json` are single items (`driveItem: get`, read 2026-12-22) with the fields delta is asked
for. `graph-error-404-item.json` is the general error shape with the code Microsoft's error pages
give for a missing item (`itemNotFound`), and `graph-error-403-malware.json` the one for malware
(`malwareDetected`); the pages give the codes, not the status that goes with malware nor whole
bodies, so the live tests have to confirm the first, and nobody uploads malware for the second.
