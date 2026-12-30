#include <cstddef>
#include "LatentCore.h"

#include <QBuffer>
#include <QFile>
#include <QFileInfo>
#include <QImageReader>

#include <cstring>

namespace latent {
namespace {

// Keep the hand-maintained C header and the Rust #[repr(C)] struct in lockstep. The ABI
// version check turns a mismatch into a clear refusal at startup, but this catches a
// forgotten field at compile time on the C++ side.
static_assert(offsetof(LatentImportOptions, allow_duplicates) == 12 * sizeof(int32_t) + 7 * sizeof(const char *),
              "LatentImportOptions must match crates/latent-capi/src/lib.rs");
static_assert(offsetof(LatentRenderRequest, max_edge) > offsetof(LatentRenderRequest, edits_override),
              "LatentRenderRequest must match crates/latent-capi/src/lib.rs");

/// Read a fixed-size C string buffer written by the core.
QString fromFixed(const char *buf, int maxLen) {
    if (buf == nullptr) {
        return QString();
    }
    // Never trust the core to have NUL-terminated: bound the scan either way.
    int n = 0;
    while (n < maxLen && buf[n] != '\0') {
        ++n;
    }
    return QString::fromUtf8(buf, n);
}

QString fromCString(const char *s) {
    return s == nullptr ? QString() : QString::fromUtf8(s);
}

/// Copy borrowed RGB888 pixels into an owning RGB32 QImage.
///
/// The core's buffer is valid only until its handle is freed, so the shell always deep
/// copies. RGB32 is what the viewer paints, so the worker does the conversion once
/// instead of making the UI thread convert every slider tick.
QImage copyRgb(const uint8_t *data, int width, int height) {
    if (data == nullptr || width <= 0 || height <= 0) {
        return QImage();
    }
    QImage img(width, height, QImage::Format_RGB32);
    for (int y = 0; y < height; ++y) {
        auto *dst = reinterpret_cast<QRgb *>(img.scanLine(y));
        const uint8_t *src = data + static_cast<size_t>(y) * static_cast<size_t>(width) * 3;
        for (int x = 0; x < width; ++x) {
            dst[x] = qRgb(src[0], src[1], src[2]);
            src += 3;
        }
    }
    return img;
}

/// Average each 2x2 block of `src` into one pixel. `Bytes` is the source pixel size, and
/// `R`/`B` the offsets of red and blue in it (RGB888 and little-endian RGB32 differ).
template <int Bytes, int R, int B>
QImage halve(const QImage &src) {
    const int w = src.width() / 2;
    const int h = src.height() / 2;
    QImage out(w, h, QImage::Format_RGB32);
    for (int y = 0; y < h; ++y) {
        const uchar *a = src.constScanLine(2 * y);
        const uchar *b = src.constScanLine(2 * y + 1);
        auto *dst = reinterpret_cast<QRgb *>(out.scanLine(y));
        for (int x = 0; x < w; ++x, a += 2 * Bytes, b += 2 * Bytes) {
            const auto mean = [a, b](int c) {
                return (a[c] + a[c + Bytes] + b[c] + b[c + Bytes] + 2) / 4;
            };
            dst[x] = qRgb(mean(R), mean(1), mean(B));
        }
    }
    return out;
}

}  // namespace

QVector<QImage> buildReducedCopies(const QImage &image) {
    static_assert(Q_BYTE_ORDER == Q_LITTLE_ENDIAN);
    constexpr int kSmallestEdge = 512;
    QVector<QImage> out;
    if (image.format() != QImage::Format_RGB888) {
        return out;
    }
    QImage level = image;
    while (qMin(level.width(), level.height()) >= 2 * kSmallestEdge) {
        level = out.isEmpty() ? halve<3, 0, 2>(level) : halve<4, 2, 0>(level);
        out.append(level);
    }
    return out;
}

QString lastError() {
    char buf[1024];
    buf[0] = '\0';
    const int n = latent_last_error(buf, sizeof(buf));
    if (n <= 0) {
        return QString();
    }
    return QString::fromUtf8(buf, qMin<int>(n, static_cast<int>(sizeof(buf) - 1)));
}

double kelvinLabel(double asShot, double miredOffset) {
    return latent_kelvin_label(asShot, miredOffset);
}

QString defaultCatalogPath() {
    char buf[LATENT_PATH_MAX];
    buf[0] = '\0';
    latent_default_catalog_path(buf, sizeof(buf));
    return QString::fromUtf8(buf);
}

QString defaultAssetDir() {
    char buf[LATENT_PATH_MAX];
    buf[0] = '\0';
    latent_default_asset_dir(buf, sizeof(buf));
    return QString::fromUtf8(buf);
}

QString defaultSessionsRoot() {
    char buf[LATENT_PATH_MAX];
    buf[0] = '\0';
    latent_default_sessions_root(buf, sizeof(buf));
    return QString::fromUtf8(buf);
}

QString defaultManagedOriginalsDir() {
    char buf[LATENT_PATH_MAX];
    buf[0] = '\0';
    latent_default_managed_originals_dir(buf, sizeof(buf));
    return QString::fromUtf8(buf);
}

QString versionString() { return fromCString(latent_version()); }

int abiVersion() { return latent_abi_version(); }

LatentRenderRequest Core::defaultRequest(bool previewQuality) {
    LatentRenderRequest req{};
    req.preview_quality = previewQuality ? 1 : 0;
    req.exposure_stops = 0.0f;
    req.fixed_reference_white = 0;  // derive the reference white from the image
    req.reference_white = 1.0f;
    req.intent = LATENT_INTENT_RELATIVE_COLORIMETRIC;
    return req;
}

namespace {

QByteArray highlightMode;

/// Give a freshly opened library handle the process-wide highlight mode.
bool configure(void *handle, QString *error) {
    if (highlightMode.isEmpty() ||
        latent_library_set_highlight(handle, highlightMode.constData()) == LATENT_OK) {
        return true;
    }
    if (error != nullptr) {
        *error = lastError();
    }
    return false;
}

}  // namespace

void Core::setHighlightMode(const QString &mode) { highlightMode = mode.toUtf8(); }

bool Core::open(const QString &catalogPath, const QString &assetDir, const QByteArray &displayIcc,
                Core *out, QString *error) {
    if (out == nullptr) {
        return false;
    }
    const QByteArray catalog = QFile::encodeName(catalogPath);
    const QByteArray assets = QFile::encodeName(assetDir);
    const auto *icc = displayIcc.isEmpty()
                          ? nullptr
                          : reinterpret_cast<const uint8_t *>(displayIcc.constData());
    void *handle = latent_library_open(catalog.constData(), assets.constData(), icc,
                                       static_cast<size_t>(displayIcc.size()));
    if (handle == nullptr) {
        if (error != nullptr) {
            QString msg = lastError();
            *error = msg.isEmpty() ? QStringLiteral("the Latent core returned no library handle")
                                   : msg;
        }
        return false;
    }
    LibraryHandle opened(handle);
    if (!configure(opened.get(), error)) {
        return false;
    }
    *out = Core(std::move(opened));
    return true;
}

bool Core::openSession(const QString &sessionDir, const QByteArray &displayIcc, Core *out,
                       QString *error) {
    if (out == nullptr) {
        return false;
    }
    const QByteArray dir = QFile::encodeName(sessionDir);
    const auto *icc = displayIcc.isEmpty()
                          ? nullptr
                          : reinterpret_cast<const uint8_t *>(displayIcc.constData());
    void *handle = latent_library_open_session(dir.constData(), icc,
                                               static_cast<size_t>(displayIcc.size()));
    if (handle == nullptr) {
        if (error != nullptr) {
            QString msg = lastError();
            *error = msg.isEmpty() ? QStringLiteral("the Latent core returned no session handle")
                                   : msg;
        }
        return false;
    }
    LibraryHandle opened(handle);
    if (!configure(opened.get(), error)) {
        return false;
    }
    *out = Core(std::move(opened));
    return true;
}

bool Core::createSession(const QString &name, QString *outPath, QString *error) {
    const QByteArray root = QFile::encodeName(defaultSessionsRoot());
    const QByteArray n = name.toUtf8();
    char buf[LATENT_PATH_MAX];
    if (latent_session_create(root.constData(), n.constData(), buf, sizeof(buf)) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (outPath != nullptr) {
        *outPath = QString::fromUtf8(buf);
    }
    return true;
}

bool Core::isSession() const {
    return m_handle && latent_library_is_session(m_handle.get()) != 0;
}

QString Core::sessionName() const {
    if (!m_handle) {
        return {};
    }
    char buf[LATENT_TEXT_MAX];
    if (latent_library_session_name(m_handle.get(), buf, sizeof(buf)) != LATENT_OK) {
        return {};
    }
    return QString::fromUtf8(buf);
}

QString Core::diagnostics() const {
    return fromCString(latent_library_diagnostics(m_handle.get()));
}

QString Core::displayProfileLabel() const {
    return fromCString(latent_library_display_profile(m_handle.get()));
}

bool Core::setDisplayIcc(const QByteArray &displayIcc, QString *error) {
    const auto *icc = displayIcc.isEmpty()
                          ? nullptr
                          : reinterpret_cast<const uint8_t *>(displayIcc.constData());
    const int rc = latent_library_set_display_icc(m_handle.get(), icc,
                                                  static_cast<size_t>(displayIcc.size()));
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

QVector<PhotoEntry> Core::photos(int sort) const {
    LatentPhotoFilter filter{};
    return photosFiltered(sort, filter);
}

static void readSummary(const LatentPhotoSummary &s, PhotoEntry &e) {
    e.id = fromFixed(s.photo_id, sizeof(s.photo_id));
    e.fileName = fromFixed(s.file_name, sizeof(s.file_name));
    e.path = fromFixed(s.path, sizeof(s.path));
    e.camera = fromFixed(s.camera, sizeof(s.camera));
    e.capturedAtUnix = s.captured_at_unix;
    e.hasCapturedAt = s.has_captured_at != 0;
    e.width = s.width;
    e.height = s.height;
    e.megapixels = s.megapixels;
    e.online = s.online != 0;
    e.hasPreview = s.has_preview != 0;
    e.rawBits = s.raw_bits;
    e.rating = s.rating;
    e.colorLabel = s.color_label;
    e.pickFlag = s.pick_flag;
}

QVector<PhotoEntry> Core::photosFiltered(int sort, const LatentPhotoFilter &filter, qint64 collection) const {
    QVector<PhotoEntry> out;
    ListHandle list(collection ? latent_library_collection_photos(m_handle.get(), collection)
                               : latent_library_photos_filtered(m_handle.get(), sort, &filter));
    if (!list) {
        return out;
    }
    const int count = latent_photo_list_count(list.get());
    out.reserve(qMax(0, count));
    for (int i = 0; i < count; ++i) {
        LatentPhotoSummary s{};
        if (latent_photo_list_at(list.get(), i, &s) != LATENT_OK) {
            continue;
        }
        PhotoEntry e;
        readSummary(s, e);
        out.append(e);
    }
    return out;
}

QVector<PhotoEntry> Core::photosInFolder(int folder, int sort) const {
    QVector<PhotoEntry> out;
    ListHandle list(latent_library_photos_in_folder(m_handle.get(), folder, sort));
    if (!list) {
        return out;
    }
    const int count = latent_photo_list_count(list.get());
    out.reserve(qMax(0, count));
    for (int i = 0; i < count; ++i) {
        LatentPhotoSummary s{};
        if (latent_photo_list_at(list.get(), i, &s) != LATENT_OK) {
            continue;
        }
        PhotoEntry e;
        readSummary(s, e);
        out.append(e);
    }
    return out;
}

QVector<LatentCollectionSummary> Core::collections(QString *error) const {
    std::unique_ptr<void, decltype(&latent_collection_list_free)> list(
        latent_library_collections(m_handle.get()), latent_collection_list_free);
    QVector<LatentCollectionSummary> out;
    const int count = list ? latent_collection_list_count(list.get()) : -1;
    if (count < 0) *error = lastError();
    for (int i = 0; i < count; ++i) {
        LatentCollectionSummary item{};
        if (latent_collection_list_at(list.get(), i, &item) != LATENT_OK) {
            *error = lastError();
            return {};
        }
        out.append(item);
    }
    return out;
}

QByteArray Core::collectionFilter(qint64 id) const {
    std::unique_ptr<char, decltype(&latent_string_free)> json(
        latent_collection_filter_json(m_handle.get(), id), latent_string_free);
    return QByteArray(json.get());
}

qint64 Core::saveCollection(qint64 id, const QString &name, const QByteArray &filter, int sort) {
    const auto utf8 = name.toUtf8();
    if (!id) return latent_library_create_collection(m_handle.get(), utf8, filter, sort);
    return latent_library_update_collection(m_handle.get(), id, utf8, filter, sort) == LATENT_OK ? id : -1;
}

bool Core::deleteCollection(qint64 id) {
    return latent_library_delete_collection(m_handle.get(), id) == LATENT_OK;
}

QVector<QStringList> Core::duplicates(QString *error) const {
    std::unique_ptr<void, decltype(&latent_duplicate_groups_free)> groups(
        latent_library_find_duplicates(m_handle.get()), latent_duplicate_groups_free);
    const char *text = groups ? latent_duplicate_groups_string(groups.get()) : nullptr;
    QVector<QStringList> result;
    if (!text) *error = lastError();
    else for (const auto &group : QString::fromUtf8(text).split(';', Qt::SkipEmptyParts))
        result.append(group.split(','));
    return result;
}

int Core::keeperState(const QString &id) const {
    return latent_library_is_keeper(m_handle.get(), id.toUtf8());
}

bool Core::chooseKeeper(const QString &id) {
    return latent_library_choose_keeper(m_handle.get(), id.toUtf8()) == LATENT_OK;
}

bool Core::relink(const QString &id, const QString &path) {
    return latent_library_relink_photo(m_handle.get(), id.toUtf8(), QFile::encodeName(path)) == LATENT_OK;
}

bool Core::moveToFolder(const QString &photoId, int folder, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_move_to_folder(m_handle.get(), id.constData(), folder) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

namespace {
struct EncodedImportOptions {
    QByteArray destination;
    QByteArray customFolder;
    QByteArray renameTemplate;
    QByteArray customText;
    QByteArray client;
    QByteArray project;
    QByteArray session;
    LatentImportOptions raw{};

    explicit EncodedImportOptions(const ImportConfig &c) {
        raw.recursive = c.recursive ? 1 : 0;
        raw.include_hidden = c.includeHidden ? 1 : 0;
        raw.extract_previews = c.extractPreviews ? 1 : 0;
        raw.attempt_unknown_extensions = c.attemptUnknownExtensions ? 1 : 0;
        raw.verify_decode = c.verifyDecode ? 1 : 0;
        raw.allow_duplicates = c.allowDuplicates;
        raw.render_missing_thumbnails = c.renderMissingThumbnails ? 1 : 0;
        raw.mode = c.mode;
        raw.folder_organization = c.folderOrganization;
        raw.collision_policy = c.collisionPolicy;
        raw.allow_delete_source = c.allowDeleteSource ? 1 : 0;
        raw.sequence_start = c.sequenceStart;
        raw.sequence_padding = c.sequencePadding;
        if (!c.destination.trimmed().isEmpty()) {
            destination = QFile::encodeName(c.destination.trimmed());
            raw.destination = destination.constData();
        }
        if (!c.customFolderTemplate.trimmed().isEmpty()) {
            customFolder = c.customFolderTemplate.trimmed().toUtf8();
            raw.custom_folder_template = customFolder.constData();
        }
        if (!c.renameTemplate.trimmed().isEmpty()) {
            renameTemplate = c.renameTemplate.trimmed().toUtf8();
            raw.rename_template = renameTemplate.constData();
        }
        if (!c.customText.isEmpty()) {
            customText = c.customText.toUtf8();
            raw.custom_text = customText.constData();
        }
        if (!c.client.isEmpty()) {
            client = c.client.toUtf8();
            raw.client = client.constData();
        }
        if (!c.project.isEmpty()) {
            project = c.project.toUtf8();
            raw.project = project.constData();
        }
        if (!c.session.isEmpty()) {
            session = c.session.toUtf8();
            raw.session = session.constData();
        }
    }
};

struct EncodedBatchRenameRequest {
    QByteArray tpl;
    QByteArray customText;
    QByteArray client;
    QByteArray project;
    QByteArray session;
    QVector<QByteArray> idBytes;
    QVector<const char *> idPtrs;
    LatentBatchRenameRequest raw{};

    EncodedBatchRenameRequest(const QStringList &photoIds, const BatchRenameConfig &c) {
        tpl = c.templateStr.toUtf8();
        raw.template_str = tpl.constData();
        if (!c.customText.isEmpty()) {
            customText = c.customText.toUtf8();
            raw.custom_text = customText.constData();
        }
        if (!c.client.isEmpty()) {
            client = c.client.toUtf8();
            raw.client = client.constData();
        }
        if (!c.project.isEmpty()) {
            project = c.project.toUtf8();
            raw.project = project.constData();
        }
        if (!c.session.isEmpty()) {
            session = c.session.toUtf8();
            raw.session = session.constData();
        }
        raw.sequence_start = c.sequenceStart;
        raw.sequence_padding = c.sequencePadding;
        raw.collision_policy = c.collisionPolicy;

        idBytes.reserve(photoIds.size());
        idPtrs.reserve(photoIds.size());
        for (const QString &id : photoIds) {
            idBytes.append(id.toUtf8());
        }
        for (const QByteArray &b : idBytes) {
            idPtrs.append(b.constData());
        }
    }
};
}  // namespace

bool Core::scanImport(const QString &dir, const ImportConfig &config, bool computeHashes,
                      ImportScanHandle *out, QString *error) const {
    EncodedImportOptions encodedOpts(config);
    const QByteArray encodedDir = QFile::encodeName(dir);
    ImportScanHandle scan(latent_library_scan_import(
        m_handle.get(), encodedDir.constData(), &encodedOpts.raw, computeHashes ? 1 : 0));
    if (!scan) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = std::move(scan);
    }
    return true;
}

bool Core::planImport(void *scanHandle, const ImportConfig &config, ImportPlanResult *out,
                      QString *error) const {
    EncodedImportOptions encodedOpts(config);
    ImportPlanHandle plan(
        latent_library_plan_import(m_handle.get(), scanHandle, &encodedOpts.raw));
    if (!plan) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }

    LatentImportPlanCounts counts{};
    latent_import_plan_counts(plan.get(), &counts);
    ImportPlanResult res;
    res.summary = fromCString(latent_import_plan_summary(plan.get()));
    res.visited = counts.visited;
    res.skippedNotRaw = counts.skipped_not_raw;
    res.ready = counts.ready;
    res.duplicates = counts.duplicates;
    res.collisions = counts.collisions;
    res.failures = counts.failures;
    res.sidecars = counts.sidecars;
    res.requiresMoveConsent = counts.requires_move_consent != 0;

    const int itemCount = latent_import_plan_item_count(plan.get());
    res.items.reserve(qMax(0, itemCount));
    for (int i = 0; i < itemCount; ++i) {
        LatentPlannedImportItem item{};
        if (latent_import_plan_item_at(plan.get(), i, &item) != LATENT_OK) {
            break;
        }
        PlannedImportRow row;
        row.sourcePath = fromFixed(item.source_path, sizeof(item.source_path));
        row.destinationPath = fromFixed(item.destination_path, sizeof(item.destination_path));
        row.detail = fromFixed(item.detail, sizeof(item.detail));
        row.action = item.action;
        row.sidecarCount = item.sidecar_count;
        row.renamed = item.renamed != 0;
        row.autoSuffixed = item.auto_suffixed != 0;
        res.items.append(row);
    }

    if (out != nullptr) {
        *out = res;
    }
    return true;
}

bool Core::importFolder(const QString &dir, const ImportConfig &config, ImportResult *out,
                        QString *error) {
    EncodedImportOptions encodedOpts(config);
    const QByteArray encoded = QFile::encodeName(dir);
    ReportHandle report(
        latent_library_import_folder(m_handle.get(), encoded.constData(), &encodedOpts.raw));
    if (!report) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }

    LatentImportCounts counts{};
    latent_import_report_counts(report.get(), &counts);
    ImportResult result;
    result.summary = fromCString(latent_import_report_summary(report.get()));
    result.mode = config.mode;
    result.imported = counts.imported;
    result.duplicates = counts.duplicates;
    result.collisions = counts.collisions;
    result.failures = counts.failures;
    result.skippedNotRaw = counts.skipped_not_raw;
    result.previewsCached = counts.previews_cached;
    result.previewsUnavailable = counts.previews_unavailable;
    result.sidecarsTransferred = counts.sidecars_transferred;
    result.sourcesDeleted = counts.sources_deleted;

    const int problemCount = latent_import_report_failure_count(report.get());
    for (int i = 0; i < problemCount; ++i) {
        LatentFailure f{};
        if (latent_import_report_failure(report.get(), i, &f) != LATENT_OK) {
            break;
        }
        result.problems.append(qMakePair(fromFixed(f.path, sizeof(f.path)),
                                         fromFixed(f.reason, sizeof(f.reason))));
        result.problemKinds.append(f.kind);
    }

    if (out != nullptr) {
        *out = result;
    }
    return true;
}

bool Core::importIntoCapture(const QString &dir, bool verifyDecode, ImportResult *out,
                             QString *error) {
    LatentImportOptions opts{};
    opts.recursive = 1;
    opts.include_hidden = 0;
    opts.extract_previews = 1;
    opts.attempt_unknown_extensions = 0;
    opts.verify_decode = verifyDecode ? 1 : 0;
    // Honor the stored preference. The CLI has its own --no-thumbs switch; the app's
    // import dialog has no per-run control, so this is where the setting takes effect.
    opts.render_missing_thumbnails = 1;
    LatentPreferences prefs{};
    if (latent_library_preferences(m_handle.get(), &prefs) == LATENT_OK) {
        opts.render_missing_thumbnails = prefs.render_thumbnails_on_import != 0 ? 1 : 0;
    }

    const QByteArray encoded = QFile::encodeName(dir);
    ReportHandle report(
        latent_library_import_into_capture(m_handle.get(), encoded.constData(), &opts));
    if (!report) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }

