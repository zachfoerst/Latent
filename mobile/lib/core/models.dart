import 'dart:convert';
import 'dart:ui';

enum OutputColorSpace {
  srgb(0, 'sRGB'),
  displayP3(1, 'Display P3');

  final int ffiValue;
  final String label;
  const OutputColorSpace(this.ffiValue, this.label);
}

enum ColorLabel {
  none(0, 'None', Color(0x00000000)),
  red(1, 'Red', Color(0xFFE05252)),
  orange(2, 'Orange', Color(0xFFE08C3E)),
  yellow(3, 'Yellow', Color(0xFFE0C44A)),
  green(4, 'Green', Color(0xFF4CC072)),
  blue(5, 'Blue', Color(0xFF4D8EE0));

  final int code;
  final String label;
  final Color color;
  const ColorLabel(this.code, this.label, this.color);

  static ColorLabel fromCode(int c) =>
      ColorLabel.values.firstWhere((e) => e.code == c, orElse: () => ColorLabel.none);
}

enum PickFlag {
  rejected(-1, 'Rejected'),
  unflagged(0, 'Unflagged'),
  picked(1, 'Picked');

  final int code;
  final String label;
  const PickFlag(this.code, this.label);

  static PickFlag fromCode(int c) =>
      PickFlag.values.firstWhere((e) => e.code == c, orElse: () => PickFlag.unflagged);
}

class CoreException implements Exception {
  final String kind;
  final String message;
  const CoreException(this.kind, this.message);

  factory CoreException.parse(String raw) {
    try {
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic> &&
          decoded['kind'] is String &&
          decoded['message'] is String) {
        return CoreException(decoded['kind'] as String, decoded['message'] as String);
      }
    } catch (_) {}
    return CoreException('error', raw);
  }

  @override
  String toString() => message;
}

class CropRect {
  final double x;
  final double y;
  final double w;
  final double h;

  const CropRect({this.x = 0, this.y = 0, this.w = 1, this.h = 1});

  bool get isFull => x == 0 && y == 0 && w == 1 && h == 1;

  factory CropRect.fromJson(Map<String, dynamic>? j) {
    if (j == null) return const CropRect();
    return CropRect(
      x: (j['x'] as num?)?.toDouble() ?? 0,
      y: (j['y'] as num?)?.toDouble() ?? 0,
      w: (j['w'] as num?)?.toDouble() ?? 1,
      h: (j['h'] as num?)?.toDouble() ?? 1,
    );
  }

  Map<String, dynamic> toJson() => {'x': x, 'y': y, 'w': w, 'h': h};

  CropRect copyWith({double? x, double? y, double? w, double? h}) => CropRect(
        x: x ?? this.x,
        y: y ?? this.y,
        w: w ?? this.w,
        h: h ?? this.h,
      );

  @override
  bool operator ==(Object other) =>
      other is CropRect && x == other.x && y == other.y && w == other.w && h == other.h;

  @override
  int get hashCode => Object.hash(x, y, w, h);
}

class EditParams {
  final String schema;
  final double exposure;
  final double temperature;
  final double tint;
  final double contrast;
  final double saturation;
  final CropRect crop;

  const EditParams({
    this.schema = 'latent-edit/v1',
    this.exposure = 0,
    this.temperature = 0,
    this.tint = 0,
    this.contrast = 0,
    this.saturation = 0,
    this.crop = const CropRect(),
  });

  static const EditParams neutral = EditParams();

  bool get isNeutral => this == neutral;

  EditParams get uncropped => copyWith(crop: const CropRect());
  EditParams get before => EditParams(crop: crop);

  factory EditParams.fromJson(Map<String, dynamic> j) => EditParams(
        schema: (j['schema'] as String?) ?? 'latent-edit/v1',
        exposure: (j['exposure'] as num?)?.toDouble() ?? 0,
        temperature: (j['temperature'] as num?)?.toDouble() ?? 0,
        tint: (j['tint'] as num?)?.toDouble() ?? 0,
        contrast: (j['contrast'] as num?)?.toDouble() ?? 0,
        saturation: (j['saturation'] as num?)?.toDouble() ?? 0,
        crop: CropRect.fromJson(j['crop'] as Map<String, dynamic>?),
      );

