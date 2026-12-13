import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

import 'models.dart';

const int kExpectedAbiVersion = 3;

final class _LatentMImage extends Struct {
  @Uint32()
  external int width;

  @Uint32()
  external int height;

  external Pointer<Uint8> rgba;

  @Size()
  external int len;
}

class RenderedBuffer {
  final int width;
  final int height;
  final Uint8List rgba;
  const RenderedBuffer(this.width, this.height, this.rgba);
}

class PairingHandle {
  final int sessionAddress;
  final String code;
  const PairingHandle(this.sessionAddress, this.code);
}

/// Low-level C ABI bindings to `crates/latent-mobile` (`latent_mobile.h`).
/// Works on both iOS (statically linked via `DynamicLibrary.process()`) and Android
/// (`DynamicLibrary.open('liblatent_mobile.so')`).
class _Bindings {
  final DynamicLibrary lib;

  late final int Function() abiVersion =
      lib.lookupFunction<Uint32 Function(), int Function()>('latent_m_abi_version');

  late final void Function(Pointer<Utf8>) stringFree =
      lib.lookupFunction<Void Function(Pointer<Utf8>), void Function(Pointer<Utf8>)>(
          'latent_m_string_free');

  late final Pointer<Utf8> Function() generateIdentity =
      lib.lookupFunction<Pointer<Utf8> Function(), Pointer<Utf8> Function()>(
          'latent_m_generate_identity');

  late final Pointer<Void> Function(
          Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>) open =
      lib.lookupFunction<
          Pointer<Void> Function(
              Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Void> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>,
              Pointer<Pointer<Utf8>>)>('latent_m_open');

  late final void Function(Pointer<Void>) close =
      lib.lookupFunction<Void Function(Pointer<Void>), void Function(Pointer<Void>)>(
          'latent_m_close');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>) statusJson =
      lib.lookupFunction<Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>)>('latent_m_status_json');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>) assetsJson =
      lib.lookupFunction<Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>)>('latent_m_assets_json');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>) conflictsJson =
      lib.lookupFunction<Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Pointer<Utf8>>)>(
          'latent_m_conflicts_json');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)
      getParams = lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_get_params');

  late final int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)
      setParams = lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>,
              Pointer<Pointer<Utf8>>)>('latent_m_set_params');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)
      historyJson = lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_history_json');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>) undo =
      lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_undo');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>) redo =
      lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_redo');

  late final int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)
      setCulling = lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>,
              Pointer<Pointer<Utf8>>)>('latent_m_set_culling');

  late final double Function(double, double) kelvinLabel = lib.lookupFunction<
      Double Function(Double, Double), double Function(double, double)>('latent_m_kelvin_label');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)
      previewMetadata = lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_preview_metadata');

  late final int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, int, int, int,
          Pointer<_LatentMImage>, Pointer<Pointer<Utf8>>) render =
      lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, Uint32, Uint32, Int32,
              Pointer<_LatentMImage>, Pointer<Pointer<Utf8>>),
          int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>, int, int, int,
              Pointer<_LatentMImage>, Pointer<Pointer<Utf8>>)>('latent_m_render');

  late final void Function(Pointer<_LatentMImage>) imageFree = lib.lookupFunction<
      Void Function(Pointer<_LatentMImage>),
      void Function(Pointer<_LatentMImage>)>('latent_m_image_free');

  late final Pointer<Void> Function(
          Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>, Pointer<Pointer<Utf8>>)
      pairBegin = lib.lookupFunction<
          Pointer<Void> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>, Pointer<Pointer<Utf8>>),
          Pointer<Void> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>,
              Pointer<Pointer<Utf8>>)>('latent_m_pair_begin');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Void>, Pointer<Pointer<Utf8>>)
      pairWait = lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Void>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Void>, Pointer<Pointer<Utf8>>)>('latent_m_pair_wait');

  late final void Function(Pointer<Void>) pairCancel =
      lib.lookupFunction<Void Function(Pointer<Void>), void Function(Pointer<Void>)>(
          'latent_m_pair_cancel');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>) sync =
      lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(
              Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_sync');

  late final int Function(Pointer<Void>, int, int, Pointer<Pointer<Utf8>>) resolveConflict =
      lib.lookupFunction<Int32 Function(Pointer<Void>, Int64, Int32, Pointer<Pointer<Utf8>>),
          int Function(Pointer<Void>, int, int, Pointer<Pointer<Utf8>>)>(
          'latent_m_resolve_conflict');

  late final int Function(Pointer<Void>, Pointer<Pointer<Utf8>>) forgetServer = lib.lookupFunction<
      Int32 Function(Pointer<Void>, Pointer<Pointer<Utf8>>),
      int Function(Pointer<Void>, Pointer<Pointer<Utf8>>)>('latent_m_forget_server');

  late final Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, int, int, Pointer<Uint8>, int,
          int, Pointer<Utf8>, Pointer<Pointer<Utf8>>) importLocal =
      lib.lookupFunction<
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, Uint32, Uint32, Pointer<Uint8>, Size,
              Int32, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          Pointer<Utf8> Function(Pointer<Void>, Pointer<Utf8>, int, int, Pointer<Uint8>, int, int,
              Pointer<Utf8>, Pointer<Pointer<Utf8>>)>('latent_m_import_local');

  late final int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>) deleteLocal =
      lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>),
          int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Pointer<Utf8>>)>(
          'latent_m_delete_local');

  _Bindings()
      : lib = Platform.isAndroid
            ? DynamicLibrary.open('liblatent_mobile.so')
            : DynamicLibrary.process();

  String? takeString(Pointer<Utf8> ptr) {
    if (ptr == nullptr) return null;
    try {
      return ptr.toDartString();
    } finally {
      stringFree(ptr);
    }
  }

  CoreException takeError(Pointer<Pointer<Utf8>> errOut) {
    final msg = takeString(errOut.value) ?? 'unknown core error';
    return CoreException.parse(msg);
  }
}

