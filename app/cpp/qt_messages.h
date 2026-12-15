// SPDX-License-Identifier: GPL-3.0-or-later
//
// Qt's own messages (its warnings, QML's console and errors) go to the window's log rather than
// straight to standard error: there they are escaped, cut to the log's line length and given
// the journal's priority, as every other line of the window (ARCHITECTURE §12).
#pragma once

namespace my_drive {

// Sends every message Qt logs from now on to `forward_qt_message` (`src/bridge/qt_messages.rs`).
// Call it once, before the Qt application is created, so its first messages are caught too.
void install_qt_message_handler();

} // namespace my_drive
