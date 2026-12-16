#include "MainWindow.h"
#include "PhotoListModel.h"

#include <QAbstractItemView>
#include <QApplication>
#include <QDialog>
#include <QDialogButtonBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QLabel>
#include <QLineEdit>
#include <QListView>
#include <QMessageBox>
#include <QProgressDialog>
#include <QPushButton>
#include <QTableWidget>
#include <QVBoxLayout>

namespace latent {
namespace {

QString fixed(const char *buf, int maxLen) {
    int n = 0;
    while (n < maxLen && buf[n] != '\0') ++n;
    return QString::fromUtf8(buf, n);
}

}  // namespace

void MainWindow::shareSelectedPhotos() {
    const QModelIndexList sel = m_grid->selectionModel()->selectedIndexes();
    if (sel.isEmpty()) {
        QMessageBox::information(this, tr("Share with iPhone"),
                                 tr("Select one or more photos to share."));
        return;
    }
    QProgressDialog progress(tr("Building smart previews…"), tr("Cancel"), 0, sel.size(), this);
    progress.setWindowModality(Qt::WindowModal);
    progress.setMinimumDuration(0);
    int ok = 0;
    int failed = 0;
    QString lastErr;
    for (int i = 0; i < sel.size(); ++i) {
        if (progress.wasCanceled()) break;
        progress.setValue(i);
        QApplication::processEvents();
        const QString id = sel[i].data(PhotoIdRole).toString();
        LatentShareReport report{};
        QString error;
        if (m_core.sharePhoto(id, &report, &error)) {
            ++ok;
        } else {
            ++failed;
            lastErr = error;
        }
    }
    progress.setValue(sel.size());
    if (failed == 0) {
        setStatus(tr("Shared %1 photo(s) with paired devices").arg(ok));
    } else {
        QMessageBox::warning(this, tr("Share with iPhone"),
                             tr("Shared %1 of %2. Last error: %3")
                                 .arg(ok)
                                 .arg(sel.size())
                                 .arg(lastErr));
    }
}

void MainWindow::unshareSelectedPhotos() {
    const QModelIndexList sel = m_grid->selectionModel()->selectedIndexes();
    if (sel.isEmpty()) {
        QMessageBox::information(this, tr("Stop Sharing"),
                                 tr("Select one or more shared photos."));
        return;
    }
    int ok = 0;
    QString lastErr;
    for (const QModelIndex &idx : sel) {
        QString error;
        if (m_core.unsharePhoto(idx.data(PhotoIdRole).toString(), &error)) ++ok;
        else lastErr = error;
    }
    if (ok == sel.size()) {
        setStatus(tr("Stopped sharing %1 photo(s)").arg(ok));
    } else {
        QMessageBox::warning(this, tr("Stop Sharing"),
                             tr("Unshared %1 of %2. Last error: %3")
                                 .arg(ok)
                                 .arg(sel.size())
                                 .arg(lastErr));
    }
}

void MainWindow::showPairingDialog() {
    QDialog dialog(this);
    dialog.setWindowTitle(tr("Approve iPhone Pairing"));
    dialog.setMinimumWidth(560);
    auto *layout = new QVBoxLayout(&dialog);
    QString fpErr;
    const QString fingerprint = m_core.syncFingerprint(&fpErr);
    layout->addWidget(new QLabel(
        tr("Run <code>latent-syncd serve</code> on this Mac, then start pairing on the iPhone. "
           "Enter the request ID and six-digit code shown on the phone.\n"
           "This Mac's fingerprint: %1")
            .arg(fingerprint.isEmpty() ? fpErr : fingerprint)));

    auto *table = new QTableWidget(0, 4, &dialog);
    table->setObjectName("pairingTable");
    table->setHorizontalHeaderLabels({tr("Request"), tr("Device"), tr("Device ID"), tr("Requested")});
    table->horizontalHeader()->setStretchLastSection(true);
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setSelectionMode(QAbstractItemView::SingleSelection);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    layout->addWidget(table);

    auto reload = [&] {
        QString error;
        const auto requests = m_core.pendingPairings(&error);
        table->setRowCount(0);
        for (const auto &r : requests) {
            const int row = table->rowCount();
            table->insertRow(row);
            table->setItem(row, 0, new QTableWidgetItem(QString::number(r.request_id)));
            table->setItem(row, 1, new QTableWidgetItem(fixed(r.device_name, LATENT_TEXT_MAX)));
            table->setItem(row, 2, new QTableWidgetItem(fixed(r.device_id, 64).left(12)));
            table->setItem(row, 3, new QTableWidgetItem(QString::number(r.created_at_unix)));
        }
        if (!error.isEmpty() && requests.isEmpty()) {
            QMessageBox::warning(&dialog, tr("Pairing"), error);
        }
    };
    reload();

    auto *codeRow = new QHBoxLayout;
    auto *codeEdit = new QLineEdit(&dialog);
    codeEdit->setObjectName("pairingCode");
    codeEdit->setPlaceholderText(tr("Six-digit code from iPhone"));
    codeEdit->setMaxLength(6);
    codeRow->addWidget(new QLabel(tr("Code")));
    codeRow->addWidget(codeEdit);
    layout->addLayout(codeRow);

    auto *buttons = new QHBoxLayout;
    auto *refresh = new QPushButton(tr("Refresh"), &dialog);
    auto *approve = new QPushButton(tr("Approve"), &dialog);
    auto *deny = new QPushButton(tr("Deny"), &dialog);
    auto *close = new QPushButton(tr("Close"), &dialog);
    approve->setDefault(true);
    buttons->addWidget(refresh);
    buttons->addStretch();
    buttons->addWidget(deny);
    buttons->addWidget(approve);
    buttons->addWidget(close);
    layout->addLayout(buttons);

    connect(refresh, &QPushButton::clicked, &dialog, reload);
    connect(close, &QPushButton::clicked, &dialog, &QDialog::accept);
    connect(approve, &QPushButton::clicked, &dialog, [&] {
        const auto rows = table->selectionModel()->selectedRows();
        if (rows.isEmpty()) {
            QMessageBox::information(&dialog, tr("Approve"), tr("Select a pending request."));
            return;
        }
        const qint64 id = table->item(rows.first().row(), 0)->text().toLongLong();
        const QString code = codeEdit->text().trimmed();
        QString error;
        if (!m_core.approvePairing(id, code, &error)) {
            QMessageBox::warning(&dialog, tr("Approve failed"), error);
            return;
        }
        setStatus(tr("Approved pairing request #%1").arg(id));
        codeEdit->clear();
        reload();
    });
    connect(deny, &QPushButton::clicked, &dialog, [&] {
        const auto rows = table->selectionModel()->selectedRows();
        if (rows.isEmpty()) {
            QMessageBox::information(&dialog, tr("Deny"), tr("Select a pending request."));
            return;
        }
        const qint64 id = table->item(rows.first().row(), 0)->text().toLongLong();
        QString error;
        if (!m_core.denyPairing(id, &error)) {
            QMessageBox::warning(&dialog, tr("Deny failed"), error);
            return;
        }
        setStatus(tr("Denied pairing request #%1").arg(id));
        reload();
    });

    dialog.exec();
}

void MainWindow::showDevicesDialog() {
    QDialog dialog(this);
    dialog.setWindowTitle(tr("Paired Devices"));
    dialog.setMinimumWidth(640);
    auto *layout = new QVBoxLayout(&dialog);
    auto *table = new QTableWidget(0, 4, &dialog);
    table->setObjectName("devicesTable");
    table->setHorizontalHeaderLabels({tr("Name"), tr("Status"), tr("Fingerprint"), tr("Device ID")});
    table->horizontalHeader()->setStretchLastSection(true);
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setSelectionMode(QAbstractItemView::SingleSelection);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    layout->addWidget(table);

    auto reload = [&] {
        QString error;
        const auto devices = m_core.syncDevices(&error);
        table->setRowCount(0);
        for (const auto &d : devices) {
            const int row = table->rowCount();
            table->insertRow(row);
            table->setItem(row, 0, new QTableWidgetItem(fixed(d.name, LATENT_TEXT_MAX)));
            table->setItem(row, 1, new QTableWidgetItem(fixed(d.status, 32)));
            table->setItem(row, 2, new QTableWidgetItem(fixed(d.fingerprint, 64)));
            auto *idItem = new QTableWidgetItem(fixed(d.device_id, 64));
            idItem->setData(Qt::UserRole, fixed(d.device_id, 64));
            table->setItem(row, 3, idItem);
        }
        if (!error.isEmpty() && devices.isEmpty()) {
            QMessageBox::warning(&dialog, tr("Devices"), error);
        }
    };
    reload();

    auto *buttons = new QHBoxLayout;
    auto *refresh = new QPushButton(tr("Refresh"), &dialog);
    auto *revoke = new QPushButton(tr("Revoke…"), &dialog);
    auto *close = new QPushButton(tr("Close"), &dialog);
    buttons->addWidget(refresh);
    buttons->addStretch();
    buttons->addWidget(revoke);
    buttons->addWidget(close);
    layout->addLayout(buttons);

    connect(refresh, &QPushButton::clicked, &dialog, reload);
    connect(close, &QPushButton::clicked, &dialog, &QDialog::accept);
    connect(revoke, &QPushButton::clicked, &dialog, [&] {
        const auto rows = table->selectionModel()->selectedRows();
        if (rows.isEmpty()) {
            QMessageBox::information(&dialog, tr("Revoke"), tr("Select a device."));
            return;
        }
        const QString id = table->item(rows.first().row(), 3)->data(Qt::UserRole).toString();
        const QString name = table->item(rows.first().row(), 0)->text();
        if (QMessageBox::question(
                &dialog, tr("Revoke device"),
                tr("Revoke “%1”? Its next sync request will be refused until it pairs again.")
                    .arg(name))
            != QMessageBox::Yes) {
            return;
        }
        QString error;
        if (!m_core.revokeDevice(id, &error)) {
            QMessageBox::warning(&dialog, tr("Revoke failed"), error);
            return;
        }
        setStatus(tr("Revoked device %1").arg(name));
        reload();
    });

    dialog.exec();
}

void MainWindow::showConflictsDialog() {
    QDialog dialog(this);
    dialog.setWindowTitle(tr("Sync Conflicts"));
    dialog.setMinimumSize(720, 360);
    auto *layout = new QVBoxLayout(&dialog);
    layout->addWidget(new QLabel(
        tr("When the Mac and iPhone change the same field independently, both values are kept "
           "until you choose. Nothing is silently dropped.")));

    auto *table = new QTableWidget(0, 6, &dialog);
    table->setObjectName("conflictsTable");
    table->setHorizontalHeaderLabels(
        {tr("ID"), tr("Photo"), tr("Field"), tr("Mac value"), tr("Device value"), tr("State")});
    table->horizontalHeader()->setStretchLastSection(true);
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setSelectionMode(QAbstractItemView::SingleSelection);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    layout->addWidget(table);

    auto reload = [&] {
        QString error;
        const auto conflicts = m_core.syncConflicts(true, &error);
        table->setRowCount(0);
        for (const auto &c : conflicts) {
            const int row = table->rowCount();
            table->insertRow(row);
            auto *idItem = new QTableWidgetItem(QString::number(c.conflict_id));
            idItem->setData(Qt::UserRole, qint64(c.conflict_id));
            table->setItem(row, 0, idItem);
            const QString name = fixed(c.file_name, LATENT_TEXT_MAX);
            table->setItem(row, 1,
                           new QTableWidgetItem(name.isEmpty() ? fixed(c.asset_id, 64).left(12)
                                                               : name));
            table->setItem(row, 2, new QTableWidgetItem(fixed(c.field, 64)));
            table->setItem(row, 3, new QTableWidgetItem(fixed(c.server_value, LATENT_TEXT_MAX)));
            table->setItem(row, 4, new QTableWidgetItem(fixed(c.incoming_value, LATENT_TEXT_MAX)));
            table->setItem(row, 5, new QTableWidgetItem(fixed(c.state, 32)));
        }
        if (!error.isEmpty() && conflicts.isEmpty()) {
            QMessageBox::warning(&dialog, tr("Conflicts"), error);
        }
    };
    reload();

    auto *buttons = new QHBoxLayout;
    auto *refresh = new QPushButton(tr("Refresh"), &dialog);
    auto *keepMac = new QPushButton(tr("Keep Mac"), &dialog);
    auto *takeDevice = new QPushButton(tr("Take iPhone"), &dialog);
    auto *close = new QPushButton(tr("Close"), &dialog);
    buttons->addWidget(refresh);
    buttons->addStretch();
    buttons->addWidget(keepMac);
    buttons->addWidget(takeDevice);
    buttons->addWidget(close);
    layout->addLayout(buttons);

    auto resolveSelected = [&](bool takeDeviceValue) {
        const auto rows = table->selectionModel()->selectedRows();
        if (rows.isEmpty()) {
            QMessageBox::information(&dialog, tr("Resolve"), tr("Select a conflict."));
            return;
        }
        const qint64 id = table->item(rows.first().row(), 0)->data(Qt::UserRole).toLongLong();
        QString error;
        if (!m_core.resolveConflict(id, takeDeviceValue, &error)) {
            QMessageBox::warning(&dialog, tr("Resolve failed"), error);
            return;
        }
        setStatus(takeDeviceValue ? tr("Took iPhone value for conflict #%1").arg(id)
                                  : tr("Kept Mac value for conflict #%1").arg(id));
        if (!m_activePhotoId.isEmpty()) {
            loadStoredEdit();
            renderSelected(false, false);
        }
        reload();
    };

    connect(refresh, &QPushButton::clicked, &dialog, reload);
    connect(close, &QPushButton::clicked, &dialog, &QDialog::accept);
    connect(keepMac, &QPushButton::clicked, &dialog, [&] { resolveSelected(false); });
    connect(takeDevice, &QPushButton::clicked, &dialog, [&] { resolveSelected(true); });

    dialog.exec();
}

void MainWindow::showSharedAssetsDialog() {
    QDialog dialog(this);
    dialog.setWindowTitle(tr("Shared Photos"));
    dialog.setMinimumWidth(640);
    auto *layout = new QVBoxLayout(&dialog);
    auto *table = new QTableWidget(0, 5, &dialog);
    table->setHorizontalHeaderLabels(
        {tr("File"), tr("Shared"), tr("Revision"), tr("Preview"), tr("Asset ID")});
    table->horizontalHeader()->setStretchLastSection(true);
    table->setSelectionBehavior(QAbstractItemView::SelectRows);
    table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    layout->addWidget(table);

    QString error;
    const auto assets = m_core.sharedAssets(&error);
    for (const auto &a : assets) {
        const int row = table->rowCount();
        table->insertRow(row);
        table->setItem(row, 0, new QTableWidgetItem(fixed(a.file_name, LATENT_TEXT_MAX)));
        table->setItem(row, 1, new QTableWidgetItem(a.shared ? tr("yes") : tr("no")));
        table->setItem(row, 2, new QTableWidgetItem(QString::number(a.revision)));
        table->setItem(row, 3,
                       new QTableWidgetItem(QStringLiteral("%1×%2")
                                                .arg(a.preview_width)
                                                .arg(a.preview_height)));
        table->setItem(row, 4, new QTableWidgetItem(fixed(a.asset_id, 64).left(12)));
    }
    if (!error.isEmpty() && assets.isEmpty()) {
        QMessageBox::warning(&dialog, tr("Shared Photos"), error);
    }

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Close);
    layout->addWidget(buttons);
    connect(buttons, &QDialogButtonBox::rejected, &dialog, &QDialog::reject);
    connect(buttons, &QDialogButtonBox::accepted, &dialog, &QDialog::accept);
    dialog.exec();
}

}  // namespace latent
