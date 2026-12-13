import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';

import '../../core/app_state.dart';
import '../../core/models.dart';
import '../../core/platform_bridge.dart';
import '../../core/rust_ffi.dart';
import '../theme.dart';
import '../widgets/darkroom_chrome.dart';

// ---------------------------------------------------------------------------
// Photo Info Inspector Drawer
// ---------------------------------------------------------------------------

class PhotoInfoDrawerContent extends StatelessWidget {
  final Asset asset;
  final PreviewMetadata? meta;
  final bool supportsP3;

  const PhotoInfoDrawerContent({
    super.key,
    required this.asset,
    required this.meta,
    required this.supportsP3,
  });

  String _formatDate(int? unix) {
    if (unix == null) return '—';
    final dt = DateTime.fromMillisecondsSinceEpoch(unix * 1000).toLocal();
    final mo = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'][dt.month - 1];
    final hh = dt.hour.toString().padLeft(2, '0');
    final mm = dt.minute.toString().padLeft(2, '0');
    return '$mo ${dt.day}, ${dt.year} · $hh:$mm';
  }

  String _formatShutter(double s) {
    if (s <= 0) return '—';
    if (s >= 1.0) return '${s.toStringAsFixed(1)} s';
    final d = (1.0 / s).round().clamp(1, 32000);
    return '1/$d s';
  }

