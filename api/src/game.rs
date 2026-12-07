//! A started game on a device, watched over `adb`: its lines from the device's
//! log, until it ends. That is everything logged under the app's user (the
//! game's own lines, Android's, the graphics driver's, native libraries'), and
//! every line of anyone else that names the app, its user or its process:
//! installing it, starting it, its window, its end and why.
//!
//! The game says when it ends (`pulsar_content::device_log`); one that dies
//! without saying is found by its crash in the log, or by its process being
//! gone, and the system is asked why. Whatever ends the watching (the game, a failure, the editor's Stop)
//! also force-stops the app, so that the system does not start a failed one
//! again. While it runs, what it and the device use is read from `/proc`.

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pulsar_content::device_log;
use pulsar_platforms::{
    GameFailure, GameMetrics, GameOutput, GameSample, LineLevel, SAMPLE_EVERY, Tail, tool,
};
use smol::io::{AsyncBufReadExt as _, BufReader};
use smol::process::Stdio;
use smol::stream::StreamExt as _;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the device is asked whether the game's process is there.
const POLL: Duration = Duration::from_secs(1);
/// How long a started game's process may take to show up.
const START: Duration = Duration::from_secs(15);
/// How long a crashed game's report is still read.
const CRASH_REPORT: Duration = Duration::from_secs(3);
/// The device's logs read: the system's own, a crash's, and the events that
/// record an app's start and windows.
const BUFFERS: &str = "main,system,crash,events";
/// Android numbers an app's user from here, and writes it `u0a123`.
const FIRST_APP_UID: u32 = 10_000;
/// Tags that tell why a game failed, besides its own.
const FAILURE_TAGS: [&str; 3] = ["AndroidRuntime", "libc", "DEBUG"];

/// A game on a device.
pub(crate) struct DeviceGame {
    pub adb: PathBuf,
    pub serial: String,
    pub package_id: String,
    /// The device's clock before the game was installed, as `logcat -T` takes it:
    /// earlier lines are another run's.
    pub since: String,
}

/// One line of `adb logcat -v brief -v uid`.
#[derive(Debug, PartialEq, Eq)]
struct Entry<'a> {
    priority: char,
    tag: &'a str,
    /// The user that logged it, when it is a number: apps' are.
    uid: Option<u32>,
    pid: u32,
    message: &'a str,
}

/// `E/PulsarGame(10123:  456): message`.
fn entry(line: &str) -> Option<Entry<'_>> {
    let (priority, rest) = line.split_once('/')?;
    let (head, message) = rest.split_once("): ")?;
    let (tag, ids) = head.rsplit_once('(')?;
    let (uid, pid) = ids.split_once(':').unwrap_or(("", ids));
    Some(Entry {
        priority: priority.chars().next()?,
        tag: tag.trim(),
        uid: uid.trim().parse().ok(),
        pid: pid.trim().parse().ok()?,
        message,
    })
}

/// A line of the log as text: what is not UTF-8 is replaced, and the end of a
/// Windows line dropped.
fn text(line: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line))
}

/// What the log has said so far about one run.
#[derive(Default)]
struct Run {
    /// The app's user on the device, and its package.
    uid: Option<u32>,
    package_id: String,
    pid: Option<u32>,
    crashed: bool,
    said: Tail,
}

enum Ending {
    Ended,
    Failed(String),
}

impl Run {
    /// Take one line of the log: pass on what is this game's, and say whether
    /// the game said it ended.
    fn take(&mut self, line: &str, output: &GameOutput) -> Option<Ending> {
        let entry = entry(line)?;
        let ours = entry.tag == device_log::TAG;
        if ours {
            self.pid = Some(entry.pid);
            if let Some((_, why)) = entry.message.split_once(device_log::FAILED) {
                return Some(Ending::Failed(why.trim().to_owned()));
            }
            if entry.message.contains(device_log::ENDED) {
                return Some(Ending::Ended);
            }
        } else if !self.concerns(&entry) {
            return None;
        }
        if entry.tag == "libc" && entry.message.starts_with("Fatal signal") {
            self.crashed = true;
        }
        let level = match entry.priority {
            'E' | 'F' => LineLevel::Error,
            'W' => LineLevel::Warn,
            _ => LineLevel::of(entry.message, LineLevel::Info),
        };
        let text = if ours {
            entry.message.to_owned()
        } else {
            format!("{}: {}", entry.tag, entry.message)
        };
        // What a failure is reported with: not the device's every complaint.
        if level != LineLevel::Info && (ours || FAILURE_TAGS.contains(&entry.tag)) {
            self.said.push(&text);
        }
        output.line(level, &text);
        None
    }

