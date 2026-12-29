#include "MainWindow.h"

#include "SyncDialog.h"

#include <QAbstractItemView>
#include <QActionGroup>
#include <QApplication>
#include <QCheckBox>
#include <QComboBox>
#include <QDateTime>
#include <QDialog>
#include <QDialogButtonBox>
#include <QDir>
#include <QDoubleSpinBox>
#include <QDockWidget>
#include <QElapsedTimer>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QGroupBox>
#include <QGuiApplication>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QItemSelectionModel>
#include <QKeyEvent>
#include <QKeySequence>
#include <QLabel>
#include <QLineEdit>
#include <QInputDialog>
#include <QListView>
#include <QListWidget>
#include <QListWidgetItem>
#include <QMenu>
#include <QMenuBar>
#include <QMessageBox>
#include <QPlainTextEdit>
#include <QPixmap>
#include <QPushButton>
#include <QResizeEvent>
#include <QScreen>
#include <QScrollArea>
#include <QShowEvent>
#include <QSignalBlocker>
#include <QSpinBox>
#include <QSplitter>
#include <QStatusBar>
#include <QTableWidget>
#include <QThreadPool>
#include <QTimer>
#include <QVBoxLayout>
#include <QWindow>
#include <QtConcurrent>

#include <algorithm>

#include "EditPanel.h"
#include "ImportDialogs.h"
#include "MetadataPanel.h"
#include "PhotoListModel.h"
#include "PhotoView.h"

namespace latent {

namespace {
// One display frame of coalescing. Capture One and Lightroom update the viewer at the
// screen refresh rate and keep only the latest slider value.
constexpr int kPreviewDebounceMs = 16;
constexpr int kRefineIdleMs = 350;
constexpr int kDisplayChangeDebounceMs = 50;
constexpr int kExportJpegQuality = 90;
}  // namespace

MainWindow::MainWindow(const QString &catalogPath, const QString &assetDir,
                       const DisplayProfileInfo &initialDisplay, QWidget *parent)
    : QMainWindow(parent),
      m_catalogPath(catalogPath),
      m_assetPath(assetDir),
      m_displayInfo(initialDisplay) {
    QString error;
    if (!Core::open(catalogPath, assetDir, m_displayInfo.iccBytes, &m_core, &error)) {
        showFatal(QStringLiteral("Could not open the Latent catalog"), error);
        return;
    }
    applyThreadPoolFromPrefs();

    buildUi();
    buildActions();
    m_displayDebounce = new QTimer(this);
    m_displayDebounce->setSingleShot(true);
    m_displayDebounce->setInterval(kDisplayChangeDebounceMs);
    connect(m_displayDebounce, &QTimer::timeout, this, &MainWindow::onDisplayProfileCheck);

    auto *syncTimer = new QTimer(this);
    connect(syncTimer, &QTimer::timeout, this, [this] {
        if (m_activePhotoId.isEmpty() || m_useOverride) return;
        const auto seq = m_core.editChangeSeq();
        if (seq < 0 || seq == m_changeSeq) return;
        LatentEditInfo info{};
        if (!m_core.editInfo(m_activePhotoId, &info, nullptr)) return;
        m_changeSeq = seq;
        if (info.revision != m_revision) {
            loadStoredEdit();
            renderSelected(true, false);
        }
    });
    syncTimer->start(750);
    reloadGrid();

    // Run an automatic consistent backup if enabled and due under the catalog's policy.
    bool autoCreated = false;
    BackupEntry autoBackup;
    QString autoErr;
    m_core.maybeAutoBackup(&autoCreated, &autoBackup, &autoErr);

    setWindowTitle(QStringLiteral("Latent — %1").arg(versionString()));
    QString startupStatus = QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                                .arg(m_catalogPath)
                                .arg(m_model->rowCount())
                                .arg(activeDisplaySummary());
    if (autoCreated) {
        startupStatus +=
            QStringLiteral(" · automatic backup saved (%1)").arg(autoBackup.backupId);
    }
    setStatus(startupStatus);
}

MainWindow::~MainWindow() {
    if (m_watcher != nullptr) {
        m_watcher->disconnect(this);
    }
    waitForRender();
    closeRenderWorker();
}

int MainWindow::interactivePreviewMaxEdge() const {
    int displayEdge = 1920;
    QScreen *screen = nullptr;
    if (windowHandle() != nullptr) {
        screen = windowHandle()->screen();
    }
    if (screen == nullptr) {
        screen = QGuiApplication::primaryScreen();
    }
    if (screen != nullptr) {
        const QSize pixels = screen->size() * screen->devicePixelRatio();
        displayEdge = qMax(pixels.width(), pixels.height());
    }

    int viewEdge = 0;
    if (m_view != nullptr) {
        viewEdge = qRound(qMax(m_view->width(), m_view->height()) * m_view->devicePixelRatioF());
    }
    // Lightroom gets faster as the Develop preview shrinks. Capture One sizes the proxy
    // to the display. Use the fitted viewer, with a little headroom so a small zoom does
    // not immediately fall back to the original, and never exceed the monitor.
    int edge = viewEdge > 0 ? qRound(viewEdge * 1.25) : displayEdge;
    edge = qMin(edge, displayEdge);
    edge = ((edge + 63) / 64) * 64;
    return qBound(960, edge, 3840);
}

void MainWindow::resizeEvent(QResizeEvent *event) {
    QMainWindow::resizeEvent(event);
    if (m_view == nullptr || m_activePhotoId.isEmpty() || m_useOverride) {
        return;
    }
    const int edge = interactivePreviewMaxEdge();
    if (edge == m_interactiveMaxEdge || !m_view->isFitted()) {
        return;
    }
    m_interactiveMaxEdge = edge;
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
}

void MainWindow::showEvent(QShowEvent *event) {
    QMainWindow::showEvent(event);
    // Only Cocoa window IDs are NSView pointers.
    if (QGuiApplication::platformName() != QStringLiteral("cocoa")) return;
    if (!m_displayObserver.isActive() && winId() != 0) {
        m_displayObserver = DisplayProfileObserver(winId(), [this]() {
            if (m_displayDebounce != nullptr) {
                m_displayDebounce->start();
            }
        });
        if (QWindow *win = windowHandle()) {
            connect(
                win, &QWindow::screenChanged, this,
                [this](QScreen *) {
                    if (m_displayDebounce != nullptr) {
                        m_displayDebounce->start();
                    }
                },
                Qt::UniqueConnection);
        }
        // Inspect the exact monitor the window landed on (may differ from mainScreen).
        refreshDisplayProfile(/*forceRerender=*/false);
    }
}

QString MainWindow::activeDisplaySummary() const {
    const QString profile = m_core.displayProfileLabel();
    if (m_displayInfo.screenName.isEmpty()) {
        return profile;
    }
    const QString gamut = m_displayInfo.isWideGamut ? QStringLiteral("wide gamut")
                                                    : QStringLiteral("standard gamut");
    return QStringLiteral("%1 (%2) · %3").arg(m_displayInfo.screenName, gamut, profile);
}

void MainWindow::onDisplayProfileCheck() { refreshDisplayProfile(/*forceRerender=*/false); }

void MainWindow::onRefreshDisplayProfile() { refreshDisplayProfile(/*forceRerender=*/true); }

void MainWindow::refreshDisplayProfile(bool forceRerender) {
    if (!m_core.isValid() || QGuiApplication::platformName() != QStringLiteral("cocoa") || winId() == 0) {
        return;
    }
    const DisplayProfileInfo next = macosDisplayProfileForWindow(winId());
    const bool iccChanged = (next.iccBytes != m_displayInfo.iccBytes);
    const bool screenChanged =
        (next.displayId != m_displayInfo.displayId) || (next.screenName != m_displayInfo.screenName);

    if (!iccChanged && !screenChanged && !forceRerender) {
        return;
    }

    if (iccChanged || forceRerender) {
        QString error;
        if (!m_core.setDisplayIcc(next.iccBytes, &error)) {
            setStatus(QStringLiteral("Could not apply display ICC for %1: %2")
                          .arg(next.screenName, error));
            return;
        }
    }

    m_displayInfo = next;
    if (iccChanged) {
        m_model->setSource({m_catalogPath, m_assetPath, m_displayInfo.iccBytes});
        m_grid->viewport()->update();
    }
    if ((iccChanged || forceRerender) && !m_activePhotoId.isEmpty()) {
        renderSelected(/*previewQuality=*/true, m_useOverride);
    }
    setStatus(QStringLiteral("Display profile updated: %1").arg(activeDisplaySummary()));
}

void MainWindow::keyPressEvent(QKeyEvent *event) {
    // Get the currently selected photo
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        QMainWindow::keyPressEvent(event);
        return;
    }
    
    const PhotoEntry *entry = m_model->entryAt(selected.first().row());
    if (!entry) {
        QMainWindow::keyPressEvent(event);
        return;
    }
    
    const QString &photoId = entry->id;
    QString error;
    bool handled = true;
    const bool shift = (event->modifiers() & Qt::ShiftModifier) != 0;

    // Do not turn application shortcuts (Cmd/Ctrl/Alt + digit) into ratings.
    if (event->modifiers() & (Qt::ControlModifier | Qt::AltModifier | Qt::MetaModifier)) {
        QMainWindow::keyPressEvent(event);
        return;
    }

