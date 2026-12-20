#include "PhotoView.h"

#include <QFont>
#include <QFontMetrics>
#include <QMouseEvent>
#include <QPainter>
#include <QPaintEvent>
#include <QResizeEvent>
#include <QWheelEvent>

#include <algorithm>
#include <cmath>

namespace latent {

namespace {
constexpr double kMinZoom = 0.02;
constexpr double kMaxZoom = 32.0;
constexpr double kZoomStep = 1.25;
}  // namespace

PhotoView::PhotoView(QWidget *parent) : QWidget(parent) {
    setMouseTracking(false);
    setFocusPolicy(Qt::StrongFocus);
    // An opaque background saves Qt from compositing the parent through us on every pan.
    setAttribute(Qt::WA_OpaquePaintEvent, true);
}

void PhotoView::setImage(const QImage &image, const QString &provenance, const QString &report,
                         bool preserveView) {
    const bool hadImage = !m_image.isNull();
    const bool fitted = hadImage && std::abs(m_zoom - fitZoom()) < 1e-3;
    const QSize oldSize = m_image.size();
    const double oldW = hadImage ? static_cast<double>(m_image.width()) : 1.0;
    const QPointF oldCenter = m_topLeft + QPointF(width() / (2.0 * m_zoom), height() / (2.0 * m_zoom));

    // The worker already delivers RGB32. Keep that buffer so a slider tick is one paint.
    m_image = image.format() == QImage::Format_RGB32 ? image
                                                    : image.convertToFormat(QImage::Format_RGB32);
    m_provenance = provenance;
    m_report = report;
    m_message.clear();
    m_busy = false;

    if (!preserveView || !hadImage || m_image.isNull()) {
        m_fittedOnce = false;
        zoomToFit();
        return;
    }

    if (fitted) {
        // A same-size proxy update must not recompute fit zoom or emit another zoom
        // change. Capture One leaves the viewer geometry alone while a slider moves.
        if (m_image.size() != oldSize) {
            zoomToFit();
        } else {
            clampOffset();
            update();
        }
        return;
    }

    const double scaleX = static_cast<double>(m_image.width()) / oldW;
    m_zoom = std::clamp(m_zoom / scaleX, kMinZoom, kMaxZoom);
    const QPointF newCenter(oldCenter.x() * scaleX, oldCenter.y() * scaleX);
    m_topLeft = newCenter - QPointF(width() / (2.0 * m_zoom), height() / (2.0 * m_zoom));
    clampOffset();
    m_fittedOnce = true;
    emit zoomChanged(m_zoom);
    update();
}

void PhotoView::showMessage(const QString &message) {
    m_image = QImage();
    m_provenance.clear();
    m_report.clear();
    m_message = message;
    m_busy = false;
    update();
}

void PhotoView::setBusy(bool busy) {
    if (m_busy == busy) {
        return;
    }
    m_busy = busy;
    // The current frame stays on screen while a render runs. Repainting only matters
    // when there is no image yet and the decoding message is visible.
    if (m_image.isNull()) {
        update();
    }
}

double PhotoView::fitZoom() const {
    if (m_image.isNull() || width() <= 0 || height() <= 0) {
        return 1.0;
    }
    const double zx = static_cast<double>(width()) / m_image.width();
    const double zy = static_cast<double>(height()) / m_image.height();
    return std::min(zx, zy);
}

QRectF PhotoView::imageRect() const {
    if (m_image.isNull()) {
        return QRectF();
    }
    return QRectF(-m_topLeft.x() * m_zoom, -m_topLeft.y() * m_zoom, m_image.width() * m_zoom,
                  m_image.height() * m_zoom);
}

void PhotoView::clampOffset() {
    if (m_image.isNull()) {
        m_topLeft = QPointF(0, 0);
        return;
    }
    const double imgW = m_image.width();
    const double imgH = m_image.height();
    const double viewW = width() / m_zoom;
    const double viewH = height() / m_zoom;

    // Keep at least a quarter of the image on screen so the user cannot lose it entirely.
    const double keepX = std::min(viewW, imgW) * 0.25;
    const double keepY = std::min(viewH, imgH) * 0.25;
    m_topLeft.setX(std::clamp(m_topLeft.x(), keepX - viewW, imgW - keepX));
    m_topLeft.setY(std::clamp(m_topLeft.y(), keepY - viewH, imgH - keepY));
}

void PhotoView::applyZoom(double zoom, QPointF anchorWidgetPos) {
    const double clamped = std::clamp(zoom, kMinZoom, kMaxZoom);
    if (std::abs(clamped - m_zoom) < 1e-9 || m_image.isNull()) {
        return;
    }
    // Hold the image point under the anchor fixed on screen.
    const QPointF imageAtAnchor = m_topLeft + anchorWidgetPos / m_zoom;
    m_zoom = clamped;
    m_topLeft = imageAtAnchor - anchorWidgetPos / m_zoom;
    clampOffset();
    emit zoomChanged(m_zoom);
    update();
}

void PhotoView::zoomToFit() {
    if (m_image.isNull()) {
        return;
    }
    m_zoom = std::clamp(fitZoom(), kMinZoom, kMaxZoom);
    // Centre the image.
    m_topLeft = QPointF((m_image.width() - width() / m_zoom) / 2.0,
                        (m_image.height() - height() / m_zoom) / 2.0);
    clampOffset();
    m_fittedOnce = true;
    emit zoomChanged(m_zoom);
    update();
}

void PhotoView::zoomActual() { applyZoom(1.0, QPointF(width() / 2.0, height() / 2.0)); }

bool PhotoView::isFitted() const {
    return !m_image.isNull() && std::abs(m_zoom - fitZoom()) < 1e-3;
}

bool PhotoView::wantsFullResolution() const {
    // Below 1:1 the viewer is scaling the current frame down or only slightly up. A
    // screen-sized proxy is enough there. At 1:1 and above, Lightroom and Capture One
    // switch to the original so focus and noise can be judged.
    return !m_image.isNull() && !isFitted() && m_zoom >= 0.99;
}

void PhotoView::setCropMode(bool on) {
    m_cropMode = on;
    m_cropDragging = false;
    setCursor(on ? Qt::CrossCursor : (m_image.isNull() ? Qt::ArrowCursor : Qt::OpenHandCursor));
    update();
}

QPointF PhotoView::toImageSpace(const QPointF &widgetPos) const {
    return m_topLeft + widgetPos / m_zoom;
}

void PhotoView::drawCropOverlay(QPainter &p) {
    if (!m_cropDragging || !m_cropDrag.isValid()) return;
    p.save();
    p.setClipRegion(QRegion(rect()).subtracted(QRegion(m_cropDrag)));
    p.fillRect(rect(), QColor(0, 0, 0, 110));
    p.restore();
    p.setPen(QPen(QColor(240, 200, 60), 2));
    p.setBrush(Qt::NoBrush);
    p.drawRect(m_cropDrag);
}

void PhotoView::zoomBy(double factor) {
    applyZoom(m_zoom * factor, QPointF(width() / 2.0, height() / 2.0));
}

void PhotoView::wheelEvent(QWheelEvent *event) {
    if (m_image.isNull()) {
        event->ignore();
        return;
    }
    // angleDelta().y() is in 1/8 degree units; one notch is 120.
    const double notches = event->angleDelta().y() / 120.0;
    if (std::abs(notches) < 1e-6) {
        event->ignore();
        return;
    }
    const double factor = std::pow(kZoomStep, notches);
    applyZoom(m_zoom * factor, event->position());
    event->accept();
}

void PhotoView::mousePressEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton && m_cropMode && !m_image.isNull()) {
        m_cropDragging = true;
        m_cropStart = event->pos();
        m_cropDrag = QRect(m_cropStart, m_cropStart);
        update();
        event->accept();
        return;
    }
    if (event->button() == Qt::LeftButton && !m_image.isNull()) {
        m_panning = true;
        m_lastMousePos = event->pos();
        setCursor(Qt::ClosedHandCursor);
        event->accept();
        return;
    }
    QWidget::mousePressEvent(event);
}

