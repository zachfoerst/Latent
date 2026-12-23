#include "MainWindow.h"

#include <QAbstractItemView>
#include <QActionGroup>
#include <QApplication>
#include <QCheckBox>
#include <QCloseEvent>
#include <QComboBox>
#include <QDateTime>
#include <QDialog>
#include <QDialogButtonBox>
#include <QDir>
#include <QDockWidget>
#include <QElapsedTimer>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QItemSelectionModel>
#include <QKeyEvent>
#include <QKeySequence>
#include <QLabel>
#include <QLineEdit>
#include <QInputDialog>
#include <QListView>
#include <QListWidget>
#include <QMenu>
#include <QMenuBar>
#include <QMessageBox>
#include <QPlainTextEdit>
#include <QProgressBar>
#include <QPushButton>
#include <QScreen>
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
// A slider drag emits several changes per frame. This only gathers those up: the timer is
// not restarted by later changes, so the picture keeps following the hand. Renders cannot
// pile up behind it, because requestRender() keeps just the newest one waiting.
constexpr int kPreviewIntervalMs = 15;
// How long a preview has to stand before the full-resolution render starts. Stepping
// quickly through photos or values should not wait for full renders nobody will see.
constexpr int kRefineDelayMs = 200;
constexpr int kSearchDelayMs = 150;
constexpr int kDisplayChangeDebounceMs = 50;
constexpr int kExportJpegQuality = 90;

/// Shown while a long job runs. It has no cancel, so it cannot be dismissed early.
class BusyDialog : public QDialog {
public:
    BusyDialog(const QString &text, QWidget *parent) : QDialog(parent) {
        setWindowTitle(text);
        auto *layout = new QVBoxLayout(this);
        layout->addWidget(new QLabel(text, this));
        auto *bar = new QProgressBar(this);
        bar->setRange(0, 0);
        bar->setMinimumWidth(320);
        layout->addWidget(bar);
    }
    void reject() override {}

protected:
    void closeEvent(QCloseEvent *event) override { event->ignore(); }
};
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
            renderSelected(false, false);
        }
    });
    syncTimer->start(750);
    resetBackgroundCores();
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

MainWindow::~MainWindow() = default;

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
    if ((iccChanged || forceRerender) && !m_activePhotoId.isEmpty()) {
        renderSelected(/*previewQuality=*/false, m_useOverride);
    }
    setStatus(QStringLiteral("Display profile updated: %1").arg(activeDisplaySummary()));
}

void MainWindow::cullingChanged(int row, const std::function<void(PhotoEntry &)> &change) {
    // A reload is only needed when the new value can move the photo or filter it out.
    const int sort = m_sortCombo->currentData().toInt();
    const bool affectsList =
        m_collections->currentData().toLongLong() > 0 || m_ratingFilter->currentData().toInt() > 0 ||
        m_labelFilter->currentData().toInt() != 0 || m_hideRejectedCheck->isChecked() ||
        sort == LATENT_SORT_RATING_DESC || sort == LATENT_SORT_RATING_ASC ||
        sort == LATENT_SORT_COLOR_LABEL;
    if (affectsList) {
        reloadGrid();
    } else {
        m_model->updateEntry(row, change);
    }
}