    // Rating shortcuts: 0-5 for stars. Color labels: 6-9 for labels 1-4, Shift+0 for blue.
    if (event->key() == Qt::Key_0 && shift) {
        constexpr int blue = 5;
        if (!m_core.setColorLabel(photoId, blue, &error)) {
            setStatus(QStringLiteral("Failed to set label: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    else if (!shift && event->key() >= Qt::Key_0 && event->key() <= Qt::Key_5) {
        int rating = event->key() - Qt::Key_0;
        if (!m_core.setRating(photoId, rating, &error)) {
            setStatus(QStringLiteral("Failed to set rating: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    else if (event->key() >= Qt::Key_6 && event->key() <= Qt::Key_9) {
        int label = event->key() - Qt::Key_6 + 1;  // 6->1, 7->2, 8->3, 9->4
        if (!m_core.setColorLabel(photoId, label, &error)) {
            setStatus(QStringLiteral("Failed to set label: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    // Pick/reject shortcuts
    else if (event->key() == Qt::Key_P) {
        // Toggle pick flag
        int newFlag = (entry->pickFlag == 1) ? 0 : 1;
        if (!m_core.setPickFlag(photoId, newFlag, &error)) {
            setStatus(QStringLiteral("Failed to set pick flag: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    else if (event->key() == Qt::Key_X) {
        // Toggle reject flag
        int newFlag = (entry->pickFlag == -1) ? 0 : -1;
        if (!m_core.setPickFlag(photoId, newFlag, &error)) {
            setStatus(QStringLiteral("Failed to set reject flag: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    else if (event->key() == Qt::Key_U) {
        // Unflag (clear pick/reject)
        if (!m_core.setPickFlag(photoId, 0, &error)) {
            setStatus(QStringLiteral("Failed to clear flag: %1").arg(error));
        } else {
            reloadGrid();
        }
    }
    else {
        handled = false;
    }
    
    if (!handled) {
        QMainWindow::keyPressEvent(event);
    }
}

void MainWindow::buildUi() {
    auto *central = new QWidget(this);
    auto *mainLayout = new QVBoxLayout(central);
    mainLayout->setContentsMargins(0, 0, 0, 0);
    mainLayout->setSpacing(0);

    // Filter bar
    auto *filterBar = new QWidget(central);
    filterBar->setStyleSheet(QStringLiteral("background: #2a2c30; border-bottom: 1px solid #3a3c40;"));
    auto *filterLayout = new QHBoxLayout(filterBar);
    filterLayout->setContentsMargins(8, 4, 8, 4);
    filterLayout->setSpacing(8);

    m_searchField = new QLineEdit(filterBar);
    m_searchField->setPlaceholderText(QStringLiteral("Search filename, camera, keywords, IPTC…"));
    m_searchField->setClearButtonEnabled(true);
    m_searchField->setMaximumWidth(250);
    filterLayout->addWidget(m_searchField);

    filterLayout->addSpacing(12);
    filterLayout->addWidget(new QLabel(QStringLiteral("Sort:"), filterBar));
    m_sortCombo = new QComboBox(filterBar);
    m_sortCombo->addItem(QStringLiteral("Capture date ↓"), LATENT_SORT_CAPTURE_DESC);
    m_sortCombo->addItem(QStringLiteral("Capture date ↑"), LATENT_SORT_CAPTURE_ASC);
    m_sortCombo->addItem(QStringLiteral("File name"), LATENT_SORT_FILE_NAME);
    m_sortCombo->addItem(QStringLiteral("Import order"), LATENT_SORT_IMPORT_ORDER);
    m_sortCombo->addItem(QStringLiteral("Camera"), LATENT_SORT_CAMERA);
    m_sortCombo->addItem(QStringLiteral("Rating ↓"), LATENT_SORT_RATING_DESC);
    m_sortCombo->addItem(QStringLiteral("Rating ↑"), LATENT_SORT_RATING_ASC);
    m_sortCombo->addItem(QStringLiteral("Label"), LATENT_SORT_COLOR_LABEL);
    filterLayout->addWidget(m_sortCombo);

    filterLayout->addSpacing(12);
    filterLayout->addWidget(new QLabel(QStringLiteral("Rating ≥"), filterBar));
    m_ratingFilter = new QComboBox(filterBar);
    m_ratingFilter->addItem(QStringLiteral("Any"), 0);
    m_ratingFilter->addItem(QStringLiteral("1 ★"), 1);
    m_ratingFilter->addItem(QStringLiteral("2 ★"), 2);
    m_ratingFilter->addItem(QStringLiteral("3 ★"), 3);
    m_ratingFilter->addItem(QStringLiteral("4 ★"), 4);
    m_ratingFilter->addItem(QStringLiteral("5 ★"), 5);
    filterLayout->addWidget(m_ratingFilter);

    filterLayout->addSpacing(12);
    filterLayout->addWidget(new QLabel(QStringLiteral("Label:"), filterBar));
    m_labelFilter = new QComboBox(filterBar);
    m_labelFilter->addItem(QStringLiteral("Any"), 0);
    m_labelFilter->addItem(QStringLiteral("None"), -1);
    m_labelFilter->addItem(QStringLiteral("Red"), 1);
    m_labelFilter->addItem(QStringLiteral("Orange"), 2);
    m_labelFilter->addItem(QStringLiteral("Yellow"), 3);
    m_labelFilter->addItem(QStringLiteral("Green"), 4);
    m_labelFilter->addItem(QStringLiteral("Blue"), 5);
    filterLayout->addWidget(m_labelFilter);

    filterLayout->addSpacing(12);
    m_hideRejectedCheck = new QCheckBox(QStringLiteral("Hide rejected"), filterBar);
    filterLayout->addWidget(m_hideRejectedCheck);

    filterLayout->addStretch();

    auto *collectionBar = new QHBoxLayout;
    collectionBar->setContentsMargins(8, 4, 8, 4);
    collectionBar->addWidget(new QLabel(tr("Smart collections")));
    m_collections = new QComboBox;
    m_collections->setObjectName("collections");
    m_collections->setMinimumWidth(200);
    collectionBar->addWidget(m_collections);
    auto *add = new QPushButton(tr("New…"));
    auto *edit = new QPushButton(tr("Edit…"));
    auto *remove = new QPushButton(tr("Delete…"));
    add->setObjectName("createCollection");
    edit->setObjectName("editCollection");
    remove->setObjectName("deleteCollection");
    collectionBar->addWidget(add);
    collectionBar->addWidget(edit);
    collectionBar->addWidget(remove);
    collectionBar->addStretch();
    mainLayout->addLayout(collectionBar);
    mainLayout->addWidget(filterBar);
    edit->setEnabled(false);
    remove->setEnabled(false);
    loadCollections(0);
    connect(m_collections, &QComboBox::currentIndexChanged, this, [this, filterBar, edit, remove] {
        const bool saved = m_collections->currentData().toLongLong() > 0;
        filterBar->setVisible(!saved);
        edit->setEnabled(saved);
        remove->setEnabled(saved);
        reloadGrid();
    });
    connect(add, &QPushButton::clicked, this, [this] { editCollection(true); });
    connect(edit, &QPushButton::clicked, this, [this] { editCollection(false); });
    connect(remove, &QPushButton::clicked, this, &MainWindow::deleteCollection);

    auto *splitter = new QSplitter(Qt::Horizontal, central);

    m_folderList = new QListWidget(splitter);
    m_folderList->setMaximumWidth(160);
    m_folderList->setMinimumWidth(120);
    m_folderList->addItem(QStringLiteral("Capture"));
    m_folderList->item(0)->setData(Qt::UserRole, LATENT_SESSION_CAPTURE);
    m_folderList->addItem(QStringLiteral("Selects"));
    m_folderList->item(1)->setData(Qt::UserRole, LATENT_SESSION_SELECTS);
    m_folderList->addItem(QStringLiteral("Output"));
    m_folderList->item(2)->setData(Qt::UserRole, LATENT_SESSION_OUTPUT);
    m_folderList->addItem(QStringLiteral("Trash"));
    m_folderList->item(3)->setData(Qt::UserRole, LATENT_SESSION_TRASH);
    m_folderList->setCurrentRow(0);
    m_folderList->setVisible(false);
    splitter->addWidget(m_folderList);

    m_model = new PhotoListModel(this);
    m_model->setSource({m_catalogPath, m_assetPath, m_displayInfo.iccBytes});
    m_grid = new QListView(splitter);
    m_grid->setObjectName("photoGrid");
    m_grid->setModel(m_model);
    m_grid->setViewMode(QListView::IconMode);
    m_grid->setResizeMode(QListView::Adjust);
    m_grid->setIconSize(QSize(160, 160));
    m_grid->setGridSize(QSize(196, 224));
    m_grid->setUniformItemSizes(true);
    m_grid->setSelectionBehavior(QAbstractItemView::SelectItems);
    m_grid->setSelectionMode(QAbstractItemView::ExtendedSelection);
    m_grid->setWordWrap(true);
    m_grid->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
    splitter->addWidget(m_grid);

    m_view = new PhotoView(splitter);
    splitter->addWidget(m_view);
    splitter->setStretchFactor(0, 0);
    splitter->setStretchFactor(1, 0);
    splitter->setStretchFactor(2, 1);
    splitter->setSizes({140, 320, 900});

    mainLayout->addWidget(splitter, 1);
    setCentralWidget(central);

    m_report = new QPlainTextEdit(this);
    m_report->setReadOnly(true);
    m_report->setLineWrapMode(QPlainTextEdit::NoWrap);
    m_report->setPlaceholderText(
        QStringLiteral("Select a photo to decode it. The full render report — decoder "
                       "settings, working space, exposure normalisation, clipping counts, "
                       "colour-managed output profile and per-stage timings — appears here."));
    auto *dock = new QDockWidget(QStringLiteral("Render report"), this);
    dock->setWidget(m_report);
    dock->setAllowedAreas(Qt::BottomDockWidgetArea | Qt::RightDockWidgetArea);
    addDockWidget(Qt::BottomDockWidgetArea, dock);
    m_reportDock = dock;

    m_panel = new EditPanel(this);
    m_panel->setMinimumWidth(280);
    m_panel->setPhotoLoaded(false);
    auto *editDock = new QDockWidget(QStringLiteral("Adjustments"), this);
    editDock->setWidget(m_panel);
    editDock->setAllowedAreas(Qt::LeftDockWidgetArea | Qt::RightDockWidgetArea);
    addDockWidget(Qt::RightDockWidgetArea, editDock);
    m_editDock = editDock;

    m_metaPanel = new MetadataPanel(this);
    m_metaPanel->setMinimumWidth(280);
    auto *metaDock = new QDockWidget(QStringLiteral("Metadata"), this);
    metaDock->setWidget(m_metaPanel);
    metaDock->setAllowedAreas(Qt::LeftDockWidgetArea | Qt::RightDockWidgetArea);
    addDockWidget(Qt::RightDockWidgetArea, metaDock);
    tabifyDockWidget(editDock, metaDock);
    editDock->raise();
    m_metaDock = metaDock;

    m_previewDebounce = new QTimer(this);
    m_previewDebounce->setSingleShot(true);
    m_previewDebounce->setInterval(kPreviewDebounceMs);
    connect(m_previewDebounce, &QTimer::timeout, this, &MainWindow::onPreviewDebounce);

    m_refineTimer = new QTimer(this);
    m_refineTimer->setSingleShot(true);
    m_refineTimer->setInterval(kRefineIdleMs);
    connect(m_refineTimer, &QTimer::timeout, this, &MainWindow::onRefinePreview);

    m_statusLabel = new QLabel(this);
    m_zoomLabel = new QLabel(QStringLiteral("—"), this);
    statusBar()->addWidget(m_statusLabel, 1);
    statusBar()->addPermanentWidget(m_zoomLabel);

    m_watcher = new QFutureWatcher<RenderedImage>(this);
    connect(m_watcher, &QFutureWatcher<RenderedImage>::finished, this,
            &MainWindow::onRenderFinished);
    connect(m_grid->selectionModel(), &QItemSelectionModel::selectionChanged, this,
            [this](const QItemSelection &, const QItemSelection &) { onSelectionChanged(); });
    connect(m_view, &PhotoView::zoomChanged, this, &MainWindow::onZoomChanged);
    connect(m_view, &PhotoView::cropCommitted, this, &MainWindow::onCropCommitted);

    connect(m_panel, &EditPanel::stateChanged, this, &MainWindow::onEditStateChanged);
    connect(m_panel, &EditPanel::resetRequested, this, &MainWindow::onResetEdit);
    connect(m_panel, &EditPanel::undoRequested, this, &MainWindow::onUndo);
    connect(m_panel, &EditPanel::redoRequested, this, &MainWindow::onRedo);
    connect(m_panel, &EditPanel::beforePressed, this, &MainWindow::onBeforePressed);
    connect(m_panel, &EditPanel::beforeReleased, this, &MainWindow::onBeforeReleased);
    connect(m_panel, &EditPanel::cropModeToggled, this, &MainWindow::onCropModeToggled);
    connect(m_panel, &EditPanel::cropCleared, this, [this] {
        m_view->setCropMode(false);
        m_panel->setCropModeChecked(false);
    });

    connect(m_metaPanel, &MetadataPanel::saveRequested, this, &MainWindow::onSaveMetadata);
    connect(m_metaPanel, &MetadataPanel::writeXmpRequested, this, &MainWindow::onWriteXmpSidecar);
    connect(m_metaPanel, &MetadataPanel::readXmpRequested, this, &MainWindow::onReadXmpSidecar);
    connect(m_metaPanel, &MetadataPanel::keywordAddRequested, this, &MainWindow::onAddKeyword);
    connect(m_metaPanel, &MetadataPanel::keywordRemoveRequested, this,
            &MainWindow::onRemoveKeyword);

    // Filter bar signals
    connect(m_sortCombo, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_ratingFilter, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_labelFilter, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_hideRejectedCheck, &QCheckBox::toggled, this, &MainWindow::reloadGrid);
    connect(m_searchField, &QLineEdit::textChanged, this, &MainWindow::reloadGrid);
    connect(m_folderList, &QListWidget::currentRowChanged, this, &MainWindow::onSessionFolderChanged);

    updateSessionSidebar();
}

void MainWindow::buildActions() {
    QMenu *file = menuBar()->addMenu(QStringLiteral("&File"));
    file->addAction(QStringLiteral("&Import Photos…"), this, &MainWindow::onImportFolder)
        ->setShortcut(QKeySequence::Open);
    file->addAction(QStringLiteral("&New Session…"), this, &MainWindow::onNewSession);
    file->addAction(QStringLiteral("Open &Session…"), this, &MainWindow::onOpenSession);
    file->addAction(QStringLiteral("&Batch Rename Selected…"), this, &MainWindow::onBatchRename)
        ->setShortcut(QKeySequence(QStringLiteral("Ctrl+Shift+R")));
    file->addAction(QStringLiteral("Catalog &Backups && Restore…"), this, &MainWindow::onBackups);
    file->addAction(QStringLiteral("Phone &Sync…"), this, &MainWindow::onSync);
    file->addAction(QStringLiteral("&Refresh Availability"), this,
                    &MainWindow::onRefreshAvailability);
    file->addSeparator();
    file->addAction(QStringLiteral("&Quit"), qApp, &QApplication::quit)->setShortcut(
        QKeySequence::Quit);

    QMenu *library = menuBar()->addMenu(tr("&Library"));
    if (!m_core.isSession()) library->addAction(tr("Import Folder Including Duplicates…"), this, [this] { importFolder(true); });
    library->addAction(tr("Review Duplicates…"), this, [this] { reviewFiles(true); });
    library->addAction(tr("Relink Missing Files…"), this, [this] { reviewFiles(false); });

    QMenu *edit = menuBar()->addMenu(QStringLiteral("&Edit"));
    edit->addAction(QStringLiteral("Move to &Selects"), this, &MainWindow::onMoveToSelects)
        ->setShortcut(QKeySequence(Qt::Key_S));
    edit->addAction(QStringLiteral("Move to &Capture"), this, &MainWindow::onMoveToCapture)
        ->setShortcut(QKeySequence(Qt::Key_C));
    edit->addAction(QStringLiteral("Move to &Trash"), this, &MainWindow::onMoveToTrash)
        ->setShortcut(QKeySequence(Qt::Key_Delete));
    edit->addSeparator();
    edit->addAction(QStringLiteral("&Undo"), this, &MainWindow::onUndo)
        ->setShortcut(QKeySequence::Undo);
    edit->addAction(QStringLiteral("&Redo"), this, &MainWindow::onRedo)
        ->setShortcut(QKeySequence::Redo);
    edit->addSeparator();
    edit->addAction(QStringLiteral("Select &All"), m_grid, &QAbstractItemView::selectAll)
        ->setShortcut(QKeySequence::SelectAll);
    edit->addSeparator();
    edit->addAction(QStringLiteral("Re&set Adjustments"), this, &MainWindow::onResetEdit);
    edit->addSeparator();
    edit->addAction(QStringLiteral("&Copy Adjustments"), this, &MainWindow::onCopyAdjustments)
        ->setShortcut(QKeySequence(QStringLiteral("Ctrl+Shift+C")));
    edit->addAction(QStringLiteral("&Paste Adjustments"), this, &MainWindow::onPasteAdjustments)
        ->setShortcut(QKeySequence(QStringLiteral("Ctrl+Shift+V")));
    edit->addAction(QStringLiteral("Create &Virtual Copy"), this, &MainWindow::onCreateVirtualCopy)
        ->setShortcut(QKeySequence(QStringLiteral("Ctrl+'")));
    edit->addAction(QStringLiteral("Save &Snapshot…"), this, &MainWindow::onSaveSnapshot);
    edit->addAction(QStringLiteral("&Restore Snapshot…"), this, &MainWindow::onRestoreSnapshot);

    QMenu *develop = menuBar()->addMenu(QStringLiteral("&Develop"));
    develop->addAction(QStringLiteral("&Apply Preset…"), this, &MainWindow::onApplyPreset);
    develop->addAction(QStringLiteral("&Save Preset from Photo…"), this, &MainWindow::onSavePreset);
    develop->addAction(QStringLiteral("&Import Preset…"), this, &MainWindow::onImportPreset);
    develop->addSeparator();
    develop->addAction(QStringLiteral("Apply &LUT…"), this, &MainWindow::onApplyLut);
    develop->addAction(QStringLiteral("&Clear LUT"), this, &MainWindow::onClearLut);
    develop->addSeparator();
    develop->addAction(QStringLiteral("Compare &Before/After…"), this, &MainWindow::onCompareBeforeAfter);
    develop->addAction(QStringLiteral("Compare to &Reference PNG…"), this, &MainWindow::onCompareReference);

    QMenu *exportMenu = menuBar()->addMenu(QStringLiteral("E&xport"));
    exportMenu->addAction(QStringLiteral("Full-resolution &JPEG…"), this, &MainWindow::onExportJpeg);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF &8-bit…"), this,
                          &MainWindow::onExportTiff8);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF 1&6-bit…"), this,
                          &MainWindow::onExportTiff16);
    exportMenu->addSeparator();
    exportMenu->addAction(QStringLiteral("Export with &Recipe…"), this, &MainWindow::onExportRecipe);
    exportMenu->addAction(QStringLiteral("&Batch Export Selected…"), this, &MainWindow::onBatchExport);
    exportMenu->addSeparator();
    QMenu *profileMenu = exportMenu->addMenu(QStringLiteral("Output &Profile"));
    auto *profileGroup = new QActionGroup(this);
    profileGroup->setExclusive(true);
    const struct {
        const char *label;
        int code;
    } kProfiles[] = {
        {"sRGB (default)", LATENT_EXPORT_PROFILE_SRGB},
        {"Display P3", LATENT_EXPORT_PROFILE_DISPLAY_P3},
        {"Adobe RGB (1998)", LATENT_EXPORT_PROFILE_ADOBE_RGB},
        {"ProPhoto RGB", LATENT_EXPORT_PROFILE_PROPHOTO},
    };
    for (const auto &p : kProfiles) {
        QAction *act = profileMenu->addAction(QString::fromUtf8(p.label));
        act->setCheckable(true);
        act->setChecked(p.code == m_exportProfile);
        profileGroup->addAction(act);
        connect(act, &QAction::triggered, this, [this, code = p.code] {
            m_exportProfile = code;
        });
    }
    QMenu *metaPolicyMenu = exportMenu->addMenu(QStringLiteral("&Metadata Policy"));
    auto *metaGroup = new QActionGroup(this);
    metaGroup->setExclusive(true);
    const struct {
        const char *label;
        int code;
    } kPolicies[] = {
        {"Preserve All Metadata (default)", LATENT_META_ALL},
        {"Preserve All Except Location / GPS", LATENT_META_NO_LOCATION},
        {"Copyright & Creator Only", LATENT_META_COPYRIGHT_ONLY},
        {"Strip All Metadata (opt-out)", LATENT_META_STRIP_ALL},
    };
    for (const auto &p : kPolicies) {
        QAction *act = metaPolicyMenu->addAction(QString::fromUtf8(p.label));
        act->setCheckable(true);
        act->setChecked(p.code == m_exportMetadataPolicy);
        metaGroup->addAction(act);
        connect(act, &QAction::triggered, this, [this, code = p.code] {
            m_exportMetadataPolicy = code;
        });
    }

    QMenu *view = menuBar()->addMenu(QStringLiteral("&View"));
    view->addAction(QStringLiteral("&Fit"), m_view, &PhotoView::zoomToFit)
        ->setShortcut(QKeySequence(QStringLiteral("F")));
    view->addAction(QStringLiteral("&100%"), m_view, &PhotoView::zoomActual)
        ->setShortcut(QKeySequence(QStringLiteral("Ctrl+1")));
    view->addAction(QStringLiteral("Zoom &In"), m_view, [this] { m_view->zoomBy(1.25); })
        ->setShortcut(QKeySequence::ZoomIn);
    view->addAction(QStringLiteral("Zoom &Out"), m_view, [this] { m_view->zoomBy(1.0 / 1.25); })
        ->setShortcut(QKeySequence::ZoomOut);
    view->addSeparator();
    QAction *reportAction = m_reportDock->toggleViewAction();
    reportAction->setText(QStringLiteral("&Render Report Panel"));
    view->addAction(reportAction);
    QAction *editAction = m_editDock->toggleViewAction();
    editAction->setText(QStringLiteral("&Adjustments Panel"));
    view->addAction(editAction);
    QAction *metaAction = m_metaDock->toggleViewAction();
    metaAction->setText(QStringLiteral("&Metadata Panel"));
    view->addAction(metaAction);
    view->addSeparator();
    view->addAction(QStringLiteral("Refresh &Display Profile"), this,
                    &MainWindow::onRefreshDisplayProfile);

    QMenu *settings = menuBar()->addMenu(QStringLiteral("&Settings"));
    settings->addAction(QStringLiteral("&Preferences…"), this, &MainWindow::onPreferences);
    settings->addAction(QStringLiteral("&Cache Statistics…"), this, &MainWindow::onCacheStats);
    settings->addAction(QStringLiteral("Cl&ear Preview Cache…"), this, &MainWindow::onClearCache);

    QMenu *help = menuBar()->addMenu(QStringLiteral("&Help"));
    help->addAction(QStringLiteral("&Diagnostics…"), this, &MainWindow::onShowDiagnostics);
    help->addAction(QStringLiteral("&About Latent"), this, [this] {
        QMessageBox::about(
            this, QStringLiteral("About Latent"),
            QStringLiteral(
                "<p><b>Latent</b> — phase 2: non-destructive editing on the phase 1 "
                "(Foundation) milestone.</p>"
                "<p>%1</p>"
                "<p>Adjustments are stored as parameters in the catalog and re-applied to "
                "the original at render time; the original file is never rewritten. "
                "No account, no cloud and no telemetry; LAN sync is opt-in and local. "
                "Originals are opened read-only and are never modified, moved or renamed.</p>"
                "<p>Display profile: %2<br/>%3</p>")
                .arg(m_core.diagnostics().toHtmlEscaped().replace('\n', "<br/>"),
                     activeDisplaySummary().toHtmlEscaped(),
                     m_displayInfo.sourceNote.toHtmlEscaped()));
    });
}

void MainWindow::updateSessionSidebar() {
    const bool session = m_core.isSession();
    if (m_folderList) {
        m_folderList->setVisible(session);
    }
}

void MainWindow::reloadGrid() {
    // Reloading the model resets QItemSelectionModel, so remember which photo was selected
    // and put it back. Without this, rating/label/pick shortcuts (which reload to refresh
    // the tile) would jump the active photo back to the first item in the catalog.
    QString keepPhotoId;
    const QModelIndexList before = m_grid->selectionModel()->selectedIndexes();
    if (!before.isEmpty()) {
        keepPhotoId = before.first().data(PhotoIdRole).toString();
    }

    int sort = m_sortCombo ? m_sortCombo->currentData().toInt() : LATENT_SORT_FILE_NAME;
    if (m_core.isSession() && !m_collections->currentData().toLongLong()) {
        m_model->reloadSessionFolder(&m_core, m_sessionFolder, sort);
    } else {
        LatentPhotoFilter filter{};
        if (m_ratingFilter && m_ratingFilter->currentData().toInt() > 0) {
            filter.has_min_rating = 1;
            filter.min_rating = m_ratingFilter->currentData().toInt();
        }
        if (m_labelFilter) {
            int labelData = m_labelFilter->currentData().toInt();
            if (labelData == -1) {
                filter.has_color_label = 1;
                filter.color_label = 0;
            } else if (labelData > 0) {
                filter.has_color_label = 1;
                filter.color_label = labelData;
            }
        }
        if (m_hideRejectedCheck && m_hideRejectedCheck->isChecked()) {
            filter.exclude_rejected = 1;
        }
        if (m_searchField) {
            QString searchText = m_searchField->text().trimmed();
            if (!searchText.isEmpty()) {
                m_searchTextUtf8 = searchText.toUtf8();
                filter.search_text = m_searchTextUtf8.constData();
            } else {
                m_searchTextUtf8.clear();
                filter.search_text = nullptr;
            }
        }
        m_model->reload(&m_core, sort, filter, m_collections->currentData().toLongLong());
    }
    const int count = m_model->rowCount();
    if (m_core.isSession()) {
        setStatus(QStringLiteral("Session: %1 · %2 · %3 photo(s) · display: %4")
                      .arg(m_core.sessionName(),
                           m_folderList && m_folderList->currentItem()
                               ? m_folderList->currentItem()->text()
                               : QStringLiteral("Capture"),
                           QString::number(count), activeDisplaySummary()));
    } else {
        setStatus(QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                      .arg(m_catalogPath)
                      .arg(count)
                      .arg(activeDisplaySummary()));
    }

    if (count == 0) {
        m_activePhotoId.clear();
        m_previewDebounce->stop();
        m_view->showMessage(tr("No photos to show. Check the active collection or filters, "
                               "or use File → Import Folder… to add RAW files."));
        m_report->setPlainText(
            QStringLiteral("Nothing selected.\n\n%1").arg(m_core.diagnostics()));
        m_panel->setPhotoLoaded(false);
        return;
    }

    QModelIndex restore;
    if (!keepPhotoId.isEmpty()) {
        for (int row = 0; row < count; ++row) {
            const QModelIndex index = m_model->index(row, 0);
            if (index.data(PhotoIdRole).toString() == keepPhotoId) {
                restore = index;
                break;
            }
        }
    }
    if (restore.isValid()) {
        // Same photo still present: restore the selection without asking the panel/view to
        // reload and render it again. The already-running render is still the right one.
        const QSignalBlocker blocker(m_grid->selectionModel());
        m_grid->setCurrentIndex(restore);
        m_grid->selectionModel()->select(restore, QItemSelectionModel::ClearAndSelect);
        m_grid->scrollTo(restore);
        return;
    }

    // Open on something rather than an empty pane: the point of this milestone is that
    // selecting a photo produces a real decode, so make the first one visible on launch.
    if (!m_grid->selectionModel()->hasSelection()) {
        const QModelIndex first = m_model->index(0, 0);
        m_grid->setCurrentIndex(first);
        m_grid->scrollTo(first);
    }
}

void MainWindow::setStatus(const QString &text) {
    if (m_statusLabel != nullptr) {
        m_statusLabel->setText(text);
    }
}

bool MainWindow::reopenWithCore(Core &&core, const QString &catalogPath, const QString &assetPath) {
    waitForRender();
    closeRenderWorker();
    m_core = std::move(core);
    m_catalogPath = catalogPath;
    m_assetPath = assetPath;
    m_model->setSource({m_catalogPath, m_assetPath, m_displayInfo.iccBytes});
    m_sessionFolder = LATENT_SESSION_CAPTURE;
    if (m_folderList) {
        m_folderList->setCurrentRow(0);
    }
    applyThreadPoolFromPrefs();
    updateSessionSidebar();
    reloadGrid();
    return true;
}

void MainWindow::onNewSession() {
    bool ok = false;
    const QString name = QInputDialog::getText(
        this, QStringLiteral("New Session"),
        QStringLiteral("Session name:"), QLineEdit::Normal, QString(), &ok);
    if (!ok || name.trimmed().isEmpty()) {
        return;
    }
    QString path;
    QString error;
    if (!Core::createSession(name.trimmed(), &path, &error)) {
        QMessageBox::warning(this, QStringLiteral("Could not create session"), error);
        return;
    }
    Core core;
    if (!Core::openSession(path, m_displayInfo.iccBytes, &core, &error)) {
        QMessageBox::warning(this, QStringLiteral("Could not open session"), error);
        return;
    }
    reopenWithCore(std::move(core), path + QStringLiteral("/session.latent"),
                   path + QStringLiteral("/session.previews"));
    setWindowTitle(QStringLiteral("Latent — Session: %1").arg(m_core.sessionName()));
}

void MainWindow::onOpenSession() {
    const QString dir = QFileDialog::getExistingDirectory(
        this, QStringLiteral("Open Session"), defaultSessionsRoot());
    if (dir.isEmpty()) {
        return;
    }
    Core core;
    QString error;
    if (!Core::openSession(dir, m_displayInfo.iccBytes, &core, &error)) {
        QMessageBox::warning(this, QStringLiteral("Could not open session"), error);
        return;
    }
    reopenWithCore(std::move(core), dir + QStringLiteral("/session.latent"),
                   dir + QStringLiteral("/session.previews"));
    setWindowTitle(QStringLiteral("Latent — Session: %1").arg(m_core.sessionName()));
}

void MainWindow::onSessionFolderChanged() {
    if (!m_folderList || !m_folderList->currentItem()) {
        return;
    }
    m_sessionFolder = m_folderList->currentItem()->data(Qt::UserRole).toInt();
    reloadGrid();
}

void MainWindow::onMoveToSelects() {
    if (!m_core.isSession()) {
        return;
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    const PhotoEntry *entry = m_model->entryAt(selected.first().row());
    if (!entry) {
        return;
    }
    QString error;
    if (!m_core.moveToFolder(entry->id, LATENT_SESSION_SELECTS, &error)) {
        QMessageBox::warning(this, QStringLiteral("Move failed"), error);
        return;
    }
    reloadGrid();
}

void MainWindow::onMoveToCapture() {
    if (!m_core.isSession()) {
        return;
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    const PhotoEntry *entry = m_model->entryAt(selected.first().row());
    if (!entry) {
        return;
    }
    QString error;
    if (!m_core.moveToFolder(entry->id, LATENT_SESSION_CAPTURE, &error)) {
        QMessageBox::warning(this, QStringLiteral("Move failed"), error);
        return;
    }
    reloadGrid();
}

void MainWindow::onMoveToTrash() {
    if (!m_core.isSession()) {
        return;
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    const PhotoEntry *entry = m_model->entryAt(selected.first().row());
    if (!entry) {
        return;
    }
    QString error;
    if (!m_core.moveToFolder(entry->id, LATENT_SESSION_TRASH, &error)) {
        QMessageBox::warning(this, QStringLiteral("Move failed"), error);
        return;
    }
    reloadGrid();
}

void MainWindow::onImportFolder() {
    importFolder(false);
}

void MainWindow::importFolder(bool allowDuplicates) {
    if (!m_core.isValid()) {
        return;
    }
    ImportConfig cfg;
    QString dir;
    if (allowDuplicates) {
        dir = QFileDialog::getExistingDirectory(this, tr("Import distinct paths including identical copies"));
        cfg.allowDuplicates = true;
    } else {
        ImportDialog dialog(&m_core, QString(), this);
        if (dialog.exec() != QDialog::Accepted) return;
        dir = dialog.sourceDir();
        cfg = dialog.config();
    }
    if (dir.isEmpty()) {
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    ImportResult result;
    QString error;
    const bool ok = m_core.isSession()
                        ? m_core.importIntoCapture(dir, cfg.verifyDecode, &result, &error)
                        : m_core.importFolder(dir, cfg, &result, &error);
    QApplication::restoreOverrideCursor();

    if (!ok) {
        QMessageBox::warning(this, QStringLiteral("Import failed"), error);
        return;
    }
    if (m_core.isSession()) {
        m_sessionFolder = LATENT_SESSION_CAPTURE;
        if (m_folderList) {
            m_folderList->setCurrentRow(0);
        }
    }
    reloadGrid();

    QString detail = result.summary;
    if (!result.problems.isEmpty()) {
        detail += QStringLiteral("\n\nProblems reported:");
        for (int i = 0; i < result.problems.size(); ++i) {
            const char *kind = "rejected";
            if (result.problemKinds.at(i) == LATENT_FAILURE_UNDECODABLE) {
                kind = "catalogued but undecodable";
            } else if (result.problemKinds.at(i) == LATENT_FAILURE_PREVIEW) {
                kind = "preview unusable";
            } else if (result.problemKinds.at(i) == LATENT_FAILURE_COLLISION) {
                kind = "collision (skipped)";
            }
            detail += QStringLiteral("\n  [%1] %2\n      %3")
                          .arg(QString::fromLatin1(kind), result.problems.at(i).first,
                               result.problems.at(i).second);
        }
    }
    if (m_core.isSession()) {
        detail += QStringLiteral(
            "\n\nFiles were copied into Capture/. Sources outside the session were left "
            "untouched.");
    } else {
        switch (cfg.mode) {
            case LATENT_IMPORT_ADD_IN_PLACE:
                detail += QStringLiteral(
                    "\n\nOriginals were opened read-only. Nothing was moved, renamed or "
                    "rewritten.");
                break;
            case LATENT_IMPORT_COPY:
            case LATENT_IMPORT_MANAGED:
                detail += QStringLiteral(
                    "\n\nCopied files were verified with BLAKE3 checksums. Source originals were "
                    "left untouched.");
                break;
            case LATENT_IMPORT_MOVE:
                detail += QStringLiteral(
                    "\n\nMoved %1 verified original(s) after BLAKE3 checksum verification and "
                    "catalog commit.")
                              .arg(result.sourcesDeleted);
                break;
        }
    }

    QMessageBox box(QMessageBox::Information, QStringLiteral("Import complete"), detail,
                    QMessageBox::Ok, this);
    box.setTextInteractionFlags(Qt::TextSelectableByMouse);
    box.exec();
}

void MainWindow::onBatchRename() {
    if (!m_core.isValid()) {
        return;
    }
    QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        QMessageBox::information(
            this, QStringLiteral("Batch Rename"),
            QStringLiteral("Select one or more photos in the grid first (use Cmd+A to select "
                           "all visible photos)."));
        return;
    }
    std::sort(selected.begin(), selected.end(),
              [](const QModelIndex &a, const QModelIndex &b) { return a.row() < b.row(); });
    QStringList ids;
    ids.reserve(selected.size());
    for (const QModelIndex &idx : selected) {
        ids.append(idx.data(PhotoIdRole).toString());
    }

    BatchRenameDialog dialog(&m_core, ids, this);
    if (dialog.exec() != QDialog::Accepted) {
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    BatchRenameResult result;
    QString error;
    const bool ok = m_core.batchRename(ids, dialog.config(), &result, &error);
    QApplication::restoreOverrideCursor();

    if (!ok) {
        QMessageBox::warning(this, QStringLiteral("Batch Rename failed"), error);
        return;
    }
    reloadGrid();

    QString detail = result.summary;
    if (!result.problems.isEmpty()) {
        detail += QStringLiteral("\n\nProblems reported:");
        for (const auto &p : result.problems) {
            detail += QStringLiteral("\n  %1\n      %2").arg(p.first, p.second);
        }
    }
    QMessageBox box(QMessageBox::Information, QStringLiteral("Batch Rename complete"), detail,
                    QMessageBox::Ok, this);
    box.setTextInteractionFlags(Qt::TextSelectableByMouse);
    box.exec();
}

void MainWindow::onSync() {
    if (!m_core.isValid()) {
        return;
    }
    QStringList selectedIds;
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    selectedIds.reserve(selected.size());
    for (const QModelIndex &idx : selected) {
        const QString id = idx.data(PhotoIdRole).toString();
        if (!id.isEmpty() && !selectedIds.contains(id)) {
            selectedIds.append(id);
        }
    }
    showSyncDialog(m_core, selectedIds, this);
}

void MainWindow::onBackups() {
    if (!m_core.isValid()) {
        return;
    }

    QDialog dialog(this);
    dialog.setWindowTitle(QStringLiteral("Catalog Backups & Restore"));
    dialog.resize(780, 520);
    auto *layout = new QVBoxLayout(&dialog);

    QString healthText;
    QString healthErr;
    const bool healthy = m_core.checkHealth(&healthText, &healthErr);
    auto *healthLabel = new QLabel(
        healthy ? QStringLiteral("Health check passed:\n%1").arg(healthText)
                : QStringLiteral("Health check warning:\n%1").arg(healthErr),
        &dialog);
    healthLabel->setWordWrap(true);
    healthLabel->setStyleSheet(healthy ? QStringLiteral("color: #2ea043;")
                                       : QStringLiteral("color: #dc2626; font-weight: bold;"));
    layout->addWidget(healthLabel);

    // Automatic backup policy controls.
    LatentBackupPolicy policy{};
    policy.auto_backup_enabled = 1;
    policy.interval_hours = 24;
    policy.retention_count = 10;
    m_core.backupPolicy(&policy, nullptr);

    auto *policyGroup = new QGroupBox(QStringLiteral("Automatic Backup Policy"), &dialog);
    auto *policyRow = new QHBoxLayout(policyGroup);
    auto *autoCheck = new QCheckBox(QStringLiteral("Enable automatic backups"), policyGroup);
    autoCheck->setChecked(policy.auto_backup_enabled != 0);
    auto *intervalSpin = new QSpinBox(policyGroup);
    intervalSpin->setRange(1, 8760);
    intervalSpin->setSuffix(QStringLiteral(" h"));
    intervalSpin->setValue(policy.interval_hours);
    auto *retainSpin = new QSpinBox(policyGroup);
    retainSpin->setRange(1, 500);
    retainSpin->setValue(policy.retention_count);
    auto *savePolicyBtn = new QPushButton(QStringLiteral("Save Policy"), policyGroup);
    policyRow->addWidget(autoCheck);
    policyRow->addSpacing(12);
    policyRow->addWidget(new QLabel(QStringLiteral("Every:"), policyGroup));
    policyRow->addWidget(intervalSpin);
    policyRow->addWidget(new QLabel(QStringLiteral("Keep:"), policyGroup));
    policyRow->addWidget(retainSpin);
    policyRow->addWidget(savePolicyBtn);
    policyRow->addStretch();
    layout->addWidget(policyGroup);

    // Backups table.
    auto *table = new QTableWidget(0, 5, &dialog);
    table->setHorizontalHeaderLabels({QStringLiteral("Backup ID"), QStringLiteral("Trigger"),
                                      QStringLiteral("Photos"), QStringLiteral("Revisions"),
                                      QStringLiteral("Size")});
    table->horizontalHeader()->setSectionResizeMode(0, QHeaderView::Stretch);
    table->horizontalHeader()->setSectionResizeMode(1, QHeaderView::ResizeToContents);
    table->horizontalHeader()->setSectionResizeMode(2, QHeaderView::ResizeToContents);
    table->horizontalHeader()->setSectionResizeMode(3, QHeaderView::ResizeToContents);
    table->horizontalHeader()->setSectionResizeMode(4, QHeaderView::ResizeToContents);
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setSelectionMode(QAbstractItemView::SingleSelection);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    layout->addWidget(table, 1);

    QVector<BackupEntry> entries;
    auto reloadList = [&]() {
        entries = m_core.listBackups();
        table->setRowCount(entries.size());
        for (int i = 0; i < entries.size(); ++i) {
            const BackupEntry &e = entries.at(i);
            table->setItem(i, 0, new QTableWidgetItem(e.backupId));
            table->setItem(i, 1, new QTableWidgetItem(e.trigger));
            table->setItem(i, 2, new QTableWidgetItem(QString::number(e.photoCount)));
            table->setItem(i, 3, new QTableWidgetItem(QString::number(e.editRevisionCount)));
            table->setItem(i, 4,
                           new QTableWidgetItem(
                               QStringLiteral("%1 KB").arg((e.totalBytes + 1023) / 1024)));
        }
    };
    reloadList();

    auto *actionRow = new QHBoxLayout();
    auto *backupNowBtn = new QPushButton(QStringLiteral("Back Up Now"), &dialog);
    auto *verifyBtn = new QPushButton(QStringLiteral("Verify Selected"), &dialog);
    auto *restoreBtn = new QPushButton(QStringLiteral("Restore Selected…"), &dialog);
    auto *closeBtn = new QPushButton(QStringLiteral("Close"), &dialog);
    actionRow->addWidget(backupNowBtn);
    actionRow->addWidget(verifyBtn);
    actionRow->addWidget(restoreBtn);
    actionRow->addStretch();
    actionRow->addWidget(closeBtn);
    layout->addLayout(actionRow);

    connect(savePolicyBtn, &QPushButton::clicked, &dialog, [&]() {
        LatentBackupPolicy next{};
        next.auto_backup_enabled = autoCheck->isChecked() ? 1 : 0;
        next.interval_hours = intervalSpin->value();
        next.retention_count = retainSpin->value();
        QString err;
        if (!m_core.setBackupPolicy(next, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Backup Policy"), err);
        } else {
            setStatus(QStringLiteral("Backup policy saved"));
        }
    });

    connect(backupNowBtn, &QPushButton::clicked, &dialog, [&]() {
        QApplication::setOverrideCursor(Qt::BusyCursor);
        BackupEntry created;
        QString err;
        const bool ok = m_core.createBackup(QString(), &created, &err);
        QApplication::restoreOverrideCursor();
        if (!ok) {
            QMessageBox::warning(&dialog, QStringLiteral("Backup failed"), err);
            return;
        }
        reloadList();
        QMessageBox::information(
            &dialog, QStringLiteral("Backup complete"),
            QStringLiteral("Created verified backup %1\n\n%2 photo(s), %3 edit revision(s), %4 KB\n"
                           "Path: %5\n\nDisposable preview caches were excluded.")
                .arg(created.backupId)
                .arg(created.photoCount)
                .arg(created.editRevisionCount)
                .arg((created.totalBytes + 1023) / 1024)
                .arg(created.path));
    });

    connect(verifyBtn, &QPushButton::clicked, &dialog, [&]() {
        const int row = table->currentRow();
        if (row < 0 || row >= entries.size()) {
            return;
        }
        QString summary;
        QString err;
        if (verifyBackupDir(entries.at(row).path, &summary, &err)) {
            QMessageBox::information(&dialog, QStringLiteral("Backup verified"), summary);
        } else {
            QMessageBox::warning(&dialog, QStringLiteral("Backup verification failed"),
                                 summary.isEmpty() ? err : summary);
        }
    });

    bool restored = false;
    connect(restoreBtn, &QPushButton::clicked, &dialog, [&]() {
        const int row = table->currentRow();
        if (row < 0 || row >= entries.size()) {
            return;
        }
        const BackupEntry selected = entries.at(row);
        const auto confirm = QMessageBox::warning(
            &dialog, QStringLiteral("Confirm Catalog Restore"),
            QStringLiteral(
                "Restore catalog and edits from backup \"%1\" (%2 photo(s), %3 edit revision(s))?\n\n"
                "Latent will verify the backup checksums first and automatically preserve your "
                "current catalog in a pre-restore safety backup before swapping files.")
                .arg(selected.backupId)
                .arg(selected.photoCount)
                .arg(selected.editRevisionCount),
            QMessageBox::Yes | QMessageBox::Cancel, QMessageBox::Cancel);
        if (confirm != QMessageBox::Yes) {
            return;
        }

        // Wait for any in-flight background render worker before closing the live DB.
        waitForRender();
        closeRenderWorker();
        m_model->closeSource();
        m_core.close();

        QApplication::setOverrideCursor(Qt::BusyCursor);
        QString summary;
        QString err;
        const bool ok =
            restoreBackupDir(selected.path, m_catalogPath, m_assetPath, &summary, &err);
        // Re-open the live library handle regardless of restore outcome.
        QString openErr;
        const bool reopened =
            Core::open(m_catalogPath, m_assetPath, m_displayInfo.iccBytes, &m_core, &openErr);
        QApplication::restoreOverrideCursor();

        if (!reopened) {
            showFatal(QStringLiteral("Could not reopen catalog after restore"), openErr);
            dialog.reject();
            return;
        }
        m_model->setSource({m_catalogPath, m_assetPath, m_displayInfo.iccBytes});
        if (!ok) {
            QMessageBox::warning(&dialog, QStringLiteral("Restore failed"), err);
            return;
        }
        restored = true;
        QMessageBox::information(&dialog, QStringLiteral("Restore complete"), summary);
        dialog.accept();
    });

    connect(closeBtn, &QPushButton::clicked, &dialog, &QDialog::accept);
    dialog.exec();

    if (restored) {
        m_activePhotoId.clear();
        reloadGrid();
        setStatus(QStringLiteral("Catalog restored from backup"));
    }
}

void MainWindow::onRefreshAvailability() {
    if (!m_core.isValid()) {
        return;
    }
    int checked = 0;
    int online = 0;
    int missing = 0;
    QString error;
    if (!m_core.refreshAvailability(&checked, &online, &missing, &error)) {
        QMessageBox::warning(this, QStringLiteral("Availability check failed"), error);
        return;
    }
    reloadGrid();
    setStatus(QStringLiteral("Availability: %1 checked, %2 present, %3 not found")
                  .arg(checked)
                  .arg(online)
                  .arg(missing));
}

void MainWindow::onShowDiagnostics() {
    const QString text =
        QStringLiteral("%1\nActive monitor: %2\n")
            .arg(m_core.diagnostics(), m_displayInfo.sourceNote);
    QMessageBox box(QMessageBox::Information, QStringLiteral("Diagnostics"), text, QMessageBox::Ok,
                    this);
    box.setTextInteractionFlags(Qt::TextSelectableByMouse);
    box.exec();
}

void MainWindow::onSelectionChanged() {
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    const QModelIndex index = m_grid->currentIndex().isValid() &&
                                      m_grid->selectionModel()->isSelected(m_grid->currentIndex())
                                  ? m_grid->currentIndex()
                                  : selected.first();
    const QString nextPhotoId = index.data(PhotoIdRole).toString();
    if (nextPhotoId == m_activePhotoId && !m_activePhotoId.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    if (m_refineTimer != nullptr) {
        m_refineTimer->stop();
    }
    m_activePhotoId = nextPhotoId;
    m_panel->setAsShotKelvin(m_core.asShotKelvin(m_activePhotoId));
    const QString provenance = index.data(ProvenanceRole).toString();
    m_report->setPlainText(QStringLiteral("Grid tile provenance: %1\n\n%2")
                               .arg(provenance,
                                    QStringLiteral("Decoding the original through the full "
                                                   "pipeline; the report will replace this…")));
    m_view->setCropMode(false);
    m_panel->setCropModeChecked(false);
    loadStoredEdit();
    loadMetadata();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
}

void MainWindow::loadMetadata() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        m_metaPanel->setPhotoLoaded(false);
        return;
    }
    QString error;
    const QString json = m_core.metadataJson(m_activePhotoId, &error);
    if (json.isEmpty()) {
        m_metaPanel->setPhotoLoaded(false);
        return;
    }
    m_metaPanel->loadFromJson(json);
}

void MainWindow::onSaveMetadata(const QString &iptcJson) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.setDescriptiveMetadataJson(m_activePhotoId, iptcJson, &error)) {
        QMessageBox::warning(this, QStringLiteral("Save Metadata"), error);
        return;
    }
    loadMetadata();
    setStatus(QStringLiteral("Saved IPTC/copyright metadata to catalog."));
}

void MainWindow::onWriteXmpSidecar() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    // Persist any unsaved edits in the form first so the sidecar reflects what's on screen.
    QString error;
    if (!m_core.setDescriptiveMetadataJson(m_activePhotoId, m_metaPanel->descriptiveJson(), &error)) {
        QMessageBox::warning(this, QStringLiteral("Write XMP Sidecar"), error);
        return;
    }
    QString path;
    if (!m_core.writeXmpSidecar(m_activePhotoId, &path, &error)) {
        QMessageBox::warning(this, QStringLiteral("Write XMP Sidecar"), error);
        return;
    }
    setStatus(QStringLiteral("Wrote XMP sidecar: %1").arg(path));
}

void MainWindow::onReadXmpSidecar() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    bool found = false;
    QString error;
    if (!m_core.readXmpSidecar(m_activePhotoId, &found, &error)) {
        QMessageBox::warning(this, QStringLiteral("Read XMP Sidecar"), error);
        return;
    }
    if (!found) {
        setStatus(QStringLiteral("No companion .xmp sidecar found for this photo."));
        return;
    }
    loadMetadata();
    reloadGrid();
    setStatus(QStringLiteral("Loaded metadata from companion .xmp sidecar."));
}

void MainWindow::onAddKeyword(const QString &keyword) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.addKeyword(m_activePhotoId, keyword, &error)) {
        setStatus(QStringLiteral("Failed to add keyword: %1").arg(error));
        return;
    }
    loadMetadata();
    setStatus(QStringLiteral("Added keyword: %1").arg(keyword));
}

void MainWindow::onRemoveKeyword(const QString &keyword) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.removeKeyword(m_activePhotoId, keyword, &error)) {
        setStatus(QStringLiteral("Failed to remove keyword: %1").arg(error));
        return;
    }
    loadMetadata();
    setStatus(QStringLiteral("Removed keyword: %1").arg(keyword));
}

void MainWindow::loadStoredEdit() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        m_panel->setPhotoLoaded(false);
        return;
    }
    LatentEditInfo info{};
    if (m_core.editInfo(m_activePhotoId, &info, nullptr)) {
        m_revision = info.revision;
        m_panel->setSyncInfo(info.revision == 0 ? QString() :
            tr("Revision %1 · %2").arg(info.revision).arg(info.from_device
                ? tr("Synced from device %1").arg(QString::fromUtf8(info.origin))
                : tr("Edited on Mac")));
        m_panel->setPhotoLoaded(true);
        applyEditState(info.state);
    } else {
        m_panel->setPhotoLoaded(false);
        setStatus(tr("Could not read stored adjustments"));
    }
}

void MainWindow::applyEditState(const LatentEditState &state) {
    m_storedEdit = state;
    m_overrideEdit = state;
    m_useOverride = false;
    m_panel->setState(state);
    refreshEditPosition();
}

void MainWindow::refreshEditPosition() {
    LatentEditPosition pos{};
    QString error;
    if (m_core.editPosition(m_activePhotoId, &pos, &error)) {
        m_panel->setHistoryEnabled(pos.can_undo != 0, pos.can_redo != 0);
    } else {
        m_panel->setHistoryEnabled(false, false);
    }
}

void MainWindow::renderSelected(bool previewQuality, bool useOverride) {
    if (!m_core.isValid()) {
        return;
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    const QModelIndex index = selected.first();
    m_activePhotoId = index.data(PhotoIdRole).toString();
    if (m_activePhotoId.isEmpty()) {
        return;
    }
    m_useOverride = useOverride;
    m_pendingPreviewQuality = previewQuality;
    m_pendingUseOverride = useOverride;
    ++m_renderGeneration;
    if (m_refineTimer != nullptr && previewQuality) {
        m_refineTimer->stop();
    }
    // Keep the current frame on screen. The decoding message is only for the first paint
    // of a photo, the way Capture One keeps the previous proxy visible while it rebuilds.
    if (!m_view->hasImage() || m_viewPhotoId != m_activePhotoId) {
        m_view->setBusy(true);
    }
    if (m_renderInFlight) {
        m_renderPending = true;
        return;
    }
    startRender();
}

void MainWindow::startRender() {
    m_renderPending = false;
    m_renderInFlight = true;
    m_startedGeneration = m_renderGeneration;

    // One persistent worker Core keeps the decoded working image warm. The UI handle
    // cannot be shared across threads: it owns a SQLite connection and an lcms transform.
    const QString catalog = m_catalogPath;
    const QString assets = m_assetPath;
    const QByteArray icc = m_displayInfo.iccBytes;
    const QString displaySource = m_displayInfo.sourceNote;
    const bool previewQuality = m_pendingPreviewQuality;
    LatentRenderRequest base = Core::defaultRequest(previewQuality);
    if (previewQuality) {
        base.max_edge = interactivePreviewMaxEdge();
        m_interactiveMaxEdge = base.max_edge;
    }
    const QString photoId = m_activePhotoId;
    const LatentEditState overrideEdit = m_overrideEdit;
    const bool applyOverride = m_pendingUseOverride;
    const quint64 generation = m_startedGeneration;

    m_watcher->setFuture(QtConcurrent::run(
        [this, catalog, assets, icc, displaySource, photoId, base, overrideEdit, applyOverride,
         previewQuality, generation]() {
            RenderedImage out;
            QString error;
            if (!m_renderCore.isValid() || catalog != m_renderCatalog || assets != m_renderAssets) {
                m_renderCore.close();
                if (!Core::open(catalog, assets, icc, &m_renderCore, &error)) {
                    out.provenance = QStringLiteral("render failed");
                    out.report =
                        QStringLiteral("Could not open a worker catalog handle: %1").arg(error);
                    return out;
                }
                m_renderCatalog = catalog;
                m_renderAssets = assets;
                m_renderIcc = icc;
            } else if (icc != m_renderIcc) {
                if (!m_renderCore.setDisplayIcc(icc, &error)) {
                    out.provenance = QStringLiteral("render failed");
                    out.report = QStringLiteral("Could not apply the display profile: %1").arg(error);
                    return out;
                }
                m_renderIcc = icc;
            }
            LatentRenderRequest request = base;
            if (applyOverride) {
                request.edits_override = &overrideEdit;
            }
            QElapsedTimer timer;
            timer.start();
            if (!m_renderCore.render(photoId, request, &out, &error)) {
                out.provenance = QStringLiteral("render failed");
                out.report = QStringLiteral("Render failed: %1").arg(error);
                return out;
            }
            if (previewQuality && out.isLatentPipeline) {
                out.provenance = QStringLiteral(
                    "Latent render — interactive preview + LCMS display transform");
            }
            out.report = QStringLiteral("Shell-side wall clock for this render: %1 ms\n"
                                        "Active monitor: %2\n"
                                        "Request generation: %3\n\n%4")
                             .arg(timer.elapsed())
                             .arg(displaySource)
                             .arg(generation)
                             .arg(out.report);
            return out;
        }));
}

void MainWindow::waitForRender() {
    if (m_previewDebounce != nullptr) {
        m_previewDebounce->stop();
    }
    if (m_refineTimer != nullptr) {
        m_refineTimer->stop();
    }
    m_renderPending = false;
    if (m_watcher != nullptr && m_watcher->isRunning()) {
        m_watcher->waitForFinished();
    }
    m_renderInFlight = false;
}

void MainWindow::closeRenderWorker() {
    m_renderCore.close();
    m_renderCatalog.clear();
    m_renderAssets.clear();
    m_renderIcc.clear();
}

void MainWindow::onRenderFinished() {
    m_renderInFlight = false;
    const bool stale = m_startedGeneration != m_renderGeneration;
    if (m_activePhotoId.isEmpty()) {
        m_view->setBusy(false);
        return;
    }
    if (!stale && m_watcher != nullptr) {
        const RenderedImage result = m_watcher->result();
        if (result.image.isNull()) {
            m_view->setBusy(false);
            m_view->showMessage(result.report.isEmpty() ? QStringLiteral("Render produced no image")
                                                        : result.report);
            m_report->setPlainText(result.report);
            setStatus(QStringLiteral("Render failed for %1").arg(m_activePhotoId));
            if (m_renderPending) {
                startRender();
            }
            return;
        }

        const bool preserveView = m_view->hasImage() && m_viewPhotoId == m_activePhotoId;
        m_view->setImage(result.image, result.provenance, result.report, preserveView);
        m_viewPhotoId = m_activePhotoId;
        m_lastAppliedPreview = m_pendingPreviewQuality;
        // Rewriting the diagnostics pane on every slider tick stalls the UI thread and
        // makes the viewer hitch. Keep the live path to the pixels; refresh the report
        // when the drag ends or a full-resolution frame arrives.
        if (!m_useOverride || !m_lastAppliedPreview) {
            m_report->setPlainText(result.report);
            setStatus(QStringLiteral("%1 · %2×%3 · %4%5%6 · display: %7")
                          .arg(m_activePhotoId.left(12))
                          .arg(result.image.width())
                          .arg(result.image.height())
                          .arg(result.isLatentPipeline ? QStringLiteral("Latent pipeline render")
                                                       : QStringLiteral("NOT a Latent render"))
                          .arg(m_lastAppliedPreview ? QStringLiteral(" (interactive preview)")
                                                    : QString())
                          .arg(m_useOverride ? QStringLiteral(" · uncommitted adjustments") : QString())
                          .arg(activeDisplaySummary()));
        }
    }

    if (m_renderPending) {
        startRender();
        return;
    }

    m_view->setBusy(false);
    // Stay on the viewer proxy while the image is fitted. Lightroom and Capture One do
    // the same: a screen-sized preview is what you edit, and the original is loaded for
    // 1:1 inspection. Swapping to a 44 MP frame after every pause is what made the view
    // pop and then jump back on the next slider tick.
    if (!stale && m_lastAppliedPreview && !m_useOverride && m_refineTimer != nullptr &&
        m_view->wantsFullResolution()) {
        m_refineTimer->start();
    }
}

void MainWindow::onRefinePreview() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty() || m_useOverride || m_renderInFlight) {
        return;
    }
    if (!m_view->wantsFullResolution()) {
        return;
    }
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
}

void MainWindow::onZoomChanged(double zoom) {
    if (m_zoomLabel != nullptr) {
        m_zoomLabel->setText(QStringLiteral("%1%").arg(zoom * 100.0, 0, 'f', 0));
    }
    if (m_view != nullptr && m_view->wantsFullResolution() && m_lastAppliedPreview &&
        !m_useOverride && !m_activePhotoId.isEmpty()) {
        renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
    }
}

void MainWindow::onEditStateChanged(const LatentEditState &state, bool committed) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_overrideEdit = state;
    if (!committed) {
        // Drag: re-render from the cached working image. The photo stays on screen.
        // Nothing is written to the catalog until the slider is released.
        if (m_refineTimer != nullptr) {
            m_refineTimer->stop();
        }
        m_useOverride = true;
        // Render the latest value now. If a frame is already in flight, the pending slot
        // keeps only this newest state, which is how a live viewer stays attached to the
        // slider instead of chasing stale ticks.
        renderSelected(/*previewQuality=*/true, /*useOverride=*/true);
        return;
    }
    m_previewDebounce->stop();
    qint64 revision = 0;
    QString error;
    if (!m_core.setEdit(m_activePhotoId, state, m_storedEdit, &revision, &error)) {
        loadStoredEdit();
        renderSelected(true, false);
        setStatus(QStringLiteral("Could not save adjustments: %1").arg(error));
        return;
    }
    loadStoredEdit();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
    setStatus(QStringLiteral("Adjustments saved as revision %1 for %2")
                  .arg(revision)
                  .arg(m_activePhotoId.left(12)));
}

void MainWindow::onPreviewDebounce() {
    renderSelected(/*previewQuality=*/true, /*useOverride=*/true);
}

void MainWindow::onResetEdit() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    qint64 revision = 0;
    QString error;
    if (!m_core.resetEdit(m_activePhotoId, &revision, &error)) {
        setStatus(QStringLiteral("Reset failed: %1").arg(error));
        return;
    }
    m_view->setCropMode(false);
    m_panel->setCropModeChecked(false);
    LatentEditState state{};
    if (!m_core.edit(m_activePhotoId, &state, &error)) {
        state = LatentEditState{};
    }
    loadStoredEdit();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
    setStatus(QStringLiteral("Adjustments reset (revision %1)").arg(revision));
}

void MainWindow::onUndo() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    LatentEditState state{};
    bool applied = false;
    QString error;
    if (!m_core.undo(m_activePhotoId, &state, &applied, &error)) {
        setStatus(QStringLiteral("Undo failed: %1").arg(error));
        return;
    }
    if (!applied) {
        setStatus(QStringLiteral("Nothing to undo for %1").arg(m_activePhotoId.left(12)));
        return;
    }
    loadStoredEdit();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
    setStatus(QStringLiteral("Undid one adjustment revision for %1")
                  .arg(m_activePhotoId.left(12)));
}

void MainWindow::onRedo() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    LatentEditState state{};
    bool applied = false;
    QString error;
    if (!m_core.redo(m_activePhotoId, &state, &applied, &error)) {
        setStatus(QStringLiteral("Redo failed: %1").arg(error));
        return;
    }
    if (!applied) {
        setStatus(QStringLiteral("Nothing to redo for %1").arg(m_activePhotoId.left(12)));
        return;
    }
    loadStoredEdit();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
    setStatus(QStringLiteral("Redid one adjustment revision for %1")
                  .arg(m_activePhotoId.left(12)));
}

void MainWindow::onBeforePressed() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    // "Before" zeroes the adjustments but keeps the crop: comparing a cropped frame
    // against an uncropped one would show the framing change, not the tonal one.
    LatentEditState before{};
    before.crop_enabled = m_storedEdit.crop_enabled;
    before.crop_x = m_storedEdit.crop_x;
    before.crop_y = m_storedEdit.crop_y;
    before.crop_width = m_storedEdit.crop_width;
    before.crop_height = m_storedEdit.crop_height;
    m_overrideEdit = before;
    m_useOverride = true;
    renderSelected(/*previewQuality=*/true, /*useOverride=*/true);
    setStatus(QStringLiteral("Holding the unadjusted render; release to return"));
}

void MainWindow::onBeforeReleased() {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_useOverride = false;
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
}

void MainWindow::onCropModeToggled(bool on) {
    m_view->setCropMode(on);
    if (on) {
        setStatus(QStringLiteral("Drag on the image to crop; release to commit the crop"));
    }
}

void MainWindow::onCropCommitted(const QRectF &normalized) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    LatentEditState state = m_panel->state();
    state.crop_enabled = 1;
    state.crop_x += state.crop_width * static_cast<float>(normalized.x());
    state.crop_y += state.crop_height * static_cast<float>(normalized.y());
    state.crop_width *= static_cast<float>(normalized.width());
    state.crop_height *= static_cast<float>(normalized.height());
    m_panel->setState(state);
    m_panel->setCropModeChecked(false);
    m_view->setCropMode(false);
    onEditStateChanged(state, /*committed=*/true);
}

void MainWindow::onExportJpeg() {
    exportCurrent(LATENT_EXPORT_JPEG, QStringLiteral("JPEG image (*.jpg)"),
                  QStringLiteral("jpg"));
}

void MainWindow::onExportTiff8() {
    exportCurrent(LATENT_EXPORT_TIFF8, QStringLiteral("TIFF image, 8-bit (*.tif)"),
                  QStringLiteral("tif"));
}

void MainWindow::onExportTiff16() {
    exportCurrent(LATENT_EXPORT_TIFF16, QStringLiteral("TIFF image, 16-bit (*.tif)"),
                  QStringLiteral("tif"));
}

void MainWindow::exportCurrent(int formatCode, const QString &filter,
                               const QString &defaultSuffix) {
    if (!m_core.isValid()) {
        return;
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        QMessageBox::information(this, QStringLiteral("Export"),
                                 QStringLiteral("Select a photo to export first."));
        return;
    }
    const QString photoId = selected.first().data(PhotoIdRole).toString();
    const QString sourcePath = selected.first().data(PathRole).toString();
    const QString base = QFileInfo(sourcePath).completeBaseName();
    const QString defaultName =
        QDir::homePath() + QLatin1Char('/') +
        (base.isEmpty() ? photoId.left(12) : base) + QStringLiteral("-latent.") + defaultSuffix;
    const QString dest = QFileDialog::getSaveFileName(
        this, QStringLiteral("Export full-resolution render"), defaultName, filter);
    if (dest.isEmpty()) {
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    LatentExportReport report{};
    QString error;
    const bool ok = m_core.exportImageWithMetadata(photoId, dest, formatCode, kExportJpegQuality,
                                                   m_exportMetadataPolicy, m_exportProfile, &report,
                                                   &error);
    QApplication::restoreOverrideCursor();

    if (!ok) {
        QMessageBox::warning(this, QStringLiteral("Export failed"), error);
        return;
    }
    QMessageBox::information(
        this, QStringLiteral("Export complete"),
        QStringLiteral("Wrote %1\n\n%2 × %3 px · %4 bytes\nFormat: %5\nEmbedded profile: %6\n\n"
                       "The export applies the current adjustments; the original file was not "
                       "touched.")
            .arg(dest)
            .arg(report.width)
            .arg(report.height)
            .arg(report.bytes)
            .arg(QString::fromLatin1(report.format),
                 QString::fromLatin1(report.embedded_profile)));
}

void MainWindow::onPreferences() {
    if (!m_core.isValid()) {
        return;
    }
    LatentPreferences prefs{};
    QString error;
    if (!m_core.preferences(&prefs, &error)) {
        QMessageBox::warning(this, QStringLiteral("Preferences"),
                             QStringLiteral("Could not read preferences: %1").arg(error));
        return;
    }

    QDialog dialog(this);
    dialog.setWindowTitle(QStringLiteral("Preferences"));
    auto *form = new QFormLayout(&dialog);
    auto *memory = new QSpinBox(&dialog);
    memory->setRange(0, 8192);
    memory->setSuffix(QStringLiteral(" MB"));
    memory->setSpecialValueText(QStringLiteral("Automatic"));
    memory->setValue(prefs.memory_budget_mb);
    auto *diskLimit = new QSpinBox(&dialog);
    diskLimit->setRange(0, 1024 * 1024);
    diskLimit->setSuffix(QStringLiteral(" MB"));
    diskLimit->setSpecialValueText(QStringLiteral("Unlimited"));
    diskLimit->setValue(prefs.disk_cache_limit_mb);
    auto *concurrency = new QSpinBox(&dialog);
    concurrency->setRange(1, 32);
    concurrency->setValue(prefs.background_concurrency > 0 ? prefs.background_concurrency : 2);
    auto *edge = new QSpinBox(&dialog);
    edge->setRange(64, 4096);
    edge->setSuffix(QStringLiteral(" px"));
    edge->setValue(prefs.thumbnail_max_edge);
    auto *quality = new QSpinBox(&dialog);
    quality->setRange(1, 100);
    quality->setValue(prefs.thumbnail_quality);
    auto *renderThumbs = new QCheckBox(
        QStringLiteral("Render Latent thumbnails at import when the camera embeds no preview"),
        &dialog);
    renderThumbs->setChecked(prefs.render_thumbnails_on_import != 0);
    bool autoXmp = false;
    m_core.autoWriteXmp(&autoXmp, nullptr);
    auto *autoXmpCheck = new QCheckBox(
        QStringLiteral("Automatically write companion .xmp sidecars on metadata/culling edits"),
        &dialog);
    autoXmpCheck->setChecked(autoXmp);
    form->addRow(QStringLiteral("Render memory budget:"), memory);
    form->addRow(QStringLiteral("Disk preview cache limit:"), diskLimit);
    form->addRow(QStringLiteral("Background concurrency:"), concurrency);
    form->addRow(QStringLiteral("Thumbnail longest edge:"), edge);
    form->addRow(QStringLiteral("Thumbnail JPEG quality:"), quality);
    form->addRow(QString(), renderThumbs);
    form->addRow(QString(), autoXmpCheck);
    auto *buttons =
        new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel, &dialog);
    form->addRow(buttons);
    connect(buttons, &QDialogButtonBox::accepted, &dialog, &QDialog::accept);
    connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    if (dialog.exec() != QDialog::Accepted) {
        return;
    }

    LatentPreferences next{};
    next.memory_budget_mb = memory->value();
    next.thumbnail_max_edge = edge->value();
    next.thumbnail_quality = quality->value();
    next.render_thumbnails_on_import = renderThumbs->isChecked() ? 1 : 0;
    next.disk_cache_limit_mb = diskLimit->value();
    next.background_concurrency = concurrency->value();
    if (!m_core.setPreferences(next, &error)) {
        QMessageBox::warning(this, QStringLiteral("Preferences"),
                             QStringLiteral("Could not save preferences: %1").arg(error));
        return;
    }
    if (!m_core.setAutoWriteXmp(autoXmpCheck->isChecked(), &error)) {
        QMessageBox::warning(this, QStringLiteral("Preferences"),
                             QStringLiteral("Could not save XMP preference: %1").arg(error));
        return;
    }
    applyThreadPoolFromPrefs();
    setStatus(QStringLiteral("Preferences saved"));
}

void MainWindow::applyThreadPoolFromPrefs() {
    if (!m_core.isValid()) {
        return;
    }
    LatentPreferences prefs{};
    if (!m_core.preferences(&prefs, nullptr)) {
        return;
    }
    const int n = prefs.background_concurrency > 0 ? prefs.background_concurrency : 2;
    QThreadPool::globalInstance()->setMaxThreadCount(n);
}

void MainWindow::onCacheStats() {
    if (!m_core.isValid()) {
        return;
    }
    LatentCacheStats stats{};
    QString error;
    if (!m_core.cacheStats(&stats, &error)) {
        QMessageBox::warning(this, QStringLiteral("Preview cache"),
                             QStringLiteral("Could not read cache statistics: %1").arg(error));
        return;
    }
    QMessageBox::information(
        this, QStringLiteral("Preview cache"),
        QStringLiteral("%1 cached preview(s)\n%2 file(s)\n%3 bytes on disk\n\nCache entries are "
                       "keyed by a checksum of the original; clearing them removes derived data "
                       "only.")
            .arg(stats.rows)
            .arg(stats.files)
            .arg(stats.bytes));
}

void MainWindow::onClearCache() {
    if (!m_core.isValid()) {
        return;
    }
    if (QMessageBox::question(this, QStringLiteral("Clear preview cache"),
                              QStringLiteral("Delete every cached preview and rendered "
                                             "thumbnail? Originals and edits are untouched; "
                                             "previews are rebuilt on demand.")) !=
        QMessageBox::Yes) {
        return;
    }
    LatentCacheStats before{};
    QString error;
    if (!m_core.clearCache(&before, &error)) {
        QMessageBox::warning(this, QStringLiteral("Clear preview cache"),
                             QStringLiteral("Could not clear the cache: %1").arg(error));
        return;
    }
    reloadGrid();
    setStatus(QStringLiteral("Cache cleared: %1 entr(ies), %2 bytes freed")
                  .arg(before.rows)
                  .arg(before.bytes));
}

void MainWindow::showFatal(const QString &what, const QString &detail) {
    QMessageBox::critical(nullptr, what,
                          QStringLiteral("%1.\n\n%2").arg(what, detail));
}

QString MainWindow::selectedPhotoId() const {
    if (!m_activePhotoId.isEmpty()) {
        return m_activePhotoId;
    }
    if (m_grid == nullptr || m_grid->selectionModel() == nullptr) {
        return {};
    }
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return {};
    }
    return selected.first().data(PhotoIdRole).toString();
}

