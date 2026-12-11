#include "MainWindow.h"

#include <QAbstractItemView>
#include <QApplication>
#include <QDateTime>
#include <QDockWidget>
#include <QElapsedTimer>
#include <QFileDialog>
#include <QHBoxLayout>
#include <QItemSelectionModel>
#include <QKeySequence>
#include <QLabel>
#include <QListView>
#include <QMenu>
#include <QMenuBar>
#include <QMessageBox>
#include <QPlainTextEdit>
#include <QScrollBar>
#include <QSplitter>
#include <QStatusBar>
#include <QtConcurrent>

#include "PhotoListModel.h"
#include "PhotoView.h"

namespace latent {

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
    reloadGrid();

    setWindowTitle(QStringLiteral("Latent — %1").arg(versionString()));
    setStatus(QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                  .arg(m_catalogPath)
                  .arg(m_model->rowCount())
                  .arg(m_core.displayProfileLabel()));
}

MainWindow::~MainWindow() = default;

void MainWindow::buildUi() {
    auto *central = new QWidget(this);
    auto *layout = new QHBoxLayout(central);
    layout->setContentsMargins(0, 0, 0, 0);

    auto *splitter = new QSplitter(Qt::Horizontal, central);

    m_model = new PhotoListModel(this);
    m_grid = new QListView(splitter);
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

    layout->addWidget(splitter);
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

    QMenu *view = menuBar()->addMenu(QStringLiteral("&View"));
    view->addAction(QStringLiteral("&Fit"), m_view, &PhotoView::zoomToFit)
        ->setShortcut(QKeySequence(QStringLiteral("0")));
    view->addAction(QStringLiteral("&100%"), m_view, &PhotoView::zoomActual)
        ->setShortcut(QKeySequence(QStringLiteral("1")));
    view->addAction(QStringLiteral("Zoom &In"), m_view, [this] { m_view->zoomBy(1.25); })
        ->setShortcut(QKeySequence::ZoomIn);
    view->addAction(QStringLiteral("Zoom &Out"), m_view, [this] { m_view->zoomBy(1.0 / 1.25); })
        ->setShortcut(QKeySequence::ZoomOut);
    view->addSeparator();
    QAction *reportAction = m_reportDock->toggleViewAction();
    reportAction->setText(QStringLiteral("&Render Report Panel"));
    view->addAction(reportAction);

    QMenu *help = menuBar()->addMenu(QStringLiteral("&Help"));
    help->addAction(QStringLiteral("&Diagnostics…"), this, &MainWindow::onShowDiagnostics);
    help->addAction(QStringLiteral("&About Latent"), this, [this] {
        QMessageBox::about(
            this, QStringLiteral("About Latent"),
            QStringLiteral(
                "<p><b>Latent</b> — phase 1 (Foundation).</p>"
                "<p>%1</p>"
                "<p>Offline-first: no account, no network access, no telemetry. Originals "
                "are opened read-only and are never modified, moved or renamed.</p>"
                "<p>Display profile: %2<br/>%3</p>")
                .arg(m_core.diagnostics().toHtmlEscaped().replace('\n', "<br/>"),
                     m_core.displayProfileLabel().toHtmlEscaped(),
                     m_displayIccNote.toHtmlEscaped()));
    });
}

void MainWindow::reloadGrid() {
    m_model->reload(&m_core, LATENT_SORT_FILE_NAME);
    const int count = m_model->rowCount();
    setStatus(QStringLiteral("Catalog: %1 · %2 photo(s) · display: %3")
                  .arg(m_catalogPath)
                  .arg(count)
                  .arg(m_core.displayProfileLabel()));

    if (count == 0) {
        m_view->showMessage(
            QStringLiteral("This catalog is empty.\n\nUse File → Import Folder… to add RAW "
                           "files in place. Originals are opened read-only and are never "
                           "moved, renamed or rewritten."));
        m_report->setPlainText(
            QStringLiteral("Nothing selected.\n\n%1").arg(m_core.diagnostics()));
        return;
    }

    // Open on something rather than an empty pane: the point of this milestone is that
    // selecting a photo produces a real decode, so make the first one visible on launch.
    if (!m_grid->selectionModel()->hasSelection()) {
        const QModelIndex first = m_model->index(0, 0);
        m_grid->setCurrentIndex(first);
        m_grid->scrollTo(first);
        onSelectionChanged();
    }
}

