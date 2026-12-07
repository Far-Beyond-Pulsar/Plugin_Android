//! The project settings of Android apps (`project.android`), for every platform
//! packaged as one.

use engine_state::settings::{
    ConfigManager, ConfigValue, DropdownOption, FieldType, NamespaceSchema, SchemaEntry, Validator,
    global_config,
};

const NAMESPACE: &str = "project";
pub const OWNER: &str = "android";

const CONTENT_LOCATION: &str = "content_location";
const PACKAGE_LIMIT_MB: &str = "content_in_package_limit_mb";
const PACKAGE_ID: &str = "package_id";
const APP_LABEL: &str = "app_label";
const ORIENTATION: &str = "orientation";
const TARGET_SDK: &str = "target_sdk";
const ICON: &str = "icon";
const NEWEST_SDK: i64 = 99;

const DEFAULT_LIMIT_MB: i64 = 2048;
/// An `.apk` is a zip archive without the 64-bit extension.
pub const LARGEST_PACKAGE_MB: i64 = 4000;

const ORIENTATIONS: [(&str, &str); 3] = [
    ("Landscape", "sensorLandscape"),
    ("Portrait", "sensorPortrait"),
    ("Follow the device", "fullSensor"),
];

/// Where a packaged game's content goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentLocation {
    /// Inside the package when it fits under the limit, else beside it.
    #[default]
    Auto,
    /// Inside the package; the game unpacks it on first start.
    InPackage,
    /// Copied into the app's folder on the device when it is installed.
    Beside,
}

impl ContentLocation {
    fn value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::InPackage => "in_package",
            Self::Beside => "beside",
        }
    }

    fn from_value(value: &str) -> Self {
        [Self::InPackage, Self::Beside]
            .into_iter()
            .find(|location| location.value() == value)
            .unwrap_or_default()
    }
}

/// What the project says about its Android app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidSettings {
    pub content_location: ContentLocation,
    /// The most content, in bytes, [`ContentLocation::Auto`] puts inside.
    pub package_limit: u64,
    /// Empty: the manifest's own, else one made from the game's name.
    pub package_id: String,
    /// Empty: the manifest's own, else the game's name.
    pub app_label: String,
    pub orientation: String,
    /// The API level the app targets. `None`: the manifest's, else
    /// `cargo-apk`'s (30).
    pub target_sdk: Option<u32>,
    /// A PNG, relative to the project; empty: the manifest's icon, if any.
    pub icon: String,
}

impl Default for AndroidSettings {
    fn default() -> Self {
        Self {
            content_location: ContentLocation::Auto,
            package_limit: DEFAULT_LIMIT_MB as u64 * 1024 * 1024,
            package_id: String::new(),
            app_label: String::new(),
            orientation: ORIENTATIONS[0].1.to_owned(),
            target_sdk: None,
            icon: String::new(),
        }
    }
}

impl AndroidSettings {
    /// The open project's settings; the defaults for what it does not say.
    pub fn from_project() -> Self {
        Self::from_config(global_config())
    }

    fn from_config(config: &ConfigManager) -> Self {
        let defaults = Self::default();
        let text = |key: &str| {
            config
                .get(NAMESPACE, OWNER, key)
                .ok()
                .and_then(|value| value.as_str().ok().map(str::to_owned))
        };
        let limit = config
            .get(NAMESPACE, OWNER, PACKAGE_LIMIT_MB)
            .ok()
            .and_then(|value| value.as_int().ok())
            .map(|mb| mb.clamp(0, LARGEST_PACKAGE_MB) as u64 * 1024 * 1024);
        Self {
            content_location: text(CONTENT_LOCATION)
                .map(|value| ContentLocation::from_value(&value))
                .unwrap_or(defaults.content_location),
            package_limit: limit.unwrap_or(defaults.package_limit),
            package_id: text(PACKAGE_ID).unwrap_or_default().trim().to_owned(),
            app_label: text(APP_LABEL).unwrap_or_default().trim().to_owned(),
            orientation: text(ORIENTATION).unwrap_or(defaults.orientation),
            target_sdk: config
                .get(NAMESPACE, OWNER, TARGET_SDK)
                .ok()
                .and_then(|value| value.as_int().ok())
                .filter(|level| (1..=NEWEST_SDK).contains(level))
                .map(|level| level as u32),
            icon: text(ICON).unwrap_or_default().trim().to_owned(),
        }
    }
}

