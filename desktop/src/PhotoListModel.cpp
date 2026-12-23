#include "PhotoListModel.h"

#include <QColor>
#include <QDateTime>
#include <QFont>
#include <QFontMetrics>
#include <QPainter>
#include <QtConcurrent>

namespace latent {

namespace {
constexpr int kTile = 160;
constexpr int kMaxTiles = 1500;     // about 100 MB of pixmaps
constexpr int kMaxWanted = 200;     // more than any window shows at once
constexpr int kTilesPerBatch = 8;
}

PhotoListModel::PhotoListModel(QObject *parent) : QAbstractListModel(parent) {
    m_tiles.setMaxCost(kMaxTiles);
    connect(&m_loading, &QFutureWatcher<QVector<Tile>>::finished, this,
            &PhotoListModel::onTilesLoaded);
}

void PhotoListModel::setSource(const CoreTarget &target) {
    m_target = target;
    m_loader = std::make_shared<BackgroundCore>();
    m_tiles.clear();
    m_failed.clear();
    m_wanted.clear();
}

void PhotoListModel::closeSource() {
    if (m_loader) {
        m_loader->close();
    }
}

void PhotoListModel::reload(Core *core, int sort, const LatentPhotoFilter &filter, qint64 collection) {
    setEntries(core != nullptr && core->isValid() ? core->photosFiltered(sort, filter, collection)
                                                  : QVector<PhotoEntry>());
}

void PhotoListModel::reloadSessionFolder(Core *core, int folder, int sort) {
    setEntries(core != nullptr && core->isValid() ? core->photosInFolder(folder, sort)
                                                  : QVector<PhotoEntry>());
}

void PhotoListModel::setEntries(const QVector<PhotoEntry> &entries) {
    beginResetModel();
    m_entries = entries;
    m_rows.clear();
    m_rows.reserve(entries.size());
    for (int row = 0; row < entries.size(); ++row) {
        m_rows.insert(entries.at(row).id, row);
    }
    // Loaded tiles stay: the core writes a photo's cached preview only when importing it.
    m_failed.clear();
    m_wanted.clear();
    endResetModel();
}

void PhotoListModel::updateEntry(int row, const std::function<void(PhotoEntry &)> &change) {
    if (row < 0 || row >= m_entries.size()) {
        return;
    }
    change(m_entries[row]);
    emit dataChanged(index(row, 0), index(row, 0));
}

bool PhotoListModel::loadedTile(const QString &id, QImage *image, QString *provenance) const {
    const Tile *tile = m_tiles.object(id);
    if (tile == nullptr) {
        return false;
    }
    *image = tile->image;
    *provenance = tile->provenance;
    return true;
}

void PhotoListModel::requestTile(const QString &id) const {
    // The view asks for what it is painting, so the newest requests are the visible ones.
    m_wanted.removeOne(id);
    m_wanted.append(id);
    if (m_wanted.size() > kMaxWanted) {
        m_wanted.removeFirst();
    }
    loadNextTiles();
}

void PhotoListModel::loadNextTiles() const {
    if (m_loading.isRunning() || m_wanted.isEmpty() || !m_loader) {
        return;
    }
    QStringList batch;
    while (batch.size() < kTilesPerBatch && !m_wanted.isEmpty()) {
        batch.append(m_wanted.takeLast());
    }
    m_loading.setFuture(QtConcurrent::run([loader = m_loader, target = m_target, batch] {
        QVector<Tile> tiles;
        for (const QString &id : batch) {
            Tile tile;
            tile.id = id;
            tile.loader = loader.get();
            Thumbnail thumb;
            QString error;
            loader->run(target, &error, [&](Core &core) { core.thumbnail(id, &thumb, kTile); });
            tile.image = thumb.image;
            tile.provenance = thumb.provenance;
            tiles.append(tile);
        }
        return tiles;
    }));
}

void PhotoListModel::onTilesLoaded() {
    const QVector<Tile> tiles = m_loading.result();
    for (const Tile &tile : tiles) {
        if (tile.loader != m_loader.get()) {
            continue;  // from a library that is no longer open
        }
        if (tile.image.isNull()) {
            m_failed.insert(tile.id);
        } else {
            auto *loaded = new Tile(tile);
            loaded->pixmap = QPixmap::fromImage(tile.image);
            m_tiles.insert(tile.id, loaded);
        }
        const auto row = m_rows.constFind(tile.id);
        if (row != m_rows.constEnd()) {
            emit dataChanged(index(*row, 0), index(*row, 0),
                             {Qt::DecorationRole, Qt::ToolTipRole, ProvenanceRole});
        }
    }
    loadNextTiles();
}

QPixmap PhotoListModel::tileFor(const PhotoEntry &e) const {
    if (const Tile *tile = m_tiles.object(e.id)) {
        return tile->pixmap;
    }
    if (!e.hasPreview || m_failed.contains(e.id)) {
        return placeholderTile(e.fileName, e.online);
    }
    requestTile(e.id);
    static const QPixmap loading = [] {
        QPixmap blank(kTile, kTile);
        blank.fill(QColor(46, 48, 54));
        return blank;
    }();
    return loading;
}

QString PhotoListModel::provenanceFor(const PhotoEntry &e) const {
    if (const Tile *tile = m_tiles.object(e.id)) {
        return tile->provenance;
    }
    if (e.hasPreview && !m_failed.contains(e.id)) {
        return QStringLiteral("cached preview, still loading");
    }
    return e.online ? QStringLiteral("no embedded preview in this file — select it to run a "
                                     "real Latent decode")
                    : QStringLiteral("original not available");
}

int PhotoListModel::rowCount(const QModelIndex &parent) const {
    return parent.isValid() ? 0 : m_entries.size();
}

QVariant PhotoListModel::data(const QModelIndex &index, int role) const {
    if (!index.isValid() || index.row() < 0 || index.row() >= m_entries.size()) {
        return QVariant();
    }
    const PhotoEntry &e = m_entries.at(index.row());
    switch (role) {
    case Qt::DecorationRole:
        return tileFor(e);
    case Qt::DisplayRole: {
        const QString captured = e.hasCapturedAt
                                     ? QDateTime::fromSecsSinceEpoch(e.capturedAtUnix)
                                           .toString(QStringLiteral("yyyy-MM-dd HH:mm"))
                                     : QStringLiteral("no timestamp");
        QString ratingStr;
        if (e.rating > 0) {
            ratingStr = QString(e.rating, QChar(0x2605));  // ★ stars
        }
        QString labelStr;
        static const QStringList labelNames = {"", "Red", "Orange", "Yellow", "Green", "Blue"};
        if (e.colorLabel > 0 && e.colorLabel <= 5) {
            labelStr = labelNames[e.colorLabel];
        }
        QString pickStr;
        if (e.pickFlag == 1) {
            pickStr = QStringLiteral(" ✓");
        } else if (e.pickFlag == -1) {
            pickStr = QStringLiteral(" ✗");
        }
        QString meta;
        if (!ratingStr.isEmpty()) meta += ratingStr;
        if (!labelStr.isEmpty()) meta += (meta.isEmpty() ? "" : " ") + labelStr;
        if (!pickStr.isEmpty()) meta += pickStr;
        
        return QStringLiteral("%1\n%2 · %3×%4%5%6")
            .arg(e.fileName, captured)
            .arg(e.width)
            .arg(e.height)
            .arg(e.online ? QString() : QStringLiteral("  [offline]"))
            .arg(meta.isEmpty() ? QString() : QStringLiteral("\n") + meta);
    }
    case Qt::ToolTipRole:
        return QStringLiteral("%1\n%2\n%3×%4 (%5 MP, %6-bit RAW)\n%7")
            .arg(e.path, e.camera)
            .arg(e.width)
            .arg(e.height)
            .arg(e.megapixels, 0, 'f', 1)
            .arg(e.rawBits)
            .arg(provenanceFor(e));
    case PhotoIdRole:
        return e.id;
    case PathRole:
        return e.path;
    case CameraRole:
        return e.camera;
    case CapturedAtRole:
        return e.hasCapturedAt ? QVariant(e.capturedAtUnix) : QVariant();
    case DimensionsRole:
        return QSize(e.width, e.height);
    case OnlineRole:
        return e.online;
    case ProvenanceRole:
        return provenanceFor(e);
    case RatingRole:
        return e.rating;
    case ColorLabelRole:
        return e.colorLabel;
    case PickFlagRole:
        return e.pickFlag;
    default:
        return QVariant();
    }
}

const PhotoEntry *PhotoListModel::entryAt(int row) const {
    if (row < 0 || row >= m_entries.size()) {
        return nullptr;
    }
    return &m_entries.at(row);
}

QPixmap PhotoListModel::placeholderTile(const QString &fileName, bool online) {
    QPixmap tile(kTile, kTile);
    tile.fill(online ? QColor(46, 48, 54) : QColor(64, 40, 40));

    QPainter p(&tile);
    p.setRenderHint(QPainter::Antialiasing, true);
    p.setPen(QColor(120, 126, 138));
    p.drawRect(tile.rect().adjusted(0, 0, -1, -1));

    QFont f = p.font();
    f.setPointSize(9);
    p.setFont(f);
    p.setPen(online ? QColor(190, 196, 208) : QColor(230, 170, 170));

    const QString headline =
        online ? QStringLiteral("no embedded preview") : QStringLiteral("original not available");
    const QFontMetrics fm(f);
    p.drawText(QRect(8, 18, kTile - 16, 40), Qt::AlignHCenter | Qt::TextWordWrap, headline);

    p.setPen(QColor(140, 146, 158));
    p.drawText(QRect(8, 62, kTile - 16, 60), Qt::AlignHCenter | Qt::TextWordWrap,
               fm.elidedText(fileName, Qt::ElideMiddle, kTile - 20));

    if (!online) {
        p.setPen(QColor(230, 170, 170));
        p.drawText(QRect(8, kTile - 34, kTile - 16, 26), Qt::AlignHCenter | Qt::TextWordWrap,
                   QStringLiteral("select to attempt a decode"));
    }
    return tile;
}

}  // namespace latent