void MainWindow::setStatus(const QString &text) {
    if (m_statusLabel != nullptr) {
        m_statusLabel->setText(text);
    }
}

void MainWindow::onImportFolder() {
    if (!m_core.isValid()) {
        return;
    }
    const QString dir = QFileDialog::getExistingDirectory(
        this, QStringLiteral("Import a folder of RAW files (added in place)"));
    if (dir.isEmpty()) {
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    ImportResult result;
    QString error;
    const bool ok = m_core.importFolder(dir, /*verifyDecode=*/true, &result, &error);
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
    const QModelIndex index = selected.first();
    const QString id = index.data(PhotoIdRole).toString();
    const QString provenance = index.data(ProvenanceRole).toString();
    m_report->setPlainText(QStringLiteral("Grid tile provenance: %1\n\n%2")
                               .arg(provenance,
                                    QStringLiteral("Decoding the original through the full "
                                                   "pipeline; the report will replace this…")));
    renderSelected(/*previewQuality=*/false);
}

void MainWindow::renderSelected(bool previewQuality) {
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

    const int generation = ++m_renderGeneration;
    m_activeGeneration = generation;
    m_view->setBusy(true);

    // The worker opens its own Core: the library handle owns a SQLite connection and an
    // lcms transform, neither of which may be used from two threads at once.
    const QString catalog = m_catalogPath;
    const QString assets = m_assetPath;
    const QByteArray icc = m_displayIccSnapshot;
    const LatentRenderRequest request = Core::defaultRequest(previewQuality);
    const QString photoId = m_activePhotoId;

    m_watcher->setFuture(QtConcurrent::run([catalog, assets, icc, photoId, request]() {
        RenderedImage out;
        Core worker;
        QString error;
        if (!Core::open(catalog, assets, icc, &worker, &error)) {
            out.provenance = QStringLiteral("render failed");
            out.report = QStringLiteral("Could not open a worker catalog handle: %1").arg(error);
            return out;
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
    const RenderedImage result = m_watcher->result();
    if (m_watcher->future().isCanceled()) {
        return;
    }
    m_view->setBusy(false);

    if (result.image.isNull()) {
        m_view->showMessage(result.report.isEmpty() ? QStringLiteral("Render produced no image")
                                                    : result.report);
        m_report->setPlainText(result.report);
        setStatus(QStringLiteral("Render failed for %1").arg(m_activePhotoId));
        return;
    }

    m_view->setImage(result.image, result.provenance, result.report);
    m_report->setPlainText(result.report);
    setStatus(QStringLiteral("%1 · %2×%3 · %4 · display: %5")
                  .arg(m_activePhotoId.left(12))
                  .arg(result.image.width())
                  .arg(result.image.height())
                  .arg(result.isLatentPipeline ? QStringLiteral("Latent pipeline render")
                                               : QStringLiteral("NOT a Latent render"))
                  .arg(m_core.displayProfileLabel()));
}

void MainWindow::onZoomChanged(double zoom) {
    if (m_zoomLabel != nullptr) {
        m_zoomLabel->setText(QStringLiteral("%1%").arg(zoom * 100.0, 0, 'f', 0));
    }
}

void MainWindow::showFatal(const QString &what, const QString &detail) {
    QMessageBox::critical(nullptr, what,
                          QStringLiteral("%1.\n\n%2").arg(what, detail));
}

}  // namespace latent
