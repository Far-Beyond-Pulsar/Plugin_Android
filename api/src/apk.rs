//! Packaging a built game into a signed `.apk`, with `cargo-apk`.
//!
//! `cargo-apk` wraps the game's library in a `NativeActivity` app. It reads
//! everything it is told from `[package.metadata.android]`, so packaging adds
//! what the build and the project settings say to the manifest that was built,
//! the one [`crate::entry`] had made; the project's is not touched. It runs Cargo
//! itself, with the compiler
//! settings the build already used ([`crate::sdk::build_settings`]), so
//! nothing compiles twice.
//!
//! It finds the libraries the game loads only in Cargo's output and the NDK,
//! and only warns about one it misses: the Rust standard library is handed to
//! it, and the finished package is checked for every library.
//!
//! Content goes inside the package, with an index the game unpacks it by
//! ([`pulsar_content::bundle`]), or stays beside it for [`crate::ship`] to copy
//! to the device ([`PackageNotes`]).

// The real disk, not a project provider: see architecture/std-fs-allowed.txt.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pulsar_content::bundle::{BUNDLE_INDEX_FILE, BundleFile, BundleIndex};
use pulsar_content::{CONTENT_DIR_NAME, TOC_FILE_NAME};
use pulsar_platforms::entry::IMPLEMENTATION_LIBRARIES;
use pulsar_platforms::{
    BuildProfile, DeviceUse, PackageRequest, TargetContext, TargetPlatform, device_uses, tool,
};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::sdk;
use crate::settings::{AndroidSettings, ContentLocation, LARGEST_PACKAGE_MB};

const SO_PREFIX: &str = "lib";
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// Compressing gigabytes of content into a package takes this long and more.
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// The password of the key every Android tool signs debug builds with.
const DEBUG_PASSWORD: &str = "android";
/// Where an app's icon goes among its resources.
const ICON_RESOURCE: &str = "mipmap-xxxhdpi/ic_launcher.png";
/// Where licence notices go among a package's assets.
const NOTICES_DIR: &str = "licences";

/// What installing a package needs besides the package, written next to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageNotes {
    pub package_id: String,
    /// A content folder to copy into the app's files on the device.
    pub content: Option<PathBuf>,
    /// What to tell the user when the game is started from the editor.
    #[serde(default)]
    pub launch_warning: Option<String>,
}

/// What a platform built on Android adds to the package.
#[derive(Debug, Default)]
pub struct PackageExtras {
    /// Native libraries the package carries besides those the game needs, such
    /// as one it loads by name while it runs. What they need goes in with
    /// them.
    pub libraries: Vec<PathBuf>,
    /// Licence notices the package carries in `assets/licences/`, each as its
    /// file name and text.
    pub notices: Vec<(String, String)>,
    /// Change `[package.metadata.android]`, what `cargo-apk` is told, after
    /// Android's own settings are in it.
    pub manifest: Option<fn(&mut Table)>,
    /// [`PackageNotes::launch_warning`].
    pub launch_warning: Option<String>,
}

impl PackageNotes {
    pub fn path(package: &Path) -> PathBuf {
        let mut name = package.as_os_str().to_owned();
        name.push(".json");
        name.into()
    }
}

/// The ABI folder `platform`'s libraries go in.
fn abi(platform: TargetPlatform) -> Option<&'static str> {
    match platform {
        TargetPlatform::AndroidAarch64 | TargetPlatform::MetaQuest => Some("arm64-v8a"),
        TargetPlatform::AndroidArmv7 => Some("armeabi-v7a"),
        TargetPlatform::AndroidX86_64 => Some("x86_64"),
        TargetPlatform::AndroidI686 => Some("x86"),
        _ => None,
    }
}

/// Package `request`'s build. The error is what to show the user.
pub async fn package(request: PackageRequest) -> Result<PathBuf, String> {
    package_with(request, PackageExtras::default()).await
}

