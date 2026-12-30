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

# Build the Android debug APK
android-build:
    cargo apk build --lib

# Build the Android release APK
android-build-release:
    cargo apk build --lib --release

# Build, install, and launch on a connected Android device or emulator
android-install:
    cargo apk build --lib
    adb install -r target/debug/apk/bebird_rs.apk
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