    /// Whether a line the game did not write itself is about this run.
    fn concerns(&self, entry: &Entry<'_>) -> bool {
        if self.uid.is_some() && entry.uid == self.uid {
            return true;
        }
        if Some(entry.pid) == self.pid {
            return true;
        }
        if entry.tag == "DEBUG" {
            // The system's account of a native crash, from a process of its own.
            return self.crashed;
        }
        self.named_in(entry.message)
    }

    /// Whether `said` names the app, its user or its process.
    fn named_in(&self, said: &str) -> bool {
        let user = self.uid.map(|uid| uid.to_string());
        let short = self
            .uid
            .and_then(|uid| uid.checked_sub(FIRST_APP_UID))
            .map(|app| format!("u0a{app}"));
        let process = self.pid.map(|pid| pid.to_string());
        [Some(self.package_id.clone()), user, short, process]
            .iter()
            .flatten()
            .any(|word| names(said, word))
    }

    fn failure(&self, reason: impl Into<String>) -> GameFailure {
        GameFailure {
            reason: reason.into(),
            output: self.said.text(),
        }
    }
}

/// Whether `word` stands in `said` by itself, not inside a longer word or number.
fn names(said: &str, word: &str) -> bool {
    let within = |next: Option<char>| next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    !word.is_empty()
        && said.match_indices(word).any(|(at, _)| {
            !within(said[..at].chars().next_back())
                && !within(said[at + word.len()..].chars().next())
        })
}

/// Why the system says a process ended (`dumpsys activity exit-info`).
#[derive(Debug, PartialEq, Eq)]
struct Exit<'a> {
    /// `ApplicationExitInfo`'s reason.
    code: u32,
    name: &'a str,
    status: i32,
    /// The memory it held, as the system writes it: `1.9GB`.
    held: &'a str,
}

/// `ApplicationExitInfo.REASON_*`.
const EXIT_SELF: u32 = 1;
const LOW_MEMORY: u32 = 3;
const USER_REQUESTED: u32 = 10;
const USER_STOPPED: u32 = 11;

/// The record of process `pid` in what `exit-info` printed.
fn exit_of(said: &str, pid: u32) -> Option<Exit<'_>> {
    let ours = format!("pid={pid} ");
    let record = said
        .split("ApplicationExitInfo #")
        .skip(1)
        .find(|record| record.contains(&ours))?;
    let field = |name: &str| {
        record
            .split_once(name)
            .map(|(_, rest)| rest.split_whitespace().next().unwrap_or_default())
    };
    let (_, reason) = record.split_once(" reason=")?;
    let (code, rest) = reason.split_once(" (")?;
    Some(Exit {
        code: code.parse().ok()?,
        name: rest.split_once(')')?.0,
        status: field(" status=")?.parse().ok()?,
        held: field(" rss=").unwrap_or_default(),
    })
}

impl Exit<'_> {
    /// What to tell the user, unless the game ended as it should: by itself,
    /// or because the user closed it.
    fn failure(&self) -> Option<String> {
        match self.code {
            USER_REQUESTED | USER_STOPPED => None,
            EXIT_SELF if self.status == 0 => None,
            EXIT_SELF => Some(format!("The game exited with status {}", self.status)),
            LOW_MEMORY => Some(format!(
                "The device ran out of memory and Android ended the game, which held {}",
                self.held
            )),
            _ => Some(format!("Android ended the game: {}", self.name)),
        }
    }
}

/// Processor time counted so far, in the system's ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticks {
    game: u64,
    device: u64,
    idle: u64,
}

/// What one reading of `/proc` says: the process's `status` and `stat`, then
/// `meminfo` and the system's `stat`.
#[derive(Debug, Default, PartialEq)]
struct Reading {
    memory: Option<u64>,
    device_memory_used: Option<u64>,
    device_memory_total: Option<u64>,
    ticks: Option<Ticks>,
}