/// [`package`], with what the platform adds.
pub async fn package_with(
    request: PackageRequest,
    extras: PackageExtras,
) -> Result<PathBuf, String> {
    let settings = AndroidSettings::from_project();
    let platform = request.platform;
    let (Some(abi), Some(triple)) = (abi(platform), platform.triple()) else {
        return Err(format!("{} is not an Android target", platform.label()));
    };
    let tools = Tools::find(&request)?;
    let library = game_library(&request)?;
    let name = request.game.name.clone();
    if request.output_dir.exists() {
        remove(&request.output_dir)?;
    }
    create(&request.output_dir)?;

    tools.check_entry_point(&library, platform).await?;
    let libraries = tools
        .libraries(&request, triple, &library, &extras.libraries)
        .await?;
    let runtime = request.output_dir.join("runtime_libs");
    let abi_folder = runtime.join(abi);
    create(&abi_folder)?;
    for library in &libraries.outside_the_build {
        let file = library.file_name().unwrap_or_default();
        copy(library, &abi_folder.join(file))?;
    }

    let manifest = request
        .manifest
        .clone()
        .ok_or("the build was not prepared for Android")?;
    let original = std::fs::read_to_string(&manifest)
        .map_err(|error| format!("{}: {error}", manifest.display()))?;
    let mut document: Table =
        toml::from_str(&original).map_err(|error| format!("{}: {error}", manifest.display()))?;
    let user = metadata(&mut document).clone();
    let package_id = package_id(&settings, &user, &name);

    let mut content = place_content(&request, &settings, &user)?;
    if !extras.notices.is_empty() {
        let assets = content.assets.as_deref();
        let assets = add_notices(&request.output_dir, assets, &extras.notices)?;
        content.assets = Some(assets);
    }
    describe(
        metadata(&mut document),
        &settings,
        &package_id,
        &name,
        &runtime,
        content.assets.as_deref(),
    );
    ask_for(
        metadata(&mut document),
        device_uses(&request.project_root).into_keys(),
    );
    if let Some(change) = extras.manifest {
        change(metadata(&mut document));
    }
    let own = user
        .get("resources")
        .and_then(Value::as_str)
        .map(|folder| request.project_root.join(folder));
    if !settings.icon.is_empty() {
        let icon = request.project_root.join(&settings.icon);
        let resources = request.output_dir.join("res");
        give_icon(metadata(&mut document), &icon, own.as_deref(), &resources)?;
    }
    if let Some(level) = settings.target_sdk {
        tools.check_platform(level)?;
        target(metadata(&mut document), level);
    }

    let signing = signing(&request, &tools).await?;
    let mut args = vec!["apk".to_owned(), "build".to_owned(), "--lib".to_owned()];
    args.extend(without_packages(&request.cargo_args));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut env: Vec<(String, String)> = sdk::build_settings(&TargetContext {
        platform,
        project_root: &request.project_root,
    })?
    .env;
    // `cargo-apk` adds these flags itself, to the ones it inherits.
    env.retain(|(name, _)| name != "CARGO_ENCODED_RUSTFLAGS");
    env.extend(
        request
            .profile
            .cargo_env()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    env.extend(signing);

    let written = toml::to_string(&document).map_err(|error| error.to_string())?;
    std::fs::write(&manifest, written)
        .map_err(|error| format!("{}: {error}", manifest.display()))?;
    let said = tool::run_with(&request.project_root, &env, "cargo", &args, PACKAGE_TIMEOUT).await;
    let said = said.map_err(|error| match error {
        tool::ToolError::Missing => "cargo was not found".to_owned(),
        tool::ToolError::Failed(why) => why,
    })?;
    if !said.success {
        return Err(format!("cargo apk failed:\n{}", tail(&said.stderr, 40)));
    }

    // `cargo apk` leaves its packages under the profile, not the target.
    let target = request
        .build_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("the build folder has no target directory")?;
    let profile = request.build_dir.file_name().unwrap_or_default();
    let made = target.join(profile).join("apk").join(format!("{name}.apk"));
    if !made.is_file() {
        return Err(format!(
            "cargo apk reported success but left no {}:\n{}",
            made.display(),
            tail(&said.stderr, 40)
        ));
    }
    let apk = request.output_dir.join(format!("{name}.apk"));
    std::fs::rename(&made, &apk).map_err(|error| format!("{}: {error}", apk.display()))?;
    let _ = std::fs::remove_file(made.with_file_name(format!("{name}-unaligned.apk")));

    let mut expected: Vec<String> = libraries
        .all
        .iter()
        .map(|library| format!("lib/{abi}/{library}"))
        .collect();
    expected.extend(
        extras
            .notices
            .iter()
            .map(|(name, _)| format!("assets/{NOTICES_DIR}/{name}")),
    );
    if let Some(index) = &content.index {
        expected.push(format!("assets/{BUNDLE_INDEX_FILE}"));
        expected.extend(
            index
                .files
                .iter()
                .map(|file| format!("assets/{CONTENT_DIR_NAME}/{}", file.path)),
        );
    }
    tools.check_contents(&apk, &expected).await?;
    // With the content beside the package, this can be the project's own
    // assets folder: only one that packaging made is removed.
    if let Some(assets) = &content.assets
        && assets.starts_with(&request.output_dir)
    {
        remove(assets)?;
    }

    let notes = PackageNotes {
        package_id,
        content: content.beside,
        launch_warning: extras.launch_warning,
    };
    let notes = serde_json::to_vec_pretty(&notes).map_err(|error| error.to_string())?;
    let path = PackageNotes::path(&apk);
    std::fs::write(&path, notes).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(apk)
}

/// The game's library: what an app loads.
fn game_library(request: &PackageRequest) -> Result<PathBuf, String> {
    let library = request
        .game
        .library
        .as_ref()
        .filter(|library| library.crate_types.iter().any(|kind| kind == "cdylib"))
        .ok_or("An Android app loads the game as a library, and this build made none")?;
    let file = format!("{SO_PREFIX}{}.so", library.name.replace('-', "_"));
    let path = request.build_dir.join(&file);
    if !path.is_file() {
        return Err(format!("The build left no {}", path.display()));
    }
    Ok(path)
}

struct Tools {
    sdk: PathBuf,
    readelf: PathBuf,
    system: PathBuf,
    aapt: PathBuf,
    jdk: PathBuf,
}

/// The libraries a game loads that the package has to carry.
struct Libraries {
    /// Their file names, the game's own included.
    all: BTreeSet<String>,
    /// Those `cargo-apk` does not find by itself.
    outside_the_build: Vec<PathBuf>,
}

impl Tools {
    fn find(request: &PackageRequest) -> Result<Self, String> {
        let sdk = sdk::sdk().ok_or("the Android SDK was not found")?;
        let ndk = sdk::current_ndk().ok_or("the Android NDK was not found")?;
        let build_tools =
            sdk::build_tools(&sdk).ok_or("the Android SDK has no build tools installed")?;
        Ok(Self {
            readelf: sdk::ndk_bin(&ndk)
                .join(format!("llvm-readelf{}", std::env::consts::EXE_SUFFIX)),
            system: sdk::system_libraries(&ndk, request.platform)
                .ok_or("the NDK has no system libraries for this target")?,
            aapt: build_tools.join(format!("aapt{}", std::env::consts::EXE_SUFFIX)),
            jdk: sdk::jdk().ok_or("no JDK was found")?,
            sdk,
        })
    }

    async fn readelf(&self, option: &str, library: &Path) -> Result<String, String> {
        let path = library.to_string_lossy().into_owned();
        tool::run_ok(&self.readelf, &[option, "--wide", &path], QUERY_TIMEOUT)
            .await
            .map_err(|failure| failure.to_string())
    }

    /// That the SDK holds the platform an app targeting `level` is made with.
    fn check_platform(&self, level: u32) -> Result<(), String> {
        let jar = self
            .sdk
            .join(format!("platforms/android-{level}/android.jar"));
        if jar.is_file() {
            return Ok(());
        }
        Err(format!(
            "The app targets Android API {level}, whose SDK platform is not installed: add \
             \"platforms;android-{level}\" in the SDK Manager, or change Project Settings, \
             Android, Target SDK"
        ))
    }

    async fn check_entry_point(
        &self,
        library: &Path,
        platform: TargetPlatform,
    ) -> Result<(), String> {
        let symbols = self.readelf("--dyn-syms", library).await?;
        if symbols
            .lines()
            .any(|line| line.split_whitespace().last() == Some("android_main"))
        {
            return Ok(());
        }
        Err(no_entry_point(library, platform))
    }

    /// Every library the game loads, followed from the game's own, apart from
    /// the ones every device has.
    async fn libraries(
        &self,
        request: &PackageRequest,
        triple: &str,
        game: &Path,
        extra: &[PathBuf],
    ) -> Result<Libraries, String> {
        let rust = tool::run_in(
            &request.project_root,
            "rustc",
            &["--print", "target-libdir", "--target", triple],
            QUERY_TIMEOUT,
        )
        .await
        .map_err(|error| format!("rustc: {error:?}"))?;
        if !rust.success {
            return Err(format!("rustc: {}", rust.stderr.trim()));
        }
        let rust = PathBuf::from(rust.stdout.trim());
        let built = [request.build_dir.join("deps"), request.build_dir.clone()];
        let mut all = BTreeSet::new();
        let mut outside_the_build = Vec::new();
        let mut waiting = vec![game.to_path_buf()];
        // Loaded by name while the game runs, so nothing says it needs them.
        for name in IMPLEMENTATION_LIBRARIES {
            let file = format!("{SO_PREFIX}{name}.so");
            let found = built
                .iter()
                .map(|folder| folder.join(&file))
                .find(|path| path.is_file())
                .ok_or_else(|| format!("The build left no {file}, which the game loads"))?;
            outside_the_build.push(found.clone());
            waiting.push(found);
        }
        for library in extra {
            outside_the_build.push(library.clone());
            waiting.push(library.clone());
        }
        while let Some(library) = waiting.pop() {
            let file = library
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !all.insert(file) {
                continue;
            }
            for needed in needed(&self.readelf("--dynamic", &library).await?) {
                if all.contains(&needed) || self.system.join(&needed).is_file() {
                    continue;
                }
                let in_build = built.iter().map(|f| f.join(&needed)).find(|f| f.is_file());
                // The NDK's C++ runtime, which a library not built here may
                // be linked against: beside the system's libraries, not among
                // them.
                let cxx = (needed == "libc++_shared.so" && in_build.is_none())
                    .then(|| self.system.parent().map(|folder| folder.join(&needed)))
                    .flatten()
                    .filter(|path| path.is_file());
                if let Some(cxx) = &cxx {
                    outside_the_build.push(cxx.clone());
                }
                let found = match in_build.or(cxx) {
                    Some(found) => found,
                    None => {
                        let found = rust.join(&needed);
                        if !found.is_file() {
                            return Err(format!(
                                "{needed}, which {} loads, is neither in the build, in the \
                                 Rust toolchain nor on every device",
                                library.display()
                            ));
                        }
                        outside_the_build.push(found.clone());
                        found
                    }
                };
                waiting.push(found);
            }
        }
        outside_the_build.sort();
        outside_the_build.dedup();
        Ok(Libraries {
            all,
            outside_the_build,
        })
    }

    async fn check_contents(&self, apk: &Path, expected: &[String]) -> Result<(), String> {
        let path = apk.to_string_lossy().into_owned();
        let listing = tool::run_ok(&self.aapt, &["list", &path], QUERY_TIMEOUT)
            .await
            .map_err(|failure| failure.to_string())?;
        let held: BTreeSet<&str> = listing.lines().map(str::trim).collect();
        let missing: Vec<&str> = expected
            .iter()
            .map(String::as_str)
            .filter(|entry| !held.contains(entry))
            .take(10)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(format!(
            "{} lacks what the game needs: {}",
            apk.display(),
            missing.join(", ")
        ))
    }
}

/// What to say of a game library without `android_main`: the entry file the
/// user may own is in the folder of the platform built for.
fn no_entry_point(library: &Path, platform: TargetPlatform) -> String {
    let folder = match platform {
        TargetPlatform::MetaQuest => "quest",
        _ => "android",
    };
    format!(
        "{} has no android_main, so an app could not start it. If the project keeps its own \
         platforms/{folder}/pmain.rs, that has to define it",
        library.display()
    )
}

/// `args` without the packages they name: `cargo-apk` takes the one it packages
/// from the manifest.
fn without_packages(args: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--package" || arg == "-p" {
            args.next();
        } else {
            kept.push(arg.clone());
        }
    }
    kept
}

