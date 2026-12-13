// Main application window: catalog grid, detail view, adjustment panel and the
// diagnostics that prove what the pixels on screen actually came from.

#pragma once

#include <latent.h>

#include <QFutureWatcher>
#include <QMainWindow>
#include <QString>

#include "LatentCore.h"

class QCheckBox;
class QComboBox;
class QDockWidget;
class QLabel;
class QLineEdit;
class QListView;
class QPlainTextEdit;
class QTimer;

namespace latent {

class EditPanel;
class PhotoListModel;
class PhotoView;

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(const QString &catalogPath, const QString &assetDir,
                        const QByteArray &displayIcc, const QString &displayIccNote,
                        QWidget *parent = nullptr);
    ~MainWindow() override;

protected:
    void keyPressEvent(QKeyEvent *event) override;

private slots:
    void onImportFolder();
    void importFolder(bool allowDuplicates);
    void editCollection(bool create);
    void deleteCollection();
    void reviewFiles(bool duplicates);
    void loadCollections(qint64 selected);
    void onRefreshAvailability();
    void onShowDiagnostics();
    void onSelectionChanged();
    void onRenderFinished();
    void onZoomChanged(double zoom);

    void onEditStateChanged(const LatentEditState &state, bool committed);
    void onResetEdit();
    void onUndo();
    void onRedo();
    void onBeforePressed();
    void onBeforeReleased();
    void onCropModeToggled(bool on);
    void onCropCommitted(const QRectF &normalized);
    void onExportJpeg();
    void onExportTiff8();
    void onExportTiff16();
    void onPreferences();
    void onCacheStats();
    void onClearCache();
    void onPreviewDebounce();

private:
    void buildUi();
    void buildActions();
    void reloadGrid();
    void renderSelected(bool previewQuality, bool useOverride);
    void loadStoredEdit();
    /// Push a state obtained from the catalog (load, undo, redo) into panel, view and render.
    void applyEditState(const LatentEditState &state);
    void refreshEditPosition();
    void setStatus(const QString &text);
    void showFatal(const QString &what, const QString &detail);
    void exportCurrent(int formatCode, const QString &filter, const QString &defaultSuffix);

    Core m_core;
    QString m_catalogPath;
    QString m_assetPath;
    QString m_displayIccNote;
    /// Kept so the background renderer can open its own handle against the same profile.
    QByteArray m_displayIccSnapshot;

    PhotoListModel *m_model = nullptr;
    QListView *m_grid = nullptr;
    PhotoView *m_view = nullptr;
    QPlainTextEdit *m_report = nullptr;
    QDockWidget *m_reportDock = nullptr;
    QDockWidget *m_editDock = nullptr;
    EditPanel *m_panel = nullptr;
    QLabel *m_statusLabel = nullptr;
    QLabel *m_zoomLabel = nullptr;
    QTimer *m_previewDebounce = nullptr;

    QComboBox *m_collections = nullptr;
    QLineEdit *m_searchField = nullptr;
    QComboBox *m_sortCombo = nullptr;
    QComboBox *m_ratingFilter = nullptr;
    QComboBox *m_labelFilter = nullptr;
    QCheckBox *m_hideRejectedCheck = nullptr;
    QByteArray m_searchTextUtf8;  // kept alive for the duration of reloadGrid

    QFutureWatcher<RenderedImage> *m_watcher = nullptr;
    QString m_activePhotoId;
    qint64 m_changeSeq = -1;
    qint64 m_revision = 0;

    LatentEditState m_storedEdit{};
    /// The panel's live state, used for debounced previews and for before/after.
    LatentEditState m_overrideEdit{};
    /// True while the view shows an override rather than the stored edits.
    bool m_useOverride = false;
};

}  // namespace latent