void PhotoView::mouseMoveEvent(QMouseEvent *event) {
    if (m_cropDragging) {
        m_cropDrag = QRect(m_cropStart, event->pos()).normalized();
        update();
        event->accept();
        return;
    }
    if (m_panning) {
        const QPoint delta = event->pos() - m_lastMousePos;
        m_lastMousePos = event->pos();
        m_topLeft -= QPointF(delta.x() / m_zoom, delta.y() / m_zoom);
        clampOffset();
        update();
        event->accept();
        return;
    }
    QWidget::mouseMoveEvent(event);
}

void PhotoView::mouseReleaseEvent(QMouseEvent *event) {
    if (event->button() == Qt::LeftButton && m_cropDragging) {
        m_cropDragging = false;
        const QRectF img = imageRect();
        if (m_cropDrag.width() >= 8 && m_cropDrag.height() >= 8 && img.isValid() && m_zoom > 0) {
            QRectF dragged = QRectF(m_cropDrag).intersected(img);
            if (dragged.width() >= 4 && dragged.height() >= 4) {
                QRectF normalized((dragged.x() - img.x()) / img.width(),
                                  (dragged.y() - img.y()) / img.height(),
                                  dragged.width() / img.width(),
                                  dragged.height() / img.height());
                emit cropCommitted(normalized);
            }
        }
        update();
        event->accept();
        return;
    }
    if (event->button() == Qt::LeftButton && m_panning) {
        m_panning = false;
        setCursor(Qt::OpenHandCursor);
        event->accept();
        return;
    }
    QWidget::mouseReleaseEvent(event);
}

