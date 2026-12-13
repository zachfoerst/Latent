#include "LatentCore.h"

#include <QFile>
#include <QFileInfo>

#include <cstring>

namespace latent {
namespace {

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

/// Copy borrowed RGB888 pixels into an owning QImage.
///
/// The core's buffer is valid only until its handle is freed, so the shell always deep
/// copies. `width * 3` as the stride is safe because the core documents tightly packed
/// rows with no padding.
QImage copyRgb(const uint8_t *data, int width, int height) {
    if (data == nullptr || width <= 0 || height <= 0) {
        return QImage();
    }
    QImage img(width, height, QImage::Format_RGB888);
    for (int y = 0; y < height; ++y) {
        std::memcpy(img.scanLine(y), data + static_cast<size_t>(y) * width * 3,
                    static_cast<size_t>(width) * 3);
    }
    return img;
}

}  // namespace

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
    *out = Core(LibraryHandle(handle));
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
    *out = Core(LibraryHandle(handle));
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

QVector<PhotoEntry> Core::photosFiltered(int sort, const LatentPhotoFilter &filter) const {
    QVector<PhotoEntry> out;
    ListHandle list(latent_library_photos_filtered(m_handle.get(), sort, &filter));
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

bool Core::importFolder(const QString &dir, bool verifyDecode, ImportResult *out, QString *error) {
    LatentImportOptions opts{};
    opts.recursive = 1;
    opts.include_hidden = 0;
    opts.extract_previews = 1;
    opts.attempt_unknown_extensions = 0;
    opts.verify_decode = verifyDecode ? 1 : 0;

    const QByteArray encoded = QFile::encodeName(dir);
    ReportHandle report(
        latent_library_import_folder(m_handle.get(), encoded.constData(), &opts));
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

bool Core::importIntoCapture(const QString &dir, bool verifyDecode, ImportResult *out,
                             QString *error) {
    LatentImportOptions opts{};
    opts.recursive = 1;
    opts.include_hidden = 0;
    opts.extract_previews = 1;
    opts.attempt_unknown_extensions = 0;
    opts.verify_decode = verifyDecode ? 1 : 0;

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

bool Core::thumbnail(const QString &photoId, Thumbnail *out) {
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
    QImage img = QImage::fromData(QByteArray(reinterpret_cast<const char *>(bytes),
                                             static_cast<int>(len)));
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
    return exportImageWithMetadata(photoId, dest, format, jpegQuality, LATENT_META_ALL, out, error);
}

bool Core::exportImageWithMetadata(const QString &photoId, const QString &dest, int format,
                                   int jpegQuality, int metadataPolicy, LatentExportReport *out,
                                   QString *error) {
    const QByteArray id = photoId.toUtf8();
    const QByteArray path = QFile::encodeName(dest);
    LatentExportReport report{};
    if (latent_library_export_with_metadata(m_handle.get(), id.constData(), path.constData(),
                                            static_cast<int32_t>(format),
                                            static_cast<int32_t>(jpegQuality),
                                            static_cast<int32_t>(metadataPolicy),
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

}  // namespace latent
