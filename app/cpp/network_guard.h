// SPDX-License-Identifier: GPL-3.0-or-later
//
// The window makes no network requests (ARCHITECTURE §10): everything it shows comes from the
// daemon over D-Bus or from its own resources. The guard makes that a property of the QML
// engine rather than a promise of the views, in two layers:
//
// - a URL interceptor lets the engine load only `qrc:` (the window's own QML, fonts and
//   resources) and files inside the folders of its import path (the QML modules it imports,
//   Qt's own among them), without the program's own folder, which Qt puts there and the guard
//   removes, and without any folder the user can change (theirs, or writable by their group or
//   by everyone; not judged when running as root, who owns Qt's own folders). A file is allowed
//   only by where it really is: a path with `.` or `..` segments or a NUL (after
//   percent-decoding), a file on another host or one that does not exist is refused; symbolic
//   links are followed before the folder is compared, then the file and every folder between
//   the import folder and it must be ones the user cannot change either; and the engine is
//   handed the canonical path it was checked by. Any other URL, `file:` or remote, is replaced
//   by a resource that does not exist, so the load fails. This is defence in depth: other
//   programs of the same user are outside the window's threat model (ARCHITECTURE §4);
// - should a remote URL get past it, every request the engine would send (an Image or a
//   FontLoader with a remote source, an XMLHttpRequest, a remote QML file, in any thread, a
//   WorkerScript's included) fails at once with QNetworkReply::ContentAccessDenied, before any
//   connection is made.
#pragma once

#include <QtCore/QStringList>
#include <QtQml/QQmlEngine>

namespace my_drive {

// Installs the guard on `engine`: removes the program's folder from its import path, then
// installs both layers. Call it before the engine loads anything, after its import path is
// complete: the engine makes its network access managers through the factory this sets, the
// first time it needs one, and the folders the interceptor allows are those of the import path
// now.
void install_network_guard(QQmlEngine& engine);

// The same, also allowing the `writable` folders and everything in them, which the user may
// change. For the QML
// tests only, whose test files live in the source tree; the window never calls it.
void install_network_guard_allowing(QQmlEngine& engine, const QStringList& writable);

} // namespace my_drive