  @override
  Widget build(BuildContext context) {
    final m = meta;
    final mp = (asset.sourceWidth * asset.sourceHeight) / 1e6;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _section('PHOTO', [
          _kv('File', asset.fileName),
          _kv('Source', asset.isLocal ? 'On this device' : 'Synced from Mac'),
          _kv('Captured', _formatDate(m?.captureTimeUnix ?? asset.captureTimeUnix)),
          _kv('Camera', (m != null && m.camera.isNotEmpty) ? m.camera : asset.camera),
          if (m != null && m.lens.isNotEmpty) _kv('Lens', m.lens),
        ]),
        if (m != null) ...[
          const SizedBox(height: 16),
          _section('EXPOSURE', [
            if (m.focalLengthMm > 0) _kv('Focal Length', '${m.focalLengthMm.round()} mm'),
            if (m.aperture > 0) _kv('Aperture', 'f/${m.aperture.toStringAsFixed(1)}'),
            if (m.shutterSeconds > 0) _kv('Shutter', _formatShutter(m.shutterSeconds)),
            if (m.iso > 0) _kv('ISO', m.iso.round().toString()),
            _kv(
              'As-shot WB',
              (m.asShotKelvin != null && m.asShotKelvin! > 0)
                  ? '≈ ${(m.asShotKelvin! / 10).round() * 10} K'
                  : 'Not recorded (mireds)',
            ),
          ]),
          const SizedBox(height: 16),
          _section('COLOR PIPELINE', [
            _kv(asset.isLocal ? 'Original Image' : 'Original RAW',
                '${m.sourceWidth} × ${m.sourceHeight} (${mp.toStringAsFixed(1)} MP)'),
            _kv('Working Proxy', '${m.width} × ${m.height} (${m.mantissaBits}-bit f16)'),
            _kv('Working Space', m.workingSpace),
            _kv('Display Transform', 'ACES 1.3.1 RRT/ODT'),
            _kv('Display Gamut', supportsP3 ? 'Wide Gamut (Display P3)' : 'sRGB'),
            _kv('Reference White', m.referenceWhite.toStringAsFixed(4)),
          ]),
        ],
        const SizedBox(height: 16),
        _section(asset.isLocal ? 'ORGANIZATION' : 'ORGANIZATION & SYNC', [
          _kv('Rating', asset.rating > 0 ? '★' * asset.rating : 'Unrated'),
          _kv('Flag', asset.pickFlagEnum.label),
          _kv('Color Label', asset.colorLabelEnum.label),
          if (asset.keywords.isNotEmpty) _kv('Keywords', asset.keywords.join(', ')),
          if (!asset.isLocal) ...[
            _kv('Sync Revision', 'Rev ${asset.serverRevision}'),
            _kv('Pending Ops', '${asset.pendingOps}'),
          ],
        ]),
      ],
    );
  }

  Widget _section(String title, List<Widget> rows) => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Padding(
            padding: const EdgeInsets.only(bottom: 8),
            child: Text(title, style: DarkroomText.microLabel),
          ),
          Container(
            decoration: BoxDecoration(
              color: DarkroomColors.bgElevated,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: DarkroomColors.hairline, width: 1),
            ),
            child: Column(
              children: [
                for (var i = 0; i < rows.length; i++) ...[
                  if (i > 0) Container(height: 1, color: DarkroomColors.hairline),
                  rows[i],
                ],
              ],
            ),
          ),
        ],
      );

  Widget _kv(String label, String value) => Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
        child: Row(
          children: [
            Text(label, style: DarkroomText.secondary),
            const SizedBox(width: 12),
            Expanded(
              child: Text(
                value,
                textAlign: TextAlign.right,
                style: DarkroomText.readout.copyWith(fontSize: 12.5, fontWeight: FontWeight.w500),
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
      );
}

// ---------------------------------------------------------------------------
// Export JPEG Drawer
// ---------------------------------------------------------------------------

class ExportDrawerContent extends StatefulWidget {
  final LatentCore core;
  final Asset asset;
  final EditParams params;
  final PreviewMetadata? meta;

  const ExportDrawerContent({
    super.key,
    required this.core,
    required this.asset,
    required this.params,
    required this.meta,
  });

  @override
  State<ExportDrawerContent> createState() => _ExportDrawerContentState();
}

class _ExportDrawerContentState extends State<ExportDrawerContent> {
  OutputColorSpace _space = OutputColorSpace.srgb;
  double _quality = 0.92;
  bool _rendering = true;
  String? _error;
  String? _path;
  int _width = 0;
  int _height = 0;
  int _byteCount = 0;
  String? _saveStatus;

  @override
  void initState() {
    super.initState();
    _render();
  }

  Future<void> _render() async {
    setState(() {
      _rendering = true;
      _error = null;
      _saveStatus = null;
    });
    try {
      final m = widget.meta ?? widget.core.previewMetadata(widget.asset.assetId);
      final buf = await widget.core.renderAsync(
        assetId: widget.asset.assetId,
        params: widget.params,
        maxWidth: m.width,
        maxHeight: m.height,
        colorSpace: _space,
      );
      final dot = widget.asset.fileName.lastIndexOf('.');
      final stem = dot > 0 ? widget.asset.fileName.substring(0, dot) : widget.asset.fileName;
      final tag = _space == OutputColorSpace.displayP3 ? '_p3' : '';
      final fileName = '${stem}_latent_preview_${buf.width}x${buf.height}$tag.jpg';
      final note = widget.asset.isLocal
          ? 'Latent on-device export ${buf.width}x${buf.height} (${_space.label}); original ${m.sourceWidth}x${m.sourceHeight} untouched. Edits: ${widget.params.toJsonString()}'
          : 'Latent preview-resolution export ${buf.width}x${buf.height} (${_space.label}) from smart preview; original ${m.sourceWidth}x${m.sourceHeight} is on the Mac. Edits: ${widget.params.toJsonString()}';
      final encoded = await PlatformBridge.encodeJpeg(
        rgba: buf.rgba,
        width: buf.width,
        height: buf.height,
        colorSpace: _space.ffiValue,
        quality: _quality,
        fileName: fileName,
        note: note,
      );
      if (!mounted) return;
      setState(() {
        _path = encoded.path;
        _byteCount = encoded.byteCount;
        _width = buf.width;
        _height = buf.height;
        _rendering = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _error = e.toString();
        _rendering = false;
      });
    }
  }

  String _formatBytes(int b) {
    if (b >= 1024 * 1024) return '${(b / (1024 * 1024)).toStringAsFixed(2)} MB';
    return '${(b / 1024).round()} KB';
  }

  @override
  Widget build(BuildContext context) {
    final m = widget.meta;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Container(
          padding: const EdgeInsets.all(12),
          decoration: BoxDecoration(
            color: DarkroomColors.bgElevated,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: DarkroomColors.hairline, width: 1),
          ),
          child: Text(
            widget.asset.isLocal
                ? 'Exported from your on-device Latent working copy (${m != null ? '${m.width} × ${m.height}' : 'working resolution'}). Your original in Photos stays untouched.'
                : 'Preview resolution export. The original RAW (${m != null ? '${m.sourceWidth} × ${m.sourceHeight}' : 'full size'}) stays on your Mac; export full resolution there.',
            style: DarkroomText.secondary,
          ),
        ),
        const SizedBox(height: 16),
        Text('COLOR PROFILE', style: DarkroomText.microLabel),
        const SizedBox(height: 6),
        DarkroomSegmented<OutputColorSpace>(
          items: const [
            (OutputColorSpace.srgb, 'sRGB (ICC)'),
            (OutputColorSpace.displayP3, 'Display P3 (ICC)'),
          ],
          selected: _space,
          onSelected: (v) {
            if (v == _space) return;
            setState(() => _space = v);
            _render();
          },
        ),
        const SizedBox(height: 14),
        Text('JPEG QUALITY', style: DarkroomText.microLabel),
        const SizedBox(height: 6),
        DarkroomSegmented<double>(
          items: const [
            (0.82, 'Standard 82%'),
            (0.92, 'High 92%'),
            (0.98, 'Max 98%'),
          ],
          selected: _quality,
          onSelected: (v) {
            if (v == _quality) return;
            setState(() => _quality = v);
            _render();
          },
        ),
        const SizedBox(height: 16),
        Container(
          padding: const EdgeInsets.all(12),
          decoration: BoxDecoration(
            color: DarkroomColors.bgElevated,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: DarkroomColors.hairline, width: 1),
          ),
          child: _rendering
              ? const Text('Rendering JPEG…', style: DarkroomText.secondary)
              : _error != null
                  ? Text(_error!, style: DarkroomText.secondary.copyWith(color: DarkroomColors.danger))
                  : Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Row(
                          mainAxisAlignment: MainAxisAlignment.spaceBetween,
                          children: [
                            const Text('Output', style: DarkroomText.secondary),
                            Text('$_width × $_height · ${_formatBytes(_byteCount)}',
                                style: DarkroomText.readout),
                          ],
                        ),
                        const SizedBox(height: 6),
                        Text(
                          _path?.split('/').last ?? '',
                          style: DarkroomText.mono,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ],
                    ),
        ),
        const SizedBox(height: 16),
        Row(
          children: [
            Expanded(
              child: DarkroomButton(
                label: 'Share JPEG',
                icon: Icons.ios_share,
                primary: true,
                onTap: (!_rendering && _path != null)
                    ? () => PlatformBridge.shareFile(_path!)
                    : null,
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: DarkroomButton(
                label: 'Save to Photos',
                icon: Icons.photo_library_outlined,
                onTap: (!_rendering && _path != null)
                    ? () async {
                        try {
                          await PlatformBridge.saveToPhotos(_path!);
                          if (mounted) setState(() => _saveStatus = 'Saved to Photos.');
                        } catch (e) {
                          if (mounted) setState(() => _saveStatus = e.toString());
                        }
                      }
                    : null,
              ),
            ),
          ],
        ),
        if (_saveStatus != null) ...[
          const SizedBox(height: 10),
          Text(_saveStatus!, style: DarkroomText.secondary.copyWith(color: DarkroomColors.positive)),
        ],
      ],
    );
  }
}

