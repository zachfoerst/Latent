// Metadata inspector & editor panel: read-only EXIF/GPS facts, editable IPTC/copyright/
// location fields, keyword management, and XMP sidecar read/write controls.
//
// Like EditPanel, this widget holds no storage or file I/O logic; it talks to MainWindow
// via signals and displays the JSON document provided by latent-capi.

#pragma once

#include <QString>
#include <QWidget>

class QComboBox;
class QLabel;
class QLineEdit;
class QPlainTextEdit;
class QPushButton;

namespace latent {

class MetadataPanel : public QWidget {
    Q_OBJECT
public:
    explicit MetadataPanel(QWidget *parent = nullptr);

    /// Populate all read-only EXIF/GPS labels and editable IPTC fields from PhotoMetadata JSON.
    void loadFromJson(const QString &json);
    /// Build a DescriptiveMetadata JSON string from the current editable fields.
    QString descriptiveJson() const;
    /// Enable/disable editing controls when a photo is (un)selected.
    void setPhotoLoaded(bool loaded);

signals:
    void saveRequested(const QString &iptcJson);
    void writeXmpRequested();
    void readXmpRequested();
    void keywordAddRequested(const QString &keyword);
    void keywordRemoveRequested(const QString &keyword);

private slots:
    void onSaveClicked();
    void onAddKeywordClicked();
    void onRemoveKeywordClicked();

private:
    // Read-only EXIF & GPS display
    QLabel *m_cameraLabel = nullptr;
    QLabel *m_lensLabel = nullptr;
    QLabel *m_serialLabel = nullptr;
    QLabel *m_capturedLabel = nullptr;
    QLabel *m_exposureLabel = nullptr;
    QLabel *m_gpsLabel = nullptr;

    // Editable IPTC / Rights / Location
    QLineEdit *m_title = nullptr;
    QLineEdit *m_headline = nullptr;
    QPlainTextEdit *m_caption = nullptr;
    QLineEdit *m_creator = nullptr;
    QLineEdit *m_creatorTitle = nullptr;
    QLineEdit *m_copyright = nullptr;
    QComboBox *m_copyrightMarked = nullptr;
    QLineEdit *m_copyrightUrl = nullptr;
    QLineEdit *m_usageTerms = nullptr;
    QLineEdit *m_credit = nullptr;
    QLineEdit *m_source = nullptr;
    QLineEdit *m_sublocation = nullptr;
    QLineEdit *m_city = nullptr;
    QLineEdit *m_state = nullptr;
    QLineEdit *m_country = nullptr;
    QLineEdit *m_countryCode = nullptr;

    // Keywords
    QLabel *m_keywordsLabel = nullptr;
    QLineEdit *m_keywordInput = nullptr;
    QPushButton *m_addKeyword = nullptr;
    QPushButton *m_removeKeyword = nullptr;

    // Actions
    QPushButton *m_saveBtn = nullptr;
    QPushButton *m_writeXmpBtn = nullptr;
    QPushButton *m_readXmpBtn = nullptr;

    // Additional IPTC fields preserved across panel saves
    QString m_preservedInstructions;
    QString m_preservedJobId;
    QString m_preservedCaptionWriter;
};

}  // namespace latent