void MainWindow::keyPressEvent(QKeyEvent *event) {
    // Get the currently selected photo
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        QMainWindow::keyPressEvent(event);
        return;
    }
    
    const int row = selected.first().row();
    const PhotoEntry *entry = m_model->entryAt(row);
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
            cullingChanged(row, [](PhotoEntry &e) { e.colorLabel = blue; });
        }
    }
    else if (!shift && event->key() >= Qt::Key_0 && event->key() <= Qt::Key_5) {
        int rating = event->key() - Qt::Key_0;
        if (!m_core.setRating(photoId, rating, &error)) {
            setStatus(QStringLiteral("Failed to set rating: %1").arg(error));
        } else {
            cullingChanged(row, [rating](PhotoEntry &e) { e.rating = rating; });
        }
    }
    else if (event->key() >= Qt::Key_6 && event->key() <= Qt::Key_9) {
        int label = event->key() - Qt::Key_6 + 1;  // 6->1, 7->2, 8->3, 9->4
        if (!m_core.setColorLabel(photoId, label, &error)) {
            setStatus(QStringLiteral("Failed to set label: %1").arg(error));
        } else {
            cullingChanged(row, [label](PhotoEntry &e) { e.colorLabel = label; });
        }
    }
    // Pick/reject shortcuts
    else if (event->key() == Qt::Key_P) {
        // Toggle pick flag
        int newFlag = (entry->pickFlag == 1) ? 0 : 1;
        if (!m_core.setPickFlag(photoId, newFlag, &error)) {
            setStatus(QStringLiteral("Failed to set pick flag: %1").arg(error));
        } else {
            cullingChanged(row, [newFlag](PhotoEntry &e) { e.pickFlag = newFlag; });
        }
    }
    else if (event->key() == Qt::Key_X) {
        // Toggle reject flag
        int newFlag = (entry->pickFlag == -1) ? 0 : -1;
        if (!m_core.setPickFlag(photoId, newFlag, &error)) {
            setStatus(QStringLiteral("Failed to set reject flag: %1").arg(error));
        } else {
            cullingChanged(row, [newFlag](PhotoEntry &e) { e.pickFlag = newFlag; });
        }
    }
    else if (event->key() == Qt::Key_U) {
        // Unflag (clear pick/reject)
        if (!m_core.setPickFlag(photoId, 0, &error)) {
            setStatus(QStringLiteral("Failed to clear flag: %1").arg(error));
        } else {
            cullingChanged(row, [](PhotoEntry &e) { e.pickFlag = 0; });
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
    m_previewDebounce->setInterval(kPreviewIntervalMs);
    connect(m_previewDebounce, &QTimer::timeout, this, &MainWindow::onPreviewDebounce);

    m_refineTimer = new QTimer(this);
    m_refineTimer->setSingleShot(true);
    m_refineTimer->setInterval(kRefineDelayMs);
    connect(m_refineTimer, &QTimer::timeout, this, [this] {
        RenderJob full = m_lastJob;
        full.preview = false;
        full.refine = false;
        requestRender(full);
    });

    m_statusLabel = new QLabel(this);
    m_zoomLabel = new QLabel(QStringLiteral("—"), this);
    statusBar()->addWidget(m_statusLabel, 1);
    statusBar()->addPermanentWidget(m_zoomLabel);

    m_watcher = new QFutureWatcher<RenderOutcome>(this);
    connect(m_watcher, &QFutureWatcher<RenderOutcome>::finished, this,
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
    auto *searchDelay = new QTimer(this);
    searchDelay->setSingleShot(true);
    searchDelay->setInterval(kSearchDelayMs);
    connect(searchDelay, &QTimer::timeout, this, &MainWindow::reloadGrid);
    connect(m_searchField, &QLineEdit::textChanged, searchDelay, qOverload<>(&QTimer::start));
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

    QMenu *exportMenu = menuBar()->addMenu(QStringLiteral("E&xport"));
    exportMenu->addAction(QStringLiteral("Full-resolution &JPEG (sRGB)…"), this,
                          &MainWindow::onExportJpeg);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF &8-bit (sRGB)…"), this,
                          &MainWindow::onExportTiff8);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF 1&6-bit (sRGB)…"), this,
                          &MainWindow::onExportTiff16);
    exportMenu->addSeparator();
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
        stopRendering();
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
        if (m_activePhotoId != keepPhotoId) {
            // The library was reopened, so the panels and the view still need this photo.
            onSelectionChanged();
        }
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
    m_core = std::move(core);
    m_catalogPath = catalogPath;
    m_assetPath = assetPath;
    m_sessionFolder = LATENT_SESSION_CAPTURE;
    if (m_folderList) {
        m_folderList->setCurrentRow(0);
    }
    applyThreadPoolFromPrefs();
    m_activePhotoId.clear();
    stopRendering();
    resetBackgroundCores();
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

    ImportResult result;
    QString error;
    const bool ok = runWithProgress(
        tr("Importing photos…"),
        [&](Core &core) {
            return core.isSession() ? core.importIntoCapture(dir, cfg.verifyDecode, &result, &error)
                                    : core.importFolder(dir, cfg, &result, &error);
        },
        &error);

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

        // No handle may stay open on the files being swapped, including the ones kept by
        // the render worker and the grid. Closing waits for whatever they are doing.
        stopRendering();
        m_renderCore->close();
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
        resetBackgroundCores();

        if (!reopened) {
            showFatal(QStringLiteral("Could not reopen catalog after restore"), openErr);
            dialog.reject();
            return;
        }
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
    stopRendering();
    m_activePhotoId = nextPhotoId;
    showTileWhileRendering(index);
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
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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

void MainWindow::showTileWhileRendering(const QModelIndex &index) {
    const PhotoEntry *entry = m_model->entryAt(index.row());
    RenderedImage tile;
    if (entry == nullptr || !m_model->loadedTile(entry->id, &tile.image, &tile.provenance)) {
        // Never leave the previous photo up under the new selection.
        m_view->showMessage(QString());
        return;
    }
    const double scale = double(qMax(entry->width, entry->height)) /
                         qMax(1, qMax(tile.image.width(), tile.image.height()));
    m_view->setImage(tile, tile.image.size() * qMax(1.0, scale), entry->id);
}

void MainWindow::resetBackgroundCores() {
    // A job still running keeps the old handle alive until it returns.
    m_renderCore = std::make_shared<BackgroundCore>();
    m_model->setSource({m_catalogPath, m_assetPath, m_displayInfo.iccBytes});
}

void MainWindow::stopRendering() {
    m_previewDebounce->stop();
    m_refineTimer->stop();
    m_pendingJob.reset();
}

void MainWindow::renderSelected(bool previewQuality, bool useOverride) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_useOverride = useOverride;
    RenderJob job;
    job.photoId = m_activePhotoId;
    job.refine = !previewQuality;
    if (useOverride) {
        job.edits = m_overrideEdit;
    }
    requestRender(job);
}

