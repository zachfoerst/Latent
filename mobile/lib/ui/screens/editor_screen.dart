import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import '../../core/app_state.dart';
import '../../core/models.dart';
import '../../core/rust_ffi.dart';
import '../theme.dart';
import '../widgets/crop_overlay.dart';
import '../widgets/darkroom_chrome.dart';
import '../widgets/precision_ruler.dart';
import 'drawers.dart';

enum _Tool { light, color, crop, cull }

enum _LightParam { exposure, contrast }

enum _ColorParam { temperature, tint, saturation }

class EditorScreen extends StatefulWidget {
  final AppState app;
  final String assetId;
  final String? initialTool;
  final bool initialSplit;
  final bool initialInfo;
  final bool initialExport;

  const EditorScreen({
    super.key,
    required this.app,
    required this.assetId,
    this.initialTool,
    this.initialSplit = false,
    this.initialInfo = false,
    this.initialExport = false,
  });

  @override
  State<EditorScreen> createState() => _EditorScreenState();
}

class _EditorScreenState extends State<EditorScreen> {
  late EditParams _params;
  late EditParams _committed;
  HistoryState _history = HistoryState.empty;
  PreviewMetadata? _meta;

  _Tool _tool = _Tool.light;
  _LightParam _lightParam = _LightParam.exposure;
  _ColorParam _colorParam = _ColorParam.temperature;

  bool _showBefore = false;
  bool _splitView = false;
  double _splitRatio = 0.5;

  ui.Image? _image;
  ui.Image? _beforeImage;
  String? _renderError;
  double _lastMillis = 0;

  Size _canvasSize = Size.zero;
  double _devicePixelRatio = 2.0;

  // Latest-wins background render queue.
  bool _renderRunning = false;
  ({EditParams main, EditParams? before, int maxW, int maxH})? _pendingJob;
  String? _cachedBeforeKey;
  ui.Image? _cachedBeforeImg;

  // Zoom / pan controller.
  final TransformationController _zoomCtrl = TransformationController();
  double _currentZoom = 1.0;

