# Ullama — Cold-Start Guide

Android viewer and live Cranelift JIT playground for `ulam` procedural 3D models, built with Rust, Vulkano, `ui`, and `viewer`.

## Product & Audience Guidelines

- **Target users:** Non-English speaking children.
- **UI language:** Prefer clear icons and visual affordances over English text in the user-facing app UI.
- **Setup UX:** Keep setup steps as minimal and non-technical as possible.
- **Developer debugging:** English is fine for logs, status diagnostics, and developer tooling.

## Repositories

- **`ullama`** (this repo): Android app, `UllamaActivity.java`, OpenRouter PKCE client, animated syntax-highlighted overlay, Android intent handling.
- **`ulam`** (`../iso-hex-renderer/ulam`): Procedural 3D language, Cranelift JIT, GLB exporter, and `highlight_to_spans`.
- **`viewer`** (`../iso-hex-renderer/ulam/viewer`): glTF/GLB/OpenUSD Vulkan renderer and reusable `ViewerWidget` / `ViewerState`.
- **`ui`** (`../iso-hex-renderer/ulam/viewer/ui`): Wayland + Android (`android-activity`) Vulkano windowing, `OverlayPass`, and `ui::text::View`.

## Environment & Disk Efficiency

```bash
export ANDROID_HOME=/opt/android-sdk
export ANDROID_NDK_ROOT=/opt/android-sdk/ndk/27.2.12479018
export RUSTUP_TOOLCHAIN=gentoo
```

- Reuse `target/debug` and `target/aarch64-linux-android/debug` whenever possible.
- Avoid creating extra target directories or running unnecessary `--release` builds unless requested.
- System `adb` is at `/usr/bin/adb`; `cargo apk` expects `$ANDROID_HOME/platform-tools/adb` (symlink if missing).

## Build & Run

```bash
./run-android.sh
```

Compiles `java/io/github/matthias_fauconneau/ullama/UllamaActivity.java` with `javac --release 8` + `d8` into `classes.dex`, builds the Rust `cdylib` with `cargo apk build --target aarch64-linux-android`, injects `classes.dex`, runs `zipalign` + `apksigner`, installs via `adb install -r`, and launches `UllamaActivity`.

## Connecting to the Pixel 7 Pro

Default host: `Pixel-7-Pro.fritz.box` (`PHONE_HOST`, `SSH_USER=u0_a602`, `SSH_PORT=8022`, last known wireless ADB port: `39937` — may change when Wireless debugging restarts).

```bash
# Pair wireless ADB (one-time per host, using the Pairing dialog port & code)
./scripts/connect-phone.sh pair <pairing-port> <6-digit-code>

# Connect wireless ADB (using the main Wireless debugging port)
./scripts/connect-phone.sh connect <adb-port>

# One-time passwordless Termux SSH helper (pushes /sdcard/k.sh over ADB)
./scripts/setup-termux-ssh.sh
# Then in Termux: sh /sdcard/k.sh
# After confirming SSH works: adb shell rm -f /sdcard/k.sh
```

### Autostart `sshd` in Termux

- On Termux launch (`~/.bashrc`):
  ```bash
  pgrep -x sshd >/dev/null || sshd
  ```
- On phone boot (requires Termux:Boot, `~/.termux/boot/start-sshd`):
  ```bash
  #!/data/data/com.termux/files/usr/bin/sh
  termux-wake-lock
  sshd
  ```

## Monitoring from a Fresh Context

```bash
# Snapshot: ADB pidof/CPU/logcat + Termux OpenCode/git status
./scripts/monitor.sh

# Include a screenshot saved locally
./scripts/monitor.sh --screenshot /tmp/ullama_screen.png

# Override defaults via env vars if needed
PHONE_HOST=192.168.178.77 ADB_TARGET=192.168.178.77:36131 ./scripts/monitor.sh
```

## Known Gotchas

- **OpenRouter OAuth PKCE:** Custom URI schemes (`ullama://`) are rejected — use a one-shot loopback HTTP listener on `127.0.0.1:0` (`http://127.0.0.1:<port>/callback`).
- **Java `classes.dex`:** `[package.metadata.android.application] has_code = true` is required in `Cargo.toml` so Android loads `UllamaActivity`.
- **R8 8.2 + JDK:** Avoid anonymous inner classes in `UllamaActivity.java` (triggers an R8 `NullPointerException`); implement listener interfaces directly on `UllamaActivity`.
- **FUTO Voice Input:** `RecognizeActivity` uses `launchMode="singleInstance"`, so `startActivityForResult()` is cancelled immediately unless `EXTRA_RESULTS_PENDINGINTENT` is supplied. On Android 11+ (`target_sdk_version = 34`), `queryIntentActivities` hides FUTO without `<queries>`, so the mic button invokes `start_speech_recognition` directly.
- **Idle CPU:** `ui/src/android.rs` blocks in `poll_events(None, ...)` when idle and wakes via an `eventfd` -> `create_waker()` bridge thread (`0.0%` steady-state idle CPU).
- **Waydroid window size:** Always force Waydroid to Pixel 7 Pro dimensions (`1440x3120`, `560` dpi) for realistic testing:
  ```bash
  adb -s 192.168.240.112:5555 shell wm size 1440x3120
  adb -s 192.168.240.112:5555 shell wm density 560
  ```
- **Waydroid Gboard:** Gboard (`com.google.android.inputmethod.latin`) crashes in `libhoudini.so` on Waydroid; enable the native AOSP keyboard for testing:
  ```bash
  adb shell ime enable com.android.inputmethod.latin/.LatinIME
  adb shell ime set com.android.inputmethod.latin/.LatinIME
  ```
- **CI vs local `viewer`:** `viewer/master` embeds `.spv` in `viewer/build.rs` using `ld -m` based on `CARGO_CFG_TARGET_ARCH`; `crates/shaders/build.rs` emits arch-independent `.spv` + `.iface`.
