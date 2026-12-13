import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/widgets.dart';

import '../../core/app_state.dart';
import '../../core/models.dart';
import '../theme.dart';
import '../widgets/darkroom_chrome.dart';
import 'drawers.dart';
import 'editor_screen.dart';

enum LibraryTab { synced, onDevice }

enum LibrarySort {
  captureNewest('Capture Date (Newest)'),
  captureOldest('Capture Date (Oldest)'),
  fileName('File Name'),
  camera('Camera'),
  ratingDesc('Rating (Highest)'),
  colorLabel('Color Label');

  final String label;
  const LibrarySort(this.label);
}

enum LibraryPickFilter {
  all('All'),
  hideRejected('Hide Rejected'),
  pickedOnly('Picked'),
  rejectedOnly('Rejected');

  final String label;
  const LibraryPickFilter(this.label);
}

class LibraryScreen extends StatefulWidget {
  final AppState app;
  const LibraryScreen({super.key, required this.app});

  @override
  State<LibraryScreen> createState() => _LibraryScreenState();
}

class _LibraryScreenState extends State<LibraryScreen> {
  LibraryTab _tab = LibraryTab.synced;
  final TextEditingController _searchCtrl = TextEditingController();
  final FocusNode _searchFocus = FocusNode();
  bool _showSearch = false;
  LibrarySort _sort = LibrarySort.captureNewest;
  int _minRating = 0;
  int? _colorFilter;
  LibraryPickFilter _pickFilter = LibraryPickFilter.all;
  bool _editedOnly = false;
  bool _handledLaunchArgs = false;

  @override
  void initState() {
    super.initState();
    _searchCtrl.addListener(() => setState(() {}));
    widget.app.addListener(_checkLaunchArgs);
    _checkLaunchArgs();
  }

  @override
  void dispose() {
    widget.app.removeListener(_checkLaunchArgs);
    _searchCtrl.dispose();
    _searchFocus.dispose();
    super.dispose();
  }

  void _checkLaunchArgs() {
    if (_handledLaunchArgs || !widget.app.initialized) return;
    final args = widget.app.launchArgs;
    if (args.contains('-LatentTabLocal')) {
      _handledLaunchArgs = true;
      setState(() => _tab = LibraryTab.onDevice);
    }
    if (args.contains('-LatentShowFilters')) {
      _handledLaunchArgs = true;
      WidgetsBinding.instance.addPostFrameCallback((_) => _openFilterDrawer());
    } else if (args.contains('-LatentShowMac')) {
      _handledLaunchArgs = true;
      WidgetsBinding.instance.addPostFrameCallback((_) => _openMacDrawer());
    } else if (args.contains('-LatentOpenFirst')) {
      final ready = widget.app.assets.where((a) => a.isReady).toList();
      if (ready.isNotEmpty) {
        _handledLaunchArgs = true;
        final initialTool = _argValue(args, '-LatentTool');
        final initialSplit = args.contains('-LatentSplit');
        final initialInfo = args.contains('-LatentShowInfo');
        final initialExport = args.contains('-LatentShowExport');
        WidgetsBinding.instance.addPostFrameCallback((_) {
          _openEditor(
            ready.first,
            initialTool: initialTool,
            initialSplit: initialSplit,
            initialInfo: initialInfo,
            initialExport: initialExport,
          );
        });
      }
    }
  }

  String? _argValue(List<String> args, String flag) {
    final i = args.indexOf(flag);
    if (i >= 0 && i + 1 < args.length) return args[i + 1];
    return null;
  }

  bool get _hasActiveFilters =>
      _minRating > 0 ||
      _colorFilter != null ||
      _pickFilter != LibraryPickFilter.all ||
      _editedOnly ||
      _searchCtrl.text.trim().isNotEmpty;

  void _clearFilters() {
    setState(() {
      _minRating = 0;
      _colorFilter = null;
      _pickFilter = LibraryPickFilter.all;
      _editedOnly = false;
      _searchCtrl.clear();
    });
  }

  List<Asset> get _tabAssets =>
      _tab == LibraryTab.synced ? widget.app.syncedAssets : widget.app.localAssets;