    LatentImportCounts counts{};
    latent_import_report_counts(report.get(), &counts);
    ImportResult result;
    result.summary = fromCString(latent_import_report_summary(report.get()));
    result.imported = counts.imported;
    result.duplicates = counts.duplicates;
    result.failures = counts.failures;
    result.skippedNotRaw = counts.skipped_not_raw;
    result.previewsCached = counts.previews_cached;
    result.previewsUnavailable = counts.previews_unavailable;

    const int problemCount = latent_import_report_failure_count(report.get());
    for (int i = 0; i < problemCount; ++i) {
        LatentFailure f{};
        if (latent_import_report_failure(report.get(), i, &f) != LATENT_OK) {
            break;
        }
        result.problems.append(qMakePair(fromFixed(f.path, sizeof(f.path)),
                                         fromFixed(f.reason, sizeof(f.reason))));
        result.problemKinds.append(f.kind);
    }

    if (out != nullptr) {
        *out = result;
    }
    return true;
}

bool Core::previewBatchRename(const QStringList &photoIds, const BatchRenameConfig &config,
                              BatchRenamePlanResult *out, QString *error) const {
    EncodedBatchRenameRequest enc(photoIds, config);
    RenamePlanHandle plan(latent_library_preview_batch_rename(
        m_handle.get(), enc.idPtrs.constData(), static_cast<int32_t>(enc.idPtrs.size()), &enc.raw));
    if (!plan) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }

    LatentBatchRenamePlanCounts counts{};
    latent_batch_rename_plan_counts(plan.get(), &counts);
    BatchRenamePlanResult res;
    res.summary = fromCString(latent_batch_rename_plan_summary(plan.get()));
    res.toRename = counts.to_rename;
    res.unchanged = counts.unchanged;
    res.missing = counts.missing;
    res.collisions = counts.collisions;
    res.sidecars = counts.sidecars;

    const int n = latent_batch_rename_plan_item_count(plan.get());
    res.items.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentPlannedRenameItem item{};
        if (latent_batch_rename_plan_item_at(plan.get(), i, &item) != LATENT_OK) {
            break;
        }
        PlannedRenameRow row;
        row.photoId = fromFixed(item.photo_id, sizeof(item.photo_id));
        row.oldPath = fromFixed(item.old_path, sizeof(item.old_path));
        row.newPath = fromFixed(item.new_path, sizeof(item.new_path));
        row.detail = fromFixed(item.detail, sizeof(item.detail));
        row.action = item.action;
        row.sidecarCount = item.sidecar_count;
        row.autoSuffixed = item.auto_suffixed != 0;
        res.items.append(row);
    }

    if (out != nullptr) {
        *out = res;
    }
    return true;
}

