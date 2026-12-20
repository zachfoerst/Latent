// Main application window: catalog grid, detail view, adjustment panel and the
// diagnostics that prove what the pixels on screen actually came from.

#pragma once

#include <latent.h>

#include <QFutureWatcher>
#include <QMainWindow>
#include <QString>
#include <QStringList>

#include "DisplayProfile.h"
#include "LatentCore.h"

class QCheckBox;
class QComboBox;
class QDockWidget;
class QLabel;
class QLineEdit;
class QListView;
class QListWidget;
class QPlainTextEdit;
class QTimer;

namespace latent {

class EditPanel;
class MetadataPanel;
class PhotoListModel;
class PhotoView;

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(const QString &catalogPath, const QString &assetDir,
                        const DisplayProfileInfo &initialDisplay, QWidget *parent = nullptr);
    ~MainWindow() override;

protected:
    void keyPressEvent(QKeyEvent *event) override;
    void showEvent(QShowEvent *event) override;
    void resizeEvent(QResizeEvent *event) override;

private slots:
    void onImportFolder();
    void onNewSession();
    void onOpenSession();
    void onSessionFolderChanged();
    void onMoveToSelects();
    void onMoveToCapture();
    void onMoveToTrash();
    void onBatchRename();
    void onBackups();
    void onSync();
    void importFolder(bool allowDuplicates);
    void editCollection(bool create);
    void deleteCollection();
    void reviewFiles(bool duplicates);
    void loadCollections(qint64 selected);
    void onRefreshAvailability();
    void onRefreshDisplayProfile();
    void onDisplayProfileCheck();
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
    void onApplyPreset();
    void onSavePreset();
    void onImportPreset();
    void onApplyLut();
    void onClearLut();
    void onExportRecipe();
    void onBatchExport();
    void onCreateVirtualCopy();
    void onSaveSnapshot();
    void onRestoreSnapshot();
    void onCopyAdjustments();
    void onPasteAdjustments();
    void onCompareBeforeAfter();
    void onCompareReference();
    void onPreferences();
    void onCacheStats();
    void onClearCache();
    void onPreviewDebounce();
    void onRefinePreview();

    void onSaveMetadata(const QString &iptcJson);
    void onWriteXmpSidecar();
    void onReadXmpSidecar();
    void onAddKeyword(const QString &keyword);
    void onRemoveKeyword(const QString &keyword);

private:
    void buildUi();
    void buildActions();
    void reloadGrid();
    void updateSessionSidebar();
    bool reopenWithCore(Core &&core, const QString &catalogPath, const QString &assetPath);
    void renderSelected(bool previewQuality, bool useOverride);
    void startRender();
    void waitForRender();
    void closeRenderWorker();
    void loadStoredEdit();
    void loadMetadata();
    /// Push a state obtained from the catalog (load, undo, redo) into panel, view and render.
    void applyEditState(const LatentEditState &state);
    void refreshEditPosition();
    void setStatus(const QString &text);
    void refreshDisplayProfile(bool forceRerender);
    QString activeDisplaySummary() const;
    void showFatal(const QString &what, const QString &detail);
    void exportCurrent(int formatCode, const QString &filter, const QString &defaultSuffix);
    /// Mirror the catalog's background_concurrency preference onto QThreadPool.
    void applyThreadPoolFromPrefs();
    /// Viewer-proxy long edge: the fitted preview area, capped by the display, matching
    /// Capture One's preview size and Lightroom's Develop preview-area rule.
    int interactivePreviewMaxEdge() const;

    Core m_core;
    QString m_catalogPath;
    QString m_assetPath;
    DisplayProfileInfo m_displayInfo;
    DisplayProfileObserver m_displayObserver;
    QTimer *m_displayDebounce = nullptr;

    PhotoListModel *m_model = nullptr;
    QListWidget *m_folderList = nullptr;
    QListView *m_grid = nullptr;
    PhotoView *m_view = nullptr;
    int m_sessionFolder = LATENT_SESSION_CAPTURE;
    QPlainTextEdit *m_report = nullptr;
    QDockWidget *m_reportDock = nullptr;
    QDockWidget *m_editDock = nullptr;
    EditPanel *m_panel = nullptr;
    QDockWidget *m_metaDock = nullptr;
    MetadataPanel *m_metaPanel = nullptr;
    int m_exportMetadataPolicy = LATENT_META_ALL;
    int m_exportProfile = LATENT_EXPORT_PROFILE_SRGB;
    QLabel *m_statusLabel = nullptr;
    QLabel *m_zoomLabel = nullptr;
    QTimer *m_previewDebounce = nullptr;
    QTimer *m_refineTimer = nullptr;

    QComboBox *m_collections = nullptr;
    QLineEdit *m_searchField = nullptr;
    QComboBox *m_sortCombo = nullptr;
    QComboBox *m_ratingFilter = nullptr;
    QComboBox *m_labelFilter = nullptr;
    QCheckBox *m_hideRejectedCheck = nullptr;
    QByteArray m_searchTextUtf8;  // kept alive for the duration of reloadGrid

    QFutureWatcher<RenderedImage> *m_watcher = nullptr;
    /// Persistent worker handle so the decoded working-image cache survives across slider ticks.
    Core m_renderCore;
    QString m_renderCatalog;
    QString m_renderAssets;
    QByteArray m_renderIcc;
    QString m_viewPhotoId;
    quint64 m_renderGeneration = 0;
    quint64 m_startedGeneration = 0;
    bool m_renderInFlight = false;
    bool m_renderPending = false;
    bool m_pendingPreviewQuality = true;
    bool m_pendingUseOverride = false;
    bool m_lastAppliedPreview = false;
    int m_interactiveMaxEdge = 0;
    QString m_activePhotoId;
    qint64 m_changeSeq = -1;
    qint64 m_revision = 0;

    LatentEditState m_storedEdit{};
    /// The panel's live state, used for debounced previews and for before/after.
    LatentEditState m_overrideEdit{};
    /// True while the view shows an override rather than the stored edits.
    bool m_useOverride = false;
    QString m_copiedAdjustments;
    QString selectedPhotoId() const;
    QStringList selectedPhotoIds() const;
    void reloadAfterEdit();
};

}  // namespace latent
