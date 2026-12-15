# Desktop tests

Runs the my-drive window and daemon on **GNOME** and on **KDE Plasma's KWin**, each in a throw-away
rootless podman container with its own compositor, session bus and user, and drives the window
with **real key events sent through the compositor**. A third container boots **systemd** and
checks the packaged user unit and D-Bus activation file under **dbus-broker**, the session bus of
every Fedora desktop. Run it for every milestone, before it is marked done (CLAUDE.md: the app
runs on GNOME and KDE Plasma), and whenever the window, its link to the daemon, the daemon's
start-up or `packaging/` changes.

It never touches the session it is started from: no units, no services on your session bus, no
screenshots of your screen (the one trace rootless podman itself leaves is below, under
"Containers"). The containers have no network. The scripts that run inside the containers
(`entrypoint.sh`, `drive.py`, `systemd_checks.py`) refuse to run anywhere else: they exit with
status 2 unless `/run/.containerenv` exists (podman writes it into every container) and
`MY_DRIVE_DESKTOP_TESTS=1` is set (`run.sh` passes it), because on a real session they would
change your appearance settings, stop your own daemon and, as root, rewrite `/run` and
`/usr/local`.

## Running it

```bash
cargo build -p my-drive -p my-drived --features my-drive/dev-unchecked-daemon --locked
tools/desktop-tests/run.sh                        # all three; prints where the output went
tools/desktop-tests/run.sh --desktop gnome        # one of gnome, kde, systemd
tools/desktop-tests/run.sh --out /some/folder     # a chosen output folder
tools/desktop-tests/run.sh --build                # rebuild the images from scratch
tools/desktop-tests/run.sh --desktop gnome -- --schemes light --qt-logging 'qt.quick.focus=true'
```

Options after `--` go to `drive.py` on GNOME and KDE; `--schemes` takes `light,dark` (the
default), `dark,light`, `light` or `dark`. The systemd checks take no options and refuse any
(exit status 2).

### The images

