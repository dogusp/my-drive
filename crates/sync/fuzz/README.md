# Fuzz target of `my-drive-sync`

| Target | Input |
| --- | --- |
| `plan` | a course of events: users changing a disk and a drive, a change feed that leaves things out, scans that cannot read everything, steps that are refused, crashes at every point of a step |

The bytes are the choices the simulation makes one after the other (`src/simulation.rs`); when
they end, every further choice is the plain one. After each step the target checks that no content
a user made is lost, and at the end that both sides are the same and that nothing is left to do. A
failure prints the whole course, step by step.

700 bytes are enough for some twenty plans; longer inputs only make each run slower.

Run from this folder, with the nightly toolchain and `cargo-fuzz`, building into the
repository's `target/`:

```bash
cargo +nightly fuzz run plan --target-dir ../../../target/fuzz -- -max_len=700 -max_total_time=120
```

This folder is a workspace of its own, so the project's `cargo test --workspace` does not build
it. The same courses also run under `proptest` in `../tests/simulation.rs`, which `cargo test`
does run; there the same simulation also has to find every fault planted on purpose.
