# Android

Build your Pulsar game for Android phones and tablets. The plugin checks your Android SDK and NDK, adds the Android build settings, finds connected devices, packages the game as an APK and installs it.

## Getting started

1. Open your project in the Pulsar editor.
2. Open the arrow beside the build button, choose **Edit Configurations...** and select the Android platform.
3. Connect a device that `adb` can see, then build and run.

## What you need

- [Pulsar-Native](https://github.com/Far-Beyond-Pulsar/Pulsar-Native). The plugin comes with its source (`plugins/vendor/platform_android`), so there is nothing else to download. It is on by default. To turn it off for a project, add `"pulsar.platform_android" = false` under `[plugins]` in the project's `Pulsar.toml`.
- The Android SDK and NDK. Android Studio installs both; set `ANDROID_HOME` or `ANDROID_NDK_HOME` if they are somewhere else.
- A Java Development Kit (Android Studio brings one, or set `JAVA_HOME`).
- `cargo-apk` (`cargo install cargo-apk`) and the Rust target for the device.
- The build requirements in the editor name whatever is missing.

Android ARM64 support is a **preview**: it is written, but has not been verified from end to end.

The Android robot is reproduced or modified from work created and shared by Google and used according to terms described in the Creative Commons 3.0 Attribution License.

## For developers

`pulsar.platform_android` is a target platform plugin. Pulsar-Native vendors this repository as a git submodule at `plugins/vendor/platform_android`. It builds only inside a Pulsar-Native checkout.
