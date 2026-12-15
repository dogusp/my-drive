// SPDX-License-Identifier: GPL-3.0-or-later
//
// Qt keeps three caches on disk, in the window's cache folder (~/.cache/my-drive), and reads
// them back on the next start: Qt Quick's graphics pipeline cache, Qt Gui's compiled shader
// programs and QML's compiled bytecode. The window keeps none of them, as defence in depth: what
// it runs then comes only from its own program and from Qt's root-owned modules, never from a
// file in the home folder. An unsandboxed program of the same user, which could write such a
// file, is outside the threat model anyway (ARCHITECTURE §4: it can read the token and the
// user's files too). What it costs is small: the window has a handful of shaders (text,
// rectangles, shapes), compiled in milliseconds at start, and its own QML is compiled ahead of
// time into the program, so QML's cache never held it anyway.
#pragma once

namespace my_drive {

// Turns the three caches off for this process: sets QT_DISABLE_SHADER_DISK_CACHE (read by Qt
// Gui and Qt Quick) and QML_DISABLE_DISK_CACHE. Call it first in `main`, before any thread
// starts and before the Qt application is created.
void disable_qt_disk_caches();

} // namespace my_drive
