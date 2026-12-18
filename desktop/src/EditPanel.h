// The adjustment panel: looks, exposure, white balance, tonal controls, levels,
// tone curves, 8-band HSL, clarity, sharpening, noise reduction, and crop controls.
//
// The panel holds no imaging logic. It edits a plain LatentEditState and tells the window
// when it changed, distinguishing a drag (preview only, nothing written) from a release
// (commit a revision to the shared edit store).

#pragma once

#include <latent.h>

#include <QPointF>
#include <QVector>
#include <QWidget>

#include <array>
#include <cmath>

class QCheckBox;
class QComboBox;
class QLabel;
class QPushButton;
class QSlider;
class QTabWidget;

namespace latent {

/// Interactive 0..1 tone curve editor widget (click to add, drag to move, double-click to remove).
class ToneCurveWidget : public QWidget {
    Q_OBJECT
public:
    explicit ToneCurveWidget(QWidget *parent = nullptr);

    void setPoints(const QVector<QPointF> &pts);
    QVector<QPointF> points() const { return m_points; }
    void setCurveColor(const QColor &color);

signals:
    void curveChanged(bool committed);

protected:
    void paintEvent(QPaintEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mouseReleaseEvent(QMouseEvent *event) override;
    void mouseDoubleClickEvent(QMouseEvent *event) override;

private:
    QPointF fromWidget(const QPointF &p) const;
    QPointF toWidget(const QPointF &pt) const;
    int hitTest(const QPointF &pos) const;

    QVector<QPointF> m_points;
    QColor m_color;
    int m_dragIndex = -1;
};

class EditPanel : public QWidget {
    Q_OBJECT
public:
    explicit EditPanel(QWidget *parent = nullptr);

    /// Load a state into the controls without emitting stateChanged.
    void setState(const LatentEditState &state);
    LatentEditState state() const;

    void setHistoryEnabled(bool canUndo, bool canRedo);
    /// As-shot temperature for the Kelvin label; 0 means unknown (mired label instead).
    void setAsShotKelvin(double kelvin);
    /// One line saying which revision is applied and where it came from.
    void setSyncInfo(const QString &text);
    void setPhotoLoaded(bool loaded);
    /// Move the crop toggle button without emitting cropModeToggled.
    void setCropModeChecked(bool on);

signals:
    /// `committed` is false while a slider is being dragged, true on release.
    // Unqualified on purpose: LatentEditState is a global-scope C struct, and moc echoes
    // the signature text verbatim into code compiled inside namespace latent.
    void stateChanged(const LatentEditState &state, bool committed);
    void resetRequested();
    void undoRequested();
    void redoRequested();
    void beforePressed();
    void beforeReleased();
    void cropModeToggled(bool on);
    void cropCleared();

private:
    void emitChanged(bool committed);
    void refreshLabels();
    void loadSelectedHslBand();
    void loadSelectedCurveChannel();
    int sliderFor(float value) const;
    float valueOf(const QSlider *s) const;

    struct CropFields {
        float x = 0.0f;
        float y = 0.0f;
        float width = 1.0f;
        float height = 1.0f;
    };
    LatentEditState m_loadedState{};
    CropFields m_crop;
    bool m_cropEnabled = false;

    // Working copies of 8-band HSL and 4 curve channels (Luma, R, G, B).
    std::array<float, 8> m_hslHue{};
    std::array<float, 8> m_hslSat{};
    std::array<float, 8> m_hslLum{};
    std::array<QVector<QPointF>, 4> m_curves;

    QTabWidget *m_tabs = nullptr;