bool Core::batchRename(const QStringList &photoIds, const BatchRenameConfig &config,
                       BatchRenameResult *out, QString *error) {
    EncodedBatchRenameRequest enc(photoIds, config);
    RenameReportHandle report(latent_library_batch_rename(
        m_handle.get(), enc.idPtrs.constData(), static_cast<int32_t>(enc.idPtrs.size()), &enc.raw));
    if (!report) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }

    LatentBatchRenameCounts counts{};
    latent_batch_rename_report_counts(report.get(), &counts);
    BatchRenameResult res;
    res.summary = fromCString(latent_batch_rename_report_summary(report.get()));
    res.renamed = counts.renamed;
    res.unchanged = counts.unchanged;
    res.sidecarsRenamed = counts.sidecars_renamed;
    res.failures = counts.failures;

    const int n = latent_batch_rename_report_failure_count(report.get());
    for (int i = 0; i < n; ++i) {
        LatentFailure f{};
        if (latent_batch_rename_report_failure(report.get(), i, &f) != LATENT_OK) {
            break;
        }
        res.problems.append(qMakePair(fromFixed(f.path, sizeof(f.path)),
                                      fromFixed(f.reason, sizeof(f.reason))));
    }

    if (out != nullptr) {
        *out = res;
    }
    return true;
}

