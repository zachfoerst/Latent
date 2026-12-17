#include "EditPanel.h"
#include "LatentCore.h"

#include <algorithm>
#include <cmath>

#include <QCheckBox>
#include <QComboBox>
#include <QGridLayout>
#include <QHBoxLayout>
#include <QLabel>
#include <QMouseEvent>
#include <QPainter>
#include <QPainterPath>
#include <QPushButton>
#include <QSignalBlocker>
#include <QSlider>
#include <QTabWidget>
#include <QVBoxLayout>

namespace latent {

namespace {
constexpr int kExposureMax = 500;
constexpr int kParamMax = 100;
constexpr int kLevelsScale = 100;
constexpr int kGammaMin = 20;   // 0.20
constexpr int kGammaMax = 300;  // 3.00
constexpr int kSharpenMax = 150;
constexpr int kRadiusMin = 5;   // 0.5 px
constexpr int kRadiusMax = 30;  // 3.0 px
constexpr int kThreshMax = 50;

QVector<QPointF> identityCurve() { return {QPointF(0.0, 0.0), QPointF(1.0, 1.0)}; }

QVector<QPointF> curveFromC(int32_t len, const float xs[16], const float ys[16]) {
    if (len < 2) {
        return identityCurve();
    }
    const int n = qBound(2, static_cast<int>(len), 16);
    QVector<QPointF> pts;
    pts.reserve(n);
    for (int i = 0; i < n; ++i) {
        pts.push_back(QPointF(qBound(0.0f, xs[i], 1.0f), qBound(0.0f, ys[i], 1.0f)));
    }
    return pts;
}

void curveToC(const QVector<QPointF> &pts, int32_t &len, float xs[16], float ys[16]) {
    const int n = qBound(0, static_cast<int>(pts.size()), 16);
    len = n;
    for (int i = 0; i < 16; ++i) {
        if (i < n) {
            xs[i] = static_cast<float>(pts[i].x());
            ys[i] = static_cast<float>(pts[i].y());
        } else {
            xs[i] = 0.0f;
            ys[i] = 0.0f;
        }
    }
}
}  // namespace

// ---------------------------------------------------------------------------
// ToneCurveWidget
// ---------------------------------------------------------------------------

ToneCurveWidget::ToneCurveWidget(QWidget *parent)
    : QWidget(parent), m_points(identityCurve()), m_color(QColor(235, 235, 240)) {
    setMinimumSize(180, 150);
    setMaximumHeight(180);
}

void ToneCurveWidget::setPoints(const QVector<QPointF> &pts) {
    m_points = pts.size() >= 2 ? pts : identityCurve();
    std::sort(m_points.begin(), m_points.end(),
              [](const QPointF &a, const QPointF &b) { return a.x() < b.x(); });
    update();
}

void ToneCurveWidget::setCurveColor(const QColor &color) {
    m_color = color;
    update();
}

QPointF ToneCurveWidget::fromWidget(const QPointF &p) const {
    const double pad = 10.0;
    const double w = std::max(1.0, width() - 2.0 * pad);
    const double h = std::max(1.0, height() - 2.0 * pad);
    const double x = qBound(0.0, (p.x() - pad) / w, 1.0);
    const double y = qBound(0.0, 1.0 - (p.y() - pad) / h, 1.0);
    return QPointF(x, y);
}

QPointF ToneCurveWidget::toWidget(const QPointF &pt) const {
    const double pad = 10.0;
    const double w = std::max(1.0, width() - 2.0 * pad);
    const double h = std::max(1.0, height() - 2.0 * pad);
    return QPointF(pad + pt.x() * w, pad + (1.0 - pt.y()) * h);
}

int ToneCurveWidget::hitTest(const QPointF &pos) const {
    int best = -1;
    double bestDist = 14.0;
    for (int i = 0; i < m_points.size(); ++i) {
        const QPointF wp = toWidget(m_points[i]);
        const double d = std::hypot(wp.x() - pos.x(), wp.y() - pos.y());
        if (d < bestDist) {
            bestDist = d;
            best = i;
        }
    }
    return best;
}

void ToneCurveWidget::paintEvent(QPaintEvent *) {
    QPainter p(this);
    p.setRenderHint(QPainter::Antialiasing, true);
    p.fillRect(rect(), QColor(24, 25, 29));

    const QRectF box = rect().adjusted(10, 10, -10, -10);
    p.setPen(QPen(QColor(55, 58, 66), 1.0));
    p.drawRect(box);
    for (int i = 1; i <= 3; ++i) {
        const double f = i * 0.25;
        p.drawLine(QPointF(box.left() + f * box.width(), box.top()),
                   QPointF(box.left() + f * box.width(), box.bottom()));
        p.drawLine(QPointF(box.left(), box.top() + f * box.height()),
                   QPointF(box.right(), box.top() + f * box.height()));
    }
    // Identity reference line
    p.setPen(QPen(QColor(80, 84, 94), 1.0, Qt::DashLine));
    p.drawLine(box.bottomLeft(), box.topRight());

    // Curve polyline
    if (m_points.size() >= 2) {
        QPainterPath path;
        path.moveTo(toWidget(m_points.first()));
        for (int i = 1; i < m_points.size(); ++i) {
            path.lineTo(toWidget(m_points[i]));
        }
        p.setPen(QPen(m_color, 2.0));
        p.drawPath(path);
    }

    // Control knots
    for (int i = 0; i < m_points.size(); ++i) {
        const QPointF wp = toWidget(m_points[i]);
        p.setBrush(i == m_dragIndex ? m_color : QColor(32, 34, 40));
        p.setPen(QPen(m_color, 1.8));
        p.drawEllipse(wp, 4.5, 4.5);
    }
}

void ToneCurveWidget::mousePressEvent(QMouseEvent *event) {
    if (!isEnabled() || event->button() != Qt::LeftButton) {
        return;
    }
    const int idx = hitTest(event->position());
    if (idx >= 0) {
        m_dragIndex = idx;
    } else if (m_points.size() < 16) {
        const QPointF pt = fromWidget(event->position());
        m_points.push_back(pt);
        std::sort(m_points.begin(), m_points.end(),
                  [](const QPointF &a, const QPointF &b) { return a.x() < b.x(); });
        m_dragIndex = hitTest(event->position());
        update();
        emit curveChanged(/*committed=*/false);
    }
}

void ToneCurveWidget::mouseMoveEvent(QMouseEvent *event) {
    if (m_dragIndex < 0 || m_dragIndex >= m_points.size()) {
        return;
    }
    QPointF pt = fromWidget(event->position());
    if (m_dragIndex == 0) {
        pt.setX(0.0);
    } else if (m_dragIndex == m_points.size() - 1) {
        pt.setX(1.0);
    } else {
        const double minX = m_points[m_dragIndex - 1].x() + 0.02;
        const double maxX = m_points[m_dragIndex + 1].x() - 0.02;
        pt.setX(qBound(minX, pt.x(), maxX));
    }
    m_points[m_dragIndex] = pt;
    update();
    emit curveChanged(/*committed=*/false);
}

void ToneCurveWidget::mouseReleaseEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton && m_dragIndex >= 0) {
        m_dragIndex = -1;
        update();
        emit curveChanged(/*committed=*/true);
    }
}