QStringList MainWindow::selectedPhotoIds() const {
    QStringList ids;
    if (m_grid == nullptr || m_grid->selectionModel() == nullptr) {
        return ids;
    }
    for (const QModelIndex &index : m_grid->selectionModel()->selectedIndexes()) {
        const QString id = index.data(PhotoIdRole).toString();
        if (!id.isEmpty() && !ids.contains(id)) {
            ids.append(id);
        }
    }
    return ids;
}

void MainWindow::reloadAfterEdit() {
    loadStoredEdit();
    refreshEditPosition();
    renderSelected(/*previewQuality=*/true, /*useOverride=*/false);
}

static bool requirePhoto(QWidget *parent, const QString &photoId, const QString &title) {
    if (photoId.isEmpty()) {
        QMessageBox::information(parent, title, QStringLiteral("Select a photo first."));
        return false;
    }
    return true;
}

static QString pickIdFromJsonList(QWidget *parent, const QString &title, const QString &json,
                                  const QString &idKey, const QString &nameKey) {
    const QJsonDocument doc = QJsonDocument::fromJson(json.toUtf8());
    if (!doc.isArray() || doc.array().isEmpty()) {
        QMessageBox::information(parent, title, QStringLiteral("Nothing available yet."));
        return {};
    }
    QDialog dialog(parent);
    dialog.setWindowTitle(title);
    auto *layout = new QVBoxLayout(&dialog);
    auto *list = new QListWidget(&dialog);
    for (const QJsonValue &value : doc.array()) {
        const QJsonObject obj = value.toObject();
        const QString id = obj.value(idKey).toString();
        const QString name = obj.value(nameKey).toString();
        auto *item = new QListWidgetItem(name.isEmpty() ? id : name, list);
        item->setData(Qt::UserRole, id);
        const QString extra = obj.value(QStringLiteral("description")).toString();
        if (!extra.isEmpty()) {
            item->setToolTip(extra);
        }
    }
    list->setCurrentRow(0);
    layout->addWidget(list);
    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel, &dialog);
    layout->addWidget(buttons);
    QObject::connect(buttons, &QDialogButtonBox::accepted, &dialog, &QDialog::accept);
    QObject::connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    QObject::connect(list, &QListWidget::itemDoubleClicked, &dialog, &QDialog::accept);
    if (dialog.exec() != QDialog::Accepted || list->currentItem() == nullptr) {
        return {};
    }
    return list->currentItem()->data(Qt::UserRole).toString();
}

