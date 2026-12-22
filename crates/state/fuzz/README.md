# Fuzz target of `my-drive-state`

| Target | Input |
| --- | --- |
| `delta_sequence` | delta-shaped calls on a state database: Graph's change feed as the provider hands it over (entries present, unusable and deleted, page and sequence ends), with abandoned attempts, failures of every kind, resyncs, old cursors, answers about single items and selective-sync exclusions between them |

Six bytes make one step (`src/fuzzing.rs` says how they are read). Besides not panicking, the
target checks after every step that touched the database that a refused page changed nothing and
that the tree's readers keep their rules, against a plain model of the rows: every walk ends, an
item either has a path that finds it or is held back for a reason that is reported, every folder
listing adds up, and nothing that may still be there counts as gone.

All inputs of a process share one database in memory, emptied between them, because making one
takes longer than most inputs. 600 bytes (100 steps) are enough for every rule; longer inputs only
make each run slower.

Run from this folder, with the nightly toolchain and `cargo-fuzz`, building into the
repository's `target/`:

```bash
cargo +nightly fuzz run delta_sequence --target-dir ../../../target/fuzz -- -max_len=600 -max_total_time=120
```

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same entry point (`my_drive_state::fuzzing::delta_sequence`) also runs under `proptest`
in `../tests/fuzz_entry_points.rs`, which `cargo test` does run.
