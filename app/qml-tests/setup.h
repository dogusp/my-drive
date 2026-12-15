// Qt Quick Test's setup object (`quick_test_main_with_setup`): prepares each QML engine the
// tests run in as the window prepares its own (`app/src/main.rs`), and gives the tests
// `engineProbe`, which reaches the engine's network access manager directly. Moc'd by
// cxx-qt-build.
#pragma once

#include <QtCore/QByteArray>
#include <QtCore/QCoreApplication>
#include <QtCore/QEventLoop>
#include <QtCore/QFileInfo>
#include <QtCore/QLibraryInfo>
#include <QtCore/QObject>
#include <QtCore/QPointer>
#include <QtCore/QString>
#include <QtCore/QStringList>
#include <QtCore/QTimer>
#include <QtCore/QUrl>
#include <QtCore/QVersionNumber>
#include <QtNetwork/QNetworkAccessManager>
#include <QtNetwork/QNetworkReply>
#include <QtNetwork/QNetworkRequest>
#include <QtQml/QQmlContext>
#include <QtQml/QQmlEngine>

#include <utility>

namespace my_drive {
// Defined by the window (`app/cpp/network_guard.cpp`), which this crate links.
void install_network_guard_allowing(QQmlEngine& engine, const QStringList& writable);
} // namespace my_drive

// Sends requests through the engine's own network access manager, past the URL interceptor,
// so the tests check the guard's second layer on its own.
class EngineProbe : public QObject
{
    Q_OBJECT

public:
    explicit EngineProbe(QQmlEngine* engine)
        : QObject(engine)
        , engine_(engine)
    {
    }

    // GETs `url` through the engine's manager and returns the reply's QNetworkReply::NetworkError
    // once it has finished, or -1 when it has not finished within five seconds (a manager that
    // connected and waits for an answer).
    Q_INVOKABLE int managerError(const QString& url)
    {
        QNetworkAccessManager* manager = engine_->networkAccessManager();
        QNetworkReply* reply = manager->get(QNetworkRequest(QUrl(url)));
        if (!reply->isFinished()) {
            QEventLoop loop;
            connect(reply, &QNetworkReply::finished, &loop, &QEventLoop::quit);
            QTimer::singleShot(5000, &loop, &QEventLoop::quit);
            loop.exec();
        }
        const int error = reply->isFinished() ? static_cast<int>(reply->error()) : -1;
        reply->abort();
        reply->deleteLater();
        return error;
    }

    // The engine's import path as it is now: its folders on disk, canonical (those that
    // exist).
    Q_INVOKABLE QStringList importPaths() const
    {
        QStringList folders;
        for (const QString& entry : engine_->importPathList()) {
            const QString canonical = QFileInfo(entry).canonicalFilePath();
            if (!entry.startsWith(QLatin1Char(':')) && !canonical.isEmpty()) {
                folders.append(canonical);
            }
        }
        return folders;
    }

    // Whether the Qt the tests run against (the libraries loaded, not the headers built
    // against) is `major`.`minor` or later: for Qt's own messages that only some versions print.
    Q_INVOKABLE bool qtAtLeast(int major, int minor) const
    {
        return QLibraryInfo::version() >= QVersionNumber(major, minor);
    }

    // The test program's folder, canonical.
    Q_INVOKABLE QString programFolder() const
    {
        return QFileInfo(QCoreApplication::applicationDirPath()).canonicalFilePath();
    }

private:
    QQmlEngine* engine_;
};

class QuickTestSetup : public QObject
{
    Q_OBJECT

public:
    // `tests` is the folder of the `tst_*.qml` files, which the engines load as files.
    explicit QuickTestSetup(QString tests)
        : tests_(std::move(tests))
    {
    }

public Q_SLOTS:
    // Called by Qt Quick Test with each engine, before any test file loads. The guard is the
    // window's, allowing besides the tests' own folder (which lies in the source tree, so the
    // user can write to it) and the runner's allowed folder (`src/lib.rs`, ALLOWED_FOLDER). The
    // runner's writable folders (WRITABLE_FOLDER, READ_ONLY_FOLDER) and root's folder with one
    // of the user's in it (JUDGED_FOLDER) join the import path first, as ordinary entries: the
    // guard must refuse the first two, and the user's files in the third.
    void qmlEngineAvailable(QQmlEngine* engine)
    {
        for (const char* name :
             {"MY_DRIVE_QML_TESTS_WRITABLE_FOLDER", "MY_DRIVE_QML_TESTS_READ_ONLY_FOLDER",
              "MY_DRIVE_QML_TESTS_JUDGED_FOLDER"}) {
            const QByteArray folder = qgetenv(name);
            if (!folder.isEmpty()) {
                engine->addImportPath(QString::fromLocal8Bit(folder));
            }
        }
        QStringList allowed{tests_};
        const QByteArray folder = qgetenv("MY_DRIVE_QML_TESTS_ALLOWED_FOLDER");
        if (!folder.isEmpty()) {
            allowed.append(QString::fromLocal8Bit(folder));
        }
        my_drive::install_network_guard_allowing(*engine, allowed);
        engine->rootContext()->setContextProperty(QStringLiteral("engineProbe"),
                                                  new EngineProbe(engine));
    }

private:
    QString tests_;
};