  factory EditParams.fromJsonString(String s) {
    try {
      return EditParams.fromJson(jsonDecode(s) as Map<String, dynamic>);
    } catch (_) {
      return neutral;
    }
  }

  Map<String, dynamic> toJson() => {
        'schema': schema,
        'exposure': exposure,
        'temperature': temperature,
        'tint': tint,
        'contrast': contrast,
        'saturation': saturation,
        'crop': crop.toJson(),
      };

  String toJsonString() => jsonEncode(toJson());

  EditParams copyWith({
    double? exposure,
    double? temperature,
    double? tint,
    double? contrast,
    double? saturation,
    CropRect? crop,
  }) =>
      EditParams(
        schema: schema,
        exposure: exposure ?? this.exposure,
        temperature: temperature ?? this.temperature,
        tint: tint ?? this.tint,
        contrast: contrast ?? this.contrast,
        saturation: saturation ?? this.saturation,
        crop: crop ?? this.crop,
      );

  @override
  bool operator ==(Object other) =>
      other is EditParams &&
      exposure == other.exposure &&
      temperature == other.temperature &&
      tint == other.tint &&
      contrast == other.contrast &&
      saturation == other.saturation &&
      crop == other.crop;

  @override
  int get hashCode => Object.hash(exposure, temperature, tint, contrast, saturation, crop);
}

class HistoryState {
  final bool canUndo;
  final bool canRedo;
  final int cursor;
  final int len;

  const HistoryState({
    this.canUndo = false,
    this.canRedo = false,
    this.cursor = 0,
    this.len = 0,
  });

  static const empty = HistoryState();

  factory HistoryState.fromJson(Map<String, dynamic> j) => HistoryState(
        canUndo: (j['can_undo'] as bool?) ?? false,
        canRedo: (j['can_redo'] as bool?) ?? false,
        cursor: (j['cursor'] as num?)?.toInt() ?? 0,
        len: (j['len'] as num?)?.toInt() ?? 0,
      );
}

class Asset {
  final String assetId;
  final String fileName;
  final String camera;
  final int? captureTimeUnix;
  final String previewState;
  final int previewWidth;
  final int previewHeight;
  final int sourceWidth;
  final int sourceHeight;
  final String paramsJson;
  final int serverRevision;
  final int pendingOps;
  final int openConflicts;
  final int rating;
  final int colorLabel;
  final int pickFlag;
  final List<String> keywords;
  final String source;

  const Asset({
    required this.assetId,
    required this.fileName,
    required this.camera,
    required this.captureTimeUnix,
    required this.previewState,
    required this.previewWidth,
    required this.previewHeight,
    required this.sourceWidth,
    required this.sourceHeight,
    required this.paramsJson,
    required this.serverRevision,
    required this.pendingOps,
    required this.openConflicts,
    required this.rating,
    required this.colorLabel,
    required this.pickFlag,
    required this.keywords,
    this.source = 'synced',
  });

  bool get isReady => previewState == 'ready';
  bool get isLocal => source == 'local';
  EditParams get editParams => EditParams.fromJsonString(paramsJson);
  ColorLabel get colorLabelEnum => ColorLabel.fromCode(colorLabel);
  PickFlag get pickFlagEnum => PickFlag.fromCode(pickFlag);

