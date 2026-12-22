// SPDX-License-Identifier: GPL-3.0-or-later
#include "my-drive/cpp/test_objects.h"

#include <QtCore/QCoreApplication>

namespace my_drive {

std::unique_ptr<::DaemonStatus> new_daemon_status()
{
    return std::make_unique<::DaemonStatus>();
}

std::unique_ptr<::Accounts> new_accounts()
{
    return std::make_unique<::Accounts>();
}

void process_events()
{
    QCoreApplication::processEvents();
}

} // namespace my_drive
