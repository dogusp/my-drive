# Fuzz targets of `my-drive-onedrive`

| Target | Input |
| --- | --- |
| `redirect_request` | the head of a request to the loopback sign-in listener |
| `microsoft_json` | any answer of Microsoft's token, device code and Graph endpoints, and ID tokens |
| `drive_items` | any delta or children page of Graph's drive items, read as a personal and as a work drive's, and any resync error; as text, a timestamp, a link and an item name; a page that parses is checked against what the parser guarantees (one root, never deleted, names and parents, links on Graph) |
| `download_answers` | a download's `Content-Range`, `ETag` and address, and Graph's answer for one item; what is accepted is checked against its rule |
| `upload_answers` | an upload session, its state and its address, and the names OneDrive takes; what is accepted is checked against its rule |
| `quickxor` | any content, hashed in one piece and in pieces it chooses, checked against the port of Microsoft's C# and the naive QuickXorHash; and as text, a hash `quickXorHash` might hold |

Run from this folder, with the nightly toolchain and `cargo-fuzz`:

```bash
cargo +nightly fuzz run redirect_request -- -max_total_time=120
cargo +nightly fuzz run microsoft_json -- -max_total_time=120
cargo +nightly fuzz run quickxor -- -max_total_time=120
cargo +nightly fuzz run download_answers -- -max_total_time=120
cargo +nightly fuzz run upload_answers -- -max_total_time=120
cargo +nightly fuzz run drive_items corpus/drive_items seeds/drive_items -- -max_total_time=120
```

`drive_items` also reads `seeds/drive_items/` (new inputs go to the first folder, `corpus/`): the delta and children fixtures of
`../tests/fixtures/` with their links on `graph.microsoft.com`, so the fuzzer begins from Graph's
real shapes. (The `corpus/` it grows is not kept in the repository.)

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same entry points (`my_drive_onedrive::fuzzing`) also run under `proptest` in
`../tests/fuzz_entry_points.rs` and `../tests/quickxor.rs`, which `cargo test` does run.
