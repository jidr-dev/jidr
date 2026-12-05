# Research: dirty, partial, insufficient and too-fast fingerprint scenarios

- **Status:** decided as D52 (2026-12-05). The maintainer chose `fingerprint.scenario` and a dex built in CI. The other open questions went with the proposals: `delivered: false` rather than an error, `too_slow` included, no "recognized by default" toggle. The build uses no Android SDK: javac against compile-only stubs, then D8 from R8's Maven release (section 4 first suggested the SDK's build tools).
- **Date:** 2026-12-05
- **Issue:** [#22](https://github.com/jidr-dev/jidr/issues/22) (R8 rich scenarios, post-MVP under D36/D37)
- **Question:** how can Jidr give an app the fingerprint scenarios Genymotion's Biometrics widget has beyond recognised and unrecognised (dirty, partial, insufficient, too fast), on the API levels Jidr supports (D23)? The issue assumed a Magisk-module override of the fingerprint HAL on Full-root devices.

## Summary

- **The emulator's own fingerprint HALs can't do it.** Both generations only ever send `ACQUIRED_GOOD` when the console's `finger touch` lands: the legacy HAL behind HIDL `fingerprint@2.1` (API 31–33) and the AIDL `fingerprint-service.ranchu` (API 34–36). There is no console or gRPC command for anything else.
- **No HAL override is needed.** Android's framework has a test hook, `ITestSession.notifyAcquired(userId, code)`, reached through `IFingerprintService.createTestSession`. It feeds the code into the framework's callback for the **real** HAL session, so the app that is authenticating gets it as if the sensor had sent it. It is guarded by the `TEST_BIOMETRIC` permission, which the `shell` user holds. So it needs **no root, no Magisk and no change to the system image**, and works on every root mode.
- **Proven on three images** (arm64, Apple Silicon) with a 4 KB probe run by `app_process` as `shell`: API 31 (HIDL), API 35 (AIDL, `google_apis` userdebug) and API 36 (AIDL, Play Store `user` build). On each one the four scenarios reached both the lock screen and a BiometricPrompt as the expected help code, and a following `finger touch 1` still authenticated, so the real HAL is untouched.
- **Limits:** API 31 and later only (the test session doesn't exist on API 29–30). A scenario only reaches an app while an authentication is running (lock screen, BiometricPrompt, `FingerprintManager.authenticate`); otherwise Android drops it silently. An enrolled fingerprint is needed, as for recognised.
- **Cost:** Jidr has to run a little Java on the device (the binder interface has a callback, so `service call` can't do it). That is a new kind of shipped artifact: a dex file next to the Rust `jidr-helper`. This and the command shape are the decision for the maintainer (proposed D52 below).

## 1. What the emulator's HALs do

Read from AOSP `device/generic/goldfish` (Apache-2.0):

| API | HAL | Source | What a touch sends |
|---|---|---|---|
| 31–33 | HIDL `android.hardware.biometrics.fingerprint@2.1::IBiometricsFingerprint/default`, wrapping the legacy `fingerprint.ranchu` module | `fingerprint/fingerprint.c` (android12/13-release) | `on:<id>` from the `qemud:fingerprintlisten` pipe → `FINGERPRINT_ACQUIRED_GOOD`, then authenticated (enrolled id) or rejected |
| 34–36 | AIDL `android.hardware.biometrics.fingerprint.IFingerprint/default`, `/vendor/bin/hw/android.hardware.biometrics.fingerprint-service.ranchu` | `fingerprint/session.cpp` (android14/15-release) | `Session::onSensorEventOn` → `onAcquired(AcquiredInfo::GOOD, 0)`, then `onAuthenticationSucceeded` / `onAuthenticationFailed`; `onSensorEventOff` does nothing |

Neither HAL has a path to any other acquired code. This matches what the CI test in `widgets_emulator.rs` sees (API 31 logs every touch as `FingerprintHal`, API 35 logs only inside a session).

**The AOSP virtual HAL.** AOSP has a scriptable fingerprint HAL for testing: `hardware/interfaces/biometrics/fingerprint/aidl/default` (`android.hardware.biometrics.fingerprint-service.example`, the `com.android.hardware.biometrics.fingerprint.virtual` APEX). It reads system properties such as `vendor.fingerprint.virtual.operation_authenticate_acquired` (a list of acquired codes to send) and `vendor.fingerprint.virtual.enrollment_hit`, and the framework switches to it when `Settings.Secure.biometric_virtual_enabled` is 1 and an `IFingerprint/virtual` instance exists (`FingerprintService.filterAvailableHalInstances`, Android 15). `cmd fingerprint fingerdown` then simulates a touch. That would be ideal, but **the emulator images don't ship it**: on the API 35 and 36 images only `IFace/virtual` (`face-service.example`) is present, not the fingerprint one (`service list`, `/vendor/bin/hw`, `/vendor/etc/vintf/manifest`). Bringing it in means building and installing an AOSP vendor binary, which is the custom HAL that plan constraint 1 rules out.

## 2. Options

| | How | Root | Changes the device | API | Verdict |
|---|---|---|---|---|---|
| A. Magisk module that overrides the HAL (the issue's plan) | Replace the `ranchu` HAL (or wrap it) with a build that takes scenario commands, mounted over `/vendor` by Magisk | Full root (Magisk) | Yes: a replaced vendor binary, one per HAL generation and API, built from AOSP sources with the NDK or the platform build | 31–36, two codebases | Possible but heavy: a native HAL to build, ship and keep working per API, only for Magisk devices, against the spirit of plan constraint 1 (Jidr ships no binaries into the system image) |
| B. AOSP virtual fingerprint HAL | Install the `fingerprint.virtual` APEX, set `biometric_virtual_enabled`, drive it with sysprops | Full root to install; adb root for `vendor.*` props | Yes (an APEX Jidr would have to build and ship) | 35+ (APEX and framework switch) | Ruled out: not in the images, so it is the same custom-HAL problem |
| C. **Framework test session** | `IFingerprintService.createTestSession(sensorId, callback, pkg)` → `ITestSession.notifyAcquired(userId, code)` from a small dex run by `app_process` as `shell` | **None** | **No**: nothing is installed or left running; the real HAL keeps working | **31–37** | **Recommended** |

### How option C works

From `frameworks/base` (Apache-2.0, android12-release through android16-release; the AIDL interfaces are the same on `main`):

- `IFingerprintService.createTestSession(int sensorId, ITestSessionCallback callback, String opPackageName)` is `@EnforcePermission(TEST_BIOMETRIC)`. `packages/Shell/AndroidManifest.xml` grants `android.permission.TEST_BIOMETRIC` to `shell`. The service is the system `fingerprint` binder, so a process running as `shell` (or root) can call it. `getSensorPropertiesInternal` accepts `TEST_BIOMETRIC` too, which gives the sensor id (0 on the emulator).
- The AIDL provider's `BiometricTestSessionImpl.notifyAcquired` calls `mSensor.getSessionForUser(userId).getHalSessionCallback().onAcquired((byte) code, 0)`: exactly the callback the real HAL calls. The HIDL provider (`Fingerprint21`) calls `mHalResultController.onAcquired(0, code, 0)`. From there the normal path runs: `AcquisitionClient` → `AuthSession` → the app's `onAuthenticationHelp`, or the BiometricPrompt / lock-screen help text.
- **Creating a session changes nothing.** `FingerprintProvider.createTestSession` / `Fingerprint21.createTestSession` only construct the impl object. It is the *public* client wrapper `android.hardware.biometrics.BiometricTestSession` that calls `setTestHalEnabled(true)` in its constructor, which swaps in a fake HAL and wipes enrollments when closed. Calling the binder directly skips that, so the real HAL, its enrollments and `finger touch` keep working.
- **Codes differ by HAL generation.** On AIDL the code is an `AcquiredInfo` byte (1-based, `GOOD` = 1), converted to the framework constant by `AidlConversionUtils.toFrameworkAcquiredInfo`. On HIDL it is already the framework constant (0-based). Jidr picks the table by asking which provider the service uses (`dumpsys fingerprint` prints `provider: FingerprintProvider` or `Fingerprint21`), or simply by API level (≤ 33 HIDL, ≥ 34 AIDL on these images).

| Scenario | Framework constant (`FingerprintManager`) | Sent on HIDL (API 31–33) | Sent on AIDL (API 34+) |
|---|---|---|---|
| partial | `FINGERPRINT_ACQUIRED_PARTIAL` = 1 | 1 | `PARTIAL` = 2 |
| insufficient | `FINGERPRINT_ACQUIRED_INSUFFICIENT` = 2 | 2 | `INSUFFICIENT` = 3 |
| dirty | `FINGERPRINT_ACQUIRED_IMAGER_DIRTY` = 3 | 3 | `SENSOR_DIRTY` = 4 |
| too slow *(extra, not in Genymotion's list)* | `FINGERPRINT_ACQUIRED_TOO_SLOW` = 4 | 4 | `TOO_SLOW` = 5 |
| too fast | `FINGERPRINT_ACQUIRED_TOO_FAST` = 5 | 5 | `TOO_FAST` = 6 |

Recognised and unrecognised stay on the console (`finger touch <enrolled id>` / `<other id>`), which goes through the real HAL. The test session also has `acceptAuthentication` / `rejectAuthentication`, but on the non-virtual path they fake the result in the framework without a hardware auth token, so the console is the better route for those two.

## 3. Proof runs (2026-12-04/05)

Throwaway AVDs in a temp folder (never `~/.android/avd`), emulator from `~/Library/Android/sdk/emulator`, `-no-window -gpu host -no-snapshot`, one at a time, deleted afterwards. Images used read-only. The probe (appendix) was compiled with `javac` against `platforms/android-35/android.jar`, converted with `build-tools/35.0.0/d8 --min-api 30`, pushed to `/data/local/tmp` and run as `CLASSPATH=/data/local/tmp/fpprobe.dex app_process /system/bin Probe acquired <code>` from `adb shell` (uid `shell`). A PIN was set with `locksettings set-pin 1111` and one finger enrolled through Settings (`am start -a android.settings.FINGERPRINT_ENROLL`, then `adb emu finger touch 1` / `finger remove` until "Fingerprint added"). The prompt came from `am start -a android.app.action.CONFIRM_DEVICE_CREDENTIAL` (Settings' BiometricPrompt).

| Image | HAL / provider | Result |
|---|---|---|
| `android-31;google_apis;arm64-v8a` (userdebug) | HIDL `fingerprint@2.1`, `Fingerprint21` | ✅ in a BiometricPrompt, codes 1–5 → "Partial fingerprint detected", "Couldn't process fingerprint. Please try again.", "Clean the sensor", "Finger moved too slow. Please try again.", "Hold a little longer" (`AuthSession` and `AuthController: onBiometricHelp`). `finger touch 1` then authenticated (`onAuthenticated(true)`). With no authentication running, the call returned normally and nothing happened. |
| `android-35;google_apis;arm64-v8a` (userdebug, Jidr's SDK) | AIDL `ranchu`, `FingerprintProvider` | ✅ on the lock screen (`requestReason=DeviceEntryAuthentication`) and in a BiometricPrompt, codes 2–6 → framework help codes 1–5: "Press firmly on the sensor", "Fingerprint not recognized. Try again.", "Clean fingerprint sensor and try again", "Finger moved too slow. Please try again.", "Press firmly on the sensor". `finger touch 1` then unlocked / authenticated. |
| `android-36;google_apis_playstore_ps16k;arm64-v8a` (**`user`** build) | AIDL `ranchu`, `FingerprintProvider` | ✅ same as API 35 in a BiometricPrompt; `finger touch 1` then authenticated. So it doesn't depend on a userdebug image or on root. |

Not run here: API 29–30 (source says no test session: `android11-release` has no `BiometricTestSession`), API 33–34 and 37, and x86_64 images. CI's emulator job (API 30, 33, 35, 37.0, D28) would cover 33, 35 and 37 and show the API 30 refusal.

Notes from the runs:

- The help text is Android's, not Jidr's, and it changes between releases (too fast is "Hold a little longer" on 12 and "Press firmly on the sensor" on 15 and 16; partial is "Partial fingerprint detected" on 12 and "Press firmly on the sensor" on 15). Jidr should document the scenario, not promise a string.
- One `app_process` start costs about half a second on these images. That is fine for a button press; a long-running process isn't needed.
- Screenshots of a BiometricPrompt come out black (`FLAG_SECURE`), so tests should check logcat (`BiometricService/AuthSession: … acquiredInfo: N`) or `dumpsys fingerprint`, not pixels.

## 4. Proposed design (for after a decision)

**Command.** One additive command in `jidr-widgets` next to `fingerprint.touch` / `fingerprint.remove`, in their family rather than a new `biometrics.*` one (face isn't emulated):

```
fingerprint.scenario {device, scenario: recognized|unrecognized|dirty|partial|insufficient|too_fast|too_slow, finger?: 1–10}
  → {scenario, delivered: bool}
```

- `recognized` → `finger touch <finger>` then `finger remove` (the enrolled id, default 1); `unrecognized` → the same with an id that isn't enrolled. Both work on every API, as today.
- The other five → the dex with the code from the table for the device's HAL generation.
- `delivered` is false when no authentication was running (read from `dumpsys fingerprint`'s `Current operation`: an `AuthenticationClient` or `DetectClient`), so an agent can tell "nothing was listening" apart from success. An alternative is a typed error; see the open questions.
- Errors: API below 31 → `usage` ("needs API 31 or later"); device not running → `not_found`; no fingerprint sensor or no enrolled finger → `usage` with the reason.
- CLI `jidr finger scenario <scenario> [--finger N]`; MCP via `command_run` (no new tool); a scenario picker in the player's fingerprint panel with `@tr` strings and translations; `docs/cli.md`, `docs/mcp.md`, the protocol changelog (additive), `docs/parity.md` (Biometrics row) and the `jidr` skill.

**The on-device part.** A small Java program (about 60 lines, Apache-2.0, in `helpers/jidr-fingerprint/`) that does what the probe does, with typed arguments and exit codes. It uses reflection for the hidden binder interfaces, so it compiles against the public `android.jar`.

- **Build:** `cargo xtask fingerprint-dex` runs `javac` and `d8` from an installed SDK's `platforms/` and `build-tools/` (build time only; nothing from Google is shipped). CI and release already have an SDK. Alternatively the 4 KB dex is committed with its source and a check that it matches.
- **Ship:** inside the daemon binary (`include_bytes!`), pushed to `/data/local/tmp/jidr-fingerprint.dex` on first use and checked by SHA-256, like `jidr-helper`. It runs as `shell` through plain `adb shell`, so it doesn't need the rooted helper or any root mode.
- **Tests:** unit tests for the scenario → code tables and the `dumpsys` parser; a fake-backend test that the command sends the right `adb shell` line and refuses API 30; the `emulator`-feature test enrolls a finger, opens `CONFIRM_DEVICE_CREDENTIAL`, sends each scenario and checks logcat's `acquiredInfo`, then that `finger touch 1` still authenticates.

## 5. Risks

- **Hidden API.** `createTestSession` and `ITestSession` are `@hide` / `@TestApi`. They have been stable from Android 12 to `main`, and CTS uses them, but a future release could change them. The probe looks methods up by name and the command would fail with a typed error, not crash.
- **Policy on hidden APIs.** `app_process` started from the shell isn't subject to the app hidden-API blocklist (this is how tools such as scrcpy work). If a future release enforces it there, the fallback is option A.
- **The framework session must exist.** `getSessionForUser` needs a HAL session for that user; on these images it exists once the fingerprint service has started (from boot). Secondary users other than 0 weren't tried.
- **Lockout.** These are help messages, not failures, so they don't count towards lockout. `unrecognized` does count (5 in a row locks the sensor for 30 s), as on a real phone.
- **A new kind of artifact.** Jidr has shipped only Rust binaries to the device so far (D44). A dex is small and runs only on demand, but it adds a JDK + `d8` step to the build. The release scan (ELF allowlist) needs to know about it.

## 6. Proposed decision (D52)

> | D52 | Fingerprint scenarios (2026-12-05, #22, extends D36, research in `docs/research/fingerprint-scenarios.md`): `fingerprint.scenario {device, scenario, finger?}` adds dirty, partial, insufficient, too fast and too slow to recognised and unrecognised. Recognised and unrecognised stay on the emulator console (`finger touch`). The other scenarios use Android's own biometric test session (`IFingerprintService.createTestSession` → `ITestSession.notifyAcquired`), called as the `shell` user by a small Jidr dex run with `app_process`, built from source at build time (javac + d8 from the SDK, nothing from Google shipped) and pushed on demand like `jidr-helper` (D44). No HAL override, no Magisk module and no root: it works on every root mode on API 31 and later; API 29–30 answer a typed `usage` error. The result says whether an authentication was listening (`delivered`). Genymotion's "recognized by default" toggle isn't included. |

This replaces the issue's plan (a Magisk-module HAL override, Full root only), which is no longer needed.

## 7. Open questions for the maintainer

1. Is a dex on the device acceptable next to the Rust helper, and should it be built in CI or committed (4 KB) with a matching check?
2. Command name: `fingerprint.scenario` (proposed, beside `fingerprint.touch`) or the issue's sketch `biometrics.scenario`?
3. When nothing is authenticating: return `delivered: false` (proposed) or a typed error?
4. Include `too_slow` (Android has it, Genymotion doesn't list it)?
5. Genymotion's "recognized by default" toggle: leave out (proposed) or add later as a device setting that answers every authentication with `finger touch`?

## Appendix: the probe

The probe used for section 3 (research only; the product version would add argument checks, exit codes and the scenario table):

```java
import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import java.lang.reflect.Method;
import java.util.List;

/** Research probe (issue #22): inject fingerprint acquired/error codes through
 *  the framework's biometric test session binder, as the shell user. */
public class Probe {
    static Method find(Object o, String name) {
        for (Method m : o.getClass().getMethods()) if (m.getName().equals(name)) return m;
        throw new RuntimeException("no method " + name + " on " + o.getClass());
    }
    public static void main(String[] a) throws Exception {
        String op = a[0];
        int arg = a.length > 1 ? Integer.parseInt(a[1]) : 0;
        int user = a.length > 2 ? Integer.parseInt(a[2]) : 0;
        Class<?> sm = Class.forName("android.os.ServiceManager");
        IBinder b = (IBinder) sm.getMethod("getService", String.class).invoke(null, "fingerprint");
        Object svc = Class.forName("android.hardware.fingerprint.IFingerprintService$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, b);
        List<?> props = (List<?>) find(svc, "getSensorPropertiesInternal").invoke(svc, "com.android.shell");
        Object p0 = props.get(0);
        int sensorId = p0.getClass().getField("sensorId").getInt(p0);
        System.out.println("sensors=" + props.size() + " sensorId=" + sensorId + " props=" + p0);
        if (op.equals("props")) return;
        Binder cb = new Binder() {
            @Override protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) {
                return true; // ITestSessionCallback: cleanup notifications, unused here
            }
        };
        cb.attachInterface(null, "android.hardware.biometrics.ITestSessionCallback");
        Object cbi = Class.forName("android.hardware.biometrics.ITestSessionCallback$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, cb);
        Object ts = find(svc, "createTestSession").invoke(svc, sensorId, cbi, "com.android.shell");
        switch (op) {
            case "acquired": find(ts, "notifyAcquired").invoke(ts, user, arg); break;
            case "error": find(ts, "notifyError").invoke(ts, user, arg); break;
            default: throw new RuntimeException("op? " + op);
        }
        System.out.println("ok " + op + " " + arg);
    }
}
```

## Sources

All public AOSP sources (Apache-2.0), read only, plus behaviour observed over `adb` on the throwaway AVDs above. No Genymotion binaries, no GPL code. Genymotion's six scenario names come from its public docs (R8).

- `device/generic/goldfish`: `fingerprint/fingerprint.c` (android12/13-release), `fingerprint/session.cpp` and `android.hardware.biometrics.fingerprint-service.ranchu.rc` (android14/15-release).
- `hardware/interfaces/biometrics/fingerprint/aidl`: `AcquiredInfo.aidl`; `default/FakeFingerprintEngine.cpp`, `fingerprint.sysprop`, `Android.bp` (android15-release).
- `frameworks/base`: `IFingerprintService.aidl`, `ITestSession.aidl` (android12-release, `main`); `BiometricTestSession.java`; `FingerprintService.java`, `FingerprintShellCommand.java`, `aidl/FingerprintProvider.java`, `aidl/BiometricTestSessionImpl.java` (android15/16-release), `aidl/AidlConversionUtils.java`; `hidl/Fingerprint21.java`, `hidl/BiometricTestSessionImpl.java` (android12-release); `packages/Shell/AndroidManifest.xml` (`TEST_BIOMETRIC`).