final _Bindings _b = _Bindings();

/// High-level Dart handle over the shared Rust `LatentMobile` instance.
class LatentCore {
  final Pointer<Void> _handle;
  bool _closed = false;

  LatentCore._(this._handle);

  int get handleAddress => _handle.address;

  static bool get abiMatches => _b.abiVersion() == kExpectedAbiVersion;

  static String generateIdentity() => _b.takeString(_b.generateIdentity()) ?? '';

  static double kelvinLabel(double asShotKelvin, double temperature) =>
      _b.kelvinLabel(asShotKelvin, temperature);

  factory LatentCore.open({
    required String dir,
    required String identityHex,
    required String deviceName,
  }) {
    final d = dir.toNativeUtf8();
    final id = identityHex.toNativeUtf8();
    final name = deviceName.toNativeUtf8();
    final err = calloc<Pointer<Utf8>>();
    try {
      final h = _b.open(d, id, name, err);
      if (h == nullptr) throw _b.takeError(err);
      return LatentCore._(h);
    } finally {
      calloc.free(d);
      calloc.free(id);
      calloc.free(name);
      calloc.free(err);
    }
  }

  void close() {
    if (_closed) return;
    _closed = true;
    _b.close(_handle);
  }

  String _callJson(Pointer<Utf8> Function(Pointer<Pointer<Utf8>> err) fn) {
    final err = calloc<Pointer<Utf8>>();
    try {
      final raw = _b.takeString(fn(err));
      if (raw == null) throw _b.takeError(err);
      return raw;
    } finally {
      calloc.free(err);
    }
  }

  CoreStatus status() =>
      CoreStatus.fromJson(jsonDecode(_callJson((e) => _b.statusJson(_handle, e))) as Map<String, dynamic>);

  List<Asset> assets() {
    final list = jsonDecode(_callJson((e) => _b.assetsJson(_handle, e))) as List<dynamic>;
    return list.map((e) => Asset.fromJson(e as Map<String, dynamic>)).toList();
  }

  List<SyncConflict> conflicts() {
    final list = jsonDecode(_callJson((e) => _b.conflictsJson(_handle, e))) as List<dynamic>;
    return list.map((e) => SyncConflict.fromJson(e as Map<String, dynamic>)).toList();
  }

  EditParams params(String assetId) {
    final a = assetId.toNativeUtf8();
    try {
      return EditParams.fromJsonString(_callJson((e) => _b.getParams(_handle, a, e)));
    } finally {
      calloc.free(a);
    }
  }

  HistoryState historyState(String assetId) {
    final a = assetId.toNativeUtf8();
    try {
      final raw = _callJson((e) => _b.historyJson(_handle, a, e));
      return HistoryState.fromJson(jsonDecode(raw) as Map<String, dynamic>);
    } finally {
      calloc.free(a);
    }
  }

