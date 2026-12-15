// SPDX-License-Identifier: GPL-3.0-or-later
#include "my-drive/cpp/network_guard.h"

#include <QtCore/QCoreApplication>
#include <QtCore/QDir>
#include <QtCore/QFile>
#include <QtCore/QFileInfo>
#include <QtCore/QMetaObject>
#include <QtCore/QStringList>
#include <QtCore/QUrl>
#include <QtNetwork/QNetworkAccessManager>
#include <QtNetwork/QNetworkReply>
#include <QtNetwork/QNetworkRequest>
#include <QtQml/QQmlAbstractUrlInterceptor>
#include <QtQml/QQmlNetworkAccessManagerFactory>

#include <memory>
#include <vector>

#include <sys/stat.h>
#include <unistd.h>

namespace {

// Whether the user running the window could change what `path` holds, or replace it: it is
// theirs, or its group (one of the user's) or everyone may write to it. A path that cannot be
// examined counts as changeable.
//
// Judged by ownership and mode rather than access(W_OK): a folder of the user's own with its
// write bits off is still one they can open up again.
bool user_can_change(const QString& path)
{
    struct stat status {};
    if (::stat(QFile::encodeName(path).constData(), &status) != 0) {
        return true;
    }
    if (status.st_uid == ::geteuid() || (status.st_mode & S_IWOTH) != 0) {
        return true;
    }
    if ((status.st_mode & S_IWGRP) == 0) {
        return false;
    }
    if (status.st_gid == ::getegid()) {
        return true;
    }
    const int count = ::getgroups(0, nullptr);
    if (count < 0) {
        return true;
    }
    std::vector<gid_t> groups(static_cast<std::size_t>(count));
    if (::getgroups(count, groups.data()) < 0) {
        return true;
    }
    for (const gid_t group : groups) {
        if (group == status.st_gid) {
            return true;
        }
    }
    return false;
}

// Whether the writable-folder rule applies: not for root, who owns Qt's own folders, so the rule
// would refuse everything.
bool judging_writable() { return ::geteuid() != 0; }

// A folder the guard allows files from.
struct AllowedFolder
{
    // Canonical.
    QString path;
    // Whether each file in it, and each folder between it and the file, must be one the user
    // cannot change. False only for the folders the QML tests allow explicitly.
    bool judged;
};

// A reply that has already failed: no data, error ContentAccessDenied.
class RefusedReply final : public QNetworkReply
{
public:
    RefusedReply(QNetworkAccessManager::Operation operation,
                 const QNetworkRequest& request,
                 QObject* parent)
        : QNetworkReply(parent)
    {
        setRequest(request);
        setUrl(request.url());
        setOperation(operation);
        QNetworkReply::open(QIODevice::ReadOnly | QIODevice::Unbuffered);
        setError(QNetworkReply::ContentAccessDenied,
                 QStringLiteral("The my-drive window makes no network requests."));
        setFinished(true);
        // As Qt's own replies do, the signals come from the event loop, after the caller has
        // connected to them.
        QMetaObject::invokeMethod(
            this,
            [this] {
                Q_EMIT errorOccurred(QNetworkReply::ContentAccessDenied);
                Q_EMIT finished();
            },
            Qt::QueuedConnection);
    }

    void abort() override {}
    qint64 bytesAvailable() const override { return 0; }
    bool isSequential() const override { return true; }

protected:
    qint64 readData(char*, qint64) override { return -1; }
};

// A network access manager that never connects anywhere: every request is refused.
class RefusingManager final : public QNetworkAccessManager
{
public:
    using QNetworkAccessManager::QNetworkAccessManager;

protected:
    QNetworkReply* createRequest(Operation operation,
                                 const QNetworkRequest& request,
                                 QIODevice*) override
    {
        return new RefusedReply(operation, request, this);
    }
};

// What the engine asks for a manager, once per thread that needs one.
class RefusingFactory final : public QQmlNetworkAccessManagerFactory
{
public:
    QNetworkAccessManager* create(QObject* parent) override
    {
        return new RefusingManager(parent);
    }
};

// Where a refused URL is sent instead: a resource that does not exist, so the load fails, and
// the element's own warning ("Cannot open: qrc:/…/refused-by-the-url-guard") says why. The
// interceptor does not warn itself: the engine asks it about the same URL more than once.
const QUrl refused(QStringLiteral("qrc:/io/github/dogusp/MyDrive/refused-by-the-url-guard"));

// Lets the engine load only the window's own resources (qrc:) and the QML modules it imports
// from the folders of its import path (Qt's own, on disk); every other URL, file: and remote
// alike, is replaced by `refused`. Immutable once made, so safe on the engine's loader
// threads.
class LocalOnlyInterceptor final : public QQmlAbstractUrlInterceptor
{
public:
    explicit LocalOnlyInterceptor(std::vector<AllowedFolder> folders)
        : folders_(std::move(folders))
    {
    }

