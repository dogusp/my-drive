// SPDX-License-Identifier: GPL-3.0-or-later
#include "my-drive/cpp/desktop.h"

#include "my-drive/src/bridge/desktop.cxx.h"

#include <QtCore/QDateTime>
#include <QtCore/QLocale>
#include <QtCore/QMimeData>
#include <QtGui/QClipboard>
#include <QtGui/QGuiApplication>

namespace my_drive {

void copy_text(rust::Str text, bool secret)
{
    // `qGuiApp` casts without looking: the unit tests run with a QCoreApplication.
    if (qobject_cast<QGuiApplication*>(QCoreApplication::instance()) == nullptr)
        return;
    auto* data = new QMimeData; // The clipboard takes it.
    data->setText(QString::fromUtf8(text.data(), static_cast<qsizetype>(text.size())));
    if (secret)
        data->setData(QStringLiteral("x-kde-passwordManagerHint"), QByteArrayLiteral("secret"));
    QGuiApplication::clipboard()->setMimeData(data);
}

LocalParts local_parts(std::int64_t seconds)
{
    const QDateTime moment = QDateTime::fromSecsSinceEpoch(seconds);
    const QDate date = moment.date();
    const QTime time = moment.time();
    return LocalParts { date.year(), date.month(), date.day(), time.hour(), time.minute() };
}

bool twelve_hour_clock()
{
    // "AP"/"Ap"/"ap"/"a" is the only use of the letter A in Qt's time formats, outside quotes.
    const QString format = QLocale::system().timeFormat(QLocale::ShortFormat);
    bool quoted = false;
    for (const QChar letter : format) {
        if (letter == QLatin1Char('\''))
            quoted = !quoted;
        else if (!quoted && letter.toLower() == QLatin1Char('a'))
            return true;
    }
    return false;
}

} // namespace my_drive
