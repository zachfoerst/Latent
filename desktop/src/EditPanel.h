// The adjustment panel: exposure, white balance, contrast, saturation, crop controls.
//
// The panel holds no imaging logic. It edits a plain LatentEditState and tells the window
// when it changed, distinguishing a drag (preview only, nothing written) from a release
// (commit a revision to the shared edit store). That distinction is what keeps a slider drag from writing a
// history row per tick while still persisting the result (spec section 2).

#pragma once

#include <latent.h>

#include <QWidget>

#include <cmath>

class QSlider;
class QLabel;
class QPushButton;

namespace latent {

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
    int sliderFor(float value) const;
    float valueOf(const QSlider *s) const;

    /// Crop rectangle, owned here so the panel can report a complete state. The window
    /// writes it when a drag on the image commits a crop.
    struct CropFields {
        float x = 0.0f;
        float y = 0.0f;
        float width = 1.0f;
        float height = 1.0f;
    };
    LatentEditState m_loadedState{};
    CropFields m_crop;
    bool m_cropEnabled = false;

    QSlider *m_exposure = nullptr;
    QSlider *m_temperature = nullptr;
    QSlider *m_tint = nullptr;
    QSlider *m_contrast = nullptr;
    QSlider *m_saturation = nullptr;
    QLabel *m_exposureLabel = nullptr;
    QLabel *m_temperatureLabel = nullptr;
    QLabel *m_tintLabel = nullptr;
    QLabel *m_contrastLabel = nullptr;
    QLabel *m_saturationLabel = nullptr;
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
