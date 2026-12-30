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
#include <QStringList>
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
struct ImportScanDeleter {
    void operator()(void *h) const noexcept { latent_import_scan_free(h); }
};
struct ImportPlanDeleter {
    void operator()(void *h) const noexcept { latent_import_plan_free(h); }
};
struct RenamePlanDeleter {
    void operator()(void *h) const noexcept { latent_batch_rename_plan_free(h); }
};
struct RenameReportDeleter {
    void operator()(void *h) const noexcept { latent_batch_rename_report_free(h); }
};
struct BackupListDeleter {
    void operator()(void *h) const noexcept { latent_backup_list_free(h); }
};
struct SyncPairingListDeleter {
    void operator()(void *h) const noexcept { latent_sync_pairing_list_free(h); }
};
struct SyncDeviceListDeleter {
    void operator()(void *h) const noexcept { latent_sync_device_list_free(h); }
};
struct SyncConflictListDeleter {
    void operator()(void *h) const noexcept { latent_sync_conflict_list_free(h); }
};
struct SyncAssetListDeleter {
    void operator()(void *h) const noexcept { latent_sync_asset_list_free(h); }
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
using ImportScanHandle = std::unique_ptr<void, detail::ImportScanDeleter>;
using ImportPlanHandle = std::unique_ptr<void, detail::ImportPlanDeleter>;
using RenamePlanHandle = std::unique_ptr<void, detail::RenamePlanDeleter>;
using RenameReportHandle = std::unique_ptr<void, detail::RenameReportDeleter>;
using BackupListHandle = std::unique_ptr<void, detail::BackupListDeleter>;
using SyncPairingListHandle = std::unique_ptr<void, detail::SyncPairingListDeleter>;
using SyncDeviceListHandle = std::unique_ptr<void, detail::SyncDeviceListDeleter>;
using SyncConflictListHandle = std::unique_ptr<void, detail::SyncConflictListDeleter>;
using SyncAssetListHandle = std::unique_ptr<void, detail::SyncAssetListDeleter>;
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
    /// Successive half-size copies of `image`, for painting it zoomed out. Scaling a 44 MP
    /// image on every repaint is what makes panning and resizing stutter.
    QVector<QImage> reduced;
};

/// Build RenderedImage::reduced. Slow enough on a large image to belong off the UI thread.
QVector<QImage> buildReducedCopies(const QImage &image);

/// An embedded camera preview, plus the label that must be shown with it.
struct Thumbnail {
    QImage image;
    QString format;
    QString provenance;   ///< always says this is not a Latent render
    int width = 0;
    int height = 0;
};

/// Configuration for an import scan, live preview, or execution (P2-8).
struct ImportConfig {
    bool allowDuplicates = false;
    bool recursive = true;
    bool includeHidden = false;
    bool extractPreviews = true;
    bool attemptUnknownExtensions = false;
    bool verifyDecode = true;
    bool renderMissingThumbnails = true;
    int mode = LATENT_IMPORT_ADD_IN_PLACE;
    int folderOrganization = LATENT_ORG_FLAT;
    int collisionPolicy = LATENT_COLLISION_FAIL;
    bool allowDeleteSource = false;
    int sequenceStart = 1;
    int sequencePadding = 4;
    QString destination;
    QString customFolderTemplate;
    QString renameTemplate;
    QString customText;
    QString client;
    QString project;
    QString session;
};

/// One item in a live import preview.
struct PlannedImportRow {
    QString sourcePath;
    QString destinationPath;
    QString detail;
    int action = LATENT_PLAN_IMPORT;
    int sidecarCount = 0;
    bool renamed = false;
    bool autoSuffixed = false;
};

/// Result of planning an import against a cached scan.
struct ImportPlanResult {
    QString summary;
    int visited = 0;
    int skippedNotRaw = 0;
    int ready = 0;
    int duplicates = 0;
    int collisions = 0;
    int failures = 0;
    int sidecars = 0;
    bool requiresMoveConsent = false;
    QVector<PlannedImportRow> items;
};

/// Outcome of an import run, flattened for the UI.
struct ImportResult {
    QString summary;
    int mode = LATENT_IMPORT_ADD_IN_PLACE;
    int imported = 0;
    int duplicates = 0;
    int collisions = 0;
    int failures = 0;
    int skippedNotRaw = 0;
    int previewsCached = 0;
    int previewsUnavailable = 0;
    int sidecarsTransferred = 0;
    int sourcesDeleted = 0;
    QVector<QPair<QString, QString>> problems;  ///< (path, reason) across all kinds
    QVector<int> problemKinds;                  ///< LATENT_FAILURE_* per problem
};

