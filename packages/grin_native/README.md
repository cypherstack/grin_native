# grin_native

`grin_native` provides a Grin wallet API and implements it with a Rust library
built from the Grin wallet crates. Its Dart build hook bundles the native
library as a code asset for Dart and Flutter applications, through
[dnix](https://github.com/cypherstack/dnix): a prebuilt library checked
against the hash this version records, or the same library built with Nix.

`GrinWalletClient` implements `GrinWalletApi`, while `GrinNativeBackend`
implements `GrinWalletBackend`. The shared interfaces, models and exceptions
are included in the same package.

Wallet calls are serialized per wallet and run outside the main isolate.
Native handles are closed deterministically, with a finalizer as a fallback.
The backend supports scanning, Slatepack sends and invoices, HTTP transport,
transaction cancellation and reposting, and payment proofs.

```dart
import 'package:grin_native/grin_native.dart';

final wallet = await GrinWalletClient.open(
  config: const GrinWalletConfig(
    walletDir: '/data/grin/main',
    network: GrinNetwork.mainnet,
    nodeUrl: 'https://grinnode.example.com:3413',
  ),
  password: 'password',
);

final balance = await wallet.getBalance();
await wallet.close();
```

## Native library

The hook obtains the Rust library in one of three modes, chosen with the
`build` user define in the consuming app's root `pubspec.yaml` (the workspace
root for pub workspaces), or for a checkout with a `.dnix-build` file in
`packages/grin_native` holding the mode:

```yaml
hooks:
  user_defines:
    grin_native:
      build: prebuilt   # the default; or source, or dev
```

- `prebuilt` downloads the library of the release `dnix.lock` names and
  verifies it against the hash recorded there. A mismatch is an error, never
  a fallback. Downloads are cached by hash and need public HTTPS.
- `source` builds the library with Nix and verifies it against the same
  hash. Needs Nix on Linux, an Apple Silicon Mac, or inside WSL2 on
  Windows; the Apple targets need Xcode 27.0.
- `dev` builds with Nix but skips the Xcode pin and the hash check, for
  working on the Rust code. The hook notices a `.dnix-build` file from its
  next run on, so touch `dnix.json` after creating it.

No `dnix.lock` is committed yet, and until one is, every mode builds with
Nix in `dev` mode.

On Windows, install Nix in WSL2 and run Dart or Flutter from Windows.
`source` and `dev` invoke `wsl.exe` using the default distribution. To
select another distribution, add `wsl_distribution: Ubuntu-24.04` beside
`build` in the package's user defines. Apple targets still require macOS.
See [dnix's Windows setup](https://github.com/cypherstack/dnix/blob/main/doc/configuration.md#windows-source-builds)
for installation and checkout requirements.

Only dynamic libraries are provided:

| Platform | Targets | Minimum |
| --- | --- | --- |
| Linux | arm64, x64 | glibc 2.28; no musl/Alpine |
| Windows | arm64, x64 | MSVC runtime |
| macOS | arm64, x64 | macOS 12 |
| Android | armv7, arm64, x64 | API 24 |
| iOS | arm64 device; arm64/x64 simulator | iOS 13; arm64 simulator 14 |

The floors, the Rust and Xcode versions, the location of the Rust
workspace, and the LMDB flags for Apple targets live in `dnix.json`. The
grin-wallet and Grin core crates are git dependencies on
[cypherstack/grin-wallet](https://github.com/cypherstack/grin-wallet), whose
`grin` submodule is [cypherstack/grin](https://github.com/cypherstack/grin);
Nix fetches both at the revisions `rust/Cargo.lock` records.

## Releases

`dnix.lock` records the hash of every library the Rust source builds to and
names the GitHub release, `native-<release>`, that holds those bytes. After
changing the Rust code, run `dart tool/update_lock.dart` in
`packages/grin_native` on a Mac with Nix and Xcode 27.0 and commit the lock
with the change. The release must exist before `prebuilt` works: a GitHub
release and tag `native-<release>` holding each library the lock lists as
`<target>-<file name>`, which dnix's reusable workflow creates. This
repository does not run that workflow yet.

Anyone can rebuild one platform with Nix and compare:
`dart tool/verify_release.dart linux` (or android, windows, macos, ios, or a
target triple), also run in `packages/grin_native`. Run both tools with
plain `dart`, not `dart run`, after `dart pub get` at the workspace root.

## Tests

This repository's workspace `pubspec.yaml` sets the `test_utils` user
define, so `dart test`, the example app and `test_consumer` build `rust/`
with the host Rust toolchain and `--features test-utils`, which exports the
grin_test_* functions the tests drive an in-process chain with. That build
does not go through dnix and never matches a release. Set `test_utils` to
false to use the dnix modes above in this workspace; the tests that need the
test chain then fail.
