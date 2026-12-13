import 'package:flutter/services.dart';

class DeviceInfo {
  final String deviceName;
  final String dataDir;
  final String cacheDir;
  final bool supportsP3;
  final List<String> launchArgs;

  const DeviceInfo({
    required this.deviceName,
    required this.dataDir,
    required this.cacheDir,
    required this.supportsP3,
    required this.launchArgs,
  });
}

class EncodedJpeg {
  final String path;
  final int byteCount;
  const EncodedJpeg(this.path, this.byteCount);
}

class PickedPhoto {
  final String fileName;
  final String rgbaPath;
  final int width;
  final int height;
  final int colorSpace;
  final Map<String, dynamic> meta;

  const PickedPhoto({
    required this.fileName,
    required this.rgbaPath,
    required this.width,
    required this.height,
    required this.colorSpace,
    required this.meta,
  });
}

/// Thin cross-platform bridge for Keychain/Keystore, Bonjour/NSD, ICC JPEG encoding,
/// native Share sheet, and Save to Photos.
class PlatformBridge {
  static const _ch = MethodChannel('latent/platform');

  static void setDiscoveredMacsHandler(void Function(List<String> macs) onMacs) {
    _ch.setMethodCallHandler((call) async {
      if (call.method == 'onDiscoveredMacs') {
        final list = (call.arguments as List<dynamic>).map((e) => e.toString()).toList();
        onMacs(list);
      }
    });
  }

  static Future<DeviceInfo> deviceInfo() async {
    final m = await _ch.invokeMapMethod<String, dynamic>('deviceInfo') ?? {};
    return DeviceInfo(
      deviceName: (m['deviceName'] as String?) ?? 'Mobile',
      dataDir: (m['dataDir'] as String?) ?? '',
      cacheDir: (m['cacheDir'] as String?) ?? '',
      supportsP3: (m['supportsP3'] as bool?) ?? false,
      launchArgs: (m['launchArgs'] as List<dynamic>?)?.map((e) => e.toString()).toList() ?? const [],
    );
  }

  static Future<String?> loadIdentity() => _ch.invokeMethod<String>('loadIdentity');

  static Future<void> saveIdentity(String hex) => _ch.invokeMethod('saveIdentity', {'hex': hex});

  static Future<void> bonjourStart() => _ch.invokeMethod('bonjourStart');

  static Future<void> bonjourStop() => _ch.invokeMethod('bonjourStop');

  static Future<String> bonjourResolve(String name) async {
    final addr = await _ch.invokeMethod<String>('bonjourResolve', {'name': name});
    if (addr == null || addr.isEmpty) throw Exception('Could not resolve $name');
    return addr;
  }

  static Future<EncodedJpeg> encodeJpeg({
    required Uint8List rgba,
    required int width,
    required int height,
    required int colorSpace,
    required double quality,
    required String fileName,
    required String note,
  }) async {
    final m = await _ch.invokeMapMethod<String, dynamic>('encodeJpeg', {
      'rgba': rgba,
      'width': width,
      'height': height,
      'colorSpace': colorSpace,
      'quality': quality,
      'fileName': fileName,
      'note': note,
    });
    if (m == null) throw Exception('JPEG encoding returned null');
    return EncodedJpeg(m['path'] as String, (m['byteCount'] as num).toInt());
  }

  static Future<void> shareFile(String path) => _ch.invokeMethod('shareFile', {'path': path});

  static Future<void> saveToPhotos(String path) => _ch.invokeMethod('saveToPhotos', {'path': path});

  static Future<List<PickedPhoto>> pickLocalPhotos() async {
    final raw = await _ch.invokeListMethod<dynamic>('pickLocalPhotos');
    if (raw == null) return const [];
    final out = <PickedPhoto>[];
    for (final item in raw) {
      if (item is Map) {
        final m = Map<String, dynamic>.from(item);
        out.add(PickedPhoto(
          fileName: (m['fileName'] as String?) ?? 'photo.jpg',
          rgbaPath: (m['rgbaPath'] as String?) ?? '',
          width: (m['width'] as num?)?.toInt() ?? 0,
          height: (m['height'] as num?)?.toInt() ?? 0,
          colorSpace: (m['colorSpace'] as num?)?.toInt() ?? 0,
          meta: m['meta'] is Map ? Map<String, dynamic>.from(m['meta'] as Map) : const {},
        ));
      }
    }
    return out;
  }
}