  @override
  void initState() {
    super.initState();
    final c = widget.app.core;
    final initial = c != null
        ? _tryReadParams(c, widget.assetId)
        : (widget.app.assetById(widget.assetId)?.editParams ?? EditParams.neutral);
    _params = initial;
    _committed = initial;
    _history = widget.app.historyState(widget.assetId);
    if (c != null) {
      try {
        _meta = c.previewMetadata(widget.assetId);
      } catch (_) {}
    }
    if (widget.initialTool != null) {
      switch (widget.initialTool!.toLowerCase()) {
        case 'color':
          _tool = _Tool.color;
          break;
        case 'crop':
          _tool = _Tool.crop;
          break;
        case 'cull':
          _tool = _Tool.cull;
          break;
        default:
          _tool = _Tool.light;
      }
    }
    _splitView = widget.initialSplit;
    widget.app.addListener(_onAppChanged);
    _zoomCtrl.addListener(() {
      final s = _zoomCtrl.value.getMaxScaleOnAxis();
      if ((s - _currentZoom).abs() > 0.02 && mounted) {
        setState(() => _currentZoom = s);
      }
    });

    if (widget.initialInfo) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _openInfo());
    } else if (widget.initialExport) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _openExport());
    }
  }

  EditParams _tryReadParams(LatentCore c, String id) {
    try {
      return c.params(id);
    } catch (_) {
      return widget.app.assetById(id)?.editParams ?? EditParams.neutral;
    }
  }

  @override
  void dispose() {
    widget.app.removeListener(_onAppChanged);
    _zoomCtrl.dispose();
    super.dispose();
  }

  void _onAppChanged() {
    final c = widget.app.core;
    if (c == null || !mounted) return;
    final fresh = _tryReadParams(c, widget.assetId);
    if (fresh != _committed) {
      setState(() {
        _committed = fresh;
        _params = fresh;
        _history = widget.app.historyState(widget.assetId);
      });
      _requestRender();
    }
  }

  Asset? get _liveAsset => widget.app.assetById(widget.assetId);

  EditParams get _displayParams {
    final base = _showBefore ? _params.before : _params;
    return _tool == _Tool.crop ? base.uncropped : base;
  }

  EditParams? get _splitBeforeParams =>
      (_splitView && _tool != _Tool.crop && !_showBefore) ? _params.before : null;

  void _requestRender() {
    if (_canvasSize.isEmpty) return;
    final w = math.max(120, (_canvasSize.width * _devicePixelRatio).round());
    final h = math.max(120, (_canvasSize.height * _devicePixelRatio).round());
    _pendingJob = (main: _displayParams, before: _splitBeforeParams, maxW: w, maxH: h);
    if (!_renderRunning) {
      _renderRunning = true;
      unawaited(_drainRenderQueue());
    }
  }

  Future<void> _drainRenderQueue() async {
    final c = widget.app.core;
    if (c == null) {
      _renderRunning = false;
      return;
    }
    while (_pendingJob != null) {
      final job = _pendingJob!;
      _pendingJob = null;
      final sw = Stopwatch()..start();
      try {
        final buf = await c.renderAsync(
          assetId: widget.assetId,
          params: job.main,
          maxWidth: job.maxW,
          maxHeight: job.maxH,
          colorSpace: OutputColorSpace.srgb,
        );
        final img = await decodeRgbaImage(buf.rgba, buf.width, buf.height);

        ui.Image? beforeImg;
        if (job.before != null) {
          final bKey = '${job.before!.toJsonString()}|${job.maxW}x${job.maxH}';
          if (bKey == _cachedBeforeKey && _cachedBeforeImg != null) {
            beforeImg = _cachedBeforeImg;
          } else {
            final bBuf = await c.renderAsync(
              assetId: widget.assetId,
              params: job.before!,
              maxWidth: job.maxW,
              maxHeight: job.maxH,
              colorSpace: OutputColorSpace.srgb,
            );
            beforeImg = await decodeRgbaImage(bBuf.rgba, bBuf.width, bBuf.height);
            _cachedBeforeKey = bKey;
            _cachedBeforeImg = beforeImg;
          }
        }
        sw.stop();
        if (!mounted) return;
        setState(() {
          _image = img;
          _beforeImage = beforeImg;
          _renderError = null;
          _lastMillis = sw.elapsedMicroseconds / 1000.0;
        });
      } catch (e) {
        if (!mounted) return;
        setState(() => _renderError = e.toString());
      }
    }
    _renderRunning = false;
  }

  void _commit() {
    _requestRender();
    if (_params == _committed) return;
    setState(() => _committed = _params);
    widget.app.commit(widget.assetId, _params);
    setState(() => _history = widget.app.historyState(widget.assetId));
  }

  void _undo() {
    final next = widget.app.undo(widget.assetId);
    if (next != null) {
      HapticFeedback.lightImpact();
      setState(() {
        _params = next;
        _committed = next;
        _history = widget.app.historyState(widget.assetId);
      });
      _requestRender();
    }
  }

  void _redo() {
    final next = widget.app.redo(widget.assetId);
    if (next != null) {
      HapticFeedback.lightImpact();
      setState(() {
        _params = next;
        _committed = next;
        _history = widget.app.historyState(widget.assetId);
      });
      _requestRender();
    }
  }

  void _resetAll() {
    if (_params.isNeutral) return;
    HapticFeedback.mediumImpact();
    setState(() => _params = EditParams.neutral);
    _commit();
  }

  void _resetZoom() {
    _zoomCtrl.value = Matrix4.identity();
    setState(() => _currentZoom = 1.0);
  }

  void _toggleDoubleTapZoom() {
    if (_tool == _Tool.crop || _splitView) return;
    if (_currentZoom > 1.1) {
      _resetZoom();
    } else {
      final w = _canvasSize.width;
      final h = _canvasSize.height;
      const scale = 2.4;
      _zoomCtrl.value = Matrix4.identity()
        ..translateByDouble(-w * (scale - 1) / 2, -h * (scale - 1) / 2, 0.0, 1.0)
        ..scaleByDouble(scale, scale, 1.0, 1.0);
    }
  }

  void _openInfo() {
    final a = _liveAsset;
    if (a == null) return;
    showDarkroomDrawer(
      context: context,
      title: 'Photo Info',
      builder: (_) => PhotoInfoDrawerContent(
        asset: a,
        meta: _meta,
        supportsP3: widget.app.supportsP3,
      ),
    );
  }

  void _openExport() {
    final a = _liveAsset;
    final c = widget.app.core;
    if (a == null || c == null) return;
    showDarkroomDrawer(
      context: context,
      title: 'Export JPEG',
      builder: (_) => ExportDrawerContent(
        core: c,
        asset: a,
        params: _params,
        meta: _meta,
      ),
    );
  }

  String _formatTemperature(double t) {
    final asShot = _meta?.asShotKelvin;
    if (asShot != null && asShot > 0) {
      final k = LatentCore.kelvinLabel(asShot, t);
      if (k > 0) return '${(k / 10).round() * 10} K';
    }
    final sign = t > 0 ? '+' : '';
    return '$sign${t.round()} mired';
  }

  String _formatSignedInt(double v) => '${v > 0 ? '+' : ''}${v.round()}';
  String _formatEv(double v) => '${v >= 0 ? '+' : ''}${v.toStringAsFixed(2)} EV';

  @override
  Widget build(BuildContext context) {
    _devicePixelRatio = MediaQuery.of(context).devicePixelRatio;
    return AnimatedBuilder(
      animation: widget.app,
      builder: (context, _) {
        final asset = _liveAsset;
        final conflicts = widget.app.conflictsFor(widget.assetId);

        return Container(
          color: DarkroomColors.bgCanvas,
          child: SafeArea(
            bottom: false,
            child: Column(
              children: [
                _topBar(asset),
                for (final c in conflicts) _conflictBanner(c),
                Expanded(child: _canvasArea()),
                _toolDeck(asset),
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _topBar(Asset? asset) => Container(
        height: 46,
        padding: const EdgeInsets.symmetric(horizontal: 10),
        decoration: const BoxDecoration(
          color: DarkroomColors.bgCanvas,
          border: Border(bottom: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: Row(
          children: [
            DarkroomIconButton(
              icon: Icons.arrow_back,
              size: 32,
              tooltip: 'Back',
              onTap: () => Navigator.of(context).pop(),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    asset?.fileName ?? '',
                    style: DarkroomText.body.copyWith(fontWeight: FontWeight.w600, fontSize: 13),
                    overflow: TextOverflow.ellipsis,
                  ),
                  Text(
                    _params != _committed
                        ? 'EDITING…'
                        : (asset?.isLocal == true
                            ? 'ON THIS DEVICE · SAVED'
                            : 'SAVED · REV ${asset?.serverRevision ?? 0}'),
                    style: DarkroomText.microLabel.copyWith(
                      fontSize: 9.5,
                      color: _params == _committed ? DarkroomColors.textMuted : DarkroomColors.accent,
                    ),
                  ),
                ],
              ),
            ),
            DarkroomIconButton(
              icon: Icons.undo,
              size: 32,
              enabled: _history.canUndo,
              tooltip: 'Undo',
              onTap: _undo,
            ),
            const SizedBox(width: 5),
            DarkroomIconButton(
              icon: Icons.redo,
              size: 32,
              enabled: _history.canRedo,
              tooltip: 'Redo',
              onTap: _redo,
            ),
            const SizedBox(width: 5),
            DarkroomIconButton(
              icon: Icons.info_outline,
              size: 32,
              tooltip: 'Photo Info',
              onTap: _openInfo,
            ),
            const SizedBox(width: 5),
            DarkroomIconButton(
              icon: Icons.ios_share,
              size: 32,
              tooltip: 'Export JPEG',
              onTap: _openExport,
            ),
            const SizedBox(width: 5),
            DarkroomIconButton(
              icon: Icons.restart_alt,
              size: 32,
              enabled: !_params.isNeutral,
              tooltip: 'Reset all',
              onTap: _resetAll,
            ),
          ],
        ),
      );

  Widget _conflictBanner(SyncConflict c) => Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
        decoration: BoxDecoration(
          color: DarkroomColors.warning.withValues(alpha: 0.12),
          border: Border(
            bottom: BorderSide(color: DarkroomColors.warning.withValues(alpha: 0.5), width: 1),
          ),
        ),
        child: Row(
          children: [
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text('${c.displayField} conflict',
                      style: DarkroomText.body.copyWith(fontWeight: FontWeight.w600, fontSize: 12.5)),
                  Text('Mac ${c.formatValue(c.macValue)} · Phone ${c.formatValue(c.deviceValue)}',
                      style: DarkroomText.readoutSmall),
                ],
              ),
            ),
            DarkroomButton(
              label: 'Mac',
              compact: true,
              onTap: () => widget.app.resolveConflict(c, keepDevice: false),
            ),
            const SizedBox(width: 6),
            DarkroomButton(
              label: 'Phone',
              compact: true,
              primary: true,
              onTap: () => widget.app.resolveConflict(c, keepDevice: true),
            ),
          ],
        ),
      );

  Widget _canvasArea() {
    final canZoom = _tool != _Tool.crop && !_splitView;
    final dimsText = _meta != null ? '${_meta!.width}×${_meta!.height}' : 'PREVIEW';
    final badge = _showBefore
        ? 'BEFORE'
        : (_splitView && _tool != _Tool.crop)
            ? 'SPLIT COMPARE'
            : '$dimsText · ACES 1.3.1';

    return LayoutBuilder(
      builder: (context, constraints) {
        final sz = constraints.biggest;
        if ((sz.width - _canvasSize.width).abs() > 1 || (sz.height - _canvasSize.height).abs() > 1) {
          _canvasSize = sz;
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) _requestRender();
          });
        }

        return Stack(
          fit: StackFit.expand,
          children: [
            if (_image != null)
              Center(
                child: canZoom
                    ? GestureDetector(
                        onDoubleTap: _toggleDoubleTapZoom,
                        child: InteractiveViewer(
                          transformationController: _zoomCtrl,
                          minScale: 1.0,
                          maxScale: 5.0,
                          child: RawImage(image: _image, fit: BoxFit.contain),
                        ),
                      )
                    : AspectRatio(
                        aspectRatio: _image!.width / math.max(1, _image!.height),
                        child: Stack(
                          fit: StackFit.expand,
                          children: [
                            RawImage(image: _image, fit: BoxFit.contain),
                            if (_tool == _Tool.crop)
                              CropOverlayWidget(
                                crop: _params.crop,
                                onChanged: (next) => setState(() => _params = _params.copyWith(crop: next)),
                                onCommit: _commit,
                              )
                            else if (_splitView && !_showBefore && _beforeImage != null)
                              SplitCompareOverlay(
                                beforeImage: _beforeImage!,
                                ratio: _splitRatio,
                                onRatioChanged: (r) => setState(() => _splitRatio = r),
                              ),
                          ],
                        ),
                      ),
              )
            else if (_renderError != null)
              Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Text(_renderError!, style: DarkroomText.secondary),
                ),
              )
            else
              const Center(child: Text('RENDERING…', style: DarkroomText.microLabel)),

            // Bottom subtle darkroom telemetry + Split / Hold-Before buttons.
            Positioned(
              left: 12,
              right: 12,
              bottom: 10,
              child: Row(
                children: [
                  Container(
                    padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
                    decoration: BoxDecoration(
                      color: const Color(0xCC0A0B0D),
                      borderRadius: BorderRadius.circular(5),
                      border: Border.all(color: DarkroomColors.hairline, width: 1),
                    ),
                    child: Text(
                      '$badge · ${_lastMillis.round()} ms',
                      style: DarkroomText.readoutSmall.copyWith(fontSize: 10.5),
                    ),
                  ),
                  if (_currentZoom > 1.05 && canZoom) ...[
                    const SizedBox(width: 6),
                    GestureDetector(
                      onTap: _resetZoom,
                      child: Container(
                        padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 4),
                        decoration: BoxDecoration(
                          color: DarkroomColors.accentDim,
                          borderRadius: BorderRadius.circular(5),
                          border: Border.all(color: DarkroomColors.accent, width: 1),
                        ),
                        child: Text(
                          '${_currentZoom.toStringAsFixed(1)}×',
                          style: DarkroomText.readoutSmall.copyWith(
                            fontSize: 10.5,
                            color: DarkroomColors.accent,
                          ),
                        ),
                      ),
                    ),
                  ],
                  const Spacer(),
                  if (_tool != _Tool.crop) ...[
                    DarkroomIconButton(
                      icon: Icons.compare,
                      size: 32,
                      active: _splitView,
                      tooltip: 'Split before/after',
                      onTap: () {
                        setState(() {
                          _splitView = !_splitView;
                          if (_splitView) _resetZoom();
                        });
                        _requestRender();
                      },
                    ),
                    const SizedBox(width: 6),
                  ],
                  GestureDetector(
                    onTapDown: (_) {
                      setState(() => _showBefore = true);
                      _requestRender();
                    },
                    onTapUp: (_) {
                      setState(() => _showBefore = false);
                      _requestRender();
                    },
                    onTapCancel: () {
                      setState(() => _showBefore = false);
                      _requestRender();
                    },
                    child: Container(
                      width: 32,
                      height: 32,
                      decoration: BoxDecoration(
                        color: _showBefore ? DarkroomColors.accentDim : DarkroomColors.bgElevated,
                        borderRadius: BorderRadius.circular(7),
                        border: Border.all(
                          color: _showBefore ? DarkroomColors.accent : DarkroomColors.hairline,
                          width: 1,
                        ),
                      ),
                      alignment: Alignment.center,
                      child: Icon(
                        Icons.flip,
                        size: 16,
                        color: _showBefore ? DarkroomColors.accent : DarkroomColors.textPrimary,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
        );
      },
    );
  }

  // ---- Matte Darkroom Tool Deck ----

  Widget _toolDeck(Asset? asset) => Container(
        decoration: const BoxDecoration(
          color: DarkroomColors.bgSurface,
          border: Border(top: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: SafeArea(
          top: false,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Padding(
                padding: const EdgeInsets.only(top: 12, bottom: 10),
                child: _activeToolBody(asset),
              ),
              Container(height: 1, color: DarkroomColors.hairline),
              _bottomToolRail(),
            ],
          ),
        ),
      );

  Widget _activeToolBody(Asset? asset) {
    switch (_tool) {
      case _Tool.light:
        return _lightTool();
      case _Tool.color:
        return _colorTool();
      case _Tool.crop:
        return _cropTool(asset);
      case _Tool.cull:
        return _cullTool(asset);
    }
  }

  Widget _lightTool() {
    final isExp = _lightParam == _LightParam.exposure;
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Row(
            children: [
              _paramChip(
                label: 'EXPOSURE',
                value: _formatEv(_params.exposure),
                active: isExp,
                modified: _params.exposure.abs() > 0.005,
                onTap: () => setState(() => _lightParam = _LightParam.exposure),
              ),
              const SizedBox(width: 8),
              _paramChip(
                label: 'CONTRAST',
                value: _formatSignedInt(_params.contrast),
                active: !isExp,
                modified: _params.contrast.abs() > 0.5,
                onTap: () => setState(() => _lightParam = _LightParam.contrast),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        if (isExp)
          PrecisionRulerSlider(
            label: 'Exposure',
            formattedValue: _formatEv(_params.exposure),
            value: _params.exposure,
            min: -5.0,
            max: 5.0,
            step: 0.05,
            majorInterval: 1.0,
            onChanged: (v) {
              setState(() => _params = _params.copyWith(exposure: v));
              _requestRender();
            },
            onCommit: _commit,
          )
        else
          PrecisionRulerSlider(
            label: 'Contrast',
            formattedValue: _formatSignedInt(_params.contrast),
            value: _params.contrast,
            min: -100,
            max: 100,
            step: 1,
            majorInterval: 20,
            onChanged: (v) {
              setState(() => _params = _params.copyWith(contrast: v));
              _requestRender();
            },
            onCommit: _commit,
          ),
      ],
    );
  }

  Widget _colorTool() {
    final asShot = _meta?.asShotKelvin;
    final tempSub = (asShot != null && asShot > 0)
        ? 'As shot ≈ ${(asShot / 10).round() * 10} K'
        : 'Relative mireds';

    return Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Row(
            children: [
              _paramChip(
                label: 'TEMP',
                value: _formatTemperature(_params.temperature),
                active: _colorParam == _ColorParam.temperature,
                modified: _params.temperature.abs() > 0.5,
                onTap: () => setState(() => _colorParam = _ColorParam.temperature),
              ),
              const SizedBox(width: 6),
              _paramChip(
                label: 'TINT',
                value: _formatSignedInt(_params.tint),
                active: _colorParam == _ColorParam.tint,
                modified: _params.tint.abs() > 0.5,
                onTap: () => setState(() => _colorParam = _ColorParam.tint),
              ),
              const SizedBox(width: 6),
              _paramChip(
                label: 'SAT',
                value: _formatSignedInt(_params.saturation),
                active: _colorParam == _ColorParam.saturation,
                modified: _params.saturation.abs() > 0.5,
                onTap: () => setState(() => _colorParam = _ColorParam.saturation),
              ),
            ],
          ),
        ),
        const SizedBox(height: 12),
        if (_colorParam == _ColorParam.temperature)
          PrecisionRulerSlider(
            label: 'Temperature',
            subtitle: tempSub,
            formattedValue: _formatTemperature(_params.temperature),
            value: _params.temperature,
            min: -100,
            max: 100,
            step: 1,
            majorInterval: 20,
            leftTint: DarkroomColors.tempCool,
            rightTint: DarkroomColors.tempWarm,
            onChanged: (v) {
              setState(() => _params = _params.copyWith(temperature: v));
              _requestRender();
            },
            onCommit: _commit,
          )
        else if (_colorParam == _ColorParam.tint)
          PrecisionRulerSlider(
            label: 'Tint',
            formattedValue: _formatSignedInt(_params.tint),
            value: _params.tint,
            min: -100,
            max: 100,
            step: 1,
            majorInterval: 20,
            leftTint: DarkroomColors.tintGreen,
            rightTint: DarkroomColors.tintMagenta,
            onChanged: (v) {
              setState(() => _params = _params.copyWith(tint: v));
              _requestRender();
            },
            onCommit: _commit,
          )
        else
          PrecisionRulerSlider(
            label: 'Saturation',
            formattedValue: _formatSignedInt(_params.saturation),
            value: _params.saturation,
            min: -100,
            max: 100,
            step: 1,
            majorInterval: 20,
            onChanged: (v) {
              setState(() => _params = _params.copyWith(saturation: v));
              _requestRender();
            },
            onCommit: _commit,
          ),
      ],
    );
  }

  Widget _paramChip({
    required String label,
    required String value,
    required bool active,
    required bool modified,
    required VoidCallback onTap,
  }) =>
      Expanded(
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: onTap,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            decoration: BoxDecoration(
              color: active ? DarkroomColors.bgControl : DarkroomColors.bgElevated,
              borderRadius: BorderRadius.circular(7),
              border: Border.all(
                color: active ? DarkroomColors.accent : DarkroomColors.hairline,
                width: 1,
              ),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Text(
                      label,
                      style: DarkroomText.microLabel.copyWith(
                        fontSize: 9.5,
                        color: active ? DarkroomColors.accent : DarkroomColors.textSecondary,
                      ),
                    ),
                    const Spacer(),
                    if (modified)
                      Container(
                        width: 5,
                        height: 5,
                        decoration: const BoxDecoration(
                          color: DarkroomColors.accent,
                          shape: BoxShape.circle,
                        ),
                      ),
                  ],
                ),
                const SizedBox(height: 3),
                Text(value, style: DarkroomText.readout.copyWith(fontSize: 12.5)),
              ],
            ),
          ),
        ),
      );

  Widget _cropTool(Asset? asset) {
    final srcAspect =
        (asset?.sourceWidth ?? 3).toDouble() / math.max(1, asset?.sourceHeight ?? 2).toDouble();
    const presets = <(String, double?)>[
      ('ORIGINAL', null),
      ('1:1', 1.0),
      ('4:5', 0.8),
      ('3:2', 1.5),
      ('16:9', 16.0 / 9.0),
    ];

    void applyAspect(double? target) {
      if (target == null) {
        setState(() => _params = _params.copyWith(crop: const CropRect()));
        _commit();
        return;
      }
      final k = target / srcAspect;
      var w = 1.0;
      var h = 1.0;
      if (k < 1) {
        w = k;
      } else {
        h = 1 / k;
      }
      final c = _params.crop;
      final cx = c.x + c.w / 2;
      final cy = c.y + c.h / 2;
      final nx = (cx - w / 2).clamp(0.0, 1.0 - w);
      final ny = (cy - h / 2).clamp(0.0, 1.0 - h);
      setState(() => _params = _params.copyWith(crop: CropRect(x: nx, y: ny, w: w, h: h)));
      _commit();
    }

    final c = _params.crop;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              for (var i = 0; i < presets.length; i++) ...[
                if (i > 0) const SizedBox(width: 6),
                Expanded(
                  child: GestureDetector(
                    onTap: () => applyAspect(presets[i].$2),
                    child: Container(
                      padding: const EdgeInsets.symmetric(vertical: 9),
                      decoration: BoxDecoration(
                        color: DarkroomColors.bgElevated,
                        borderRadius: BorderRadius.circular(6),
                        border: Border.all(color: DarkroomColors.hairline),
                      ),
                      alignment: Alignment.center,
                      child: Text(
                        presets[i].$1,
                        style: DarkroomText.microLabel.copyWith(
                          fontSize: 10,
                          color: DarkroomColors.textPrimary,
                        ),
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
          const SizedBox(height: 12),
          Row(
            children: [
              Text(
                'X ${c.x.toStringAsFixed(2)}  Y ${c.y.toStringAsFixed(2)}  W ${c.w.toStringAsFixed(2)}  H ${c.h.toStringAsFixed(2)}',
                style: DarkroomText.mono,
              ),
              const Spacer(),
              DarkroomButton(
                label: 'Reset Crop',
                compact: true,
                onTap: c.isFull ? null : () => applyAspect(null),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _cullTool(Asset? asset) {
    if (asset == null) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Row(
            children: [
              const Text('RATING', style: DarkroomText.microLabel),
              const Spacer(),
              for (var star = 1; star <= 5; star++)
                GestureDetector(
                  onTap: () {
                    HapticFeedback.selectionClick();
                    widget.app.setCulling(
                      asset.assetId,
                      rating: asset.rating == star ? 0 : star,
                    );
                  },
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
                    child: Icon(
                      star <= asset.rating ? Icons.star : Icons.star_border,
                      size: 22,
                      color: star <= asset.rating ? DarkroomColors.accent : DarkroomColors.textMuted,
                    ),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 10),
          Row(
            children: [
              const Text('FLAG', style: DarkroomText.microLabel),
              const SizedBox(width: 16),
              Expanded(
                child: DarkroomSegmented<int>(
                  items: const [(-1, 'Reject'), (0, 'None'), (1, 'Pick')],
                  selected: asset.pickFlag,
                  onSelected: (v) {
                    HapticFeedback.selectionClick();
                    widget.app.setCulling(asset.assetId, pickFlag: v);
                  },
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          Row(
            children: [
              const Text('LABEL', style: DarkroomText.microLabel),
              const Spacer(),
              for (final cl in ColorLabel.values)
                GestureDetector(
                  onTap: () {
                    HapticFeedback.selectionClick();
                    widget.app.setCulling(asset.assetId, colorLabel: cl.code);
                  },
                  child: Container(
                    width: 24,
                    height: 24,
                    margin: const EdgeInsets.only(left: 8),
                    decoration: BoxDecoration(
                      color: cl == ColorLabel.none ? DarkroomColors.bgElevated : cl.color,
                      shape: BoxShape.circle,
                      border: Border.all(
                        color: asset.colorLabel == cl.code
                            ? DarkroomColors.textPrimary
                            : DarkroomColors.hairlineStrong,
                        width: asset.colorLabel == cl.code ? 2 : 1,
                      ),
                    ),
                    alignment: Alignment.center,
                    child: cl == ColorLabel.none
                        ? const Icon(Icons.block, size: 12, color: DarkroomColors.textSecondary)
                        : null,
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _bottomToolRail() {
    const items = <(_Tool, IconData, String)>[
      (_Tool.light, Icons.wb_sunny_outlined, 'LIGHT'),
      (_Tool.color, Icons.palette_outlined, 'COLOR'),
      (_Tool.crop, Icons.crop, 'CROP'),
      (_Tool.cull, Icons.star_outline, 'CULL'),
    ];
    return SizedBox(
      height: 52,
      child: Row(
        children: [
          for (final item in items)
            Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () {
                  if (_tool == item.$1) return;
                  HapticFeedback.selectionClick();
                  setState(() {
                    _tool = item.$1;
                    if (_tool == _Tool.crop) _resetZoom();
                  });
                  _requestRender();
                },
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Icon(
                      item.$2,
                      size: 18,
                      color: _tool == item.$1 ? DarkroomColors.accent : DarkroomColors.textSecondary,
                    ),
                    const SizedBox(height: 3),
                    Text(
                      item.$3,
                      style: DarkroomText.microLabel.copyWith(
                        fontSize: 9.5,
                        color: _tool == item.$1 ? DarkroomColors.accent : DarkroomColors.textSecondary,
                      ),
                    ),
                    const SizedBox(height: 3),
                    Container(
                      width: 18,
                      height: 2,
                      color: _tool == item.$1 ? DarkroomColors.accent : const Color(0x00000000),
                    ),
                  ],
                ),
              ),
            ),
        ],
      ),
    );
  }
}
