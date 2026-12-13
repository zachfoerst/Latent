import 'package:flutter/widgets.dart';

/// Bespoke matte darkroom design tokens — zero OS glass, zero Material elevation tints,
/// identical on iOS and Android.
class DarkroomColors {
  static const Color bgCanvas = Color(0xFF08090B);
  static const Color bgSurface = Color(0xFF111317);
  static const Color bgElevated = Color(0xFF181B21);
  static const Color bgControl = Color(0xFF22262F);
  static const Color hairline = Color(0xFF252932);
  static const Color hairlineStrong = Color(0xFF343A46);

  static const Color textPrimary = Color(0xFFECEEF2);
  static const Color textSecondary = Color(0xFF8B92A0);
  static const Color textMuted = Color(0xFF565D6A);

  /// Restrained darkroom tungsten amber for active indicators & ruler needle.
  static const Color accent = Color(0xFFE5A93B);
  static const Color accentDim = Color(0x33E5A93B);
  static const Color positive = Color(0xFF4CC072);
  static const Color danger = Color(0xFFE05252);
  static const Color warning = Color(0xFFE5A93B);

  static const Color tempCool = Color(0xFF5A9BE6);
  static const Color tempWarm = Color(0xFFE8A44A);
  static const Color tintGreen = Color(0xFF52B87A);
  static const Color tintMagenta = Color(0xFFD65CA8);
}

class DarkroomText {
  static const List<FontFeature> tabular = [FontFeature.tabularFigures()];

  static const TextStyle microLabel = TextStyle(
    fontSize: 10.5,
    fontWeight: FontWeight.w600,
    letterSpacing: 1.0,
    color: DarkroomColors.textSecondary,
    height: 1.2,
  );

  static const TextStyle title = TextStyle(
    fontSize: 16,
    fontWeight: FontWeight.w600,
    letterSpacing: -0.2,
    color: DarkroomColors.textPrimary,
    height: 1.2,
  );

  static const TextStyle largeTitle = TextStyle(
    fontSize: 22,
    fontWeight: FontWeight.w600,
    letterSpacing: -0.4,
    color: DarkroomColors.textPrimary,
    height: 1.15,
  );

  static const TextStyle body = TextStyle(
    fontSize: 13.5,
    fontWeight: FontWeight.w400,
    color: DarkroomColors.textPrimary,
    height: 1.35,
  );

  static const TextStyle secondary = TextStyle(
    fontSize: 12.5,
    fontWeight: FontWeight.w400,
    color: DarkroomColors.textSecondary,
    height: 1.35,
  );

  static const TextStyle readout = TextStyle(
    fontSize: 13,
    fontWeight: FontWeight.w600,
    fontFeatures: tabular,
    color: DarkroomColors.textPrimary,
    height: 1.2,
  );

  static const TextStyle readoutSmall = TextStyle(
    fontSize: 11,
    fontWeight: FontWeight.w500,
    fontFeatures: tabular,
    color: DarkroomColors.textSecondary,
    height: 1.2,
  );

  static const TextStyle mono = TextStyle(
    fontSize: 11.5,
    fontFamily: 'Menlo',
    fontFeatures: tabular,
    color: DarkroomColors.textSecondary,
    height: 1.3,
  );
}