The first run builds the images (`localhost/my-drive-desktop-{gnome,kde,systemd}:45`, 0.5 to
1.5 GB each). They hold the distribution's Qt, compositor or init only; the binaries under test
and the files from `packaging/` are mounted read-only, so the images are rebuilt only when Fedora
moves on. The host builds the binaries against its own Qt, so the host and the images must be the
same Fedora release (45) with the same Qt: each image records the `qt6-qtbase` it was built with
(`/usr/share/my-drive-desktop-tests/qt6-qtbase.version`), and `run.sh` compares it with the
host's before every run. An image with another Qt is rebuilt from scratch; if the rebuilt one
still differs (the host is behind Fedora's updates, or ahead of them), the run stops with status
2 and says which. On a host without Fedora's `qt6-qtbase` the run stops the same way.
`--build` rebuilds from scratch every time: `podman build --pull=newer --no-cache`, so a newer
base image and every package update come in.

**KWin needs a GPU render node.** Its virtual output composites with OpenGL ES only and quits
without a render device, so `run.sh` passes the first `/dev/dri/renderD*` whose driver Mesa
has (`--render-node` to choose; NVIDIA's own user space is not in the image). A render node draws
off screen and shows nothing on your displays. GNOME needs no GPU: Mutter draws with Mesa's
software renderer.

Exit status: `0` every check passed, `1` a check failed, `2` the harness itself could not run
(the log says why): a wrong command line (an option without its value, a missing `--bin` folder,
a `--render-node` that is not a device, a path holding `:`, which podman cannot mount), a failed
image build, podman's own errors, a container killed at its time limit, or Ctrl+C. **Ctrl+C**
(or `SIGTERM`) removes every container of the run (`podman rm --force --time 5`) and exits with
2; nothing is left running.

### Containers

Each target runs in its own container, named `my-drive-desktop-tests-<target>-<pid of run.sh>`
(the short one that reads an image's Qt version: `…-qt-<target>-<pid>`), which is removed when
the target ends, and by a trap when `run.sh` ends any other way. This is everything a container
gets beyond podman's rootless defaults, and why:

| Option | Targets | Why |
| --- | --- | --- |
| `--network=none` | all | nothing under test may need the network |
| `--userns=keep-id:uid=1000,gid=1000` | all | your user is the container's `tester` (uid 1000, whatever your own uid is), so the output folder stays yours |
| `--user root` | all | the entry point sets up what a login would (system bus, runtime folder, files under `/usr/local`), then runs everything else as `tester`; root here is root of the user namespace only |
| `--security-opt label=disable` | all | the binaries, `packaging/` and the output folder are mounted from the host as they are, without relabelling your files for SELinux |
| `--security-opt no-new-privileges` | GNOME, KDE | no program in the container gains privileges through setuid or file capabilities. The one effect on the run: the system bus cannot start services through its setuid launch helper, so GNOME's UDisks2 and RealtimeKit are not started (nothing here uses them; the session behaves as on a machine without them). Not for systemd: it would give every process `no_new_privs`, and the check that the unit itself sets it on the daemon could no longer tell (with it, the daemon and the user manager both showed `NoNewPrivs: 1` and the check failed) |
| `--timeout 600` | all | podman kills a container still running after ten minutes; a passing run takes under a minute, one whose checks time out a few |
| `--env MY_DRIVE_DESKTOP_TESTS=1`, `MY_DRIVE_IMAGE`, `MY_DRIVE_BASE_IMAGE` | all | the scripts' guard (above), and the image and its base image's digest for `results.json` |
| `--device <render node>` | KDE | KWin composites only with OpenGL on a GPU; a render node draws off screen and shows nothing on your displays |
| `--cap-add=SYS_NICE` | KDE | `kwin_wayland` carries `cap_sys_nice` as a file capability, and a program whose file capability is outside the container's bounding set cannot be started at all; with `no-new-privileges` it starts without gaining it |
| `--systemd=always` | systemd | systemd as PID 1, as on a booted machine |

`/dev/shm` keeps podman's default size (64 MB): sampled every one to two seconds through a
whole GNOME and a whole KDE run, it held no file at all.

Rootless podman registers a transient systemd scope for every container in your own user
manager (a transient `libpod-<container id>.scope`, "libcrun container"; `systemctl --user
list-units 'libpod-*'` shows it while the container runs). It goes away with the container; it is the only
thing a run adds to your session, and it holds no unit or service of my-drive.

## What it does

| File | Role |
| --- | --- |
| `gnome.Containerfile` | Fedora with GNOME Shell (run `--headless --unsafe-mode` with a 1280×800 virtual monitor), the GNOME portal, Qt's Wayland decorations |
| `kde.Containerfile` | Fedora with KWin (`kwin_wayland --virtual`, 1280×800), Breeze, Plasma's Qt platform theme and portal, and `kwin-key` |
| `systemd.Containerfile` | Fedora booting systemd, with dbus-broker and the window's Qt (offscreen) |
| `kwin-key/kwin-key.c` | types keys into KWin through its fake-input protocol, as a remote desktop does; `press:alt tab wait:2500 release:alt` holds a key across others (the window switcher). It checks the whole command line before typing (key names joined by single `+`, none empty; `wait:` takes digits only) and exits 1 with the compositor's error when the connection fails; built with `-std=c17 -Wall -Wextra -Wpedantic -Werror` |
| `scripts/entrypoint.sh` | GNOME and KDE, in the container, as root: a system bus, the user's runtime folder, the packaged D-Bus activation file pointing at the mounted daemon, and the window installed as a package installs it under `/usr/local` (the binary on `PATH`, the packaged desktop entry unchanged, the icons in `hicolor`, the icon cache refreshed); then the driver as user `tester` on a fresh session bus (the reference `dbus-daemon`, which starts `Exec=` itself) |
| `scripts/drive.py` | starts the compositor, plays the keyboard scenarios, checks them, takes the screenshots |
| `scripts/systemd_checks.py` | the systemd checks, as root in the booted container, acting as `tester` |
| `run.sh` | builds the images when needed (and when their Qt is not the host's), runs each target in its own container and removes it, also on Ctrl+C |

**Keys** go through the compositor exactly as a keyboard's would: on GNOME through Mutter's
remote desktop API (`org.gnome.Mutter.RemoteDesktop`, `NotifyKeyboardKeysym`), on KWin through
`org_kde_kwin_fake_input` (`kwin-key`). KWin offers fake input, screenshots and scripting only to
programs it trusts; inside the container it runs with `KWIN_WAYLAND_NO_PERMISSION_CHECKS=1` and
`KWIN_SCREENSHOT_NO_PERMISSION_CHECKS=1`. GNOME's screenshot and `Eval` interfaces need
`--unsafe-mode`. Before it types into a new window, the harness waits until the compositor says the
window has keyboard focus (GNOME: `Eval` of the focus window; KWin: a one-line KWin script whose `print()`
lands in KWin's log).

**Light and dark** are set the way the user sets them: GNOME's `color-scheme` and
`text-scaling-factor` with `gsettings`; on Plasma, `kdeglobals` written as System Settings writes
it (the Breeze colour scheme's groups, `ColorScheme`, the general `font`) followed by KConfig's
change signal. The window reads both through the Settings portal, as on a real desktop.

### The keyboard checks (GNOME and KDE), each in light and in dark (DESIGN §4.3, §4.5)

1. The window, started by the desktop entry's `Exec=` line, starts the daemon through D-Bus
   activation (the packaged `.service` file) and shows the running page; it has keyboard focus;
   the page is drawn in the scheme asked for; the portal's scheme reaches the window.
   **The desktop entry and icon** (packaging/README.md): the portal takes the window's app id
   (a `dbus-monitor` on the session bus sees the window's own connection call
   `org.freedesktop.host.portal.Registry.Register("io.github.dogusp.MyDrive")` and the portal
   answer it with success; the window's connection is told apart by its process id); the
   compositor matches the window to the entry (GNOME Shell: `Shell.WindowTracker` gives the app
   `io.github.dogusp.MyDrive.desktop` with the icon `io.github.dogusp.MyDrive`; KWin: the window's
   `desktopFileName` is `io.github.dogusp.MyDrive`); and a screenshot where the icon shows beyond
   the title bar: GNOME's overview (window thumbnail and dash), KWin's window switcher (Alt+Tab
   held through `kwin-key`). On KWin the title bar's icon is in every window screenshot.
2. **Ctrl+W** closes the window (exit status 0) and the daemon keeps running, same process.
3. A new window uses the running daemon; **Ctrl+Q** closes it, the daemon keeps running.
4. `SIGTERM` to the daemon: the window shows "my-drive stopped" and does not restart it.
5. **Tab** gives **Start again** a visible focus ring (the screenshot gains the ring's accent
   pixels).
6. **Space** presses it: a new daemon starts and the running page returns. **Enter** does too.
7. With the stopped page showing, `my-drived` started by hand: the page leaves by itself.
8. **Not our service** (DESIGN §4.5): a window started without the development variable (below)
   refuses a daemon started by hand, because this session has no systemd user manager to ask;
   the page is drawn in the scheme asked for; **Try again** (Tab, Space) checks again and starts
   nothing.

These containers have no systemd: their session bus is the reference `dbus-daemon`, which starts
`Exec=` itself. So the window's owner check (ARCHITECTURE §4) refuses every owner here (a
session without a systemd user manager fails closed), and every window except the one of step 8
runs with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1`, which only a debug build made with the
`dev-unchecked-daemon` feature honours: run these targets with the binaries of the `cargo build`
above (the default `--bin`), not a release build. The check itself is tested against a real
systemd in the third container.

At the end, over every window of the run: each window's connection registered the app id and the
portal took it (a second `Register` refused only with "Connection already associated with an
application ID", after a first one that succeeded, counts as taken; see below), and no window's
log says "App info not found".

Then, per scheme: text scale 1.5 (GNOME `text-scaling-factor`; Plasma's general font at 15 pt)
reaches the window at start, and on GNOME a change back to 1.0 and a switch of light/dark are
followed while the window is open. On GNOME, the frame Qt draws with its `adwaita` and its
`bradient` decoration plugins, and which of the two Qt picks by itself.

### The systemd checks (`--desktop systemd`)

The window runs offscreen; what it shows is read from its log (`MY_DRIVE_LOG=debug`), where every
input of its connection state machine is written.

The unit is installed as a package installs it: root-owned, in `/usr/local/lib/systemd/user`;
the failure scenarios change it with drop-ins in `/etc/systemd/user/my-drived.service.d/`, as an
administrator would. Both are folders the owner check trusts.

1. `my-drived.service` loads on this systemd from that file; every sandbox option is in effect
   (`systemctl --user show`); `systemd-analyze --user verify` is clean; the journal has no
   complaint about the unit.
2. `busctl --user get-property … Version` activates the daemon **through the unit** (the unit is
   active and its main process owns the name, with `no_new_privs` and a seccomp filter); the
   window does the same, its owner check passes (`verification="SystemdUnit"` in its log), and
   it shows the running page; closing the window leaves the unit running.
3. A daemon that exits 1 at start (a drop-in with a wrapper): the window shows "my-drive stopped"
   with "It couldn't be started: …", not "isn't installed".
4. No activation file: "It isn't installed for this session, so it can't be started from here."
5. docs/DEVELOPMENT.md's activation file for a build tree (`Name=` and `Exec=` only, no unit):
   dbus-broker runs it in a transient unit of its own (`dbus-:1.2-…@0.service`), which the
   window refuses ("Not our service"); a window with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1` reaches it
   (recorded as *not verified* when the window under test was built without the
   `dev-unchecked-daemon` feature or debug assertions, and so ignores it).
6. **The owner check** against this systemd and dbus-broker, the user manager on the session bus
   vouched for by the system manager on the system bus: a `my-drived` started by hand that
   owns the name first is refused and nothing is started in its place; when it goes and the unit
   takes the name, the window checks the new owner and shows the running page; a transient
   `my-drived.service` (`systemd-run --user --unit=my-drived.service`) is refused; a
   `my-drived` the user started in a transient unit and moved into the running unit's cgroup
   (`cgroup.procs`) is refused, as it is not the unit's main process; a drop-in in
   `~/.config/systemd/user/my-drived.service.d/` and a copy of the unit in
   `~/.config/systemd/user/` (which systemd then loads instead of the packaged one) are refused
   with their paths; a debug window with `MY_DRIVE_DEV_UNCHECKED_DAEMON=1` uses the daemon
   started by hand and logs that it did not check it.
7. `SIGKILL` is restarted (`Restart=on-failure`); exit 3 (another daemon owns the name) and exit
   2 (a wrong command line) are not (`RestartPreventExitStatus=2 3`).

Every check is observed from outside the window: its process, its log, the daemon's name on the
bus, the unit's state, the pixels of a screenshot. A screenshot is only a record; the checks are
what decide.

## Output

Per target, in `<out>/<target>/`: numbered screenshots (`NN-<scheme>-<state>.png` for the window
with its frame, `…-screen.png` for the whole screen), `results.json` (every check, passed, failed
or not verified, with what was seen; its first entry, `environment`, names the image, the base
image's digest, the `qt6-qtbase` the window ran with and the compositor's or systemd's version),
`packages.txt` (`rpm -qa`, sorted: every package of the image), `window-NN.log` (each window's log), the compositor's log,
`session.log` (everything, including the daemons started by activation), `dbus-monitor.log`
(every call to the portal and every answer on the session bus); for systemd also
`systemctl-show.txt` and `journal-user.txt`. Every file is yours (through keep-id), and a
folder `run.sh` creates is `0700`. Look at the screenshots: the checks cannot judge
spacing, text or the frame.

**A second `Register` from the first window.** When the window's own first portal call is what
starts `xdg-desktop-portal` (on KDE here, where nothing else uses the portal before the window),
Qt sends `Register` twice on the same connection: the first is answered with success, the second
with "Connection already associated with an application ID", which Qt writes to the window's log as
a warning. The app id is registered; the warning is noise from Qt. Windows started while the portal
is already running (every window on GNOME, every later one on KDE) call it once.

## What it does not cover

- **Plasma's live changes**: in the container, Plasma's portal receives KConfig's change signal
  but keeps answering with what it read at start, so a light/dark or text scale change while the
  window is open is recorded as *not verified* on KDE (it is checked on GNOME). Between windows
  the harness restarts the portal backend, as a session that starts with those settings would.
- **X11**: both desktops run on Wayland only (GNOME 49 and later have no X11 session; Plasma's
  is not exercised here).
- **The real shells' panels and the tray**: GNOME Shell runs headless without extensions; KWin
  runs without Plasma's shell (`plasmashell`), so there is no panel, task manager or system tray:
  the icon is shown in KWin's title bar and window switcher, not in a Plasma task manager.
- **Screen readers**: the accessibility tree is not inspected here.
- **Mouse**: only the pointer is parked out of the way; clicks are covered by the QML tests.