static void showCompareDialog(QWidget *parent, const QString &pngPath, const QString &metricsJson) {
    QDialog dialog(parent);
    dialog.setWindowTitle(QStringLiteral("Compare"));
    dialog.resize(1100, 720);
    auto *layout = new QVBoxLayout(&dialog);
    auto *scroll = new QScrollArea(&dialog);
    auto *image = new QLabel;
    QPixmap pix(pngPath);
    if (!pix.isNull()) {
        image->setPixmap(pix);
    } else {
        image->setText(QStringLiteral("Could not load the side-by-side PNG."));
    }
    scroll->setWidget(image);
    scroll->setWidgetResizable(false);
    layout->addWidget(scroll, 1);

    const QJsonObject metrics = QJsonDocument::fromJson(metricsJson.toUtf8()).object();
    const QString psnr = metrics.value(QStringLiteral("psnr_db")).isNull()
                             ? QStringLiteral("inf dB (exact)")
                             : QStringLiteral("%1 dB")
                                   .arg(metrics.value(QStringLiteral("psnr_db")).toDouble(), 0, 'f', 2);
    auto *summary = new QLabel(
        QStringLiteral("%1 × %2 px\nMax |Δ|: %3    Mean |Δ|: %4    RMSE: %5\n"
                       "PSNR: %6    SSIM: %7    ΔE76 mean/p99/max: %8 / %9 / %10")
            .arg(metrics.value(QStringLiteral("width")).toInt())
            .arg(metrics.value(QStringLiteral("height")).toInt())
            .arg(metrics.value(QStringLiteral("max_abs_diff")).toInt())
            .arg(metrics.value(QStringLiteral("mean_abs_diff")).toDouble(), 0, 'f', 3)
            .arg(metrics.value(QStringLiteral("rmse")).toDouble(), 0, 'f', 3)
            .arg(psnr)
            .arg(metrics.value(QStringLiteral("ssim")).toDouble(), 0, 'f', 4)
            .arg(metrics.value(QStringLiteral("delta_e76_mean")).toDouble(), 0, 'f', 3)
            .arg(metrics.value(QStringLiteral("delta_e76_p99")).toDouble(), 0, 'f', 3)
            .arg(metrics.value(QStringLiteral("delta_e76_max")).toDouble(), 0, 'f', 3),
        &dialog);
    summary->setTextInteractionFlags(Qt::TextSelectableByMouse);
    layout->addWidget(summary);
    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Close, &dialog);
    layout->addWidget(buttons);
    QObject::connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    dialog.exec();
}