/// The libraries `llvm-readelf --dynamic` says are needed.
fn needed(dynamic: &str) -> Vec<String> {
    dynamic
        .lines()
        .filter(|line| line.contains("(NEEDED)"))
        .filter_map(|line| Some(line.split_once('[')?.1.split_once(']')?.0.to_owned()))
        .collect()
}

/// `[package.metadata.android]` of `manifest`, made when it has none.
fn metadata(manifest: &mut Table) -> &mut Table {
    ["package", "metadata", "android"]
        .into_iter()
        .fold(manifest, |table, key| {
            let entry = table
                .entry(key)
                .or_insert_with(|| Value::Table(Table::new()));
            if !entry.is_table() {
                *entry = Value::Table(Table::new());
            }
            match entry {
                Value::Table(table) => table,
                _ => unreachable!("made a table above"),
            }
        })
}

/// The app's id: the project setting's, the manifest's, else one made from the
/// game's name.
fn package_id(settings: &AndroidSettings, manifest: &Table, name: &str) -> String {
    if !settings.package_id.is_empty() {
        return settings.package_id.clone();
    }
    if let Some(id) = manifest.get("package").and_then(Value::as_str) {
        return id.to_owned();
    }
    let part: String = name
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c.to_ascii_lowercase(),
            _ => '_',
        })
        .collect();
    // A part of an id starts with a letter.
    match part.chars().next() {
        Some(first) if first.is_ascii_alphabetic() => format!("com.pulsar.{part}"),
        _ => format!("com.pulsar.game_{part}"),
    }
}

