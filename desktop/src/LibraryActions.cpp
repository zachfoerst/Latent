#include "MainWindow.h"

#include <QCheckBox>
#include <QComboBox>
#include <QDialog>
#include <QDialogButtonBox>
#include <QFileDialog>
#include <QFormLayout>
#include <QHeaderView>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QPushButton>
#include <QSignalBlocker>
#include <QTreeWidget>
#include <QVBoxLayout>

namespace latent {

void MainWindow::loadCollections(qint64 selected) {
    QString error;
    const auto items = m_core.collections(&error);
    {
        QSignalBlocker block(m_collections);
        m_collections->clear();
        m_collections->addItem(tr("All photos"), 0);
        for (const auto &c : items) {
            m_collections->addItem(QString::fromUtf8(c.name), qint64(c.collection_id));
            m_collections->setItemData(m_collections->count() - 1, c.sort_order, Qt::UserRole + 1);
        }
        // Trigger a single reload, even when editing a collection in place.
        m_collections->setCurrentIndex(-1);
    }
    m_collections->setCurrentIndex(qMax(0, m_collections->findData(selected)));
    if (!error.isEmpty()) QMessageBox::warning(this, tr("Cannot read collections"), error);
}

void MainWindow::editCollection(bool create) {
    const qint64 id = create ? 0 : m_collections->currentData().toLongLong();
    QDialog dialog(this);
    dialog.setWindowTitle(create ? tr("New smart collection") : tr("Edit smart collection"));
    dialog.setMinimumWidth(420);
    QFormLayout form(&dialog);
    QLineEdit name, search, keywords;
    name.setObjectName("collectionName");
    search.setObjectName("collectionSearch");
    keywords.setPlaceholderText(tr("Separate keywords with commas"));
    QComboBox rating, label, pick, sort;
    auto copyChoices = [](QComboBox *src, QComboBox &dst) {
        for (int i = 0; i < src->count(); ++i) dst.addItem(src->itemText(i), src->itemData(i));
        dst.setCurrentIndex(src->currentIndex());
    };
    copyChoices(m_ratingFilter, rating);
    copyChoices(m_labelFilter, label);
    copyChoices(m_sortCombo, sort);
    pick.addItem(tr("Any"), 2);
    pick.addItem(tr("Picked"), 1);
    pick.addItem(tr("Unflagged"), 0);
    pick.addItem(tr("Rejected"), -1);
    QCheckBox hide(tr("Hide rejected"));
    hide.setChecked(m_hideRejectedCheck->isChecked());
    search.setText(m_searchField->text());
    if (id) {
        const auto raw = m_core.collectionFilter(id);
        if (raw.isEmpty()) {
            QMessageBox::warning(this, tr("Cannot read collection"), lastError());
            return;
        }
        const auto f = QJsonDocument::fromJson(raw).object();
        name.setText(m_collections->currentText());
        search.setText(f["search_text"].toString());
        rating.setCurrentIndex(rating.findData(f["min_rating"].toInt()));
        const int color = f["color_label"].toInt(-1);
        label.setCurrentIndex(label.findData(color < 0 ? 0 : color == 0 ? -1 : color));
        pick.setCurrentIndex(pick.findData(f["pick_flag"].toInt(2)));
        hide.setChecked(f["exclude_rejected"].toBool());
        QStringList tags;
        for (const auto &tag : f["any_keyword"].toArray()) tags.append(tag.toString());
        keywords.setText(tags.join(", "));
        sort.setCurrentIndex(sort.findData(m_collections->currentData(Qt::UserRole + 1)));
    }
    form.addRow(tr("Name"), &name);
    form.addRow(tr("Search"), &search);
    form.addRow(tr("Minimum rating"), &rating);
    form.addRow(tr("Label"), &label);
    form.addRow(tr("Flag"), &pick);
    form.addRow(tr("Any keyword"), &keywords);
    form.addRow(&hide);
    form.addRow(tr("Sort by"), &sort);
    QDialogButtonBox buttons(QDialogButtonBox::Save | QDialogButtonBox::Cancel);
    form.addRow(&buttons);
    connect(&buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    connect(&buttons, &QDialogButtonBox::accepted, &dialog, [&] {
        QJsonObject f;
        if (rating.currentData().toInt()) f["min_rating"] = rating.currentData().toInt();
        const int color = label.currentData().toInt();
        if (color) f["color_label"] = qMax(0, color);
        if (pick.currentIndex()) f["pick_flag"] = pick.currentData().toInt();
        if (!search.text().trimmed().isEmpty()) f["search_text"] = search.text().trimmed();
        f["exclude_rejected"] = hide.isChecked();
        QJsonArray tags;
        for (const auto &tag : keywords.text().split(','))
            if (!tag.trimmed().isEmpty()) tags.append(tag.trimmed());
        f["any_keyword"] = tags;
        const auto saved = m_core.saveCollection(id, name.text().trimmed(),
            QJsonDocument(f).toJson(QJsonDocument::Compact), sort.currentData().toInt());
        if (saved < 0) {
            QMessageBox::warning(&dialog, tr("Cannot save collection"), lastError());
            return;
        }
        dialog.accept();
        loadCollections(saved);
    });
    dialog.exec();
}

void MainWindow::deleteCollection() {
    const auto id = m_collections->currentData().toLongLong();
    if (!id || QMessageBox::question(this, tr("Delete collection"),
        tr("Delete “%1”? All photos and edits will stay in the catalog.").arg(m_collections->currentText()),
        QMessageBox::Yes | QMessageBox::Cancel, QMessageBox::Cancel) != QMessageBox::Yes) return;
    if (!m_core.deleteCollection(id)) {
        QMessageBox::warning(this, tr("Cannot delete collection"), lastError());
        return;
    }
    loadCollections(0);
}

void MainWindow::reviewFiles(bool duplicates) {
    QString error;
    int checked, online, missing;
    if (!m_core.refreshAvailability(&checked, &online, &missing, &error)) {
        QMessageBox::warning(this, tr("Cannot check files"), error);
        return;
    }
    reloadGrid();
    QDialog dialog(this);
    dialog.setWindowTitle(duplicates ? tr("Review duplicates") : tr("Relink missing files"));
    dialog.resize(800, 440);
    QVBoxLayout layout(&dialog);
    layout.addWidget(new QLabel(duplicates
        ? tr("Select a preferred copy. All originals, catalog entries and edits are retained.")
        : tr("Select a missing original and locate its new path. Latent verifies the file contents.")));
    QTreeWidget tree;
    tree.setObjectName("reviewFiles");
    tree.setHeaderLabels({tr("File"), tr("Status"), tr("Path")});
    tree.header()->setSectionResizeMode(0, QHeaderView::ResizeToContents);
    tree.header()->setSectionResizeMode(1, QHeaderView::ResizeToContents);
    tree.setRootIsDecorated(duplicates);
    layout.addWidget(&tree);
    QDialogButtonBox buttons(QDialogButtonBox::Close);
    auto *action = buttons.addButton(duplicates ? tr("Set as keeper") : tr("Locate file…"),
                                     QDialogButtonBox::ActionRole);
    action->setEnabled(false);
    layout.addWidget(&buttons);
    connect(&buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    connect(&tree, &QTreeWidget::currentItemChanged, &dialog, [action](QTreeWidgetItem *item) {
        action->setEnabled(item && item->data(0, Qt::UserRole).isValid());
    });
    auto populate = [&] {
        tree.clear();
        action->setEnabled(false);
        const auto entries = m_core.photos(LATENT_SORT_FILE_NAME);
        auto add = [&](QTreeWidgetItem *parent, const PhotoEntry &p) {
            auto *item = new QTreeWidgetItem(parent);
            item->setText(0, p.fileName);
            const bool keeper = duplicates && m_core.keeperState(p.id) == 1;
            item->setText(1, (keeper ? tr("Keeper · ") : QString()) + (p.online ? tr("Online") : tr("Missing")));
            item->setText(2, p.path);
            item->setToolTip(2, p.path);
            item->setData(0, Qt::UserRole, p.id);
        };
        if (duplicates) {
            QHash<QString, PhotoEntry> byId;
            for (const auto &p : entries) byId.insert(p.id, p);
            for (const auto &ids : m_core.duplicates(&error)) {
                auto *group = new QTreeWidgetItem(&tree, {tr("%1 identical copies").arg(ids.size())});
                for (const auto &id : ids) if (byId.contains(id)) add(group, byId.value(id));
                group->setExpanded(true);
            }
        } else {
            for (const auto &p : entries) if (!p.online) add(tree.invisibleRootItem(), p);
        }
    };
    populate();
    if (!error.isEmpty() || tree.topLevelItemCount() == 0) {
        QMessageBox::information(this, dialog.windowTitle(), !error.isEmpty() ? error :
            duplicates ? tr("No duplicate groups. Use Library → Import Folder Including Duplicates to add copies.")
                       : tr("All originals are online."));
        return;
    }
    connect(action, &QPushButton::clicked, &dialog, [&] {
        const auto *item = tree.currentItem();
        if (!item) return;
        const QString id = item->data(0, Qt::UserRole).toString();
        if (duplicates) {
            if (!m_core.chooseKeeper(id)) {
                QMessageBox::warning(&dialog, tr("Cannot save keeper"), lastError());
                return;
            }
        } else {
            const auto path = QFileDialog::getOpenFileName(&dialog, tr("Locate %1").arg(item->text(0)));
            if (path.isEmpty()) return;
            if (!m_core.relink(id, path)) {
                QMessageBox::warning(&dialog, tr("Cannot relink photo"), lastError());
                return;
            }
            reloadGrid();
            if (id == m_activePhotoId) onSelectionChanged();
        }
        populate();
        if (!tree.topLevelItemCount()) dialog.accept();
    });
    dialog.exec();
}

} // namespace latent
