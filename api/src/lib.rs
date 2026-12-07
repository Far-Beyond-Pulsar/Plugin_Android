//! What targeting an Android device takes, for the plugins whose targets are
//! Android: the Android plugin itself and platforms built on it (Meta Quest).
//!
//! [`sdk`] finds the SDK, NDK, JDK and `cargo-apk`, checks what a build needs
//! and tells Cargo where the NDK's compilers and linker are; [`entry`] makes the
//! package Cargo builds, with Android's entry point; [`apk`] packages that build
//! as the project's [`settings`] say; [`devices`] lists what `adb` sees;
//! [`ship`] installs the package and starts it.

pub mod apk;
pub mod devices;
pub mod entry;
mod game;
pub mod sdk;
pub mod settings;
pub mod ship;
