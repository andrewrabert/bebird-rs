<p align="center">
  <img src="assets/icon.svg" width="128" height="128" alt="bebird-rs icon" />
</p>

<h1 align="center">bebird-rs</h1>

<p align="center">
  <img src="screenshot_android.jpg" height="420" alt="bebird-rs live view on Android" />
  <img src="screenshot_linux.jpg" height="420" alt="bebird-rs live view on Linux" />
</p>

Clean-room Rust / [`egui`](https://github.com/emilk/egui) (`eframe` + `wgpu`) wireless camera client for **Bebird** otoscopes and endoscopes, targeting **Android** and **desktop** (Linux / macOS / Windows).

Implements both Bebird hardware protocol families without any vendor SDKs, cloud accounts, or telemetry:

- **Family 2 — HF / BebirdTube** (`UDP :58090` control, `UDP :58080` MJPEG video, `UDP :58098` standalone gyro/sensor, `UDP :58099` announcements, plus raw `tcp://` / `http://` MJPEG)
- **Family 1 — ML / BlackBee** (`UDP :50000` control, `TCP :7060` & obfuscated `UDP :8030` video, `UDP :52110` IP announcements)

## Features

- **App-only Android Wi-Fi (`WifiNetworkSpecifier`)**: Connects only `bebird-rs` to the camera's SoftAP so Dual-STA Android phones stay online over your main Wi-Fi (and single-STA phones keep cellular data for other apps).
- **38-Model Hardware Catalog**: Identifies HF and ML models (`R1`, `Note5`, `M9`, `T15`, `X3`, `D3`, `W30`, `Family-Pro18`, etc.) with capability flags, battery curves, and firmware quirk handling (`BK7252N` YUV byte-shift recovery, `1.0.46` battery scaling, `4.0.24` TX-power fix).
- **Full-Window Live Video**: Edge-to-edge native-aspect-ratio rendering (including unfolded foldables), unrestricted `1x–4x` pinch/slider zoom, optional circular lens mask, left/right ear horizontal mirror, and screen wake lock (`FLAG_KEEP_SCREEN_ON`).
- **Smooth Gyro Stabilization**: Shortest-arc circular filtering with micro-jitter rejection and velocity-adaptive 60 fps interpolation.
- **Auto-Hiding Floating HUD**: Translucent top/bottom controls auto-hide during live viewing and toggle on tap.
- **Camera Controls & Capture**: LED brightness (live + EEPROM commit), tweezers open/close, ultrasonic/tooth-clean LEDs, W30 modes, STA/AP Wi-Fi provisioning, Board Info JSON editor, JPEG snapshots, MJPEG AVI recording, and an in-app gallery.

## Protocol Documentation

- [PROTOCOL.md](PROTOCOL.md) — Complete wire-level specification for HF (`BebirdTube`), ML (`BlackBee`), BLE GATT provisioning, battery curves, gyro math, and the full 38-model catalog.
- [APP_INTERACTION.md](APP_INTERACTION.md) — End-to-end Android connection lifecycle, `ConnectAndScanEntity` state machine, startup ordering, and exact timeouts/watchdogs extracted from the reference app.

## Quick Start

### Prerequisites

- Rust toolchain (edition 2024)
- [`just`](https://github.com/casey/just) (optional task runner)

### Desktop

```bash
just run          # or: cargo run
just test         # or: cargo test
just lint         # cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

### Android

1. Install Android build tooling:

   ```bash
   just android-setup   # installs cargo-apk and aarch64-linux-android target
   ```

2. Ensure your Android SDK & NDK are configured. If you need project-local overrides (without touching your global shell environment), create a gitignored `.env` file in the repo root (loaded automatically by `justfile`):

   ```dotenv
   ANDROID_HOME=/path/to/android/sdk
   ANDROID_NDK_ROOT=/path/to/android/sdk/ndk/<version>
   ```

   `build.rs` uses `javac` and Android build-tools `d8` (from `$ANDROID_HOME/build-tools`) to compile `android/BebirdWifiHelper.java` into an embedded DEX loaded at runtime.

3. Build, install, and launch on a connected device:

   ```bash
   just android-build            # debug APK -> target/debug/apk/bebird_rs.apk
   just android-build-release    # release APK -> target/release/apk/bebird_rs.apk
   just android-install          # build debug + adb install -r + launch
   just android-install-release  # build release + adb install -r + launch
   just android-logcat           # stream app logcat (handles multi-user / work-profile UIDs)
   ```

## Troubleshooting (Android)

- **Camera discovered, but battery/video times out while a VPN is active**:
  If you run an always-on or split-tunnel VPN (such as WireGuard / WG Tunnel) whose `AllowedIPs` includes `192.168.0.0/16` (or `0.0.0.0/0`) with `bypassable=false`, Android's VPN routing rule takes precedence over `ConnectivityManager.bindProcessToNetwork()`. Subnet broadcast discovery (`192.168.5.255`) still hits the kernel `local` table and succeeds, while unicast packets to `192.168.5.1` get routed into `tun0`.
  **Fix**: Exclude **bebird-rs** (`io.github.andrewrabert.bebird`) in your VPN's app split-tunneling settings, or exclude `192.168.5.0/24` / `192.168.10.0/24` from `AllowedIPs`.

## Project Layout

```text
├── PROTOCOL.md                   # Wire protocol & 38-model specification
├── APP_INTERACTION.md            # Reference app lifecycle & timeout reference
├── assets/                       # App icon & Android adaptive icon source SVGs
├── android/
│   ├── BebirdWifiHelper.java     # Android 10+ WifiNetworkSpecifier + keep-screen-on helper
│   └── res/                      # Android adaptive icon XML, layers & legacy mipmaps
├── build.rs                      # Compiles BebirdWifiHelper.java -> embedded DEX via d8
├── justfile                      # Desktop & Android build/install/test recipes
└── src/
    ├── lib.rs / main.rs          # Desktop & Android NativeActivity entry points
    ├── android.rs                # JNI bridge (safe areas, Wi-Fi locks, P2P network helper)
    ├── app.rs                    # egui UI, floating HUD, gyro smoother, full-window renderer
    ├── session.rs                # Background control, video, and sensor actor threads
    ├── media.rs                  # JPEG decoding, snapshot saving, RIFF MJPEG AVI writer
    └── protocol/
        ├── mod.rs                # Lenient BoardInfo parser, shared types, battery curves
        ├── models.rs             # Full 38-model Bebird hardware catalog
        ├── hf.rs                 # Family 2 (BebirdTube / Beken) client & stream loops
        ├── ml.rs                 # Family 1 (BlackBee / ML) client, gyro & stream loops
        ├── discovery.rs          # Active broadcast/unicast scan & passive UDP listeners
        ├── ble.rs                # BLE GATT provisioning chunk encoder/decoder
        └── mock.rs               # Test-only loopback HF & ML mock cameras
```
