// Main application window: a catalog grid, a detail view, and the diagnostics that prove
// what the pixels on screen actually came from.

#pragma once

#include <QFutureWatcher>
#include <QMainWindow>
#include <QString>

#include "LatentCore.h"

class QDockWidget;
class QLabel;
class QListView;
class QPlainTextEdit;

namespace latent {

class PhotoListModel;
class PhotoView;

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(const QString &catalogPath, const QString &assetDir,
                        const QByteArray &displayIcc, const QString &displayIccNote,
                        QWidget *parent = nullptr);
    ~MainWindow() override;

private slots:
    void onImportFolder();
    void onRefreshAvailability();
    void onShowDiagnostics();
    void onSelectionChanged();
    void onRenderFinished();
    void onZoomChanged(double zoom);

private:
    void buildUi();
    void buildActions();
    void reloadGrid();
    void renderSelected(bool previewQuality);
    void setStatus(const QString &text);
    void showFatal(const QString &what, const QString &detail);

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
    QLabel *m_statusLabel = nullptr;
    QLabel *m_zoomLabel = nullptr;

    QFutureWatcher<RenderedImage> *m_watcher = nullptr;
    /// Increments per request so a slow render cannot overwrite a newer one.
    int m_renderGeneration = 0;
    int m_activeGeneration = -1;
    QString m_activePhotoId;
};

}  // namespace latent
