# Packaging

Files that tie the daemon `my-drived` and the window `my-drive` into a Linux session, and the
generator of the third-party licence notices; and what builds the packages: the .rpm spec, the
Debian packaging, the Flatpak manifest and the containers they are built and tested in ("Building
the packages", below).

| File | What it is | Installed by native packages as |
| --- | --- | --- |
| `systemd/my-drived.service` | The systemd **user** unit that runs the daemon: `Type=dbus` on `io.github.dogusp.MyDrive.Daemon`, restart on failure with a rate limit, no core dumps, and the hardening a user unit can apply on every distribution (each option, and each one left out, is explained in the file) | `/usr/lib/systemd/user/my-drived.service` |
| `dbus/io.github.dogusp.MyDrive.Daemon.service` | The session-bus activation file. It names `SystemdService=my-drived.service`, so when the window or the CLI calls the daemon and it is not running, the bus asks systemd to start the same unit that runs at login | `/usr/share/dbus-1/services/io.github.dogusp.MyDrive.Daemon.service` |

The daemon itself is installed as `/usr/bin/my-drived`, and the command line, a package of its own
without Qt, as `/usr/bin/my-drive-cli`: in the same folder, by which the daemon knows it as its own
(ARCHITECTURE §4).

## The window's Qt dependency

The window uses Qt's QPA interface, which is stable only within one Qt minor version
(ARCHITECTURE §9, DESIGN §4.1). Native packages therefore pin the Qt they were built against, the
way distributions handle every user of Qt's private API, and are rebuilt when Qt changes:

| Package | Dependency |
| --- | --- |
| Fedora `.rpm` | `Requires: (qt6-qtbase-gui%{?_isa} >= <Qt version built against> with qt6-qtbase-gui%{?_isa} < <next minor>~)`, and the same for `qt6-qtdeclarative` |
| openSUSE `.rpm` | the same for `libQt6Gui6` and `qt6-declarative-imports`. rpm adds a stricter one by itself: openSUSE versions Qt's private symbols by patch release (`Qt_6.12.1_PRIVATE_API`), Fedora by minor |
| Debian and Ubuntu `.deb` | `Depends: qt6-base-private-abi (= <Qt version built against>)`, the virtual package `libqt6core6t64` provides (Debian 13: `qt6-base-private-abi (= 6.8.2)`), and `qt6-declarative-private-abi` in the same version: the QML compiled into the window uses the QML engine's private interface |
| Flatpak | none: the KDE runtime pins Qt |

The Qt must be built with both Wayland and X11 support; the build stops otherwise (Debian's and
Fedora's are).

## The window in the application menu

The desktop file id is `io.github.dogusp.MyDrive`: the app id, which is also the Flatpak's id and
the window's Wayland `app_id` (the window calls `QGuiApplication::setDesktopFileName` with it).
Compositors and docks find the window's name and icon by matching that `app_id` to a desktop file
of the same name; without one, KWin and GNOME Shell show a generic icon. The window is installed as
`/usr/bin/my-drive`.

| File | What it is | Native packages | Flatpak |
| --- | --- | --- | --- |
| `desktop/io.github.dogusp.MyDrive.desktop` | The desktop entry: name, plain-English description, `Exec=my-drive`, icon, categories `Network;FileTransfer;`, search keywords, `StartupNotify`, `SingleMainWindow` (one window, so no "New window" action). Not `DBusActivatable`: the open window serves `org.freedesktop.Application` (single instance, DESIGN §4.1) but the bus never starts it, so every desktop starts it through `Exec` and a second start hands over to the open window | `/usr/share/applications/io.github.dogusp.MyDrive.desktop` | `/app/share/applications/io.github.dogusp.MyDrive.desktop` |
| `icons/io.github.dogusp.MyDrive.svg` | The app icon, 128×128 scalable SVG drawn for this project: a white folder with two blue arrows going round, on a tile in the accent blue (docs/DESIGN.md §3.1). Plain shapes and one gradient, no embedded images or external references; it stays legible at 16 px | `/usr/share/icons/hicolor/scalable/apps/io.github.dogusp.MyDrive.svg` | `/app/share/icons/hicolor/scalable/apps/io.github.dogusp.MyDrive.svg` |
| `icons/io.github.dogusp.MyDrive-symbolic.svg` | The symbolic icon, 16×16, one colour: the same folder with the arrows cut out. Filled shapes only, painted with `currentColor` under the `ColorScheme-Text` class, so GTK and KDE both recolour it to the panel's text colour | `/usr/share/icons/hicolor/symbolic/apps/io.github.dogusp.MyDrive-symbolic.svg` | `/app/share/icons/hicolor/symbolic/apps/io.github.dogusp.MyDrive-symbolic.svg` |

The four tray icons (`crates/desktop/icons/`, one for each state, next to the code that draws the
same shapes for trays without icon themes) are installed beside the symbolic one, in the daemon's
package: the daemon shows the tray icon. Their names start with the app id, which Flatpak
requires of every exported icon.

One scalable SVG serves every size in the hicolor theme (16, 22, 24, 32, 48, 64, 128, 256 and
the rest), so no fixed-size PNGs are shipped. Packages that install icons refresh the icon cache
(`gtk-update-icon-cache`) and the desktop database (`update-desktop-database`); Fedora and Debian
run both through file triggers, so the packages need no scriptlets of their own.

The AppStream metainfo (`metainfo/io.github.dogusp.MyDrive.metainfo.xml`, installed to
`share/metainfo/`) is what software centres and Flathub show. It says only what the app does today:
its description changes in the same change as a feature. Its releases are `CHANGELOG.md`'s, written
by `package.py bump` and compared by `package.py check`. Screenshots are still missing: they are
taken from the finished window, at addresses that name the release's tag. The package builds run
`appstreamcli validate` on it, the Flatpak build Flathub's linter.

Every package (native and Flatpak) installs two licence files under
`/usr/share/licenses/my-drive/` (Flatpak: `/app/share/licenses/io.github.dogusp.MyDrive/`): the
project's own `LICENSE` (GPL-3.0-or-later) and `THIRD-PARTY-LICENSES`, the notices of everything
built into the two programs, each with its licence's full text: the Rust crates they statically
link (MIT, Apache-2.0, Zlib, Unicode and others, whose notices must travel with the binary), the
Inter fonts (SIL OFL 1.1) and the Lucide icons (ISC, with MIT for the icons from Feather), both
compiled into the window. The fonts' and icons' own licence files
(`app/resources/fonts/LICENSE.txt`, `app/resources/icons/LICENSE`) are copied into
`THIRD-PARTY-LICENSES` word for word, so they are not installed separately. The file is generated
by `licenses/generate.py` and committed (the `release` skill says why, docs/DEVELOPMENT.md how to
regenerate it), so package builds only copy it.

The source tree also holds test-only MIT material that no package installs, each file carrying
its own notice: `crates/onedrive/src/quickxor_reference.rs` (Microsoft's QuickXorHash sample,
ported) and `crates/onedrive/tests/fixtures/quickxor/rclone-vectors.txt` (rclone's test
vectors); a distribution's copyright file that covers the source package (such as
`debian/copyright`) must list both with their copyright holders and licence.

| File | What it is | Installed by every package as |
| --- | --- | --- |
| `../THIRD-PARTY-LICENSES` | The third-party notices (above) | `/usr/share/licenses/my-drive/THIRD-PARTY-LICENSES` (Flatpak: `/app/share/licenses/io.github.dogusp.MyDrive/THIRD-PARTY-LICENSES`) |
| `licenses/generate.py`, `../about.toml` | The generator and cargo-about's configuration; not installed | |

## How the daemon starts

- **On demand:** the window or the CLI calls `io.github.dogusp.MyDrive.Daemon`; the bus activates
  `my-drived.service`. Nothing has to be enabled for this.
- **At login:** "Start at login" in the app's settings enables the unit for the user (the
  equivalent of `systemctl --user enable my-drived.service`, which links it into
  `default.target`). Packages never enable it for every user: Debian's preset for user units is
  "enable all", so the Debian packaging must install it with `dh_installsystemduser --no-enable`;
  Fedora's user preset already leaves it disabled.