bool Core::thumbnail(const QString &photoId, Thumbnail *out, int maxEdge) {
    const QByteArray id = photoId.toUtf8();
    ThumbHandle thumb(latent_library_thumbnail(m_handle.get(), id.constData()));
    if (!thumb) {
        // NULL means either "no cached preview" or a real error; the core leaves no
        // message for the former, so treat a missing message as "none".
        return false;
    }
    int width = 0;
    int height = 0;
    char format[32] = {'\0'};
    char provenance[256] = {'\0'};
    if (latent_thumbnail_info(thumb.get(), &width, &height, format, sizeof(format), provenance,
                              sizeof(provenance)) != LATENT_OK) {
        return false;
    }
    size_t len = 0;
    const uint8_t *bytes = latent_thumbnail_bytes(thumb.get(), &len);
    if (bytes == nullptr || len == 0) {
        return false;
    }
    QByteArray encoded = QByteArray::fromRawData(reinterpret_cast<const char *>(bytes),
                                                 static_cast<qsizetype>(len));
    QBuffer buffer(&encoded);
    QImageReader reader(&buffer);
    const QSize full = reader.size();
    if (maxEdge > 0 && qMax(full.width(), full.height()) > maxEdge) {
        reader.setScaledSize(full.scaled(maxEdge, maxEdge, Qt::KeepAspectRatio));
    }
    const QImage img = reader.read();
    if (img.isNull()) {
        return false;
    }
    if (out != nullptr) {
        out->image = img;
        out->format = QString::fromUtf8(format);
        out->provenance = QString::fromUtf8(provenance);
        out->width = width;
        out->height = height;
    }
    return true;
}

