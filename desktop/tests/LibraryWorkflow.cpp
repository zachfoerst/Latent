// Offscreen Qt integration test with a disposable catalog and generated DNGs.
#include "MainWindow.h"
#include "PhotoListModel.h"
#include "PhotoView.h"
#include <QApplication>
#include <QComboBox>
#include <QDialogButtonBox>
#include <QFileDialog>
#include <QImageReader>
#include <QKeyEvent>
#include <QLineEdit>
#include <QListView>
#include <QMessageBox>
#include <QProcess>
#include <QPushButton>
#include <QElapsedTimer>
#include <QSlider>
#include <QTableWidget>
#include <QTemporaryDir>
#include <QThreadPool>
#include <QTimer>
#include <QTreeWidget>
#include <functional>

using namespace latent;
#define CHECK(test) do { if (!(test)) qFatal("Failed at line %d: %s", __LINE__, #test); } while (false)

static void saveFilter(MainWindow &window, bool create, const QString &text) {
    QTimer::singleShot(0, [=] {
        auto *dialog = QApplication::activeModalWidget();
        CHECK(dialog);
        auto *name = dialog->findChild<QLineEdit *>("collectionName");
        CHECK(name);
        if (create) name->setText("Favorites");
        else CHECK(name->text() == "Favorites");
        dialog->findChild<QLineEdit *>("collectionSearch")->setText(text);
        dialog->findChild<QDialogButtonBox *>()->button(QDialogButtonBox::Save)->click();
    });
    window.findChild<QPushButton *>(create ? "createCollection" : "editCollection")->click();
}

template <typename Condition>
static bool waitFor(Condition done) {
    QElapsedTimer timer;
    timer.start();
    while (!done()) {
        if (timer.elapsed() > 10000) return false;
        QApplication::processEvents(QEventLoop::AllEvents, 10);
    }
    return true;
}

/// Dragging a slider must update the picture during the drag, without blanking it or
/// moving it, and releasing must end on a full-resolution render.
static void checkDrag(MainWindow &window) {
    auto *view = window.findChild<PhotoView *>();
    CHECK(waitFor([&] { return view->hasImage() && !view->isBusy(); }));
    CHECK(!view->report().contains("half-res") && view->report().contains("Latent render"));
    view->zoomBy(2.0);
    const double zoom = view->zoom();
    auto *exposure = window.findChild<QSlider *>();
    CHECK(exposure && exposure->isEnabled());
    const QString before = view->report();
    exposure->setSliderDown(true);
    int value = 0;
    // The hand never rests, so this only ends if frames arrive in mid-drag.
    CHECK(waitFor([&] {
        exposure->setValue(value = value % 99 + 1);  // never 0, which reports no edit
        CHECK(view->hasImage());
        return view->report() != before;
    }));
    CHECK(view->report().contains("exposure"));
    exposure->setValue(50);
    exposure->setSliderDown(false);
    CHECK(waitFor([&] { return !view->isBusy(); }));
    CHECK(view->report().contains("exposure +0.50"));
    CHECK(qAbs(view->zoom() / zoom - 1.0) < 0.02);
}

