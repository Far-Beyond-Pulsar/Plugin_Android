//! The Android SDK and NDK on this machine: where they are, whether they have
//! what a build needs, and what Cargo must be told to use them.
//!
//! Cargo knows nothing of the NDK: without being told, a build stops at the
//! first C dependency with no compiler for the target.

// The real disk, not a project provider: see architecture/std-fs-allowed.txt.
#![allow(clippy::disallowed_methods)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pulsar_platforms::{BuildSettings, Requirement, TargetContext, TargetPlatform, rust_target};

/// The oldest Android version a game is built for (8.0: the audio library and
/// Vulkan both need no less).
const API_LEVEL: u32 = 26;

/// The folder `cargo-apk` has Cargo search for a library newer NDKs dropped;
/// the build is told of it too, so that both compile the same game once.
const EXTRA_LIBRARIES: &str = "cargo-apk-temp-extra-link-libraries";

const CARGO_APK_REMEDY: &str = "Install it: cargo install cargo-apk";
const JDK_REMEDY: &str =
    "Install Android Studio (it brings one), or set JAVA_HOME to a JDK's folder";

const SDK_REMEDY: &str = "Install it with Android Studio, or set ANDROID_HOME to where it is";
const NDK_REMEDY: &str = "In Android Studio's SDK Manager, SDK Tools, install \"NDK (Side by side)\", \
     or set ANDROID_NDK_HOME";

fn var_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// The SDK: the one `ANDROID_HOME` or `ANDROID_SDK_ROOT` names, else where
/// Android Studio installs it.
pub fn sdk() -> Option<PathBuf> {
    ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(var_path)
        .chain(studio_sdk())
        .find(|folder| folder.is_dir())
}

fn studio_sdk() -> Option<PathBuf> {
    if cfg!(windows) {
        Some(var_path("LOCALAPPDATA")?.join("Android").join("Sdk"))
    } else if cfg!(target_os = "macos") {
        Some(var_path("HOME")?.join("Library/Android/sdk"))
    } else {
        Some(var_path("HOME")?.join("Android/Sdk"))
    }
}

/// The `adb` to run: the SDK's, else the one on `PATH` (Android Studio does
/// not put its SDK there).
pub fn adb() -> Option<PathBuf> {
    let file = format!("adb{}", std::env::consts::EXE_SUFFIX);
    let in_sdk = sdk().map(|sdk| sdk.join("platform-tools").join(&file));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = std::env::split_paths(&path).map(|folder| folder.join(&file));
    in_sdk
        .into_iter()
        .chain(on_path)
        .find(|candidate| candidate.is_file())
}

/// A program of this machine named `name`: in `extra`, else on `PATH`.
fn program(name: &str, extra: Option<PathBuf>) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    extra
        .into_iter()
        .chain(std::env::split_paths(&path))
        .map(|folder| folder.join(&file))
        .find(|candidate| candidate.is_file())
}

pub fn cargo_apk() -> Option<PathBuf> {
    let home = var_path("CARGO_HOME").or_else(|| {
        Some(var_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?.join(".cargo"))
    });
    program("cargo-apk", home.map(|home| home.join("bin")))
}

