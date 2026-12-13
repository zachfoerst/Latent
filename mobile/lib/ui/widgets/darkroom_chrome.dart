import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';

import '../theme.dart';

/// Matte darkroom button with 1px hairline border — zero Liquid Glass, zero Material ripple blobs.
class DarkroomIconButton extends StatelessWidget {
  final IconData icon;
  final VoidCallback? onTap;
  final bool active;
  final bool enabled;
  final double size;
  final String? tooltip;

  const DarkroomIconButton({
    super.key,
    required this.icon,
    required this.onTap,
    this.active = false,
    this.enabled = true,
    this.size = 34,
    this.tooltip,
  });

  @override
  Widget build(BuildContext context) {
    final isEnabled = enabled && onTap != null;
    final fg = !isEnabled
        ? DarkroomColors.textMuted.withValues(alpha: 0.45)
        : (active ? DarkroomColors.accent : DarkroomColors.textPrimary);
    final bg = active ? DarkroomColors.accentDim : DarkroomColors.bgElevated;
    final border = active ? DarkroomColors.accent : DarkroomColors.hairline;

    return Semantics(
      label: tooltip,
      button: true,
      enabled: isEnabled,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: isEnabled ? onTap : null,
        child: Container(
          width: size,
          height: size,
          decoration: BoxDecoration(
            color: bg,
            borderRadius: BorderRadius.circular(7),
            border: Border.all(color: border, width: 1),
          ),
          alignment: Alignment.center,
          child: Icon(icon, size: 17, color: fg),
        ),
      ),
    );
  }
}

/// Crisp rectangular darkroom button with label (primary tungsten amber or matte secondary).
class DarkroomButton extends StatelessWidget {
  final String label;
  final IconData? icon;
  final VoidCallback? onTap;
  final bool primary;
  final bool destructive;
  final bool compact;

  const DarkroomButton({
    super.key,
    required this.label,
    this.icon,
    required this.onTap,
    this.primary = false,
    this.destructive = false,
    this.compact = false,
  });