// ---------------------------------------------------------------------------
// Mac Pairing & Sync Drawer
// ---------------------------------------------------------------------------

class MacDrawerContent extends StatefulWidget {
  final AppState app;
  const MacDrawerContent({super.key, required this.app});

  @override
  State<MacDrawerContent> createState() => _MacDrawerContentState();
}

class _MacDrawerContentState extends State<MacDrawerContent> {
  final TextEditingController _addrCtrl = TextEditingController();
  final FocusNode _addrFocus = FocusNode();
  String? _pairingCode;
  String? _pairingTarget;
  bool _connecting = false;
  String? _error;
  bool _confirmForget = false;

  @override
  void dispose() {
    _addrCtrl.dispose();
    _addrFocus.dispose();
    super.dispose();
  }

  Future<void> _pairAddress(String address, String label) async {
    final c = widget.app.core;
    if (c == null) return;
    setState(() {
      _connecting = true;
      _pairingTarget = label;
      _pairingCode = null;
      _error = null;
    });
    try {
      final session = await c.beginPairingAsync(address);
      if (!mounted) {
        c.cancelPairing(session);
        return;
      }
      if (session.code.isNotEmpty) {
        setState(() => _pairingCode = session.code);
      }
      await c.waitPairingAsync(session);
      if (!mounted) return;
      setState(() {
        _connecting = false;
        _pairingCode = null;
      });
      widget.app.onPaired();
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _connecting = false;
        _pairingCode = null;
        _error = e.toString();
      });
    }
  }

  Future<void> _pairBonjour(String macName) async {
    setState(() {
      _connecting = true;
      _pairingTarget = macName;
      _error = null;
    });
    try {
      final addr = await PlatformBridge.bonjourResolve(macName);
      await _pairAddress(addr, macName);
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _connecting = false;
        _error = e.toString();
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: widget.app,
      builder: (context, _) {
        final st = widget.app.status;
        final server = st?.server;

        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (server != null) _pairedSection(server) else _pairSection(),
            if (widget.app.conflicts.isNotEmpty) ...[
              const SizedBox(height: 18),
              _conflictsSection(),
            ],
            const SizedBox(height: 18),
            Text('THIS DEVICE', style: DarkroomText.microLabel),
            const SizedBox(height: 8),
            Container(
              decoration: BoxDecoration(
                color: DarkroomColors.bgElevated,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: DarkroomColors.hairline, width: 1),
              ),
              child: Column(
                children: [
                  _row('Name', st?.deviceName ?? '—'),
                  _div(),
                  _row('Key', st?.fingerprint ?? '—', mono: true),
                  _div(),
                  _row('Pending Outbox', '${widget.app.pendingEdits}'),
                  _div(),
                  _row('Display Gamut', widget.app.supportsP3 ? 'Display P3' : 'sRGB'),
                  _div(),
                  _row('Renderer', st?.renderer ?? '—'),
                  _div(),
                  _row('Core ABI', st != null ? 'v${st.abi} (FFI)' : '—'),
                ],
              ),
            ),
          ],
        );
      },
    );
  }

  Widget _pairedSection(ServerInfo s) {
    final discovered = widget.app.discoveredMacs.contains(s.serverName);
    final rep = widget.app.lastReport;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text('PAIRED MAC', style: DarkroomText.microLabel),
        const SizedBox(height: 8),
        Container(
          decoration: BoxDecoration(
            color: DarkroomColors.bgElevated,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: DarkroomColors.hairline, width: 1),
          ),
          child: Column(
            children: [
              _row('Mac', s.serverName),
              _div(),
              _row('Pinned Key', s.fingerprint, mono: true),
              _div(),
              _row('Address', s.address, mono: true),
              if (rep != null) ...[
                _div(),
                _row('Last Sync', '↑${rep.pushed}  ↓${rep.pulled}  previews ${rep.previewsCompleted}'),
              ],
            ],
          ),
        ),
        const SizedBox(height: 10),
        Row(
          children: [
            Expanded(
              child: DarkroomButton(
                label: widget.app.syncPhase == SyncPhase.syncing ? 'Syncing…' : 'Sync Now',
                icon: Icons.sync,
                primary: true,
                onTap: widget.app.syncPhase == SyncPhase.syncing ? null : () => widget.app.syncNow(),
              ),
            ),
            if (discovered) ...[
              const SizedBox(width: 8),
              DarkroomButton(
                label: 'Refresh IP',
                onTap: () async {
                  try {
                    final addr = await PlatformBridge.bonjourResolve(s.serverName);
                    widget.app.syncNow(overrideAddress: addr);
                  } catch (e) {
                    if (mounted) setState(() => _error = e.toString());
                  }
                },
              ),
            ],
          ],
        ),
        const SizedBox(height: 10),
        if (!_confirmForget)
          DarkroomButton(
            label: 'Forget This Mac',
            destructive: true,
            onTap: () => setState(() => _confirmForget = true),
          )
        else
          Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: DarkroomColors.danger.withValues(alpha: 0.1),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: DarkroomColors.danger.withValues(alpha: 0.5)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Text('Forget ${s.serverName}? Previews & unsent edits stay on this device.',
                    style: DarkroomText.secondary),
                const SizedBox(height: 8),
                Row(
                  children: [
                    Expanded(
                      child: DarkroomButton(
                        label: 'Cancel',
                        compact: true,
                        onTap: () => setState(() => _confirmForget = false),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: DarkroomButton(
                        label: 'Confirm Forget',
                        destructive: true,
                        compact: true,
                        onTap: () {
                          setState(() => _confirmForget = false);
                          widget.app.forgetMac();
                        },
                      ),
                    ),
                  ],
                ),
              ],
            ),
          ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(_error!, style: DarkroomText.secondary.copyWith(color: DarkroomColors.warning)),
        ],
        const SizedBox(height: 8),
        const Text(
          'End-to-end encrypted via Noise XX. Local network only; no account or cloud.',
          style: DarkroomText.readoutSmall,
        ),
      ],
    );
  }

  Widget _pairSection() {
    if (_pairingCode != null) {
      final code = _pairingCode!;
      final formatted = code.length == 6 ? '${code.substring(0, 3)} ${code.substring(3)}' : code;
      return Container(
        padding: const EdgeInsets.all(16),
        decoration: BoxDecoration(
          color: DarkroomColors.bgElevated,
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: DarkroomColors.accent, width: 1),
        ),
        child: Column(
          children: [
            Text('ENTER CODE ON ${_pairingTarget ?? 'MAC'}', style: DarkroomText.microLabel),
            const SizedBox(height: 12),
            Text(
              formatted,
              style: const TextStyle(
                fontSize: 38,
                fontWeight: FontWeight.w700,
                fontFamily: 'Menlo',
                letterSpacing: 4,
                color: DarkroomColors.accent,
              ),
            ),
            const SizedBox(height: 10),
            Text('latent-syncd approve $code', style: DarkroomText.mono),
            const SizedBox(height: 10),
            const Text('Waiting for approval on your Mac…', style: DarkroomText.secondary),
          ],
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text('MACS NEARBY', style: DarkroomText.microLabel),
        const SizedBox(height: 8),
        if (widget.app.discoveredMacs.isEmpty)
          Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: DarkroomColors.bgElevated,
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: DarkroomColors.hairline),
            ),
            child: const Text(
              'Searching local network for `latent-syncd serve`…',
              style: DarkroomText.secondary,
            ),
          )
        else
          for (final mac in widget.app.discoveredMacs) ...[
            DarkroomButton(
              label: mac,
              icon: Icons.desktop_mac,
              onTap: _connecting ? null : () => _pairBonjour(mac),
            ),
            const SizedBox(height: 8),
          ],
        const SizedBox(height: 14),
        Text('MANUAL ADDRESS', style: DarkroomText.microLabel),
        const SizedBox(height: 8),
        Row(
          children: [
            Expanded(
              child: Container(
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
                decoration: BoxDecoration(
                  color: DarkroomColors.bgCanvas,
                  borderRadius: BorderRadius.circular(7),
                  border: Border.all(color: DarkroomColors.hairlineStrong),
                ),
                child: EditableText(
                  controller: _addrCtrl,
                  focusNode: _addrFocus,
                  style: DarkroomText.mono.copyWith(color: DarkroomColors.textPrimary),
                  cursorColor: DarkroomColors.accent,
                  backgroundCursorColor: DarkroomColors.bgControl,
                  keyboardType: TextInputType.url,
                ),
              ),
            ),
            const SizedBox(width: 8),
            DarkroomButton(
              label: _connecting ? '…' : 'Pair',
              primary: true,
              onTap: _connecting
                  ? null
                  : () {
                      final t = _addrCtrl.text.trim();
                      if (t.isNotEmpty) _pairAddress(t, t);
                    },
            ),
          ],
        ),
        if (_error != null) ...[
          const SizedBox(height: 8),
          Text(_error!, style: DarkroomText.secondary.copyWith(color: DarkroomColors.warning)),
        ],
      ],
    );
  }

  Widget _conflictsSection() => Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text('CONFLICTS (${widget.app.conflicts.length})',
              style: DarkroomText.microLabel.copyWith(color: DarkroomColors.warning)),
          const SizedBox(height: 8),
          for (final c in widget.app.conflicts) ...[
            Container(
              margin: const EdgeInsets.only(bottom: 8),
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: DarkroomColors.warning.withValues(alpha: 0.1),
                borderRadius: BorderRadius.circular(8),
                border: Border.all(color: DarkroomColors.warning.withValues(alpha: 0.5)),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    '${widget.app.assetById(c.assetId)?.fileName ?? c.assetId} · ${c.displayField}',
                    style: DarkroomText.body.copyWith(fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 4),
                  Text(
                    'Mac ${c.formatValue(c.macValue)}   ·   Device ${c.formatValue(c.deviceValue)}',
                    style: DarkroomText.readoutSmall,
                  ),
                  const SizedBox(height: 8),
                  Row(
                    children: [
                      DarkroomButton(
                        label: 'Keep Mac',
                        compact: true,
                        onTap: () => widget.app.resolveConflict(c, keepDevice: false),
                      ),
                      const SizedBox(width: 8),
                      DarkroomButton(
                        label: 'Keep Device',
                        compact: true,
                        primary: true,
                        onTap: () => widget.app.resolveConflict(c, keepDevice: true),
                      ),
                    ],
                  ),
                ],
              ),
            ),
          ],
        ],
      );

  Widget _row(String k, String v, {bool mono = false}) => Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
        child: Row(
          children: [
            Text(k, style: DarkroomText.secondary),
            const SizedBox(width: 12),
            Expanded(
              child: Text(
                v,
                textAlign: TextAlign.right,
                style: mono ? DarkroomText.mono : DarkroomText.readout.copyWith(fontSize: 12.5, fontWeight: FontWeight.w500),
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
      );

  Widget _div() => Container(height: 1, color: DarkroomColors.hairline);
}
