# Fuzz targets of `my-drive-onedrive`

| Target | Input |
| --- | --- |
| `redirect_request` | the head of a request to the loopback sign-in listener |
| `microsoft_json` | any answer of Microsoft's token, device code and Graph endpoints, and ID tokens |

Run from this folder, with the nightly toolchain and `cargo-fuzz`:

```bash
cargo +nightly fuzz run redirect_request -- -max_total_time=120
cargo +nightly fuzz run microsoft_json -- -max_total_time=120
```

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same entry points (`my_drive_onedrive::fuzzing`) also run under `proptest` in
`../tests/fuzz_entry_points.rs`, which `cargo test` does run.