void MainWindow::requestRender(const RenderJob &job) {
    m_refineTimer->stop();
    m_view->setBusy(true);
    if (m_watcher->isRunning()) {
        // One render at a time, and only the newest request waits for it.
        m_pendingJob = job;
        return;
    }
    m_pendingJob.reset();
    m_lastJob = job;

    const CoreTarget target{m_catalogPath, m_assetPath, m_displayInfo.iccBytes};
    const QString displaySource = m_displayInfo.sourceNote;
    m_watcher->setFuture(QtConcurrent::run([job, target, displaySource, worker = m_renderCore] {
        RenderOutcome out;
        out.job = job;
        LatentRenderRequest request = Core::defaultRequest(job.preview);
        if (job.edits) {
            request.edits_override = &*job.edits;
        }
        QElapsedTimer timer;
        timer.start();
        QString error;
        bool rendered = false;
        const bool opened = worker->run(target, &error, [&](Core &core) {
            rendered = core.render(job.photoId, request, &out.image, &error);
        });
        if (!opened || !rendered) {
            out.image = RenderedImage();
            out.image.provenance = QStringLiteral("render failed");
            out.image.report = QStringLiteral("Render failed: %1").arg(error);
            return out;
        }
        out.image.reduced = buildReducedCopies(out.image.image);
        if (job.preview) {
            out.image.provenance += QStringLiteral(" · half-resolution preview");
        }
        out.image.report = QStringLiteral("Shell-side wall clock for this render: %1 ms\n"
                                          "Active monitor: %2\n\n%3")
                               .arg(timer.elapsed())
                               .arg(displaySource, out.image.report);
        return out;
    }));
}