- **Without systemd** (a distribution with another init system and `dbus-daemon`): the bus runs
  the activation file's `Exec=/usr/bin/my-drived` directly. The daemon then lacks the unit's
  sandbox, but keeps the protections it applies to itself (no core dumps, ARCHITECTURE §12).

## Checking the files

CI's `packaging` job (`.github/workflows/ci.yml`) checks every file above on each push, in the
pinned Fedora container, as an unprivileged user. Each tool below exits 0 on warnings, so the job
fails on **any** output, not only on the exit status. To run a check by hand (the tools come from
`desktop-file-utils`, `libxml2`, `systemd`, `dbus-common` and `librsvg2-tools` on Fedora;
`desktop-file-utils`, `libxml2-utils`, `systemd`, `dbus-user-session` and `librsvg2-bin` on
Debian):

```bash
desktop-file-validate --warn-kde packaging/desktop/io.github.dogusp.MyDrive.desktop
```

Prints nothing when the entry is valid. `--warn-kde` also flags KDE-only keys: the entry has to
work the same on every desktop.

```bash
xmllint --noout packaging/icons/*.svg
grep -n -i -E 'href|<image|data:|<script|<foreignObject|@import|url\([^#]|[[:space:]]on[a-z]+[[:space:]]*=' packaging/icons/*.svg
rsvg-convert --width 16 --height 16 --output /tmp/icon-16.png packaging/icons/io.github.dogusp.MyDrive.svg
```

