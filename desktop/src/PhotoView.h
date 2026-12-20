// The detail view: one image, with zoom and pan.
//
// Painting is plain QPainter over a QImage. Phase 1 has no GPU path; the spec's wgpu/Metal
// renderer is a later milestone and this widget is written so that swapping the paint
// implementation does not change how zoom, pan or provenance labelling behave.
//
// The provenance banner drawn over the image is not decoration. It is how the shell keeps
// the promise that a camera preview is never shown as if it were a Latent render.

#pragma once

#include <QImage>
#include <QRectF>
#include <QPointF>
#include <QString>
#include <QWidget>

namespace latent {

class PhotoView : public QWidget {
    Q_OBJECT
public:
    explicit PhotoView(QWidget *parent = nullptr);

    /// Show a decoded image. `provenance` is drawn over the image and must state whether it
    /// came from Latent's pipeline or from the camera.
    ///
    /// `preserveView` keeps the current zoom and pan when this is an update of the photo
    /// already on screen, so a slider tick does not jump back to fit.
    void setImage(const QImage &image, const QString &provenance, const QString &report,
                  bool preserveView = false);

    /// Clear the view and show a message instead.
    void showMessage(const QString &message);

    /// Show a small updating badge while a render runs. The last image stays visible.
    void setBusy(bool busy);
    bool isBusy() const { return m_busy; }

    /// Zoom so the whole image fits the viewport.
    void zoomToFit();
    /// Zoom to 1 image pixel per device-independent pixel.
    void zoomActual();
    /// Zoom by a factor about the viewport centre.
    void zoomBy(double factor);

    /// Enter or leave crop-drag mode. While on, dragging draws a rubber band instead of
    /// panning, and releasing commits it.
    void setCropMode(bool on);
    bool cropMode() const { return m_cropMode; }

    double zoom() const { return m_zoom; }
    bool hasImage() const { return !m_image.isNull(); }
    /// True when the whole image is fitted in the viewport, the usual editing view.
    bool isFitted() const;
    /// True when the current zoom is magnifying the displayed pixels and a full-resolution
    /// render would show more detail, matching Lightroom's switch to the original at 1:1.
    bool wantsFullResolution() const;
    QString report() const { return m_report; }

    QSize sizeHint() const override { return QSize(760, 520); }
    QSize minimumSizeHint() const override { return QSize(240, 180); }

signals:
    /// Emitted whenever the zoom level changes, so the status bar can show it.
    void zoomChanged(double zoom);
    /// A crop drag finished. The rectangle is in image-space fractions.
    void cropCommitted(const QRectF &normalized);

protected:
    void paintEvent(QPaintEvent *event) override;
    void wheelEvent(QWheelEvent *event) override;
    void mousePressEvent(QMouseEvent *event) override;
    void mouseMoveEvent(QMouseEvent *event) override;
    void mouseReleaseEvent(QMouseEvent *event) override;
    void mouseDoubleClickEvent(QMouseEvent *event) override;
    void resizeEvent(QResizeEvent *event) override;

private:
    QRectF imageRect() const;
    QPointF toImageSpace(const QPointF &widgetPos) const;
    void drawCropOverlay(QPainter &p);
    double fitZoom() const;
    void applyZoom(double zoom, QPointF anchorWidgetPos);
    void clampOffset();
    void drawProvenanceBanner(QPainter &p);

    QImage m_image;
    QString m_provenance;
    QString m_report;
    QString m_message;
    double m_zoom = 1.0;
    QPointF m_topLeft;  ///< image-space coordinate shown at the widget's top-left corner
    bool m_panning = false;
    QPoint m_lastMousePos;
    bool m_busy = false;
    bool m_fittedOnce = false;
    bool m_cropMode = false;
    QPoint m_cropStart;
    QRect m_cropDrag;
    bool m_cropDragging = false;
};

}  // namespace latent