void MainWindow::onApplyPreset() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Apply Preset"))) {
        return;
    }
    QString error;
    const QString json = m_core.presetsJson(&error);
    if (json.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Apply Preset"), error);
        return;
    }
    const QString presetId = pickIdFromJsonList(this, QStringLiteral("Apply Preset"), json,
                                                QStringLiteral("id"), QStringLiteral("name"));
    if (presetId.isEmpty()) {
        return;
    }
    qint64 revision = 0;
    if (!m_core.applyPreset(photoId, presetId, &revision, &error)) {
        QMessageBox::warning(this, QStringLiteral("Apply Preset"), error);
        return;
    }
    reloadAfterEdit();
    setStatus(QStringLiteral("Applied preset %1 · revision %2").arg(presetId).arg(revision));
}

void MainWindow::onSavePreset() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Save Preset"))) {
        return;
    }
    bool ok = false;
    const QString name = QInputDialog::getText(this, QStringLiteral("Save Preset"),
                                               QStringLiteral("Preset name:"), QLineEdit::Normal,
                                               QString(), &ok);
    if (!ok || name.trimmed().isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.savePresetFromPhoto(photoId, name.trimmed(), &error)) {
        QMessageBox::warning(this, QStringLiteral("Save Preset"), error);
        return;
    }
    setStatus(QStringLiteral("Saved preset “%1”").arg(name.trimmed()));
}

