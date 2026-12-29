// Latent desktop shell entry point.
//
// The shell contains no imaging logic: it asks the Rust core to import, decode and render,
// and it paints what comes back. The one platform-specific thing it does is ask macOS for
// the display's ICC profile, isolated in DisplayProfile.mm.

#include <QApplication>
#include <QByteArray>
#include <QCommandLineParser>
#include <QDir>
#include <QFileInfo>
#include <QMessageBox>
#include <QString>

#include "DisplayProfile.h"
#include "LatentCore.h"
#include "MainWindow.h"

#include <cstdio>

namespace {

/// Refuse to run against a core whose C ABI does not match this header.
///
/// The structs on either side are kept in step by hand, so a silent mismatch would read
/// fields at the wrong offsets and produce garbage rather than an error. Checking the
/// version first turns that into a clear refusal.
bool abiIsCompatible(QString *detail) {
    const int core = latent::abiVersion();
    if (core != LATENT_ABI_VERSION) {
        *detail = QStringLiteral("the shell was built for C ABI version %1 but the linked "
                                 "Latent core reports %2. Rebuild one of them.")
                      .arg(LATENT_ABI_VERSION)
                      .arg(core);
        return false;
    }
    return true;
}

}  // namespace

int main(int argc, char *argv[]) {
    QApplication app(argc, argv);
    QApplication::setApplicationName(QStringLiteral("Latent"));
    QApplication::setApplicationVersion(QStringLiteral("0.1.0-phase1"));
    QApplication::setOrganizationName(QStringLiteral("Latent"));

    QCommandLineParser parser;
    parser.setApplicationDescription(
        QStringLiteral("Latent — offline-first RAW catalog and viewer (phase 1: Foundation)."));
    parser.addHelpOption();
    parser.addVersionOption();
    const QCommandLineOption catalogOpt(
        QStringLiteral("catalog"),
        QStringLiteral("Catalog file to open (default: %1).").arg(latent::defaultCatalogPath()),
        QStringLiteral("path"));
    const QCommandLineOption assetsOpt(
        QStringLiteral("assets"),
        QStringLiteral("Directory for cached previews (default: %1).")
            .arg(latent::defaultAssetDir()),
        QStringLiteral("dir"));
    parser.addOption(catalogOpt);
    parser.addOption(assetsOpt);
    const QCommandLineOption highlightOpt(
        QStringLiteral("highlight"),
        QStringLiteral("Highlight handling for renders, exports, thumbnails and shared previews: "
                       "clip, unclip, blend, reconstruct[:3..9] or raw (experimental RAW-domain "
                       "reconstruction). Default: clip."),
        QStringLiteral("mode"));
    parser.addOption(highlightOpt);
    parser.process(app);

    QString abiDetail;
    if (!abiIsCompatible(&abiDetail)) {
        QMessageBox::critical(nullptr, QStringLiteral("Latent cannot start"), abiDetail);
        return 1;
    }

    const QString catalogPath =
        parser.isSet(catalogOpt) ? parser.value(catalogOpt) : latent::defaultCatalogPath();
    const QString assetDir =
        parser.isSet(assetsOpt) ? parser.value(assetsOpt) : latent::defaultAssetDir();

    // Ask macOS for the initial display profile. Once the window is shown, MainWindow
    // inspects the specific monitor hosting the window and re-reads the ICC profile
    // automatically whenever the window moves between displays or a profile changes.
    const latent::DisplayProfileInfo initialDisplay = latent::macosMainDisplayProfile();

    if (parser.isSet(highlightOpt)) {
        latent::Core::setHighlightMode(parser.value(highlightOpt));
    }

    QDir().mkpath(QFileInfo(catalogPath).absolutePath());
    QDir().mkpath(assetDir);

    latent::MainWindow window(catalogPath, assetDir, initialDisplay);
    window.resize(1440, 900);
    window.show();
    return QApplication::exec();
}
