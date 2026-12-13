import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import '../../core/models.dart';
import '../theme.dart';

/// Custom-painted darkroom crop overlay with crisp L-bracket corner handles,
/// rule-of-thirds guides, and drag-to-move body.
class CropOverlayWidget extends StatefulWidget {
  final CropRect crop;
  final ValueChanged<CropRect> onChanged;
  final VoidCallback onCommit;

  const CropOverlayWidget({
    super.key,
    required this.crop,
    required this.onChanged,
    required this.onCommit,
  });

  @override
  State<CropOverlayWidget> createState() => _CropOverlayWidgetState();
}

enum _DragHandle { body, tl, tr, bl, br }

class _CropOverlayWidgetState extends State<CropOverlayWidget> {
  _DragHandle? _active;
  CropRect _startCrop = const CropRect();
  Offset _startPos = Offset.zero;
  static const double _minSize = 0.05;

  _DragHandle? _hitTest(Offset pos, Rect r) {
    const hit = 28.0;
    if ((pos - r.topLeft).distance <= hit) return _DragHandle.tl;
    if ((pos - r.topRight).distance <= hit) return _DragHandle.tr;
    if ((pos - r.bottomLeft).distance <= hit) return _DragHandle.bl;
    if ((pos - r.bottomRight).distance <= hit) return _DragHandle.br;
    if (r.contains(pos)) return _DragHandle.body;
    return null;
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final w = constraints.maxWidth;
        final h = constraints.maxHeight;
        final c = widget.crop;
        final r = Rect.fromLTWH(c.x * w, c.y * h, c.w * w, c.h * h);

        return GestureDetector(
          behavior: HitTestBehavior.opaque,
          onPanStart: (d) {
            final handle = _hitTest(d.localPosition, r);
            if (handle == null) return;
            _active = handle;
            _startCrop = widget.crop;
            _startPos = d.localPosition;
          },
          onPanUpdate: (d) {
            final handle = _active;
            if (handle == null || w <= 0 || h <= 0) return;
            final dx = (d.localPosition.dx - _startPos.dx) / w;
            final dy = (d.localPosition.dy - _startPos.dy) / h;
            final s = _startCrop;
            if (handle == _DragHandle.body) {
              final nx = (s.x + dx).clamp(0.0, 1.0 - s.w);
              final ny = (s.y + dy).clamp(0.0, 1.0 - s.h);
              widget.onChanged(CropRect(x: nx, y: ny, w: s.w, h: s.h));
              return;
            }
            var x0 = s.x;
            var y0 = s.y;
            var x1 = s.x + s.w;
            var y1 = s.y + s.h;
            if (handle == _DragHandle.tl || handle == _DragHandle.bl) {
              x0 = math.min(math.max(0.0, x0 + dx), x1 - _minSize);
            } else {
              x1 = math.max(math.min(1.0, x1 + dx), x0 + _minSize);
            }
            if (handle == _DragHandle.tl || handle == _DragHandle.tr) {
              y0 = math.min(math.max(0.0, y0 + dy), y1 - _minSize);
            } else {
              y1 = math.max(math.min(1.0, y1 + dy), y0 + _minSize);
            }
            widget.onChanged(CropRect(x: x0, y: y0, w: x1 - x0, h: y1 - y0));
          },
          onPanEnd: (_) {
            if (_active != null) {
              _active = null;
              widget.onCommit();
            }
          },
          child: CustomPaint(
            size: Size(w, h),
            painter: _CropPainter(r),
          ),
        );
      },
    );
  }
}

class _CropPainter extends CustomPainter {
  final Rect cropRect;
  _CropPainter(this.cropRect);

  @override
  void paint(Canvas canvas, Size size) {
    final outer = Path()
      ..addRect(Rect.fromLTWH(0, 0, size.width, size.height))
      ..addRect(cropRect)
      ..fillType = PathFillType.evenOdd;
    canvas.drawPath(outer, Paint()..color = const Color(0x9E000000));

    // Rule of thirds lines.
    final gridPaint = Paint()
      ..color = const Color(0x55FFFFFF)
      ..strokeWidth = 0.75;
    for (var i = 1; i <= 2; i++) {
      final fx = cropRect.left + cropRect.width * i / 3;
      final fy = cropRect.top + cropRect.height * i / 3;
      canvas.drawLine(Offset(fx, cropRect.top), Offset(fx, cropRect.bottom), gridPaint);
      canvas.drawLine(Offset(cropRect.left, fy), Offset(cropRect.right, fy), gridPaint);
    }

    // Crisp 1px outer frame.
    canvas.drawRect(
      cropRect,
      Paint()
        ..color = DarkroomColors.textPrimary
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.25,
    );

    // Pro L-bracket corner handles in tungsten amber.
    final arm = math.min(18.0, math.min(cropRect.width, cropRect.height) * 0.3);
    final bracket = Paint()
      ..color = DarkroomColors.accent
      ..style = PaintingStyle.stroke
      ..strokeWidth = 3.0
      ..strokeCap = StrokeCap.square;

    void corner(Offset p, double dx, double dy) {
      canvas.drawLine(p, Offset(p.dx + dx * arm, p.dy), bracket);
      canvas.drawLine(p, Offset(p.dx, p.dy + dy * arm), bracket);
    }

    corner(cropRect.topLeft, 1, 1);
    corner(cropRect.topRight, -1, 1);
    corner(cropRect.bottomLeft, 1, -1);
    corner(cropRect.bottomRight, -1, -1);
  }

  @override
  bool shouldRepaint(covariant _CropPainter old) => old.cropRect != cropRect;
}