/// The table at `key`, made when there is none.
fn table<'a>(parent: &'a mut Table, key: &str) -> &'a mut Table {
    let entry = parent
        .entry(key)
        .or_insert_with(|| Value::Table(Table::new()));
    if !entry.is_table() {
        *entry = Value::Table(Table::new());
    }
    match entry {
        Value::Table(table) => table,
        _ => unreachable!("made a table above"),
    }
}

/// Tell `cargo-apk` what to make. What the manifest already says is kept, but
/// for the project settings that say otherwise and the folders packaging made.
fn describe(
    android: &mut Table,
    settings: &AndroidSettings,
    package_id: &str,
    name: &str,
    runtime_libs: &Path,
    assets: Option<&Path>,
) {
    let folder = |path: &Path| Value::String(path.to_string_lossy().into_owned());
    android.insert("package".into(), package_id.into());
    android.insert("apk_name".into(), name.into());
    android.insert("runtime_libs".into(), folder(runtime_libs));
    if let Some(assets) = assets {
        android.insert("assets".into(), folder(assets));
    }
    table(android, "sdk")
        .entry("min_sdk_version")
        .or_insert(Value::Integer(i64::from(sdk::MIN_SDK)));
    let application = table(android, "application");
    if !settings.app_label.is_empty() {
        application.insert("label".into(), settings.app_label.clone().into());
    }
    application.entry("label").or_insert_with(|| name.into());
    // The libraries are compressed in the package: Android has to unpack them.
    application.insert("extract_native_libs".into(), true.into());
    let activity = table(application, "activity");
    activity.insert("orientation".into(), settings.orientation.clone().into());
    // A change that is not listed here destroys the activity, and the game
    // with it.
    activity.entry("config_changes").or_insert_with(|| {
        "orientation|screenSize|screenLayout|smallestScreenSize|keyboard|keyboardHidden|\
         navigation|uiMode|density|fontScale"
            .into()
    });
}

