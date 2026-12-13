import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';

import 'models.dart';
import 'platform_bridge.dart';
import 'rust_ffi.dart';

enum SyncPhase { notPaired, idle, syncing, offline, failed }

class AppState extends ChangeNotifier {
  LatentCore? core;
  String? startupError;
  bool initialized = false;
  bool supportsP3 = false;
  String cacheDir = '';
  List<String> launchArgs = const [];

  List<Asset> assets = const [];
  List<SyncConflict> conflicts = const [];
  CoreStatus? status;
  SyncPhase syncPhase = SyncPhase.notPaired;
  DateTime? lastSyncedAt;
  String? syncErrorKind;
  String? syncErrorMessage;
  SyncReport? lastReport;
  List<String> discoveredMacs = const [];
  bool importingLocal = false;
  String? importError;

  List<Asset> get syncedAssets => assets.where((a) => !a.isLocal).toList();
  List<Asset> get localAssets => assets.where((a) => a.isLocal).toList();

  Timer? _autoSyncTimer;
  Timer? _debounceSyncTimer;
  bool _syncInFlight = false;

  // Bounded LRU thumbnail cache (ui.Image + raw disk cache) + concurrency limiter.
  final LinkedHashMap<String, ui.Image> _thumbMem = LinkedHashMap();
  final Map<String, Future<ui.Image?>> _thumbPending = {};
  int _activeThumbRenders = 0;
  final Queue<Completer<void>> _thumbWaiters = Queue();

  Future<void> _acquireThumbSlot() async {
    if (_activeThumbRenders < 2) {
      _activeThumbRenders++;
      return;
    }
    final c = Completer<void>();
    _thumbWaiters.add(c);
    await c.future;
  }

  void _releaseThumbSlot() {
    if (_thumbWaiters.isNotEmpty) {
      _thumbWaiters.removeFirst().complete();
    } else {
      _activeThumbRenders = (_activeThumbRenders - 1).clamp(0, 2);
    }
  }

  bool get isPaired => status?.server != null;
  int get pendingEdits => status?.outbox ?? 0;

  Future<void> init() async {
    PlatformBridge.setDiscoveredMacsHandler((macs) {
      discoveredMacs = macs;
      notifyListeners();
    });
    try {
      if (!LatentCore.abiMatches) {
        startupError = 'Rust core ABI mismatch (expected v$kExpectedAbiVersion). Rebuild with ios/build-rust.sh.';
        initialized = true;
        notifyListeners();
        return;
      }
      final info = await PlatformBridge.deviceInfo();
      supportsP3 = info.supportsP3;
      cacheDir = info.cacheDir;
      launchArgs = info.launchArgs;

      var identity = await PlatformBridge.loadIdentity();
      if (identity == null || identity.isEmpty) {
        identity = LatentCore.generateIdentity();
        await PlatformBridge.saveIdentity(identity);
      }

      core = LatentCore.open(
        dir: info.dataDir,
        identityHex: identity,
        deviceName: info.deviceName,
      );
      reload();
      initialized = true;
      notifyListeners();
      startAutoSync();
    } catch (e) {
      startupError = e.toString();
      initialized = true;
      notifyListeners();
    }
  }

  void reload() {
    final c = core;
    if (c == null) return;
    try {
      status = c.status();
      assets = c.assets();
      conflicts = c.conflicts().where((x) => x.state == 'open').toList();
      if (status?.server == null) {
        syncPhase = SyncPhase.notPaired;
      } else if (syncPhase == SyncPhase.notPaired) {
        syncPhase = SyncPhase.idle;
      }
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
    }
    notifyListeners();
  }

  Asset? assetById(String id) {
    for (final a in assets) {
      if (a.assetId == id) return a;
    }
    return null;
  }

  List<SyncConflict> conflictsFor(String assetId) =>
      conflicts.where((c) => c.assetId == assetId).toList();

  void startAutoSync() {
    PlatformBridge.bonjourStart();
    _autoSyncTimer?.cancel();
    _autoSyncTimer = Timer.periodic(const Duration(seconds: 20), (_) => syncNow());
    syncNow();
  }

  void stopAutoSync() {
    _autoSyncTimer?.cancel();
    _autoSyncTimer = null;
    PlatformBridge.bonjourStop();
  }

  void scheduleSync() {
    _debounceSyncTimer?.cancel();
    _debounceSyncTimer = Timer(const Duration(milliseconds: 1500), () => syncNow());
  }