void PhotoView::mouseDoubleClickEvent(QMouseEvent *event) {
    if (m_image.isNull()) {
        return;
    }
    // Double-click toggles between fit and 100%, the behaviour a culling workflow wants.
    if (std::abs(m_zoom - fitZoom()) < 1e-3) {
        applyZoom(1.0, event->position());
    } else {
        zoomToFit();
    }
    event->accept();
}

void PhotoView::resizeEvent(QResizeEvent *event) {
    QWidget::resizeEvent(event);
    if (!m_image.isNull() && !m_fittedOnce) {
        zoomToFit();
    } else if (!m_image.isNull()) {
        clampOffset();
    }
}

void PhotoView::drawProvenanceBanner(QPainter &p) {
    if (m_provenance.isEmpty()) {
        return;
    }
    QFont f = p.font();
    f.setPointSize(10);
    f.setBold(true);
    p.setFont(f);
    const QFontMetrics fm(f);

    const bool isLatentRender = m_provenance.contains(QStringLiteral("Latent render"));
    const QColor bg = isLatentRender ? QColor(24, 78, 46, 225) : QColor(120, 74, 16, 225);
    const QString text = QStringLiteral("%1   ·   %2%")
                             .arg(m_provenance)
                             .arg(m_zoom * 100.0, 0, 'f', 0);

    const QRect bounds = fm.boundingRect(text).adjusted(-10, -5, 10, 5);
    const QRect box(8, 8, bounds.width(), bounds.height());
    p.setPen(Qt::NoPen);
    p.setBrush(bg);
    p.drawRoundedRect(box, 4, 4);
    p.setPen(Qt::white);
    p.drawText(box, Qt::AlignCenter, text);
}

void PhotoView::paintEvent(QPaintEvent *) {
    QPainter p(this);
    p.fillRect(rect(), QColor(28, 29, 33));

    if (m_image.isNull()) {
        p.setPen(QColor(150, 155, 165));
        const QString text = m_busy
                                 ? QStringLiteral("Decoding RAW…\nLibRaw demosaic → ACEScg → display profile")
                                 : (m_message.isEmpty()
                                        ? QStringLiteral("Select a photo to decode and view it")
                                        : m_message);
        p.drawText(rect().adjusted(24, 24, -24, -24), Qt::AlignCenter | Qt::TextWordWrap, text);
        return;
    }

    p.setRenderHint(QPainter::SmoothPixmapTransform, m_zoom < 1.0);
    const QRectF target = imageRect();
    p.drawImage(target, m_image);

    // A 1px frame makes the image extent obvious when zoomed to fit on a dark background.
    p.setPen(QColor(70, 74, 82));
    p.setBrush(Qt::NoBrush);
    p.drawRect(target);

    drawCropOverlay(p);
    drawProvenanceBanner(p);

}

}  // namespace latent