impl Reading {
    fn of(said: &str, pid: u32) -> Self {
        // `VmRSS:   1024 kB`
        let bytes = |name: &str| {
            let line = said.lines().find_map(|line| line.strip_prefix(name))?;
            line.split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
                .map(|kb| kb * 1024)
        };
        let total = bytes("MemTotal:");
        let own = format!("{pid} (");
        let game = said
            .lines()
            .find(|line| line.starts_with(&own))
            .and_then(|line| {
                // The fields after the name, which may hold spaces: user and
                // system time are the 14th and 15th of the line.
                let mut fields = line.rsplit_once(')')?.1.split_whitespace().skip(11);
                let user: u64 = fields.next()?.parse().ok()?;
                let system: u64 = fields.next()?.parse().ok()?;
                Some(user + system)
            });
        let device = said
            .lines()
            .find_map(|line| line.strip_prefix("cpu "))
            .and_then(|line| {
                // user nice system idle iowait irq softirq steal
                let times: Vec<u64> = line
                    .split_whitespace()
                    .take(8)
                    .map_while(|time| time.parse().ok())
                    .collect();
                let idle = times.get(3)? + times.get(4)?;
                Some((times.iter().sum::<u64>(), idle))
            });
        Self {
            memory: bytes("VmRSS:").map(|held| held + bytes("VmSwap:").unwrap_or(0)),
            device_memory_used: total
                .zip(bytes("MemAvailable:"))
                .map(|(total, free)| total.saturating_sub(free)),
            device_memory_total: total,
            ticks: game
                .zip(device)
                .map(|(game, (device, idle))| Ticks { game, device, idle }),
        }
    }

    /// The sample this reading makes, `before` being the last one's ticks.
    fn sample(&self, before: Option<Ticks>) -> GameSample {
        let spent = before.zip(self.ticks).and_then(|(before, now)| {
            let all = now
                .device
                .checked_sub(before.device)
                .filter(|all| *all > 0)?;
            let share = |part: u64| (part as f64 / all as f64 * 100.0).clamp(0.0, 100.0) as f32;
            Some((
                share(now.game.saturating_sub(before.game)),
                share(all.saturating_sub(now.idle.saturating_sub(before.idle))),
            ))
        });
        GameSample {
            memory: self.memory,
            cpu: spent.map(|(game, _)| game),
            device_memory_used: self.device_memory_used,
            device_memory_total: self.device_memory_total,
            device_cpu: spent.map(|(_, device)| device),
        }
    }
}

/// Force-stops the app when dropped.
struct StopOnDrop {
    adb: PathBuf,
    serial: String,
    package_id: String,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let args = [
            "-s",
            &self.serial,
            "shell",
            "am",
            "force-stop",
            &self.package_id,
        ];
        let mut command = tool::command(&self.adb, &args);
        command.kill_on_drop(false);
        if let Err(error) = command.spawn() {
            tracing::warn!("The game on the device could not be stopped: {error}");
        }
    }
}

impl DeviceGame {
    /// Pass the game's lines to `output`, and what it uses to `metrics`, until
    /// it ends.
    pub(crate) async fn watch(
        self,
        output: GameOutput,
        metrics: Option<GameMetrics>,
    ) -> Result<(), GameFailure> {
        smol::future::or(self.follow(output), self.measure(metrics)).await
    }

    /// Report what the game uses. Never returns.
    async fn measure(&self, metrics: Option<GameMetrics>) -> Result<(), GameFailure> {
        let Some(metrics) = metrics else {
            return std::future::pending().await;
        };
        let mut process: Option<u32> = None;
        let mut before = None;
        loop {
            smol::Timer::after(SAMPLE_EVERY).await;
            if process.is_none() {
                process = self.pid().await;
            }
            let Some(pid) = process else { continue };
            let status = format!("/proc/{pid}/status");
            let stat = format!("/proc/{pid}/stat");
            let args = [
                "-s",
                &self.serial,
                "shell",
                "cat",
                &status,
                &stat,
                "/proc/meminfo",
                "/proc/stat",
            ];
            // A file the device keeps to itself fails the command; the rest is
            // still printed.
            let Ok(said) = tool::run(&self.adb, &args, COMMAND_TIMEOUT).await else {
                continue;
            };
            let reading = Reading::of(&said.stdout, pid);
            if reading.memory.is_none() {
                // The process is gone: look for it again.
                process = None;
                before = None;
                continue;
            }
            metrics.report(reading.sample(before));
            before = reading.ticks;
        }
    }