/// The JDK that signs packages: `JAVA_HOME`'s, else the one Android Studio
/// brings, else the one `java` on `PATH` belongs to.
pub fn jdk() -> Option<PathBuf> {
    let has_java = |home: &PathBuf| {
        home.join("bin")
            .join(format!("java{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    };
    var_path("JAVA_HOME")
        .into_iter()
        .chain(studio_jdks())
        .find(has_java)
        .or_else(|| {
            let home = program("java", None)?.parent()?.parent()?.to_path_buf();
            has_java(&home).then_some(home)
        })
}

fn studio_jdks() -> Vec<PathBuf> {
    if cfg!(windows) {
        ["ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(var_path)
            .map(|root| root.join("Android").join("Android Studio").join("jbr"))
            .collect()
    } else if cfg!(target_os = "macos") {
        vec!["/Applications/Android Studio.app/Contents/jbr/Contents/Home".into()]
    } else {
        vec![
            "/opt/android-studio/jbr".into(),
            "/usr/local/android-studio/jbr".into(),
        ]
    }
}

/// The newest build tools of `sdk`, which have `aapt`.
pub fn build_tools(sdk: &Path) -> Option<PathBuf> {
    newest_version(&sdk.join("build-tools"))
}

/// The NDK: the one `ANDROID_NDK_HOME` or `ANDROID_NDK_ROOT` names, else the
/// newest installed in `sdk`.
fn ndk(sdk: Option<&Path>) -> Option<PathBuf> {
    ["ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"]
        .into_iter()
        .filter_map(var_path)
        .find(|folder| folder.is_dir())
        .or_else(|| newest_version(&sdk?.join("ndk")))
}

/// The NDK a build uses.
pub fn current_ndk() -> Option<PathBuf> {
    ndk(sdk().as_deref())
}

/// The folder of `folder` named with the highest version.
fn newest_version(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let version = version(path.file_name()?.to_str()?)?;
            Some((version, path))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
}

/// `28.0.13004108` as numbers, so that 9 sorts before 28.
fn version(name: &str) -> Option<Vec<u64>> {
    name.split('.').map(|part| part.parse().ok()).collect()
}

/// The NDK's compilers for this machine.
pub fn ndk_bin(ndk: &Path) -> PathBuf {
    let host = if cfg!(windows) {
        "windows-x86_64"
    } else if cfg!(target_os = "macos") {
        // The NDK ships its Apple Silicon tools under this name too.
        "darwin-x86_64"
    } else {
        "linux-x86_64"
    };
    ["toolchains", "llvm", "prebuilt", host, "bin"]
        .iter()
        .fold(ndk.to_path_buf(), |path, part| path.join(part))
}

/// The name the NDK's compiler gives `platform`.
fn llvm_triple(platform: TargetPlatform) -> Option<&'static str> {
    match platform.triple()? {
        // The NDK names this one apart from the Rust triple.
        "armv7-linux-androideabi" => Some("armv7a-linux-androideabi"),
        triple if triple.ends_with("-linux-android") => Some(triple),
        _ => None,
    }
}

/// The C compiler driver of `platform` at [`API_LEVEL`], without extension.
fn clang(platform: TargetPlatform) -> Option<String> {
    Some(format!("{}{API_LEVEL}-clang", llvm_triple(platform)?))
}

/// The folder of the NDK with the system libraries every device has.
pub fn system_libraries(ndk: &Path, platform: TargetPlatform) -> Option<PathBuf> {
    let triple = match platform.triple()? {
        "armv7-linux-androideabi" => "arm-linux-androideabi",
        triple => triple,
    };
    let mut folder = ndk_bin(ndk).parent()?.to_path_buf();
    folder.extend(["sysroot", "usr", "lib", triple]);
    folder.push(API_LEVEL.to_string());
    Some(folder)
}

/// The oldest Android version a package says it runs on.
pub const MIN_SDK: u32 = API_LEVEL;

/// A tool of the NDK: a script on Windows for the compiler drivers.
fn tool(bin: &Path, name: &str, windows_extension: &str) -> PathBuf {
    if cfg!(windows) {
        bin.join(format!("{name}.{windows_extension}"))
    } else {
        bin.join(name)
    }
}

pub fn requirements(context: &TargetContext<'_>) -> Vec<Requirement> {
    let sdk = sdk();
    vec![
        rust_target(context.platform, context.project_root),
        match &sdk {
            Some(sdk) => Requirement::met("Android SDK", sdk.display().to_string()),
            None => Requirement::missing("Android SDK", "not found", SDK_REMEDY),
        },
        ndk_requirement(ndk(sdk.as_deref()), context.platform),
        found("cargo-apk", cargo_apk(), CARGO_APK_REMEDY),
        found("JDK", jdk(), JDK_REMEDY),
    ]
}

fn found(name: &'static str, at: Option<PathBuf>, remedy: &str) -> Requirement {
    match at {
        Some(at) => Requirement::met(name, at.display().to_string()),
        None => Requirement::missing(name, "not found", remedy),
    }
}

fn ndk_requirement(ndk: Option<PathBuf>, platform: TargetPlatform) -> Requirement {
    let name = "Android NDK";
    let Some(ndk) = ndk else {
        return Requirement::missing(name, "not found", NDK_REMEDY);
    };
    let compiler = clang(platform).map(|clang| tool(&ndk_bin(&ndk), &clang, "cmd"));
    match compiler {
        Some(compiler) if compiler.is_file() => Requirement::met(name, ndk.display().to_string()),
        _ => Requirement::missing(
            name,
            format!(
                "{} has no compiler for {} at API level {API_LEVEL}",
                ndk.display(),
                platform.label()
            ),
            NDK_REMEDY,
        ),
    }
}

pub fn build_settings(context: &TargetContext<'_>) -> Result<BuildSettings, String> {
    let sdk = sdk();
    let ndk = ndk(sdk.as_deref()).ok_or("the Android NDK was not found")?;
    let target = pulsar_platforms::entry::target_directory(context.project_root)?;
    let target = target.to_string_lossy();
    settings(
        context.platform,
        sdk.as_deref(),
        jdk().as_deref(),
        &ndk,
        &target,
        |name| std::env::var_os(name),
    )
}

/// The environment that points Cargo and its C builds at `ndk` for
/// `platform`.
///
/// `cargo-apk`, which packages the build, runs Cargo again with its own
/// compilers and compiler flags. Cargo compiles the whole game again when they
/// differ, so this gives the build exactly those.
fn settings(
    platform: TargetPlatform,
    sdk: Option<&Path>,
    jdk: Option<&Path>,
    ndk: &Path,
    target_directory: &str,
    set: impl Fn(&str) -> Option<OsString>,
) -> Result<BuildSettings, String> {
    let (Some(triple), Some(llvm)) = (platform.triple(), llvm_triple(platform)) else {
        return Err(format!("{} is not an Android target", platform.label()));
    };
    let bin = ndk_bin(ndk);
    let under = triple.replace('-', "_");
    let upper = under.to_uppercase();
    let cc = tool(&bin, "clang", "exe");
    let ar = tool(&bin, "llvm-ar", "exe");
    let version = format!("--target={llvm}{API_LEVEL}");

    let text = |name: &str| set(name).map(|value| value.to_string_lossy().into_owned());
    let mut flags: Vec<String> = match (text("CARGO_ENCODED_RUSTFLAGS"), text("RUSTFLAGS")) {
        (Some(encoded), _) => encoded.split('\x1f').map(str::to_owned).collect(),
        (None, Some(plain)) => plain.split(' ').map(str::to_owned).collect(),
        (None, None) => Vec::new(),
    };
    flags.retain(|flag| !flag.is_empty());
    let extra = Path::new(target_directory).join(EXTRA_LIBRARIES);
    flags.extend([
        format!("-Clink-arg={version}"),
        "-L".to_owned(),
        extra.display().to_string(),
    ]);

    let mut env = vec![
        ("CARGO_TARGET_DIR".to_owned(), target_directory.to_owned()),
        ("CARGO_ENCODED_RUSTFLAGS".to_owned(), flags.join("\x1f")),
    ];
    let mut add = |name: String, value: String| env.push((name, value));
    let path_of = |path: &Path| path.display().to_string();
    add(format!("CARGO_TARGET_{upper}_LINKER"), path_of(&cc));
    add(format!("CARGO_TARGET_{upper}_AR"), path_of(&ar));
    add(format!("CC_{triple}"), path_of(&cc));
    add(
        format!("CXX_{triple}"),
        path_of(&tool(&bin, "clang++", "exe")),
    );
    add(format!("CFLAGS_{triple}"), version.clone());
    add(format!("CXXFLAGS_{triple}"), version);
    add(format!("AR_{triple}"), path_of(&ar));
    add(
        format!("RANLIB_{under}"),
        path_of(&tool(&bin, "llvm-ranlib", "exe")),
    );
    add("ANDROID_NDK_HOME".to_owned(), path_of(ndk));
    add("ANDROID_NDK_ROOT".to_owned(), path_of(ndk));
    if let Some(sdk) = sdk {
        add("ANDROID_HOME".to_owned(), path_of(sdk));
    }
    if let Some(jdk) = jdk {
        add("JAVA_HOME".to_owned(), path_of(jdk));
    }
    // Build scripts that look for a plain `clang` find the NDK's.
    let path = set("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
        .map_err(|error| format!("PATH: {error}"))?;
    env.push(("PATH".to_owned(), path.to_string_lossy().into_owned()));
    Ok(BuildSettings { env })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_ndk_is_the_highest_version() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["9.0.1", "28.0.13004108", "27.2.12479018", "notes"] {
            engine_fs::virtual_fs::create_dir_all(&folder.path().join(name)).unwrap();
        }
        assert_eq!(
            newest_version(folder.path()),
            Some(folder.path().join("28.0.13004108"))
        );
    }

    #[test]
    fn cargo_is_told_what_cargo_apk_would_tell_it() {
        let ndk = Path::new("ndk");
        let user = |name: &str| (name == "RUSTFLAGS").then(|| OsString::from("-Cdebuginfo=0"));
        let platform = TargetPlatform::AndroidArmv7;
        let found = settings(platform, None, None, ndk, "out", user).unwrap();
        let value = |name: &str| {
            found
                .env
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        let linker = value("CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER").unwrap();
        assert_eq!(value("CC_armv7-linux-androideabi"), Some(linker));
        assert_eq!(
            value("CFLAGS_armv7-linux-androideabi"),
            Some("--target=armv7a-linux-androideabi26")
        );
        let flags: Vec<&str> = value("CARGO_ENCODED_RUSTFLAGS")
            .unwrap()
            .split('\x1f')
            .collect();
        assert_eq!(
            flags[..3],
            [
                "-Cdebuginfo=0",
                "-Clink-arg=--target=armv7a-linux-androideabi26",
                "-L"
            ]
        );
        assert!(flags[3].ends_with(EXTRA_LIBRARIES), "{flags:?}");
        assert!(value("PATH").unwrap().contains("prebuilt"));
        assert!(settings(TargetPlatform::IosAarch64, None, None, ndk, "out", |_| None).is_err());
    }

    #[test]
    fn an_ndk_without_the_targets_compiler_is_missing() {
        let folder = tempfile::tempdir().unwrap();
        let platform = TargetPlatform::AndroidAarch64;
        assert!(ndk_requirement(Some(folder.path().into()), platform).is_missing());
        assert!(ndk_requirement(None, platform).is_missing());
        let bin = ndk_bin(folder.path());
        engine_fs::virtual_fs::create_dir_all(&bin).unwrap();
        let compiler = tool(&bin, &clang(platform).unwrap(), "cmd");
        engine_fs::virtual_fs::write_file(&compiler, b"x").unwrap();
        assert!(!ndk_requirement(Some(folder.path().into()), platform).is_missing());
    }
}
