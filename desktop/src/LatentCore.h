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
    int rating = 0;        ///< 0-5 stars, 0 = unrated
    int colorLabel = 0;    ///< 0 = none, 1-5 = red/orange/yellow/green/blue
    int pickFlag = 0;      ///< -1 = reject, 0 = unflagged, 1 = pick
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
    /// Open a Capture One–style Session directory.
    static bool openSession(const QString &sessionDir, const QByteArray &displayIcc, Core *out,
                            QString *error);
    /// Create a new Session under the default Sessions root; writes absolute path to `outPath`.
    static bool createSession(const QString &name, QString *outPath, QString *error);

    bool isValid() const { return static_cast<bool>(m_handle); }
    bool isSession() const;
    QString sessionName() const;

    QString diagnostics() const;
    QString displayProfileLabel() const;

    QVector<PhotoEntry> photos(int sort) const;
    QVector<PhotoEntry> photosFiltered(int sort, const LatentPhotoFilter &filter) const;
    QVector<PhotoEntry> photosInFolder(int folder, int sort) const;
    bool importFolder(const QString &dir, bool verifyDecode, ImportResult *out, QString *error);
    bool importIntoCapture(const QString &dir, bool verifyDecode, ImportResult *out, QString *error);
    bool moveToFolder(const QString &photoId, int folder, QString *error);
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

    /// Set the star rating (0-5, where 0 means unrated).
    bool setRating(const QString &photoId, int rating, QString *error);
    /// Set the color label (0 = none, 1-5 = red/orange/yellow/green/blue).
    bool setColorLabel(const QString &photoId, int label, QString *error);
    /// Set the pick flag (-1 = reject, 0 = unflagged, 1 = pick).
    bool setPickFlag(const QString &photoId, int flag, QString *error);
    /// Add a keyword to a photo.
    bool addKeyword(const QString &photoId, const QString &keyword, QString *error);
    /// Remove a keyword from a photo.
    bool removeKeyword(const QString &photoId, const QString &keyword, QString *error);
    /// Get all keywords for a photo.
    QStringList keywords(const QString &photoId, QString *error) const;

    /// Full EXIF/GPS/IPTC/culling metadata as JSON.
    QString metadataJson(const QString &photoId, QString *error) const;
    /// Update editable IPTC/copyright/location fields from JSON.
    bool setDescriptiveMetadataJson(const QString &photoId, const QString &iptcJson,
                                    QString *error);
    /// Write companion .xmp sidecar; sets `outPath` to the written sidecar path.
    bool writeXmpSidecar(const QString &photoId, QString *outPath, QString *error);
    /// Read companion .xmp sidecar into the catalog; sets `outFound` to whether one existed.
    bool readXmpSidecar(const QString &photoId, bool *outFound, QString *error);
    /// Query/set automatic XMP sidecar writing on metadata/culling edits.
    bool autoWriteXmp(bool *outEnabled, QString *error) const;
    bool setAutoWriteXmp(bool enabled, QString *error);

    /// Full-resolution export of the photo with its current edits applied.
    bool exportImage(const QString &photoId, const QString &dest, int format, int jpegQuality,
                     LatentExportReport *out, QString *error);
    /// Full-resolution export with explicit metadata preservation policy (`LATENT_META_*`).
    bool exportImageWithMetadata(const QString &photoId, const QString &dest, int format,
                                 int jpegQuality, int metadataPolicy, LatentExportReport *out,
                                 QString *error);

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
QString defaultSessionsRoot();
QString defaultAssetDir();

/// Latent version string from the core.
QString versionString();

/// ABI version reported by the linked core.
int abiVersion();

}  // namespace latent