bool Core::render(const QString &photoId, const LatentRenderRequest &request, RenderedImage *out,
                  QString *error) {
    const QByteArray id = photoId.toUtf8();
    RenderHandle r(latent_library_render(m_handle.get(), id.constData(), &request));
    if (!r) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    int width = 0;
    int height = 0;
    latent_render_size(r.get(), &width, &height);
    size_t len = 0;
    const uint8_t *rgb = latent_render_rgb(r.get(), &len);
    if (out != nullptr) {
        out->image = copyRgb(rgb, width, height);
        out->report = fromCString(latent_render_report(r.get()));
        out->isLatentPipeline = latent_render_is_latent_pipeline(r.get()) != 0;
        out->provenance = out->isLatentPipeline
                              ? QStringLiteral("Latent render — LibRaw demosaic + LCMS display transform")
                              : QStringLiteral("not a Latent render");
    }
    return true;
}

bool Core::renderPath(const QString &path, const LatentRenderRequest &request, RenderedImage *out,
                      QString *error) {
    const QByteArray encoded = QFile::encodeName(path);
    RenderHandle r(latent_library_render_path(m_handle.get(), encoded.constData(), &request));
    if (!r) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    int width = 0;
    int height = 0;
    latent_render_size(r.get(), &width, &height);
    size_t len = 0;
    const uint8_t *rgb = latent_render_rgb(r.get(), &len);
    if (out != nullptr) {
        out->image = copyRgb(rgb, width, height);
        out->report = fromCString(latent_render_report(r.get()));
        out->isLatentPipeline = latent_render_is_latent_pipeline(r.get()) != 0;
        out->provenance = out->isLatentPipeline
                              ? QStringLiteral("Latent render — LibRaw demosaic + LCMS display transform")
                              : QStringLiteral("not a Latent render");
    }
    return true;
}

bool Core::edit(const QString &photoId, LatentEditState *out, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    LatentEditState state{};
    if (latent_library_edit(m_handle.get(), id.constData(), &state) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = state;
    }
    return true;
}

