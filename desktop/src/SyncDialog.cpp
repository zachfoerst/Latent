#include "SyncDialog.h"

#include "LatentCore.h"

#include <QAbstractItemView>
#include <QDialog>
#include <QDialogButtonBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QInputDialog>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QPushButton>
#include <QTabWidget>
#include <QTableWidget>
#include <QVBoxLayout>

namespace latent {
namespace {

QString shortId(const QString &id) {
    return id.size() > 12 ? id.left(12) : id;
}

void fillPairings(QTableWidget *table, const QVector<SyncPairingEntry> &rows) {
    table->setRowCount(rows.size());
    for (int i = 0; i < rows.size(); ++i) {
        const auto &r = rows.at(i);
        table->setItem(i, 0, new QTableWidgetItem(QString::number(r.id)));
        table->setItem(i, 1, new QTableWidgetItem(r.deviceName));
        table->setItem(i, 2, new QTableWidgetItem(shortId(r.deviceId)));
        table->item(i, 0)->setData(Qt::UserRole, r.id);
    }
}

void fillDevices(QTableWidget *table, const QVector<SyncDeviceEntry> &rows) {
    table->setRowCount(rows.size());
    for (int i = 0; i < rows.size(); ++i) {
        const auto &r = rows.at(i);
        table->setItem(i, 0, new QTableWidgetItem(r.name));
        table->setItem(i, 1, new QTableWidgetItem(r.status));
        table->setItem(i, 2, new QTableWidgetItem(shortId(r.deviceId)));
        table->item(i, 0)->setData(Qt::UserRole, r.deviceId);
    }
}

void fillConflicts(QTableWidget *table, const QVector<SyncConflictEntry> &rows) {
    table->setRowCount(rows.size());
    for (int i = 0; i < rows.size(); ++i) {
        const auto &r = rows.at(i);
        table->setItem(i, 0, new QTableWidgetItem(QString::number(r.conflictId)));
        table->setItem(i, 1, new QTableWidgetItem(shortId(r.assetId)));
        table->setItem(i, 2, new QTableWidgetItem(r.field));
        table->setItem(i, 3, new QTableWidgetItem(r.serverValue));
        table->setItem(i, 4, new QTableWidgetItem(r.incomingValue));
        table->item(i, 0)->setData(Qt::UserRole, r.conflictId);
    }
}

void fillAssets(QTableWidget *table, const QVector<SyncAssetEntry> &rows) {
    table->setRowCount(rows.size());
    for (int i = 0; i < rows.size(); ++i) {
        const auto &r = rows.at(i);
        table->setItem(i, 0, new QTableWidgetItem(r.fileName));
        table->setItem(i, 1, new QTableWidgetItem(r.shared ? QStringLiteral("shared")
                                                           : QStringLiteral("unshared")));
        table->setItem(i, 2, new QTableWidgetItem(QString::number(r.revision)));
        table->setItem(i, 3, new QTableWidgetItem(shortId(r.assetId)));
        table->item(i, 0)->setData(Qt::UserRole, r.assetId);
    }
}

QTableWidget *makeTable(const QStringList &headers, QWidget *parent) {
    auto *table = new QTableWidget(0, headers.size(), parent);
    table->setHorizontalHeaderLabels(headers);
    table->horizontalHeader()->setSectionResizeMode(0, QHeaderView::Stretch);
    for (int c = 1; c < headers.size(); ++c) {
        table->horizontalHeader()->setSectionResizeMode(c, QHeaderView::ResizeToContents);
    }
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setSelectionMode(QAbstractItemView::SingleSelection);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    return table;
}

}  // namespace

void showSyncDialog(Core &core, const QStringList &selectedPhotoIds, QWidget *parent) {
    QDialog dialog(parent);
    dialog.setWindowTitle(QStringLiteral("Phone Sync"));
    dialog.resize(820, 560);
    auto *layout = new QVBoxLayout(&dialog);

    QString fpErr;
    const QString fingerprint = core.syncFingerprint(&fpErr);
    auto *fpLabel = new QLabel(
        fingerprint.isEmpty()
            ? QStringLiteral("Sync identity unavailable: %1").arg(fpErr)
            : QStringLiteral("This Mac fingerprint: %1").arg(fingerprint),
        &dialog);
    fpLabel->setTextInteractionFlags(Qt::TextSelectableByMouse);
    layout->addWidget(fpLabel);

    auto *tabs = new QTabWidget(&dialog);
    layout->addWidget(tabs, 1);

    // ---- Pairing ----
    auto *pairingPage = new QWidget(tabs);
    auto *pairingLayout = new QVBoxLayout(pairingPage);
    auto *pairingTable =
        makeTable({QStringLiteral("ID"), QStringLiteral("Device"), QStringLiteral("Device ID")},
                  pairingPage);
    pairingLayout->addWidget(pairingTable, 1);
    auto *pairingButtons = new QHBoxLayout();
    auto *approveBtn = new QPushButton(QStringLiteral("Approve…"), pairingPage);
    auto *denyBtn = new QPushButton(QStringLiteral("Deny"), pairingPage);
    auto *refreshPairingBtn = new QPushButton(QStringLiteral("Refresh"), pairingPage);
    pairingButtons->addWidget(approveBtn);
    pairingButtons->addWidget(denyBtn);
    pairingButtons->addStretch();
    pairingButtons->addWidget(refreshPairingBtn);
    pairingLayout->addLayout(pairingButtons);
    tabs->addTab(pairingPage, QStringLiteral("Pairing"));

    // ---- Devices ----
    auto *devicesPage = new QWidget(tabs);
    auto *devicesLayout = new QVBoxLayout(devicesPage);
    auto *devicesTable = makeTable(
        {QStringLiteral("Name"), QStringLiteral("Status"), QStringLiteral("Device ID")}, devicesPage);
    devicesLayout->addWidget(devicesTable, 1);
    auto *deviceButtons = new QHBoxLayout();
    auto *revokeBtn = new QPushButton(QStringLiteral("Revoke"), devicesPage);
    auto *refreshDevicesBtn = new QPushButton(QStringLiteral("Refresh"), devicesPage);
    deviceButtons->addWidget(revokeBtn);
    deviceButtons->addStretch();
    deviceButtons->addWidget(refreshDevicesBtn);
    devicesLayout->addLayout(deviceButtons);
    tabs->addTab(devicesPage, QStringLiteral("Devices"));

    // ---- Conflicts ----
    auto *conflictsPage = new QWidget(tabs);
    auto *conflictsLayout = new QVBoxLayout(conflictsPage);
    auto *conflictsTable = makeTable({QStringLiteral("ID"), QStringLiteral("Asset"),
                                      QStringLiteral("Field"), QStringLiteral("Mac"),
                                      QStringLiteral("Device")},
                                     conflictsPage);
    conflictsLayout->addWidget(conflictsTable, 1);
    auto *conflictButtons = new QHBoxLayout();
    auto *keepMacBtn = new QPushButton(QStringLiteral("Keep Mac"), conflictsPage);
    auto *takeDeviceBtn = new QPushButton(QStringLiteral("Take Device"), conflictsPage);
    auto *refreshConflictsBtn = new QPushButton(QStringLiteral("Refresh"), conflictsPage);
    conflictButtons->addWidget(keepMacBtn);
    conflictButtons->addWidget(takeDeviceBtn);
    conflictButtons->addStretch();
    conflictButtons->addWidget(refreshConflictsBtn);
    conflictsLayout->addLayout(conflictButtons);
    tabs->addTab(conflictsPage, QStringLiteral("Conflicts"));

    // ---- Shared ----
    auto *sharedPage = new QWidget(tabs);
    auto *sharedLayout = new QVBoxLayout(sharedPage);
    auto *shareHint = new QLabel(
        selectedPhotoIds.isEmpty()
            ? QStringLiteral("Select photos in the grid, then Share Selected.")
            : QStringLiteral("%1 photo(s) selected in the grid.").arg(selectedPhotoIds.size()),
        sharedPage);
    sharedLayout->addWidget(shareHint);
    auto *assetsTable = makeTable({QStringLiteral("File"), QStringLiteral("State"),
                                   QStringLiteral("Rev"), QStringLiteral("Asset ID")},
                                  sharedPage);
    sharedLayout->addWidget(assetsTable, 1);
    auto *shareButtons = new QHBoxLayout();
    auto *shareSelectedBtn = new QPushButton(QStringLiteral("Share Selected"), sharedPage);
    shareSelectedBtn->setEnabled(!selectedPhotoIds.isEmpty());
    auto *unshareBtn = new QPushButton(QStringLiteral("Unshare"), sharedPage);
    auto *refreshAssetsBtn = new QPushButton(QStringLiteral("Refresh"), sharedPage);
    shareButtons->addWidget(shareSelectedBtn);
    shareButtons->addWidget(unshareBtn);
    shareButtons->addStretch();
    shareButtons->addWidget(refreshAssetsBtn);
    sharedLayout->addLayout(shareButtons);
    tabs->addTab(sharedPage, QStringLiteral("Shared"));

    auto reloadPairing = [&]() {
        QString err;
        fillPairings(pairingTable, core.syncPending(&err));
        if (!err.isEmpty() && pairingTable->rowCount() == 0) {
            QMessageBox::warning(&dialog, QStringLiteral("Pairing"), err);
        }
    };
    auto reloadDevices = [&]() {
        QString err;
        fillDevices(devicesTable, core.syncDevices(&err));
        if (!err.isEmpty() && devicesTable->rowCount() == 0) {
            QMessageBox::warning(&dialog, QStringLiteral("Devices"), err);
        }
    };
    auto reloadConflicts = [&]() {
        QString err;
        fillConflicts(conflictsTable, core.syncConflicts(true, &err));
        if (!err.isEmpty() && conflictsTable->rowCount() == 0) {
            QMessageBox::warning(&dialog, QStringLiteral("Conflicts"), err);
        }
    };
    auto reloadAssets = [&]() {
        QString err;
        fillAssets(assetsTable, core.syncAssets(&err));
        if (!err.isEmpty() && assetsTable->rowCount() == 0) {
            QMessageBox::warning(&dialog, QStringLiteral("Shared"), err);
        }
    };

    QObject::connect(refreshPairingBtn, &QPushButton::clicked, &dialog, reloadPairing);
    QObject::connect(refreshDevicesBtn, &QPushButton::clicked, &dialog, reloadDevices);
    QObject::connect(refreshConflictsBtn, &QPushButton::clicked, &dialog, reloadConflicts);
    QObject::connect(refreshAssetsBtn, &QPushButton::clicked, &dialog, reloadAssets);

    QObject::connect(approveBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = pairingTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const qint64 id = pairingTable->item(items.first()->row(), 0)->data(Qt::UserRole).toLongLong();
        bool ok = false;
        const QString code = QInputDialog::getText(
            &dialog, QStringLiteral("Approve Pairing"),
            QStringLiteral("Enter the six-digit code shown on the iPhone:"), QLineEdit::Normal,
            QString(), &ok);
        if (!ok || code.trimmed().isEmpty()) {
            return;
        }
        QString err;
        if (!core.syncApprove(id, code.trimmed(), &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Approve Failed"), err);
            return;
        }
        reloadPairing();
        reloadDevices();
    });

    QObject::connect(denyBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = pairingTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const qint64 id = pairingTable->item(items.first()->row(), 0)->data(Qt::UserRole).toLongLong();
        QString err;
        if (!core.syncDeny(id, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Deny Failed"), err);
            return;
        }
        reloadPairing();
    });

    QObject::connect(revokeBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = devicesTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const QString deviceId =
            devicesTable->item(items.first()->row(), 0)->data(Qt::UserRole).toString();
        if (QMessageBox::question(&dialog, QStringLiteral("Revoke Device"),
                                  QStringLiteral("Revoke device %1?").arg(shortId(deviceId)))
            != QMessageBox::Yes) {
            return;
        }
        QString err;
        if (!core.syncRevoke(deviceId, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Revoke Failed"), err);
            return;
        }
        reloadDevices();
    });

    QObject::connect(keepMacBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = conflictsTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const qint64 id =
            conflictsTable->item(items.first()->row(), 0)->data(Qt::UserRole).toLongLong();
        QString err;
        if (!core.syncResolve(id, false, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Resolve Failed"), err);
            return;
        }
        reloadConflicts();
    });

    QObject::connect(takeDeviceBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = conflictsTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const qint64 id =
            conflictsTable->item(items.first()->row(), 0)->data(Qt::UserRole).toLongLong();
        QString err;
        if (!core.syncResolve(id, true, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Resolve Failed"), err);
            return;
        }
        reloadConflicts();
    });

    QObject::connect(shareSelectedBtn, &QPushButton::clicked, &dialog, [&]() {
        int ok = 0;
        int failed = 0;
        QString lastErr;
        for (const QString &id : selectedPhotoIds) {
            QString err;
            if (core.syncShare(id, &err)) {
                ++ok;
            } else {
                ++failed;
                lastErr = err;
            }
        }
        if (failed > 0) {
            QMessageBox::warning(
                &dialog, QStringLiteral("Share"),
                QStringLiteral("Shared %1, failed %2.\n%3").arg(ok).arg(failed).arg(lastErr));
        }
        reloadAssets();
    });

    QObject::connect(unshareBtn, &QPushButton::clicked, &dialog, [&]() {
        const auto items = assetsTable->selectedItems();
        if (items.isEmpty()) {
            return;
        }
        const QString assetId =
            assetsTable->item(items.first()->row(), 0)->data(Qt::UserRole).toString();
        QString err;
        if (!core.syncUnshare(assetId, &err)) {
            QMessageBox::warning(&dialog, QStringLiteral("Unshare Failed"), err);
            return;
        }
        reloadAssets();
    });

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Close, &dialog);
    QObject::connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    layout->addWidget(buttons);

    reloadPairing();
    reloadDevices();
    reloadConflicts();
    reloadAssets();
    dialog.exec();
}

}  // namespace latent
