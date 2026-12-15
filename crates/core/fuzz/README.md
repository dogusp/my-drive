# Fuzz target of `my-drive-core`

| Target | Input |
| --- | --- |
| `account_file` | the account file, `$XDG_STATE_HOME/my-drive/accounts.json`, which the daemon reads at every start |

Besides not panicking, the target checks a promise: whatever the parser reads, written again and
read back, is the same and needs no cleaning.

Run from this folder, with the nightly toolchain and `cargo-fuzz`:

```bash
cargo +nightly fuzz run account_file -- -max_total_time=120
```

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same entry point (`my_drive_core::fuzzing`) also runs under `proptest` in
`../tests/fuzz_entry_points.rs`, which `cargo test` does run.
