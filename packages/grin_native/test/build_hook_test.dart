import 'package:code_assets/code_assets.dart';
import 'package:hooks/hooks.dart';
import 'package:test/test.dart';

import '../hook/build.dart' as hook;

void main() {
  PackageUserDefines defines(Map<String, Object?> values) => PackageUserDefines(
    workspacePubspec: PackageUserDefinesSource(
      defines: values,
      basePath: Uri.directory('/'),
    ),
  );

  test('enabled: false builds and bundles nothing', () async {
    // A real build would compile the crate; this returns without cargo.
    for (final value in [false, 'false']) {
      await testCodeBuildHook(
        mainMethod: hook.main,
        userDefines: defines({'enabled': value}),
        check: (input, output) {
          expect(output.assets.code, isEmpty);
          expect(output.dependencies, isEmpty);
        },
      );
    }
  });

  test('enabled must be a bool', () async {
    await expectLater(
      testCodeBuildHook(
        mainMethod: hook.main,
        userDefines: defines({'enabled': 'no'}),
        check: (_, _) {},
      ),
      throwsA(isA<ArgumentError>()),
    );
  });
}
