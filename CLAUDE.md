# my-drive

The owner's own cloud drive client **for Linux, and only Linux**: Rust core, Qt Quick interface, the
same product on every distribution and desktop. Windows and macOS have their providers' own clients;
Linux is the one left without, and that is the gap this project fills. OneDrive first, then Google
Drive, then more. It stands on its own: no code is shared with the owner's other projects.

Read `docs/ARCHITECTURE.md` and `docs/ROADMAP.md` before any work: they are the plan.

## Hard rules

- **Never lose a file.** Every change to the sync engine is judged by this first (ARCHITECTURE §6):
  deletes go to recycle bins and trash, conflicts keep both copies, mass deletions stop and ask,
  writes are atomic. A change to the engine comes with tests that try to break it.
- **Everything is written in English**: code, comments, docstrings and rustdoc, file names, docs,
  test names, log and error messages, commit messages, design mock-ups, and the app itself: its
  interface is English only, with no translations (the owner's rule, 2026-12-15).
- **Free and open source, forever** (the owner's rule, 2026-12-14): GPL-3.0-or-later. No paid tier,
  no paid features, no ads, no telemetry, no server of ours. Never add anything that phones home.
- **Linux only** (the owner's rule, 2026-12-15). No Windows or macOS code, packages, CI jobs or
  plans; nothing in the design gives way for them.
- **The same product on every desktop.** No dependency on KDE, GNOME or any desktop: no Kirigami, no
  desktop styles, no KDE Frameworks, no KIO or GVfs plug-ins. Our own controls draw everything; fonts
  are bundled. Only freedesktop standards and portals (notifications, Secret Service, trash,
  background, light/dark preference). The daemon and the CLI also run without a desktop.
- **The boundary.** All logic and state live in Rust (`crates/`), run by the daemon; QML only draws
  and reports input. The window and the CLI reach the core only through the daemon's D-Bus interface.
- **Secrets.** Refresh tokens only in the Secret Service; never in files, logs, test fixtures or
  commits. The app is a public client and has no client secret.
- **The repository is public** (github.com/dogusp/my-drive). Nothing private goes in: no real files,
  account names, tenant ids of real organisations, host names, IPs or credentials. Check the diff
  before every commit. The commit email is the GitHub noreply address (set in this repo's config).
- **Decisions are recorded**: each one with its date in the list below and its reasoning in the
  docs (see "How to work").
- **No shortcuts** (the owner's rule, 2026-12-15). Nothing is solved the quick way: no stub left
  behind, no workaround in place of the cause, no test skipped, weakened or left for later. Every
  change comes with its complete tests (unit, integration, property and fuzz where they apply), and
  every change that touches a provider, sign-in or the sync engine runs the **live tests** against the
  test accounts before it counts as done. Until the test accounts exist, such a milestone is marked
  "waiting for live tests" in ROADMAP, never done.
- **Verification is real.** Something works only after it ran; say which desktops it ran on. Never
  test sync against a real account holding real files.

## How to work (the owner's standing instructions, 2026-12-14)

- **Do not ask; decide and continue.** Every decision, technical or visual, is taken by industry
  standards and by what is easiest for the user, written down with its reason (`docs/DESIGN.md` for
  the interface, ARCHITECTURE or this file for the rest) and the work goes on. The owner reviews
  afterwards. Only what truly needs the owner's own hands (an account in their name, a payment, a
  registration in their Microsoft or Google account) is listed under "Things the owner has to do by
  hand" in ROADMAP; everything else continues meanwhile, with fixtures and fakes where needed.
- **End to end, industry standard.** A milestone is built through every layer (core, bridge,
  interface, tests, docs, CI) to production quality, not as a prototype: typed errors, no panics in
  library code, documented public APIs, accessible and keyboard-operable interface, light and dark.
- **Write first, build once** (the owner's rule, 2026-12-25). The permanent way of working; it
  replaces the earlier rules on when and by whom things are built, tested and checked.
  1. **Agents only write.** Each writes its whole part: code, docs and complete tests. No agent
     compiles or runs anything: no `cargo build`, `check`, `clippy`, `test` or `run`. `cargo fmt` is
     fine. As no compiler tells them, they read the types and signatures they use at their source,
     and their own diff from start to end.
  2. **Agents review every part by reading**, also without building. The writer mends what the review
     finds.
  3. **Everybody works in the repository itself:** no copies of the code, no patches to join, no
     second target folder. Each agent has its own area; two parts that need the same file come one
     after the other. Agents never stage, commit, push, stash, reset or check out, and start no
     agents of their own. The main session looks through everything and fits the parts together.
  4. **At most five agents at the same time**, reviewers included. The rest waits in a queue.
  5. **The build starts only when the owner says so.** When all the code is written and reviewed, the
     main session says that it is ready and waits for the owner's word.
  6. **The main session builds, once for everything,** in this order:
     - `cargo check --workspace --all-targets --keep-going --locked`, so that all errors that can be
       found come in one round. They are mended in bulk, and it is repeated until there are none.
       Crates that depend on a broken one are only checked in the next round, so new errors there
       are normal.
     - `cargo clippy --workspace --all-targets --keep-going --locked -- -D warnings`; the warnings
       are mended in bulk.
     - All tests once: `cargo test --workspace --locked --no-fail-fast`. After a mend, only what
       failed and what the mend touched runs again.
     - The program itself is run.
  7. **The main session mends everything that falls in the build itself**, never an agent.
  8. **Never two cargo runs in the same target folder at once:** the second only waits for the first.
  9. **Nothing is left out for speed:** no test skipped, weakened or made smaller, no warning
     silenced without a reason. A cause is mended, not its symptom.
  10. **"Not built" is said plainly** until the build was green, and "works" never before it ran. When
      the owner asks how far it is, the log is looked at first, and the answer gives the round, the
      number of errors and what is left.
  11. **Cleaning up afterwards:** scratch files and build output that is no longer needed are deleted.
      Anything we didn't create is looked at first, and the owner is asked if it holds something
      unexpected.
- **What the tests are.** Unit, integration (recorded fixtures), property and fuzz tests, live tests
  against the test accounts when they exist, and running the app on GNOME and KDE Plasma. The
  `testing` skill has the details. The long runs (10,000 property cases, long fuzzing) and the GNOME,
  KDE and X11 runs come once, at the end of a milestone. Report real results only.
- **On the computer's own screen** (the owner's rule, 2026-12-25). Permanent; it replaces the hidden
  displays of the earlier test runs on this machine.
  1. Every test that opens the application, and every run to look at it, happens on this computer's
     real screen, where the owner can watch. No hidden display: no Xvfb, no virtual compositor, no
     headless browser, no `offscreen` platform.
  2. Tests that start a display of their own stay isolated but visible: the display is a window on
     the owner's desktop (`kwin_wayland --wayland-display …` instead of `--virtual`, a browser in
     headed mode). The switch is the environment variable `MY_DRIVE_TEST_SCREEN=visible`; it is always
     set here. CI has no screen, leaves it unset and stays hidden.
  3. Simulated keys and clicks go only into the test's own window or display, never into the owner's
     other windows. If that can't be guaranteed for a test, the owner is told and asked before it runs.
  4. Tests and trial runs use made-up data and folders of their own, never the owner's real accounts,
     files, passwords or settings.
  5. Before a run that opens many windows, the owner is told about how many there will be and how long
     it takes. If they disturb each other or the owner, fewer run at the same time; no test is
     skipped for it.
  6. Looking at it is part of the work: the changed screens are opened and used with mouse and
     keyboard, light and dark, and the owner is told what was seen and where it ran. What was opened
     is closed afterwards.
  7. Tests without a window (unit tests, parsers, database) stay as they are.

  The runs are the main session's ("Write first, build once"); agents write the tests so that they
  obey the switch.
- **What a review covers.** One full review of each part, then one look at the fixes only, no further
  rounds. Data loss, security and crash findings are mended at once; small ones are listed in ROADMAP
  and closed together before the first release. Code that deletes or overwrites the user's files
  always gets its full review.
- **Checks before a commit of code:** `cargo fmt --all --check`, the clippy and test runs of the
  build above, and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked`. One green
  build serves all the commits made from it.
- **The agents** are in `.claude/agents/`; independent parts go to them in parallel: `rust-core`,
  `provider-api`, `sync-engine`, `platform-integration` for the core, `qml-ui` for the interface after
  `ux-designer` has decided how it works, `test-engineer` for tests that cross the parts,
  `code-reviewer` for every part and `security-reviewer` where its area is touched,
  `release-engineer` for CI and packages.
- **Skills** in `.claude/skills/`: `cxx-qt-bridge`, `qml-controls`, `testing`, `release`,
  `graph-drive`, `sync-safety`. Read the relevant one before working in its area.
- **Everything is developed on `main`** (the owner's rule, 2026-12-15): no feature branches, no
  worktrees, no agent isolation (`worktree.bgIsolation` is `none` in `.claude/settings.json`). All
  share one working tree:
  - only the main session stages, by path, one part at a time; never `git add -A`, `git add .` or
    `git commit -a`; and it reads `git diff --cached` before every commit;
  - nobody runs `git stash`, `reset --hard`, `checkout -- .` or `clean` in the shared tree.
- **`.claude/settings.json` and `.claude/hooks/` run code** on the machine of anyone who opens the
  repository in Claude Code: changes to them are reviewed like executable code.
- **Never wait idle on an agent.** Agents run in the background while independent work goes on.
  The `SubagentStop` hook (`.claude/hooks/subagent-report.py`) blocks, once, an agent that tries
  to finish without a final report and tells it to write one; it lets the agent go when it cannot
  tell. Its tests: `python3 -I -m unittest discover -s .claude/hooks -p 'test_*.py'`.
- **Commit and push to `main` without asking**: the owner's standing approval for this repository
  (2026-12-14). Small commits, each passing the checks above; no AI attribution trailers in commit
  messages. CI must stay green; a red CI is fixed first.
- **Never release on your own.** No version tag, no GitHub release, no package published
  (Flathub, .rpm, .deb) until the work is completely finished, the owner has tested the build
  on real accounts and says to release (the owner's rule, 2026-12-14, confirmed 2026-12-15:
  commits and pushes are free, releases come only at the very end). Until then, prepare everything a release needs (changelog,
  packaging, CI) and stop there.

## Working conventions

- Development and testing happen on the owner's Fedora machine (2026-12-15). The app runs on
  GNOME and KDE Plasma before a milestone is done; CI builds on Debian 13 and Fedora.
- Small, tested steps that follow the roadmap's milestones; mark a milestone done in ROADMAP.md in
  the change that finishes it.
- **Self-contained.** This project shares no code with the owner's other projects (`my-mail`,
  `my-kde`): its backend and its interface are its own. No shared crates or QML modules; what looks
  similar elsewhere is written here again, the way this project needs it.

## Design decisions

- **Rust + Qt Quick, `cxx-qt` bridge** (2026-12-14): one look of our own, identical on every
  desktop; Qt is a library here, not KDE, and brings Wayland, AT-SPI accessibility and input methods.
- **Linux only** (2026-12-15, the owner): Windows and macOS left the plan (ARCHITECTURE §1).
- **Two processes** (2026-12-15): the daemon `my-drived` (no Qt) and the window `my-drive`, over
  D-Bus with `zbus`; plus `my-drive-cli` for headless machines (ARCHITECTURE §4).
- **The user's own client id** as an advanced setting per account (2026-12-15, ARCHITECTURE §5).
- **Signing in again only as the same account**; a sync root is rebound only when its identity
  matches, otherwise merged with nothing deleted (2026-12-15, ARCHITECTURE §5, §6).
- **Minimum Qt 6.8** (2026-12-15), the oldest we build against: native packages need Debian 13+,
  Ubuntu 25.04+ or a current Fedora/openSUSE; older releases use the Flatpak (ARCHITECTURE §9).
- **Local identity by (file system id, inode, birth time)** (2026-12-15), never `st_dev`
  (ARCHITECTURE §6).
- **Tokens: the Secret Service only**, not the Secret portal (2026-12-15); a server with nobody
  logged in waits for the owner's decision (ARCHITECTURE §8, ROADMAP).
- **Name: `my-drive`** (2026-12-14), a technical name.
- **OneDrive first, as a synced folder** (2026-12-14); files on demand in phase 3, through FUSE.
- **Packaging** (2026-12-14, Linux only since 2026-12-15): Flatpak for sync-folder mode, with the
  permissions listed in ARCHITECTURE §9; .rpm and .deb for files on demand (FUSE is not allowed in
  Flatpak's sandbox).
- **The look** (approved by the owner, 2026-12-15): our own controls with a blue accent, the
  window frame drawn by the desktop, accounts in a sidebar, a status and settings window of about
  820×600 that can be resized; no file browser in the app. Details and reasons in `docs/DESIGN.md`.
- **Interface rules** (2026-12-15, `docs/DESIGN.md` §2): one window, pages and in-window dialogs,
  minimum 640×480; sentence case, Cancel left and the action right; settings apply at once, with
  Undo where something is removed; an extra `control` colour so control edges reach WCAG 3:1.
- **Flows** (2026-12-15, `docs/DESIGN.md` §2): no provider step while OneDrive is the only
  provider; an account exists from sign-in as "Setup not finished"; selective sync stores the
  excluded folders and waits 8 seconds with Undo before removing local copies; conflicts default
  to keeping both; the safety limit can be changed but never turned off.
- **English only** (2026-12-15, the owner): no translations, no language setting (ARCHITECTURE §10).
- **The M1 window** (2026-12-15, `docs/DESIGN.md` §15): the add-account flow ends at sign-in and an
  account reads "Not syncing yet" until the folder step exists; signing out asks first, deletes the
  key at once (or queues it when the store is unreachable) and revokes nothing at Microsoft;
  storage in OneDrive's 1024-based units, used and free rounded down; single instance through
  `org.freedesktop.Application` with the activation token passed on; size, maximised state and
  last account in `$XDG_STATE_HOME/my-drive/window.toml`.
- **Sign-in, password store and owner-check states** (2026-12-15, `docs/DESIGN.md` §2): local
  faults never blame Microsoft; every error has a code and details; a replaced OneDrive stops an
  account with a folder and asks, one without a folder takes it silently; my-drive asks the store
  to create a missing keyring but never picks a default keyring for the user; a store that only
  takes unencrypted messages is refused; my-drive never closes the desktop's unlock window; "Not
  our service" says "isn't" only when the check proved it.
- **Signed-out reasons, failed sign-outs and unloadable accounts** (2026-12-15, `docs/DESIGN.md`
  §2): each reason for "signed out" has its own title and fix, with Show details; a refused own
  client ID offers the built-in one first; "Waiting for your keyring" also covers a renewed
  sign-in waiting to be saved, and only Unlock shows the store's window; a failed sign-out says
  nothing changed; accounts that can't be loaded never show the welcome page; the 1,000-account
  limit is said only when reached.