/// Configuration for post-import batch renaming.
struct BatchRenameConfig {
    QString templateStr;
    QString customText;
    QString client;
    QString project;
    QString session;
    int sequenceStart = 1;
    int sequencePadding = 4;
    int collisionPolicy = LATENT_COLLISION_FAIL;
};

/// One item in a batch-rename live preview.
struct PlannedRenameRow {
    QString photoId;
    QString oldPath;
    QString newPath;
    QString detail;
    int action = LATENT_RENAME_APPLY;
    int sidecarCount = 0;
    bool autoSuffixed = false;
};

/// Result of previewing a batch rename.
struct BatchRenamePlanResult {
    QString summary;
    int toRename = 0;
    int unchanged = 0;
    int missing = 0;
    int collisions = 0;
    int sidecars = 0;
    QVector<PlannedRenameRow> items;
};

/// Outcome of executing a batch rename.
struct BatchRenameResult {
    QString summary;
    int renamed = 0;
    int unchanged = 0;
    int sidecarsRenamed = 0;
    int failures = 0;
    QVector<QPair<QString, QString>> problems;
};

/// One catalog + edit-store backup entry.
struct BackupEntry {
    QString path;
    QString backupId;
    QString trigger;
    qint64 createdAtUnix = 0;
    qint64 totalBytes = 0;
    int photoCount = 0;
    int editRevisionCount = 0;
    int schemaVersion = 0;
};

/// Pending pairing request awaiting Mac approval.
struct SyncPairingEntry {
    qint64 id = 0;
    QString deviceId;
    QString deviceName;
    qint64 createdAt = 0;
};

/// Paired (or revoked) device.
struct SyncDeviceEntry {
    QString deviceId;
    QString name;
    QString status;
    qint64 lastSeen = 0;
};

/// Sync field conflict.
struct SyncConflictEntry {
    qint64 conflictId = 0;
    QString assetId;
    QString field;
    QString serverValue;
    QString incomingValue;
    QString state;
    qint64 serverRevision = 0;
};

/// Shared asset row.
struct SyncAssetEntry {
    QString assetId;
    QString fileName;
    bool shared = false;
    qint64 revision = 0;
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

    /// Highlight mode (`--highlight` names) for every handle opened from now on, so the UI,
    /// render and background handles agree. Call before opening any. Unset means default.
    static void setHighlightMode(const QString &mode);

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
    bool setDisplayIcc(const QByteArray &displayIcc, QString *error);

    QVector<PhotoEntry> photos(int sort) const;
    QVector<PhotoEntry> photosFiltered(int sort, const LatentPhotoFilter &filter, qint64 collection = 0) const;
    QVector<LatentCollectionSummary> collections(QString *error) const;
    QByteArray collectionFilter(qint64 id) const;
    qint64 saveCollection(qint64 id, const QString &name, const QByteArray &filter, int sort);
    bool deleteCollection(qint64 id);
    QVector<QStringList> duplicates(QString *error) const;
    int keeperState(const QString &id) const;
    bool chooseKeeper(const QString &id);
    bool relink(const QString &id, const QString &path);
    QVector<PhotoEntry> photosInFolder(int folder, int sort) const;
    bool scanImport(const QString &dir, const ImportConfig &config, bool computeHashes,
                    ImportScanHandle *out, QString *error) const;
    bool planImport(void *scanHandle, const ImportConfig &config, ImportPlanResult *out,
                    QString *error) const;
    bool importFolder(const QString &dir, const ImportConfig &config, ImportResult *out,
                      QString *error);
    bool importIntoCapture(const QString &dir, bool verifyDecode, ImportResult *out, QString *error);
    bool moveToFolder(const QString &photoId, int folder, QString *error);
    bool previewBatchRename(const QStringList &photoIds, const BatchRenameConfig &config,
                            BatchRenamePlanResult *out, QString *error) const;
    bool batchRename(const QStringList &photoIds, const BatchRenameConfig &config,
                     BatchRenameResult *out, QString *error);
    /// `maxEdge` > 0 decodes straight to at most that size, far faster than a full decode.
    bool thumbnail(const QString &photoId, Thumbnail *out, int maxEdge = 0);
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
    /// Full-resolution export with metadata policy (`LATENT_META_*`) and output profile
    /// (`LATENT_EXPORT_PROFILE_*`).
    bool exportImageWithMetadata(const QString &photoId, const QString &dest, int format,
                                 int jpegQuality, int metadataPolicy, int exportProfile,
                                 LatentExportReport *out, QString *error);