    async fn follow(&self, output: GameOutput) -> Result<(), GameFailure> {
        let mut run = Run {
            uid: self.uid().await,
            package_id: self.package_id.clone(),
            ..Run::default()
        };
        if run.uid.is_none() {
            output.line(
                LineLevel::Warn,
                "The app's user on the device is unknown: only the game's own lines are shown",
            );
        }
        let _stop = StopOnDrop {
            adb: self.adb.clone(),
            serial: self.serial.clone(),
            package_id: self.package_id.clone(),
        };
        // The whole log, filtered here: `logcat` cannot ask for the app's user
        // and also for what the system says about it.
        let args = [
            "-s",
            &self.serial,
            "logcat",
            "-b",
            BUFFERS,
            "-v",
            "brief",
            "-v",
            "uid",
            "-T",
            &self.since,
        ];
        let mut log = tool::command(&self.adb, &args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| run.failure(format!("The device's log could not be read: {error}")))?;
        let Some(stdout) = log.stdout.take() else {
            return Err(run.failure("The device's log could not be read"));
        };
        // Split as bytes: not everything logged is UTF-8 (the runtime's own
        // warnings are not always), and one such line must not end the watching.
        let mut lines = BufReader::new(stdout).split(b'\n');
        let started = Instant::now();
        let mut polled = Instant::now();
        let mut seen = false;
        let mut missed = 0;
        let mut crashed_at: Option<Instant> = None;
        loop {
            // `Some(None)`: the log closed. `None`: nothing for a while.
            let next = smol::future::or(async { Some(lines.next().await) }, async {
                smol::Timer::after(POLL).await;
                None
            })
            .await;
            match next {
                Some(Some(Ok(line))) => match run.take(&text(&line), &output) {
                    Some(Ending::Ended) => return Ok(()),
                    Some(Ending::Failed(why)) => {
                        return Err(run.failure(format!("The game failed: {why}")));
                    }
                    None => {}
                },
                Some(_) => return Err(run.failure("The connection to the device was lost")),
                None => {}
            }
            if run.crashed {
                if crashed_at.get_or_insert_with(Instant::now).elapsed() >= CRASH_REPORT {
                    return Err(run.failure("The game crashed"));
                }
                continue;
            }
            if polled.elapsed() < POLL {
                continue;
            }
            polled = Instant::now();
            match self.pid().await {
                Some(pid) => {
                    run.pid.get_or_insert(pid);
                    seen = true;
                    missed = 0;
                }
                None if seen || run.pid.is_some() || started.elapsed() >= START => missed += 1,
                None => {}
            }
            // Twice, so that the last lines of a game that just ended are read.
            if missed >= 2 {
                let Some(pid) = run.pid else {
                    return Err(run.failure("The game did not start on the device"));
                };
                return match self.why_it_ended(pid).await {
                    Some(why) => Err(run.failure(why)),
                    None => Ok(()),
                };
            }
        }
    }

    /// What went wrong with process `pid`, which is gone without a word; `None`
    /// when nothing did, or the system does not say (before Android 11).
    async fn why_it_ended(&self, pid: u32) -> Option<String> {
        let args = [
            "-s",
            &self.serial,
            "shell",
            "dumpsys",
            "activity",
            "exit-info",
            &self.package_id,
        ];
        let said = tool::run(&self.adb, &args, COMMAND_TIMEOUT).await.ok()?;
        exit_of(&said.stdout, pid)?.failure()
    }

    /// The user Android runs the app as.
    async fn uid(&self) -> Option<u32> {
        let args = [
            "-s",
            &self.serial,
            "shell",
            "pm",
            "list",
            "packages",
            "--user",
            "0",
            "-U",
            &self.package_id,
        ];
        let said = tool::run(&self.adb, &args, COMMAND_TIMEOUT).await.ok()?;
        uid_of(&said.stdout, &self.package_id)
    }

    /// The game's process, when it has one.
    async fn pid(&self) -> Option<u32> {
        let args = ["-s", &self.serial, "shell", "pidof", &self.package_id];
        let said = tool::run(&self.adb, &args, COMMAND_TIMEOUT).await.ok()?;
        said.stdout.split_whitespace().next()?.parse().ok()
    }
}

