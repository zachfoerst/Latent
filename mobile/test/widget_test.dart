import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:latent_mobile/core/models.dart';
import 'package:latent_mobile/ui/widgets/precision_ruler.dart';

void main() {
  test('EditParams JSON round-trip and defaults', () {
    final p = EditParams.fromJsonString('{"schema":"latent-edit/v1","exposure":0.75,"temperature":20}');
    expect(p.exposure, 0.75);
    expect(p.temperature, 20.0);
    expect(p.tint, 0.0);
    expect(p.crop.isFull, isTrue);

    final roundTripped = EditParams.fromJsonString(p.toJsonString());
    expect(roundTripped, p);
  });

  test('SyncConflict formats culling fields cleanly', () {
    const c = SyncConflict(
      conflictId: 1,
      assetId: 'abc',
      field: 'culling.rating',
      macValue: 5,
      deviceValue: 3,
      macOrigin: 'desktop',
      state: 'open',
    );
    expect(c.displayField, 'Rating');
    expect(c.formatValue(c.macValue), '★★★★★');
    expect(c.formatValue(c.deviceValue), '★★★');
  });

  testWidgets('PrecisionRulerSlider renders label and formatted value', (tester) async {
    var current = 0.5;
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: PrecisionRulerSlider(
          label: 'Exposure',
          formattedValue: '+0.50 EV',
          value: current,
          min: -5,
          max: 5,
          step: 0.05,
          majorInterval: 1.0,
          onChanged: (v) => current = v,
          onCommit: () {},
        ),
      ),
    );
    expect(find.text('EXPOSURE'), findsOneWidget);
    expect(find.text('+0.50 EV'), findsOneWidget);
  });
}
