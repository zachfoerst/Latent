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
#include <QTimer>
#include <QWidget>

#include "LatentCore.h"

namespace latent {

class PhotoView : public QWidget {
    Q_OBJECT
public:
    explicit PhotoView(QWidget *parent = nullptr);

    /// Show a decoded image. `provenance` is drawn over the image and must state whether it
    /// came from Latent's pipeline or from the camera.
    ///
    /// `fullSize` is the size of the full-resolution photo `image` stands for. Zoom and pan
    /// are measured in those pixels, so replacing a reduced preview with the full render
    /// does not move the picture. The current zoom and pan are kept when `photoId` is the
    /// photo already on screen and its shape has not changed.
    void setImage(const RenderedImage &image, const QSize &fullSize, const QString &photoId);

    /// Clear the view and show a message instead.
    void showMessage(const QString &message);

    /// Tell the view whether a newer image is on its way. The current one stays visible.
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
    QVector<QImage> m_reduced;
    QSize m_fullSize;
    QString m_photoId;
    QString m_provenance;
    QString m_report;
    QString m_message;
    double m_zoom = 1.0;
    QPointF m_topLeft;  ///< image-space coordinate shown at the widget's top-left corner
    bool m_panning = false;
    QPoint m_lastMousePos;
    bool m_busy = false;
    QTimer m_busyDelay;       ///< keeps the badge from flickering during quick updates
    bool m_fit = true;        ///< follow the window size until the user zooms or pans
    bool m_cropMode = false;
    QPoint m_cropStart;
    QRect m_cropDrag;
    bool m_cropDragging = false;
};

}  // namespace latent
