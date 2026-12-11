// RAII wrappers around the Latent C ABI.
//
// The shell never calls a `latent_*` function directly outside this file and
// DisplayProfile.mm. Keeping every handle in a unique_ptr with the matching
// `latent_*_free` deleter is what stops the leaks that a C ABI otherwise invites, and
// concentrating the calls here means there is exactly one place to check that the ABI
// version matches before anything else runs.

#pragma once

#include <latent.h>

#include <QByteArray>
#include <QImage>
#include <QPair>
#include <QString>
#include <QVector>

#include <memory>

namespace latent {

/// Most recent error message from the core, or an empty string if there was none.
QString lastError();

namespace detail {
struct LibraryDeleter {
    void operator()(void *h) const noexcept { latent_library_free(h); }
};
struct ReportDeleter {
    void operator()(void *h) const noexcept { latent_import_report_free(h); }
};
struct ListDeleter {
    void operator()(void *h) const noexcept { latent_photo_list_free(h); }
};
struct ThumbDeleter {
    void operator()(void *h) const noexcept { latent_thumbnail_free(h); }
};
struct RenderDeleter {
    void operator()(void *h) const noexcept { latent_render_free(h); }
};
}  // namespace detail

using LibraryHandle = std::unique_ptr<void, detail::LibraryDeleter>;
using ReportHandle = std::unique_ptr<void, detail::ReportDeleter>;
using ListHandle = std::unique_ptr<void, detail::ListDeleter>;
using ThumbHandle = std::unique_ptr<void, detail::ThumbDeleter>;
using RenderHandle = std::unique_ptr<void, detail::RenderDeleter>;

/// One entry of the photo grid.
struct PhotoEntry {
    QString id;
    QString fileName;
    QString path;
    QString camera;
    qint64 capturedAtUnix = 0;
    bool hasCapturedAt = false;
    int width = 0;
    int height = 0;
    double megapixels = 0.0;
    bool online = true;
    bool hasPreview = false;
    int rawBits = 0;
};

/// A decoded image ready to paint, plus the provenance the UI is required to display.
struct RenderedImage {
    QImage image;
    QString provenance;   ///< e.g. "Latent render — LibRaw demosaic + LCMS display transform"
    QString report;       ///< the full multi-line render report
    bool isLatentPipeline = false;
};

/// An embedded camera preview, plus the label that must be shown with it.
struct Thumbnail {
    QImage image;
    QString format;
    QString provenance;   ///< always says this is not a Latent render
    int width = 0;
    int height = 0;
};

/// Outcome of an import run, flattened for the UI.
struct ImportResult {
    QString summary;
    int imported = 0;
    int duplicates = 0;
    int failures = 0;
    int skippedNotRaw = 0;
    int previewsCached = 0;
    int previewsUnavailable = 0;
    QVector<QPair<QString, QString>> problems;  ///< (path, reason) across all kinds
    QVector<int> problemKinds;                  ///< LATENT_FAILURE_* per problem
};

/// Owns the Latent library handle.
///
/// One instance per thread. The handle owns a SQLite connection, which must not be used
/// from two threads at once, so the background renderer creates its own.
class Core {
public:
    Core() = default;
    Core(const Core &) = delete;
    Core &operator=(const Core &) = delete;
    Core(Core &&) = default;
    Core &operator=(Core &&) = default;

    /// Open a catalog. On failure returns false and sets `error`.
    static bool open(const QString &catalogPath, const QString &assetDir,
                     const QByteArray &displayIcc, Core *out, QString *error);

    bool isValid() const { return static_cast<bool>(m_handle); }

    QString diagnostics() const;
    QString displayProfileLabel() const;

    QVector<PhotoEntry> photos(int sort) const;
    bool importFolder(const QString &dir, bool verifyDecode, ImportResult *out, QString *error);
    bool thumbnail(const QString &photoId, Thumbnail *out);
    bool render(const QString &photoId, const LatentRenderRequest &request, RenderedImage *out,
                QString *error);
    bool renderPath(const QString &path, const LatentRenderRequest &request, RenderedImage *out,
                    QString *error);
    bool refreshAvailability(int *checked, int *online, int *missing, QString *error);

    /// The photo's current edit state (identity when it was never edited).
    bool edit(const QString &photoId, LatentEditState *out, QString *error) const;
    /// Commit a new edit state; returns the new revision through `revision`.
    bool setEdit(const QString &photoId, const LatentEditState &state, const LatentEditState &base, qint64 *revision,
                 QString *error);
    bool resetEdit(const QString &photoId, qint64 *revision, QString *error);
    /// `applied` is false when there was nothing to undo/redo (not an error).
    bool undo(const QString &photoId, LatentEditState *out, bool *applied, QString *error);
    bool redo(const QString &photoId, LatentEditState *out, bool *applied, QString *error);
    bool editPosition(const QString &photoId, LatentEditPosition *out, QString *error);
    /// Revision and origin of the applied state (desktop, or the phone that made it).
    bool editInfo(const QString &photoId, LatentEditInfo *out, QString *error) const;
    /// The shared edit store's change counter; moves when anything (e.g. a phone edit
    /// applied by latent-syncd) changes an edit. Returns -1 on error.
    qint64 editChangeSeq() const;
    /// As-shot colour temperature in Kelvin, or 0 when the file records none usable.
    double asShotKelvin(const QString &photoId) const;

    /// Full-resolution export of the photo with its current edits applied.
    bool exportImage(const QString &photoId, const QString &dest, int format, int jpegQuality,
                     LatentExportReport *out, QString *error);

    bool preferences(LatentPreferences *out, QString *error) const;
    bool setPreferences(const LatentPreferences &prefs, QString *error);
    bool cacheStats(LatentCacheStats *out, QString *error) const;
    /// Delete every cached preview; reports what was there through `before`.
    bool clearCache(LatentCacheStats *before, QString *error);

    /// Build the default request the shell uses.
    static LatentRenderRequest defaultRequest(bool previewQuality);

private:
    explicit Core(LibraryHandle h) : m_handle(std::move(h)) {}
    LibraryHandle m_handle;
};

/// Paths the shell uses when the user has not chosen a catalog.
double kelvinLabel(double asShot, double miredOffset);
QString defaultCatalogPath();
QString defaultAssetDir();

/// Latent version string from the core.
QString versionString();

/// ABI version reported by the linked core.
int abiVersion();

}  // namespace latent