    bool preferences(LatentPreferences *out, QString *error) const;
    bool setPreferences(const LatentPreferences &prefs, QString *error);
    bool cacheStats(LatentCacheStats *out, QString *error) const;
    /// Delete every cached preview; reports what was there through `before`.
    bool clearCache(LatentCacheStats *before, QString *error);

    /// Run SQLite + migration integrity checks across both catalog and edit store.
    bool checkHealth(QString *summary, QString *error) const;
    bool backupPolicy(LatentBackupPolicy *out, QString *error) const;
    bool setBackupPolicy(const LatentBackupPolicy &policy, QString *error);
    bool createBackup(const QString &destDir, BackupEntry *out, QString *error) const;
    /// `created` is false when no automatic backup was due (not an error).
    bool maybeAutoBackup(bool *created, BackupEntry *out, QString *error);
    QVector<BackupEntry> listBackups(const QString &destDir = QString()) const;

    /// Sync key fingerprint (Keychain on macOS).
    QString syncFingerprint(QString *error) const;
    QVector<SyncPairingEntry> syncPending(QString *error) const;
    bool syncApprove(qint64 requestId, const QString &code, QString *error);
    bool syncDeny(qint64 requestId, QString *error);
    QVector<SyncDeviceEntry> syncDevices(QString *error) const;
    bool syncRevoke(const QString &devicePrefix, QString *error);
    QVector<SyncConflictEntry> syncConflicts(bool openOnly, QString *error) const;
    bool syncResolve(qint64 conflictId, bool takeDevice, QString *error);
    QVector<SyncAssetEntry> syncAssets(QString *error) const;
    bool syncShare(const QString &photoId, QString *error);
    bool syncUnshare(const QString &assetId, QString *error);

    QString presetsJson(QString *error) const;
    bool applyPreset(const QString &photoId, const QString &presetId, qint64 *revision, QString *error);
    bool savePresetFromPhoto(const QString &photoId, const QString &name, QString *error);
    bool importPreset(const QString &path, QString *error);
    bool deletePreset(const QString &presetId, QString *error);
    QString recipesJson(QString *error) const;
    bool exportRecipe(const QString &photoId, const QString &dest, const QString &recipeId,
                      LatentExportReport *out, QString *error);
    QString batchExportJson(const QStringList &photoIds, const QString &destDir, const QString &recipeId,
                            QString *error);
    bool setLut(const QString &photoId, const QString &path, float intensity, const QString &space,
                QString *error);
    bool clearLut(const QString &photoId, QString *error);
    QString lutJson(const QString &photoId, QString *error) const;
    bool createVirtualCopy(const QString &photoId, QString *outId, QString *error);
    QString snapshotsJson(const QString &photoId, QString *error) const;
    bool saveSnapshot(const QString &photoId, const QString &name, QString *error);
    bool restoreSnapshot(const QString &photoId, const QString &snapshotId, qint64 *revision, QString *error);
    QString editJson(const QString &photoId, QString *error) const;
    bool pasteAdjustments(const QString &photoId, const QString &paramsJson, qint64 *revision, QString *error);
    QString compareBeforeAfter(const QString &photoId, const QString &sideBySidePng, QString *error);
    QString compareReference(const QString &photoId, const QString &referencePng,
                             const QString &sideBySidePng, QString *error);

    /// Close the open library handle (needed before restoring a backup over the live files).
    void close() { m_handle.reset(); }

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
QString defaultManagedOriginalsDir();

/// Verify a backup directory's manifest, BLAKE3 checksums, and SQLite/migration integrity.
bool verifyBackupDir(const QString &backupDir, QString *summary, QString *error);
/// Restore a verified backup over `catalogPath` (caller must close any open Core first).
bool restoreBackupDir(const QString &backupDir, const QString &catalogPath,
                      const QString &assetDir, QString *summary, QString *error);

/// Latent version string from the core.
QString versionString();

/// ABI version reported by the linked core.
int abiVersion();

}  // namespace latent
