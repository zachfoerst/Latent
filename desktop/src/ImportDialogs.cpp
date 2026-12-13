#include "ImportDialogs.h"

#include <QApplication>
#include <QCheckBox>
#include <QColor>
#include <QComboBox>
#include <QDialogButtonBox>
#include <QDir>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QGridLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QLabel>
#include <QLineEdit>
#include <QMessageBox>
#include <QPushButton>
#include <QSpinBox>
#include <QTableWidget>
#include <QVBoxLayout>

namespace latent {

namespace {

const char *kTokenHelp =
    "Tokens: {orig} {custom} {date} {date_iso} {year} {month} {day} {time} "
    "{client} {project} {session} {camera} {model} {make} {seq} {seq:3} — "
    "extensions and sidecars are preserved automatically.";

void addRenamePresets(QComboBox *combo, bool includeKeepOriginal) {
    if (includeKeepOriginal) {
        combo->addItem(QStringLiteral("Keep original filename"), QString());
    }
    combo->addItem(QStringLiteral("Date + Original ({date}_{orig})"),
                   QStringLiteral("{date}_{orig}"));
    combo->addItem(QStringLiteral("Date + Project + Seq ({date_iso}_{project}_{seq:4})"),
                   QStringLiteral("{date_iso}_{project}_{seq:4}"));
    combo->addItem(QStringLiteral("Project + Camera + Seq ({project}_{model}_{seq:4})"),
                   QStringLiteral("{project}_{model}_{seq:4}"));
    combo->addItem(QStringLiteral("Custom + Sequence ({custom}_{seq:4})"),
                   QStringLiteral("{custom}_{seq:4}"));
    combo->addItem(QStringLiteral("Custom template…"), QStringLiteral("__custom__"));
}

QTableWidgetItem *makeItem(const QString &text, const QColor &fg = QColor()) {
    auto *item = new QTableWidgetItem(text);
    item->setFlags(item->flags() & ~Qt::ItemIsEditable);
    if (fg.isValid()) {
        item->setForeground(fg);
    }
    return item;
}

}  // namespace

// ---------------------------------------------------------------------------
// ImportDialog
// ---------------------------------------------------------------------------

ImportDialog::ImportDialog(Core *core, const QString &initialSourceDir, QWidget *parent)
    : QDialog(parent), m_core(core) {
    setWindowTitle(QStringLiteral("Import Photos"));
    resize(880, 680);

    auto *root = new QVBoxLayout(this);

    // ---- Source & Mode ----
    auto *srcGroup = new QGroupBox(QStringLiteral("Source and Import Mode"), this);
    auto *srcForm = new QFormLayout(srcGroup);

    auto *srcRow = new QHBoxLayout();
    m_sourceEdit = new QLineEdit(initialSourceDir, srcGroup);
    m_sourceEdit->setPlaceholderText(QStringLiteral("Choose a folder or memory card…"));
    auto *browseSrcBtn = new QPushButton(QStringLiteral("Browse…"), srcGroup);
    auto *rescanBtn = new QPushButton(QStringLiteral("Scan"), srcGroup);
    srcRow->addWidget(m_sourceEdit, 1);
    srcRow->addWidget(browseSrcBtn);
    srcRow->addWidget(rescanBtn);
    srcForm->addRow(QStringLiteral("Source folder:"), srcRow);

    m_modeCombo = new QComboBox(srcGroup);
    m_modeCombo->addItem(QStringLiteral("Add in place — leave originals untouched (default)"),
                         LATENT_IMPORT_ADD_IN_PLACE);
    m_modeCombo->addItem(QStringLiteral("Copy to chosen folder / external drive / NAS"),
                         LATENT_IMPORT_COPY);
    m_modeCombo->addItem(QStringLiteral("Move — verified copy, then delete source"),
                         LATENT_IMPORT_MOVE);
    m_modeCombo->addItem(QStringLiteral("App-managed library — copy & organise"),
                         LATENT_IMPORT_MANAGED);
    srcForm->addRow(QStringLiteral("Import mode:"), m_modeCombo);

    auto *destRow = new QHBoxLayout();
    m_destEdit = new QLineEdit(srcGroup);
    m_destEdit->setPlaceholderText(QStringLiteral("Destination folder, external drive, or NAS…"));
    m_destBrowseBtn = new QPushButton(QStringLiteral("Browse…"), srcGroup);
    destRow->addWidget(m_destEdit, 1);
    destRow->addWidget(m_destBrowseBtn);
    srcForm->addRow(QStringLiteral("Destination:"), destRow);

    auto *orgRow = new QHBoxLayout();
    m_orgCombo = new QComboBox(srcGroup);
    m_orgCombo->addItem(QStringLiteral("Flat (destination root)"), LATENT_ORG_FLAT);
    m_orgCombo->addItem(QStringLiteral("Preserve source subfolders"), LATENT_ORG_PRESERVE_RELATIVE);
    m_orgCombo->addItem(QStringLiteral("By date (YYYY/YYYY-MM-DD)"), LATENT_ORG_DATE_YMD);
    m_orgCombo->addItem(QStringLiteral("By date (YYYY/MM)"), LATENT_ORG_DATE_YM);
    m_orgCombo->addItem(QStringLiteral("By project ({project})"), LATENT_ORG_PROJECT);
    m_orgCombo->addItem(QStringLiteral("By date & project (YYYY/YYYY-MM-DD_{project})"),
                        LATENT_ORG_DATE_PROJECT);
    m_orgCombo->addItem(QStringLiteral("Custom folder template…"), LATENT_ORG_CUSTOM);
    m_customFolderEdit = new QLineEdit(srcGroup);
    m_customFolderEdit->setPlaceholderText(QStringLiteral("e.g. {client}/{year}/{project}"));
    orgRow->addWidget(m_orgCombo);
    orgRow->addWidget(m_customFolderEdit, 1);
    srcForm->addRow(QStringLiteral("Subfolders:"), orgRow);

    root->addWidget(srcGroup);

    // ---- Rename & Collision options ----
    auto *renameGroup = new QGroupBox(QStringLiteral("Renaming and Safety"), this);
    auto *renameLayout = new QVBoxLayout(renameGroup);
    auto *renameForm = new QFormLayout();

    auto *tplRow = new QHBoxLayout();
    m_presetCombo = new QComboBox(renameGroup);
    addRenamePresets(m_presetCombo, /*includeKeepOriginal=*/true);
    m_renameEdit = new QLineEdit(renameGroup);
    m_renameEdit->setPlaceholderText(QStringLiteral("Leave blank to keep original filename"));
    tplRow->addWidget(m_presetCombo);
    tplRow->addWidget(m_renameEdit, 1);
    renameForm->addRow(QStringLiteral("Filename template:"), tplRow);

    auto *tokenHint = new QLabel(QString::fromUtf8(kTokenHelp), renameGroup);
    tokenHint->setWordWrap(true);
    tokenHint->setStyleSheet(QStringLiteral("color: #8a8f98; font-size: 11px;"));
    renameForm->addRow(QString(), tokenHint);

    auto *ctxGrid = new QGridLayout();
    m_customEdit = new QLineEdit(renameGroup);
    m_customEdit->setPlaceholderText(QStringLiteral("{custom}"));
    m_clientEdit = new QLineEdit(renameGroup);
    m_clientEdit->setPlaceholderText(QStringLiteral("{client}"));
    m_projectEdit = new QLineEdit(renameGroup);
    m_projectEdit->setPlaceholderText(QStringLiteral("{project}"));
    m_sessionEdit = new QLineEdit(renameGroup);
    m_sessionEdit->setPlaceholderText(QStringLiteral("{session}"));
    m_seqStartSpin = new QSpinBox(renameGroup);
    m_seqStartSpin->setRange(1, 999999);
    m_seqStartSpin->setValue(1);
    m_seqPadSpin = new QSpinBox(renameGroup);
    m_seqPadSpin->setRange(1, 10);
    m_seqPadSpin->setValue(4);

    ctxGrid->addWidget(new QLabel(QStringLiteral("Custom:"), renameGroup), 0, 0);
    ctxGrid->addWidget(m_customEdit, 0, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Client:"), renameGroup), 0, 2);
    ctxGrid->addWidget(m_clientEdit, 0, 3);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Project:"), renameGroup), 1, 0);
    ctxGrid->addWidget(m_projectEdit, 1, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Session:"), renameGroup), 1, 2);
    ctxGrid->addWidget(m_sessionEdit, 1, 3);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Seq start:"), renameGroup), 2, 0);
    ctxGrid->addWidget(m_seqStartSpin, 2, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Seq digits:"), renameGroup), 2, 2);
    ctxGrid->addWidget(m_seqPadSpin, 2, 3);
    renameForm->addRow(QStringLiteral("Tokens:"), ctxGrid);

    auto *optRow = new QHBoxLayout();
    m_collisionCombo = new QComboBox(renameGroup);
    m_collisionCombo->addItem(QStringLiteral("Report collision (never overwrite)"),
                              LATENT_COLLISION_FAIL);
    m_collisionCombo->addItem(QStringLiteral("Auto-suffix _1, _2… (never overwrite)"),
                              LATENT_COLLISION_AUTO_SUFFIX);
    m_recursiveCheck = new QCheckBox(QStringLiteral("Include subfolders"), renameGroup);
    m_recursiveCheck->setChecked(true);
    m_verifyDecodeCheck = new QCheckBox(QStringLiteral("Verify pixel decode"), renameGroup);
    m_verifyDecodeCheck->setChecked(true);
    optRow->addWidget(m_collisionCombo);
    optRow->addSpacing(12);
    optRow->addWidget(m_recursiveCheck);
    optRow->addWidget(m_verifyDecodeCheck);
    optRow->addStretch();
    renameForm->addRow(QStringLiteral("Collisions & options:"), optRow);

    renameLayout->addLayout(renameForm);

    m_moveConsentCheck = new QCheckBox(
        QStringLiteral("I consent to Move deleting each source RAW and sidecar after BLAKE3 "
                       "checksum verification and catalog commit."),
        renameGroup);
    m_moveConsentCheck->setStyleSheet(QStringLiteral("color: #d97706; font-weight: bold;"));
    m_moveConsentCheck->setVisible(false);
    renameLayout->addWidget(m_moveConsentCheck);

    root->addWidget(renameGroup);

    // ---- Live preview ----
    m_previewSummary = new QLabel(QStringLiteral("Choose a source folder to preview import."), this);
    m_previewSummary->setWordWrap(true);
    root->addWidget(m_previewSummary);

    m_previewTable = new QTableWidget(0, 4, this);
    m_previewTable->setHorizontalHeaderLabels(
        {QStringLiteral("Source"), QStringLiteral("Destination"), QStringLiteral("Sidecars"),
         QStringLiteral("Status")});
    m_previewTable->horizontalHeader()->setSectionResizeMode(0, QHeaderView::Stretch);
    m_previewTable->horizontalHeader()->setSectionResizeMode(1, QHeaderView::Stretch);
    m_previewTable->horizontalHeader()->setSectionResizeMode(2, QHeaderView::ResizeToContents);
    m_previewTable->horizontalHeader()->setSectionResizeMode(3, QHeaderView::ResizeToContents);
    m_previewTable->setAlternatingRowColors(true);
    m_previewTable->setSelectionBehavior(QAbstractItemView::SelectRows);
    root->addWidget(m_previewTable, 1);

    // ---- Buttons ----
    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Cancel, this);
    m_importBtn = buttons->addButton(QStringLiteral("Import"), QDialogButtonBox::AcceptRole);
    m_importBtn->setDefault(true);
    m_importBtn->setEnabled(false);
    root->addWidget(buttons);

    connect(browseSrcBtn, &QPushButton::clicked, this, &ImportDialog::onBrowseSource);
    connect(rescanBtn, &QPushButton::clicked, this, &ImportDialog::onRescanSource);
    connect(m_destBrowseBtn, &QPushButton::clicked, this, &ImportDialog::onBrowseDest);
    connect(m_modeCombo, &QComboBox::currentIndexChanged, this, &ImportDialog::onModeChanged);
    connect(m_orgCombo, &QComboBox::currentIndexChanged, this, &ImportDialog::onOrgChanged);
    connect(m_presetCombo, &QComboBox::currentIndexChanged, this, &ImportDialog::onPresetChanged);
    connect(m_recursiveCheck, &QCheckBox::toggled, this, &ImportDialog::onRescanSource);

    // Live preview updates on every text or option change.
    connect(m_destEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_customFolderEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_renameEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_customEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_clientEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_projectEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_sessionEdit, &QLineEdit::textChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_seqStartSpin, &QSpinBox::valueChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_seqPadSpin, &QSpinBox::valueChanged, this, &ImportDialog::onRefreshPreview);
    connect(m_collisionCombo, &QComboBox::currentIndexChanged, this,
            &ImportDialog::onRefreshPreview);
    connect(m_moveConsentCheck, &QCheckBox::toggled, this, &ImportDialog::onRefreshPreview);

    connect(buttons, &QDialogButtonBox::rejected, this, &QDialog::reject);
    connect(m_importBtn, &QPushButton::clicked, this, &ImportDialog::onAcceptClicked);

    updateFieldStates();
    if (!initialSourceDir.isEmpty()) {
        onRescanSource();
    }
}

QString ImportDialog::sourceDir() const { return m_sourceEdit->text().trimmed(); }

ImportConfig ImportDialog::config() const {
    ImportConfig c;
    c.recursive = m_recursiveCheck->isChecked();
    c.verifyDecode = m_verifyDecodeCheck->isChecked();
    c.mode = m_modeCombo->currentData().toInt();
    c.folderOrganization =
        c.mode == LATENT_IMPORT_ADD_IN_PLACE ? LATENT_ORG_FLAT : m_orgCombo->currentData().toInt();
    c.collisionPolicy = m_collisionCombo->currentData().toInt();
    c.allowDeleteSource =
        (c.mode == LATENT_IMPORT_MOVE) && m_moveConsentCheck->isChecked();
    c.sequenceStart = m_seqStartSpin->value();
    c.sequencePadding = m_seqPadSpin->value();
    if (c.mode != LATENT_IMPORT_ADD_IN_PLACE) {
        c.destination = m_destEdit->text().trimmed();
        c.customFolderTemplate = m_customFolderEdit->text().trimmed();
        c.renameTemplate = m_renameEdit->text().trimmed();
        c.customText = m_customEdit->text();
        c.client = m_clientEdit->text();
        c.project = m_projectEdit->text();
        c.session = m_sessionEdit->text();
    }
    return c;
}

void ImportDialog::updateFieldStates() {
    const int mode = m_modeCombo->currentData().toInt();
    const bool transferMode = (mode != LATENT_IMPORT_ADD_IN_PLACE);
    const bool isMove = (mode == LATENT_IMPORT_MOVE);

    m_destEdit->setEnabled(transferMode);
    m_destBrowseBtn->setEnabled(transferMode);
    m_orgCombo->setEnabled(transferMode);
    m_customFolderEdit->setEnabled(transferMode &&
                                   m_orgCombo->currentData().toInt() == LATENT_ORG_CUSTOM);
    m_presetCombo->setEnabled(transferMode);
    m_renameEdit->setEnabled(transferMode);
    m_customEdit->setEnabled(transferMode);
    m_clientEdit->setEnabled(transferMode);
    m_projectEdit->setEnabled(transferMode);
    m_sessionEdit->setEnabled(transferMode);
    m_seqStartSpin->setEnabled(transferMode);
    m_seqPadSpin->setEnabled(transferMode);
    m_collisionCombo->setEnabled(transferMode);

    m_moveConsentCheck->setVisible(isMove);
    if (!isMove) {
        m_moveConsentCheck->setChecked(false);
    }
}

void ImportDialog::onBrowseSource() {
    const QString picked = QFileDialog::getExistingDirectory(
        this, QStringLiteral("Choose source folder or memory card"), m_sourceEdit->text());
    if (picked.isEmpty()) {
        return;
    }
    m_sourceEdit->setText(picked);
    onRescanSource();
}

void ImportDialog::onBrowseDest() {
    const QString picked = QFileDialog::getExistingDirectory(
        this, QStringLiteral("Choose destination folder, drive, or NAS"), m_destEdit->text());
    if (!picked.isEmpty()) {
        m_destEdit->setText(picked);
    }
}

void ImportDialog::onModeChanged() {
    const int mode = m_modeCombo->currentData().toInt();
    if (mode == LATENT_IMPORT_MANAGED) {
        if (m_destEdit->text().trimmed().isEmpty()) {
            m_destEdit->setText(defaultManagedOriginalsDir());
        }
        if (m_orgCombo->currentData().toInt() == LATENT_ORG_FLAT) {
            const int idx = m_orgCombo->findData(LATENT_ORG_DATE_YMD);
            if (idx >= 0) {
                m_orgCombo->setCurrentIndex(idx);
            }
        }
    }
    updateFieldStates();
    onRefreshPreview();
}

void ImportDialog::onOrgChanged() {
    updateFieldStates();
    onRefreshPreview();
}

void ImportDialog::onPresetChanged() {
    const QString val = m_presetCombo->currentData().toString();
    if (val != QStringLiteral("__custom__")) {
        m_renameEdit->setText(val);
    }
}

void ImportDialog::onRescanSource() {
    const QString dir = sourceDir();
    if (dir.isEmpty() || !QDir(dir).exists()) {
        m_scan.reset();
        m_scannedDir.clear();
        m_previewTable->setRowCount(0);
        m_previewSummary->setText(QStringLiteral("Choose an existing source folder to preview."));
        m_importBtn->setEnabled(false);
        return;
    }

    QApplication::setOverrideCursor(Qt::BusyCursor);
    ImportConfig scanCfg;
    scanCfg.recursive = m_recursiveCheck->isChecked();
    QString err;
    ImportScanHandle scan;
    const bool ok =
        m_core->scanImport(dir, scanCfg, /*computeHashes=*/true, &scan, &err);
    QApplication::restoreOverrideCursor();

    if (!ok) {
        m_scan.reset();
        m_scannedDir.clear();
        m_previewTable->setRowCount(0);
        m_previewSummary->setText(QStringLiteral("Scan failed: %1").arg(err));
        m_importBtn->setEnabled(false);
        return;
    }

    m_scan = std::move(scan);
    m_scannedDir = dir;
    m_scannedRecursive = scanCfg.recursive;
    onRefreshPreview();
}

void ImportDialog::onRefreshPreview() {
    if (!m_scan) {
        m_importBtn->setEnabled(false);
        return;
    }

    const ImportConfig cfg = config();
    ImportPlanResult plan;
    QString err;
    if (!m_core->planImport(m_scan.get(), cfg, &plan, &err)) {
        m_previewSummary->setText(QStringLiteral("Configuration error: %1").arg(err));
        m_previewTable->setRowCount(0);
        m_importBtn->setEnabled(false);
        return;
    }

    populatePreview(plan);
    m_lastReadyCount = plan.ready;
    m_lastSidecarCount = plan.sidecars;

    const bool moveNeedsConsent =
        (cfg.mode == LATENT_IMPORT_MOVE) && !cfg.allowDeleteSource;
    m_importBtn->setEnabled(plan.ready > 0 && !moveNeedsConsent);
}

void ImportDialog::populatePreview(const ImportPlanResult &plan) {
    m_previewSummary->setText(plan.summary);
    m_previewTable->setRowCount(plan.items.size());

    for (int i = 0; i < plan.items.size(); ++i) {
        const PlannedImportRow &row = plan.items.at(i);
        const QString srcName = QFileInfo(row.sourcePath).fileName();
        QString dstDisplay = row.destinationPath;
        if (row.sourcePath == row.destinationPath) {
            dstDisplay = QStringLiteral("(in place)");
        }

        QString status;
        QColor color;
        switch (row.action) {
            case LATENT_PLAN_IMPORT:
                status = row.autoSuffixed ? QStringLiteral("Ready (auto-suffixed)")
                                          : QStringLiteral("Ready");
                color = QColor(0x2e, 0xa0, 0x43);
                break;
            case LATENT_PLAN_DUPLICATE_PATH:
            case LATENT_PLAN_DUPLICATE_CONTENT:
                status = QStringLiteral("Duplicate: %1").arg(row.detail);
                color = QColor(0x8a, 0x8f, 0x98);
                break;
            case LATENT_PLAN_COLLISION:
                status = QStringLiteral("Collision: %1").arg(row.detail);
                color = QColor(0xd9, 0x77, 0x06);
                break;
            default:
                status = QStringLiteral("Error: %1").arg(row.detail);
                color = QColor(0xdc, 0x26, 0x26);
                break;
        }

        m_previewTable->setItem(i, 0, makeItem(srcName));
        m_previewTable->setItem(i, 1, makeItem(dstDisplay));
        m_previewTable->setItem(
            i, 2,
            makeItem(row.sidecarCount > 0 ? QString::number(row.sidecarCount)
                                          : QStringLiteral("—")));
        m_previewTable->setItem(i, 3, makeItem(status, color));
    }
}

void ImportDialog::onAcceptClicked() {
    const ImportConfig cfg = config();
    if (cfg.mode == LATENT_IMPORT_MOVE) {
        const auto reply = QMessageBox::warning(
            this, QStringLiteral("Confirm Move Import"),
            QStringLiteral(
                "Move will copy %1 RAW file(s) and %2 associated sidecar(s) to:\n%3\n\n"
                "Each copied file will be verified against its source BLAKE3 checksum and "
                "committed to the catalog before its source file is permanently deleted.\n\n"
                "Proceed with Move?")
                .arg(m_lastReadyCount)
                .arg(m_lastSidecarCount)
                .arg(cfg.destination),
            QMessageBox::Yes | QMessageBox::Cancel, QMessageBox::Cancel);
        if (reply != QMessageBox::Yes) {
            return;
        }
    }
    accept();
}

// ---------------------------------------------------------------------------
// BatchRenameDialog
// ---------------------------------------------------------------------------

BatchRenameDialog::BatchRenameDialog(Core *core, const QStringList &photoIds, QWidget *parent)
    : QDialog(parent), m_core(core), m_photoIds(photoIds) {
    setWindowTitle(QStringLiteral("Batch Rename Photos"));
    resize(820, 580);

    auto *root = new QVBoxLayout(this);

    auto *header = new QLabel(
        QStringLiteral("Batch renaming %1 selected photo(s) on disk. Associated sidecars are "
                       "renamed together; catalog IDs, edits, ratings and previews are preserved.")
            .arg(photoIds.size()),
        this);
    header->setWordWrap(true);
    root->addWidget(header);

    auto *formGroup = new QGroupBox(QStringLiteral("Rename Template"), this);
    auto *form = new QFormLayout(formGroup);

    auto *tplRow = new QHBoxLayout();
    m_presetCombo = new QComboBox(formGroup);
    addRenamePresets(m_presetCombo, /*includeKeepOriginal=*/false);
    m_templateEdit = new QLineEdit(QStringLiteral("{date}_{orig}"), formGroup);
    tplRow->addWidget(m_presetCombo);
    tplRow->addWidget(m_templateEdit, 1);
    form->addRow(QStringLiteral("Template:"), tplRow);

    auto *tokenHint = new QLabel(QString::fromUtf8(kTokenHelp), formGroup);
    tokenHint->setWordWrap(true);
    tokenHint->setStyleSheet(QStringLiteral("color: #8a8f98; font-size: 11px;"));
    form->addRow(QString(), tokenHint);

    auto *ctxGrid = new QGridLayout();
    m_customEdit = new QLineEdit(formGroup);
    m_customEdit->setPlaceholderText(QStringLiteral("{custom}"));
    m_clientEdit = new QLineEdit(formGroup);
    m_clientEdit->setPlaceholderText(QStringLiteral("{client}"));
    m_projectEdit = new QLineEdit(formGroup);
    m_projectEdit->setPlaceholderText(QStringLiteral("{project}"));
    m_sessionEdit = new QLineEdit(formGroup);
    m_sessionEdit->setPlaceholderText(QStringLiteral("{session}"));
    m_seqStartSpin = new QSpinBox(formGroup);
    m_seqStartSpin->setRange(1, 999999);
    m_seqStartSpin->setValue(1);
    m_seqPadSpin = new QSpinBox(formGroup);
    m_seqPadSpin->setRange(1, 10);
    m_seqPadSpin->setValue(4);

    ctxGrid->addWidget(new QLabel(QStringLiteral("Custom:"), formGroup), 0, 0);
    ctxGrid->addWidget(m_customEdit, 0, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Client:"), formGroup), 0, 2);
    ctxGrid->addWidget(m_clientEdit, 0, 3);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Project:"), formGroup), 1, 0);
    ctxGrid->addWidget(m_projectEdit, 1, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Session:"), formGroup), 1, 2);
    ctxGrid->addWidget(m_sessionEdit, 1, 3);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Seq start:"), formGroup), 2, 0);
    ctxGrid->addWidget(m_seqStartSpin, 2, 1);
    ctxGrid->addWidget(new QLabel(QStringLiteral("Seq digits:"), formGroup), 2, 2);
    ctxGrid->addWidget(m_seqPadSpin, 2, 3);
    form->addRow(QStringLiteral("Tokens:"), ctxGrid);

    m_collisionCombo = new QComboBox(formGroup);
    m_collisionCombo->addItem(QStringLiteral("Report collision (never overwrite)"),
                              LATENT_COLLISION_FAIL);
    m_collisionCombo->addItem(QStringLiteral("Auto-suffix _1, _2… (never overwrite)"),
                              LATENT_COLLISION_AUTO_SUFFIX);
    form->addRow(QStringLiteral("Collisions:"), m_collisionCombo);

    root->addWidget(formGroup);

    m_previewSummary = new QLabel(this);
    m_previewSummary->setWordWrap(true);
    root->addWidget(m_previewSummary);

    m_previewTable = new QTableWidget(0, 4, this);
    m_previewTable->setHorizontalHeaderLabels(
        {QStringLiteral("Current Name"), QStringLiteral("New Name"), QStringLiteral("Sidecars"),
         QStringLiteral("Status")});
    m_previewTable->horizontalHeader()->setSectionResizeMode(0, QHeaderView::Stretch);
    m_previewTable->horizontalHeader()->setSectionResizeMode(1, QHeaderView::Stretch);
    m_previewTable->horizontalHeader()->setSectionResizeMode(2, QHeaderView::ResizeToContents);
    m_previewTable->horizontalHeader()->setSectionResizeMode(3, QHeaderView::ResizeToContents);
    m_previewTable->setAlternatingRowColors(true);
    m_previewTable->setSelectionBehavior(QAbstractItemView::SelectRows);
    root->addWidget(m_previewTable, 1);

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Cancel, this);
    m_renameBtn = buttons->addButton(QStringLiteral("Rename Files"), QDialogButtonBox::AcceptRole);
    m_renameBtn->setDefault(true);
    root->addWidget(buttons);

    connect(m_presetCombo, &QComboBox::currentIndexChanged, this,
            &BatchRenameDialog::onPresetChanged);
    connect(m_templateEdit, &QLineEdit::textChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_customEdit, &QLineEdit::textChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_clientEdit, &QLineEdit::textChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_projectEdit, &QLineEdit::textChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_sessionEdit, &QLineEdit::textChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_seqStartSpin, &QSpinBox::valueChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_seqPadSpin, &QSpinBox::valueChanged, this, &BatchRenameDialog::onRefreshPreview);
    connect(m_collisionCombo, &QComboBox::currentIndexChanged, this,
            &BatchRenameDialog::onRefreshPreview);
    connect(buttons, &QDialogButtonBox::rejected, this, &QDialog::reject);
    connect(m_renameBtn, &QPushButton::clicked, this, &BatchRenameDialog::onAcceptClicked);

    onRefreshPreview();
}

BatchRenameConfig BatchRenameDialog::config() const {
    BatchRenameConfig c;
    c.templateStr = m_templateEdit->text().trimmed();
    c.customText = m_customEdit->text();
    c.client = m_clientEdit->text();
    c.project = m_projectEdit->text();
    c.session = m_sessionEdit->text();
    c.sequenceStart = m_seqStartSpin->value();
    c.sequencePadding = m_seqPadSpin->value();
    c.collisionPolicy = m_collisionCombo->currentData().toInt();
    return c;
}

void BatchRenameDialog::onPresetChanged() {
    const QString val = m_presetCombo->currentData().toString();
    if (val != QStringLiteral("__custom__")) {
        m_templateEdit->setText(val);
    }
}

void BatchRenameDialog::onRefreshPreview() {
    BatchRenamePlanResult plan;
    QString err;
    if (!m_core->previewBatchRename(m_photoIds, config(), &plan, &err)) {
        m_previewSummary->setText(QStringLiteral("Template error: %1").arg(err));
        m_previewTable->setRowCount(0);
        m_renameBtn->setEnabled(false);
        return;
    }

    m_lastRenameCount = plan.toRename;
    m_lastSidecarCount = plan.sidecars;
    m_previewSummary->setText(plan.summary);
    m_previewTable->setRowCount(plan.items.size());

    for (int i = 0; i < plan.items.size(); ++i) {
        const PlannedRenameRow &row = plan.items.at(i);
        const QString oldName = QFileInfo(row.oldPath).fileName();
        const QString newName = QFileInfo(row.newPath).fileName();
        QString status;
        QColor color;
        switch (row.action) {
            case LATENT_RENAME_APPLY:
                status = row.autoSuffixed ? QStringLiteral("Rename (auto-suffixed)")
                                          : QStringLiteral("Rename");
                color = QColor(0x2e, 0xa0, 0x43);
                break;
            case LATENT_RENAME_UNCHANGED:
                status = QStringLiteral("Unchanged");
                color = QColor(0x8a, 0x8f, 0x98);
                break;
            case LATENT_RENAME_MISSING:
                status = QStringLiteral("Missing on disk");
                color = QColor(0xdc, 0x26, 0x26);
                break;
            default:
                status = QStringLiteral("Collision: %1").arg(row.detail);
                color = QColor(0xd9, 0x77, 0x06);
                break;
        }
        m_previewTable->setItem(i, 0, makeItem(oldName));
        m_previewTable->setItem(i, 1, makeItem(newName));
        m_previewTable->setItem(
            i, 2,
            makeItem(row.sidecarCount > 0 ? QString::number(row.sidecarCount)
                                          : QStringLiteral("—")));
        m_previewTable->setItem(i, 3, makeItem(status, color));
    }

    m_renameBtn->setEnabled(plan.toRename > 0);
}

void BatchRenameDialog::onAcceptClicked() {
    const auto reply = QMessageBox::question(
        this, QStringLiteral("Confirm Batch Rename"),
        QStringLiteral(
            "Rename %1 RAW file(s) and %2 associated sidecar(s) on disk?\n\n"
            "Existing files will never be overwritten, and all catalog edits, ratings, "
            "keywords and previews stay linked.")
            .arg(m_lastRenameCount)
            .arg(m_lastSidecarCount),
        QMessageBox::Yes | QMessageBox::Cancel, QMessageBox::Cancel);
    if (reply != QMessageBox::Yes) {
        return;
    }
    accept();
}

}  // namespace latent
