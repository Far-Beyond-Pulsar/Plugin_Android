//! Android's entry point: the game is a library with an `android_main`, which
//! the system's `NativeActivity` calls (`pulsar_platforms::entry`).

use pulsar_platforms::entry::{self, Entry, EntryKind};
use pulsar_platforms::{Preparation, TargetContext};

/// The entry of a platform whose games are `NativeActivity` apps, in a folder
/// of its own (`platforms/<platform>/`): Android's, and the headsets'.
pub const fn native_activity(platform: &'static str) -> Entry {
    Entry {
        platform,
        kind: EntryKind::Library,
        attributes: "",
        main,
    }
}

const ANDROID: Entry = native_activity("android");

/// Make the package to build for Android for the project of `context`.
pub fn prepare(context: &TargetContext<'_>) -> Result<Preparation, String> {
    entry::prepare(context, &ANDROID)
}

fn main(key: &str) -> String {
    format!(
        r#"/// What Android's `NativeActivity` calls once it has loaded the game.
#[unsafe(no_mangle)]
fn android_main(app: pulsar_game::android::AndroidApp) {{
    // The project's content key (`.pulsar/content.key`).
    let key = pulsar_game::standalone::ContentKey([
        {key}
    ]);
    pulsar_game::android::run(app, key, engine_main::setup)
}}
"#
    )
}