/// The user of `package_id` in what `pm list packages -U` printed
/// (`package:a.b uid:10123`), which lists every package the name is part of.
fn uid_of(said: &str, package_id: &str) -> Option<u32> {
    let ours = format!("package:{package_id} ");
    said.lines()
        .find_map(|line| line.trim().strip_prefix(&ours))?
        .split_once("uid:")?
        .1
        .split([',', ' '])
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_game_the_system_ended_is_a_failure_unless_the_user_asked() {
        let said = "    Historical Process Exit for uid=10439
        ApplicationExitInfo #0:
          timestamp=2026-12-05 01:07:39.052 pid=24837 realUid=10439 user=0
          process=a.b reason=10 (USER REQUESTED) subreason=22 (REMOVE TASK) status=0
          importance=400 pss=0.00 rss=1.4GB state=empty trace=null
        ApplicationExitInfo #1:
          timestamp=2026-12-05 01:06:28.814 pid=14469 realUid=10439 user=0
          process=a.b reason=3 (LOW_MEMORY) subreason=0 (UNKNOWN) status=0
          importance=100 pss=0.00 rss=1.9GB state=empty trace=null
";
        let killed = exit_of(said, 14469).unwrap();
        assert_eq!(killed.code, LOW_MEMORY);
        assert!(killed.failure().unwrap().ends_with("held 1.9GB"));
        assert_eq!(exit_of(said, 24837).unwrap().failure(), None);
        assert_eq!(exit_of(said, 2483), None);
    }

    #[test]
    fn use_is_read_from_proc() {
        let said = |game: u64, idle: u64| {
            format!(
                "Name:\tgame\nVmRSS:\t    2048 kB\nVmSwap:\t    1024 kB\n\
                 12 (a game) S 1 1 0 0 -1 0 0 0 0 0 {game} 0 0 0\n\
                 MemTotal:  8000 kB\nMemAvailable:  3000 kB\n\
                 cpu  100 0 0 {idle} 0 0 0 0 0 0\ncpu0 1 2 3 4\n"
            )
        };
        let first = Reading::of(&said(10, 100), 12);
        assert_eq!(first.memory, Some(3072 * 1024));
        assert_eq!(first.device_memory_used, Some(5000 * 1024));
        assert_eq!(first.sample(None).cpu, None);
        let next = Reading::of(&said(35, 150), 12).sample(first.ticks);
        assert_eq!(next.cpu, Some(50.0));
        assert_eq!(next.device_cpu, Some(0.0));
        assert_eq!(Reading::of("", 12), Reading::default());
    }

    #[test]
    fn a_line_that_is_not_utf8_is_still_a_line() {
        assert_eq!(
            text(b"W/art( 1): bad \xff byte\r"),
            "W/art( 1): bad \u{fffd} byte"
        );
    }

    #[test]
    fn a_run_is_read_from_the_log() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let output = GameOutput::new({
            let heard = Arc::clone(&heard);
            move |level, text| heard.lock().unwrap().push((level, text.to_owned()))
        });
        let mut run = Run {
            uid: Some(10123),
            package_id: "a.b".into(),
            ..Run::default()
        };
        for line in [
            "--------- beginning of main",
            "D/vulkan  (10123:   11): searching for layers",
            "I/PulsarGame(10123:   12): INFO game: hello",
            "I/ActivityManager( 1000: 3003): Start proc 12:a.b",
            "I/ActivityManager( 1000: 3003): Start proc 13:c.d",
            "I/am_proc_start( 1000: 3003): [0,12,10123,a.b]",
            "I/Launcher(10149:13497): xa.bx took 120ms for u0a1234",
            "I/WindowManager( 1000: 3003): Focus leaving u0a123",
            "F/libc    (10999:   99): Fatal signal 11 elsewhere",
        ] {
            assert!(run.take(line, &output).is_none());
        }
        assert!(!run.crashed);
        let ended = run.take(
            "E/PulsarGame(10123:   12): ERROR pulsar_game::android: PULSAR_GAME_FAILED: no content",
            &output,
        );
        assert!(matches!(ended, Some(Ending::Failed(why)) if why == "no content"));
        let info = |text: &str| (LineLevel::Info, text.to_owned());
        assert_eq!(
            *heard.lock().unwrap(),
            [
                info("vulkan: searching for layers"),
                info("INFO game: hello"),
                info("ActivityManager: Start proc 12:a.b"),
                info("am_proc_start: [0,12,10123,a.b]"),
                info("WindowManager: Focus leaving u0a123"),
            ]
        );
        let listed = "package:a.b.c uid:10200\npackage:a.b uid:10123\n";
        assert_eq!(uid_of(listed, "a.b"), Some(10123));
        assert_eq!(uid_of(listed, "a"), None);
    }
}
