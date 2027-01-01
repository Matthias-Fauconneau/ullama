# Ullama

Android viewer and live Cranelift JIT playground for `ulam` procedural 3D models.

## Install & Auto-Update (Alpha)

### Option 1: Obtainium (recommended)

Install [Obtainium](https://github.com/ImranR98/Obtainium), then tap the link below:

- [Add Ullama to Obtainium](https://apps.obtainium.imranr.dev/redirect?r=obtainium://add/https://github.com/Matthias-Fauconneau/ullama)

Or add it manually in Obtainium with the URL:

```text
https://github.com/Matthias-Fauconneau/ullama
```

For rolling alpha builds from `master`:
- Enable **Include prereleases**.
- Under **Version detection**, choose **Use release title** (or sort by release date / asset timestamp) so each `Alpha (build #N)` update is detected.

For versioned releases (`v*` tags), leave **Include prereleases** off.

### Option 2: Direct APK download

Download `ullama.apk` from the [Releases](https://github.com/Matthias-Fauconneau/ullama/releases) page and install it on your Android device (Android 7.0+ with Vulkan 1.1).

---

## Development

### Prerequisites
- Rust toolchain (`aarch64-linux-android` target)
- Android SDK (`platforms/android-34`, `build-tools/34.0.0`) & NDK (`27.2.12479018`)
- JDK with `javac --release 8`
- `python3` and `adb`

Default environment variables used by `run-android.sh`:

```bash
export ANDROID_HOME=/opt/android-sdk
export ANDROID_NDK_ROOT=/opt/android-sdk/ndk/27.2.12479018
export RUSTUP_TOOLCHAIN=gentoo
```

### Run Host Unit Tests

Tests for the harness, example library, `TODO.md` loading, replay logging, Gemini, and OpenRouter run directly on the host (no Android device required):

```bash
cargo test --lib
```

### Build & Install Android APK

Always use `./run-android.sh` rather than raw `cargo apk build` before installing. `cargo apk build` alone does **not** inject `classes.dex` or the `UllamaDocumentsProvider` manifest entry, which causes `INSTALL_FAILED_INVALID_APK: code is missing`.

```bash
# Build, inject classes.dex + manifest provider, align, sign, install, and launch
./run-android.sh

# Build a ready-to-install signed APK without needing an attached device
./run-android.sh --build-only

# Build and install without launching
./run-android.sh --no-launch
```

The signed release APK is written to `target/release/apk/ullama.apk`. Run `./run-android.sh --help` for all environment variables (timeouts, device selection, version overrides).

### Release Signing (Host-Side)

For a proper release build, sign on your **host** after building:

```bash
# In sandbox (or locally):
./run-android.sh --build-only

# On your host (with release keystore in ~/.config/ullama/signing.env):
./scripts/sign-release.sh
```

**Auto-sign workflow:** Run the watcher on your host in a dedicated terminal:
```bash
./scripts/watch-and-sign.sh
```
It watches for the `.sign-now` sentinel written by `run-android.sh --build-only`, shows a notification (mako/zenity/kdialog), waits for your confirmation (left-click **Sign**), then runs `sign-release.sh`.

`scripts/sign-release.sh` reads `~/.config/ullama/signing.env` (create it with `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_PASSWORD`, optionally `ANDROID_KEYSTORE_PATH`, `ANDROID_KEY_ALIAS`). The sandbox never sees release secrets.

### Install Manually via ADB

After `./run-android.sh --build-only`:

```bash
adb install -r target/release/apk/ullama.apk
adb shell am start -n io.github.matthias_fauconneau.ullama/.UllamaActivity
```

### Waydroid Testing

Force realistic Pixel 7 Pro dimensions and enable the native AOSP keyboard (Gboard crashes in `libhoudini.so` on Waydroid):

```bash
adb connect 192.168.240.112:5555
adb -s 192.168.240.112:5555 shell wm size 1440x3120
adb -s 192.168.240.112:5555 shell wm density 560
adb -s 192.168.240.112:5555 shell ime enable com.android.inputmethod.latin/.LatinIME
adb -s 192.168.240.112:5555 shell ime set com.android.inputmethod.latin/.LatinIME
./run-android.sh
```

---

## Architecture & Features

### Examples Discovery (`build.rs`)
At build time, [build.rs](build.rs) automatically discovers `.ulam` examples without copying them into git:
1. `ULAM_EXAMPLES_DIR` (if set)
2. `$CARGO_HOME/git/checkouts/ulam-*/<revision pinned in Cargo.lock>/examples`

The build fails if neither exists (run `cargo fetch`). Nothing is copied into git; bundled files are not written to the device either — `ExampleLibrary::load_source` reads them from the embedded copy.

Examples are sorted **oldest-first** (filename tie-breaker) so adding new examples appends at the end and preserves LLM KV-cache prefixes.

### Model Harness & Provider Fallback
- Provider order: **Oracle LM Studio relay (Qwen)** → **Gemini** (if key set) → **OpenRouter** (if key set) → **Cloudflare Worker relay**.
- Startup sends a single non-blocking warmup request using the exact shared system prefix (`build_system_prompt` with embedded examples only; local files, current script, `TODO.md`, and user prompt appear last).
- Supported model blocks:
  - ```` ```ulam ```` (full write — applied immediately for live progress)
  - ```` ```patch ```` / `<<<SEARCH ... ===REPLACE ... >>>` (unique exact match)
  - ```` ```todo ```` (updates `<script_stem>.TODO.md`, or `<script_dir>/TODO.md`)
  - ```` ```tool ```` (`list`, `read <file> [start-end]`, `grep <pattern> [file]`, `view`)

### In-App Controls (Code Overlay)
Top-right icon buttons (left to right):
- **Layers icon:** 3D model switcher (local scripts first, then bundled examples).
- **Bug icon:** Live-updating harness replay log viewer (latency, token/cache hits, errors).
- **`+` icon:** Create a new starter `model.ulam`.

### Accessing Files from Android's Files App
Ullama exposes its internal files directory (`getFilesDir()`) via `UllamaDocumentsProvider` (`io.github.matthias_fauconneau.ullama.documents`), so you can browse, edit, share, or pull `.ulam`, `.TODO.md`, `.glb`, and `logs/harness_replay.jsonl` directly from the Android **Files** app.

---

## Oracle Cloud Relay (`oracle/`)

Self-hosted HTTPS relay forwarding Ullama requests over **NetBird** to **LM Studio** with rate limiting, strict schema sanitization, and numeric token/cache statistics (`usage.cached_tokens` / `timings.cache_n`).

See [oracle/README.md](oracle/README.md) for VM setup and deployment instructions.

To pull replay logs via ADB:

```bash
adb exec-out run-as io.github.matthias_fauconneau.ullama cat files/logs/harness_replay.jsonl > harness_replay.jsonl
```

## License

All rights reserved. See [LICENSE](LICENSE).
