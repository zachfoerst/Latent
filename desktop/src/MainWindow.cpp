#include "MainWindow.h"

#include <QAbstractItemView>
#include <QApplication>
#include <QCheckBox>
#include <QComboBox>
#include <QDialog>
#include <QDialogButtonBox>
#include <QDir>
#include <QDockWidget>
#include <QElapsedTimer>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QHBoxLayout>
#include <QItemSelectionModel>
#include <QKeyEvent>
#include <QKeySequence>
#include <QLabel>
#include <QLineEdit>
#include <QListView>
#include <QMenu>
#include <QMenuBar>
#include <QMessageBox>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QSignalBlocker>
#include <QSpinBox>
#include <QSplitter>
#include <QStatusBar>
#include <QTimer>
#include <QtConcurrent>

#include "EditPanel.h"
#include "PhotoListModel.h"
#include "PhotoView.h"

namespace latent {

namespace {
// A slider drag emits a change per tick; rendering per tick would queue dozens of 44 MP
// decodes. Coalesce them: the last change within this window is the one that renders.
constexpr int kPreviewDebounceMs = 70;
constexpr int kExportJpegQuality = 90;
}  // namespace

MainWindow::MainWindow(const QString &catalogPath, const QString &assetDir,
                       const QByteArray &displayIcc, const QString &displayIccNote,
                       QWidget *parent)
    : QMainWindow(parent),
      m_catalogPath(catalogPath),
      m_assetPath(assetDir),
      m_displayIccNote(displayIccNote),
      m_displayIccSnapshot(displayIcc) {
    QString error;
    if (!Core::open(catalogPath, assetDir, displayIcc, &m_core, &error)) {
        showFatal(QStringLiteral("Could not open the Latent catalog"), error);
        return;
    }

    buildUi();
    buildActions();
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
    reloadGrid();

    setWindowTitle(QStringLiteral("Latent — %1").arg(versionString()));
    setStatus(QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                  .arg(m_catalogPath)
                  .arg(m_model->rowCount())
                  .arg(m_core.displayProfileLabel()));
}

MainWindow::~MainWindow() = default;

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
    m_searchField->setPlaceholderText(QStringLiteral("Search filename, camera, keywords…"));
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
    m_grid->setSelectionMode(QAbstractItemView::SingleSelection);
    m_grid->setWordWrap(true);
    m_grid->setHorizontalScrollBarPolicy(Qt::ScrollBarAlwaysOff);
    splitter->addWidget(m_grid);

    m_view = new PhotoView(splitter);
    splitter->addWidget(m_view);
    splitter->setStretchFactor(0, 0);
    splitter->setStretchFactor(1, 1);
    splitter->setSizes({320, 900});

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

    m_previewDebounce = new QTimer(this);
    m_previewDebounce->setSingleShot(true);
    m_previewDebounce->setInterval(kPreviewDebounceMs);
    connect(m_previewDebounce, &QTimer::timeout, this, &MainWindow::onPreviewDebounce);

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

    // Filter bar signals
    connect(m_sortCombo, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_ratingFilter, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_labelFilter, &QComboBox::currentIndexChanged, this, &MainWindow::reloadGrid);
    connect(m_hideRejectedCheck, &QCheckBox::toggled, this, &MainWindow::reloadGrid);
    connect(m_searchField, &QLineEdit::textChanged, this, &MainWindow::reloadGrid);
}

