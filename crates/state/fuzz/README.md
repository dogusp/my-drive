# Fuzz target of `my-drive-state`

| Target | Input |
| --- | --- |
| `delta_sequence` | delta-shaped calls on a state database: Graph's change feed as the provider hands it over (entries present and deleted, page and sequence ends), with restarts, resyncs, stale cursors and selective-sync exclusions between them |

Six bytes make one step (`src/fuzzing.rs` says how they are read). Besides not panicking, the
target checks after every step that a refused page changed nothing and that the tree's readers
keep their rules: every walk ends, an item has a path exactly when it is reachable from the root
and that path finds it, and every folder listing adds up.

Run from this folder, with the nightly toolchain and `cargo-fuzz`, building into the
repository's `target/`:

```bash
cargo +nightly fuzz run delta_sequence --target-dir ../../../target/fuzz -- -max_total_time=120
```

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same entry point (`my_drive_state::fuzzing::delta_sequence`) also runs under `proptest`
in `../tests/fuzz_entry_points.rs`, which `cargo test` does run.
