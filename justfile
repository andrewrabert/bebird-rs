set default-list := true
set dotenv-load
set dotenv-override

default:
    @just --list

# Run the app on the desktop
run:
    cargo run

# Build the desktop release binary
build:
    cargo build --release

# Install Android build prerequisites
android-setup:
    cargo install cargo-apk
    rustup target add aarch64-linux-android

# Regenerate Android adaptive & legacy launcher icons from assets/icon*.svg
android-icons:
    rsvg-convert -w 432 -h 432 assets/icon-adaptive-bg.svg   -o android/res/drawable-xxxhdpi/ic_launcher_background.png
    rsvg-convert -w 432 -h 432 assets/icon-adaptive-fg.svg   -o android/res/drawable-xxxhdpi/ic_launcher_foreground.png
    rsvg-convert -w 432 -h 432 assets/icon-adaptive-mono.svg -o android/res/drawable-xxxhdpi/ic_launcher_monochrome.png
    rsvg-convert -w 48  -h 48  assets/icon.svg -o android/res/mipmap-mdpi/ic_launcher.png
    rsvg-convert -w 72  -h 72  assets/icon.svg -o android/res/mipmap-hdpi/ic_launcher.png
    rsvg-convert -w 96  -h 96  assets/icon.svg -o android/res/mipmap-xhdpi/ic_launcher.png
    rsvg-convert -w 144 -h 144 assets/icon.svg -o android/res/mipmap-xxhdpi/ic_launcher.png
    rsvg-convert -w 192 -h 192 assets/icon.svg -o android/res/mipmap-xxxhdpi/ic_launcher.png

# Build the Android debug APK
android-build:
    cargo apk build --lib

# Build the Android release APK
android-build-release:
    cargo apk build --lib --release

# Build, install, and launch the debug APK on a connected Android device or emulator
android-install: android-build
    adb install -r target/debug/apk/bebird_rs.apk
    adb shell am force-stop io.github.andrewrabert.bebird
    adb shell am start -n io.github.andrewrabert.bebird/android.app.NativeActivity

# Build, install, and launch the release APK on a connected Android device or emulator
android-install-release: android-build-release
    adb install -r target/release/apk/bebird_rs.apk
    adb shell am force-stop io.github.andrewrabert.bebird
    adb shell am start -n io.github.andrewrabert.bebird/android.app.NativeActivity

# Stream logcat for the installed Android app (handles multi-user / work-profile UIDs)
android-logcat:
    #!/usr/bin/env bash
    set -euo pipefail
    uid="$(adb shell pm list packages -U --user 0 io.github.andrewrabert.bebird | sed -n 's/.*uid:\([0-9]*\).*/\1/p' | head -n1)"
    exec adb logcat --uid="$uid"

# Format and lint
lint:
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings

fmt:
    cargo fmt

# Run unit and integration tests
[positional-arguments]
test *args:
    cargo test "$@"