  PreviewMetadata previewMetadata(String assetId) {
    final a = assetId.toNativeUtf8();
    try {
      final raw = _callJson((e) => _b.previewMetadata(_handle, a, e));
      return PreviewMetadata.fromJson(jsonDecode(raw) as Map<String, dynamic>);
    } finally {
      calloc.free(a);
    }
  }

  int commit(String assetId, EditParams params) {
    final a = assetId.toNativeUtf8();
    final p = params.toJsonString().toNativeUtf8();
    final err = calloc<Pointer<Utf8>>();
    try {
      final n = _b.setParams(_handle, a, p, err);
      if (n < 0) throw _b.takeError(err);
      return n;
    } finally {
      calloc.free(a);
      calloc.free(p);
      calloc.free(err);
    }
  }

  EditParams? undo(String assetId) {
    final a = assetId.toNativeUtf8();
    try {
      final raw = _callJson((e) => _b.undo(_handle, a, e));
      return raw.isEmpty ? null : EditParams.fromJsonString(raw);
    } finally {
      calloc.free(a);
    }
  }

  EditParams? redo(String assetId) {
    final a = assetId.toNativeUtf8();
    try {
      final raw = _callJson((e) => _b.redo(_handle, a, e));
      return raw.isEmpty ? null : EditParams.fromJsonString(raw);
    } finally {
      calloc.free(a);
    }
  }

  int setCulling(String assetId, {int? rating, int? colorLabel, int? pickFlag}) {
    final map = <String, int>{};
    if (rating != null) map['rating'] = rating;
    if (colorLabel != null) map['color_label'] = colorLabel;
    if (pickFlag != null) map['pick_flag'] = pickFlag;
    if (map.isEmpty) return 0;
    final a = assetId.toNativeUtf8();
    final j = jsonEncode(map).toNativeUtf8();
    final err = calloc<Pointer<Utf8>>();
    try {
      final n = _b.setCulling(_handle, a, j, err);
      if (n < 0) throw _b.takeError(err);
      return n;
    } finally {
      calloc.free(a);
      calloc.free(j);
      calloc.free(err);
    }
  }

  void resolveConflict(int conflictId, {required bool keepDevice}) {
    final err = calloc<Pointer<Utf8>>();
    try {
      if (_b.resolveConflict(_handle, conflictId, keepDevice ? 1 : 0, err) != 0) {
        throw _b.takeError(err);
      }
    } finally {
      calloc.free(err);
    }
  }

  void forgetServer() {
    final err = calloc<Pointer<Utf8>>();
    try {
      if (_b.forgetServer(_handle, err) != 0) throw _b.takeError(err);
    } finally {
      calloc.free(err);
    }
  }

  void deleteLocal(String assetId) {
    final a = assetId.toNativeUtf8();
    final err = calloc<Pointer<Utf8>>();
    try {
      if (_b.deleteLocal(_handle, a, err) != 0) throw _b.takeError(err);
    } finally {
      calloc.free(a);
      calloc.free(err);
    }
  }

  Future<String> importLocalFromRgbaFileAsync({
    required String fileName,
    required String rgbaPath,
    required int width,
    required int height,
    required int colorSpace,
    required String metaJson,
  }) {
    final addr = handleAddress;
    return Isolate.run(() =>
        _importLocalInIsolate(addr, fileName, rgbaPath, width, height, colorSpace, metaJson));
  }

  // ---- Background Isolate operations (never block UI thread) ----

  Future<RenderedBuffer> renderAsync({
    required String assetId,
    required EditParams params,
    required int maxWidth,
    required int maxHeight,
    OutputColorSpace colorSpace = OutputColorSpace.srgb,
  }) {
    final addr = handleAddress;
    final paramsJson = params.toJsonString();
    final space = colorSpace.ffiValue;
    return Isolate.run(() => _renderInIsolate(addr, assetId, paramsJson, maxWidth, maxHeight, space));
  }

  Future<SyncReport> syncAsync({String? address}) {
    final addr = handleAddress;
    return Isolate.run(() => _syncInIsolate(addr, address));
  }

  Future<PairingHandle> beginPairingAsync(String address) {
    final addr = handleAddress;
    return Isolate.run(() => _pairBeginInIsolate(addr, address));
  }