void ToneCurveWidget::mouseDoubleClickEvent(QMouseEvent *event) {
    if (!isEnabled()) {
        return;
    }
    const int idx = hitTest(event->position());
    if (idx > 0 && idx < m_points.size() - 1) {
        m_points.remove(idx);
        m_dragIndex = -1;
        update();
        emit curveChanged(/*committed=*/true);
    }
}

// ---------------------------------------------------------------------------
// EditPanel
// ---------------------------------------------------------------------------

EditPanel::EditPanel(QWidget *parent) : QWidget(parent) {
    for (auto &c : m_curves) {
        c = identityCurve();
    }

    auto *outer = new QVBoxLayout(this);
    outer->setContentsMargins(6, 6, 6, 6);
    outer->setSpacing(8);

    m_tabs = new QTabWidget(this);
    outer->addWidget(m_tabs);

    auto makeSliderRow = [this](QGridLayout *grid, int &row, const QString &name, QSlider *&slider,
                                QLabel *&label, int minVal, int maxVal, int defaultVal,
                                std::function<void(int)> onChange = nullptr) {
        auto *title = new QLabel(name, grid->parentWidget());
        slider = new QSlider(Qt::Horizontal, grid->parentWidget());
        slider->setRange(minVal, maxVal);
        slider->setValue(defaultVal);
        slider->setSingleStep(1);
        slider->setPageStep(std::max(1, (maxVal - minVal) / 10));
        label = new QLabel(QStringLiteral("0"), grid->parentWidget());
        label->setMinimumWidth(68);
        label->setAlignment(Qt::AlignRight | Qt::AlignVCenter);
        grid->addWidget(title, row, 0);
        grid->addWidget(slider, row, 1);
        grid->addWidget(label, row, 2);
        connect(slider, &QSlider::valueChanged, this, [this, slider, onChange](int v) {
            if (m_loading) {
                return;
            }
            if (onChange) {
                onChange(v);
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

    // ---- Tab 1: Basic ----
    {
        auto *tab = new QWidget(this);
        auto *grid = new QGridLayout(tab);
        int row = 0;

        auto *lookTitle = new QLabel(tr("Look"), tab);
        m_look = new QComboBox(tab);
        m_look->addItem(tr("Neutral"), 0);
        m_look->addItem(tr("Standard"), 1);
        m_look->addItem(tr("Portrait"), 2);
        m_look->addItem(tr("Vivid"), 3);
        grid->addWidget(lookTitle, row, 0);
        grid->addWidget(m_look, row, 1, 1, 2);
        connect(m_look, QOverload<int>::of(&QComboBox::currentIndexChanged), this, [this](int) {
            if (!m_loading) {
                emitChanged(/*committed=*/true);
            }
        });
        ++row;

        makeSliderRow(grid, row, tr("Exposure"), m_exposure, m_exposureLabel, -kExposureMax, kExposureMax, 0);
        makeSliderRow(grid, row, tr("Temperature"), m_temperature, m_temperatureLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Tint"), m_tint, m_tintLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Contrast"), m_contrast, m_contrastLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Highlights"), m_highlights, m_highlightsLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Shadows"), m_shadows, m_shadowsLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Whites"), m_whites, m_whitesLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Blacks"), m_blacks, m_blacksLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Saturation"), m_saturation, m_saturationLabel, -kParamMax, kParamMax, 0);
        grid->setRowStretch(row, 1);
        m_tabs->addTab(tab, tr("Basic"));
    }

    // ---- Tab 2: Tone (Levels + Curves) ----
    {
        auto *tab = new QWidget(this);
        auto *grid = new QGridLayout(tab);
        int row = 0;

        makeSliderRow(grid, row, tr("Black point"), m_levelsBlack, m_levelsBlackLabel, 0, 98, 0);
        makeSliderRow(grid, row, tr("Midtone gamma"), m_levelsGamma, m_levelsGammaLabel, kGammaMin, kGammaMax, 100);
        makeSliderRow(grid, row, tr("White point"), m_levelsWhite, m_levelsWhiteLabel, 2, kLevelsScale, kLevelsScale);

        auto *curveHeader = new QLabel(tr("Tone curve"), tab);
        m_curveChannel = new QComboBox(tab);
        m_curveChannel->addItem(tr("Luma"), 0);
        m_curveChannel->addItem(tr("Red"), 1);
        m_curveChannel->addItem(tr("Green"), 2);
        m_curveChannel->addItem(tr("Blue"), 3);
        grid->addWidget(curveHeader, row, 0);
        grid->addWidget(m_curveChannel, row, 1, 1, 2);
        connect(m_curveChannel, QOverload<int>::of(&QComboBox::currentIndexChanged), this,
                [this](int) { loadSelectedCurveChannel(); });
        ++row;

        m_curveWidget = new ToneCurveWidget(tab);
        grid->addWidget(m_curveWidget, row++, 0, 1, 3);
        connect(m_curveWidget, &ToneCurveWidget::curveChanged, this, [this](bool committed) {
            if (m_loading) {
                return;
            }
            const int ch = qBound(0, m_curveChannel->currentIndex(), 3);
            m_curves[ch] = m_curveWidget->points();
            emitChanged(committed);
        });

        auto *presetRow = new QHBoxLayout();
        auto addPreset = [&](const QString &label, QVector<QPointF> pts) {
            auto *btn = new QPushButton(label, tab);
            btn->setMinimumHeight(24);
            presetRow->addWidget(btn);
            connect(btn, &QPushButton::clicked, this, [this, pts] {
                const int ch = qBound(0, m_curveChannel->currentIndex(), 3);
                m_curves[ch] = pts;
                m_curveWidget->setPoints(pts);
                emitChanged(/*committed=*/true);
            });
        };
        addPreset(tr("Linear"), identityCurve());
        addPreset(tr("Gentle S"), {{0.0, 0.0}, {0.25, 0.20}, {0.75, 0.80}, {1.0, 1.0}});
        addPreset(tr("Strong S"), {{0.0, 0.0}, {0.25, 0.14}, {0.75, 0.86}, {1.0, 1.0}});
        addPreset(tr("Matte"), {{0.0, 0.07}, {0.25, 0.24}, {0.75, 0.78}, {1.0, 0.96}});
        grid->addLayout(presetRow, row++, 0, 1, 3);
        grid->setRowStretch(row, 1);
        m_tabs->addTab(tab, tr("Tone"));
    }

    // ---- Tab 3: Color (8-band HSL) ----
    {
        auto *tab = new QWidget(this);
        auto *grid = new QGridLayout(tab);
        int row = 0;

        auto *bandTitle = new QLabel(tr("Color band"), tab);
        m_hslBand = new QComboBox(tab);
        for (const char *name : {"Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"}) {
            m_hslBand->addItem(tr(name));
        }
        grid->addWidget(bandTitle, row, 0);
        grid->addWidget(m_hslBand, row, 1, 1, 2);
        connect(m_hslBand, QOverload<int>::of(&QComboBox::currentIndexChanged), this,
                [this](int) { loadSelectedHslBand(); });
        ++row;

        makeSliderRow(grid, row, tr("Hue"), m_hslHueSlider, m_hslHueLabel, -kParamMax, kParamMax, 0,
                      [this](int v) { m_hslHue[qBound(0, m_hslBand->currentIndex(), 7)] = static_cast<float>(v); });
        makeSliderRow(grid, row, tr("Saturation"), m_hslSatSlider, m_hslSatLabel, -kParamMax, kParamMax, 0,
                      [this](int v) { m_hslSat[qBound(0, m_hslBand->currentIndex(), 7)] = static_cast<float>(v); });
        makeSliderRow(grid, row, tr("Luminance"), m_hslLumSlider, m_hslLumLabel, -kParamMax, kParamMax, 0,
                      [this](int v) { m_hslLum[qBound(0, m_hslBand->currentIndex(), 7)] = static_cast<float>(v); });

        m_hslResetBand = new QPushButton(tr("Reset band"), tab);
        grid->addWidget(m_hslResetBand, row++, 0, 1, 3);
        connect(m_hslResetBand, &QPushButton::clicked, this, [this] {
            const int b = qBound(0, m_hslBand->currentIndex(), 7);
            m_hslHue[b] = 0.0f;
            m_hslSat[b] = 0.0f;
            m_hslLum[b] = 0.0f;
            loadSelectedHslBand();
            emitChanged(/*committed=*/true);
        });
        grid->setRowStretch(row, 1);
        m_tabs->addTab(tab, tr("HSL"));
    }

    // ---- Tab 4: Detail (Clarity, Sharpening, NR) ----
    {
        auto *tab = new QWidget(this);
        auto *grid = new QGridLayout(tab);
        int row = 0;

        makeSliderRow(grid, row, tr("Clarity"), m_clarity, m_clarityLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Sharpen"), m_sharpenAmount, m_sharpenAmountLabel, 0, kSharpenMax, 0);
        makeSliderRow(grid, row, tr("Radius"), m_sharpenRadius, m_sharpenRadiusLabel, kRadiusMin, kRadiusMax, 10);
        makeSliderRow(grid, row, tr("Threshold"), m_sharpenThreshold, m_sharpenThresholdLabel, 0, kThreshMax, 0);
        makeSliderRow(grid, row, tr("Luma NR"), m_lumaNr, m_lumaNrLabel, 0, kParamMax, 0);
        makeSliderRow(grid, row, tr("Chroma NR"), m_chromaNr, m_chromaNrLabel, 0, kParamMax, 0);
        grid->setRowStretch(row, 1);
        m_tabs->addTab(tab, tr("Detail"));
    }

    // ---- Tab 5: Optics (Distortion, Vignetting, Lateral CA, Defringe) ----
    {
        auto *tab = new QWidget(this);
        auto *grid = new QGridLayout(tab);
        int row = 0;

        makeSliderRow(grid, row, tr("Distortion"), m_opticsDistortion, m_opticsDistortionLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Moustache K2"), m_opticsDistortionK2, m_opticsDistortionK2Label, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Vignette"), m_opticsVignette, m_opticsVignetteLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Midpoint"), m_opticsVignetteMid, m_opticsVignetteMidLabel, 0, kParamMax, 50);
        makeSliderRow(grid, row, tr("Red/Cyan CA"), m_opticsCaRed, m_opticsCaRedLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Blue/Yel CA"), m_opticsCaBlue, m_opticsCaBlueLabel, -kParamMax, kParamMax, 0);
        makeSliderRow(grid, row, tr("Defringe Prp"), m_opticsDefringePurple, m_opticsDefringePurpleLabel, 0, kParamMax, 0);
        makeSliderRow(grid, row, tr("Defringe Grn"), m_opticsDefringeGreen, m_opticsDefringeGreenLabel, 0, kParamMax, 0);

        m_opticsAutoScale = new QCheckBox(tr("Auto-crop distortion corners"), tab);
        m_opticsAutoScale->setChecked(true);
        grid->addWidget(m_opticsAutoScale, row++, 0, 1, 3);
        connect(m_opticsAutoScale, &QCheckBox::toggled, this, [this](bool) {
            if (!m_loading) {
                emitChanged(/*committed=*/true);
            }
        });
        grid->setRowStretch(row, 1);
        m_tabs->addTab(tab, tr("Optics"));
    }

    // ---- Shared footer ----
    m_wbNote = new QLabel(this);
    m_wbNote->setWordWrap(true);
    m_wbNote->setStyleSheet(QStringLiteral("color: #8a8f98;"));
    outer->addWidget(m_wbNote);

    m_cropLabel = new QLabel(tr("Crop: none"), this);
    m_cropLabel->setWordWrap(true);
    outer->addWidget(m_cropLabel);

    auto *buttons = new QWidget(this);
    auto *buttonRow = new QGridLayout(buttons);
    buttonRow->setContentsMargins(0, 0, 0, 0);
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
    outer->addWidget(buttons);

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

    m_syncLabel = new QLabel(this);
    m_syncLabel->setWordWrap(true);
    outer->addWidget(m_syncLabel);

    LatentEditState initial{};
    initial.levels_gamma = 1.0f;
    initial.levels_white = 1.0f;
    initial.sharpen_radius = 1.0f;
    initial.optics_vignette_midpoint = 50.0f;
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
        m_wbNote->setText(tr("As shot ≈ %1 K (relative mireds stored).")
                              .arg(std::lround(kelvin / 10.0) * 10));
    } else {
        m_wbNote->setText(tr("Temperature shown in mireds relative to as shot."));
    }
    refreshLabels();
}

void EditPanel::setSyncInfo(const QString &text) { m_syncLabel->setText(text); }

void EditPanel::loadSelectedHslBand() {
    const int b = qBound(0, m_hslBand->currentIndex(), 7);
    const bool prev = m_loading;
    m_loading = true;
    m_hslHueSlider->setValue(sliderFor(m_hslHue[b]));
    m_hslSatSlider->setValue(sliderFor(m_hslSat[b]));
    m_hslLumSlider->setValue(sliderFor(m_hslLum[b]));
    m_loading = prev;
    refreshLabels();
}

void EditPanel::loadSelectedCurveChannel() {
    const int ch = qBound(0, m_curveChannel->currentIndex(), 3);
    static const QColor kColors[4] = {
        QColor(235, 235, 240), QColor(235, 95, 95), QColor(95, 210, 120), QColor(100, 155, 240),
    };
    m_curveWidget->setCurveColor(kColors[ch]);
    m_curveWidget->setPoints(m_curves[ch]);
}

void EditPanel::setState(const LatentEditState &state) {
    m_loadedState = state;
    m_loading = true;
    m_look->setCurrentIndex(qBound(0, state.look, m_look->count() - 1));
    m_exposure->setValue(qBound(-kExposureMax,
                                static_cast<int>(std::lround(state.exposure_stops * 100.0f)),
                                kExposureMax));
    m_temperature->setValue(sliderFor(state.temperature));
    m_tint->setValue(sliderFor(state.tint));
    m_contrast->setValue(sliderFor(state.contrast));
    m_highlights->setValue(sliderFor(state.highlights));
    m_shadows->setValue(sliderFor(state.shadows));
    m_whites->setValue(sliderFor(state.whites));
    m_blacks->setValue(sliderFor(state.blacks));
    m_saturation->setValue(sliderFor(state.saturation));

    const float lvBlack = state.levels_black;
    const float lvGamma = state.levels_gamma <= 0.0f ? 1.0f : state.levels_gamma;
    const float lvWhite = state.levels_white <= 0.0f ? 1.0f : state.levels_white;
    m_levelsBlack->setValue(qBound(0, static_cast<int>(std::lround(lvBlack * kLevelsScale)), 98));
    m_levelsGamma->setValue(qBound(kGammaMin, static_cast<int>(std::lround(lvGamma * 100.0f)), kGammaMax));
    m_levelsWhite->setValue(qBound(2, static_cast<int>(std::lround(lvWhite * kLevelsScale)), kLevelsScale));

    m_curves[0] = curveFromC(state.curve_luma_len, state.curve_luma_x, state.curve_luma_y);
    m_curves[1] = curveFromC(state.curve_red_len, state.curve_red_x, state.curve_red_y);
    m_curves[2] = curveFromC(state.curve_green_len, state.curve_green_x, state.curve_green_y);
    m_curves[3] = curveFromC(state.curve_blue_len, state.curve_blue_x, state.curve_blue_y);
    loadSelectedCurveChannel();

    for (int i = 0; i < 8; ++i) {
        m_hslHue[i] = state.hsl_hue[i];
        m_hslSat[i] = state.hsl_sat[i];
        m_hslLum[i] = state.hsl_lum[i];
    }
    loadSelectedHslBand();

    m_clarity->setValue(sliderFor(state.clarity));
    m_sharpenAmount->setValue(qBound(0, static_cast<int>(std::lround(state.sharpen_amount)), kSharpenMax));
    const float rad = state.sharpen_radius <= 0.0f ? 1.0f : state.sharpen_radius;
    m_sharpenRadius->setValue(qBound(kRadiusMin, static_cast<int>(std::lround(rad * 10.0f)), kRadiusMax));
    m_sharpenThreshold->setValue(qBound(0, static_cast<int>(std::lround(state.sharpen_threshold)), kThreshMax));
    m_lumaNr->setValue(qBound(0, static_cast<int>(std::lround(state.luma_nr)), kParamMax));
    m_chromaNr->setValue(qBound(0, static_cast<int>(std::lround(state.chroma_nr)), kParamMax));

    m_opticsDistortion->setValue(sliderFor(state.optics_distortion));
    m_opticsDistortionK2->setValue(sliderFor(state.optics_distortion_k2));
    m_opticsVignette->setValue(sliderFor(state.optics_vignette));
    const float vMid = (state.optics_vignette_midpoint <= 0.0f && state.optics_vignette == 0.0f)
        ? 50.0f : state.optics_vignette_midpoint;
    m_opticsVignetteMid->setValue(qBound(0, static_cast<int>(std::lround(vMid)), kParamMax));
    m_opticsCaRed->setValue(sliderFor(state.optics_ca_red));
    m_opticsCaBlue->setValue(sliderFor(state.optics_ca_blue));
    m_opticsDefringePurple->setValue(qBound(0, static_cast<int>(std::lround(state.optics_defringe_purple)), kParamMax));
    m_opticsDefringeGreen->setValue(qBound(0, static_cast<int>(std::lround(state.optics_defringe_green)), kParamMax));
    m_opticsAutoScale->setChecked(state.optics_disable_auto_scale == 0);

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
    s.look = m_look->currentIndex();
    s.exposure_stops = m_exposure->value() == std::lround(m_loadedState.exposure_stops * 100)
        ? m_loadedState.exposure_stops : static_cast<float>(m_exposure->value()) / 100.0f;
    s.temperature = sliderFor(m_loadedState.temperature) == m_temperature->value()
        ? m_loadedState.temperature : valueOf(m_temperature);
    s.tint = sliderFor(m_loadedState.tint) == m_tint->value()
        ? m_loadedState.tint : valueOf(m_tint);
    s.contrast = sliderFor(m_loadedState.contrast) == m_contrast->value()
        ? m_loadedState.contrast : valueOf(m_contrast);
    s.highlights = sliderFor(m_loadedState.highlights) == m_highlights->value()
        ? m_loadedState.highlights : valueOf(m_highlights);
    s.shadows = sliderFor(m_loadedState.shadows) == m_shadows->value()
        ? m_loadedState.shadows : valueOf(m_shadows);
    s.whites = sliderFor(m_loadedState.whites) == m_whites->value()
        ? m_loadedState.whites : valueOf(m_whites);
    s.blacks = sliderFor(m_loadedState.blacks) == m_blacks->value()
        ? m_loadedState.blacks : valueOf(m_blacks);
    s.saturation = sliderFor(m_loadedState.saturation) == m_saturation->value()
        ? m_loadedState.saturation : valueOf(m_saturation);

    s.levels_black = static_cast<float>(m_levelsBlack->value()) / static_cast<float>(kLevelsScale);
    s.levels_gamma = static_cast<float>(m_levelsGamma->value()) / 100.0f;
    s.levels_white = static_cast<float>(m_levelsWhite->value()) / static_cast<float>(kLevelsScale);

    curveToC(m_curves[0], s.curve_luma_len, s.curve_luma_x, s.curve_luma_y);
    curveToC(m_curves[1], s.curve_red_len, s.curve_red_x, s.curve_red_y);
    curveToC(m_curves[2], s.curve_green_len, s.curve_green_x, s.curve_green_y);
    curveToC(m_curves[3], s.curve_blue_len, s.curve_blue_x, s.curve_blue_y);

    for (int i = 0; i < 8; ++i) {
        s.hsl_hue[i] = m_hslHue[i];
        s.hsl_sat[i] = m_hslSat[i];
        s.hsl_lum[i] = m_hslLum[i];
    }

    s.clarity = valueOf(m_clarity);
    s.sharpen_amount = valueOf(m_sharpenAmount);
    s.sharpen_radius = static_cast<float>(m_sharpenRadius->value()) / 10.0f;
    s.sharpen_threshold = valueOf(m_sharpenThreshold);
    s.luma_nr = valueOf(m_lumaNr);
    s.chroma_nr = valueOf(m_chromaNr);

    s.optics_distortion = valueOf(m_opticsDistortion);
    s.optics_distortion_k2 = valueOf(m_opticsDistortionK2);
    s.optics_vignette = valueOf(m_opticsVignette);
    s.optics_vignette_midpoint = valueOf(m_opticsVignetteMid);
    s.optics_ca_red = valueOf(m_opticsCaRed);
    s.optics_ca_blue = valueOf(m_opticsCaBlue);
    s.optics_defringe_purple = valueOf(m_opticsDefringePurple);
    s.optics_defringe_green = valueOf(m_opticsDefringeGreen);
    s.optics_disable_auto_scale = m_opticsAutoScale->isChecked() ? 0 : 1;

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
    m_highlightsLabel->setText(signedInt(m_highlights->value()));
    m_shadowsLabel->setText(signedInt(m_shadows->value()));
    m_whitesLabel->setText(signedInt(m_whites->value()));
    m_blacksLabel->setText(signedInt(m_blacks->value()));
    m_saturationLabel->setText(signedInt(m_saturation->value()));

    m_levelsBlackLabel->setText(QStringLiteral("%1%").arg(m_levelsBlack->value()));
    m_levelsGammaLabel->setText(QStringLiteral("%1").arg(m_levelsGamma->value() / 100.0, 0, 'f', 2));
    m_levelsWhiteLabel->setText(QStringLiteral("%1%").arg(m_levelsWhite->value()));

    m_hslHueLabel->setText(signedInt(m_hslHueSlider->value()));
    m_hslSatLabel->setText(signedInt(m_hslSatSlider->value()));
    m_hslLumLabel->setText(signedInt(m_hslLumSlider->value()));

    m_clarityLabel->setText(signedInt(m_clarity->value()));
    m_sharpenAmountLabel->setText(QString::number(m_sharpenAmount->value()));
    m_sharpenRadiusLabel->setText(QStringLiteral("%1 px").arg(m_sharpenRadius->value() / 10.0, 0, 'f', 1));
    m_sharpenThresholdLabel->setText(QString::number(m_sharpenThreshold->value()));
    m_lumaNrLabel->setText(QString::number(m_lumaNr->value()));
    m_chromaNrLabel->setText(QString::number(m_chromaNr->value()));

    m_opticsDistortionLabel->setText(signedInt(m_opticsDistortion->value()));
    m_opticsDistortionK2Label->setText(signedInt(m_opticsDistortionK2->value()));
    m_opticsVignetteLabel->setText(signedInt(m_opticsVignette->value()));
    m_opticsVignetteMidLabel->setText(QString::number(m_opticsVignetteMid->value()));
    m_opticsCaRedLabel->setText(signedInt(m_opticsCaRed->value()));
    m_opticsCaBlueLabel->setText(signedInt(m_opticsCaBlue->value()));
    m_opticsDefringePurpleLabel->setText(QString::number(m_opticsDefringePurple->value()));
    m_opticsDefringeGreenLabel->setText(QString::number(m_opticsDefringeGreen->value()));
}

void EditPanel::emitChanged(bool committed) { emit stateChanged(state(), committed); }

void EditPanel::setHistoryEnabled(bool canUndo, bool canRedo) {
    m_undo->setEnabled(canUndo);
    m_redo->setEnabled(canRedo);
}

void EditPanel::setPhotoLoaded(bool loaded) {
    m_tabs->setEnabled(loaded);
    for (QWidget *w : {static_cast<QWidget *>(m_reset), static_cast<QWidget *>(m_undo),
                       static_cast<QWidget *>(m_redo), static_cast<QWidget *>(m_before),
                       static_cast<QWidget *>(m_cropMode), static_cast<QWidget *>(m_cropClear)}) {
        w->setEnabled(loaded);
    }
}

void EditPanel::setCropModeChecked(bool on) {
    const QSignalBlocker blocker(m_cropMode);
    m_cropMode->setChecked(on);
    m_cropMode->setText(on ? tr("Drag on the image…") : tr("Crop…"));
}

}  // namespace latent
