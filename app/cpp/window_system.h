// SPDX-License-Identifier: GPL-3.0-or-later
//
// What the window asks of the desktop's window system that Qt's public API does not give
// (DESIGN §4.1): taking the launch ids out of the environment before any thread starts, handing
// them to the compositor or the X server without the environment, raising the window when
// another start asks, the size of the screens, and closing the window as if the user did.
//
// Every decision is made in Rust (`src/launch.rs`, `src/single_instance.rs`,
// `src/window_state.rs`): these functions only carry it out, each on the platform where it means
// something, and do nothing elsewhere (the offscreen platform of the tests, say).
//
// - Wayland: the activation token is given to the compositor through xdg-activation-v1, bound
//   for each activation on the window's own Wayland connection (Qt's, from
//   QNativeInterface::QWaylandApplication) with an event queue of its own, and released right
//   after: nothing is kept between activations, so a reconnected display (QT_WAYLAND_RECONNECT)
//   never meets a stale object, and Qt's dispatching never sees ours. The window's surface comes
//   from the platform's native interface ("surface").
// - X11: the startup id of the window's own launch and the user time it carries are handed to
//   Qt's xcb plugin through the functions it exports for this ("setstartupid", "setapptime",
//   "setappusertime"), as KDE's own applications do; for a later start, only its startup
//   sequence is ended (the "remove" message, sent here because Qt sends it only when a window is
//   mapped). A later start's user time is never used: it comes from another program.
//
// The QPA header used here (qpa/qplatformnativeinterface.h) is Qt's semi-private API: it may
// change between Qt minor versions, so the program is built against the Qt it runs with
// (ARCHITECTURE §9).
#pragma once

#include <cstdint>

#include <QtQml/QQmlEngine>

#include "rust/cxx.h"

namespace my_drive {

// Removes XDG_ACTIVATION_TOKEN and DESKTOP_STARTUP_ID from the environment.
//
// Safety: changes the environment, which is undefined behaviour while another thread may read
// it. Rust calls it only after checking that the process has one thread.
void forget_launch_environment();

// X11 only, before the window is first created: gives Qt's xcb plugin the startup id (so it ends
// the launcher's startup sequence when the window maps) and the user time it carries (`time`, 0
// for none), so the window manager lets the new window take the focus; and puts the id on the
// first top-level window as _NET_STARTUP_ID as soon as its X window exists, before it is mapped,
// where the window manager looks for it (Qt itself sets it only on its client leader, and only
// when that already exists, which it does not before the first window). An empty `startup_id`
// gives none.
void give_startup_id(rust::Str startup_id, std::uint32_t time);

// Remembers the window the engine loaded (its first root object that is a window), for the
// functions below, and tells Rust (window_closed) when the user closes it. Call it after the
// engine has loaded the window.
void attach_window(QQmlEngine& engine);

// Wayland only, right after the window was first shown: activates it with the token this start
// was launched with. An empty `token` does nothing.
void activate_shown_window(rust::Str token);

// From any thread: queues, on the Qt thread, showing the attached window again for another
// start. The queued call takes what to show with from Rust (take_show_request), so requests that
// arrive while one is queued are merged into it. Call it only while the application exists.
void post_show_window();

// Qt thread only: asks for the user's attention on the attached window (its entry in the
// taskbar or the dash is marked), when it is not the active one (QWindow::alert). The desktop
// ends it when the window is activated.
void alert_window();

// From any thread: queues QCoreApplication::quit() on the Qt thread, the way closing the window
// ends the program (a SIGTERM or SIGINT). Does nothing without an application.
void post_quit();

// The size of the largest available area (without panels, where the window system tells them)
// among the screens, in logical pixels. False when there is no screen (an empty one, as Qt's
// placeholder is while a Wayland compositor has no output, counts as none).
bool largest_available_size(std::int32_t& width, std::int32_t& height);

// The size of the available area of the screen the attached window is on, in logical pixels.
// False without a window or a screen, or when the screen is empty (Qt's placeholder).
bool window_screen_available_size(std::int32_t& width, std::int32_t& height);

} // namespace my_drive
