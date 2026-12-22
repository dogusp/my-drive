// SPDX-License-Identifier: GPL-3.0-or-later
//
// Small things the account screens need of the desktop through Qt (`src/bridge/desktop.rs`):
// the clipboard, the local time and the system's clock format. The decisions are in Rust.
#pragma once

#include <cstdint>

#include "rust/cxx.h"

namespace my_drive {

struct LocalParts;

// Puts `text` on the clipboard. `secret` adds the hint Plasma's Klipper and other clipboard
// managers follow (`x-kde-passwordManagerHint` = `secret`): they keep it out of their history.
// Qt thread only, with a QGuiApplication; does nothing without one.
void copy_text(rust::Str text, bool secret);

// `seconds` since 1970 (UTC) in the system's time zone. Any thread.
LocalParts local_parts(std::int64_t seconds);

// The system's locale (LC_TIME) writes times with AM and PM. Any thread.
bool twelve_hour_clock();

} // namespace my_drive