/// Declare what the game `uses`. The game itself asks the player for it, when
/// it needs it first.
fn ask_for(android: &mut Table, uses: impl Iterator<Item = DeviceUse>) {
    for used in uses {
        let (permission, hardware) = match used {
            DeviceUse::Microphone => (
                "android.permission.RECORD_AUDIO",
                "android.hardware.microphone",
            ),
        };
        let permission = Table::from_iter([("name".to_owned(), permission.into())]);
        // Without this a store hides the game from devices that have none.
        let hardware = Table::from_iter([
            ("name".to_owned(), hardware.into()),
            ("required".to_owned(), false.into()),
        ]);
        add_named(android, "uses_permission", permission);
        add_named(android, "uses_feature", hardware);
    }
}

/// Add `item` to the list `key`, unless an entry with its `name` is there: the
/// project's own wins.
fn add_named(android: &mut Table, key: &str, item: Table) {
    let list = android
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(list) = list else {
        return;
    };
    let name = item.get("name");
    if !list.iter().any(|held| held.get("name") == name) {
        list.push(Value::Table(item));
    }
}

/// Make `icon` the app's, in a resources folder at `resources` that also holds
/// the project's `own`.
fn give_icon(
    android: &mut Table,
    icon: &Path,
    own: Option<&Path>,
    resources: &Path,
) -> Result<(), String> {
    if !icon.is_file()
        || !icon
            .extension()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("png"))
    {
        return Err(format!(
            "The app icon has to be a PNG: {} is not one (Project Settings, Android, Icon)",
            icon.display()
        ));
    }
    if let Some(own) = own {
        let mut theirs = Vec::new();
        list(own, own, &mut theirs)?;
        for file in theirs {
            link(&own.join(&file.path), &resources.join(&file.path))?;
        }
    }
    let made = resources.join(ICON_RESOURCE);
    if let Some(folder) = made.parent() {
        create(folder)?;
    }
    // Not through a link to a project file, which this would write over.
    if made.exists() {
        std::fs::remove_file(&made).map_err(|error| format!("{}: {error}", made.display()))?;
    }
    copy(icon, &made)?;
    android.insert(
        "resources".into(),
        Value::String(resources.to_string_lossy().into_owned()),
    );
    table(android, "application").insert("icon".into(), "@mipmap/ic_launcher".into());
    Ok(())
}

/// Have the app target API `level`.
fn target(android: &mut Table, level: u32) {
    table(android, "sdk").insert("target_sdk_version".into(), Value::Integer(level.into()));
    // From API 31 an activity something else starts has to say so.
    if level >= 31 {
        table(table(android, "application"), "activity")
            .entry("exported")
            .or_insert(Value::Boolean(true));
    }
}

struct Placed {
    /// The assets folder to package.
    assets: Option<PathBuf>,
    /// The index of the content inside the package.
    index: Option<BundleIndex>,
    /// The content to copy to the device instead.
    beside: Option<PathBuf>,
}

/// Decide where the content goes and, when it goes inside the package, lay out
/// the assets folder: the project's own assets, the content and its index.
fn place_content(
    request: &PackageRequest,
    settings: &AndroidSettings,
    manifest: &Table,
) -> Result<Placed, String> {
    let content = request
        .content_dir
        .as_ref()
        .filter(|dir| dir.is_dir())
        .ok_or(
            "The game has no content to package: turn on the configuration's \"Pack content\" step",
        )?;
    let mut files = Vec::new();
    list(content, content, &mut files)?;
    let size: u64 = files.iter().map(|file| file.size).sum();
    let inside = match settings.content_location {
        ContentLocation::InPackage => true,
        ContentLocation::Beside => false,
        ContentLocation::Auto => size <= settings.package_limit,
    };
    let megabytes = size / (1024 * 1024);
    if inside && megabytes > LARGEST_PACKAGE_MB as u64 {
        return Err(format!(
            "The content is {megabytes} MiB and an APK holds at most about {LARGEST_PACKAGE_MB}: \
             set Project Settings, Android, Content Location to \"Beside the APK\" or \"Automatic\""
        ));
    }
    tracing::info!(
        target: "package",
        "Content ({megabytes} MiB) goes {} the APK",
        if inside { "inside" } else { "beside" }
    );
    let own = manifest
        .get("assets")
        .and_then(Value::as_str)
        .map(|folder| request.project_root.join(folder));
    if !inside {
        return Ok(Placed {
            assets: own,
            index: None,
            beside: Some(content.clone()),
        });
    }
    let assets = request.output_dir.join("assets");
    if let Some(own) = own {
        let mut theirs = Vec::new();
        list(&own, &own, &mut theirs)?;
        for file in theirs {
            link(&own.join(&file.path), &assets.join(&file.path))?;
        }
    }
    for file in &files {
        link(
            &content.join(&file.path),
            &assets.join(CONTENT_DIR_NAME).join(&file.path),
        )?;
    }
    let index = BundleIndex {
        id: content_id(content, &files)?,
        files,
    };
    let bytes = serde_json::to_vec(&index).map_err(|error| error.to_string())?;
    let path = assets.join(BUNDLE_INDEX_FILE);
    std::fs::write(&path, bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Placed {
        assets: Some(assets),
        index: Some(index),
        beside: None,
    })
}