void MainWindow::onRenderFinished() {
    const RenderOutcome outcome = m_watcher->result();
    const RenderJob &job = outcome.job;
    const RenderedImage &result = outcome.image;

    // Start the waiting job before painting this one, so the two overlap.
    const bool superseded = m_pendingJob.has_value();
    if (superseded) {
        const RenderJob next = *m_pendingJob;
        requestRender(next);
    }
    if (job.photoId != m_activePhotoId) {
        if (!superseded) {
            m_view->setBusy(false);
        }
        return;
    }
    const bool refining = job.refine && !superseded && !result.image.isNull();
    if (refining) {
        m_refineTimer->start();
    } else if (!superseded) {
        m_view->setBusy(false);
    }

    if (result.image.isNull()) {
        m_view->showMessage(result.report.isEmpty() ? QStringLiteral("Render produced no image")
                                                    : result.report);
        m_report->setPlainText(result.report);
        setStatus(QStringLiteral("Render failed for %1").arg(m_activePhotoId));
        return;
    }

    m_view->setImage(result, result.image.size() * (job.preview ? 2 : 1), job.photoId);
    m_report->setPlainText(result.report);
    setStatus(QStringLiteral("%1 · %2×%3 · %4%5%6 · display: %7")
                  .arg(m_activePhotoId.left(12))
                  .arg(result.image.width())
                  .arg(result.image.height())
                  .arg(result.isLatentPipeline ? QStringLiteral("Latent pipeline render")
                                               : QStringLiteral("NOT a Latent render"))
                  .arg(refining ? QStringLiteral(" (preview, full resolution to follow)")
                                : QString())
                  .arg(job.edits ? QStringLiteral(" (preview of uncommitted adjustments)")
                                 : QString())
                  .arg(activeDisplaySummary()));
}

bool MainWindow::runWithProgress(const QString &text, const std::function<bool(Core &)> &job,
                                 QString *error) {
    const QString catalog = m_catalogPath;
    const QString assets = m_assetPath;
    const QByteArray icc = m_displayInfo.iccBytes;
    const bool session = m_core.isSession();

    BusyDialog dialog(text, this);
    QFutureWatcher<bool> watcher;
    connect(&watcher, &QFutureWatcher<bool>::finished, &dialog, &QDialog::accept);
    // The job gets its own handle: the window's one stays with the UI thread, which keeps
    // using it for the sync check while the dialog is up.
    watcher.setFuture(QtConcurrent::run([&] {
        Core core;
        const bool opened =
            session ? Core::openSession(QFileInfo(catalog).absolutePath(), icc, &core, error)
                    : Core::open(catalog, assets, icc, &core, error);
        return opened && job(core);
    }));
    dialog.exec();
    // The job borrows this function's locals, so never return before it is done.
    watcher.waitForFinished();
    return watcher.result();
}

void MainWindow::onZoomChanged(double zoom) {
    if (m_zoomLabel != nullptr) {
        m_zoomLabel->setText(QStringLiteral("%1%").arg(zoom * 100.0, 0, 'f', 0));
    }
}

void MainWindow::onEditStateChanged(const LatentEditState &state, bool committed) {
    if (!m_core.isValid() || m_activePhotoId.isEmpty()) {
        return;
    }
    m_overrideEdit = state;
    if (!committed) {
        // Drag: preview only. Nothing is written to the catalog.
        if (!m_previewDebounce->isActive()) {
            m_previewDebounce->start();
        }
        m_useOverride = true;
        return;
    }
    m_previewDebounce->stop();
    qint64 revision = 0;
    QString error;
    if (!m_core.setEdit(m_activePhotoId, state, m_storedEdit, &revision, &error)) {
        loadStoredEdit();
        renderSelected(false, false);
        setStatus(QStringLiteral("Could not save adjustments: %1").arg(error));
        return;
    }
    loadStoredEdit();
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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
    LatentEditState before = m_storedEdit;
    before.exposure_stops = 0.0f;
    before.temperature = 0.0f;
    before.tint = 0.0f;
    before.contrast = 0.0f;
    before.saturation = 0.0f;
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
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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

    LatentExportReport report{};
    QString error;
    const bool ok = runWithProgress(
        tr("Exporting %1…").arg(QFileInfo(dest).fileName()),
        [&](Core &core) {
            return core.exportImageWithMetadata(photoId, dest, formatCode, kExportJpegQuality,
                                                m_exportMetadataPolicy, &report, &error);
        },
        &error);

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
    resetBackgroundCores();  // the render worker reads its memory budget when it opens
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
    resetBackgroundCores();
    reloadGrid();
    setStatus(QStringLiteral("Cache cleared: %1 entr(ies), %2 bytes freed")
                  .arg(before.rows)
                  .arg(before.bytes));
}

void MainWindow::showFatal(const QString &what, const QString &detail) {
    QMessageBox::critical(nullptr, what,
                          QStringLiteral("%1.\n\n%2").arg(what, detail));
}

}  // namespace latent