  List<Asset> _displayedAssets() {
    final q = _searchCtrl.text.trim().toLowerCase();
    final list = _tabAssets.where((a) {
      if (_minRating > 0 && a.rating < _minRating) return false;
      if (_colorFilter != null && a.colorLabel != _colorFilter) return false;
      switch (_pickFilter) {
        case LibraryPickFilter.all:
          break;
        case LibraryPickFilter.hideRejected:
          if (a.pickFlag == -1) return false;
          break;
        case LibraryPickFilter.pickedOnly:
          if (a.pickFlag != 1) return false;
          break;
        case LibraryPickFilter.rejectedOnly:
          if (a.pickFlag != -1) return false;
          break;
      }
      if (_editedOnly && a.editParams.isNeutral) return false;
      if (q.isNotEmpty) {
        final hit = a.fileName.toLowerCase().contains(q) ||
            a.camera.toLowerCase().contains(q) ||
            a.keywords.any((k) => k.toLowerCase().contains(q));
        if (!hit) return false;
      }
      return true;
    }).toList();

    list.sort((a, b) {
      switch (_sort) {
        case LibrarySort.captureNewest:
          final cmp = (b.captureTimeUnix ?? -1).compareTo(a.captureTimeUnix ?? -1);
          return cmp != 0 ? cmp : a.fileName.compareTo(b.fileName);
        case LibrarySort.captureOldest:
          final cmp = (a.captureTimeUnix ?? 1 << 62).compareTo(b.captureTimeUnix ?? 1 << 62);
          return cmp != 0 ? cmp : a.fileName.compareTo(b.fileName);
        case LibrarySort.fileName:
          return a.fileName.toLowerCase().compareTo(b.fileName.toLowerCase());
        case LibrarySort.camera:
          final cmp = a.camera.compareTo(b.camera);
          return cmp != 0 ? cmp : a.fileName.compareTo(b.fileName);
        case LibrarySort.ratingDesc:
          final cmp = b.rating.compareTo(a.rating);
          return cmp != 0 ? cmp : a.fileName.compareTo(b.fileName);
        case LibrarySort.colorLabel:
          final cmp = b.colorLabel.compareTo(a.colorLabel);
          return cmp != 0 ? cmp : a.fileName.compareTo(b.fileName);
      }
    });
    return list;
  }

  void _openEditor(
    Asset a, {
    String? initialTool,
    bool initialSplit = false,
    bool initialInfo = false,
    bool initialExport = false,
  }) {
    Navigator.of(context).push(
      PageRouteBuilder<void>(
        transitionDuration: const Duration(milliseconds: 180),
        reverseTransitionDuration: const Duration(milliseconds: 160),
        pageBuilder: (_, _, _) => EditorScreen(
          app: widget.app,
          assetId: a.assetId,
          initialTool: initialTool,
          initialSplit: initialSplit,
          initialInfo: initialInfo,
          initialExport: initialExport,
        ),
        transitionsBuilder: (_, anim, _, child) => FadeTransition(opacity: anim, child: child),
      ),
    );
  }

  void _openMacDrawer() {
    showDarkroomDrawer(
      context: context,
      title: 'Mac & Sync',
      builder: (_) => MacDrawerContent(app: widget.app),
    );
  }