/// Register `project.android` (the Android plugin's root submits it).
pub fn register(config: &'static ConfigManager) {
    let text = |description: &str, label: &str, placeholder: &str| {
        SchemaEntry::new(description.to_owned(), ConfigValue::String(String::new()))
            .label(label)
            .page("App")
            .field_type(FieldType::TextInput {
                placeholder: Some(placeholder.to_owned()),
                multiline: false,
            })
    };
    let dropdown = |description: &str, label: &str, page: &str, options: &[(&str, &str)]| {
        SchemaEntry::new(description.to_owned(), options[0].1)
            .label(label)
            .page(page)
            .field_type(FieldType::Dropdown {
                options: options
                    .iter()
                    .map(|(label, value)| DropdownOption::new(*label, *value))
                    .collect(),
            })
            .validator(Validator::StringOneOf(
                options
                    .iter()
                    .map(|(_, value)| (*value).to_owned())
                    .collect(),
            ))
    };
    let schema = NamespaceSchema::new("Android", "How the game is packaged as an Android app")
        .setting(
            CONTENT_LOCATION,
            dropdown(
                "Where the packed content goes. Inside the APK, the game unpacks it on its \
                 first start (it then takes its space twice on the device). Beside it, \
                 installing from the editor copies it to the device, and the APK alone does \
                 not run",
                "Content Location",
                "Content",
                &[
                    ("Automatic", ContentLocation::Auto.value()),
                    ("Inside the APK", ContentLocation::InPackage.value()),
                    ("Beside the APK", ContentLocation::Beside.value()),
                ],
            ),
        )
        .setting(
            PACKAGE_LIMIT_MB,
            SchemaEntry::new(
                "With an automatic location: the most content, in MiB, that goes inside the APK",
                DEFAULT_LIMIT_MB,
            )
            .label("Largest Content Inside the APK (MiB)")
            .page("Content")
            .field_type(FieldType::NumberInput {
                min: Some(0.0),
                max: Some(LARGEST_PACKAGE_MB as f64),
                step: Some(64.0),
            })
            .validator(Validator::int_range(0, LARGEST_PACKAGE_MB)),
        )
        .setting(
            PACKAGE_ID,
            text(
                "The app's id on devices and stores. Empty: the one in \
                 [package.metadata.android], else one made from the game's name",
                "Package Id",
                "com.studio.game",
            ),
        )
        .setting(
            APP_LABEL,
            text(
                "The name shown under the app's icon. Empty: the game's name",
                "App Name",
                "My Game",
            ),
        )
        .setting(
            ORIENTATION,
            dropdown(
                "How the screen is turned while the game runs",
                "Orientation",
                "App",
                &ORIENTATIONS,
            ),
        )
        .setting(
            ICON,
            text(
                "The app's icon, a square PNG (192 pixels or more) relative to the project. \
                 Empty: the one in [package.metadata.android], else Android's own",
                "Icon",
                "icons/app.png",
            ),
        )
        .setting(
            TARGET_SDK,
            SchemaEntry::new(
                "The Android API level the app targets; app stores ask for a recent one (35), \
                 whose SDK platform has to be installed. From Android 15, targeting 35 draws \
                 the game under the system bars. 0: the one in [package.metadata.android], \
                 else 30",
                0_i64,
            )
            .label("Target SDK")
            .page("App")
            .field_type(FieldType::NumberInput {
                min: Some(0.0),
                max: Some(NEWEST_SDK as f64),
                step: Some(1.0),
            })
            .validator(Validator::int_range(0, NEWEST_SDK)),
        );
    let _ = config.register(NAMESPACE, OWNER, schema);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schemas_defaults_are_the_settings_defaults() {
        let config: &'static ConfigManager = Box::leak(Box::new(ConfigManager::new()));
        assert_eq!(
            AndroidSettings::from_config(config),
            AndroidSettings::default()
        );
        register(config);
        assert_eq!(
            AndroidSettings::from_config(config),
            AndroidSettings::default()
        );
    }

    #[test]
    fn every_location_reads_back() {
        for location in [
            ContentLocation::Auto,
            ContentLocation::InPackage,
            ContentLocation::Beside,
        ] {
            assert_eq!(ContentLocation::from_value(location.value()), location);
        }
    }
}
