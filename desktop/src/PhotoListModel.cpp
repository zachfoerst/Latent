#include "PhotoListModel.h"

#include <QColor>
#include <QDateTime>
#include <QFont>
#include <QFontMetrics>
#include <QPainter>

namespace latent {

namespace {
constexpr int kTile = 160;
}

PhotoListModel::PhotoListModel(QObject *parent) : QAbstractListModel(parent) {}

void PhotoListModel::reload(Core *core, int sort, const LatentPhotoFilter &filter, qint64 collection) {
    beginResetModel();
    m_cells.clear();
    if (core != nullptr && core->isValid()) {
        const QVector<PhotoEntry> entries = core->photosFiltered(sort, filter, collection);
        m_cells.reserve(entries.size());
        for (const PhotoEntry &e : entries) {
            Cell cell;
            cell.entry = e;
            Thumbnail thumb;
            if (core->thumbnail(e.id, &thumb) && !thumb.image.isNull()) {
                cell.tile = QPixmap::fromImage(
                    thumb.image.scaled(kTile, kTile, Qt::KeepAspectRatio,
                                       Qt::SmoothTransformation));
                cell.provenance = thumb.provenance;
            } else {
                cell.tile = placeholderTile(e.fileName, e.online);
                cell.provenance = e.online
                                      ? QStringLiteral(
                                            "no embedded preview in this file — select it to "
                                            "run a real Latent decode")
                                      : QStringLiteral("original not available");
            }
            m_cells.append(cell);
        }
    }
    endResetModel();
}

void PhotoListModel::reloadSessionFolder(Core *core, int folder, int sort) {
    beginResetModel();
    m_cells.clear();
    if (core != nullptr && core->isValid()) {
        const QVector<PhotoEntry> entries = core->photosInFolder(folder, sort);
        m_cells.reserve(entries.size());
        for (const PhotoEntry &e : entries) {
            Cell cell;
            cell.entry = e;
            Thumbnail thumb;
            if (core->thumbnail(e.id, &thumb) && !thumb.image.isNull()) {
                cell.tile = QPixmap::fromImage(
                    thumb.image.scaled(kTile, kTile, Qt::KeepAspectRatio,
                                       Qt::SmoothTransformation));
                cell.provenance = thumb.provenance;
            } else {
                cell.tile = placeholderTile(e.fileName, e.online);
                cell.provenance = e.online
                                      ? QStringLiteral(
                                            "no embedded preview in this file — select it to "
                                            "run a real Latent decode")
                                      : QStringLiteral("original not available");
            }
            m_cells.append(cell);
        }
    }
    endResetModel();
}

int PhotoListModel::rowCount(const QModelIndex &parent) const {
    return parent.isValid() ? 0 : m_cells.size();
}

QVariant PhotoListModel::data(const QModelIndex &index, int role) const {
    if (!index.isValid() || index.row() < 0 || index.row() >= m_cells.size()) {
        return QVariant();
    }
    const Cell &cell = m_cells.at(index.row());
    const PhotoEntry &e = cell.entry;
    switch (role) {
    case Qt::DecorationRole:
        return cell.tile;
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
            .arg(cell.provenance);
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
        return cell.provenance;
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
    if (row < 0 || row >= m_cells.size()) {
        return nullptr;
    }
    return &m_cells.at(row).entry;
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
