---
name: testing
description: How my-drive is tested: unit, integration with recorded fixtures, property and fuzz tests, live tests against test accounts, and running the app. Read before writing tests, before the build and before claiming anything works.
---

# Testing

Nothing is "done" until it ran. Report real results, with output when something fails.

**Write first, build once** (`CLAUDE.md`, "How to work"): agents write tests and never run them. The
commands below are the main session's, in the build that starts when the owner says so. Until it was
green, the state is "not built".

## Layers
| Layer | What | Command |
| --- | --- | --- |
| Unit | each crate's logic, no network, no Qt | `cargo test --workspace` |
| Integration | provider clients against recorded responses (`wiremock`), crates together | `cargo test --workspace` |
| Property | invariants with random input (`proptest`) | part of `cargo test`; more cases with `PROPTEST_CASES=10000` |
| Fuzz | parsers of untrusted input (`cargo fuzz`) | `cargo +nightly fuzz run <target> -- -max_total_time=120` |
| Live | real provider, test accounts only | `MY_DRIVE_LIVE=1 MY_DRIVE_LIVE_ACCOUNT=personal cargo test --workspace -- --ignored --skip live_browser_sign_in --test-threads=1`, then the same with `work` (below) |
| App | the daemon and the window, run and used | `cargo run -p my-drived`, `cargo run -p my-drive` on GNOME and KDE Plasma |

The build, in this order, never two cargo runs in one target folder at once:
1. `cargo check --workspace --all-targets --keep-going --locked`: mend all errors in bulk, repeat until
   there are none. Crates that depend on a broken one are only checked in the next round.
2. `cargo clippy --workspace --all-targets --keep-going --locked -- -D warnings`: mend in bulk.
3. `cargo test --workspace --locked --no-fail-fast`, once. After a mend, only what failed and what the
   mend touched.
4. Run the program itself ("Running the app").

Before a commit of code also `cargo fmt --all --check` and
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`; one green build serves all the
commits made from it. At the end of a milestone, once: `PROPTEST_CASES=10000`, long fuzzing and the
GNOME, KDE and X11 runs. When `.claude/hooks/` changed:
`python3 -I -m unittest discover -s .claude/hooks -p 'test_*.py'`. When a test account is configured, the live tests too.

## Live tests
Live tests are not optional (the owner's rule, 2026-12-15): a change to a provider client, sign-in
or the sync engine is done only after they ran green against the test accounts. Without the
accounts the work is "waiting for live tests", never "done".

- Marked `#[ignore]` and gated on `MY_DRIVE_LIVE=1`, so public CI and contributors without accounts
  skip them. That is the only skipping there is: for a change that needs them they always run.
- They use **test accounts only**; the refresh token is read from the Secret Service. Account
  details are never written in the repository.
- `MY_DRIVE_LIVE_ACCOUNT` (`personal` or `work`) names the test account; with `MY_DRIVE_LIVE=1`
  and without it every live test fails saying so. Run them once per account.
- `--test-threads=1`: the tests of one account share its stored refresh token, and every refresh
  rotates it.
- The first time for each account, sign in interactively: `MY_DRIVE_LIVE=1
  MY_DRIVE_LIVE_ACCOUNT=personal cargo test -p my-drive-onedrive --test live -- --ignored --exact
  live_browser_sign_in` prints the sign-in address and waits up to 10 minutes for the browser; it
  stores the refresh token and the identity in the Secret Service (`secret-tool`, attributes
  `application=my-drive-live-tests account=… item=…`). The other runs skip it
  (`--skip live_browser_sign_in`). `crates/onedrive/tests/live.rs` has the details.
- They clean up what they create (folders and files) and tolerate leftovers from a crashed run.
- When no test account is available yet, say so in the report and keep going with fixtures.

## On the computer's own screen
The owner's rule (`CLAUDE.md`, "On the computer's own screen"). On this machine every test that opens a
window, and every trial run, is visible to the owner; `MY_DRIVE_TEST_SCREEN=visible` is always set:
`MY_DRIVE_TEST_SCREEN=visible cargo test --workspace --locked --no-fail-fast`. CI leaves it unset and
stays hidden (`offscreen`, `--virtual`, `--headless`, Xvfb).

- **The switch is not built yet** (2026-12-25; ROADMAP, "A visible screen for the tests"). Until it is, the
  tests that open a window are not run on this machine; say so, never run them hidden instead.
- A test that starts a window or a display reads the switch, through one helper; it never sets
  `offscreen`, `--virtual`, `--headless` or Xvfb on its own.
- Keys and clicks go to the test's own window or nested display only. If that is not certain, the
  owner is asked before the run.
- Made-up data only: a private bus, temporary `HOME` and `XDG_*` folders, fake accounts. Live tests use the
  test accounts.
- Before many windows open, say about how many and for how long; lower the number at the same time
  (`--test-threads`) rather than skip any.
- Afterwards close everything, and report what was seen and where it ran.

## Recording fixtures
Capture a real response once from a test account, then scrub it: tokens, tenant and user ids, names,
addresses, file names and content become placeholders. Commit only scrubbed fixtures.

## Running the app
Build and run it on the owner's Fedora machine, on GNOME and KDE Plasma (Wayland first, X11 when
the change touches windows or input), natively and, for packaging or portal changes, in Flatpak.
Exercise the changed screens with mouse and keyboard, in light and dark, on the real screen, and say
what you saw and where it ran. Daemon changes are also run without a window and tray. Screenshots go to a scratch folder, not
the repository.

`tools/desktop-tests/run.sh` (its README says how) runs the window on GNOME Shell and KWin in
rootless containers with real key events, light and dark (their displays as windows on the desktop here,
see above), and checks the systemd unit and D-Bus
activation under dbus-broker; run it at the end of every milestone, and report its counts. It does not replace a
run on the owner's own session for what a container cannot show (a live portal change, a screen
reader).

## Never
Never weaken an assertion or ignore a test to make it pass; fix the cause. Never run tests against a
personal account with real data.