/// Put `notices` in the assets folder under `output`, and give that folder. The
/// project's own `assets` are linked into it first when it is not that folder:
/// theirs is not written to.
fn add_notices(
    output: &Path,
    assets: Option<&Path>,
    notices: &[(String, String)],
) -> Result<PathBuf, String> {
    let made = output.join("assets");
    if let Some(own) = assets.filter(|own| *own != made) {
        let mut theirs = Vec::new();
        list(own, own, &mut theirs)?;
        for file in theirs {
            link(&own.join(&file.path), &made.join(&file.path))?;
        }
    }
    let folder = made.join(NOTICES_DIR);
    create(&folder)?;
    for (name, text) in notices {
        let path = folder.join(name);
        let failed = |error: std::io::Error| format!("{}: {error}", path.display());
        // Not through a link to a project file, which this would write over.
        if path.exists() {
            std::fs::remove_file(&path).map_err(failed)?;
        }
        std::fs::write(&path, text).map_err(failed)?;
    }
    Ok(made)
}

/// A value that differs whenever the content does: the pak set's table of
/// contents holds every entry's hash; loose files are told by size and time.
fn content_id(content: &Path, files: &[BundleFile]) -> Result<String, String> {
    let mut described = std::fs::read(content.join(TOC_FILE_NAME)).unwrap_or_default();
    let loose = described.is_empty();
    for file in files {
        described.extend_from_slice(file.path.as_bytes());
        described.extend_from_slice(&file.size.to_le_bytes());
        if loose {
            let path = content.join(&file.path);
            let modified = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let since = modified
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            described.extend_from_slice(&since.as_nanos().to_le_bytes());
        }
    }
    Ok(format!(
        "{:032x}",
        twox_hash::XxHash3_128::oneshot(&described)
    ))
}

/// Every file under `folder`, relative to `root` with `/`, sorted.
fn list(root: &Path, folder: &Path, files: &mut Vec<BundleFile>) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("{}: {error}", folder.display());
    let mut entries = std::fs::read_dir(folder)
        .and_then(|entries| entries.collect::<std::io::Result<Vec<_>>>())
        .map_err(failed)?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let metadata = entry.metadata().map_err(failed)?;
        if metadata.is_dir() {
            list(root, &path, files)?;
        } else if let Ok(relative) = path.strip_prefix(root) {
            files.push(BundleFile {
                path: relative.to_string_lossy().replace('\\', "/"),
                size: metadata.len(),
            });
        }
    }
    Ok(())
}

/// `from` at `to`, without a second copy on disk where the file system can.
fn link(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        create(parent)?;
    }
    std::fs::hard_link(from, to).or_else(|_| copy(from, to))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::copy(from, to)
        .map(drop)
        .map_err(|error| format!("{} to {}: {error}", from.display(), to.display()))
}

fn create(folder: &Path) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))
}

fn remove(folder: &Path) -> Result<(), String> {
    std::fs::remove_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))
}

