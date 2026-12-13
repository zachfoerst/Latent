// Grid model backed by the Latent catalog.
//
// The model holds no imaging logic: it asks the core for the photo list and for each
// thumbnail, and it paints whatever the core says the image is. That matters for the
// provenance rule — a grid cell that shows a camera preview carries the core's own label
// for it, and a cell with no preview says so instead of showing a plausible-looking
// placeholder that could be mistaken for a render.

#pragma once

#include <QAbstractListModel>
#include <QPixmap>
#include <QVector>

#include "LatentCore.h"

namespace latent {

class Core;

/// Roles exposed by the model beyond the standard Qt ones.
enum PhotoRole {
    PhotoIdRole = Qt::UserRole + 1,
    PathRole,
    CameraRole,
    CapturedAtRole,
    DimensionsRole,
    OnlineRole,
    ProvenanceRole,  ///< what the cell's image actually is
    RatingRole,      ///< 0-5 stars
    ColorLabelRole,  ///< 0 = none, 1-5 = red/orange/yellow/green/blue
    PickFlagRole,    ///< -1 = reject, 0 = unflagged, 1 = pick
};

class PhotoListModel : public QAbstractListModel {
    Q_OBJECT
public:
    explicit PhotoListModel(QObject *parent = nullptr);

    /// Re-read the photo list from the core and (re)load thumbnails.
    void reload(Core *core, int sort, const LatentPhotoFilter &filter = {}, qint64 collection = 0);
    /// Re-read photos in one Session folder (Capture / Selects / Output / Trash).
    void reloadSessionFolder(Core *core, int folder, int sort);

    int rowCount(const QModelIndex &parent = QModelIndex()) const override;
    QVariant data(const QModelIndex &index, int role) const override;

    /// The entry at `row`, or nullptr if out of range.
    const PhotoEntry *entryAt(int row) const;

private:
    /// A tile for a photo that has no embedded preview. Deliberately text-bearing so it
    /// cannot be mistaken for image data.
    static QPixmap placeholderTile(const QString &fileName, bool online);

    struct Cell {
        PhotoEntry entry;
        QPixmap tile;
        QString provenance;
    };
    QVector<Cell> m_cells;
};

}  // namespace latent