void MainWindow::onImportPreset() {
    const QString path = QFileDialog::getOpenFileName(
        this, QStringLiteral("Import Preset"), QString(),
        QStringLiteral("Latent preset (*.latentpreset *.json);;All files (*)"));
    if (path.isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.importPreset(path, &error)) {
        QMessageBox::warning(this, QStringLiteral("Import Preset"), error);
        return;
    }
    setStatus(QStringLiteral("Imported preset from %1").arg(QFileInfo(path).fileName()));
}

void MainWindow::onApplyLut() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Apply LUT"))) {
        return;
    }
    const QString path = QFileDialog::getOpenFileName(
        this, QStringLiteral("Apply LUT"), QString(),
        QStringLiteral("LUT files (*.cube *.3dl);;All files (*)"));
    if (path.isEmpty()) {
        return;
    }

    QDialog dialog(this);
    dialog.setWindowTitle(QStringLiteral("LUT settings"));
    auto *form = new QFormLayout(&dialog);
    auto *intensity = new QDoubleSpinBox(&dialog);
    intensity->setRange(0.0, 100.0);
    intensity->setDecimals(0);
    intensity->setSuffix(QStringLiteral(" %"));
    intensity->setValue(100.0);
    auto *space = new QComboBox(&dialog);
    space->addItem(QStringLiteral("sRGB"), QStringLiteral("srgb"));
    space->addItem(QStringLiteral("AP1 display"), QStringLiteral("ap1-display"));
    space->addItem(QStringLiteral("AP1 scene"), QStringLiteral("ap1-scene"));
    form->addRow(QStringLiteral("Intensity"), intensity);
    form->addRow(QStringLiteral("Colour space"), space);
    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel, &dialog);
    form->addRow(buttons);
    connect(buttons, &QDialogButtonBox::accepted, &dialog, &QDialog::accept);
    connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    if (dialog.exec() != QDialog::Accepted) {
        return;
    }

    QString error;
    if (!m_core.setLut(photoId, path, static_cast<float>(intensity->value() / 100.0),
                       space->currentData().toString(), &error)) {
        QMessageBox::warning(this, QStringLiteral("Apply LUT"), error);
        return;
    }
    renderSelected(true, false);
    setStatus(QStringLiteral("Applied LUT %1").arg(QFileInfo(path).fileName()));
}