bool Core::setEdit(const QString &photoId, const LatentEditState &state, const LatentEditState &base, qint64 *revision,
                   QString *error) {
    const QByteArray id = photoId.toUtf8();
    int64_t rev = 0;
    if (latent_library_set_edit(m_handle.get(), id.constData(), &state, &base, &rev) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (revision != nullptr) {
        *revision = rev;
    }
    return true;
}

bool Core::resetEdit(const QString &photoId, qint64 *revision, QString *error) {
    const QByteArray id = photoId.toUtf8();
    int64_t rev = 0;
    if (latent_library_reset_edit(m_handle.get(), id.constData(), &rev) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (revision != nullptr) {
        *revision = rev;
    }
    return true;
}

bool Core::undo(const QString &photoId, LatentEditState *out, bool *applied, QString *error) {
    const QByteArray id = photoId.toUtf8();
    LatentEditState state{};
    const int32_t rc = latent_library_undo(m_handle.get(), id.constData(), &state);
    if (rc == LATENT_ABSENT) {
        if (applied != nullptr) {
            *applied = false;
        }
        return true;
    }
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (applied != nullptr) {
        *applied = true;
    }
    if (out != nullptr) {
        *out = state;
    }
    return true;
}

bool Core::redo(const QString &photoId, LatentEditState *out, bool *applied, QString *error) {
    const QByteArray id = photoId.toUtf8();
    LatentEditState state{};
    const int32_t rc = latent_library_redo(m_handle.get(), id.constData(), &state);
    if (rc == LATENT_ABSENT) {
        if (applied != nullptr) {
            *applied = false;
        }
        return true;
    }
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (applied != nullptr) {
        *applied = true;
    }
    if (out != nullptr) {
        *out = state;
    }
    return true;
}

bool Core::editPosition(const QString &photoId, LatentEditPosition *out, QString *error) {
    const QByteArray id = photoId.toUtf8();
    LatentEditPosition pos{};
    if (latent_library_edit_position(m_handle.get(), id.constData(), &pos) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = pos;
    }
    return true;
}

bool Core::editInfo(const QString &photoId, LatentEditInfo *out, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    LatentEditInfo info{};
    if (latent_library_edit_info(m_handle.get(), id.constData(), &info) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = info;
    }
    return true;
}

qint64 Core::editChangeSeq() const {
    int64_t seq = 0;
    if (latent_library_edit_change_seq(m_handle.get(), &seq) != LATENT_OK) {
        return -1;
    }
    return seq;
}

double Core::asShotKelvin(const QString &photoId) const {
    const QByteArray id = photoId.toUtf8();
    double k = 0.0;
    if (latent_library_as_shot_kelvin(m_handle.get(), id.constData(), &k) != LATENT_OK) {
        return 0.0;
    }
    return k;
}

bool Core::setRating(const QString &photoId, int rating, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_set_rating(m_handle.get(), id.constData(), rating) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::setColorLabel(const QString &photoId, int label, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_set_color_label(m_handle.get(), id.constData(), label) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::setPickFlag(const QString &photoId, int flag, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_set_pick_flag(m_handle.get(), id.constData(), flag) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::addKeyword(const QString &photoId, const QString &keyword, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray kw = keyword.toUtf8();
    if (latent_library_add_keyword(m_handle.get(), id.constData(), kw.constData()) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::removeKeyword(const QString &photoId, const QString &keyword, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray kw = keyword.toUtf8();
    if (latent_library_remove_keyword(m_handle.get(), id.constData(), kw.constData()) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

QStringList Core::keywords(const QString &photoId, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    char *result = latent_library_get_keywords(m_handle.get(), id.constData());
    if (!result) {
        if (error) *error = lastError();
        return QStringList();
    }
    QString keywordsStr = QString::fromUtf8(result);
    latent_string_free(result);
    if (keywordsStr.isEmpty()) {
        return QStringList();
    }
    QStringList parts = keywordsStr.split(QLatin1Char(','), Qt::SkipEmptyParts);
    for (QString &p : parts) {
        p = p.trimmed();
    }
    return parts;
}

QString Core::metadataJson(const QString &photoId, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    char *raw = latent_library_metadata_json(m_handle.get(), id.constData());
    if (!raw) {
        if (error) *error = lastError();
        return QString();
    }
    QString out = QString::fromUtf8(raw);
    latent_string_free(raw);
    return out;
}

bool Core::setDescriptiveMetadataJson(const QString &photoId, const QString &iptcJson,
                                      QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray json = iptcJson.toUtf8();
    if (latent_library_set_descriptive_metadata_json(m_handle.get(), id.constData(),
                                                     json.constData()) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::writeXmpSidecar(const QString &photoId, QString *outPath, QString *error) {
    const QByteArray id = photoId.toUtf8();
    char *raw = latent_library_write_xmp_sidecar(m_handle.get(), id.constData());
    if (!raw) {
        if (error) *error = lastError();
        return false;
    }
    if (outPath) {
        *outPath = QString::fromUtf8(raw);
    }
    latent_string_free(raw);
    return true;
}

bool Core::readXmpSidecar(const QString &photoId, bool *outFound, QString *error) {
    const QByteArray id = photoId.toUtf8();
    int32_t found = 0;
    if (latent_library_read_xmp_sidecar(m_handle.get(), id.constData(), &found) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    if (outFound) {
        *outFound = (found != 0);
    }
    return true;
}

bool Core::autoWriteXmp(bool *outEnabled, QString *error) const {
    int32_t enabled = 0;
    if (latent_library_auto_write_xmp(m_handle.get(), &enabled) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    if (outEnabled) {
        *outEnabled = (enabled != 0);
    }
    return true;
}

bool Core::setAutoWriteXmp(bool enabled, QString *error) {
    if (latent_library_set_auto_write_xmp(m_handle.get(), enabled ? 1 : 0) != LATENT_OK) {
        if (error) *error = lastError();
        return false;
    }
    return true;
}

bool Core::exportImage(const QString &photoId, const QString &dest, int format, int jpegQuality,
                       LatentExportReport *out, QString *error) {
    return exportImageWithMetadata(photoId, dest, format, jpegQuality, LATENT_META_ALL,
                                   LATENT_EXPORT_PROFILE_SRGB, out, error);
}

bool Core::exportImageWithMetadata(const QString &photoId, const QString &dest, int format,
                                   int jpegQuality, int metadataPolicy, int exportProfile,
                                   LatentExportReport *out, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray path = QFile::encodeName(dest);
    LatentExportReport report{};
    if (latent_library_export_with_metadata(m_handle.get(), id.constData(), path.constData(),
                                            static_cast<int32_t>(format),
                                            static_cast<int32_t>(jpegQuality),
                                            static_cast<int32_t>(metadataPolicy),
                                            static_cast<int32_t>(exportProfile),
                                            &report) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = report;
    }
    return true;
}

bool Core::preferences(LatentPreferences *out, QString *error) const {
    LatentPreferences prefs{};
    if (latent_library_preferences(m_handle.get(), &prefs) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = prefs;
    }
    return true;
}

bool Core::setPreferences(const LatentPreferences &prefs, QString *error) {
    if (latent_library_set_preferences(m_handle.get(), &prefs) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::cacheStats(LatentCacheStats *out, QString *error) const {
    LatentCacheStats stats{};
    if (latent_library_cache_stats(m_handle.get(), &stats) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = stats;
    }
    return true;
}

bool Core::clearCache(LatentCacheStats *before, QString *error) {
    LatentCacheStats stats{};
    if (latent_library_clear_cache(m_handle.get(), &stats) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (before != nullptr) {
        *before = stats;
    }
    return true;
}

bool Core::refreshAvailability(int *checked, int *online, int *missing, QString *error) {
    LatentAvailability avail{};
    if (latent_library_refresh_availability(m_handle.get(), &avail) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (checked != nullptr) {
        *checked = avail.checked;
    }
    if (online != nullptr) {
        *online = avail.online;
    }
    if (missing != nullptr) {
        *missing = avail.missing;
    }
    return true;
}

namespace {
BackupEntry readBackupEntry(const LatentBackupEntry &raw) {
    BackupEntry e;
    e.path = fromFixed(raw.path, sizeof(raw.path));
    e.backupId = fromFixed(raw.backup_id, sizeof(raw.backup_id));
    e.trigger = fromFixed(raw.trigger, sizeof(raw.trigger));
    e.createdAtUnix = raw.created_at_unix;
    e.totalBytes = raw.total_bytes;
    e.photoCount = raw.photo_count;
    e.editRevisionCount = raw.edit_revision_count;
    e.schemaVersion = raw.schema_version;
    return e;
}
}  // namespace

bool Core::checkHealth(QString *summary, QString *error) const {
    char buf[1024] = {'\0'};
    const int rc = latent_library_check_health(m_handle.get(), buf, sizeof(buf));
    if (summary != nullptr) {
        *summary = fromFixed(buf, sizeof(buf));
    }
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::backupPolicy(LatentBackupPolicy *out, QString *error) const {
    if (latent_library_backup_policy(m_handle.get(), out) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::setBackupPolicy(const LatentBackupPolicy &policy, QString *error) {
    if (latent_library_set_backup_policy(m_handle.get(), &policy) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::createBackup(const QString &destDir, BackupEntry *out, QString *error) const {
    const QByteArray destBytes = destDir.isEmpty() ? QByteArray() : QFile::encodeName(destDir);
    const char *destPtr = destBytes.isEmpty() ? nullptr : destBytes.constData();
    LatentBackupEntry raw{};
    if (latent_library_create_backup(m_handle.get(), destPtr, &raw) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (out != nullptr) {
        *out = readBackupEntry(raw);
    }
    return true;
}

bool Core::maybeAutoBackup(bool *created, BackupEntry *out, QString *error) {
    LatentBackupEntry raw{};
    const int rc = latent_library_maybe_auto_backup(m_handle.get(), &raw);
    if (rc == LATENT_ABSENT) {
        if (created != nullptr) {
            *created = false;
        }
        return true;
    }
    if (rc != LATENT_OK) {
        if (created != nullptr) {
            *created = false;
        }
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    if (created != nullptr) {
        *created = true;
    }
    if (out != nullptr) {
        *out = readBackupEntry(raw);
    }
    return true;
}

QVector<BackupEntry> Core::listBackups(const QString &destDir) const {
    QVector<BackupEntry> out;
    const QByteArray destBytes = destDir.isEmpty() ? QByteArray() : QFile::encodeName(destDir);
    const char *destPtr = destBytes.isEmpty() ? nullptr : destBytes.constData();
    BackupListHandle list(latent_library_list_backups(m_handle.get(), destPtr));
    if (!list) {
        return out;
    }
    const int n = latent_backup_list_count(list.get());
    out.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentBackupEntry raw{};
        if (latent_backup_list_at(list.get(), i, &raw) == LATENT_OK) {
            out.append(readBackupEntry(raw));
        }
    }
    return out;
}

bool verifyBackupDir(const QString &backupDir, QString *summary, QString *error) {
    const QByteArray dirBytes = QFile::encodeName(backupDir);
    char buf[1024] = {'\0'};
    const int rc = latent_backup_verify(dirBytes.constData(), buf, sizeof(buf));
    if (summary != nullptr) {
        *summary = fromFixed(buf, sizeof(buf));
    }
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool restoreBackupDir(const QString &backupDir, const QString &catalogPath,
                      const QString &assetDir, QString *summary, QString *error) {
    const QByteArray bBytes = QFile::encodeName(backupDir);
    const QByteArray cBytes = QFile::encodeName(catalogPath);
    const QByteArray aBytes = QFile::encodeName(assetDir);
    char buf[1024] = {'\0'};
    const int rc = latent_backup_restore(bBytes.constData(), cBytes.constData(), aBytes.constData(),
                                         buf, sizeof(buf));
    if (summary != nullptr) {
        *summary = fromFixed(buf, sizeof(buf));
    }
    if (rc != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

QString Core::syncFingerprint(QString *error) const {
    char buf[LATENT_TEXT_MAX] = {'\0'};
    if (latent_library_sync_fingerprint(m_handle.get(), buf, sizeof(buf)) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return {};
    }
    return fromFixed(buf, sizeof(buf));
}

QVector<SyncPairingEntry> Core::syncPending(QString *error) const {
    QVector<SyncPairingEntry> out;
    SyncPairingListHandle list(latent_library_sync_pending(m_handle.get()));
    if (!list) {
        if (error != nullptr) {
            *error = lastError();
        }
        return out;
    }
    const int n = latent_sync_pairing_list_count(list.get());
    out.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentSyncPairing raw{};
        if (latent_sync_pairing_list_at(list.get(), i, &raw) != LATENT_OK) {
            continue;
        }
        SyncPairingEntry e;
        e.id = raw.id;
        e.deviceId = fromFixed(raw.device_id, sizeof(raw.device_id));
        e.deviceName = fromFixed(raw.device_name, sizeof(raw.device_name));
        e.createdAt = raw.created_at;
        out.append(e);
    }
    return out;
}

bool Core::syncApprove(qint64 requestId, const QString &code, QString *error) {
    const QByteArray codeBytes = code.toUtf8();
    if (latent_library_sync_approve(m_handle.get(), requestId, codeBytes.constData()) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::syncDeny(qint64 requestId, QString *error) {
    if (latent_library_sync_deny(m_handle.get(), requestId) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

QVector<SyncDeviceEntry> Core::syncDevices(QString *error) const {
    QVector<SyncDeviceEntry> out;
    SyncDeviceListHandle list(latent_library_sync_devices(m_handle.get()));
    if (!list) {
        if (error != nullptr) {
            *error = lastError();
        }
        return out;
    }
    const int n = latent_sync_device_list_count(list.get());
    out.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentSyncDevice raw{};
        if (latent_sync_device_list_at(list.get(), i, &raw) != LATENT_OK) {
            continue;
        }
        SyncDeviceEntry e;
        e.deviceId = fromFixed(raw.device_id, sizeof(raw.device_id));
        e.name = fromFixed(raw.name, sizeof(raw.name));
        e.status = fromFixed(raw.status, sizeof(raw.status));
        e.lastSeen = raw.last_seen;
        out.append(e);
    }
    return out;
}

bool Core::syncRevoke(const QString &devicePrefix, QString *error) {
    const QByteArray prefix = devicePrefix.toUtf8();
    if (latent_library_sync_revoke(m_handle.get(), prefix.constData()) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

QVector<SyncConflictEntry> Core::syncConflicts(bool openOnly, QString *error) const {
    QVector<SyncConflictEntry> out;
    SyncConflictListHandle list(latent_library_sync_conflicts(m_handle.get(), openOnly ? 1 : 0));
    if (!list) {
        if (error != nullptr) {
            *error = lastError();
        }
        return out;
    }
    const int n = latent_sync_conflict_list_count(list.get());
    out.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentSyncConflict raw{};
        if (latent_sync_conflict_list_at(list.get(), i, &raw) != LATENT_OK) {
            continue;
        }
        SyncConflictEntry e;
        e.conflictId = raw.conflict_id;
        e.assetId = fromFixed(raw.asset_id, sizeof(raw.asset_id));
        e.field = fromFixed(raw.field, sizeof(raw.field));
        e.serverValue = fromFixed(raw.server_value, sizeof(raw.server_value));
        e.incomingValue = fromFixed(raw.incoming_value, sizeof(raw.incoming_value));
        e.state = fromFixed(raw.state, sizeof(raw.state));
        e.serverRevision = raw.server_revision;
        out.append(e);
    }
    return out;
}

bool Core::syncResolve(qint64 conflictId, bool takeDevice, QString *error) {
    if (latent_library_sync_resolve(m_handle.get(), conflictId, takeDevice ? 1 : 0) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

QVector<SyncAssetEntry> Core::syncAssets(QString *error) const {
    QVector<SyncAssetEntry> out;
    SyncAssetListHandle list(latent_library_sync_assets(m_handle.get()));
    if (!list) {
        if (error != nullptr) {
            *error = lastError();
        }
        return out;
    }
    const int n = latent_sync_asset_list_count(list.get());
    out.reserve(qMax(0, n));
    for (int i = 0; i < n; ++i) {
        LatentSyncAsset raw{};
        if (latent_sync_asset_list_at(list.get(), i, &raw) != LATENT_OK) {
            continue;
        }
        SyncAssetEntry e;
        e.assetId = fromFixed(raw.asset_id, sizeof(raw.asset_id));
        e.fileName = fromFixed(raw.file_name, sizeof(raw.file_name));
        e.shared = raw.shared != 0;
        e.revision = raw.revision;
        out.append(e);
    }
    return out;
}

bool Core::syncShare(const QString &photoId, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_sync_share(m_handle.get(), id.constData(), 0) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

bool Core::syncUnshare(const QString &assetId, QString *error) {
    const QByteArray id = assetId.toUtf8();
    if (latent_library_sync_unshare(m_handle.get(), id.constData()) != LATENT_OK) {
        if (error != nullptr) {
            *error = lastError();
        }
        return false;
    }
    return true;
}

namespace {
QString takeJson(char *raw, QString *error) {
    if (raw == nullptr) {
        if (error != nullptr) {
            *error = lastError();
        }
        return {};
    }
    const QString text = QString::fromUtf8(raw);
    latent_string_free(raw);
    return text;
}
}  // namespace

QString Core::presetsJson(QString *error) const {
    return takeJson(latent_library_presets_json(m_handle.get()), error);
}

bool Core::applyPreset(const QString &photoId, const QString &presetId, qint64 *revision, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray preset = presetId.toUtf8();
    const qint64 rev = latent_library_apply_preset(m_handle.get(), id.constData(), preset.constData());
    if (rev <= 0) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    if (revision != nullptr) *revision = rev;
    return true;
}

bool Core::savePresetFromPhoto(const QString &photoId, const QString &name, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray n = name.toUtf8();
    if (latent_library_save_preset_from_photo(m_handle.get(), id.constData(), n.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

bool Core::importPreset(const QString &path, QString *error) {
    const QByteArray p = path.toUtf8();
    if (latent_library_import_preset(m_handle.get(), p.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

bool Core::deletePreset(const QString &presetId, QString *error) {
    const QByteArray p = presetId.toUtf8();
    if (latent_library_delete_preset(m_handle.get(), p.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

QString Core::recipesJson(QString *error) const {
    return takeJson(latent_library_recipes_json(m_handle.get()), error);
}

bool Core::exportRecipe(const QString &photoId, const QString &dest, const QString &recipeId,
                        LatentExportReport *out, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray d = dest.toUtf8();
    const QByteArray r = recipeId.toUtf8();
    if (latent_library_export_recipe(m_handle.get(), id.constData(), d.constData(), r.constData(), out) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

QString Core::batchExportJson(const QStringList &photoIds, const QString &destDir, const QString &recipeId,
                              QString *error) {
    const QByteArray csv = photoIds.join(QLatin1Char(',')).toUtf8();
    const QByteArray dest = destDir.toUtf8();
    const QByteArray recipe = recipeId.toUtf8();
    return takeJson(latent_library_batch_export_json(m_handle.get(), csv.constData(), dest.constData(),
                                                     recipe.constData()),
                    error);
}

bool Core::setLut(const QString &photoId, const QString &path, float intensity, const QString &space,
                  QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray p = path.toUtf8();
    const QByteArray s = space.toUtf8();
    if (latent_library_set_lut(m_handle.get(), id.constData(), p.constData(), intensity, s.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

bool Core::clearLut(const QString &photoId, QString *error) {
    const QByteArray id = photoId.toUtf8();
    if (latent_library_clear_lut(m_handle.get(), id.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

QString Core::lutJson(const QString &photoId, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    return takeJson(latent_library_lut_json(m_handle.get(), id.constData()), error);
}

bool Core::createVirtualCopy(const QString &photoId, QString *outId, QString *error) {
    const QByteArray id = photoId.toUtf8();
    char buf[33] = {};
    if (latent_library_create_virtual_copy(m_handle.get(), id.constData(), buf) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    if (outId != nullptr) *outId = QString::fromLatin1(buf);
    return true;
}

QString Core::snapshotsJson(const QString &photoId, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    return takeJson(latent_library_snapshots_json(m_handle.get(), id.constData()), error);
}

bool Core::saveSnapshot(const QString &photoId, const QString &name, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray n = name.toUtf8();
    if (latent_library_save_snapshot(m_handle.get(), id.constData(), n.constData()) != LATENT_OK) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    return true;
}

bool Core::restoreSnapshot(const QString &photoId, const QString &snapshotId, qint64 *revision, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray s = snapshotId.toUtf8();
    const qint64 rev = latent_library_restore_snapshot(m_handle.get(), id.constData(), s.constData());
    if (rev <= 0) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    if (revision != nullptr) *revision = rev;
    return true;
}

QString Core::editJson(const QString &photoId, QString *error) const {
    const QByteArray id = photoId.toUtf8();
    return takeJson(latent_library_edit_json(m_handle.get(), id.constData()), error);
}

bool Core::pasteAdjustments(const QString &photoId, const QString &paramsJson, qint64 *revision, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray json = paramsJson.toUtf8();
    const qint64 rev = latent_library_paste_adjustments(m_handle.get(), id.constData(), json.constData());
    if (rev <= 0) {
        if (error != nullptr) *error = lastError();
        return false;
    }
    if (revision != nullptr) *revision = rev;
    return true;
}

QString Core::compareBeforeAfter(const QString &photoId, const QString &sideBySidePng, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray png = sideBySidePng.toUtf8();
    return takeJson(latent_library_compare_before_after_json(m_handle.get(), id.constData(), png.constData()),
                    error);
}

QString Core::compareReference(const QString &photoId, const QString &referencePng,
                               const QString &sideBySidePng, QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray ref = referencePng.toUtf8();
    const QByteArray png = sideBySidePng.toUtf8();
    return takeJson(latent_library_compare_reference_json(m_handle.get(), id.constData(), ref.constData(),
                                                          png.constData()),
                    error);
}

}  // namespace latent

