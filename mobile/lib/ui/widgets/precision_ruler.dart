import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../theme.dart';

/// Pro darkroom horizontal precision ruler slider:
/// - Drag horizontally anywhere on the ruler to scrub smoothly.
/// - Fixed center tungsten-amber needle; graduation ticks scroll under your finger.
/// - Soft magnetic detent & haptic tick at zero.
/// - Double-tap anywhere on the ruler to reset to default (0).
class PrecisionRulerSlider extends StatefulWidget {
  final String label;
  final String formattedValue;
  final String? subtitle;
  final double value;
  final double min;
  final double max;
  final double step;
  final double majorInterval;
  final Color? leftTint;
  final Color? rightTint;
  final ValueChanged<double> onChanged;
  final VoidCallback onCommit;

  const PrecisionRulerSlider({
    super.key,
    required this.label,
    required this.formattedValue,
    this.subtitle,
    required this.value,
    required this.min,
    required this.max,
    required this.step,
    required this.majorInterval,
    this.leftTint,
    this.rightTint,
    required this.onChanged,
    required this.onCommit,
  });

  @override
  State<PrecisionRulerSlider> createState() => _PrecisionRulerSliderState();
}

class _PrecisionRulerSliderState extends State<PrecisionRulerSlider> {
  double _dragAccumValue = 0;
  bool _dragging = false;
  int _lastTickIndex = 0;

  double _quantise(double v) {
    final clamped = v.clamp(widget.min, widget.max);
    final snapped = (clamped / widget.step).round() * widget.step;
    return snapped.abs() < widget.step * 0.5 ? 0.0 : snapped;
  }

  void _onDragStart(DragStartDetails details) {
    _dragging = true;
    _dragAccumValue = widget.value;
    _lastTickIndex = (widget.value / widget.majorInterval).round();
  }

  void _onDragUpdate(DragUpdateDetails details, double width) {
    final span = widget.max - widget.min;
    // Full swipe across ~1.6x ruler width traverses the whole range for crisp precision.
    final deltaVal = -(details.delta.dx / math.max(width, 200)) * (span * 0.65);
    _dragAccumValue = (_dragAccumValue + deltaVal).clamp(widget.min, widget.max);
    var next = _quantise(_dragAccumValue);

    // Subtle magnetic snap near zero when crossing.
    final zeroSnap = span * 0.008;
    if (next.abs() <= zeroSnap && widget.value != 0) {
      next = 0.0;
    }

    if (next != widget.value) {
      final tickIdx = (next / widget.majorInterval).round();
      if (next == 0.0 && widget.value != 0.0) {
        HapticFeedback.lightImpact();
      } else if (tickIdx != _lastTickIndex) {
        HapticFeedback.selectionClick();
      }
      _lastTickIndex = tickIdx;
      widget.onChanged(next);
    }
  }

  void _onDragEnd(DragEndDetails details) {
    if (!_dragging) return;
    _dragging = false;
    widget.onCommit();
  }

  void _reset() {
    if (widget.value == 0.0) return;
    HapticFeedback.lightImpact();
    widget.onChanged(0.0);
    widget.onCommit();
  }

