// SPDX-License-Identifier: GPL-3.0-or-later
#include "my-drive/cpp/qt_messages.h"

#include "my-drive/src/bridge/qt_messages.cxx.h"

#include <QtCore/QByteArray>
#include <QtCore/QString>
#include <QtCore/QtLogging>

#include <cstdint>
#include <cstring>

namespace {

my_drive::QtLevel level(QtMsgType type)
{
    switch (type) {
    case QtDebugMsg:
        return my_drive::QtLevel::Debug;
    case QtInfoMsg:
        return my_drive::QtLevel::Info;
    case QtWarningMsg:
        return my_drive::QtLevel::Warning;
    case QtCriticalMsg:
        return my_drive::QtLevel::Critical;
    case QtFatalMsg:
        return my_drive::QtLevel::Fatal;
    }
    return my_drive::QtLevel::Warning;
}

rust::Slice<const std::uint8_t> bytes(const char* text, std::size_t size)
{
    return rust::Slice<const std::uint8_t>(reinterpret_cast<const std::uint8_t*>(text), size);
}

// Qt calls this from any thread; the Rust side only logs. For a fatal message Qt aborts the
// process after it returns, as it does with its own handler.
void forward(QtMsgType type, const QMessageLogContext& context, const QString& message)
{
    const QByteArray text = message.toUtf8();
    const char* category = context.category != nullptr ? context.category : "";
    // The QML file the message comes from, when it comes from QML code (the engine passes it);
    // empty for Qt's own C++, whose release builds pass no file.
    const char* file = context.file != nullptr ? context.file : "";
    my_drive::forward_qt_message(level(type), bytes(category, std::strlen(category)),
                                 bytes(file, std::strlen(file)), context.line,
                                 bytes(text.constData(), static_cast<std::size_t>(text.size())));
}

} // namespace

namespace my_drive {

void install_qt_message_handler()
{
    qInstallMessageHandler(forward);
}

} // namespace my_drive