/// Call `start` and answer the dialogs it opens: pick `path` in file dialogs, press
/// `button` in any other dialog that has it, and accept message boxes. Returns the text of
/// the last message box.
static QString runDialogs(const std::function<void()> &start, const QString &path,
                          const QString &button = {}) {
    QString message;
    bool pressed = false;
    // Queued: a click may open another dialog, and the timer cannot fire again to answer
    // it while its own handler is still running.
    const auto press = [](QAbstractButton *b) {
        QMetaObject::invokeMethod(b, "click", Qt::QueuedConnection);
    };
    QTimer driver;
    QObject::connect(&driver, &QTimer::timeout, [&] {
        auto *modal = QApplication::activeModalWidget();
        if (auto *box = qobject_cast<QMessageBox *>(modal)) {
            message = box->text();
            auto *yes = box->button(QMessageBox::Yes);
            press(yes ? yes : box->button(QMessageBox::Ok));
        } else if (auto *picker = qobject_cast<QFileDialog *>(modal)) {
            // selectFile() keeps the suggested name when the file does not exist yet.
            picker->findChild<QLineEdit *>("fileNameEdit")->setText(path);
            QMetaObject::invokeMethod(picker, "accept", Qt::QueuedConnection);
        } else if (modal && !button.isEmpty() && !pressed) {
            for (auto *table : modal->findChildren<QTableWidget *>()) table->selectRow(0);
            for (auto *b : modal->findChildren<QPushButton *>()) {
                if (b->text() == button) {
                    pressed = true;
                    press(b);
                    break;
                }
            }
        } else if (modal && pressed) {
            QMetaObject::invokeMethod(modal, "accept", Qt::QueuedConnection);
        }
    });
    driver.start(20);
    start();
    return message;
}

