//! Android devices and emulators, through `adb`.

use std::time::Duration;

use pulsar_platforms::tool::{self, ToolError};
use pulsar_platforms::{ConnectedDevice, DeviceKind, Readiness, TargetPlatform};

use crate::sdk::adb;

const START_TIMEOUT: Duration = Duration::from_secs(30);
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// Every device `adb` knows of. Empty without an Android SDK.
pub async fn scan() -> Result<Vec<ConnectedDevice>, String> {
    let Some(adb) = adb() else {
        return Ok(Vec::new());
    };
    // Started on its own first: a server started by a command whose output is
    // read keeps that pipe open.
    match tool::run_quiet(&adb, &["start-server"], START_TIMEOUT).await {
        Ok(_) => {}
        Err(ToolError::Missing) => return Ok(Vec::new()),
        Err(ToolError::Failed(why)) => return Err(why),
    }
    let listing = tool::run_ok(&adb, &["devices", "-l"], QUERY_TIMEOUT)
        .await
        .map_err(|failure| failure.to_string())?;
    let mut found = Vec::new();
    for entry in parse_devices(&listing) {
        let abis = match entry.readiness {
            Readiness::Ready => {
                let query = [
                    "-s",
                    &entry.serial,
                    "shell",
                    "getprop",
                    "ro.product.cpu.abilist",
                ];
                tool::run_ok(&adb, &query, QUERY_TIMEOUT)
                    .await
                    .unwrap_or_default()
            }
            _ => String::new(),
        };
        found.push(device(entry, &abis));
    }
    Ok(found)
}

struct Entry {
    serial: String,
    model: String,
    readiness: Readiness,
}

/// Parse `adb devices -l`: `serial state key:value...`, one device a line
/// after the heading.
fn parse_devices(listing: &str) -> Vec<Entry> {
    listing
        .lines()
        .map(str::trim)
        .skip_while(|line| !line.starts_with("List of devices"))
        .skip(1)
        .filter(|line| !line.is_empty() && !line.starts_with('*'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?.to_owned();
            let readiness = match fields.next()? {
                "device" => Readiness::Ready,
                "unauthorized" => Readiness::Unauthorized,
                _ => Readiness::Offline,
            };
            let model = fields
                .find_map(|field| field.strip_prefix("model:"))
                .map(|model| model.replace('_', " "))
                .unwrap_or_default();
            Some(Entry {
                serial,
                model,
                readiness,
            })
        })
        .collect()
}

/// The Rust target an Android ABI needs.
fn platform(abi: &str) -> Option<TargetPlatform> {
    match abi.trim() {
        "arm64-v8a" => Some(TargetPlatform::AndroidAarch64),
        "armeabi-v7a" => Some(TargetPlatform::AndroidArmv7),
        "x86_64" => Some(TargetPlatform::AndroidX86_64),
        "x86" => Some(TargetPlatform::AndroidI686),
        _ => None,
    }
}

/// The device of `entry`, which listed `abis` (comma separated, preferred
/// first).
fn device(entry: Entry, abis: &str) -> ConnectedDevice {
    ConnectedDevice {
        id: format!("android:{}", entry.serial),
        name: match entry.model.as_str() {
            "" => entry.serial.clone(),
            _ => entry.model,
        },
        kind: if entry.serial.starts_with("emulator-") {
            DeviceKind::AndroidEmulator
        } else {
            DeviceKind::Android
        },
        platforms: abis.split(',').filter_map(platform).collect(),
        detail: match abis.split(',').next().map(str::trim) {
            Some(abi) if !abi.is_empty() => format!("Android · {abi}"),
            _ => "Android".to_owned(),
        },
        serial: Some(entry.serial),
        readiness: entry.readiness,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
emulator-5554 device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 transport_id:1
192.168.1.9:5555 device product:raven model:Pixel_6_Pro device:raven transport_id:2
R58M123ABC unauthorized transport_id:3
";

    #[test]
    fn devices_are_listed_with_their_state() {
        let entries = parse_devices(LISTING);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[1].serial, "192.168.1.9:5555");
        assert_eq!(entries[1].model, "Pixel 6 Pro");
        assert_eq!(entries[1].readiness, Readiness::Ready);
        assert_eq!(entries[2].readiness, Readiness::Unauthorized);
    }

    #[test]
    fn a_device_runs_every_abi_it_lists() {
        let mut entries = parse_devices(LISTING).into_iter();
        let emulator = device(entries.next().unwrap(), "x86_64,x86\n");
        assert_eq!(emulator.kind, DeviceKind::AndroidEmulator);
        assert_eq!(
            emulator.platforms,
            [TargetPlatform::AndroidX86_64, TargetPlatform::AndroidI686]
        );
        let phone = device(entries.next().unwrap(), "arm64-v8a,armeabi-v7a,armeabi");
        assert_eq!(phone.kind, DeviceKind::Android);
        assert_eq!(
            phone.platforms,
            [TargetPlatform::AndroidAarch64, TargetPlatform::AndroidArmv7]
        );
    }
}
