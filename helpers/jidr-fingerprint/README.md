# jidr-fingerprint

The fingerprint scenario injector (D52, #22). The emulator's fingerprint HALs only ever report a good image, so `fingerprint.scenario` sends dirty, partial, insufficient, too fast and too slow through Android's biometric test session instead: `IFingerprintService.createTestSession`, then `ITestSession.notifyAcquired`. That hands the code to the framework's callback for the real HAL session, so the app that is authenticating gets it as if the sensor had sent it. Both interfaces are hidden and guarded by `TEST_BIOMETRIC`, which the adb shell user holds, so this program reaches them by reflection and needs no root. It never calls `setTestHalEnabled`, so the real HAL and its enrollments stay. The research and proof runs are in [docs/research/fingerprint-scenarios.md](../../docs/research/fingerprint-scenarios.md).

Licence: Apache-2.0. Written from public AOSP sources (see [docs/clean-room.md](../../docs/clean-room.md)).

## Layout

| Path | What it is |
|---|---|
| `src/dev/jidr/fingerprint/Main.java` | The program: `acquired <code>` |
| `stubs/android/os/*.java` | Compile-only stubs of `Binder`, `IBinder`, `IInterface` and `Parcel`, so it builds without the Android SDK. They are the classpath for D8, never part of the dex: the device's own classes run. |

## Build

```bash
cargo xtask fingerprint-dex     # → target/jidr-helper/jidr-fingerprint.dex
```

It needs a JDK (11 or later). It runs `javac --release 11` on the stubs and the source, then D8 from R8's release on Google's Maven repository (BSD-3-Clause), downloaded once into `target/jidr-fingerprint` and checked against a pinned SHA-256. Nothing from the Android SDK is used, so no SDK licence is accepted to build it. `JIDR_D8=<sdk>/build-tools/<version>/d8` uses an installed SDK's `d8` instead (offline). CI builds it before the emulator tests, and `cargo xtask release` ships it at `helper/jidr-fingerprint.dex` next to the on-device helper, where the daemon looks for it (`jidr_helper::host::search_dirs`). The release scan allows exactly that dex.

## Run

The daemon pushes it to `/data/local/tmp/jidr-fingerprint.dex` when the device doesn't have this build (checked by SHA-256) and runs, as the shell user:

```bash
CLASSPATH=/data/local/tmp/jidr-fingerprint.dex app_process / dev.jidr.fingerprint.Main acquired <code>
```

`<code>` is the value of the device's HAL generation: the framework constant on HIDL (`fingerprint@2.1`, API 31–33 images: partial 1, insufficient 2, dirty 3, too slow 4, too fast 5) or AIDL `AcquiredInfo` (API 34 and later: one higher). The daemon reads which from `dumpsys fingerprint`. It prints `ok sensor=<id> user=<user> code=<code>`. Exit codes: 0 sent, 1 failed (the message follows on stderr), 2 usage, 3 no fingerprint sensor. If nothing is authenticating, Android drops the code; the command still exits 0.
