#include "EditPanel.h"
#include "LatentCore.h"

#include <cmath>

#include <QGridLayout>
#include <QLabel>
#include <QPushButton>
#include <QSignalBlocker>
#include <QSlider>
#include <QVBoxLayout>

namespace latent {

namespace {
// Slider resolution: 1/100 of a stop for exposure, and one latent-edit/v1 unit (-100..+100)
// for the others, which is exactly the shared model's slider range: the value the panel
// shows is the value the phone shows for the same document.
constexpr int kExposureMax = 500;
constexpr int kParamMax = 100;
}  // namespace

EditPanel::EditPanel(QWidget *parent) : QWidget(parent) {
    auto *layout = new QGridLayout(this);
    int row = 0;

    auto addSlider = [&](const QString &name, QSlider *&slider, QLabel *&label, int max) {
        auto *title = new QLabel(name, this);
        slider = new QSlider(Qt::Horizontal, this);
        slider->setRange(-max, max);
        slider->setSingleStep(1);
        slider->setPageStep(max / 5);
        slider->setTickInterval(max / 2);
        slider->setTickPosition(QSlider::TicksBelow);
        label = new QLabel(QStringLiteral("0"), this);
        label->setMinimumWidth(72);
        label->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        layout->addWidget(title, row, 0);
        layout->addWidget(slider, row, 1);
        layout->addWidget(label, row, 2);
        connect(slider, &QSlider::valueChanged, this, [this, slider](int) {
            if (m_loading) {
                return;
            }
            refreshLabels();
            emitChanged(!slider->isSliderDown());
        });
        connect(slider, &QSlider::sliderReleased, this, [this] {
            if (!m_loading) {
                emitChanged(/*committed=*/true);
            }
        });
        ++row;
    };

    addSlider(tr("Exposure (stops)"), m_exposure, m_exposureLabel, kExposureMax);
    addSlider(tr("Temperature"), m_temperature, m_temperatureLabel, kParamMax);
    addSlider(tr("Tint"), m_tint, m_tintLabel, kParamMax);
    addSlider(tr("Contrast"), m_contrast, m_contrastLabel, kParamMax);
    addSlider(tr("Saturation"), m_saturation, m_saturationLabel, kParamMax);

    m_wbNote = new QLabel(this);
    m_wbNote->setWordWrap(true);
    m_wbNote->setStyleSheet(QStringLiteral("color: #8a8f98;"));
    layout->addWidget(m_wbNote, row++, 0, 1, 3);

    m_cropLabel = new QLabel(tr("Crop: none"), this);
    m_cropLabel->setWordWrap(true);
    layout->addWidget(m_cropLabel, row++, 0, 1, 3);

    auto *buttons = new QWidget(this);
    auto *buttonRow = new QGridLayout(buttons);
    m_reset = new QPushButton(tr("Reset"), buttons);
    m_undo = new QPushButton(tr("Undo"), buttons);
    m_redo = new QPushButton(tr("Redo"), buttons);
    m_before = new QPushButton(tr("Before"), buttons);
    m_cropMode = new QPushButton(tr("Crop…"), buttons);
    m_cropClear = new QPushButton(tr("Clear crop"), buttons);
    m_before->setCheckable(true);
    m_cropMode->setCheckable(true);
    buttonRow->addWidget(m_reset, 0, 0);
    buttonRow->addWidget(m_undo, 0, 1);
    buttonRow->addWidget(m_redo, 0, 2);
    buttonRow->addWidget(m_before, 1, 0);
    buttonRow->addWidget(m_cropMode, 1, 1);
    buttonRow->addWidget(m_cropClear, 1, 2);
    layout->addWidget(buttons, row++, 0, 1, 3);

    connect(m_reset, &QPushButton::clicked, this, &EditPanel::resetRequested);
    connect(m_undo, &QPushButton::clicked, this, &EditPanel::undoRequested);
    connect(m_redo, &QPushButton::clicked, this, &EditPanel::redoRequested);
    connect(m_before, &QPushButton::pressed, this, &EditPanel::beforePressed);
    connect(m_before, &QPushButton::released, this, &EditPanel::beforeReleased);
    connect(m_cropMode, &QPushButton::toggled, this, [this](bool on) {
        m_cropMode->setText(on ? tr("Drag on the image…") : tr("Crop…"));
        emit cropModeToggled(on);
    });
    connect(m_cropClear, &QPushButton::clicked, this, [this] {
        LatentEditState s = state();
        s.crop_enabled = 0;
        s.crop_x = 0.0f;
        s.crop_y = 0.0f;
        s.crop_width = 1.0f;
        s.crop_height = 1.0f;
        setState(s);
        emit cropCleared();
        emitChanged(/*committed=*/true);
    });

    auto *note = new QLabel(
        tr("Adjustments are stored as parameters and re-applied to the original at render "
           "time; the original file is never rewritten. Dragging previews without writing; "
           "releasing commits a revision."),
        this);
    note->setWordWrap(true);
    note->setStyleSheet(QStringLiteral("color: #8a8f98;"));
    layout->addWidget(note, row++, 0, 1, 3);

    m_syncLabel = new QLabel(this);
    m_syncLabel->setWordWrap(true);
    layout->addWidget(m_syncLabel, row++, 0, 1, 3);
    layout->setRowStretch(row, 1);

    LatentEditState initial{};
    initial.crop_width = 1.0f;
    initial.crop_height = 1.0f;
    setState(initial);
    setAsShotKelvin(0.0);
    setPhotoLoaded(false);
}

int EditPanel::sliderFor(float value) const {
    return qBound(-kParamMax, static_cast<int>(std::lround(value)), kParamMax);
}

float EditPanel::valueOf(const QSlider *s) const { return static_cast<float>(s->value()); }

void EditPanel::setAsShotKelvin(double kelvin) {
    m_asShotKelvin = kelvin;
    if (kelvin > 0.0) {
        m_wbNote->setText(tr("As shot ≈ %1 K (from the camera's white-balance multipliers). "
                             "Temperature moves the assumed light in mireds; the Kelvin "
                             "figure is a label, the stored value stays relative.")
                              .arg(std::lround(kelvin / 10.0) * 10));
    } else {
        m_wbNote->setText(tr("This file records no usable as-shot white balance, so "
                             "temperature is shown in mireds relative to as shot."));
    }
    refreshLabels();
}

void EditPanel::setSyncInfo(const QString &text) { m_syncLabel->setText(text); }

void EditPanel::setState(const LatentEditState &state) {
    m_loadedState = state;
    m_loading = true;
    m_exposure->setValue(qBound(-kExposureMax,
                                static_cast<int>(std::lround(state.exposure_stops * 100.0f)),
                                kExposureMax));
    m_temperature->setValue(sliderFor(state.temperature));
    m_tint->setValue(sliderFor(state.tint));
    m_contrast->setValue(sliderFor(state.contrast));
    m_saturation->setValue(sliderFor(state.saturation));
    m_cropEnabled = state.crop_enabled != 0;
    m_crop.x = state.crop_x;
    m_crop.y = state.crop_y;
    m_crop.width = state.crop_width;
    m_crop.height = state.crop_height;
    m_loading = false;
    refreshLabels();
    if (state.crop_enabled != 0) {
        m_cropLabel->setText(tr("Crop: x %1, y %2, %3 × %4 of the frame")
                                 .arg(state.crop_x, 0, 'f', 3)
                                 .arg(state.crop_y, 0, 'f', 3)
                                 .arg(state.crop_width, 0, 'f', 3)
                                 .arg(state.crop_height, 0, 'f', 3));
    } else {
        m_cropLabel->setText(tr("Crop: none"));
    }
}

LatentEditState EditPanel::state() const {
    LatentEditState s{};
    s.exposure_stops = m_exposure->value() == std::lround(m_loadedState.exposure_stops * 100)
        ? m_loadedState.exposure_stops : static_cast<float>(m_exposure->value()) / 100.0f;
    s.temperature = sliderFor(m_loadedState.temperature) == m_temperature->value()
        ? m_loadedState.temperature : valueOf(m_temperature);
    s.tint = sliderFor(m_loadedState.tint) == m_tint->value()
        ? m_loadedState.tint : valueOf(m_tint);
    s.contrast = sliderFor(m_loadedState.contrast) == m_contrast->value()
        ? m_loadedState.contrast : valueOf(m_contrast);
    s.saturation = sliderFor(m_loadedState.saturation) == m_saturation->value()
        ? m_loadedState.saturation : valueOf(m_saturation);
    // The crop rectangle is owned by the window (it comes from a drag on the image); the
    // panel only reports whether it is enabled, via the label state it was given.
    s.crop_enabled = m_cropEnabled ? 1 : 0;
    s.crop_x = m_crop.x;
    s.crop_y = m_crop.y;
    s.crop_width = m_crop.width;
    s.crop_height = m_crop.height;
    return s;
}

void EditPanel::refreshLabels() {
    m_exposureLabel->setText(QStringLiteral("%1 EV").arg(m_exposure->value() / 100.0, 0, 'f', 2));
    const int t = m_temperature->value();
    if (m_asShotKelvin > 0.0) {
        const double k = kelvinLabel(m_asShotKelvin, t);
        m_temperatureLabel->setText(QStringLiteral("%1 K").arg(std::lround(k / 10.0) * 10));
    } else {
        m_temperatureLabel->setText(QStringLiteral("%1%2 mired").arg(t > 0 ? "+" : "").arg(t));
    }
    auto signedInt = [](int v) { return QStringLiteral("%1%2").arg(v > 0 ? "+" : "").arg(v); };
    m_tintLabel->setText(signedInt(m_tint->value()));
    m_contrastLabel->setText(signedInt(m_contrast->value()));
    m_saturationLabel->setText(signedInt(m_saturation->value()));
}

void EditPanel::emitChanged(bool committed) { emit stateChanged(state(), committed); }

void EditPanel::setHistoryEnabled(bool canUndo, bool canRedo) {
    m_undo->setEnabled(canUndo);
    m_redo->setEnabled(canRedo);
}

void EditPanel::setPhotoLoaded(bool loaded) {
    for (QWidget *w : {static_cast<QWidget *>(m_exposure), static_cast<QWidget *>(m_temperature),
                       static_cast<QWidget *>(m_tint), static_cast<QWidget *>(m_contrast),
                       static_cast<QWidget *>(m_saturation), static_cast<QWidget *>(m_reset),
                       static_cast<QWidget *>(m_undo), static_cast<QWidget *>(m_redo),
                       static_cast<QWidget *>(m_before), static_cast<QWidget *>(m_cropMode),
                       static_cast<QWidget *>(m_cropClear)}) {
        w->setEnabled(loaded);
    }
}

void EditPanel::setCropModeChecked(bool on) {
    const QSignalBlocker blocker(m_cropMode);
    m_cropMode->setChecked(on);
    m_cropMode->setText(on ? tr("Drag on the image…") : tr("Crop…"));
}

}  // namespace latent
