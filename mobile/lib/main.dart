import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

import 'core/app_state.dart';
import 'ui/screens/library_screen.dart';
import 'ui/theme.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  SystemChrome.setSystemUIOverlayStyle(
    const SystemUiOverlayStyle(
      statusBarBrightness: Brightness.dark,
      statusBarIconBrightness: Brightness.light,
      systemNavigationBarColor: DarkroomColors.bgSurface,
      systemNavigationBarIconBrightness: Brightness.light,
    ),
  );
  runApp(const LatentMobileApp());
}

class LatentMobileApp extends StatefulWidget {
  const LatentMobileApp({super.key});

  @override
  State<LatentMobileApp> createState() => _LatentMobileAppState();
}

class _LatentMobileAppState extends State<LatentMobileApp> with WidgetsBindingObserver {
  final AppState _app = AppState();

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _app.init();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _app.dispose();
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) {
      _app.reload();
      _app.startAutoSync();
    } else if (state == AppLifecycleState.paused || state == AppLifecycleState.inactive) {
      _app.stopAutoSync();
    }
  }

  @override
  Widget build(BuildContext context) {
    return WidgetsApp(
      title: 'Latent',
      color: DarkroomColors.bgCanvas,
      debugShowCheckedModeBanner: false,
      textStyle: DarkroomText.body,
      pageRouteBuilder: <T>(RouteSettings settings, WidgetBuilder builder) => PageRouteBuilder<T>(
        settings: settings,
        pageBuilder: (ctx, _, _) => builder(ctx),
      ),
      home: LibraryScreen(app: _app),
    );
  }
}
