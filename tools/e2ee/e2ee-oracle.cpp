/*
 * SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * The E2EE format oracle (docs/e2ee-plan.md §8.2): the official
 * FolderMetadata and EncryptionHelper of libnextcloudsync (v34.0.5), driven
 * from the command line so tools/e2ee/run-format-oracle.sh can check that
 * what nc-e2ee writes is read by upstream and the other way round.
 *
 * Environment: ORACLE_API (capability api-version, "1.2" or "2.0"),
 * ORACLE_USER, ORACLE_CERT, ORACLE_KEY (PEM paths), ORACLE_MNEMONIC.
 *
 *   e2ee-oracle write OUTDIR [--user ID=CERT.pem]... NAME[=CONTENT_FILE]...
 *       OUTDIR/metadata.json (encryptedMetadata()), OUTDIR/signature,
 *       OUTDIR/<encrypted name> for every NAME=CONTENT_FILE.
 *   e2ee-oracle read METADATA.json SIGNATURE_FILE [DATADIR OUTDIR]
 *       prints {"valid":…, "version":…, "files":[…]}; with DATADIR, decrypts
 *       every file found there into OUTDIR/<original name>.
 *   e2ee-oracle server-init URL USER PASSWORD [MNEMONIC]
 *       runs ClientSideEncryption's server flow (getPublicKeyFromServer:
 *       fetch and decrypt the keys, or generate them when the user has none)
 *       against a real server, answering the passphrase dialog with
 *       MNEMONIC; prints {"initialized":…, "mnemonic":…, "fingerprint":…}.
 */

#include <QApplication>
#include <QInputDialog>
#include <QDir>
#include <QEventLoop>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QTimer>
#include <iostream>

#define private public
#define protected public
#include "account.h"
#include "creds/httpcredentials.h"
#include "clientsideencryption.h"
#include "foldermetadata.h"
#include "rootencryptedfolderinfo.h"
#include "syncenginetestutils.h"
#undef private
#undef protected

using namespace OCC;