The icons must be well-formed and self-contained: no links, embedded images, `data:` URIs,
scripts, event handlers or CSS imports (the `grep` must find nothing; `url(#…)` pointing inside
the file, as the gradient does, is fine). CI also checks that the `viewBox` is `0 0 128 128` for
the app icon and `0 0 16 16` for the symbolic one, and renders both at 16, 22, 24, 32, 48, 64, 128
and 256 px. Rendering proves a renderer accepts them; whether they look right is checked by eye:
render them and look at the 16 px one first.

```bash
systemd-analyze --user verify packaging/systemd/my-drived.service
systemd-analyze --user security --offline=yes packaging/systemd/my-drived.service
```

Run as a user (with `XDG_RUNTIME_DIR` set; a container without a session needs one made with
`mktemp -d`). `verify` reports that `/usr/bin/my-drived` does not exist until the daemon is
installed; every other message is a real problem. CI does not build the daemon to satisfy that
check: it verifies a copy of the unit in a temporary directory whose only change is `ExecStart=`
pointing at a stand-in executable named `my-drived`, and checks the real `ExecStart=` as text
(below). The build jobs already prove the daemon builds, and whether `/usr/bin/my-drived` exists
is a property of the installed package, not of this file. `verify` also accepts a `Slice=` that
does not exist (systemd would create it), so CI checks that `background.slice` is a slice systemd
ships.

`security` scores the unit's exposure from 0 (best) to 10. It still counts the options a user unit
cannot use (the unit file lists them and why), so the number is a guard against regressions, not
a grade: CI runs it with `--threshold=61`, the score on Fedora 45's systemd 262 (6.1), and fails
when a protection is removed. Older systemd scores user units as if they ran as root (Debian 13's
systemd 257 gives 6.4), so the threshold holds only for the CI image; lower it when hardening is
added and re-measure it when the Fedora image is bumped.

Finally CI checks that the names tying the files together agree, each read from the file that
owns it:

- the unit's `BusName=`, the activation file's `Name=` and `BUS_NAME` in `crates/ipc/src/lib.rs`
  are the same name, and the activation file is named after it (`<Name>.service`);
- the activation file's `SystemdService=` is the unit's file name, and its `Exec=` equals the
  unit's `ExecStart=`, which is `/usr/bin/` followed by the daemon's binary name in
  `daemon/Cargo.toml`;
- the desktop file is named `<APP_ID>.desktop` after `APP_ID` in `app/src/lib.rs`, its `Icon=` is
  the app id, its `Exec=` is the window's binary name in `app/Cargo.toml`, and both icons are named
  after the app id.

## Building the packages

```bash
packaging/run.sh --out /some/new/folder fedora debian13      # or opensuse, ubuntu26.04, flatpak
```

It packages a **commit** (`--commit`, HEAD by default), never uncommitted changes, and works only in
containers (rootless podman): nothing is installed on the machine, signed, uploaded or published.
CI's `packages` job (`.github/workflows/packages.yml`) runs the same script. For each target it:

1. makes the sources, once (`package.py sources`): the commit's files, every crate of `Cargo.lock`
   (`cargo vendor`), the spec, the Debian packaging and the Flatpak manifest with
   `cargo-sources.json`. The same commit gives the same bytes: only committed files go in, and
   every time stamp is the commit's;
2. builds the packages in a container of the distribution, as an unprivileged user, **without a
   network**;
3. checks them: `desktop-file-validate`, `appstreamcli validate`, then `rpmlint`, `lintian` or
   Flathub's linter. Every accepted finding is listed with its reason (`rpm/rpmlint.toml`,
   `debian/*.lintian-overrides`, `tests/flatpak_lint.py`);
4. installs them in a second, booted container that has neither my-drive nor Qt, and runs
   `tests/installed_checks.py`: installed without Qt where none is needed, nothing enabled, the
   daemon started by the session bus through the installed unit, the window accepting it as the
   real service, the upgrade, the removal, the user's files untouched. For the Flatpak,
   `tests/flatpak_checks.py`: exactly the permissions of ARCHITECTURE §9, the exported files, both
   programs in the sandbox, the daemon started by the bus;
5. writes `SHA256SUMS` next to the packages.

| File | What it is |
| --- | --- |
| `package.py` | the version, its checks, `bump` and the sources; tests: `python3 -I -m unittest discover -s packaging/tests -p 'test_*.py'` |
| `run.sh`, `containers/` | the steps above, and the containers they run in |
| `build-programs.sh`, `install.sh` | the build and the installed layout, the same for every package |
| `rpm/my-drive.spec` | Fedora and openSUSE. `@…@` is filled in by `package.py sources` |
| `debian/` | Debian and Ubuntu, copied to the top of the source as `debian/`. Not there in git, so that a Debian maintainer's own is never in the way |
| `flatpak/io.github.dogusp.MyDrive.yml` | the Flatpak manifest |
| `man/` | the manual pages of the native packages |

