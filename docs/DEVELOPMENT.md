# Development

my-drive is built and run on Linux only. The owner develops on Fedora.

## Tools

| Tool | Version | Fedora | Debian / Ubuntu |
| --- | --- | --- | --- |
| Rust | latest stable, edition 2024; 1.89 at least (`rust-version`, set by zbus 6.6) | `rustup` (https://rustup.rs) | the same |
| D-Bus daemon | for the tests: each D-Bus test runs its own private bus | `dbus-daemon` | `dbus-daemon` |
| GNOME Keyring | for the tests: the Secret Service tests run their own `gnome-keyring-daemon` on a private bus | `gnome-keyring` | `gnome-keyring` |
| Qt | 6.8 or newer: Qt Network (for the window's network guard), Qt Quick, its Templates, Effects, Layouts and Shapes; Qt Quick Test for the QML tests | `qt6-qtbase-devel qt6-qtdeclarative-devel` (every QML module below is in `qt6-qtdeclarative`) | `qt6-base-dev qt6-declarative-dev`, and the QML modules the window loads at run time: `qml6-module-qtquick`, `qml6-module-qtquick-templates`, `qml6-module-qtquick-effects`, `qml6-module-qtquick-layouts`, `qml6-module-qtquick-shapes`, `qml6-module-qtquick-window`, `qml6-module-qtqml-workerscript`; for the QML tests `qml6-module-qttest` |
| Qt's private headers | Qt Gui's QPA header `qpa/qplatformnativeinterface.h`, for the window's Wayland surface and the xcb plugin's startup-id functions (single instance, DESIGN §4.1). QPA is Qt's semi-private API: the window is built for one Qt minor version and must be rebuilt when Qt's minor version changes (packages pin it, ARCHITECTURE §9). The Qt must have both Wayland and X11 support, or the build stops | `qt6-qtbase-private-devel` | `qt6-base-private-dev` |
| Wayland | `wayland-scanner` (generates the xdg-activation client from `app/cpp/protocols/`) and libwayland-client | `wayland-devel` | `libwayland-dev libwayland-bin` |
| libxcb | the startup-notification message of an open window on X11 | `libxcb-devel` | `libxcb1-dev` |
| C++ compiler | the one Qt was built with | `gcc-c++` | `g++` |
| lld | any; programs that link Qt fail to link with GNU `ld.bfd`, so `cxx-qt`'s build script passes `-fuse-ld=lld` when `lld` is installed (and warns when no other linker is) | `lld` | `lld` |
| pkg-config | for `fuser`, phase 3 | `pkgconf` | `pkgconf` |
| Flatpak tooling | `flatpak-builder` | `flatpak-builder` | `flatpak-builder` |
| cargo-about | 0.9.3 exactly, only to regenerate `THIRD-PARTY-LICENSES` (see "Third-party licences") | the release binary | the same |
| FUSE | `fuse3` and its development package, phase 3 | `fuse3-devel` | `libfuse3-dev` |

`cxx-qt` finds Qt through `qmake6` (set `QMAKE` to its full path when several Qt versions are
installed; on Debian check which package provides `qmake6` when the first container build runs).
The whole workspace builds with `cargo build`; no CMake is needed.

## Everyday commands

```bash
cargo run -p my-drived         # the daemon, on your session bus
MY_DRIVE_DEV_UNCHECKED_DAEMON=1 cargo run -p my-drive --features dev-unchecked-daemon
                               # the window, using that daemon (see "The owner check" below)
MY_DRIVE_DEV_UNCHECKED_DAEMON=1 cargo run -p my-drive-cli --features dev-unchecked-daemon -- accounts
                               # the command line, the same way; the daemon gives folders only to a
                               # my-drive-cli in its own folder, as both are in target/debug
cargo test --workspace         # all tests, no Qt needed for crates/
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

The tests pass in release mode too (`cargo test --release --workspace`): distributions build and
run them that way in their `%check`, so no test, and no feature a test needs, may depend on debug
assertions. `crates/onedrive`'s test-only features (`test-endpoints`, `fuzzing`),
`crates/core`'s and `crates/state`'s (`fuzzing`) and `crates/ipc`'s (`test-support`, `dev-unchecked-daemon`) are kept out of the shipped programs by
CI checks instead (the `deny` job; ARCHITECTURE §4, §5). The one exception is the owner check's
development bypass, which exists only with debug assertions and its feature together: its test
runs in debug builds, and its counterpart (the check is never skipped) in release, which the
Fedora job runs as `cargo test --release -p my-drive-ipc --lib owner`.

When a change touches `.github/workflows/`, also run, with `actionlint` and `shellcheck` on the
path (the CI `packaging` job pins and checks the versions it uses):

```bash
actionlint                                           # the workflow's own syntax and expressions
python3 -I .github/scripts/shellcheck_workflows.py   # every run: script, setpriv steps included
python3 -I -m unittest discover -s .github/scripts -p 'test_*.py'
```

## The daemon at a terminal

- `MY_DRIVE_LOG` says what it logs: a level (`off`, `error`, `warn`, `info`, `debug`, `trace`) or
  `tracing` directives; `info` when unset. Directives without a bare level silence every target
  they do not name: write `info,my_drived=debug`, not `my_drived=debug`. Libraries other than
  ours log events at `info` and spans at `warn` at most whatever is asked (ARCHITECTURE §12).
  Logs go to standard error, one line per event of at most 16 KiB: the message first, then
  `name="value"` fields, every value quoted and showing at most its first 4 KiB of original
  text (longer ones cut and marked `…[truncated N bytes]` inside the quotes; the message, which
  has no quotes, gets the marker after a space so it does not read as part of its last word). A
  line cut at its cap is marked the same way inside the value it was cut in, and after a space
  anywhere else: in the message, or between fields, keeping only whole fields. Backslashes, double
  quotes, control characters, every character that does not show (Unicode `General_Category=Cf`
  and `Default_Ignorable_Code_Point`) and every enclosing mark (`Me`) are escaped; a combining
  mark (`Mn`, `Mc`) shows only on a character of its own text, at most three in a row, and is
  escaped where it would attach to the line's own quotes, `=`, separators or an escape. So no
  text can start a line, pass for a field, or draw over what is around it.
  Under systemd standard error is the journal (`journalctl --user -u my-drived`), and each line
  then carries its syslog priority (`<3>` to `<7>`) instead of a timestamp. This set-up lives in
  `crates/log` (`my-drive-log`), so the window and the command-line tool log the same way.
- When you log, text from outside (file names, server messages, errors) goes into fields, never
  into the format string: `warn!(file = %name, error = %chain(&problem), "cannot read the
  file")`, not `warn!("cannot read {name}: {problem}")`. The message stays a fixed sentence you
  can search for, and the fields show which part came from outside.
- The Unicode tables the escaping uses (characters that do not show, enclosing and combining
  marks), `crates/log/src/unicode_tables.rs`, are generated from the Unicode Character Database
  by `crates/log/tools/generate-unicode-tables.py` (its comment says how); a test checks them
  against the Unicode data of the `icu_properties` crate.
- Exit statuses: `0` stopped normally (`SIGTERM`, `SIGINT`, the end of the session), `1` failed
  (the reason is logged), `2` wrong command line, `3` another daemon already runs in this session.
- To try it without touching your own session, open a shell on a private bus with
  `dbus-run-session -- bash`, start `cargo run -p my-drived &` there, and ask it for its version:

  ```bash
  busctl --user get-property io.github.dogusp.MyDrive.Daemon /io/github/dogusp/MyDrive/Daemon io.github.dogusp.MyDrive.Daemon1 Version
  ```

## The window at a terminal

- `cargo run -p my-drive` opens the window on your session bus. It starts the daemon through
  D-Bus activation once, when it opens, and again only when you press **Start again**
  (DESIGN §4.5); every other call is made without activation, so a daemon that stops shows
  "my-drive stopped" instead of being started behind your back. Activation needs the daemon's
  service file where your session bus looks for one: before packages exist, either start
  `cargo run -p my-drived` yourself first, or install a file for your user:

  ```ini title=~/.local/share/dbus-1/services/io.github.dogusp.MyDrive.Daemon.service
  [D-BUS Service]
  Name=io.github.dogusp.MyDrive.Daemon
  Exec=/path/to/my-drive/target/debug/my-drived
  ```

  Without either, the window says the daemon "isn't installed for this session".
- **The owner check** (ARCHITECTURE §4, "Trusting the name's owner"). The window sends nothing,
  not even a read of the version, to the owner of the daemon's name until systemd says it is the
  installed `my-drived.service`, from a root-owned unit file in `/usr/lib/systemd/user`,
  `/usr/local/lib/systemd/user` or `/etc/systemd/user`. A daemon from the build tree, started by
  hand or by the file above, is not that, so the window shows "my-drive can't trust its background
  service" ("Not our service", DESIGN §4.5). Two ways to work with it:
  - **A development build that skips the check.** Build the window with the cargo feature
    `dev-unchecked-daemon` (debug builds only: with debug assertions off, the feature adds
    nothing) and start it with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1` (exactly `1`): it skips the
    check, says so in its log at `warn`, and uses whoever owns the name. Any other build has no
    such code and ignores the variable (it logs that it did). Set it only on the command line you
    start the window with, never in your session's environment.

    ```bash
    cargo run -p my-drived &
    MY_DRIVE_DEV_UNCHECKED_DAEMON=1 cargo run -p my-drive --features dev-unchecked-daemon
    ```

  - **The real check, against the build tree.** This is a development-only setup: it makes your
    session trust a unit that starts a program from your build tree, so remove it when you are
    done. Install the packaged unit as root with `ExecStart=` pointing at your build, and the
    activation file naming it, then reload:

    ```bash
    sed 's|^ExecStart=.*|ExecStart=/path/to/my-drive/target/debug/my-drived|' packaging/systemd/my-drived.service \
        | sudo install -D -m 0644 -o root -g root /dev/stdin /usr/local/lib/systemd/user/my-drived.service
    systemctl --user daemon-reload
    ```

    with `SystemdService=my-drived.service` in the activation file (the packaged one,
    `packaging/dbus/`, with its `Exec=` pointing at the build). Only the unit file has to be
    root's: the check judges the unit's files, not the program its `ExecStart=` names
    (ARCHITECTURE §4, "Out of scope"), which is what makes this work, and also why it must not
    stay. A drop-in in `~/.config/systemd/user/` is refused; put one in
    `/etc/systemd/user/my-drived.service.d/` instead. To remove it all:

    ```bash
    sudo rm /usr/local/lib/systemd/user/my-drived.service
    systemctl --user daemon-reload
    ```

    and delete the activation file you installed.

  `tools/desktop-tests/run.sh --desktop systemd` runs every one of these cases in a container
  (its README lists them); the GNOME and KDE containers have no systemd user manager, so their
  windows run with the development build and variable, and one scenario without the variable
  shows the page. Build the programs it runs with
  `cargo build -p my-drive -p my-drived --features my-drive/dev-unchecked-daemon` and
  `cargo build -p my-drive-cli`.
- To keep the window and its daemon off your session bus, run both inside
  `dbus-run-session -- bash` as for the daemon above. On a private bus there is no Settings
  portal, so the window follows Qt's platform theme for light and dark instead of the portal.
- `MY_DRIVE_LOG` works as for the daemon: the window logs through the same crate,
  `my_drive_log`, so each event is one escaped line of bounded length. Qt's own messages (its
  warnings, QML's `console` and errors) go to the same log with the target `qt`
  (`app/cpp/qt_messages.cpp`); like every crate not ours, they are capped at `info`, so
  `MY_DRIVE_LOG=debug` does not bring Qt's debug output. Messages from QML code quote what the
  views hold, so they are not written in full: the categories `qml` and `js` (QML's `console`)
  are logged at debug and so never written, and any other message that names the QML file it
  comes from (binding and type errors, which Qt 6.12 reports in the category `default`) is
  written as "QML reported a problem" with its `file` and `line` only, its text at debug. Run the
  QML under `qml`, or the QML tests, to read the text. A warning from Qt's own C++ names no QML
  file and keeps its text, even when it quotes a value QML passed to it (`QString::arg`'s
  "Argument missing" does).
- The window keeps none of Qt's disk caches, as defence in depth (`app/cpp/disk_caches.h` says
  why): it sets `QT_DISABLE_SHADER_DISK_CACHE` and `QML_DISABLE_DISK_CACHE` for itself, and makes
  its cache folder, `$XDG_CACHE_HOME/my-drive`, private (0700) before Qt starts, refusing a
  symbolic link or another user's folder there; a missing cache home is made 0700 too, as the XDG
  base directory rules ask (`app/src/cache.rs`).
- One window per session (DESIGN §4.1): a second `my-drive` on the same session bus checks that
  the holder of the name is this same program, asks it to show itself and exits 0 (its log says
  "the window that is already open was asked to show itself"); the open one logs "another start
  asked to show the window" (the first of a burst at info, each at debug). A program built
  elsewhere (another `target/` folder, an installed package) is not "this same program": a
  second start from another build opens its own window and logs that the name is held by a
  program that is not my-drive's window. Two windows side by side need two session buses
  (`dbus-run-session`).
- The window remembers its size and whether it was maximised in
  `$XDG_STATE_HOME/my-drive/window.toml` (`~/.local/state/my-drive/window.toml`), written when it
  closes, also on `SIGTERM` and Ctrl+C (`SIGINT`); set `XDG_STATE_HOME` to a scratch folder to
  start from the defaults (`app/src/window_state.rs`). A folder there that its group or others
  may write in is not read until the window rewrites it 0700.
- A daemon that owns its name but does not answer shows "my-drive isn't answering" with **Try
  again**, which asks again without starting anything. To see it, stop a running daemon with
  `kill -STOP` (and `kill -CONT` it afterwards).
- The window makes no network requests and loads nothing from outside its own resources
  (ARCHITECTURE §10). `app/cpp/network_guard.cpp` guards its QML engine twice: a URL interceptor
  lets it load only `qrc:` and files inside the folders of its import path (where the QML modules
  it imports live, Qt's own among them) that the user cannot change, without the program's own
  folder, which Qt puts first and the guard removes. "Cannot change" is judged by owner and mode,
  not by the write bits alone: a folder or file the user owns, or one their group or everyone may
  write to, counts as changeable. A file is judged by its canonical path (a path with `.` or `..`
  segments or a NUL, after percent-decoding, is refused outright); it and every folder between
  the import folder and it must be unchangeable too; and the engine is handed that canonical
  path. Every other URL becomes `qrc:/io/github/dogusp/MyDrive/refused-by-the-url-guard`, so a
  refused load says so in its warning; and its network access manager refuses every request that
  might get past that. Run as root, the guard does not judge who can change a folder (root owns
  Qt's own); the other rules hold.
- So `QML_IMPORT_PATH` pointing into your home folder is refused, and so is **a Qt installed in
  your home folder** (Qt's online installer, `aqtinstall`): its QML modules are yours, the window
  cannot load Qt Quick and shows nothing. Build against the distribution's Qt (6.8 or later), or
  install that Qt where only root can change it, for example
  `sudo aqt install-qt linux desktop <version> linux_gcc_64 --outputdir /opt/qt` (files owned by
  root, not writable by your group), and build with `QMAKE=/opt/qt/<version>/gcc_64/bin/qmake`.
  There is no switch that lets the window load modules you can change: anything that can set it
  could hand the window its own code.
- `QT_QPA_PLATFORM=offscreen` runs it with no display at all, as the QML tests do.

## The QML tests

`app/qml-tests` (`my-drive-qml-tests`) runs the `tst_*.qml` files in `app/qml-tests/qml` with Qt
Quick Test, offscreen, against the window's own QML module: the theme tokens and their WCAG
contrast in light, dark and high contrast, the controls with mouse and keyboard, every page at
the smallest window size and at twice the text size, what each page announces to a screen
reader and when, the whole window with the real link on a private bus where the daemon cannot be
started, the Settings portal followed live (a fake one, served on the private bus by the runner
and changed through `TestSupport`, a singleton of the test-only module
`io.github.dogusp.MyDrive.Testing`), and the engine's guard: images of every kind, a font,
`XMLHttpRequest`s (one from a `WorkerScript`), a remote component and a remote import pointed at
a local port the runner listens on (the run fails if a single connection reaches it, those still
waiting to be accepted included), the network access manager on its own through `engineProbe`,
and the URL guard against a tree the runner makes (`GUARD_FOLDER` in
`app/qml-tests/src/lib.rs`): files outside, `..` and `%2E%2E` and `%2F` ways out, a symbolic link
out of an allowed folder, a sibling folder with the same prefix, a NUL, a file on another host, a
writable folder on the import path, one of the user's with its write bits off, a file of the
user's inside a root-owned folder of the import path (the parent of `$XDG_RUNTIME_DIR` or of
`$HOME`), a file next to the test program, and the program's folder off the import path. The
tests' own folder and the runner's allowed folder lie where the user can write, so the runner's
engines allow them explicitly (`install_network_guard_allowing`, which the window never calls).
Run them as an ordinary user: as root the guard does not judge ownership, and the runner says so
and fails. `cargo test --workspace` runs them; on their own:

```bash
cargo test -p my-drive-qml-tests
```

They are a separate crate because `cxx-qt-build` takes one folder of bridge files per crate, and
so that `libQt6QuickTest` never becomes a dependency of the `my-drive` binary.

## Tests that need a bus

Tests that talk D-Bus never touch your session bus: `crates/test-bus` (`my-drive-test-bus`, used
only as a dev-dependency) starts a private `dbus-daemon` per test with a generated configuration
in a temporary folder, with only the services the test registers as activatable, and offers a
socket that accepts connections and never answers, for testing a bus that hangs. Without
`dbus-daemon` installed those tests fail, with a message naming the package to install: no test
is ever skipped.

The Secret Service tests (`crates/secrets`) run a real GNOME Keyring on such a bus:
`my-drive-test-bus`'s `keyring::TestKeyring` starts `gnome-keyring-daemon --components=secrets`
with an empty environment and a throw-away home folder (its keyrings are written there and
removed with it), unlocked, locked or with no keyring at all, and `keyring::FakePrompter` takes
the desktop's place as gcr's system prompter, answering each password dialog with a password, a
Cancel, or not at all (and later, as a user coming back to it). So the tests reach neither your
keyrings nor your desktop's dialogs, and they fail without `gnome-keyring`, naming the package.
`TestKeyring::restart` stops the daemon and starts it again on the same files, locked or
unlocked, as a logout and login would. What GNOME Keyring cannot be made to do (hide a locked
database as KeePassXC does, lock single items, unlock without a prompt, ask a prompt to create or
delete an item, lose an item between two calls, refuse encrypted sessions, answer with the wrong
shape or never) runs against `crates/secrets/tests/support`, a programmable Secret Service on the
same kind of private bus.

The owner check needs a systemd user manager, which these buses do not have: the tests serve
`my-drive-test-bus`'s `FakeSystemd` on the private bus (`org.freedesktop.systemd1`, answering
`GetUnitByPIDFD` with a unit, an error or silence, and recording the pid of each pidfd it was
given) and check against a unit folder the test creates and owns (`UnitFolder`), trusted for
the owners of that folder and its parents. `crates/ipc/tests/owner.rs` covers each rule against
it; `OwnerCheck::systemd()`, the system's own rules, is tested to refuse such a folder.

`app/tests/connection.rs` runs the window's link against the real `my-drived`, started by
activation on such a bus, stopped with `SIGTERM`, started again and started by hand, and against
the fakes in `app/tests/support`: a daemon that never answers, answers a megabyte of hostile
text, an error of its own or an error the client counts as the bus refusing the call, and a
Settings portal (`app/tests/appearance.rs`). `app/tests/qt_messages.rs` checks that Qt's
messages reach the log as escaped, capped lines with the journal's priority, that QML's
`console` never does, and that a `TypeError` quoting a value is written as its file and line,
the value reaching debug only; `app/tests/window.rs` runs the window's program offscreen and checks its
Wayland app id and its private cache folder. It builds
the daemon itself with the same `cargo`, into a target folder of its own under
`target/tmp`, so it works with `cargo test -p my-drive` alone and never waits on the outer
build's lock.

`daemon/tests/daemon.rs` proves the daemon is not dumpable by the owner of its `/proc/<pid>`
files, which the kernel gives to root. Run as root, the test starts the daemon as `nobody`
(uid 65534), so the binary in `target/` must be executable by that user. To check that path
without root: `unshare --map-auto --map-root-user -- target/…/daemon-<hash> it_is_not_dumpable`.

## Third-party licences

`THIRD-PARTY-LICENSES`, at the top of the repository, holds the notices of everything built into
the programs we ship: the Rust crates compiled into `my-drive` and `my-drived` (their normal and
build dependencies, proc macros included; no dev-dependencies and nothing of the test-only crates
`my-drive-test-bus` and `my-drive-qml-tests`), the fonts and icons under `app/resources/`, and the
Wayland protocols under `app/cpp/protocols/`. Each is listed with the full text of its licence.
Packages install it next to `LICENSE` (`packaging/README.md`) and the window's About page shows it
(DESIGN §9.5).

It is generated, and committed: whenever `Cargo.lock` changes (a dependency added, removed or
updated) or a bundled asset's licence does, regenerate it and commit it in the same change. CI's
`licenses` job regenerates it and fails, showing the difference, when the committed file is out of
date.

```bash
python3 -I packaging/licenses/generate.py            # rewrite THIRD-PARTY-LICENSES
python3 -I packaging/licenses/generate.py --check    # what CI runs
python3 -I -m unittest discover -s packaging/licenses -p 'test_*.py'   # the generator's tests
```

It needs `cargo` and cargo-about **0.9.3** exactly (the script refuses any other version, since
another may find licence files differently). Install the release binary, checked, outside the
system, the way CI does:

```bash
curl --proto '=https' --tlsv1.2 -sSfLO https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/cargo-about-0.9.3-x86_64-unknown-linux-musl.tar.gz
echo "3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4  cargo-about-0.9.3-x86_64-unknown-linux-musl.tar.gz" | sha256sum --check --strict
tar -xzf cargo-about-0.9.3-x86_64-unknown-linux-musl.tar.gz --strip-components=1 cargo-about-0.9.3-x86_64-unknown-linux-musl/cargo-about
```

Then put that `cargo-about` on `PATH`, or point to it with `CARGO_ABOUT=/path/to/cargo-about` or
`--cargo-about /path/to/cargo-about`.

How it works: the script runs `cargo fetch --locked` once, then everything offline (`--frozen`),
so the file depends only on `Cargo.lock`, the crates' own files, `about.toml` and the pinned
cargo-about, never on a network service. It runs cargo-about once per workspace member that builds
a program (so a new program, such as the command-line tool, is picked up by itself), merges the
results and writes plain text. `about.toml` accepts exactly the licences `deny.toml` allows,
ordered so that a crate offering a choice is listed under the shortest licence it offers. For
crates that follow REUSE and ship no licence file (cxx-qt and its helpers), cargo-about falls back
to the licence's canonical text, which names nobody; the script adds the copyright holders from
those crates' `SPDX-FileCopyrightText` tags under their names. A crate cargo-about cannot find a
licence for stops the run, and so does any text that would put a control character (C0 but the
line feed, DEL, C1), a Unicode format character (category Cf, bidirectional controls among them)
or U+2028/U+2029 into the file; the error names the crate or asset it came from. A new bundled
font, icon set or Wayland protocol is added to `ASSETS` in the script.

## Packages

`packaging/run.sh --out /some/new/folder fedora` builds the .rpm packages of the last commit in a
container, checks them, and installs, upgrades and removes them in another; `opensuse`,
`debian13`, `ubuntu26.04` and `flatpak` do the same for theirs. It needs podman and installs nothing
on this machine (`packaging/README.md`, "Building the packages"). A change users will notice also
gets a line under "Unreleased" in `CHANGELOG.md`.

## Rules for changes

- One change, one purpose; its tests and its docs in the same commit.
- A new dependency needs a reason in the commit message. Prefer well-maintained crates with a licence
  compatible with GPL-3.0 (MIT, Apache-2.0, BSD, MPL-2.0, LGPL). A change to `Cargo.lock`
  regenerates `THIRD-PARTY-LICENSES` in the same commit (above).
- Never commit a token, a password, real files or a client secret (the app has none).