namespace {

QByteArray readFile(const QString &path)
{
    QFile f(path);
    if (!f.open(QIODevice::ReadOnly)) {
        std::cerr << "cannot read " << qPrintable(path) << "\n";
        exit(2);
    }
    return f.readAll();
}

void writeFile(const QString &path, const QByteArray &data)
{
    QFile f(path);
    if (!f.open(QIODevice::WriteOnly)) {
        std::cerr << "cannot write " << qPrintable(path) << "\n";
        exit(2);
    }
    f.write(data);
}

AccountPtr makeAccount(FakeQNAM *qnam)
{
    const auto api = qEnvironmentVariable("ORACLE_API", "2.0");
    QVariantMap caps;
    caps[QStringLiteral("end-to-end-encryption")] = QVariantMap{{QStringLiteral("enabled"), true}, {QStringLiteral("api-version"), api}};
    auto account = Account::create();
    auto cred = new FakeCredentials{qnam};
    cred->setUserName(qEnvironmentVariable("ORACLE_USER", "test"));
    account->setCredentials(cred);
    account->setUrl(QUrl(QStringLiteral("http://example.de")));
    account->setCapabilities(caps);
    account->e2e()->setCertificate(QSslCertificate(readFile(qEnvironmentVariable("ORACLE_CERT"))));
    account->e2e()->setPrivateKey(readFile(qEnvironmentVariable("ORACLE_KEY")));
    account->e2e()->_mnemonic = qEnvironmentVariable("ORACLE_MNEMONIC");
    return account;
}

void waitSetup(FolderMetadata *m)
{
    QEventLoop loop;
    QObject::connect(m, &FolderMetadata::setupComplete, &loop, &QEventLoop::quit);
    QTimer::singleShot(10000, &loop, &QEventLoop::quit);
    loop.exec();
}

int write(const AccountPtr &account, const QStringList &args)
{
    const QString outDir = args.value(0);
    QDir().mkpath(outDir);
    FolderMetadata metadata(account, QStringLiteral("/"), FolderMetadata::FolderType::Root);
    waitSetup(&metadata);
    if (!metadata.isValid()) {
        std::cerr << "new metadata invalid\n";
        return 1;
    }
    for (int i = 1; i < args.size(); ++i) {
        if (args[i] == QStringLiteral("--user")) {
            const auto spec = args.value(++i);
            const auto id = spec.section(QLatin1Char('='), 0, 0);
            const QSslCertificate cert(readFile(spec.section(QLatin1Char('='), 1)));
            if (!metadata.addUser(id, cert, FolderMetadata::CertificateType::SoftwareNextcloudCertificate)) {
                std::cerr << "addUser failed\n";
                return 1;
            }
            continue;
        }
        const auto name = args[i].section(QLatin1Char('='), 0, 0);
        const auto content = args[i].section(QLatin1Char('='), 1);
        FolderMetadata::EncryptedFile f;
        f.encryptionKey = EncryptionHelper::generateRandom(16);
        f.initializationVector = EncryptionHelper::generateRandom(16);
        f.encryptedFilename = QString::fromUtf8(EncryptionHelper::generateRandomFilename());
        f.originalFilename = name;
        if (content.isEmpty()) {
            f.mimetype = "httpd/unix-directory";
        } else {
            f.mimetype = "application/octet-stream";
            QFile in(content);
            QFile out(outDir + QLatin1Char('/') + f.encryptedFilename);
            if (!EncryptionHelper::fileEncryption(f.encryptionKey, f.initializationVector, &in, &out, f.authenticationTag)) {
                std::cerr << "fileEncryption failed\n";
                return 1;
            }
        }
        if (!metadata.addEncryptedFile(f)) {
            std::cerr << "addEncryptedFile failed\n";
            return 1;
        }
    }
    const auto json = metadata.encryptedMetadata();
    if (json.isEmpty()) {
        std::cerr << "encryptedMetadata failed\n";
        return 1;
    }
    writeFile(outDir + QStringLiteral("/metadata.json"), json);
    writeFile(outDir + QStringLiteral("/signature"), metadata.metadataSignature());
    return 0;
}

int read(const AccountPtr &account, const QStringList &args)
{
    const auto json = readFile(args.value(0));
    const auto signature = readFile(args.value(1)).trimmed();
    const QJsonDocument ocs(QJsonObject{{QStringLiteral("ocs"), QJsonObject{{QStringLiteral("data"), QJsonObject{{QStringLiteral("meta-data"), QString::fromUtf8(json)}}}}}});
    FolderMetadata metadata(account, QStringLiteral("/"), ocs.toJson(), RootEncryptedFolderInfo::makeDefault(), signature, FolderMetadata::FolderType::Root);
    waitSetup(&metadata);
    QJsonArray files;
    for (const auto &f : metadata.files()) {
        files.push_back(QJsonObject{
            {QStringLiteral("name"), f.originalFilename},
            {QStringLiteral("encrypted"), f.encryptedFilename},
            {QStringLiteral("mimetype"), QString::fromUtf8(f.mimetype)},
            {QStringLiteral("key"), QString::fromUtf8(f.encryptionKey.toBase64())},
            {QStringLiteral("iv"), QString::fromUtf8(f.initializationVector.toBase64())},
            {QStringLiteral("tag"), QString::fromUtf8(f.authenticationTag.toBase64())},
        });
        if (args.size() >= 4 && !f.isDirectory()) {
            QFile in(args[2] + QLatin1Char('/') + f.encryptedFilename);
            if (in.exists()) {
                QDir().mkpath(args[3]);
                QFile out(args[3] + QLatin1Char('/') + f.originalFilename);
                if (!EncryptionHelper::fileDecryption(f.encryptionKey, f.initializationVector, &in, &out)) {
                    std::cerr << "fileDecryption failed for " << qPrintable(f.originalFilename) << "\n";
                    return 1;
                }
            }
        }
    }
    QJsonArray users;
    for (const auto &u : std::as_const(metadata._folderUsers)) {
        users.push_back(u.userId);
    }
    const QJsonObject result{
        {QStringLiteral("valid"), metadata.isValid()},
        {QStringLiteral("version"), static_cast<int>(metadata._existingMetadataVersion)},
        {QStringLiteral("counter"), static_cast<qint64>(metadata._counter)},
        {QStringLiteral("users"), users},
        {QStringLiteral("files"), files},
    };
    std::cout << QJsonDocument(result).toJson(QJsonDocument::Compact).constData() << "\n";
    return metadata.isValid() ? 0 : 1;
}

// HttpCredentials with askFromUser() (nextcloudcmd's HttpCredentialsText).
class OracleCredentials : public HttpCredentials
{
public:
    OracleCredentials(const QString &user, const QString &password)
        : HttpCredentials(user, password)
    {
    }
    void askFromUser() override
    {
        _ready = true;
        Q_EMIT asked();
    }
};

int serverInit(const QStringList &args)
{
    auto account = Account::create();
    account->setCredentials(new OracleCredentials(args.value(1), args.value(2)));
    account->setUrl(QUrl(args.value(0)));
    QVariantMap caps;
    caps[QStringLiteral("end-to-end-encryption")] = QVariantMap{{QStringLiteral("enabled"), true}, {QStringLiteral("api-version"), qEnvironmentVariable("ORACLE_API", "2.0")}};
    account->setCapabilities(caps);
    account->setAskUserForMnemonic(true);
    account->setE2eEncryptionKeysGenerationAllowed(true);
    const auto mnemonic = args.value(3);
    // The passphrase dialog of decryptPrivateKey(), answered like a user.
    QTimer answer;
    QObject::connect(&answer, &QTimer::timeout, [mnemonic]() {
        if (auto dialog = qobject_cast<QInputDialog *>(QApplication::activeModalWidget())) {
            dialog->setTextValue(mnemonic);
            dialog->accept();
        }
    });
    answer.start(100);
    auto e2e = account->e2e();
    QEventLoop loop;
    bool finished = false;
    QObject::connect(e2e, &ClientSideEncryption::initializationFinished, &loop, [&]() {
        finished = true;
        loop.quit();
    });
    QTimer::singleShot(120000, &loop, &QEventLoop::quit);
    e2e->getPublicKeyFromServer();
    loop.exec();
    const auto &cert = e2e->getCertificateInformation();
    const bool working = !e2e->getPrivateKey().isEmpty() && e2e->checkEncryptionIsWorking(cert);
    const QJsonObject result{
        {QStringLiteral("finished"), finished},
        {QStringLiteral("initialized"), working},
        {QStringLiteral("mnemonic"), e2e->getMnemonic()},
        {QStringLiteral("fingerprint"), QString::fromUtf8(e2e->certificateSha256Fingerprint())},
    };
    std::cout << QJsonDocument(result).toJson(QJsonDocument::Compact).constData() << "\n";
    return working ? 0 : 1;
}

} // namespace

int main(int argc, char **argv)
{
    QApplication app(argc, argv);
    auto args = app.arguments().mid(1);
    if (args.isEmpty()) {
        std::cerr << "usage: e2ee-oracle write|read ...\n";
        return 2;
    }
    const auto command = args.takeFirst();
    if (command == QStringLiteral("server-init")) {
        return serverInit(args);
    }
    FakeQNAM qnam({});
    const auto account = makeAccount(&qnam);
    if (command == QStringLiteral("write")) {
        return write(account, args);
    }
    if (command == QStringLiteral("read")) {
        return read(account, args);
    }
    std::cerr << "unknown command\n";
    return 2;
}
