# Ullama — Cold-Start Guide

Android viewer and live Cranelift JIT playground for `ulam` procedural 3D models, built with Rust, Vulkano, `ui`, and `viewer`.

## Product & Audience Guidelines

- **Target users:** Non-English speaking children.
- **UI language:** Prefer clear icons and visual affordances over English text in the user-facing app UI.
- **Setup UX:** Keep setup steps as minimal and non-technical as possible.
- **Developer debugging:** English is fine for logs, status diagnostics, and developer tooling.
- **No example-specific code:** Never add anything example-specific (hardcoded example names, patches, or workarounds) to `ullama`; fix `.ulam` examples in the `ulam` repository instead.

## Repositories

- **`ullama`** (this repo): Android app, `UllamaActivity.java`, OpenRouter PKCE client, animated syntax-highlighted overlay, Android intent handling.
- **`ulam`** (`../iso-hex-renderer/ulam`): Procedural 3D language, Cranelift JIT, GLB exporter, and `highlight_to_spans`.
- **`viewer`** (`../iso-hex-renderer/ulam/viewer`): glTF/GLB/OpenUSD Vulkan renderer and reusable `ViewerWidget` / `ViewerState`.
- **`ui`** (`../iso-hex-renderer/ulam/viewer/ui`): Wayland + Android (`android-activity`) Vulkano windowing, `OverlayPass`, and `ui::text::View`.

## Environment & Disk Efficiency

```bash
export PATH=/opt/rust-bin-1.101.0/bin:$PATH
export ANDROID_HOME=/opt/android-sdk
export ANDROID_NDK_ROOT=/opt/android-sdk/ndk/27.2.12479018
export RUSTUP_TOOLCHAIN=gentoo
```

- The working Rust toolchain is `/opt/rust-bin-1.101.0/bin` (`cargo 1.101.0`). `/usr/bin/cargo` may point at a missing/stale toolchain, so put `/opt/rust-bin-1.101.0/bin` first on `PATH`. Do not download or install new toolchains (especially under `/tmp`).
- Always build and reuse the common `ullama` target directory (`CARGO_TARGET_DIR=/srv/code/ullama/target`) with `--release` so everything shares a single profile (`target/release` and `target/aarch64-linux-android/release`) via `./run-android.sh`.
- Do not create `target/debug` or `target/aarch64-linux-android/debug` (they consume ~26G of disk), and do not create separate `target/` directories in sibling repos (like `ulam/target`).
- System `adb` is at `/usr/bin/adb`; `cargo apk` expects `$ANDROID_HOME/platform-tools/adb` (symlink if missing).
- Git dependencies are declared in `Cargo.toml`; keep `.cargo/local.toml` absent so builds use GitHub checkouts (use `.cargo/local.toml.example` only when intentionally overriding with a local sibling checkout). `cargo update` refreshes `Cargo.lock` (crates.io + git revisions).
- Configured `allowRead` paths: `/srv/code/ui`, `/srv/code/iso-hex-renderer`, `/opt/rust-bin-1.101.0`, `/opt/android-sdk` (if a sandboxed shell command still cannot see `/opt`, use a normal shell rather than installing a fallback toolchain).

## Build & Run

```bash
./run-android.sh
```

