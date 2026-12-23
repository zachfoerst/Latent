// Grid model backed by the Latent catalog.
//
// The model holds no imaging logic: it asks the core for the photo list and for each
// thumbnail, and it paints whatever the core says the image is. That matters for the
// provenance rule — a grid cell that shows a camera preview carries the core's own label
// for it, and a cell with no preview says so instead of showing a plausible-looking
// placeholder that could be mistaken for a render.

#pragma once

#include <QAbstractListModel>
#include <QCache>
#include <QFutureWatcher>
#include <QHash>
#include <QPixmap>
#include <QSet>
#include <QVector>

#include <functional>
#include <memory>

#include "BackgroundCore.h"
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

    /// Load tiles from this library from now on, forgetting any already loaded.
    void setSource(const CoreTarget &target);
    /// Release the library files. Call setSource() to load tiles again.
    void closeSource();

    /// Re-read the photo list from the core. Tiles load in the background as cells are
    /// painted, so this stays quick however large the catalog is.
    void reload(Core *core, int sort, const LatentPhotoFilter &filter = {}, qint64 collection = 0);
    /// Re-read photos in one Session folder (Capture / Selects / Output / Trash).
    void reloadSessionFolder(Core *core, int folder, int sort);

    int rowCount(const QModelIndex &parent = QModelIndex()) const override;
    QVariant data(const QModelIndex &index, int role) const override;

    /// The entry at `row`, or nullptr if out of range.
    const PhotoEntry *entryAt(int row) const;

    /// Change one entry in place, without the reset (and lost scroll position) of a reload.
    void updateEntry(int row, const std::function<void(PhotoEntry &)> &change);

    /// The photo's tile if it has already been loaded.
    bool loadedTile(const QString &id, QImage *image, QString *provenance) const;

private:
    /// A tile for a photo that has no embedded preview. Deliberately text-bearing so it
    /// cannot be mistaken for image data.
    static QPixmap placeholderTile(const QString &fileName, bool online);

    struct Tile {
        QString id;
        QImage image;
        QPixmap pixmap;  ///< filled in on the UI thread
        QString provenance;
        const BackgroundCore *loader = nullptr;  ///< identity only, never dereferenced
    };

    void setEntries(const QVector<PhotoEntry> &entries);
    void onTilesLoaded();
    // Called from data(): asking for a tile is what schedules its loading.
    QPixmap tileFor(const PhotoEntry &e) const;
    QString provenanceFor(const PhotoEntry &e) const;
    void requestTile(const QString &id) const;
    void loadNextTiles() const;

    QVector<PhotoEntry> m_entries;
    QHash<QString, int> m_rows;
    QCache<QString, Tile> m_tiles;
    QSet<QString> m_failed;
    mutable QStringList m_wanted;  ///< newest last
    mutable QFutureWatcher<QVector<Tile>> m_loading;
    std::shared_ptr<BackgroundCore> m_loader;
    CoreTarget m_target;
};

}  // namespace latent