  void _openFilterDrawer() {
    showDarkroomDrawer(
      context: context,
      title: 'Filter & Sort',
      builder: (_) => StatefulBuilder(
        builder: (ctx, setDrawer) => Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text('MINIMUM RATING', style: DarkroomText.microLabel),
            const SizedBox(height: 8),
            DarkroomSegmented<int>(
              items: const [
                (0, 'Any'),
                (1, '1★'),
                (2, '2★'),
                (3, '3★'),
                (4, '4★'),
                (5, '5★'),
              ],
              selected: _minRating,
              onSelected: (v) {
                setState(() => _minRating = v);
                setDrawer(() {});
              },
            ),
            const SizedBox(height: 16),
            Text('PICK STATUS', style: DarkroomText.microLabel),
            const SizedBox(height: 8),
            DarkroomSegmented<LibraryPickFilter>(
              items: [for (final f in LibraryPickFilter.values) (f, f.label)],
              selected: _pickFilter,
              onSelected: (v) {
                setState(() => _pickFilter = v);
                setDrawer(() {});
              },
            ),
            const SizedBox(height: 16),
            Text('COLOR LABEL', style: DarkroomText.microLabel),
            const SizedBox(height: 8),
            Row(
              children: [
                GestureDetector(
                  onTap: () {
                    setState(() => _colorFilter = null);
                    setDrawer(() {});
                  },
                  child: Container(
                    padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
                    decoration: BoxDecoration(
                      color: _colorFilter == null ? DarkroomColors.accentDim : DarkroomColors.bgElevated,
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(
                        color: _colorFilter == null ? DarkroomColors.accent : DarkroomColors.hairline,
                      ),
                    ),
                    child: Text(
                      'All',
                      style: DarkroomText.readoutSmall.copyWith(
                        color: _colorFilter == null ? DarkroomColors.accent : DarkroomColors.textPrimary,
                      ),
                    ),
                  ),
                ),
                const SizedBox(width: 10),
                for (final cl in ColorLabel.values.where((c) => c != ColorLabel.none)) ...[
                  GestureDetector(
                    onTap: () {
                      setState(() => _colorFilter = _colorFilter == cl.code ? null : cl.code);
                      setDrawer(() {});
                    },
                    child: Container(
                      width: 26,
                      height: 26,
                      margin: const EdgeInsets.only(right: 10),
                      decoration: BoxDecoration(
                        color: cl.color,
                        shape: BoxShape.circle,
                        border: _colorFilter == cl.code
                            ? Border.all(color: DarkroomColors.textPrimary, width: 2.5)
                            : Border.all(color: DarkroomColors.hairlineStrong, width: 1),
                      ),
                    ),
                  ),
                ],
              ],
            ),
            const SizedBox(height: 16),
            Text('SORT ORDER', style: DarkroomText.microLabel),
            const SizedBox(height: 8),
            Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [
                for (final s in LibrarySort.values)
                  GestureDetector(
                    onTap: () {
                      setState(() => _sort = s);
                      setDrawer(() {});
                    },
                    child: Container(
                      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
                      decoration: BoxDecoration(
                        color: _sort == s ? DarkroomColors.accentDim : DarkroomColors.bgElevated,
                        borderRadius: BorderRadius.circular(6),
                        border: Border.all(
                          color: _sort == s ? DarkroomColors.accent : DarkroomColors.hairline,
                        ),
                      ),
                      child: Text(
                        s.label,
                        style: DarkroomText.readoutSmall.copyWith(
                          color: _sort == s ? DarkroomColors.accent : DarkroomColors.textPrimary,
                        ),
                      ),
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 16),
            GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () {
                setState(() => _editedOnly = !_editedOnly);
                setDrawer(() {});
              },
              child: Container(
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
                decoration: BoxDecoration(
                  color: DarkroomColors.bgElevated,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(
                    color: _editedOnly ? DarkroomColors.accent : DarkroomColors.hairline,
                  ),
                ),
                child: Row(
                  children: [
                    const Text('Edited photos only', style: DarkroomText.body),
                    const Spacer(),
                    Icon(
                      _editedOnly ? Icons.check_box : Icons.check_box_outline_blank,
                      size: 18,
                      color: _editedOnly ? DarkroomColors.accent : DarkroomColors.textMuted,
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 16),
            DarkroomButton(
              label: 'Clear All Filters',
              destructive: true,
              onTap: _hasActiveFilters
                  ? () {
                      _clearFilters();
                      Navigator.of(ctx).pop();
                    }
                  : null,
            ),
          ],
        ),
      ),
    );
  }

  void _openQuickCull(Asset asset) {
    showDarkroomDrawer(
      context: context,
      title: asset.fileName,
      builder: (_) => AnimatedBuilder(
        animation: widget.app,
        builder: (ctx, _) {
          final live = widget.app.assetById(asset.assetId) ?? asset;
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Text('RATING', style: DarkroomText.microLabel),
              const SizedBox(height: 10),
              Row(
                mainAxisAlignment: MainAxisAlignment.spaceBetween,
                children: [
                  for (var star = 1; star <= 5; star++)
                    GestureDetector(
                      onTap: () => widget.app.setCulling(
                        live.assetId,
                        rating: live.rating == star ? 0 : star,
                      ),
                      child: Container(
                        width: 48,
                        height: 40,
                        decoration: BoxDecoration(
                          color: star <= live.rating ? DarkroomColors.accentDim : DarkroomColors.bgElevated,
                          borderRadius: BorderRadius.circular(7),
                          border: Border.all(
                            color: star <= live.rating ? DarkroomColors.accent : DarkroomColors.hairline,
                          ),
                        ),
                        alignment: Alignment.center,
                        child: Icon(
                          star <= live.rating ? Icons.star : Icons.star_border,
                          size: 20,
                          color: star <= live.rating ? DarkroomColors.accent : DarkroomColors.textMuted,
                        ),
                      ),
                    ),
                ],
              ),
              const SizedBox(height: 16),
              Text('FLAG', style: DarkroomText.microLabel),
              const SizedBox(height: 8),
              DarkroomSegmented<int>(
                items: const [(-1, 'Reject'), (0, 'Unflagged'), (1, 'Pick')],
                selected: live.pickFlag,
                onSelected: (v) => widget.app.setCulling(live.assetId, pickFlag: v),
              ),
              const SizedBox(height: 16),
              Text('COLOR LABEL', style: DarkroomText.microLabel),
              const SizedBox(height: 10),
              Row(
                mainAxisAlignment: MainAxisAlignment.spaceBetween,
                children: [
                  for (final cl in ColorLabel.values)
                    GestureDetector(
                      onTap: () => widget.app.setCulling(live.assetId, colorLabel: cl.code),
                      child: Container(
                        width: 36,
                        height: 36,
                        decoration: BoxDecoration(
                          color: cl == ColorLabel.none ? DarkroomColors.bgElevated : cl.color,
                          shape: BoxShape.circle,
                          border: Border.all(
                            color: live.colorLabel == cl.code
                                ? DarkroomColors.textPrimary
                                : DarkroomColors.hairlineStrong,
                            width: live.colorLabel == cl.code ? 2.5 : 1,
                          ),
                        ),
                        alignment: Alignment.center,
                        child: cl == ColorLabel.none
                            ? const Icon(Icons.block, size: 16, color: DarkroomColors.textSecondary)
                            : null,
                      ),
                    ),
                ],
              ),
              if (live.isLocal) ...[
                const SizedBox(height: 18),
                Container(height: 1, color: DarkroomColors.hairline),
                const SizedBox(height: 14),
                DarkroomButton(
                  label: 'Remove from Latent',
                  icon: Icons.delete_outline,
                  destructive: true,
                  onTap: () {
                    Navigator.of(ctx).pop();
                    widget.app.deleteLocalAsset(live.assetId);
                  },
                ),
                const SizedBox(height: 6),
                const Text(
                  'Removes Latent’s working copy and edits. Your original in Photos stays untouched.',
                  style: DarkroomText.readoutSmall,
                ),
              ],
            ],
          );
        },
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: widget.app,
      builder: (context, _) {
        final displayed = _displayedAssets();
        final total = _tabAssets.length;

        return Container(
          color: DarkroomColors.bgCanvas,
          child: SafeArea(
            bottom: false,
            child: Column(
              children: [
                _header(displayed.length, total),
                _tabStrip(),
                if (_showSearch) _searchBar(),
                if (_hasActiveFilters) _activeFilterStrip(displayed.length, total),
                if (_tab == LibraryTab.onDevice && widget.app.importError != null) _importErrorBanner(),
                Expanded(child: _body(displayed, total)),
                if (_tab == LibraryTab.synced) _syncBar() else _localBar(),
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _header(int shown, int total) {
    final hasAlert = widget.app.conflicts.isNotEmpty || widget.app.syncPhase == SyncPhase.failed;
    return Container(
      height: 52,
      padding: const EdgeInsets.symmetric(horizontal: 14),
      decoration: const BoxDecoration(
        color: DarkroomColors.bgSurface,
        border: Border(bottom: BorderSide(color: DarkroomColors.hairline, width: 1)),
      ),
      child: Row(
        children: [
          const Text(
            'LATENT',
            style: TextStyle(
              fontSize: 15,
              fontWeight: FontWeight.w700,
              letterSpacing: 2.2,
              color: DarkroomColors.textPrimary,
            ),
          ),
          if (total > 0) ...[
            const SizedBox(width: 8),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
              decoration: BoxDecoration(
                color: DarkroomColors.bgElevated,
                borderRadius: BorderRadius.circular(4),
                border: Border.all(color: DarkroomColors.hairline),
              ),
              child: Text(
                shown == total ? '$total' : '$shown/$total',
                style: DarkroomText.readoutSmall,
              ),
            ),
          ],
          const Spacer(),
          if (_tab == LibraryTab.onDevice) ...[
            DarkroomIconButton(
              icon: Icons.add_photo_alternate_outlined,
              active: widget.app.importingLocal,
              enabled: !widget.app.importingLocal,
              tooltip: 'Import from Photos',
              onTap: () => widget.app.importFromDevicePhotos(),
            ),
            const SizedBox(width: 6),
          ],
          if (total > 0) ...[
            DarkroomIconButton(
              icon: Icons.search,
              active: _showSearch || _searchCtrl.text.isNotEmpty,
              tooltip: 'Search',
              onTap: () {
                setState(() => _showSearch = !_showSearch);
                if (_showSearch) {
                  _searchFocus.requestFocus();
                } else {
                  _searchFocus.unfocus();
                }
              },
            ),
            const SizedBox(width: 6),
            DarkroomIconButton(
              icon: Icons.tune,
              active: _hasActiveFilters,
              tooltip: 'Filter & Sort',
              onTap: _openFilterDrawer,
            ),
            const SizedBox(width: 6),
          ],
          Stack(
            clipBehavior: Clip.none,
            children: [
              DarkroomIconButton(
                icon: Icons.desktop_mac_outlined,
                active: hasAlert,
                tooltip: 'Mac & Sync',
                onTap: _openMacDrawer,
              ),
              if (hasAlert)
                Positioned(
                  right: -2,
                  top: -2,
                  child: Container(
                    width: 8,
                    height: 8,
                    decoration: const BoxDecoration(
                      color: DarkroomColors.warning,
                      shape: BoxShape.circle,
                    ),
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _tabStrip() {
    final syncedCount = widget.app.syncedAssets.length;
    final localCount = widget.app.localAssets.length;
    return Container(
      height: 40,
      decoration: const BoxDecoration(
        color: DarkroomColors.bgSurface,
        border: Border(bottom: BorderSide(color: DarkroomColors.hairline, width: 1)),
      ),
      child: Row(
        children: [
          _tabItem(
            label: 'SYNCED',
            count: syncedCount,
            selected: _tab == LibraryTab.synced,
            onTap: () => setState(() => _tab = LibraryTab.synced),
          ),
          _tabItem(
            label: 'ON THIS DEVICE',
            count: localCount,
            selected: _tab == LibraryTab.onDevice,
            onTap: () => setState(() => _tab = LibraryTab.onDevice),
          ),
        ],
      ),
    );
  }

  Widget _tabItem({
    required String label,
    required int count,
    required bool selected,
    required VoidCallback onTap,
  }) =>
      Expanded(
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: onTap,
          child: Stack(
            alignment: Alignment.center,
            children: [
              Row(
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  Text(
                    label,
                    style: DarkroomText.microLabel.copyWith(
                      fontSize: 10.5,
                      color: selected ? DarkroomColors.textPrimary : DarkroomColors.textMuted,
                    ),
                  ),
                  const SizedBox(width: 6),
                  Text(
                    '$count',
                    style: DarkroomText.readoutSmall.copyWith(
                      fontSize: 10.5,
                      color: selected ? DarkroomColors.accent : DarkroomColors.textMuted,
                    ),
                  ),
                ],
              ),
              Positioned(
                left: 18,
                right: 18,
                bottom: 0,
                child: Container(
                  height: 2,
                  color: selected ? DarkroomColors.accent : const Color(0x00000000),
                ),
              ),
            ],
          ),
        ),
      );

  Widget _importErrorBanner() => Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
        color: DarkroomColors.danger.withValues(alpha: 0.14),
        child: Text(
          widget.app.importError ?? '',
          style: DarkroomText.readoutSmall.copyWith(color: DarkroomColors.danger),
        ),
      );

  Widget _searchBar() => Container(
        padding: const EdgeInsets.fromLTRB(14, 8, 14, 8),
        decoration: const BoxDecoration(
          color: DarkroomColors.bgSurface,
          border: Border(bottom: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          decoration: BoxDecoration(
            color: DarkroomColors.bgCanvas,
            borderRadius: BorderRadius.circular(7),
            border: Border.all(color: DarkroomColors.hairlineStrong),
          ),
          child: Row(
            children: [
              const Icon(Icons.search, size: 15, color: DarkroomColors.textMuted),
              const SizedBox(width: 8),
              Expanded(
                child: Stack(
                  alignment: Alignment.centerLeft,
                  children: [
                    if (_searchCtrl.text.isEmpty)
                      Text('Filename, camera, keyword…',
                          style: DarkroomText.secondary.copyWith(color: DarkroomColors.textMuted)),
                    EditableText(
                      controller: _searchCtrl,
                      focusNode: _searchFocus,
                      style: DarkroomText.body,
                      cursorColor: DarkroomColors.accent,
                      backgroundCursorColor: DarkroomColors.bgControl,
                    ),
                  ],
                ),
              ),
              if (_searchCtrl.text.isNotEmpty)
                GestureDetector(
                  onTap: () => _searchCtrl.clear(),
                  child: const Icon(Icons.close, size: 15, color: DarkroomColors.textSecondary),
                ),
            ],
          ),
        ),
      );

  Widget _activeFilterStrip(int shown, int total) => Container(
        height: 34,
        padding: const EdgeInsets.symmetric(horizontal: 14),
        decoration: const BoxDecoration(
          color: DarkroomColors.bgElevated,
          border: Border(bottom: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: Row(
          children: [
            Text('$shown of $total', style: DarkroomText.readoutSmall),
            const SizedBox(width: 8),
            if (_minRating > 0) _pill('≥$_minRating★', accent: true),
            if (_pickFilter != LibraryPickFilter.all) _pill(_pickFilter.label),
            if (_colorFilter != null) _pill(ColorLabel.fromCode(_colorFilter!).label),
            if (_editedOnly) _pill('Edited'),
            const Spacer(),
            GestureDetector(
              onTap: _clearFilters,
              child: Text('CLEAR', style: DarkroomText.microLabel.copyWith(color: DarkroomColors.accent)),
            ),
          ],
        ),
      );

  Widget _pill(String text, {bool accent = false}) => Container(
        margin: const EdgeInsets.only(right: 6),
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
        decoration: BoxDecoration(
          color: accent ? DarkroomColors.accentDim : DarkroomColors.bgControl,
          borderRadius: BorderRadius.circular(4),
        ),
        child: Text(
          text,
          style: DarkroomText.readoutSmall.copyWith(
            fontSize: 10.5,
            color: accent ? DarkroomColors.accent : DarkroomColors.textPrimary,
          ),
        ),
      );

  Widget _body(List<Asset> displayed, int total) {
    if (!widget.app.initialized) {
      return const Center(child: Text('INITIALIZING CORE…', style: DarkroomText.microLabel));
    }
    if (widget.app.startupError != null) {
      return _emptyState('CANNOT START', widget.app.startupError!);
    }
    if (_tab == LibraryTab.onDevice) {
      if (total == 0) {
        return _emptyState(
          'NO DEVICE PHOTOS YET',
          'Import photos from your phone’s library to edit them directly in Latent with full ACES color tools—no computer or pairing needed. Your originals stay untouched.',
          actionLabel: widget.app.importingLocal ? 'Importing…' : 'Import from Photos',
          onAction: widget.app.importingLocal ? null : () => widget.app.importFromDevicePhotos(),
        );
      }
      if (displayed.isEmpty) {
        return _emptyState(
          'NO MATCHING PHOTOS',
          'None of your $total device photos match the current filters.',
          actionLabel: 'Clear Filters',
          onAction: _clearFilters,
        );
      }
    } else {
      if (!widget.app.isPaired && total == 0) {
        return _emptyState(
          'NO MAC PAIRED',
          'Pair with Latent on your Mac over your local network to browse and edit shared smart previews, or switch to On This Device to edit photos from your phone.',
          actionLabel: 'Pair with Mac',
          onAction: _openMacDrawer,
        );
      }
      if (total == 0) {
        return _emptyState(
          'NOTHING SHARED YET',
          'Run `latent-syncd share <photo>` on your Mac to send smart previews here.',
        );
      }
      if (displayed.isEmpty) {
        return _emptyState(
          'NO MATCHING PHOTOS',
          'None of your $total shared photos match the current filters.',
          actionLabel: 'Clear Filters',
          onAction: _clearFilters,
        );
      }
    }

    return GridView.builder(
      padding: const EdgeInsets.all(2),
      gridDelegate: const SliverGridDelegateWithFixedCrossAxisCount(
        crossAxisCount: 3,
        mainAxisSpacing: 2,
        crossAxisSpacing: 2,
      ),
      itemCount: displayed.length,
      itemBuilder: (context, idx) {
        final a = displayed[idx];
        return _PhotoTile(
          key: ValueKey(a.assetId),
          app: widget.app,
          asset: a,
          onTap: a.isReady ? () => _openEditor(a) : null,
          onLongPress: () => _openQuickCull(a),
        );
      },
    );
  }

  Widget _emptyState(String title, String body, {String? actionLabel, VoidCallback? onAction}) =>
      Center(
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 32),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(title, style: DarkroomText.microLabel.copyWith(fontSize: 12, color: DarkroomColors.textPrimary)),
              const SizedBox(height: 10),
              Text(body, textAlign: TextAlign.center, style: DarkroomText.secondary),
              if (actionLabel != null && onAction != null) ...[
                const SizedBox(height: 18),
                DarkroomButton(label: actionLabel, primary: true, onTap: onAction),
              ],
            ],
          ),
        ),
      );

  Widget _localBar() {
    final n = widget.app.localAssets.length;
    final busy = widget.app.importingLocal;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: busy ? null : () => widget.app.importFromDevicePhotos(),
      child: Container(
        decoration: const BoxDecoration(
          color: DarkroomColors.bgSurface,
          border: Border(top: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: SafeArea(
          top: false,
          child: SizedBox(
            height: 36,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              child: Row(
                children: [
                  Container(
                    width: 7,
                    height: 7,
                    decoration: BoxDecoration(
                      color: busy ? DarkroomColors.accent : DarkroomColors.positive,
                      shape: BoxShape.circle,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      busy
                          ? 'Importing into ACEScg working space…'
                          : (n == 0
                              ? 'On this device · tap to import from Photos'
                              : '$n ${n == 1 ? 'photo' : 'photos'} on this device · edited locally'),
                      style: DarkroomText.readoutSmall,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  const SizedBox(width: 8),
                  Text(
                    busy ? 'WORKING' : '+ IMPORT',
                    style: DarkroomText.microLabel.copyWith(
                      fontSize: 10,
                      color: DarkroomColors.accent,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _syncBar() {
    final mac = widget.app.status?.server?.serverName ?? 'Mac';
    Color dot;
    String label;
    switch (widget.app.syncPhase) {
      case SyncPhase.notPaired:
        dot = DarkroomColors.textMuted;
        label = 'Not paired';
        break;
      case SyncPhase.syncing:
        dot = DarkroomColors.accent;
        label = 'Syncing with $mac…';
        break;
      case SyncPhase.idle:
        dot = DarkroomColors.positive;
        final t = widget.app.lastSyncedAt;
        if (t == null) {
          label = 'Paired with $mac';
        } else {
          final hh = t.hour.toString().padLeft(2, '0');
          final mm = t.minute.toString().padLeft(2, '0');
          label = 'Synced · $mac · $hh:$mm';
        }
        break;
      case SyncPhase.offline:
        dot = DarkroomColors.textMuted;
        label = '$mac offline · edits queued locally';
        break;
      case SyncPhase.failed:
        dot = DarkroomColors.warning;
        label = widget.app.syncErrorKind == 'revoked'
            ? 'Access revoked on Mac — pair again'
            : (widget.app.syncErrorMessage ?? 'Sync error');
        break;
    }

    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: widget.app.isPaired ? () => widget.app.syncNow() : _openMacDrawer,
      child: Container(
        decoration: const BoxDecoration(
          color: DarkroomColors.bgSurface,
          border: Border(top: BorderSide(color: DarkroomColors.hairline, width: 1)),
        ),
        child: SafeArea(
          top: false,
          child: SizedBox(
            height: 36,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              child: Row(
                children: [
                  Container(
                    width: 7,
                    height: 7,
                    decoration: BoxDecoration(color: dot, shape: BoxShape.circle),
                  ),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      label,
                      style: DarkroomText.readoutSmall,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                  if (widget.app.pendingEdits > 0) ...[
                    const SizedBox(width: 8),
                    Text(
                      '${widget.app.pendingEdits} queued',
                      style: DarkroomText.readoutSmall.copyWith(color: DarkroomColors.accent),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _PhotoTile extends StatelessWidget {
  final AppState app;
  final Asset asset;
  final VoidCallback? onTap;
  final VoidCallback onLongPress;

  const _PhotoTile({
    super.key,
    required this.app,
    required this.asset,
    required this.onTap,
    required this.onLongPress,
  });

  @override
  Widget build(BuildContext context) {
    final a = asset;
    final img = a.isReady ? app.cachedThumbnail(a) : null;
    if (a.isReady && img == null) {
      app.loadThumbnail(a);
    }
    return GestureDetector(
      onTap: onTap,
      onLongPress: onLongPress,
      child: Container(
        color: DarkroomColors.bgElevated,
        child: Stack(
          fit: StackFit.expand,
          children: [
            if (img != null)
              ClipRect(
                child: Opacity(
                  opacity: a.pickFlag == -1 ? 0.42 : 1.0,
                  child: RawImage(
                    image: img,
                    fit: BoxFit.cover,
                    width: double.infinity,
                    height: double.infinity,
                  ),
                ),
              )
            else if (!a.isReady)
              Center(
                child: Text(
                  a.previewState == 'partial' ? 'SYNC…' : 'WAIT',
                  style: DarkroomText.microLabel.copyWith(fontSize: 9.5),
                ),
              ),
            // Top-left: color label + pick/reject flag.
            if (a.colorLabel != 0 || a.pickFlag != 0)
              Positioned(
                left: 5,
                top: 5,
                child: Row(
                  children: [
                    if (a.colorLabel != 0)
                      Container(
                        width: 8,
                        height: 8,
                        margin: const EdgeInsets.only(right: 4),
                        decoration: BoxDecoration(
                          color: a.colorLabelEnum.color,
                          shape: BoxShape.circle,
                          border: Border.all(color: const Color(0xAA000000), width: 1),
                        ),
                      ),
                    if (a.pickFlag == 1)
                      const Icon(Icons.check_circle, size: 12, color: DarkroomColors.positive)
                    else if (a.pickFlag == -1)
                      const Icon(Icons.cancel, size: 12, color: DarkroomColors.danger),
                  ],
                ),
              ),
            // Bottom-left: edited / pending / conflict markers.
            if (!a.editParams.isNeutral || a.pendingOps > 0 || a.openConflicts > 0)
              Positioned(
                left: 5,
                bottom: 5,
                child: Container(
                  padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
                  decoration: BoxDecoration(
                    color: const Color(0xAA08090B),
                    borderRadius: BorderRadius.circular(3),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      if (!a.editParams.isNeutral)
                        const Icon(Icons.tune, size: 10, color: DarkroomColors.textPrimary),
                      if (a.pendingOps > 0) ...[
                        const SizedBox(width: 3),
                        const Icon(Icons.arrow_upward, size: 10, color: DarkroomColors.accent),
                      ],
                      if (a.openConflicts > 0) ...[
                        const SizedBox(width: 3),
                        const Icon(Icons.warning_amber, size: 10, color: DarkroomColors.warning),
                      ],
                    ],
                  ),
                ),
              ),
            // Bottom-right: star rating.
            if (a.rating > 0)
              Positioned(
                right: 4,
                bottom: 4,
                child: Container(
                  padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 1),
                  decoration: BoxDecoration(
                    color: const Color(0xB808090B),
                    borderRadius: BorderRadius.circular(3),
                  ),
                  child: Text(
                    '★' * a.rating,
                    style: const TextStyle(
                      fontSize: 8.5,
                      color: DarkroomColors.accent,
                      fontWeight: FontWeight.w700,
                      height: 1.2,
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}