int main(int argc, char **argv) {
    QApplication::setAttribute(Qt::AA_DontUseNativeDialogs);
    QApplication app(argc, argv);
    CHECK(argc == 2);
    QTemporaryDir dir;
    CHECK(dir.isValid());
    const auto catalog = dir.filePath("test.latent");
    const auto assets = dir.filePath("assets");
    const auto photos = dir.filePath("photos");
    CHECK(QProcess::execute(QString::fromLocal8Bit(argv[1]), {"fixtures", photos, "--count", "1"}) == 0);
    auto files = QDir(photos).entryList({"*.dng"});
    CHECK(files.size() == 1);
    const auto copy = QDir(photos).filePath("identical-copy.dng");
    CHECK(QFile::copy(QDir(photos).filePath(files.first()), copy));
    QString error;
    Core core;
    CHECK(Core::open(catalog, assets, {}, &core, &error));
    ImportResult result;
    ImportConfig cfg;
    cfg.allowDuplicates = true;
    CHECK(core.importFolder(photos, cfg, &result, &error));
    CHECK(result.imported == 2);
    {
        MainWindow window(catalog, assets, {}, {});
        window.show();
        auto *grid = window.findChild<QListView *>("photoGrid");
        CHECK(grid && grid->model()->rowCount() == 2);
        grid->setCurrentIndex(grid->model()->index(1, 0));
        const auto selected = grid->currentIndex().data(PhotoIdRole);
        checkDrag(window);
        CHECK(waitFor([&] {
            return grid->currentIndex().data(ProvenanceRole).toString().contains("Latent render");
        }));
        int resets = 0;
        QObject::connect(grid->model(), &QAbstractItemModel::modelReset, &window, [&] { ++resets; });
        for (int key : {Qt::Key_1, Qt::Key_0}) {
            QKeyEvent event(QEvent::KeyPress, key, Qt::NoModifier);
            QApplication::sendEvent(&window, &event);
            CHECK(grid->currentIndex().data(PhotoIdRole) == selected);
            CHECK(grid->currentIndex().data(RatingRole).toInt() == key - Qt::Key_0);
        }
        QKeyEvent blue(QEvent::KeyPress, Qt::Key_0, Qt::ShiftModifier);
        QApplication::sendEvent(&window, &blue);
        CHECK(grid->currentIndex().data(ColorLabelRole).toInt() == 5);
        CHECK(resets == 0);  // rating a photo must not rebuild an unfiltered grid
        saveFilter(window, true, "identical-copy");
        CHECK(grid->model()->rowCount() == 1);
        CHECK(grid->currentIndex().data(PathRole).toString().endsWith("identical-copy.dng"));
    }
    QThreadPool::globalInstance()->waitForDone();
    MainWindow window(catalog, assets, {}, {});
    window.show();
    auto *combo = window.findChild<QComboBox *>("collections");
    auto *grid = window.findChild<QListView *>("photoGrid");
    CHECK(combo->count() == 2);
    combo->setCurrentIndex(1);
    CHECK(grid->model()->rowCount() == 1);
    saveFilter(window, false, ".dng");
    CHECK(grid->model()->rowCount() == 2);
    QTimer::singleShot(0, [] {
        auto *box = qobject_cast<QMessageBox *>(QApplication::activeModalWidget());
        CHECK(box);
        box->button(QMessageBox::Yes)->click();
    });
    window.findChild<QPushButton *>("deleteCollection")->click();
    CHECK(combo->count() == 1 && grid->model()->rowCount() == 2);
    QString keeper;
    QTimer::singleShot(0, [&] {
        auto *dialog = qobject_cast<QDialog *>(QApplication::activeModalWidget());
        auto *tree = dialog->findChild<QTreeWidget *>();
        CHECK(tree->topLevelItemCount() == 1);
        auto *item = tree->topLevelItem(0)->child(1);
        tree->setCurrentItem(item);
        keeper = item->data(0, Qt::UserRole).toString();
        auto *buttons = dialog->findChild<QDialogButtonBox *>();
        for (auto *button : buttons->buttons())
            if (buttons->buttonRole(button) == QDialogButtonBox::ActionRole) button->click();
        dialog->accept();
    });
    CHECK(QMetaObject::invokeMethod(&window, "reviewFiles", Q_ARG(bool, true)));
    CHECK(core.keeperState(keeper) == 1);
    const auto moved = dir.filePath("moved.dng");
    CHECK(QFile::rename(copy, moved));
    QTimer::singleShot(0, [&] {
        auto *dialog = QApplication::activeModalWidget();
        auto *tree = dialog->findChild<QTreeWidget *>();
        CHECK(tree->topLevelItemCount() == 1);
        tree->setCurrentItem(tree->topLevelItem(0));
        QTimer::singleShot(0, [&] {
            auto *picker = qobject_cast<QFileDialog *>(QApplication::activeModalWidget());
            CHECK(picker);
            picker->selectFile(moved);
            CHECK(QMetaObject::invokeMethod(picker, "accept"));
        });
        auto *buttons = dialog->findChild<QDialogButtonBox *>();
        for (auto *button : buttons->buttons())
            if (buttons->buttonRole(button) == QDialogButtonBox::ActionRole) button->click();
    });
    CHECK(QMetaObject::invokeMethod(&window, "reviewFiles", Q_ARG(bool, false)));
    bool found = false;
    for (const auto &entry : core.photos(LATENT_SORT_FILE_NAME))
        if (entry.fileName == "moved.dng" && entry.online) found = true;
    CHECK(found && QFile::exists(moved));

    // These run on worker threads with their own library handles.
    const auto slot = [&](const char *name) {
        return [&window, name] { CHECK(QMetaObject::invokeMethod(&window, name)); };
    };
    const auto exported = dir.filePath("out.jpg");
    const auto wrote = runDialogs(slot("onExportJpeg"), exported);
    if (!wrote.startsWith("Wrote " + exported)) qFatal("Export said: %s", qPrintable(wrote));
    CHECK(QImageReader(exported).canRead());
    CHECK(runDialogs(slot("onBackups"), {}, "Back Up Now").startsWith("Created verified backup"));
    runDialogs(slot("onBackups"), {}, "Restore Selected…");
    CHECK(grid->model()->rowCount() == 2);
    const auto more = dir.filePath("more");
    CHECK(QDir().mkpath(more) && QFile::copy(moved, more + "/third.dng"));
    runDialogs([&] { CHECK(QMetaObject::invokeMethod(&window, "importFolder", Q_ARG(bool, true))); },
               more);
    CHECK(grid->model()->rowCount() == 3);
    checkDrag(window);  // the restored library is live, with the photo active again
    QThreadPool::globalInstance()->waitForDone();
}
