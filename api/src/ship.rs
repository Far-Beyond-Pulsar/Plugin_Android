//! Installing a packaged game on an Android device and starting it.
//!
//! The package is what [`crate::apk::package`] made of the build; its notes
//! ([`PackageNotes`]) say what else the device needs.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use engine_fs::virtual_fs;
use pulsar_content::CONTENT_DIR_NAME;
use pulsar_platforms::{LineLevel, RunningGame, ShipOutcome, Shipment, TargetPlatform, tool};

use crate::apk::PackageNotes;
use crate::game::DeviceGame;
use crate::sdk::adb;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Gigabytes of content over USB.
const COPY_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// The activity `cargo-apk` makes.
const ACTIVITY: &str = "android.app.NativeActivity";

pub async fn ship(shipment: Shipment) -> Result<ShipOutcome, String> {
    let serial = shipment
        .device
        .serial
        .clone()
        .ok_or_else(|| format!("{} has no adb serial", shipment.device.name))?;
    let (package, notes) = read(&shipment)?;
    let adb = Adb {
        program: adb().ok_or("adb was not found; install the Android SDK platform tools")?,
        serial,
    };
    let path = package.to_string_lossy().into_owned();
    // The run's log starts here, so that it holds what the system says of the
    // install. A copy still running is stopped first: its lines are not this run's.
    adb.run(
        &["shell", "am", "force-stop", &notes.package_id],
        COMMAND_TIMEOUT,
    )
    .await?;
    let since = adb.run(&["shell", "date", "+%s"], COMMAND_TIMEOUT).await?;
    adb.run(&["install", "-r", &path], INSTALL_TIMEOUT).await?;
    if let Some(content) = &notes.content {
        adb.copy_content(content, &notes.package_id).await?;
    }
    let Some(launch) = shipment.launch.clone() else {
        return Ok(ShipOutcome::Installed);
    };
    for warning in launch_warnings(shipment.platform, !launch.args.is_empty()) {
        launch.output.line(LineLevel::Warn, warning);
    }
    let activity = format!("{}/{ACTIVITY}", notes.package_id);
    adb.run(
        &["shell", "am", "start", "-S", "-n", &activity],
        COMMAND_TIMEOUT,
    )
    .await?;
    let game = DeviceGame {
        adb: adb.program,
        serial: adb.serial,
        package_id: notes.package_id,
        since: format!("{}.000", since.trim()),
    };
    Ok(ShipOutcome::Running(RunningGame::new(
        game.watch(launch.output, launch.metrics),
    )))
}

/// What to warn of when a game is started on a device of `platform`.
fn launch_warnings(platform: TargetPlatform, has_args: bool) -> Vec<&'static str> {
    let mut warnings = Vec::new();
    if has_args {
        warnings.push("The run step's arguments are not passed to an Android app");
    }
    if platform == TargetPlatform::MetaQuest {
        warnings.push(
            "A Quest build is the flat Android app, shown as a 2D panel: it does not run in VR \
             yet. Wear the headset so that it starts",
        );
    }
    warnings
}

/// The package of the build and its notes.
fn read(shipment: &Shipment) -> Result<(PathBuf, PackageNotes), String> {
    let package = shipment.artifact.clone().ok_or_else(|| {
        format!(
            "The build of {} was not packaged, so there is nothing to install",
            shipment.platform.label()
        )
    })?;
    let path = PackageNotes::path(&package);
    let notes = virtual_fs::read_file(&path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok((package, notes))
}

struct Adb {
    program: PathBuf,
    serial: String,
}

impl Adb {
    async fn run(&self, args: &[&str], limit: Duration) -> Result<String, String> {
        let mut all = vec!["-s", self.serial.as_str()];
        all.extend_from_slice(args);
        tool::run_ok(&self.program, &all, limit)
            .await
            .map_err(|failure| failure.to_string())
    }

    /// Make the app's `Content` folder on the device the one at `content`,
    /// copying only what changed.
    async fn copy_content(&self, content: &Path, package_id: &str) -> Result<(), String> {
        let remote = format!("/sdcard/Android/data/{package_id}/files/{CONTENT_DIR_NAME}");
        self.run(&["shell", "mkdir", "-p", &remote], COMMAND_TIMEOUT)
            .await?;
        // What a build before left and this one does not have.
        let kept: BTreeSet<String> = virtual_fs::list_dir(content)
            .map_err(|error| format!("{}: {error}", content.display()))?
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        let there = self
            .run(&["shell", "ls", "-1", &remote], COMMAND_TIMEOUT)
            .await?;
        for name in there.lines().map(str::trim).filter(|name| !name.is_empty()) {
            if !kept.contains(name) {
                let stale = format!("'{remote}/{}'", name.replace('\'', "'\\''"));
                self.run(&["shell", "rm", "-rf", &stale], COMMAND_TIMEOUT)
                    .await?;
            }
        }
        let from = format!("{}/.", content.to_string_lossy());
        self.run(&["push", "--sync", &from, &remote], COPY_TIMEOUT)
            .await?;
        // A folder `adb` makes is the shell's and closed to others, and the app
        // is another user: without this, a fresh install cannot read what was
        // pushed. Where the app made the folder itself, the shell may not
        // change it, and need not.
        let open = ["shell", "chmod", "-R", "a+rX", &remote];
        if let Err(error) = self.run(&open, COMMAND_TIMEOUT).await {
            tracing::warn!("Cannot open the content folder to the game: {error}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsar_platforms::ConnectedDevice;

    #[test]
    fn a_headset_launch_says_the_game_is_not_in_vr() {
        let quest = launch_warnings(TargetPlatform::MetaQuest, false);
        assert!(quest.len() == 1 && quest[0].contains("not run in VR"));
        assert!(launch_warnings(TargetPlatform::AndroidAarch64, false).is_empty());
        assert_eq!(
            launch_warnings(TargetPlatform::AndroidAarch64, true).len(),
            1
        );
    }

    #[test]
    fn only_a_packaged_build_is_shipped() {
        let folder = tempfile::tempdir().unwrap();
        let mut shipment = Shipment {
            project_root: folder.path().into(),
            artifact: None,
            device: ConnectedDevice::this_device(),
            platform: TargetPlatform::AndroidAarch64,
            build_dir: folder.path().into(),
            host_dir: folder.path().into(),
            names: vec!["game".into()],
            metadata: serde_json::Value::Null,
            launch: None,
        };
        assert!(read(&shipment).is_err());
        let apk = folder.path().join("game.apk");
        let notes = PackageNotes {
            package_id: "a.b".into(),
            content: None,
        };
        virtual_fs::write_file(
            &PackageNotes::path(&apk),
            &serde_json::to_vec(&notes).unwrap(),
        )
        .unwrap();
        shipment.artifact = Some(apk.clone());
        assert_eq!(read(&shipment).unwrap(), (apk, notes));
    }
}