/// What `cargo-apk` needs to sign: it signs a debug build with the debug key
/// by itself, and any other profile only with a key it is given. One the user
/// set in the environment is theirs; a shipping build needs it.
async fn signing(request: &PackageRequest, tools: &Tools) -> Result<Vec<(String, String)>, String> {
    const KEYSTORE: &str = "CARGO_APK_RELEASE_KEYSTORE";
    const PASSWORD: &str = "CARGO_APK_RELEASE_KEYSTORE_PASSWORD";
    if request.profile == BuildProfile::Debug || std::env::var_os(KEYSTORE).is_some() {
        return Ok(Vec::new());
    }
    if request.profile == BuildProfile::Shipping {
        return Err(format!(
            "A shipping build is signed with your own key: set {KEYSTORE} to the keystore and \
             {PASSWORD} to its password"
        ));
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok_or("this machine names no home folder")?;
    let keystore = PathBuf::from(home).join(".android").join("debug.keystore");
    if !keystore.is_file() {
        if let Some(folder) = keystore.parent() {
            create(folder)?;
        }
        let keytool = tools
            .jdk
            .join("bin")
            .join(format!("keytool{}", std::env::consts::EXE_SUFFIX));
        let path = keystore.to_string_lossy().into_owned();
        let args = [
            "-genkeypair",
            "-keystore",
            &path,
            "-storepass",
            DEBUG_PASSWORD,
            "-keypass",
            DEBUG_PASSWORD,
            "-alias",
            "androiddebugkey",
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-validity",
            "10000",
            "-dname",
            "CN=Android Debug,O=Android,C=US",
        ];
        tool::run_ok(&keytool, &args, QUERY_TIMEOUT)
            .await
            .map_err(|failure| failure.to_string())?;
    }
    Ok(vec![
        (KEYSTORE.to_owned(), keystore.to_string_lossy().into_owned()),
        (PASSWORD.to_owned(), DEBUG_PASSWORD.to_owned()),
    ])
}

/// The last `lines` lines of what a tool said.
fn tail(said: &str, lines: usize) -> String {
    let all: Vec<&str> = said.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_never_write_into_the_projects_assets() {
        let folder = tempfile::tempdir().unwrap();
        let own = folder.path().join("own");
        std::fs::create_dir_all(own.join(NOTICES_DIR)).unwrap();
        std::fs::write(own.join(NOTICES_DIR).join("loader.txt"), "theirs").unwrap();
        let notices = [("loader.txt".to_owned(), "ours".to_owned())];

        let made = add_notices(&folder.path().join("out"), Some(&own), &notices).unwrap();

        let read = |root: &Path| std::fs::read_to_string(root.join(NOTICES_DIR).join("loader.txt"));
        assert_eq!(read(&made).unwrap(), "ours");
        assert_eq!(read(&own).unwrap(), "theirs");
    }

    #[test]
    fn needed_libraries_are_read_from_the_dynamic_section() {
        let dynamic = "  0x01 (NEEDED)  Shared library: [libstd-1.so]\n  0x0e (SONAME)  Library soname: [libx.so]\n";
        assert_eq!(needed(dynamic), ["libstd-1.so"]);
    }

    #[test]
    fn a_missing_entry_point_names_the_platforms_own_entry_file() {
        let library = Path::new("libgame.so");
        let quest = no_entry_point(library, TargetPlatform::MetaQuest);
        assert!(quest.contains("platforms/quest/pmain.rs"), "{quest}");
        let phone = no_entry_point(library, TargetPlatform::AndroidAarch64);
        assert!(phone.contains("platforms/android/pmain.rs"), "{phone}");
    }

    #[test]
    fn the_package_id_is_the_settings_then_the_manifests_then_the_games() {
        let mut settings = AndroidSettings::default();
        let mut manifest = Table::new();
        assert_eq!(
            package_id(&settings, &manifest, "voxel-demo"),
            "com.pulsar.voxel_demo"
        );
        assert_eq!(package_id(&settings, &manifest, "2d"), "com.pulsar.game_2d");
        manifest.insert("package".into(), "a.b".into());
        assert_eq!(package_id(&settings, &manifest, "x"), "a.b");
        settings.package_id = "c.d".into();
        assert_eq!(package_id(&settings, &manifest, "x"), "c.d");
    }

    #[test]
    fn an_icon_and_a_target_go_into_the_manifest() {
        let folder = tempfile::tempdir().unwrap();
        let (icon, own) = (folder.path().join("a.png"), folder.path().join("own"));
        std::fs::create_dir_all(own.join("values")).unwrap();
        std::fs::write(&icon, "png").unwrap();
        std::fs::write(own.join("values/a.xml"), "<resources/>").unwrap();
        let resources = folder.path().join("res");
        let mut android = Table::new();
        give_icon(&mut android, &icon, Some(&own), &resources).unwrap();
        target(&mut android, 35);
        assert!(resources.join(ICON_RESOURCE).is_file());
        assert!(resources.join("values/a.xml").is_file());
        assert_eq!(
            android["application"]["icon"].as_str(),
            Some("@mipmap/ic_launcher")
        );
        assert_eq!(android["sdk"]["target_sdk_version"].as_integer(), Some(35));
        assert_eq!(
            android["application"]["activity"]["exported"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn what_the_manifest_says_is_kept() {
        let mut manifest: Table = toml::from_str(
            "[package.metadata.android.application]\nlabel = \"Mine\"\n\
             [package.metadata.android.sdk]\nmin_sdk_version = 30\n",
        )
        .unwrap();
        let android = metadata(&mut manifest);
        let settings = AndroidSettings::default();
        describe(android, &settings, "a.b", "game", Path::new("rt"), None);
        assert_eq!(android["application"]["label"].as_str(), Some("Mine"));
        assert_eq!(android["sdk"]["min_sdk_version"].as_integer(), Some(30));
        assert!(android.get("assets").is_none());
    }

    #[test]
    fn a_microphone_is_declared_once_and_not_required() {
        let mut android: Table = toml::from_str(
            "[[uses_permission]]\nname = \"android.permission.INTERNET\"\n\
             [[uses_feature]]\nname = \"android.hardware.microphone\"\nrequired = true\n",
        )
        .unwrap();
        for _ in 0..2 {
            ask_for(&mut android, [DeviceUse::Microphone].into_iter());
        }
        let permissions = android["uses_permission"].as_array().unwrap();
        let names: Vec<_> = permissions.iter().map(|p| p["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                Some("android.permission.INTERNET"),
                Some("android.permission.RECORD_AUDIO")
            ]
        );
        // The project's own word stays.
        let features = android["uses_feature"].as_array().unwrap();
        assert_eq!(features.len(), 1);
        assert_eq!(features[0]["required"].as_bool(), Some(true));
    }

    /// The editor's build, package and ship, on a real project:
    /// `PULSAR_APK_PROJECT` (its folder), `PULSAR_APK_CONTENT` (cooked content
    /// to package) and, to install and start it, `PULSAR_APK_DEVICE` (a
    /// serial).
    #[test]
    #[ignore = "builds a game project for Android and needs its tools"]
    fn a_real_project() {
        let project = PathBuf::from(std::env::var("PULSAR_APK_PROJECT").unwrap());
        // The project's own toolchain and target directory, not those running
        // this test.
        // SAFETY: the only test of this run.
        unsafe {
            std::env::remove_var("RUSTUP_TOOLCHAIN");
            std::env::remove_var("CARGO_TARGET_DIR");
        }
        let platform = TargetPlatform::AndroidAarch64;
        let triple = platform.triple().unwrap();
        let env = sdk::build_settings(&TargetContext {
            platform,
            project_root: &project,
        })
        .unwrap()
        .env;
        let preparation = crate::entry::prepare(&TargetContext {
            platform,
            project_root: &project,
        })
        .unwrap();
        let mut cargo_args: Vec<String> = ["--release", "--target", triple].map(Into::into).into();
        cargo_args.extend(preparation.cargo_args());
        let manifest = preparation.manifest;
        let built = std::process::Command::new("cargo")
            .arg("build")
            .args(&cargo_args)
            .envs(env.iter().map(|(name, value)| (name, value)))
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(built.success());
        let metadata = std::process::Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .current_dir(&project)
            .output()
            .unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
        let name = metadata["packages"][0]["name"].as_str().unwrap().to_owned();
        let build_dir = PathBuf::from(metadata["target_directory"].as_str().unwrap())
            .join(triple)
            .join("release");
        let request = PackageRequest {
            platform,
            project_root: project.clone(),
            profile: BuildProfile::Release,
            cargo_args,
            manifest: Some(manifest),
            output_dir: build_dir.join("package"),
            build_dir: build_dir.clone(),
            game: pulsar_platforms::GamePackage {
                library: Some(pulsar_platforms::GameLibrary {
                    name: name.replace('-', "_"),
                    crate_types: vec!["cdylib".into()],
                }),
                binaries: vec![name.clone()],
                name,
                ..Default::default()
            },
            content_dir: std::env::var_os("PULSAR_APK_CONTENT").map(PathBuf::from),
        };
        let apk = smol::block_on(package(request)).unwrap_or_else(|error| panic!("{error}"));
        println!("packaged {}", apk.display());
        let Ok(serial) = std::env::var("PULSAR_APK_DEVICE") else {
            return;
        };
        let mut device = pulsar_platforms::ConnectedDevice::this_device();
        device.serial = Some(serial);
        let shipped = smol::block_on(crate::ship::ship(pulsar_platforms::Shipment {
            project_root: project.clone(),
            artifact: Some(apk),
            device,
            platform,
            build_dir: build_dir.clone(),
            host_dir: build_dir,
            names: Vec::new(),
            metadata: serde_json::Value::Null,
            launch: Some(pulsar_platforms::LaunchRequest::new(
                pulsar_platforms::GameOutput::new(|_, line| println!("{line}")),
            )),
        }));
        match shipped.unwrap() {
            pulsar_platforms::ShipOutcome::Running(game) => {
                smol::block_on(game.watch()).unwrap();
            }
            other => println!("{other:?}"),
        }
    }

    #[test]
    fn small_content_goes_inside_the_package_and_large_beside_it() {
        let folder = tempfile::tempdir().unwrap();
        let content = folder.path().join("Content");
        create(&content).unwrap();
        std::fs::write(content.join(TOC_FILE_NAME), b"toc").unwrap();
        let request = PackageRequest {
            platform: TargetPlatform::AndroidAarch64,
            project_root: folder.path().into(),
            profile: BuildProfile::Debug,
            cargo_args: Vec::new(),
            manifest: None,
            build_dir: folder.path().into(),
            game: Default::default(),
            content_dir: Some(content),
            output_dir: folder.path().join("package"),
        };
        let mut settings = AndroidSettings::default();
        let inside = place_content(&request, &settings, &Table::new()).unwrap();
        let assets = inside.assets.unwrap();
        assert!(assets.join(CONTENT_DIR_NAME).join(TOC_FILE_NAME).is_file());
        assert_eq!(inside.index.unwrap().files.len(), 1);
        settings.package_limit = 0;
        let beside = place_content(&request, &settings, &Table::new()).unwrap();
        assert!(beside.assets.is_none() && beside.beside.is_some());
    }
}
