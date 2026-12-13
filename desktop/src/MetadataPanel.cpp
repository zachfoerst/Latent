#include "MetadataPanel.h"

#include <QComboBox>
#include <QFormLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLabel>
#include <QLineEdit>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QScrollArea>
#include <QVBoxLayout>

#include <cmath>

namespace latent {

namespace {

QString optText(const QJsonObject &obj, const char *key) {
    const QJsonValue v = obj.value(QLatin1String(key));
    return v.isString() ? v.toString() : QString();
}

void putOptText(QJsonObject &obj, const char *key, const QString &text) {
    const QString trimmed = text.trimmed();
    if (trimmed.isEmpty()) {
        obj.insert(QLatin1String(key), QJsonValue::Null);
    } else {
        obj.insert(QLatin1String(key), trimmed);
    }
}

QString formatExposure(const QJsonObject &exif) {
    QStringList parts;
    if (exif.value(QStringLiteral("iso")).isDouble()) {
        parts << QStringLiteral("ISO %1").arg(exif.value(QStringLiteral("iso")).toInt());
    }
    if (exif.value(QStringLiteral("exposure_time")).isObject()) {
        const QJsonObject r = exif.value(QStringLiteral("exposure_time")).toObject();
        const double num = r.value(QStringLiteral("num")).toDouble();
        const double den = r.value(QStringLiteral("den")).toDouble();
        if (den > 0.0 && num > 0.0) {
            const double secs = num / den;
            if (secs < 0.3) {
                parts << QStringLiteral("1/%1s").arg(qRound(1.0 / secs));
            } else if (std::abs(secs - std::round(secs)) < 1e-4) {
                parts << QStringLiteral("%1s").arg(qRound(secs));
            } else {
                parts << QStringLiteral("%1s").arg(secs, 0, 'f', 1);
            }
        }
    }
    if (exif.value(QStringLiteral("f_number")).isDouble()) {
        parts << QStringLiteral("f/%1").arg(exif.value(QStringLiteral("f_number")).toDouble(), 0, 'f', 1);
    }
    if (exif.value(QStringLiteral("focal_length")).isDouble()) {
        QString fl = QStringLiteral("%1 mm").arg(exif.value(QStringLiteral("focal_length")).toDouble(), 0, 'f', 0);
        if (exif.value(QStringLiteral("focal_length_35mm")).isDouble()) {
            fl += QStringLiteral(" (%1 mm eq)").arg(exif.value(QStringLiteral("focal_length_35mm")).toInt());
        }
        parts << fl;
    }
    if (exif.value(QStringLiteral("exposure_bias")).isDouble()) {
        const double ev = exif.value(QStringLiteral("exposure_bias")).toDouble();
        parts << QStringLiteral("%1%2 EV").arg(ev >= 0.0 ? QStringLiteral("+") : QString()).arg(ev, 0, 'f', 2);
    }
    return parts.isEmpty() ? QStringLiteral("—") : parts.join(QStringLiteral(" · "));
}

QString formatGps(const QJsonObject &exif) {
    if (!exif.value(QStringLiteral("gps")).isObject()) {
        return QStringLiteral("—");
    }
    const QJsonObject gps = exif.value(QStringLiteral("gps")).toObject();
    if (!gps.value(QStringLiteral("position")).isObject()) {
        return QStringLiteral("—");
    }
    const QJsonObject pos = gps.value(QStringLiteral("position")).toObject();
    const double lat = pos.value(QStringLiteral("latitude")).toDouble();
    const double lon = pos.value(QStringLiteral("longitude")).toDouble();
    QString text = QStringLiteral("%1° %2, %3° %4")
                       .arg(std::abs(lat), 0, 'f', 5)
                       .arg(lat >= 0.0 ? QStringLiteral("N") : QStringLiteral("S"))
                       .arg(std::abs(lon), 0, 'f', 5)
                       .arg(lon >= 0.0 ? QStringLiteral("E") : QStringLiteral("W"));
    if (pos.value(QStringLiteral("altitude_m")).isDouble()) {
        text += QStringLiteral(" (%1 m)").arg(pos.value(QStringLiteral("altitude_m")).toDouble(), 0, 'f', 1);
    }
    return text;
}

}  // namespace

MetadataPanel::MetadataPanel(QWidget *parent) : QWidget(parent) {
    auto *outer = new QVBoxLayout(this);
    outer->setContentsMargins(0, 0, 0, 0);

    auto *scroll = new QScrollArea(this);
    scroll->setWidgetResizable(true);
    scroll->setFrameShape(QFrame::NoFrame);

    auto *content = new QWidget(scroll);
    auto *layout = new QVBoxLayout(content);
    layout->setContentsMargins(8, 8, 8, 8);
    layout->setSpacing(10);

    // ---- EXIF & GPS (read-only) ----
    auto *exifBox = new QGroupBox(QStringLiteral("Camera & EXIF"), content);
    auto *exifForm = new QFormLayout(exifBox);
    exifForm->setLabelAlignment(Qt::AlignLeft);
    auto makeVal = [exifBox]() {
        auto *l = new QLabel(QStringLiteral("—"), exifBox);
        l->setWordWrap(true);
        l->setTextInteractionFlags(Qt::TextSelectableByMouse);
        return l;
    };
    m_cameraLabel = makeVal();
    m_lensLabel = makeVal();
    m_serialLabel = makeVal();
    m_capturedLabel = makeVal();
    m_exposureLabel = makeVal();
    m_gpsLabel = makeVal();
    exifForm->addRow(QStringLiteral("Camera:"), m_cameraLabel);
    exifForm->addRow(QStringLiteral("Lens:"), m_lensLabel);
    exifForm->addRow(QStringLiteral("Body serial:"), m_serialLabel);
    exifForm->addRow(QStringLiteral("Captured:"), m_capturedLabel);
    exifForm->addRow(QStringLiteral("Exposure:"), m_exposureLabel);
    exifForm->addRow(QStringLiteral("GPS:"), m_gpsLabel);
    layout->addWidget(exifBox);

    // ---- Editable IPTC & Copyright ----
    auto *iptcBox = new QGroupBox(QStringLiteral("IPTC & Copyright"), content);
    auto *iptcForm = new QFormLayout(iptcBox);
    m_title = new QLineEdit(iptcBox);
    m_headline = new QLineEdit(iptcBox);
    m_caption = new QPlainTextEdit(iptcBox);
    m_caption->setFixedHeight(56);
    m_creator = new QLineEdit(iptcBox);
    m_creatorTitle = new QLineEdit(iptcBox);
    m_copyright = new QLineEdit(iptcBox);
    m_copyrightMarked = new QComboBox(iptcBox);
    m_copyrightMarked->addItem(QStringLiteral("Unknown"), QVariant());
    m_copyrightMarked->addItem(QStringLiteral("Copyrighted"), true);
    m_copyrightMarked->addItem(QStringLiteral("Public Domain"), false);
    m_copyrightUrl = new QLineEdit(iptcBox);
    m_usageTerms = new QLineEdit(iptcBox);
    m_credit = new QLineEdit(iptcBox);
    m_source = new QLineEdit(iptcBox);

    iptcForm->addRow(QStringLiteral("Title:"), m_title);
    iptcForm->addRow(QStringLiteral("Headline:"), m_headline);
    iptcForm->addRow(QStringLiteral("Caption:"), m_caption);
    iptcForm->addRow(QStringLiteral("Creator:"), m_creator);
    iptcForm->addRow(QStringLiteral("Job Title:"), m_creatorTitle);
    iptcForm->addRow(QStringLiteral("Copyright:"), m_copyright);
    iptcForm->addRow(QStringLiteral("Rights Status:"), m_copyrightMarked);
    iptcForm->addRow(QStringLiteral("Rights URL:"), m_copyrightUrl);
    iptcForm->addRow(QStringLiteral("Usage Terms:"), m_usageTerms);
    iptcForm->addRow(QStringLiteral("Credit:"), m_credit);
    iptcForm->addRow(QStringLiteral("Source:"), m_source);
    layout->addWidget(iptcBox);

    // ---- Location ----
    auto *locBox = new QGroupBox(QStringLiteral("Location"), content);
    auto *locForm = new QFormLayout(locBox);
    m_sublocation = new QLineEdit(locBox);
    m_city = new QLineEdit(locBox);
    m_state = new QLineEdit(locBox);
    m_country = new QLineEdit(locBox);
    m_countryCode = new QLineEdit(locBox);
    m_countryCode->setPlaceholderText(QStringLiteral("ISO e.g. USA"));
    locForm->addRow(QStringLiteral("Sublocation:"), m_sublocation);
    locForm->addRow(QStringLiteral("City:"), m_city);
    locForm->addRow(QStringLiteral("State/Prov:"), m_state);
    locForm->addRow(QStringLiteral("Country:"), m_country);
    locForm->addRow(QStringLiteral("Country Code:"), m_countryCode);
    layout->addWidget(locBox);

    // ---- Keywords ----
    auto *kwBox = new QGroupBox(QStringLiteral("Keywords"), content);
    auto *kwLayout = new QVBoxLayout(kwBox);
    m_keywordsLabel = new QLabel(QStringLiteral("(none)"), kwBox);
    m_keywordsLabel->setWordWrap(true);
    m_keywordsLabel->setTextInteractionFlags(Qt::TextSelectableByMouse);
    kwLayout->addWidget(m_keywordsLabel);
    auto *kwRow = new QHBoxLayout();
    m_keywordInput = new QLineEdit(kwBox);
    m_keywordInput->setPlaceholderText(QStringLiteral("keyword…"));
    m_addKeyword = new QPushButton(QStringLiteral("Add"), kwBox);
    m_removeKeyword = new QPushButton(QStringLiteral("Remove"), kwBox);
    kwRow->addWidget(m_keywordInput, 1);
    kwRow->addWidget(m_addKeyword);
    kwRow->addWidget(m_removeKeyword);
    kwLayout->addLayout(kwRow);
    layout->addWidget(kwBox);

    // ---- Save & XMP Sidecar Actions ----
    m_saveBtn = new QPushButton(QStringLiteral("Save Metadata"), content);
    layout->addWidget(m_saveBtn);

    auto *xmpRow = new QHBoxLayout();
    m_writeXmpBtn = new QPushButton(QStringLiteral("Write XMP Sidecar"), content);
    m_readXmpBtn = new QPushButton(QStringLiteral("Read XMP Sidecar"), content);
    xmpRow->addWidget(m_writeXmpBtn);
    xmpRow->addWidget(m_readXmpBtn);
    layout->addLayout(xmpRow);

    layout->addStretch(1);
    scroll->setWidget(content);
    outer->addWidget(scroll);

    connect(m_saveBtn, &QPushButton::clicked, this, &MetadataPanel::onSaveClicked);
    connect(m_writeXmpBtn, &QPushButton::clicked, this, &MetadataPanel::writeXmpRequested);
    connect(m_readXmpBtn, &QPushButton::clicked, this, &MetadataPanel::readXmpRequested);
    connect(m_addKeyword, &QPushButton::clicked, this, &MetadataPanel::onAddKeywordClicked);
    connect(m_removeKeyword, &QPushButton::clicked, this, &MetadataPanel::onRemoveKeywordClicked);
    connect(m_keywordInput, &QLineEdit::returnPressed, this, &MetadataPanel::onAddKeywordClicked);

    setPhotoLoaded(false);
}

void MetadataPanel::setPhotoLoaded(bool loaded) {
    m_title->setEnabled(loaded);
    m_headline->setEnabled(loaded);
    m_caption->setEnabled(loaded);
    m_creator->setEnabled(loaded);
    m_creatorTitle->setEnabled(loaded);
    m_copyright->setEnabled(loaded);
    m_copyrightMarked->setEnabled(loaded);
    m_copyrightUrl->setEnabled(loaded);
    m_usageTerms->setEnabled(loaded);
    m_credit->setEnabled(loaded);
    m_source->setEnabled(loaded);
    m_sublocation->setEnabled(loaded);
    m_city->setEnabled(loaded);
    m_state->setEnabled(loaded);
    m_country->setEnabled(loaded);
    m_countryCode->setEnabled(loaded);
    m_keywordInput->setEnabled(loaded);
    m_addKeyword->setEnabled(loaded);
    m_removeKeyword->setEnabled(loaded);
    m_saveBtn->setEnabled(loaded);
    m_writeXmpBtn->setEnabled(loaded);
    m_readXmpBtn->setEnabled(loaded);
    if (!loaded) {
        m_cameraLabel->setText(QStringLiteral("—"));
        m_lensLabel->setText(QStringLiteral("—"));
        m_serialLabel->setText(QStringLiteral("—"));
        m_capturedLabel->setText(QStringLiteral("—"));
        m_exposureLabel->setText(QStringLiteral("—"));
        m_gpsLabel->setText(QStringLiteral("—"));
        m_keywordsLabel->setText(QStringLiteral("(none)"));
    }
}

void MetadataPanel::loadFromJson(const QString &json) {
    const QJsonDocument doc = QJsonDocument::fromJson(json.toUtf8());
    if (!doc.isObject()) {
        setPhotoLoaded(false);
        return;
    }
    const QJsonObject root = doc.object();
    const QJsonObject exif = root.value(QStringLiteral("exif")).toObject();
    const QJsonObject iptc = root.value(QStringLiteral("iptc")).toObject();
    const QJsonObject culling = root.value(QStringLiteral("culling")).toObject();

    const QString make = optText(exif, "make");
    const QString model = optText(exif, "model");
    QString camera = QStringLiteral("—");
    if (!make.isEmpty() && !model.isEmpty()) {
        camera = model.startsWith(make, Qt::CaseInsensitive) ? model : (make + QLatin1Char(' ') + model);
    } else if (!model.isEmpty()) {
        camera = model;
    } else if (!make.isEmpty()) {
        camera = make;
    }
    m_cameraLabel->setText(camera);

    const QString lens = optText(exif, "lens_model");
    m_lensLabel->setText(lens.isEmpty() ? QStringLiteral("—") : lens);

    const QString serial = optText(exif, "body_serial");
    m_serialLabel->setText(serial.isEmpty() ? QStringLiteral("—") : serial);

    QString captured = optText(exif, "date_time_original");
    const QString offset = optText(exif, "offset_time_original");
    if (!captured.isEmpty() && !offset.isEmpty()) {
        captured += offset;
    }
    m_capturedLabel->setText(captured.isEmpty() ? QStringLiteral("—") : captured);
    m_exposureLabel->setText(formatExposure(exif));
    m_gpsLabel->setText(formatGps(exif));

    m_title->setText(optText(iptc, "title"));
    m_headline->setText(optText(iptc, "headline"));
    m_caption->setPlainText(optText(iptc, "caption"));
    m_creator->setText(optText(iptc, "creator"));
    m_creatorTitle->setText(optText(iptc, "creator_title"));
    m_copyright->setText(optText(iptc, "copyright"));
    const QJsonValue marked = iptc.value(QStringLiteral("copyright_marked"));
    if (marked.isBool()) {
        m_copyrightMarked->setCurrentIndex(marked.toBool() ? 1 : 2);
    } else {
        m_copyrightMarked->setCurrentIndex(0);
    }
    m_copyrightUrl->setText(optText(iptc, "copyright_url"));
    m_usageTerms->setText(optText(iptc, "usage_terms"));
    m_credit->setText(optText(iptc, "credit"));
    m_source->setText(optText(iptc, "source"));
    m_preservedInstructions = optText(iptc, "instructions");
    m_preservedJobId = optText(iptc, "job_id");
    m_preservedCaptionWriter = optText(iptc, "caption_writer");
    m_sublocation->setText(optText(iptc, "sublocation"));
    m_city->setText(optText(iptc, "city"));
    m_state->setText(optText(iptc, "state"));
    m_country->setText(optText(iptc, "country"));
    m_countryCode->setText(optText(iptc, "country_code"));

    QStringList kws;
    const QJsonArray kwArr = culling.value(QStringLiteral("keywords")).toArray();
    for (const QJsonValue &v : kwArr) {
        if (v.isString() && !v.toString().isEmpty()) {
            kws << v.toString();
        }
    }
    m_keywordsLabel->setText(kws.isEmpty() ? QStringLiteral("(none)") : kws.join(QStringLiteral(", ")));
    setPhotoLoaded(true);
}

QString MetadataPanel::descriptiveJson() const {
    QJsonObject obj;
    putOptText(obj, "title", m_title->text());
    putOptText(obj, "headline", m_headline->text());
    putOptText(obj, "caption", m_caption->toPlainText());
    putOptText(obj, "creator", m_creator->text());
    putOptText(obj, "creator_title", m_creatorTitle->text());
    putOptText(obj, "copyright", m_copyright->text());
    const int markedIdx = m_copyrightMarked->currentIndex();
    if (markedIdx == 1) {
        obj.insert(QStringLiteral("copyright_marked"), true);
    } else if (markedIdx == 2) {
        obj.insert(QStringLiteral("copyright_marked"), false);
    } else {
        obj.insert(QStringLiteral("copyright_marked"), QJsonValue::Null);
    }
    putOptText(obj, "copyright_url", m_copyrightUrl->text());
    putOptText(obj, "usage_terms", m_usageTerms->text());
    putOptText(obj, "credit", m_credit->text());
    putOptText(obj, "source", m_source->text());
    putOptText(obj, "instructions", m_preservedInstructions);
    putOptText(obj, "job_id", m_preservedJobId);
    putOptText(obj, "caption_writer", m_preservedCaptionWriter);
    putOptText(obj, "sublocation", m_sublocation->text());
    putOptText(obj, "city", m_city->text());
    putOptText(obj, "state", m_state->text());
    putOptText(obj, "country", m_country->text());
    putOptText(obj, "country_code", m_countryCode->text());
    return QString::fromUtf8(QJsonDocument(obj).toJson(QJsonDocument::Compact));
}

void MetadataPanel::onSaveClicked() {
    emit saveRequested(descriptiveJson());
}

void MetadataPanel::onAddKeywordClicked() {
    const QString kw = m_keywordInput->text().trimmed();
    if (kw.isEmpty()) {
        return;
    }
    m_keywordInput->clear();
    emit keywordAddRequested(kw);
}

void MetadataPanel::onRemoveKeywordClicked() {
    const QString kw = m_keywordInput->text().trimmed();
    if (kw.isEmpty()) {
        return;
    }
    m_keywordInput->clear();
    emit keywordRemoveRequested(kw);
}

}  // namespace latent