  @override
  Widget build(BuildContext context) {
    final isNonZero = widget.value.abs() > widget.step * 0.25;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Row(
            children: [
              Text(widget.label.toUpperCase(), style: DarkroomText.microLabel),
              if (widget.subtitle != null) ...[
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    widget.subtitle!,
                    style: DarkroomText.readoutSmall.copyWith(color: DarkroomColors.textMuted),
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              ] else
                const Spacer(),
              GestureDetector(
                onTap: isNonZero ? _reset : null,
                child: Container(
                  padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
                  decoration: BoxDecoration(
                    color: isNonZero ? DarkroomColors.accentDim : DarkroomColors.bgElevated,
                    borderRadius: BorderRadius.circular(5),
                    border: Border.all(
                      color: isNonZero ? DarkroomColors.accent : DarkroomColors.hairline,
                      width: 1,
                    ),
                  ),
                  child: Text(
                    widget.formattedValue,
                    style: DarkroomText.readout.copyWith(
                      fontSize: 12,
                      color: isNonZero ? DarkroomColors.accent : DarkroomColors.textPrimary,
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 8),
        LayoutBuilder(
          builder: (context, constraints) {
            final w = constraints.maxWidth;
            return GestureDetector(
              behavior: HitTestBehavior.opaque,
              onHorizontalDragStart: _onDragStart,
              onHorizontalDragUpdate: (d) => _onDragUpdate(d, w),
              onHorizontalDragEnd: _onDragEnd,
              onDoubleTap: _reset,
              child: SizedBox(
                height: 44,
                width: w,
                child: CustomPaint(
                  painter: _RulerPainter(
                    value: widget.value,
                    min: widget.min,
                    max: widget.max,
                    majorInterval: widget.majorInterval,
                    leftTint: widget.leftTint,
                    rightTint: widget.rightTint,
                  ),
                ),
              ),
            );
          },
        ),
      ],
    );
  }
}

class _RulerPainter extends CustomPainter {
  final double value;
  final double min;
  final double max;
  final double majorInterval;
  final Color? leftTint;
  final Color? rightTint;

  _RulerPainter({
    required this.value,
    required this.min,
    required this.max,
    required this.majorInterval,
    this.leftTint,
    this.rightTint,
  });

  @override
  void paint(Canvas canvas, Size size) {
    final centerX = size.width / 2;
    final span = max - min;
    // Pixels per unit: matches drag sensitivity so visual tick motion feels 1:1 with finger.
    final pxPerUnit = size.width / (span * 0.65);

    // Optional subtle color spectrum bar along bottom edge (for Temp / Tint).
    if (leftTint != null && rightTint != null) {
      final barRect = Rect.fromLTWH(20, size.height - 4, size.width - 40, 2);
      final grad = LinearGradient(
        colors: [leftTint!, DarkroomColors.hairlineStrong, rightTint!],
      );
      canvas.drawRRect(
        RRect.fromRectAndRadius(barRect, const Radius.circular(1)),
        Paint()..shader = grad.createShader(barRect),
      );
    }

    // Active range fill from 0 to current value along a crisp hairline.
    final zeroX = centerX + (0.0 - value) * pxPerUnit;
    final activeLeft = math.min(zeroX, centerX).clamp(16.0, size.width - 16.0);
    final activeRight = math.max(zeroX, centerX).clamp(16.0, size.width - 16.0);
    if ((activeRight - activeLeft) > 1.0) {
      canvas.drawLine(
        Offset(activeLeft, size.height * 0.56),
        Offset(activeRight, size.height * 0.56),
        Paint()
          ..color = DarkroomColors.accent.withValues(alpha: 0.7)
          ..strokeWidth = 2.0,
      );
    }

    // Minor ticks (5 subdivisions per major interval).
    final minorInterval = majorInterval / 5.0;
    final firstTick = (min / minorInterval).ceil();
    final lastTick = (max / minorInterval).floor();

    final tickPaint = Paint()..strokeWidth = 1.0;

    for (var i = firstTick; i <= lastTick; i++) {
      final tickVal = i * minorInterval;
      final x = centerX + (tickVal - value) * pxPerUnit;
      if (x < 12 || x > size.width - 12) continue;

      final edgeFade = (1.0 - ((x - centerX).abs() / (size.width * 0.48)).clamp(0.0, 1.0));
      final alpha = (edgeFade * 0.85 + 0.15).clamp(0.0, 1.0);
      final isZero = i == 0;
      final isMajor = i % 5 == 0;

      final double h = isZero ? 20.0 : (isMajor ? 14.0 : 8.0);
      final yTop = (size.height - 6 - h) * 0.5 + 3;

      if (isZero) {
        tickPaint.color = DarkroomColors.textPrimary.withValues(alpha: alpha);
        tickPaint.strokeWidth = 1.6;
      } else if (isMajor) {
        tickPaint.color = DarkroomColors.textSecondary.withValues(alpha: alpha * 0.85);
        tickPaint.strokeWidth = 1.1;
      } else {
        tickPaint.color = DarkroomColors.textMuted.withValues(alpha: alpha * 0.7);
        tickPaint.strokeWidth = 1.0;
      }
      canvas.drawLine(Offset(x, yTop), Offset(x, yTop + h), tickPaint);
    }

    // Fixed center tungsten-amber needle + tiny top triangle marker.
    final needlePaint = Paint()
      ..color = DarkroomColors.accent
      ..strokeWidth = 2.0
      ..strokeCap = StrokeCap.round;
    canvas.drawLine(Offset(centerX, 6), Offset(centerX, size.height - 7), needlePaint);

    final tri = Path()
      ..moveTo(centerX, 6)
      ..lineTo(centerX - 3.5, 1)
      ..lineTo(centerX + 3.5, 1)
      ..close();
    canvas.drawPath(tri, Paint()..color = DarkroomColors.accent);
  }

  @override
  bool shouldRepaint(covariant _RulerPainter old) =>
      old.value != value || old.min != min || old.max != max || old.majorInterval != majorInterval;
}
