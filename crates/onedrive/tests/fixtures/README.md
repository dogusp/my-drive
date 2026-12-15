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