**The version** stands in `Cargo.toml` only. `package.py check` fails when `Cargo.lock`,
`CHANGELOG.md` or the AppStream releases disagree with it, when a QML module the window imports is
missing from the Debian dependencies, or when the spec's `License:` is not what
`THIRD-PARTY-LICENSES` lists.

**Upgrade and removal** (2026-12-22): on Fedora and openSUSE systemd's rpm macros restart the
running daemons and stop them on removal. debhelper does neither for a user unit that is not
enabled for everybody, so `debian/my-drive-daemon.postinst`, `.prerm` and `.postrm` do it, for every
logged-in user whose daemon runs and nobody else's.

**When `Cargo.lock` changes** (or a bundled font, icon or protocol), whoever commits it regenerates
the notices in the same commit; CI's `licenses` job fails otherwise. With the cargo-about release
CI pins, unpacked in a folder of your own, not installed:

```bash
mkdir -p ~/.cache/my-drive-tools && cd ~/.cache/my-drive-tools
name=cargo-about-0.9.3-x86_64-unknown-linux-musl     # ABOUT_VERSION and ABOUT_SHA256 in ci.yml
curl --proto '=https' --tlsv1.2 -sSfLO "https://github.com/EmbarkStudios/cargo-about/releases/download/0.9.3/$name.tar.gz"
echo "3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4  $name.tar.gz" | sha256sum --check --strict
tar -xzf "$name.tar.gz" --strip-components=1 "$name/cargo-about"
cd -                                                 # back to the top of the repository
python3 -I packaging/licenses/generate.py --cargo-about ~/.cache/my-drive-tools/cargo-about
python3 -I packaging/package.py check                # names the spec's License: if it must change
git add Cargo.lock THIRD-PARTY-LICENSES
```

**A new program** is added to `build-programs.sh`, `install.sh`, the spec, `debian/control` with its
`.install` file, and `tests/installed_checks.py`.

**Bumped by hand:** the Fedora release in `run.sh` with CI's (April and October); the Ubuntu LTS
and the Debian release in `run.sh` and `DEB_SYSTEMS` in `package.py`; the KDE runtime branch in the
Flatpak manifest and `build-flatpak.sh` when a new one is out.

## Flatpak

The Flatpak (`io.github.dogusp.MyDrive`, sync-folder mode) has no systemd unit. It exports an
activation file without `SystemdService=`, so the host's session bus starts the daemon in the
sandbox when the window asks for it; at login the Background portal will (M6).

**It is not usable yet** (2026-12-22): the window refuses the daemon, because inside a sandbox it
cannot check it through systemd. The handshake that proves it there (`Hello` and `Prove`,
ARCHITECTURE §4) has to be built first; `tests/flatpak_checks.py` states this gap as a check that
fails when the window starts accepting the daemon. No permission would close it.

## Releasing

Only the owner releases (CLAUDE.md). Nothing below happens by itself.

**Once, before the first release** (GitHub, the repository's Settings):

1. Environments: make `release`, with yourself as required reviewer and deployment limited to
   tags `v*`.
2. Rules, tags: only you may create, move or delete `v*`.
3. Secrets and variables, Actions, Variables: `RELEASES_ENABLED` = `true`. Until this exists, the
   release workflow skips every job.

**For each release:**

1. `python3 -I packaging/package.py bump X.Y.Z` writes the version, dates the changelog and lists the
   release in the metainfo. Read the changelog section: it becomes the release's notes. Commit
   "Release X.Y.Z: <headline>", push, wait for CI.
2. Tag that commit `vX.Y.Z` and push the tag.
3. Actions, Release, Run workflow: choose the tag, type the version. It builds and tests every
   package again and waits for your approval, then makes a **draft** release with the packages,
   the two source archives and `SHA256SUMS`. Approve within five days: the built files are kept no
   longer.
4. Install the drafts' packages on real machines. Then publish the draft on GitHub, or delete it.
5. `python3 -I packaging/package.py bump X.Y+1.0-dev`, commit, push.

**Flathub:** the first time, a pull request to `flathub/flathub` with the files `package.py sources`
writes to `flatpak/flathub/` (the same manifest, reading the source archive from the GitHub
release) and `flatpak/cargo-sources.json`; it needs the screenshots, and Flathub's exception for
`--filesystem=home`.

**Not signed:** the .rpm and .deb files are downloads with checksums, not a repository: they do not
update themselves. A repository (COPR, the openSUSE Build Service, a PPA) needs an account in the
owner's name and a signing key, and would also rebuild the packages when a distribution's Qt
changes.
