// SPDX-License-Identifier: GPL-3.0-or-later
//
// For the library's unit tests only (`src/bridge/test_objects.rs`): makes a QObject of the bridge
// from Rust, as QML would, and runs the events queued for the current thread. The window never
// calls these.
#pragma once

#include <memory>

#include "my-drive/src/bridge/accounts.cxxqt.h"
#include "my-drive/src/bridge/daemon_status.cxxqt.h"

namespace my_drive {

// A new `DaemonStatus`, with no parent.
std::unique_ptr<::DaemonStatus> new_daemon_status();

// A new `Accounts`, with no parent.
std::unique_ptr<::Accounts> new_accounts();

// Delivers the events posted to the current thread, `qt_thread().queue` calls included.
void process_events();

} // namespace my_drive