void MainWindow::onClearLut() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Clear LUT"))) {
        return;
    }
    QString error;
    if (!m_core.clearLut(photoId, &error)) {
        QMessageBox::warning(this, QStringLiteral("Clear LUT"), error);
        return;
    }
    renderSelected(true, false);
    setStatus(QStringLiteral("LUT cleared"));
}

void MainWindow::onExportRecipe() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Export Recipe"))) {
        return;
    }
    QString error;
    const QString json = m_core.recipesJson(&error);
    if (json.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Export Recipe"), error);
        return;
    }
    const QString recipeId = pickIdFromJsonList(this, QStringLiteral("Export Recipe"), json,
                                                QStringLiteral("id"), QStringLiteral("name"));
    if (recipeId.isEmpty()) {
        return;
    }
    const QString dest = QFileDialog::getSaveFileName(
        this, QStringLiteral("Export with recipe"),
        QDir::homePath() + QLatin1Char('/') + photoId.left(12) + QLatin1Char('-') + recipeId);
    if (dest.isEmpty()) {
        return;
    }
    QApplication::setOverrideCursor(Qt::BusyCursor);
    LatentExportReport report{};
    const bool ok = m_core.exportRecipe(photoId, dest, recipeId, &report, &error);
    QApplication::restoreOverrideCursor();
    if (!ok) {
        QMessageBox::warning(this, QStringLiteral("Export Recipe"), error);
        return;
    }
    QMessageBox::information(
        this, QStringLiteral("Export complete"),
        QStringLiteral("Wrote %1\n\n%2 × %3 px · %4 bytes")
            .arg(dest)
            .arg(report.width)
            .arg(report.height)
            .arg(report.bytes));
}