Compiles `java/io/github/matthias_fauconneau/ullama/UllamaActivity.java` with `javac --release 8` + `d8` into `classes.dex`, builds the Rust `cdylib` with `cargo build --release --target aarch64-linux-android --lib` using the same NDK linker env/rustflags as CI, generates the manifest via `gen-manifest.py`, packages with `aapt2` + `package-apk.py`, runs `zipalign` + `apksigner` (using `~/.config/ullama/signing.env`/release keystore when present, otherwise `~/.android/debug.keystore`), then installs via `adb install -r` and launches `UllamaActivity` on every authorized attached device (or only `ADB_TARGET` when set). Per-device install/launch calls are wrapped in `timeout` (`ADB_INSTALL_TIMEOUT=30s`, `ADB_LAUNCH_TIMEOUT=10s` by default) so a frozen emulator does not block the physical phone. Pass `--debug` only if a debug build is truly needed. Run `./run-android.sh --help` for all supported environment variables (`ANDROID_HOME`, `ANDROID_NDK_ROOT`, `RUSTUP_TOOLCHAIN`, `ADB_TARGET`, `ADB_INSTALL_TIMEOUT`, `ADB_LAUNCH_TIMEOUT`, `ULLAMA_VERSION_CODE`, `ULLAMA_VERSION_NAME`, `ULLAMA_SIGNING_ENV`, `ANDROID_KEYSTORE_PATH`, `ANDROID_KEY_ALIAS`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_PASSWORD`).

### Release build / compile-only check

`./run-android.sh --build-only` produces the APK at `target/release/apk/ullama.apk` signed with the debug keystore (no secrets needed in sandbox). For a proper release build, sign on your **host** after:

```bash
# In sandbox (or locally):
./run-android.sh --build-only

# On your host (with release keystore):
./scripts/sign-release.sh
```

**Auto-sign workflow:** Run the watcher on your host in a dedicated terminal:
```bash
./scripts/watch-and-sign.sh
```
It watches for the `.sign-now` sentinel written by `run-android.sh --build-only`, shows a notification (mako/zenity/kdialog), waits for your confirmation (left-click **Sign**), then runs `sign-release.sh`.

`scripts/sign-release.sh` reads `~/.config/ullama/signing.env` (create it with `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_PASSWORD`, optionally `ANDROID_KEYSTORE_PATH`, `ANDROID_KEY_ALIAS`). The sandbox never sees release secrets.

```bash
export ANDROID_HOME=/opt/android-sdk
export ANDROID_NDK_ROOT=/opt/android-sdk/ndk/27.2.12479018
export PATH=/opt/rust-bin-1.101.0/bin:$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin:$PATH
CC_aarch64_linux_android=aarch64-linux-android24-clang \
CXX_aarch64_linux_android=aarch64-linux-android24-clang++ \
AR_aarch64_linux_android=llvm-ar \
RANLIB_aarch64_linux_android=llvm-ranlib \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=aarch64-linux-android24-clang \
RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
  cargo build --release --target aarch64-linux-android --lib
```

Host tests: `cargo test --lib --offline`.

## Code Map & Startup Data Lifecycle

- `src/android_app.rs`: `android_main`/`run`, data-dir setup, JIT compilation, background events, model picker, trash action.
- `src/code_overlay.rs`: animated syntax-highlighted overlay, model picker, thumbnails, trash button hit testing/rendering.
- `src/harness.rs`: prompt assembly, `ExampleLibrary` (local files + embedded examples + relay overlays), replay logs, `list_runnable_names`.
- `src/relay_examples.rs`: relay examples sync, manifest/submit, `sha256_hex`.
- `src/openrouter.rs` / `src/gemini.rs`: provider/OAuth clients; `oracle/` and `cloudflare/` contain relay sources.
- `java/io/github/matthias_fauconneau/ullama/UllamaActivity.java`: `NativeActivity` JNI bridge (keyboard, speech, camera, clipboard, insets, font scale).
- `src/bundled_examples.rs` is generated by `build.rs` from the pinned `ulam` checkout; unedited bundled files (`common.ulam`, examples) are never copied to the device and resolve from the embedded copy.
- `prepare_data_directory` creates only `cube.gltf` (placeholder shown while `dna.ulam` compiles) and `dna.ulam` when missing. `remove_unedited_example_copies` removes bundled copies whose hash matches `.pristine_examples.json` so stale copies never shadow embedded updates.
- Disk caches live under `files/`: `glbs/<stem>.glb` + `.glb.sha256` (hash of `CACHE_VERSION` + resolved source modules) and `thumbnails/<stem>.rgba` (8-byte width/height header + RGBA, mmap fast path). `ensure_fresh_disk_cache` wipes them when `CACHE_VERSION` (from `build.rs`) changes.
- Startup spawns the `dna.ulam` JIT compile, a non-blocking Oracle warmup request, and background relay examples sync. Picker thumbnails only load while the grid is open (`THUMBNAIL_LOADER_ACTIVE`).
- Trash button moves the active `.ulam` to `trash/`, clears its cached GLB/hash/thumbnail/conversation history, and reopens the picker; `list_runnable_names` hides any name present in `trash/`.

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
- **`viewer::render::HeadlessRenderer` on Android debug:** `viewer/src/renderer.rs:174` enables `VK_LAYER_KHRONOS_validation` when `cfg!(debug_assertions)`, which panics with `LayerNotPresent` on Android/Waydroid. Thumbnail rendering avoids this by JIT-compiling on background threads (`spawn_thumbnail_loader`) and rendering `256×256` offscreen thumbnails on the main thread's existing `ui::Context` via `VulkanRenderer::render_offscreen` (cached under `files/thumbnails/<stem>.rgba`).
- **Cranelift panic isolation:** One `.ulam` example can panic inside `cranelift-frontend`; `spawn_thumbnail_loader` runs `available_parallelism()` worker threads, wraps each compile in `std::panic::catch_unwind` with a per-model timeout, and marks failed tiles red with an `×` icon (`BackgroundEvent::ThumbnailFailed`).
- **Always install release builds on the phone:** Use `./run-android.sh` (or `./run-android.sh --build-only`) — it produces an optimized, 16 KB page-size aligned, timestamp-`versionCode` signed release APK at `target/release/apk/ullama.apk` and installs it on all attached devices. Never install debug builds on the phone unless explicitly debugging (debug builds are sluggish and use a different signing key / low `versionCode`).
- **Wireless debugging port:** Android 11+ randomizes the Wireless debugging port on toggles/disconnects. To pin port `5555` until reboot, run `adb -s Pixel-7-Pro.fritz.box:<port> tcpip 5555`, then `adb connect Pixel-7-Pro.fritz.box:5555`.
- **Always use `./run-android.sh` (or `./run-android.sh --build-only`) rather than raw `cargo apk build`:** Raw `cargo apk build` omits `classes.dex` and the injected `UllamaDocumentsProvider` manifest entry, causing `INSTALL_FAILED_INVALID_APK: code is missing`. `cargo-apk` also injects `CARGO_ENCODED_RUSTFLAGS`/`target/cargo-apk-temp-extra-link-libraries`, which gives its artifacts a different fingerprint from a plain `cargo build` and makes Cargo recompile everything from scratch. `run-android.sh` invokes `cargo build` directly with the same NDK linker env/rustflags and release profile as CI, so repeated release builds share `target/aarch64-linux-android/release` artifacts (`--debug` opts into the slow debug profile). It passes `-C link-arg=-Wl,-z,max-page-size=16384` for 16 KB page-size compatibility.
- **Oracle Cloud LM Studio relay (`oracle/`):**
  - Live URL: `https://140.86.213.90.sslip.io` (public API exposes only `GET /health` and `POST /v1/chat/completions`, strips server/model/error details, rate-limits per-IP + global + concurrency).
  - SSH key: `~/Downloads/ssh-key-2026-12-31.key`, user `ubuntu`. Remote files: `/opt/ullama-relay/relay.py`, `/etc/ullama-relay/env` (`0600`, holds `LMSTUDIO_UPSTREAM`, `LMSTUDIO_API_KEY`, `LMSTUDIO_MODEL`), `/etc/caddy/Caddyfile`.
  - Calls LM Studio **`/api/v0/chat/completions`** (not `/v1/...`) with `reasoning_effort: "none"` (note: `"off"` is rejected with HTTP 400). Forwards sanitized numeric `usage` stats (`time_to_first_token`, `tokens_per_second`, `generation_time`, `reasoning_tokens`).
  - `qwen/qwen4-35b-a3b` loaded with `context_length: 32768`. Benchmark: cold `2.8s` (`ttft=2.36s`), warm `0.76s` (`ttft=0.57s`), `~90 tok/s`, `reasoning_tokens=0`.
- **Harness & prefix caching (`src/harness.rs`, `build.rs`):**
  - `build.rs` auto-discovers `.ulam` examples (`ULAM_EXAMPLES_DIR`, else the `$CARGO_HOME/git/checkouts/ulam-*/<Cargo.lock revision>/examples` checkout; build fails if missing) and sorts **oldest-first** (no copied files in git; unedited bundled files like `common.ulam` are never written to the device, only resolved from the embedded copy).
  - Provider chain: **Oracle LM Studio relay (Qwen)** → **Gemini** (explicit `10s/45s/15s` timeouts, transport errors retryable) → **OpenRouter** → **Cloudflare Worker relay** (`ullama-relay.matthias-fauconneau.workers.dev`).
  - Startup sends a single non-blocking warmup request using the exact shared system prefix (`build_system_prompt` with embedded examples only; local files, active script, `TODO.md`, and user prompt appear last).
  - Replay logs: append-only JSONL at `files/logs/harness_replay.jsonl`, viewable live behind the top-right **bug icon** and accessible from Android **Files** via `UllamaDocumentsProvider` (`io.github.matthias_fauconneau.ullama.documents`).
  - Text sizing follows Android `Configuration.fontScale` via `nativeOnFontScaleChanged`.
  - Host tests: `cargo test --lib --offline` (28 tests).
