---
name: testing
description: How my-drive is tested: unit, integration with recorded fixtures, property and fuzz tests, live tests against test accounts, and running the app. Read before claiming anything works and before every commit.
---

# Testing

Nothing is "done" until it ran. Report real results, with output when something fails.

## Layers
| Layer | What | Command |
| --- | --- | --- |
| Unit | each crate's logic, no network, no Qt | `cargo test --workspace` |
| Integration | provider clients against recorded responses (`wiremock`), crates together | `cargo test --workspace` |
| Property | invariants with random input (`proptest`) | part of `cargo test`; more cases with `PROPTEST_CASES=10000` |
| Fuzz | parsers of untrusted input (`cargo fuzz`) | `cargo +nightly fuzz run <target> -- -max_total_time=120` |
| Live | real provider, test accounts only | `MY_DRIVE_LIVE=1 cargo test --workspace -- --ignored` |
| App | the built app, run and used | `cargo run -p my-drive` on Linux and Windows |

Before every commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`. When a test account is configured, the live tests too.

## Live tests
- Marked `#[ignore]` and gated on `MY_DRIVE_LIVE=1`, so CI and contributors without accounts skip them.
- They use **test accounts only**, signed in once through the app; the refresh token is read from
  the OS credential store. Account details are never written in the repository.
- They clean up what they create (messages, folders, files) and tolerate leftovers from a crashed run.
- When no test account is available yet, say so in the report and keep going with fixtures.

## Recording fixtures
Capture a real response once from a test account, then scrub it: tokens, tenant and user ids, names,
addresses, file names and content become placeholders. Commit only scrubbed fixtures.

## Running the app
Build and run it on Linux (the owner's Linux VM; its connection details live in the owner's local
settings, never in the repository) and on Windows. Exercise the changed screens with mouse and keyboard,
in light and dark, and say where it ran. Screenshots go to a scratch folder, not the repository.

## Never
Never weaken an assertion or ignore a test to make it pass; fix the cause. Never run tests against a
personal account with real data.