  @override
  Widget build(BuildContext context) {
    final enabled = onTap != null;
    final bg = !enabled
        ? DarkroomColors.bgElevated
        : primary
            ? DarkroomColors.accent
            : destructive
                ? DarkroomColors.danger.withValues(alpha: 0.14)
                : DarkroomColors.bgElevated;
    final fg = !enabled
        ? DarkroomColors.textMuted
        : primary
            ? const Color(0xFF0A0B0D)
            : destructive
                ? DarkroomColors.danger
                : DarkroomColors.textPrimary;
    final border = !enabled
        ? DarkroomColors.hairline
        : primary
            ? DarkroomColors.accent
            : destructive
                ? DarkroomColors.danger.withValues(alpha: 0.5)
                : DarkroomColors.hairlineStrong;

    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: enabled ? onTap : null,
      child: Container(
        padding: EdgeInsets.symmetric(
          horizontal: compact ? 10 : 14,
          vertical: compact ? 6 : 10,
        ),
        decoration: BoxDecoration(
          color: bg,
          borderRadius: BorderRadius.circular(7),
          border: Border.all(color: border, width: 1),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            if (icon != null) ...[
              Icon(icon, size: compact ? 14 : 16, color: fg),
              const SizedBox(width: 6),
            ],
            Text(
              label,
              style: TextStyle(
                fontSize: compact ? 12 : 13,
                fontWeight: FontWeight.w600,
                color: fg,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// Custom matte segmented control — zero iOS/Material chrome.
class DarkroomSegmented<T> extends StatelessWidget {
  final List<(T, String)> items;
  final T selected;
  final ValueChanged<T> onSelected;

  const DarkroomSegmented({
    super.key,
    required this.items,
    required this.selected,
    required this.onSelected,
  });

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: DarkroomColors.bgCanvas,
        borderRadius: BorderRadius.circular(7),
        border: Border.all(color: DarkroomColors.hairline, width: 1),
      ),
      child: Row(
        children: [
          for (final item in items)
            Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () => onSelected(item.$1),
                child: Container(
                  padding: const EdgeInsets.symmetric(vertical: 7),
                  decoration: BoxDecoration(
                    color: item.$1 == selected ? DarkroomColors.bgControl : const Color(0x00000000),
                    borderRadius: BorderRadius.circular(5),
                  ),
                  alignment: Alignment.center,
                  child: Text(
                    item.$2,
                    style: TextStyle(
                      fontSize: 12,
                      fontWeight: item.$1 == selected ? FontWeight.w600 : FontWeight.w500,
                      color: item.$1 == selected
                          ? DarkroomColors.textPrimary
                          : DarkroomColors.textSecondary,
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

/// Matte bottom drawer overlay (no OS modal blur/glass).
Future<T?> showDarkroomDrawer<T>({
  required BuildContext context,
  required String title,
  required WidgetBuilder builder,
  double maxHeightFraction = 0.82,
}) {
  return showGeneralDialog<T>(
    context: context,
    barrierDismissible: true,
    barrierLabel: 'Dismiss',
    barrierColor: const Color(0x99000000),
    transitionDuration: const Duration(milliseconds: 200),
    pageBuilder: (ctx, _, _) {
      final media = MediaQuery.of(ctx);
      return Align(
        alignment: Alignment.bottomCenter,
        child: Container(
          constraints: BoxConstraints(maxHeight: media.size.height * maxHeightFraction),
          decoration: BoxDecoration(
            color: DarkroomColors.bgSurface,
            borderRadius: const BorderRadius.vertical(top: Radius.circular(14)),
            border: Border.all(color: DarkroomColors.hairlineStrong, width: 1),
          ),
          child: DefaultTextStyle(
            style: DarkroomText.body,
            child: SafeArea(
              top: false,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  const SizedBox(height: 8),
                  Container(
                    width: 34,
                    height: 3,
                    decoration: BoxDecoration(
                      color: DarkroomColors.hairlineStrong,
                      borderRadius: BorderRadius.circular(2),
                    ),
                  ),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(18, 12, 14, 12),
                    child: Row(
                      children: [
                        Text(title.toUpperCase(),
                            style: DarkroomText.microLabel.copyWith(
                                fontSize: 12, color: DarkroomColors.textPrimary)),
                        const Spacer(),
                        DarkroomButton(
                          label: 'Done',
                          compact: true,
                          onTap: () => Navigator.of(ctx).pop(),
                        ),
                      ],
                    ),
                  ),
                  Container(height: 1, color: DarkroomColors.hairline),
                  Flexible(
                    child: SingleChildScrollView(
                      padding: const EdgeInsets.fromLTRB(18, 14, 18, 18),
                      child: builder(ctx),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
    },
    transitionBuilder: (ctx, anim, _, child) {
      final curved = CurvedAnimation(parent: anim, curve: Curves.easeOutCubic);
      return SlideTransition(
        position: Tween<Offset>(begin: const Offset(0, 0.16), end: Offset.zero).animate(curved),
        child: FadeTransition(opacity: curved, child: child),
      );
    },
  );
}

/// Interactive draggable vertical Before/After split overlay.
class SplitCompareOverlay extends StatelessWidget {
  final ui.Image beforeImage;
  final double ratio;
  final ValueChanged<double> onRatioChanged;

  const SplitCompareOverlay({
    super.key,
    required this.beforeImage,
    required this.ratio,
    required this.onRatioChanged,
  });

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final w = constraints.maxWidth;
        final h = constraints.maxHeight;
        final splitX = ratio.clamp(0.05, 0.95) * w;

        return Stack(
          children: [
            ClipRect(
              clipper: _LeftClipper(splitX),
              child: RawImage(
                image: beforeImage,
                fit: BoxFit.contain,
                width: w,
                height: h,
              ),
            ),
            Positioned(
              left: 10,
              top: 10,
              child: _cornerTag('BEFORE'),
            ),
            Positioned(
              right: 10,
              top: 10,
              child: _cornerTag('AFTER'),
            ),
            Positioned(
              left: splitX - 0.75,
              top: 0,
              bottom: 0,
              child: IgnorePointer(
                child: Container(width: 1.5, color: DarkroomColors.textPrimary),
              ),
            ),
            Positioned(
              left: splitX - 24,
              top: h / 2 - 24,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onHorizontalDragUpdate: (d) {
                  if (w <= 0) return;
                  onRatioChanged((ratio + d.delta.dx / w).clamp(0.05, 0.95));
                },
                child: SizedBox(
                  width: 48,
                  height: 48,
                  child: Center(
                    child: Container(
                      width: 28,
                      height: 28,
                      decoration: BoxDecoration(
                        color: DarkroomColors.bgSurface,
                        shape: BoxShape.circle,
                        border: Border.all(color: DarkroomColors.textPrimary, width: 1.5),
                      ),
                      child: const Row(
                        mainAxisAlignment: MainAxisAlignment.center,
                        children: [
                          Text('‹›',
                              style: TextStyle(
                                fontSize: 13,
                                fontWeight: FontWeight.w700,
                                color: DarkroomColors.textPrimary,
                                height: 1,
                              )),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ],
        );
      },
    );
  }

  Widget _cornerTag(String label) => Container(
        padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 3),
        decoration: BoxDecoration(
          color: const Color(0xCC0A0B0D),
          borderRadius: BorderRadius.circular(4),
          border: Border.all(color: DarkroomColors.hairlineStrong, width: 1),
        ),
        child: Text(label, style: DarkroomText.microLabel.copyWith(fontSize: 9.5, color: DarkroomColors.textPrimary)),
      );
}

class _LeftClipper extends CustomClipper<Rect> {
  final double splitX;
  const _LeftClipper(this.splitX);

  @override
  Rect getClip(Size size) => Rect.fromLTWH(0, 0, splitX, size.height);

  @override
  bool shouldReclip(covariant _LeftClipper old) => old.splitX != splitX;
}
