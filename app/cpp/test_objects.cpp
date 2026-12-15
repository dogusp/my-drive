// SPDX-License-Identifier: GPL-3.0-or-later
#include "my-drive/cpp/test_objects.h"

#include <QtCore/QCoreApplication>

namespace my_drive {

std::unique_ptr<::DaemonStatus> new_daemon_status()
{
    return std::make_unique<::DaemonStatus>();
}

void process_events()
{
    QCoreApplication::processEvents();
}

} // namespace my_drive