  factory Asset.fromJson(Map<String, dynamic> j) => Asset(
        assetId: j['asset_id'] as String,
        fileName: j['file_name'] as String,
        camera: j['camera'] as String,
        captureTimeUnix: (j['capture_time_unix'] as num?)?.toInt(),
        previewState: j['preview_state'] as String,
        previewWidth: (j['preview_width'] as num).toInt(),
        previewHeight: (j['preview_height'] as num).toInt(),
        sourceWidth: (j['source_width'] as num).toInt(),
        sourceHeight: (j['source_height'] as num).toInt(),
        paramsJson: j['params'] as String,
        serverRevision: (j['server_revision'] as num).toInt(),
        pendingOps: (j['pending_ops'] as num).toInt(),
        openConflicts: (j['open_conflicts'] as num).toInt(),
        rating: (j['rating'] as num?)?.toInt() ?? 0,
        colorLabel: (j['color_label'] as num?)?.toInt() ?? 0,
        pickFlag: (j['pick_flag'] as num?)?.toInt() ?? 0,
        keywords: (j['keywords'] as List<dynamic>?)?.map((e) => e.toString()).toList() ?? const [],
        source: (j['source'] as String?) ?? 'synced',
      );
}

class SyncConflict {
  final int conflictId;
  final String assetId;
  final String field;
  final dynamic macValue;
  final dynamic deviceValue;
  final String macOrigin;
  final String state;

  const SyncConflict({
    required this.conflictId,
    required this.assetId,
    required this.field,
    required this.macValue,
    required this.deviceValue,
    required this.macOrigin,
    required this.state,
  });

  String get displayField {
    switch (field) {
      case 'culling.rating':
        return 'Rating';
      case 'culling.color_label':
        return 'Color Label';
      case 'culling.pick_flag':
        return 'Pick Flag';
      default:
        if (field.isEmpty) return field;
        return field[0].toUpperCase() + field.substring(1);
    }
  }

  String formatValue(dynamic v) {
    if (v is num) {
      final n = v.round();
      if (field == 'culling.rating') {
        return n > 0 ? '★' * n.clamp(0, 5) : 'Unrated';
      }
      if (field == 'culling.color_label') return ColorLabel.fromCode(n).label;
      if (field == 'culling.pick_flag') return PickFlag.fromCode(n).label;
      return '${v >= 0 ? '+' : ''}${v.toDouble().toStringAsFixed(2)}';
    }
    if (v is Map) {
      final x = (v['x'] as num?)?.toDouble() ?? 0;
      final y = (v['y'] as num?)?.toDouble() ?? 0;
      final w = (v['w'] as num?)?.toDouble() ?? 1;
      final h = (v['h'] as num?)?.toDouble() ?? 1;
      return 'x ${x.toStringAsFixed(2)} y ${y.toStringAsFixed(2)} w ${w.toStringAsFixed(2)} h ${h.toStringAsFixed(2)}';
    }
    return v?.toString() ?? '—';
  }

  factory SyncConflict.fromJson(Map<String, dynamic> j) => SyncConflict(
        conflictId: (j['conflict_id'] as num).toInt(),
        assetId: j['asset_id'] as String,
        field: j['field'] as String,
        macValue: j['mac_value'],
        deviceValue: j['device_value'],
        macOrigin: j['mac_origin'] as String,
        state: j['state'] as String,
      );
}

class ServerInfo {
  final String serverId;
  final String serverName;
  final String publicKey;
  final String fingerprint;
  final String address;
  final bool active;

  const ServerInfo({
    required this.serverId,
    required this.serverName,
    required this.publicKey,
    required this.fingerprint,
    required this.address,
    this.active = false,
  });

  factory ServerInfo.fromJson(Map<String, dynamic> j) => ServerInfo(
        serverId: j['server_id'] as String,
        serverName: j['server_name'] as String,
        publicKey: j['public_key'] as String,
        fingerprint: j['fingerprint'] as String,
        address: j['address'] as String,
        active: j['active'] as bool? ?? false,
      );
}

class CoreStatus {
  final String deviceId;
  final String fingerprint;
  final String deviceName;
  final ServerInfo? server;
  final int outbox;
  final int openConflicts;
  final int abi;
  final String renderer;
  final String editSchema;

  const CoreStatus({
    required this.deviceId,
    required this.fingerprint,
    required this.deviceName,
    required this.server,
    required this.outbox,
    required this.openConflicts,
    required this.abi,
    required this.renderer,
    required this.editSchema,
  });