  Future<ServerInfo> waitPairingAsync(PairingHandle pairing) {
    final addr = handleAddress;
    final sess = pairing.sessionAddress;
    return Isolate.run(() => _pairWaitInIsolate(addr, sess));
  }

  void cancelPairing(PairingHandle pairing) {
    _b.pairCancel(Pointer<Void>.fromAddress(pairing.sessionAddress));
  }
}

RenderedBuffer _renderInIsolate(
  int handleAddr,
  String assetId,
  String paramsJson,
  int maxW,
  int maxH,
  int space,
) {
  final b = _Bindings();
  final h = Pointer<Void>.fromAddress(handleAddr);
  final a = assetId.toNativeUtf8();
  final p = paramsJson.toNativeUtf8();
  final out = calloc<_LatentMImage>();
  final err = calloc<Pointer<Utf8>>();
  try {
    final rc = b.render(h, a, p, maxW < 1 ? 1 : maxW, maxH < 1 ? 1 : maxH, space, out, err);
    if (rc != 0) throw b.takeError(err);
    try {
      final w = out.ref.width;
      final ht = out.ref.height;
      final len = out.ref.len;
      final copy = Uint8List.fromList(out.ref.rgba.asTypedList(len));
      return RenderedBuffer(w, ht, copy);
    } finally {
      b.imageFree(out);
    }
  } finally {
    calloc.free(a);
    calloc.free(p);
    calloc.free(out);
    calloc.free(err);
  }
}

SyncReport _syncInIsolate(int handleAddr, String? address) {
  final b = _Bindings();
  final h = Pointer<Void>.fromAddress(handleAddr);
  final a = address == null ? nullptr : address.toNativeUtf8();
  final err = calloc<Pointer<Utf8>>();
  try {
    final raw = b.takeString(b.sync(h, a, err));
    if (raw == null) throw b.takeError(err);
    return SyncReport.fromJson(jsonDecode(raw) as Map<String, dynamic>);
  } finally {
    if (a != nullptr) calloc.free(a);
    calloc.free(err);
  }
}

PairingHandle _pairBeginInIsolate(int handleAddr, String address) {
  final b = _Bindings();
  final h = Pointer<Void>.fromAddress(handleAddr);
  final a = address.toNativeUtf8();
  final codeOut = calloc<Pointer<Utf8>>();
  final err = calloc<Pointer<Utf8>>();
  try {
    final sess = b.pairBegin(h, a, codeOut, err);
    if (sess == nullptr) throw b.takeError(err);
    final code = b.takeString(codeOut.value) ?? '';
    return PairingHandle(sess.address, code);
  } finally {
    calloc.free(a);
    calloc.free(codeOut);
    calloc.free(err);
  }
}

ServerInfo _pairWaitInIsolate(int handleAddr, int sessionAddr) {
  final b = _Bindings();
  final h = Pointer<Void>.fromAddress(handleAddr);
  final s = Pointer<Void>.fromAddress(sessionAddr);
  final err = calloc<Pointer<Utf8>>();
  try {
    final raw = b.takeString(b.pairWait(h, s, err));
    if (raw == null) throw b.takeError(err);
    return ServerInfo.fromJson(jsonDecode(raw) as Map<String, dynamic>);
  } finally {
    calloc.free(err);
  }
}

String _importLocalInIsolate(
  int handleAddr,
  String fileName,
  String rgbaPath,
  int width,
  int height,
  int colorSpace,
  String metaJson,
) {
  final file = File(rgbaPath);
  final bytes = file.readAsBytesSync();
  try {
    file.deleteSync();
  } catch (_) {}

  final b = _Bindings();
  final h = Pointer<Void>.fromAddress(handleAddr);
  final namePtr = fileName.toNativeUtf8();
  final metaPtr = metaJson.toNativeUtf8();
  final bufPtr = malloc<Uint8>(bytes.length);
  final err = calloc<Pointer<Utf8>>();
  try {
    bufPtr.asTypedList(bytes.length).setAll(0, bytes);
    final raw = b.takeString(
      b.importLocal(h, namePtr, width, height, bufPtr, bytes.length, colorSpace, metaPtr, err),
    );
    if (raw == null) throw b.takeError(err);
    return raw;
  } finally {
    calloc.free(namePtr);
    calloc.free(metaPtr);
    malloc.free(bufPtr);
    calloc.free(err);
  }
}