void MainWindow::buildActions() {
    QMenu *file = menuBar()->addMenu(QStringLiteral("&File"));
    file->addAction(QStringLiteral("&Import Folder…"), this, &MainWindow::onImportFolder)
        ->setShortcut(QKeySequence::Open);
    file->addAction(QStringLiteral("&Refresh Availability"), this,
                    &MainWindow::onRefreshAvailability);
    file->addSeparator();
    file->addAction(QStringLiteral("&Quit"), qApp, &QApplication::quit)->setShortcut(
        QKeySequence::Quit);

    QMenu *library = menuBar()->addMenu(tr("&Library"));
    library->addAction(tr("Import Folder Including Duplicates…"), this, [this] { importFolder(true); });
    library->addAction(tr("Review Duplicates…"), this, [this] { reviewFiles(true); });
    library->addAction(tr("Relink Missing Files…"), this, [this] { reviewFiles(false); });

    QMenu *edit = menuBar()->addMenu(QStringLiteral("&Edit"));
    edit->addAction(QStringLiteral("&Undo"), this, &MainWindow::onUndo)
        ->setShortcut(QKeySequence::Undo);
    edit->addAction(QStringLiteral("&Redo"), this, &MainWindow::onRedo)
        ->setShortcut(QKeySequence::Redo);
    edit->addSeparator();
    edit->addAction(QStringLiteral("Re&set Adjustments"), this, &MainWindow::onResetEdit);

    QMenu *exportMenu = menuBar()->addMenu(QStringLiteral("E&xport"));
    exportMenu->addAction(QStringLiteral("Full-resolution &JPEG (sRGB)…"), this,
                          &MainWindow::onExportJpeg);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF &8-bit (sRGB)…"), this,
                          &MainWindow::onExportTiff8);
    exportMenu->addAction(QStringLiteral("Full-resolution TIFF 1&6-bit (sRGB)…"), this,
                          &MainWindow::onExportTiff16);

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
                     m_core.displayProfileLabel().toHtmlEscaped(),
                     m_displayIccNote.toHtmlEscaped()));
    });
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
    const int count = m_model->rowCount();
    setStatus(QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                  .arg(m_catalogPath)
                  .arg(count)
                  .arg(m_core.displayProfileLabel()));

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

void MainWindow::onImportFolder() {
    importFolder(false);
}

void MainWindow::importFolder(bool allowDuplicates) {
    if (!m_core.isValid()) {
        return;
    }
    const QString dir = QFileDialog::getExistingDirectory(
        this, allowDuplicates ? tr("Import distinct paths including identical copies") : tr("Import a folder of RAW files (added in place)"));
    if (dir.isEmpty()) {
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    ImportResult result;
    QString error;
    const bool ok = m_core.importFolder(dir, /*verifyDecode=*/true, &result, &error, allowDuplicates);
    QApplication::restoreOverrideCursor();

    if (!ok) {
        QMessageBox::warning(this, QStringLiteral("Import failed"), error);
        return;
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
            }
            detail += QStringLiteral("\n  [%1] %2\n      %3")
                          .arg(QString::fromLatin1(kind), result.problems.at(i).first,
                               result.problems.at(i).second);
        }
    }
    detail += QStringLiteral(
        "\n\nOriginals were opened read-only. Nothing was moved, renamed or rewritten.");

    QMessageBox box(QMessageBox::Information, QStringLiteral("Import complete"), detail,
                    QMessageBox::Ok, this);
    box.setTextInteractionFlags(Qt::TextSelectableByMouse);
    box.exec();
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
    QMessageBox box(QMessageBox::Information, QStringLiteral("Diagnostics"),
                    m_core.diagnostics(), QMessageBox::Ok, this);
    box.setTextInteractionFlags(Qt::TextSelectableByMouse);
    box.exec();
}