  Future<void> syncNow({String? overrideAddress}) async {
    final c = core;
    if (c == null || !isPaired || _syncInFlight) return;
    _syncInFlight = true;
    syncPhase = SyncPhase.syncing;
    syncErrorKind = null;
    syncErrorMessage = null;
    notifyListeners();

    try {
      SyncReport report;
      try {
        report = await c.syncAsync(address: overrideAddress);
      } on CoreException catch (err) {
        final serverName = status?.server?.serverName;
        if (overrideAddress == null &&
            err.kind == 'network' &&
            serverName != null &&
            discoveredMacs.contains(serverName)) {
          final freshAddr = await PlatformBridge.bonjourResolve(serverName);
          report = await c.syncAsync(address: freshAddr);
        } else {
          rethrow;
        }
      }
      lastReport = report;
      lastSyncedAt = DateTime.now();
      syncPhase = SyncPhase.idle;
    } on CoreException catch (err) {
      if (err.kind == 'network') {
        syncPhase = SyncPhase.offline;
        syncErrorKind = 'network';
        syncErrorMessage = err.message;
      } else {
        syncPhase = SyncPhase.failed;
        syncErrorKind = err.kind;
        syncErrorMessage = err.message;
      }
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'error';
      syncErrorMessage = e.toString();
    } finally {
      _syncInFlight = false;
      reload();
    }
  }

  void commit(String assetId, EditParams params) {
    final c = core;
    if (c == null) return;
    final isLocal = assetById(assetId)?.isLocal ?? false;
    try {
      if (c.commit(assetId, params) > 0) {
        reload();
        if (!isLocal) scheduleSync();
      }
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
      notifyListeners();
    }
  }

  EditParams? undo(String assetId) {
    final c = core;
    if (c == null) return null;
    final isLocal = assetById(assetId)?.isLocal ?? false;
    try {
      final next = c.undo(assetId);
      if (next != null) {
        reload();
        if (!isLocal) scheduleSync();
      }
      return next;
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
      notifyListeners();
      return null;
    }
  }

  EditParams? redo(String assetId) {
    final c = core;
    if (c == null) return null;
    final isLocal = assetById(assetId)?.isLocal ?? false;
    try {
      final next = c.redo(assetId);
      if (next != null) {
        reload();
        if (!isLocal) scheduleSync();
      }
      return next;
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
      notifyListeners();
      return null;
    }
  }

  HistoryState historyState(String assetId) {
    final c = core;
    if (c == null) return HistoryState.empty;
    try {
      return c.historyState(assetId);
    } catch (_) {
      return HistoryState.empty;
    }
  }

  void setCulling(String assetId, {int? rating, int? colorLabel, int? pickFlag}) {
    final c = core;
    if (c == null) return;
    final isLocal = assetById(assetId)?.isLocal ?? false;
    try {
      if (c.setCulling(assetId, rating: rating, colorLabel: colorLabel, pickFlag: pickFlag) > 0) {
        reload();
        if (!isLocal) scheduleSync();
      }
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
      notifyListeners();
    }
  }

  /// Open the OS photo picker and import chosen photos as on-device ACEScg proxies.
  Future<int> importFromDevicePhotos() async {
    final c = core;
    if (c == null || importingLocal) return 0;
    importingLocal = true;
    importError = null;
    notifyListeners();
    var count = 0;
    try {
      final picked = await PlatformBridge.pickLocalPhotos();
      for (final p in picked) {
        if (p.rgbaPath.isEmpty || p.width <= 0 || p.height <= 0) continue;
        await c.importLocalFromRgbaFileAsync(
          fileName: p.fileName,
          rgbaPath: p.rgbaPath,
          width: p.width,
          height: p.height,
          colorSpace: p.colorSpace,
          metaJson: jsonEncode(p.meta),
        );
        count++;
        reload();
      }
    } catch (e) {
      importError = e.toString();
    } finally {
      importingLocal = false;
      reload();
    }
    return count;
  }

  void deleteLocalAsset(String assetId) {
    final c = core;
    if (c == null) return;
    try {
      c.deleteLocal(assetId);
      reload();
    } catch (e) {
      importError = e.toString();
      notifyListeners();
    }
  }