void MainWindow::onBatchExport() {
    const QStringList ids = selectedPhotoIds();
    if (ids.isEmpty()) {
        QMessageBox::information(this, QStringLiteral("Batch Export"),
                                 QStringLiteral("Select one or more photos first."));
        return;
    }
    QString error;
    const QString json = m_core.recipesJson(&error);
    if (json.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Batch Export"), error);
        return;
    }
    const QString recipeId = pickIdFromJsonList(this, QStringLiteral("Batch Export"), json,
                                                QStringLiteral("id"), QStringLiteral("name"));
    if (recipeId.isEmpty()) {
        return;
    }
    const QString destDir = QFileDialog::getExistingDirectory(
        this, QStringLiteral("Batch export destination"));
    if (destDir.isEmpty()) {
        return;
    }
    QApplication::setOverrideCursor(Qt::BusyCursor);
    const QString reportJson = m_core.batchExportJson(ids, destDir, recipeId, &error);
    QApplication::restoreOverrideCursor();
    if (reportJson.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Batch Export"), error);
        return;
    }
    const QJsonObject report = QJsonDocument::fromJson(reportJson.toUtf8()).object();
    QMessageBox::information(
        this, QStringLiteral("Batch Export"),
        QStringLiteral("Recipe %1\nExported %2 of %3\nSkipped %4 · Failed %5\n\nDestination: %6")
            .arg(report.value(QStringLiteral("recipe_id")).toString())
            .arg(report.value(QStringLiteral("exported")).toInt())
            .arg(report.value(QStringLiteral("total")).toInt())
            .arg(report.value(QStringLiteral("skipped")).toInt())
            .arg(report.value(QStringLiteral("failed")).toInt())
            .arg(destDir));
}

void MainWindow::onCreateVirtualCopy() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Virtual Copy"))) {
        return;
    }
    QString error;
    QString copyId;
    if (!m_core.createVirtualCopy(photoId, &copyId, &error)) {
        QMessageBox::warning(this, QStringLiteral("Virtual Copy"), error);
        return;
    }
    reloadGrid();
    if (m_grid != nullptr && m_model != nullptr) {
        for (int row = 0; row < m_model->rowCount(); ++row) {
            const QModelIndex index = m_model->index(row);
            if (index.data(PhotoIdRole).toString() == copyId) {
                m_grid->setCurrentIndex(index);
                break;
            }
        }
    }
    setStatus(QStringLiteral("Created virtual copy %1").arg(copyId));
}

void MainWindow::onSaveSnapshot() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Save Snapshot"))) {
        return;
    }
    bool ok = false;
    const QString name = QInputDialog::getText(this, QStringLiteral("Save Snapshot"),
                                               QStringLiteral("Snapshot name:"), QLineEdit::Normal,
                                               QString(), &ok);
    if (!ok || name.trimmed().isEmpty()) {
        return;
    }
    QString error;
    if (!m_core.saveSnapshot(photoId, name.trimmed(), &error)) {
        QMessageBox::warning(this, QStringLiteral("Save Snapshot"), error);
        return;
    }
    setStatus(QStringLiteral("Saved snapshot “%1”").arg(name.trimmed()));
}

void MainWindow::onRestoreSnapshot() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Restore Snapshot"))) {
        return;
    }
    QString error;
    const QString json = m_core.snapshotsJson(photoId, &error);
    if (json.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Restore Snapshot"), error);
        return;
    }
    const QString snapshotId =
        pickIdFromJsonList(this, QStringLiteral("Restore Snapshot"), json,
                           QStringLiteral("snapshot_id"), QStringLiteral("name"));
    if (snapshotId.isEmpty()) {
        return;
    }
    qint64 revision = 0;
    if (!m_core.restoreSnapshot(photoId, snapshotId, &revision, &error)) {
        QMessageBox::warning(this, QStringLiteral("Restore Snapshot"), error);
        return;
    }
    reloadAfterEdit();
    setStatus(QStringLiteral("Restored snapshot · revision %1").arg(revision));
}

void MainWindow::onCopyAdjustments() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Copy Adjustments"))) {
        return;
    }
    QString error;
    const QString json = m_core.editJson(photoId, &error);
    if (json.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Copy Adjustments"), error);
        return;
    }
    m_copiedAdjustments = json;
    setStatus(QStringLiteral("Copied adjustments"));
}

void MainWindow::onPasteAdjustments() {
    if (m_copiedAdjustments.isEmpty()) {
        QMessageBox::information(this, QStringLiteral("Paste Adjustments"),
                                 QStringLiteral("Copy adjustments from a photo first."));
        return;
    }
    QStringList ids = selectedPhotoIds();
    if (ids.isEmpty()) {
        const QString photoId = selectedPhotoId();
        if (!requirePhoto(this, photoId, QStringLiteral("Paste Adjustments"))) {
            return;
        }
        ids.append(photoId);
    }
    QString error;
    qint64 revision = 0;
    int pasted = 0;
    for (const QString &id : ids) {
        if (!m_core.pasteAdjustments(id, m_copiedAdjustments, &revision, &error)) {
            QMessageBox::warning(this, QStringLiteral("Paste Adjustments"), error);
            return;
        }
        ++pasted;
    }
    reloadAfterEdit();
    setStatus(QStringLiteral("Pasted adjustments onto %1 photo(s)").arg(pasted));
}

void MainWindow::onCompareBeforeAfter() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Compare Before/After"))) {
        return;
    }
    const QString pngPath =
        QDir::temp().filePath(QStringLiteral("latent-compare-%1.png").arg(photoId.left(12)));
    QApplication::setOverrideCursor(Qt::BusyCursor);
    QString error;
    const QString metrics = m_core.compareBeforeAfter(photoId, pngPath, &error);
    QApplication::restoreOverrideCursor();
    if (metrics.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Compare Before/After"), error);
        return;
    }
    showCompareDialog(this, pngPath, metrics);
}

void MainWindow::onCompareReference() {
    const QString photoId = selectedPhotoId();
    if (!requirePhoto(this, photoId, QStringLiteral("Compare to Reference"))) {
        return;
    }
    const QString reference = QFileDialog::getOpenFileName(
        this, QStringLiteral("Reference PNG"), QString(), QStringLiteral("PNG image (*.png)"));
    if (reference.isEmpty()) {
        return;
    }
    const QString pngPath =
        QDir::temp().filePath(QStringLiteral("latent-compare-ref-%1.png").arg(photoId.left(12)));
    QApplication::setOverrideCursor(Qt::BusyCursor);
    QString error;
    const QString metrics = m_core.compareReference(photoId, reference, pngPath, &error);
    QApplication::restoreOverrideCursor();
    if (metrics.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("Compare to Reference"), error);
        return;
    }
    showCompareDialog(this, pngPath, metrics);
}

}  // namespace latent