void MainWindow::onSelectionChanged() {
    const QModelIndexList selected = m_grid->selectionModel()->selectedIndexes();
    if (selected.isEmpty()) {
        return;
    }
    m_previewDebounce->stop();
    const QModelIndex index = selected.first();
    m_activePhotoId = index.data(PhotoIdRole).toString();
    m_panel->setAsShotKelvin(m_core.asShotKelvin(m_activePhotoId));
    const QString provenance = index.data(ProvenanceRole).toString();
    m_report->setPlainText(QStringLiteral("Grid tile provenance: %1\n\n%2")
                               .arg(provenance,
                                    QStringLiteral("Decoding the original through the full "
                                                   "pipeline; the report will replace this…")));
    m_view->setCropMode(false);
    m_panel->setCropModeChecked(false);
    loadStoredEdit();
    renderSelected(/*previewQuality=*/false, /*useOverride=*/false);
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
    m_view->setBusy(true);

    // The worker opens its own Core: the library handle owns a SQLite connection and an
    // lcms transform, neither of which may be used from two threads at once. The override
    // state is captured by value so the pointer handed to the C ABI stays valid for the
    // whole render.
    const QString catalog = m_catalogPath;
    const QString assets = m_assetPath;
    const QByteArray icc = m_displayIccSnapshot;
    const LatentRenderRequest base = Core::defaultRequest(previewQuality);
    const QString photoId = m_activePhotoId;
    const LatentEditState overrideEdit = m_overrideEdit;
    const bool applyOverride = useOverride;

    m_watcher->setFuture(QtConcurrent::run(
        [catalog, assets, icc, photoId, base, overrideEdit, applyOverride]() {
            RenderedImage out;
            Core worker;
            QString error;
            if (!Core::open(catalog, assets, icc, &worker, &error)) {
                out.provenance = QStringLiteral("render failed");
                out.report =
                    QStringLiteral("Could not open a worker catalog handle: %1").arg(error);
                return out;
            }
            LatentRenderRequest request = base;
            if (applyOverride) {
                request.edits_override = &overrideEdit;
            }
            QElapsedTimer timer;
            timer.start();
            if (!worker.render(photoId, request, &out, &error)) {
                out.provenance = QStringLiteral("render failed");
                out.report = QStringLiteral("Render failed: %1").arg(error);
                return out;
            }
            out.report = QStringLiteral("Shell-side wall clock for this render: %1 ms\n\n%2")
                             .arg(timer.elapsed())
                             .arg(out.report);
            return out;
        }));
}

void MainWindow::onRenderFinished() {
    m_view->setBusy(false);
    if (m_activePhotoId.isEmpty() || m_watcher->future().isCanceled()) return;
    const RenderedImage result = m_watcher->result();

    if (result.image.isNull()) {
        m_view->showMessage(result.report.isEmpty() ? QStringLiteral("Render produced no image")
                                                    : result.report);
        m_report->setPlainText(result.report);
        setStatus(QStringLiteral("Render failed for %1").arg(m_activePhotoId));
        return;
    }

    m_view->setImage(result.image, result.provenance, result.report);
    m_report->setPlainText(result.report);
    setStatus(QStringLiteral("%1 · %2×%3 · %4%5 · display: %6")
                  .arg(m_activePhotoId.left(12))
                  .arg(result.image.width())
                  .arg(result.image.height())
                  .arg(result.isLatentPipeline ? QStringLiteral("Latent pipeline render")
                                               : QStringLiteral("NOT a Latent render"))
                  .arg(m_useOverride ? QStringLiteral(" (preview of uncommitted adjustments)")
                                     : QString())
                  .arg(m_core.displayProfileLabel()));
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
        // Drag: preview only, and only after the hand settles, so a sweep across a slider
        // does not queue one 44 MP decode per tick. Nothing is written to the catalog.
        m_previewDebounce->start();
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

    QApplication::setOverrideCursor(Qt::BusyCursor);
    LatentExportReport report{};
    QString error;
    const bool ok =
        m_core.exportImage(photoId, dest, formatCode, kExportJpegQuality, &report, &error);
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
    form->addRow(QStringLiteral("Decode memory budget:"), memory);
    form->addRow(QStringLiteral("Thumbnail longest edge:"), edge);
    form->addRow(QStringLiteral("Thumbnail JPEG quality:"), quality);
    form->addRow(QString(), renderThumbs);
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
    if (!m_core.setPreferences(next, &error)) {
        QMessageBox::warning(this, QStringLiteral("Preferences"),
                             QStringLiteral("Could not save preferences: %1").arg(error));
        return;
    }
    setStatus(QStringLiteral("Preferences saved"));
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

}  // namespace latent