  void resolveConflict(SyncConflict conflict, {required bool keepDevice}) {
    final c = core;
    if (c == null) return;
    try {
      c.resolveConflict(conflict.conflictId, keepDevice: keepDevice);
      reload();
      scheduleSync();
    } catch (e) {
      syncPhase = SyncPhase.failed;
      syncErrorKind = 'store';
      syncErrorMessage = e.toString();
      notifyListeners();
    }
  }

  void forgetMac() {
    try {
      core?.forgetServer();
    } catch (_) {}
    stopAutoSync();
    reload();
  }

  void onPaired() {
    reload();
    startAutoSync();
  }

  // ---- Thumbnails (memory LRU + raw RGBA disk cache) ----

  String _thumbKey(Asset a, int size) => '${a.assetId}|${a.paramsJson}|$size';

  ui.Image? cachedThumbnail(Asset a, {int size = 280}) => _thumbMem[_thumbKey(a, size)];

  Future<ui.Image?> loadThumbnail(Asset a, {int size = 280}) {
    final key = _thumbKey(a, size);
    final mem = _thumbMem[key];
    if (mem != null) return Future.value(mem);
    final existing = _thumbPending[key];
    if (existing != null) return existing;

    final fut = _renderOrReadThumb(a, size, key).whenComplete(() => _thumbPending.remove(key));
    _thumbPending[key] = fut;
    return fut;
  }

  Future<ui.Image?> _renderOrReadThumb(Asset a, int size, String key) async {
    final c = core;
    if (c == null || !a.isReady) return null;
    final diskFile = _diskThumbFile(key);
    if (diskFile != null && await diskFile.exists()) {
      try {
        final raw = await diskFile.readAsBytes();
        if (raw.length > 8) {
          final bd = ByteData.sublistView(raw, 0, 8);
          final w = bd.getUint32(0, Endian.little);
          final h = bd.getUint32(4, Endian.little);
          if (raw.length == 8 + w * h * 4) {
            final img = await decodeRgbaImage(raw.sublist(8), w, h);
            _putMemThumb(key, img);
            return img;
          }
        }
      } catch (e) {
        debugPrint('Thumbnail disk read failed: $e');
      }
    }

    await _acquireThumbSlot();
    try {
      final rendered = await c.renderAsync(
        assetId: a.assetId,
        params: a.editParams,
        maxWidth: size,
        maxHeight: size,
        colorSpace: OutputColorSpace.srgb,
      );
      if (diskFile != null) {
        final header = ByteData(8)
          ..setUint32(0, rendered.width, Endian.little)
          ..setUint32(4, rendered.height, Endian.little);
        final out = Uint8List(8 + rendered.rgba.length);
        out.setRange(0, 8, header.buffer.asUint8List());
        out.setRange(8, out.length, rendered.rgba);
        unawaited(diskFile.writeAsBytes(out, flush: false));
      }
      final img = await decodeRgbaImage(rendered.rgba, rendered.width, rendered.height);
      _putMemThumb(key, img);
      return img;
    } catch (e) {
      debugPrint('Thumbnail render failed: $e');
      return null;
    } finally {
      _releaseThumbSlot();
    }
  }

  File? _diskThumbFile(String key) {
    if (cacheDir.isEmpty) return null;
    // FNV-1a 64-bit hash for safe filename.
    var h = BigInt.parse('14695981039346656037');
    final prime = BigInt.parse('1099511628211');
    final mask = (BigInt.one << 64) - BigInt.one;
    for (final b in key.codeUnits) {
      h = ((h ^ BigInt.from(b)) * prime) & mask;
    }
    return File('$cacheDir/${h.toRadixString(16).padLeft(16, '0')}.rgba');
  }

  void _putMemThumb(String key, ui.Image img) {
    _thumbMem.remove(key);
    _thumbMem[key] = img;
    while (_thumbMem.length > 64) {
      final oldest = _thumbMem.keys.first;
      _thumbMem.remove(oldest);
    }
    notifyListeners();
  }

  @override
  void dispose() {
    _autoSyncTimer?.cancel();
    _debounceSyncTimer?.cancel();
    core?.close();
    super.dispose();
  }
}

Future<ui.Image> decodeRgbaImage(Uint8List rgba, int width, int height) {
  final completer = Completer<ui.Image>();
  ui.decodeImageFromPixels(
    rgba,
    width,
    height,
    ui.PixelFormat.rgba8888,
    completer.complete,
  );
  return completer.future;
}
