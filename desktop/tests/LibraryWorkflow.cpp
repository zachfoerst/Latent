// Offscreen Qt integration test with a disposable catalog and generated DNGs.
#include "MainWindow.h"
#include "PhotoListModel.h"
#include <QApplication>
#include <QComboBox>
#include <QDialogButtonBox>
#include <QFileDialog>
#include <QKeyEvent>
#include <QLineEdit>
#include <QListView>
#include <QMessageBox>
#include <QProcess>
#include <QPushButton>
#include <QTemporaryDir>
#include <QThreadPool>
#include <QTimer>
#include <QTreeWidget>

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
        for (int key : {Qt::Key_1, Qt::Key_0}) {
            QKeyEvent event(QEvent::KeyPress, key, Qt::NoModifier);
            QApplication::sendEvent(&window, &event);
            CHECK(grid->currentIndex().data(PhotoIdRole) == selected);
            CHECK(grid->currentIndex().data(RatingRole).toInt() == key - Qt::Key_0);
        }
        QKeyEvent blue(QEvent::KeyPress, Qt::Key_0, Qt::ShiftModifier);
        QApplication::sendEvent(&window, &blue);
        CHECK(grid->currentIndex().data(ColorLabelRole).toInt() == 5);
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
    QThreadPool::globalInstance()->waitForDone();
}