    // Basic tab
    QComboBox *m_look = nullptr;
    QSlider *m_exposure = nullptr;
    QSlider *m_temperature = nullptr;
    QSlider *m_tint = nullptr;
    QSlider *m_contrast = nullptr;
    QSlider *m_highlights = nullptr;
    QSlider *m_shadows = nullptr;
    QSlider *m_whites = nullptr;
    QSlider *m_blacks = nullptr;
    QSlider *m_saturation = nullptr;
    QLabel *m_exposureLabel = nullptr;
    QLabel *m_temperatureLabel = nullptr;
    QLabel *m_tintLabel = nullptr;
    QLabel *m_contrastLabel = nullptr;
    QLabel *m_highlightsLabel = nullptr;
    QLabel *m_shadowsLabel = nullptr;
    QLabel *m_whitesLabel = nullptr;
    QLabel *m_blacksLabel = nullptr;
    QLabel *m_saturationLabel = nullptr;

    // Tone tab (Levels + Curves)
    QSlider *m_levelsBlack = nullptr;
    QSlider *m_levelsGamma = nullptr;
    QSlider *m_levelsWhite = nullptr;
    QLabel *m_levelsBlackLabel = nullptr;
    QLabel *m_levelsGammaLabel = nullptr;
    QLabel *m_levelsWhiteLabel = nullptr;
    QComboBox *m_curveChannel = nullptr;
    ToneCurveWidget *m_curveWidget = nullptr;

    // Color tab (8-band HSL)
    QComboBox *m_hslBand = nullptr;
    QSlider *m_hslHueSlider = nullptr;
    QSlider *m_hslSatSlider = nullptr;
    QSlider *m_hslLumSlider = nullptr;
    QLabel *m_hslHueLabel = nullptr;
    QLabel *m_hslSatLabel = nullptr;
    QLabel *m_hslLumLabel = nullptr;
    QPushButton *m_hslResetBand = nullptr;

    // Detail tab (Clarity, Sharpening, NR)
    QSlider *m_clarity = nullptr;
    QSlider *m_sharpenAmount = nullptr;
    QSlider *m_sharpenRadius = nullptr;
    QSlider *m_sharpenThreshold = nullptr;
    QSlider *m_lumaNr = nullptr;
    QSlider *m_chromaNr = nullptr;
    QLabel *m_clarityLabel = nullptr;
    QLabel *m_sharpenAmountLabel = nullptr;
    QLabel *m_sharpenRadiusLabel = nullptr;
    QLabel *m_sharpenThresholdLabel = nullptr;
    QLabel *m_lumaNrLabel = nullptr;
    QLabel *m_chromaNrLabel = nullptr;

    // Optics tab (Distortion, Vignetting, Lateral CA, Defringe)
    QSlider *m_opticsDistortion = nullptr;
    QSlider *m_opticsDistortionK2 = nullptr;
    QSlider *m_opticsVignette = nullptr;
    QSlider *m_opticsVignetteMid = nullptr;
    QSlider *m_opticsCaRed = nullptr;
    QSlider *m_opticsCaBlue = nullptr;
    QSlider *m_opticsDefringePurple = nullptr;
    QSlider *m_opticsDefringeGreen = nullptr;
    QLabel *m_opticsDistortionLabel = nullptr;
    QLabel *m_opticsDistortionK2Label = nullptr;
    QLabel *m_opticsVignetteLabel = nullptr;
    QLabel *m_opticsVignetteMidLabel = nullptr;
    QLabel *m_opticsCaRedLabel = nullptr;
    QLabel *m_opticsCaBlueLabel = nullptr;
    QLabel *m_opticsDefringePurpleLabel = nullptr;
    QLabel *m_opticsDefringeGreenLabel = nullptr;
    QCheckBox *m_opticsAutoScale = nullptr;

    // Footer
    QLabel *m_cropLabel = nullptr;
    QLabel *m_wbNote = nullptr;
    QLabel *m_syncLabel = nullptr;
    double m_asShotKelvin = 0.0;
    QPushButton *m_reset = nullptr;
    QPushButton *m_undo = nullptr;
    QPushButton *m_redo = nullptr;
    QPushButton *m_before = nullptr;
    QPushButton *m_cropMode = nullptr;
    QPushButton *m_cropClear = nullptr;
    bool m_loading = false;
};

}  // namespace latent