    QUrl intercept(const QUrl& url, DataType) override
    {
        if (url.isEmpty() || url.scheme() == QLatin1String("qrc")) {
            return url;
        }
        const QUrl file = allowed_file(url);
        return file.isEmpty() ? refused : file;
    }

private:
    // The file `url` names, as a `file:` URL of its canonical path, when that path lies inside
    // one of the folders; an empty URL otherwise. The engine then loads exactly the path checked
    // here, not another spelling of it.
    QUrl allowed_file(const QUrl& url) const
    {
        // file://host/… names a file on another machine.
        if (!url.isLocalFile() || !url.host().isEmpty()) {
            return {};
        }
        // Percent-decoded as the engine would open it (`%2E`, `%2F` and `%00` included). A path
        // with a `.` or `..` segment or a NUL is refused outright, not cleaned: the kernel
        // resolves `..` after following symbolic links, so no lexical rewrite says which file
        // such a path opens.
        const QString path = url.toLocalFile();
        if (!QDir::isAbsolutePath(path) || path.contains(QChar(u'\0'))) {
            return {};
        }
        for (const QStringView segment : QStringView(path).split(u'/')) {
            if (segment == u"." || segment == u"..") {
                return {};
            }
        }
        // Where the path really leads; a path that cannot be resolved (it does not exist) is
        // refused, there is nothing to load there anyway.
        const QString canonical = QFileInfo(path).canonicalFilePath();
        if (canonical.isEmpty()) {
            return {};
        }
        for (const AllowedFolder& folder : folders_) {
            if (!canonical.startsWith(folder.path + QLatin1Char('/'))) {
                continue;
            }
            if (folder.judged && changeable_below(folder.path, canonical)) {
                return {};
            }
            return QUrl::fromLocalFile(canonical);
        }
        return {};
    }

    // Whether the user could change `file` or one of the folders between `folder` (excluded,
    // judged when the guard was installed) and it: a folder of the user's inside Qt's own,
    // say, or a file of theirs.
    static bool changeable_below(const QString& folder, const QString& file)
    {
        if (!judging_writable()) {
            return false;
        }
        for (QString path = file; path.size() > folder.size();
             path.truncate(path.lastIndexOf(QLatin1Char('/')))) {
            if (user_can_change(path)) {
                return true;
            }
        }
        return false;
    }

    const std::vector<AllowedFolder> folders_;
};

// Owns an engine's interceptor and removes it with the engine: a child of the engine, so it is
// destroyed after the engine's own destructor has stopped loading.
class InterceptorOwner final : public QObject
{
public:
    InterceptorOwner(QQmlEngine& engine, std::unique_ptr<LocalOnlyInterceptor> interceptor)
        : QObject(&engine)
        , interceptor_(std::move(interceptor))
    {
        engine.addUrlInterceptor(interceptor_.get());
    }

private:
    std::unique_ptr<LocalOnlyInterceptor> interceptor_;
};

// Whether an import path entry is a folder on disk rather than a resource.
bool is_local_folder(const QString& entry)
{
    return !entry.startsWith(QLatin1Char(':')) && !entry.contains(QLatin1String("://"))
        && QDir::isAbsolutePath(entry);
}

// Removes the program's own folder from `engine`'s import path. Qt puts it first, but the
// window's modules are all resources and nothing is imported from beside the program: left in,
// it would make every file in /usr/bin (or wherever the program lies) loadable.
void drop_program_folder(QQmlEngine& engine)
{
    const QString program = QFileInfo(QCoreApplication::applicationDirPath()).canonicalFilePath();
    QStringList kept;
    for (const QString& entry : engine.importPathList()) {
        if (is_local_folder(entry) && !program.isEmpty()
            && QFileInfo(entry).canonicalFilePath() == program) {
            continue;
        }
        kept.append(entry);
    }
    engine.setImportPathList(kept);
}

// The folders of `engine`'s import path that exist and that the user cannot change, canonical,
// without the resource entries; then `extra` (canonical), which the user may change.
//
// A folder the user can change is one any program running as the user can put a QML file in,
// for the window to run: QML_IMPORT_PATH pointing into the home folder, say, or a Qt installed
// there. Qt's own modules and a packaged installation's belong to root.
std::vector<AllowedFolder> allowed_folders(const QQmlEngine& engine, const QStringList& extra)
{
    std::vector<AllowedFolder> folders;
    const auto add = [&folders](const QString& entry, bool judged) {
        const QString canonical = QFileInfo(entry).canonicalFilePath();
        if (canonical.isEmpty()) {
            return;
        }
        for (const AllowedFolder& folder : folders) {
            if (folder.path == canonical) {
                return;
            }
        }
        if (judged && judging_writable() && user_can_change(canonical)) {
            return;
        }
        folders.push_back({canonical, judged});
    };
    for (const QString& entry : engine.importPathList()) {
        if (is_local_folder(entry)) {
            add(entry, true);
        }
    }
    for (const QString& entry : extra) {
        add(entry, false);
    }
    return folders;
}

} // namespace

void
my_drive::install_network_guard(QQmlEngine& engine)
{
    install_network_guard_allowing(engine, {});
}

void
my_drive::install_network_guard_allowing(QQmlEngine& engine, const QStringList& writable)
{
    // The engine does not own its factory, and calls it from its threads; this one has no
    // state and lives as long as the process, past every engine.
    static RefusingFactory factory;
    engine.setNetworkAccessManagerFactory(&factory);
    drop_program_folder(engine);
    new InterceptorOwner(engine,
                         std::make_unique<LocalOnlyInterceptor>(allowed_folders(engine, writable)));
}
