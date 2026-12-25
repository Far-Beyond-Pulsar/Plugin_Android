//! The `pulsar.platform_android` plugin: Android as a build target.
//!
//! The work is `platform_android_api`: SDK and NDK checks and build settings,
//! packaging the build as an APK (`cargo-apk`), `adb` devices and installing.
//! The project settings of Android apps (`project.android`) register here.

use pulsar_platforms::{PlatformFamily, PlatformSupport, TargetPlatform};

pulsar_plugins::installed!("pulsar-plugin.toml", build);

pub fn build(p: &mut pulsar_plugins::PluginBuilder) {
    // Text registered in English, translated where shown (`locales/`).
    platform_android_api::register_translations(p);
    p.add(pulsar_plugins::PluginIcon {
        origin: p.origin(),
        format: pulsar_plugins::IconFormat::Svg,
        bytes: include_bytes!("../icon.svg"),
    });
    p.add(pulsar_settings::project::ProjectSettingsRegistration {
        origin: p.origin(),
        name: "android.settings",
        register: platform_android_api::settings::register,
    });
    p.add(PlatformSupport {
        origin: p.origin(),
        id: "android",
        label: "Android",
        handles,
        requirements: platform_android_api::sdk::requirements,
        build_settings: platform_android_api::sdk::build_settings,
        devices: Some(|| Box::pin(platform_android_api::devices::scan())),
        prepare: Some(platform_android_api::entry::prepare),
        package: Some(|request| Box::pin(platform_android_api::apk::package(request))),
        ship: Some(|shipment| Box::pin(platform_android_api::ship::ship(shipment))),
    });
}

fn handles(platform: TargetPlatform) -> bool {
    platform.family() == PlatformFamily::Android
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_handles_android_and_nothing_else() {
        assert!(handles(TargetPlatform::AndroidAarch64));
        assert!(handles(TargetPlatform::AndroidX86_64));
        assert!(!handles(TargetPlatform::MetaQuest));
        assert!(!handles(TargetPlatform::IosAarch64));
    }

    /// What this machine has, for a check by hand:
    /// `cargo test -p platform_android_plugin -- --ignored --nocapture`.
    #[test]
    #[ignore = "depends on this machine's SDK and what is plugged in"]
    fn this_machine() {
        println!(
            "{:#?}",
            smol::block_on(platform_android_api::devices::scan())
        );
        let context = pulsar_platforms::TargetContext {
            platform: TargetPlatform::AndroidAarch64,
            project_root: std::path::Path::new("."),
        };
        println!("{:#?}", platform_android_api::sdk::requirements(&context));
        println!("{:#?}", platform_android_api::sdk::build_settings(&context));
    }
}

#[cfg(feature = "dll")]
plugin_editor_api::export_library_plugin!();
