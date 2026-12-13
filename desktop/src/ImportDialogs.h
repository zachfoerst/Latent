// P2-8 dialogs: full import configuration with live preview, and post-import batch rename
// with live preview. All file-system planning and validation runs through `latent::Core`
// (never directly against SQLite or raw POSIX calls).

#pragma once

#include <QDialog>
#include <QString>
#include <QStringList>

#include "LatentCore.h"

class QCheckBox;
class QComboBox;
class QLabel;
class QLineEdit;
class QPushButton;
class QSpinBox;
class QTableWidget;

namespace latent {

/// Modal dialog for configuring and previewing an import run across all four modes
/// (Add in Place, Copy, Move with explicit consent, and App-Managed Library).
class ImportDialog : public QDialog {
    Q_OBJECT
public:
    explicit ImportDialog(Core *core, const QString &initialSourceDir, QWidget *parent = nullptr);

    QString sourceDir() const;
    ImportConfig config() const;

private slots:
    void onBrowseSource();
    void onBrowseDest();
    void onModeChanged();
    void onOrgChanged();
    void onPresetChanged();
    void onRescanSource();
    void onRefreshPreview();
    void onAcceptClicked();

private:
    void updateFieldStates();
    void populatePreview(const ImportPlanResult &plan);

    Core *m_core = nullptr;
    ImportScanHandle m_scan;
    QString m_scannedDir;
    bool m_scannedRecursive = true;
    int m_lastReadyCount = 0;
    int m_lastSidecarCount = 0;

    QLineEdit *m_sourceEdit = nullptr;
    QComboBox *m_modeCombo = nullptr;
    QLineEdit *m_destEdit = nullptr;
    QPushButton *m_destBrowseBtn = nullptr;
    QComboBox *m_orgCombo = nullptr;
    QLineEdit *m_customFolderEdit = nullptr;
    QComboBox *m_presetCombo = nullptr;
    QLineEdit *m_renameEdit = nullptr;
    QLineEdit *m_customEdit = nullptr;
    QLineEdit *m_clientEdit = nullptr;
    QLineEdit *m_projectEdit = nullptr;
    QLineEdit *m_sessionEdit = nullptr;
    QSpinBox *m_seqStartSpin = nullptr;
    QSpinBox *m_seqPadSpin = nullptr;
    QComboBox *m_collisionCombo = nullptr;
    QCheckBox *m_recursiveCheck = nullptr;
    QCheckBox *m_verifyDecodeCheck = nullptr;
    QCheckBox *m_moveConsentCheck = nullptr;
    QLabel *m_previewSummary = nullptr;
    QTableWidget *m_previewTable = nullptr;
    QPushButton *m_importBtn = nullptr;
};

/// Modal dialog for batch renaming catalogued photos (and their associated sidecars)
/// with live preview and collision detection.
class BatchRenameDialog : public QDialog {
    Q_OBJECT
public:
    explicit BatchRenameDialog(Core *core, const QStringList &photoIds, QWidget *parent = nullptr);

    BatchRenameConfig config() const;

private slots:
    void onPresetChanged();
    void onRefreshPreview();
    void onAcceptClicked();

private:
    Core *m_core = nullptr;
    QStringList m_photoIds;
    int m_lastRenameCount = 0;
    int m_lastSidecarCount = 0;

    QComboBox *m_presetCombo = nullptr;
    QLineEdit *m_templateEdit = nullptr;
    QLineEdit *m_customEdit = nullptr;
    QLineEdit *m_clientEdit = nullptr;
    QLineEdit *m_projectEdit = nullptr;
    QLineEdit *m_sessionEdit = nullptr;
    QSpinBox *m_seqStartSpin = nullptr;
    QSpinBox *m_seqPadSpin = nullptr;
    QComboBox *m_collisionCombo = nullptr;
    QLabel *m_previewSummary = nullptr;
    QTableWidget *m_previewTable = nullptr;
    QPushButton *m_renameBtn = nullptr;
};

}  // namespace latent