  factory CoreStatus.fromJson(Map<String, dynamic> j) => CoreStatus(
        deviceId: j['device_id'] as String,
        fingerprint: j['fingerprint'] as String,
        deviceName: j['device_name'] as String,
        server: j['server'] == null ? null : ServerInfo.fromJson(j['server'] as Map<String, dynamic>),
        outbox: (j['outbox'] as num).toInt(),
        openConflicts: (j['open_conflicts'] as num).toInt(),
        abi: (j['abi'] as num).toInt(),
        renderer: j['renderer'] as String,
        editSchema: j['edit_schema'] as String,
      );
}

class SyncReport {
  final int pushed;
  final int duplicates;
  final int newConflicts;
  final List<String> rejected;
  final int pulled;
  final int previewsCompleted;
  final int previewBytes;
  final String serverName;

  const SyncReport({
    required this.pushed,
    required this.duplicates,
    required this.newConflicts,
    required this.rejected,
    required this.pulled,
    required this.previewsCompleted,
    required this.previewBytes,
    required this.serverName,
  });

  factory SyncReport.fromJson(Map<String, dynamic> j) => SyncReport(
        pushed: (j['pushed'] as num).toInt(),
        duplicates: (j['duplicates'] as num).toInt(),
        newConflicts: (j['new_conflicts'] as num).toInt(),
        rejected: (j['rejected'] as List<dynamic>).map((e) => e.toString()).toList(),
        pulled: (j['pulled'] as num).toInt(),
        previewsCompleted: (j['previews_completed'] as num).toInt(),
        previewBytes: (j['preview_bytes'] as num).toInt(),
        serverName: j['server_name'] as String,
      );
}

class PreviewMetadata {
  final int width;
  final int height;
  final int sourceWidth;
  final int sourceHeight;
  final String workingSpace;
  final String? workingSpaceVersion;
  final double referenceWhite;
  final String camera;
  final String lens;
  final double iso;
  final double shutterSeconds;
  final double aperture;
  final double focalLengthMm;
  final int? captureTimeUnix;
  final int mantissaBits;
  final double? asShotKelvin;
  final String? producedBy;
  final String sourceFileName;

  const PreviewMetadata({
    required this.width,
    required this.height,
    required this.sourceWidth,
    required this.sourceHeight,
    required this.workingSpace,
    required this.workingSpaceVersion,
    required this.referenceWhite,
    required this.camera,
    required this.lens,
    required this.iso,
    required this.shutterSeconds,
    required this.aperture,
    required this.focalLengthMm,
    required this.captureTimeUnix,
    required this.mantissaBits,
    required this.asShotKelvin,
    required this.producedBy,
    required this.sourceFileName,
  });

  factory PreviewMetadata.fromJson(Map<String, dynamic> j) => PreviewMetadata(
        width: (j['width'] as num).toInt(),
        height: (j['height'] as num).toInt(),
        sourceWidth: (j['source_width'] as num).toInt(),
        sourceHeight: (j['source_height'] as num).toInt(),
        workingSpace: j['working_space'] as String,
        workingSpaceVersion: j['working_space_version'] as String?,
        referenceWhite: (j['reference_white'] as num).toDouble(),
        camera: j['camera'] as String,
        lens: j['lens'] as String,
        iso: (j['iso'] as num).toDouble(),
        shutterSeconds: (j['shutter_seconds'] as num).toDouble(),
        aperture: (j['aperture'] as num).toDouble(),
        focalLengthMm: (j['focal_length_mm'] as num).toDouble(),
        captureTimeUnix: (j['capture_time_unix'] as num?)?.toInt(),
        mantissaBits: (j['mantissa_bits'] as num).toInt(),
        asShotKelvin: (j['as_shot_kelvin'] as num?)?.toDouble(),
        producedBy: j['produced_by'] as String?,
        sourceFileName: j['source_file_name'] as String,
      );
}
