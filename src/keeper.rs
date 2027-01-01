//! The keeper: a background loop that captures what the CLIs write into their
//! live slots, so no saved profile misses a token rotation, and warns before a
//! login ends. It only watches; it never refreshes a token itself.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::live::{self, LiveState};
use crate::provider::{Live, Provider, Registry};
use crate::store::Store;
use crate::ui::format::{Auth, relative};
use crate::util::{DAY, HOUR, MINUTE, iso, iso_now, now_ms, parse_iso};
use crate::{files, paths, process, ui};

pub const DEFAULT_INTERVAL: &str = "5m";
const MIN_INTERVAL: i64 = 30_000;
/// How long a changed slot must hold still before it is captured. CLIs write
/// tokens and identity separately while signing in; capturing in between would
/// file new tokens under the old identity.
const SETTLE: Duration = Duration::from_millis(1500);
const PATIENCE: Duration = Duration::from_secs(3);
/// A keeper told to stop first finishes its tick: the settle wait, any
/// notifications, its turn at the vault.
const STOP_PATIENCE: Duration = Duration::from_secs(15);
/// How long a pid file without a pid may still be one that's about to be filled in.
const PID_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(5);

/* --- intervals --- */

/// Parse `30s`, `5m`, `1h` or bare milliseconds; at least 30s.
pub fn parse_interval(text: &str) -> Result<i64> {
    let lower = text.trim().to_lowercase();
    let split = lower.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(lower.len());
    let (number, unit) = lower.split_at(split);
    let unit = match unit.trim() {
        "" | "ms" => Some(1),
        "s" => Some(1000),
        "m" => Some(MINUTE),
        "h" => Some(HOUR),
        _ => None,
    };
    let (Some(unit), Ok(number)) = (unit, number.parse::<f64>()) else {
        return Err(Error::hint(
            format!("Invalid interval \"{text}\"."),
            "Use e.g. 30s, 5m or 1h (a bare number is milliseconds).",
        ));
    };
    let ms = (number * unit as f64).round() as i64;
    if ms < MIN_INTERVAL {
        return Err(Error::hint(format!("Interval \"{text}\" is too short."), "The keeper checks at most every 30s."));
    }
    Ok(ms)
}

/// `300000` → `5m`, `90000` → `90s`
pub fn format_interval(ms: i64) -> String {
    match ms {
        ms if ms % HOUR == 0 => format!("{}h", ms / HOUR),
        ms if ms % MINUTE == 0 => format!("{}m", ms / MINUTE),
        ms => format!("{}s", (ms + 500) / 1000),
    }
}

/* --- what a tick reports --- */

/// A saved login that ends soon (`reauth-soon`) or has ended (`needs-reauth`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Alert {
    pub provider: String,
    pub name: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTick {
    pub provider: String,
    /// captured, adopted, in-sync, unsaved, logged-out, unstable or error.
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Home profiles whose copy was refreshed.
    #[serde(default)]
    pub homes_captured: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Report {
    pub at: String,
    pub providers: Vec<ProviderTick>,
    pub alerts: Vec<Alert>,
}

/// Kept in `keeper.json`.
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tick_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tick: Option<Report>,
    /// Alerts already shown, and when.
    pub notified: BTreeMap<String, String>,
    /// When a command last suggested starting the keeper.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_hint_at: Option<String>,
}

/* --- a tick --- */

fn outcome(state: LiveState) -> (&'static str, Option<String>) {
    match state {
        LiveState::Saved { name, captured: true, .. } => ("captured", Some(name)),
        LiveState::Saved { name, adopted: true, .. } => ("adopted", Some(name)),
        LiveState::Saved { name, .. } => ("in-sync", Some(name)),
        LiveState::Unsaved { descriptor, .. } => ("unsaved", descriptor.email),
        LiveState::Torn { name } => ("unstable", Some(format!("a switch to {name} was interrupted; run it again"))),
        LiveState::LoggedOut => ("logged-out", None),
    }
}

/// A login read before the settle wait, still to be captured after it.
enum Pending {
    Slot(Option<Value>),
    Home { name: String, credential: Value },
}

struct Check<'a> {
    provider: &'a Provider,
    tick: ProviderTick,
    notes: Vec<String>,
    pending: Vec<Pending>,
}

impl<'a> Check<'a> {
    /// Look at every slot of a provider. What agrees with the vault is done.
    fn look(provider: &'a Provider, store: &Store) -> Self {
        let mut check = Self {
            provider,
            tick: ProviderTick {
                provider: provider.id.clone(),
                result: String::new(),
                detail: None,
                homes_captured: Vec::new(),
            },
            notes: Vec::new(),
            pending: Vec::new(),
        };
        match provider.read(None) {
            Ok(live) => match live::compare(provider, store, &live) {
                (_, true) => check.pending.push(Pending::Slot(live.credential)),
                (state, false) => check.conclude(outcome(state)),
            },
            Err(error) => check.conclude(("error", Some(error.to_string()))),
        }
        for account in store.list(&provider.id) {
            let Some(dir) = &account.home else { continue };
            match provider.read(Some(Path::new(dir))) {
                Ok(Live { credential: Some(credential), .. }) if credential != account.credential => {
                    check.pending.push(Pending::Home { name: account.name.clone(), credential });
                }
                Ok(_) => {}
                Err(error) => check.notes.push(format!("home {}: {error}", account.name)),
            }
        }
        check
    }

    fn conclude(&mut self, (result, detail): (&str, Option<String>)) {
        self.tick.result = result.to_owned();
        self.tick.detail = detail;
    }

    /// Capture what changed, if it reads the same now as before the wait.
    fn capture(&mut self, store: &mut Store) {
        let provider = self.provider;
        for pending in std::mem::take(&mut self.pending) {
            match pending {
                Pending::Slot(before) => {
                    let captured = store.transaction(|store| {
                        let live = provider.read(None)?;
                        if live.credential != before {
                            let why = "live login changed while checking (a CLI is mid-login); retrying next tick";
                            return Ok(("unstable", Some(why.to_owned())));
                        }
                        live::apply(provider, store, &live).map(outcome)
                    });
                    self.conclude(captured.unwrap_or_else(|error| ("error", Some(error.to_string()))));
                }
                Pending::Home { name, credential } => {
                    match live::capture_home(provider, store, &name, Some(&credential)) {
                        Ok(true) => self.tick.homes_captured.push(name),
                        Ok(false) => {}
                        Err(error) => self.notes.push(format!("home {name}: {error}")),
                    }
                }
            }
        }
    }

    fn finish(mut self) -> ProviderTick {
        let details: Vec<_> = self.tick.detail.take().into_iter().chain(self.notes).collect();
        self.tick.detail = (!details.is_empty()).then(|| details.join("; "));
        self.tick
    }
}

/// One pass over every provider. When the vault is up to date, which is nearly
/// always, that is one read per slot: no wait, no lock, no vault write.
pub fn tick(providers: &[Provider], settle: Duration) -> Result<Report> {
    let mut store = Store::load()?;
    let mut checks: Vec<_> = providers.iter().map(|provider| Check::look(provider, &store)).collect();
    if checks.iter().any(|check| !check.pending.is_empty()) {
        std::thread::sleep(settle);
        for check in &mut checks {
            check.capture(&mut store);
        }
    }

    let now = now_ms();
    let mut alerts = Vec::new();
    for provider in providers {
        for account in store.list(&provider.id) {
            let login = provider.describe(&account.credential);
            let state = Auth::of(&login, now);
            if matches!(state, Auth::ReauthSoon | Auth::NeedsReauth) {
                alerts.push(Alert {
                    provider: provider.id.clone(),
                    name: account.name.clone(),
                    state: state.id().to_owned(),
                    deadline: login.refresh_expires_at,
                });
            }
        }
    }
    Ok(Report { at: iso(now), providers: checks.into_iter().map(Check::finish).collect(), alerts })
}

/* --- state & pid --- */

/// A missing or unreadable state file reads as empty; the next write replaces it.
fn read_state() -> State {
    files::read_json(&paths::keeper_state()).ok().flatten().unwrap_or_default()
}

fn update_state(change: impl FnOnce(&mut State)) -> Result<()> {
    let mut state = read_state();
    change(&mut state);
    files::write_json(&paths::keeper_state(), &state)
}

fn parse_pid(content: &[u8]) -> Option<u32> {
    std::str::from_utf8(content).ok()?.trim().parse().ok().filter(|pid| *pid > 0)
}

fn read_pid() -> Option<u32> {
    parse_pid(&fs::read(paths::keeper_pid()).ok()?)
}

/// The running keeper's pid. A pid file left by a dead one, or by one that
/// never got to fill it in, is cleared away.
pub fn running() -> Option<u32> {
    let pid_file = paths::keeper_pid();
    let stale = match parse_pid(&fs::read(&pid_file).ok()?) {
        Some(pid) if process::is_alive(pid) => return Some(pid),
        Some(_) => true,
        None => fs::metadata(&pid_file)
            .and_then(|file| file.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > PID_GRACE)),
    };
    if stale {
        let _ = files::remove(&pid_file);
    }
    None
}

pub fn status() -> (Option<u32>, State) {
    (running(), read_state())
}

/* --- notifications --- */

/// Show a desktop notification where there's a tool for it. Never fails.
fn notify(title: &str, message: &str) {
    let mut command = if cfg!(target_os = "macos") {
        let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
        let mut command = Command::new("osascript");
        command.args(["-e", &format!("display notification {} with title {}", quote(message), quote(title))]);
        command
    } else if cfg!(target_os = "linux") {
        let mut command = Command::new("notify-send");
        command.args(["--", title, message]);
        command
    } else {
        return;
    };
    let quiet = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let Ok(mut child) = quiet.spawn() else { return };
    let deadline = Instant::now() + PATIENCE;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(POLL);
    }
}

/// An alert as a sentence, with the command that fixes it.
pub fn describe_alert(registry: &Registry, alert: &Alert, now: i64) -> String {
    let Alert { provider, name, state, deadline } = alert;
    let display = registry.find(provider).map_or(provider, |found| &found.name);
    let fix = format!("tg {provider} auth {name}");
    if state == Auth::NeedsReauth.id() {
        return format!("{display} login \"{name}\" has ended — log in again: {fix}");
    }
    let when = deadline.map_or_else(|| "soon".into(), |at| relative(at, now));
    format!("{display} login \"{name}\" ends {when} — log in again before then: {fix}")
}

/* --- the loop --- */

/// `2026-10-15T09:00:00.000Z claude:captured(a@x.com) codex:logged-out · ⚠ claude/a reauth-soon`
fn log_line(report: &Report) -> String {
    let mut line = report.at.clone();
    for tick in &report.providers {
        line += &format!(" {}:{}", tick.provider, tick.result);
        if let Some(detail) = &tick.detail {
            line += &format!("({detail})");
        }
        if !tick.homes_captured.is_empty() {
            line += &format!(" +homes({})", tick.homes_captured.join(","));
        }
    }
    for (index, alert) in report.alerts.iter().enumerate() {
        line += if index == 0 { " · " } else { " " };
        line += &format!("⚠ {}/{} {}", alert.provider, alert.name, alert.state);
    }
    line
}

fn pass(registry: &Registry, notifications: bool) -> Result<()> {
    // Told to stop halfway, it finishes first, so no capture is cut short.
    let _hold = process::Hold::signals();
    let report = tick(&registry.providers, SETTLE)?;
    ui::out(&log_line(&report));
    update_state(|state| {
        if notifications {
            let mut notified = BTreeMap::new();
            for alert in &report.alerts {
                let deadline = alert.deadline.map_or_else(|| "undefined".into(), |at| at.to_string());
                let key = format!("{}:{}:{}:{deadline}", alert.provider, alert.name, alert.state);
                let shown = state.notified.remove(&key).unwrap_or_else(|| {
                    notify("toguru keeper", &describe_alert(registry, alert, now_ms()));
                    report.at.clone()
                });
                notified.insert(key, shown);
            }
            state.notified = notified;
        }
        state.last_tick_at = Some(report.at.clone());
        state.last_tick = Some(report);
    })
}

/// Remove the pid file when told to stop. Each [`pass`] holds signals off, so
/// this never cuts one short.
#[cfg(unix)]
fn release_pid_on_exit(pid_file: &Path) {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::OnceLock;
    static PID_FILE: OnceLock<std::ffi::CString> = OnceLock::new();

    extern "C" fn stop(_: libc::c_int) {
        // SAFETY: unlink and _exit are async-signal-safe, and the path is set
        // before the handler is installed.
        unsafe {
            if let Some(path) = PID_FILE.get() {
                libc::unlink(path.as_ptr());
            }
            libc::_exit(0);
        }
    }
    let Ok(path) = std::ffi::CString::new(pid_file.as_os_str().as_bytes()) else { return };
    if PID_FILE.set(path).is_ok() {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: `stop` is a valid handler for these signals.
            unsafe { libc::signal(signal, stop as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
    }
}

#[cfg(not(unix))]
fn release_pid_on_exit(_: &Path) {}

/// Run in the foreground until told to stop. `once` checks a single time
/// without becoming *the* keeper.
pub fn run(interval: i64, once: bool, notifications: bool) -> Result<()> {
    if once {
        return pass(&Registry::load(), notifications);
    }
    if let Some(pid) = running() {
        return Err(Error::hint(format!("The keeper is already running (pid {pid})."), "Stop it with: tg keeper stop"));
    }
    let pid_file = paths::keeper_pid();
    let dir = paths::data_dir();
    fs::create_dir_all(&dir).map_err(|error| Error::io("create", &dir, &error))?;
    let mut file = files::create_private(&pid_file).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => Error::hint("Another keeper just started.", "Check it with: tg keeper status"),
        _ => Error::io("write", &pid_file, &error),
    })?;
    release_pid_on_exit(&pid_file);
    let written = writeln!(file, "{}", std::process::id());
    drop(file);
    if let Err(error) = written {
        let _ = files::remove(&pid_file);
        return Err(Error::io("write", &pid_file, &error));
    }

    update_state(|state| {
        state.pid = Some(std::process::id());
        state.started_at = Some(iso_now());
        state.interval_ms = Some(interval);
    })?;
    let pause = Duration::from_millis(interval.unsigned_abs());
    loop {
        // Definitions may change while it runs, so they are read every time.
        if let Err(error) = pass(&Registry::load(), notifications) {
            ui::out(&format!("{} tick failed: {error}", iso_now()));
        }
        std::thread::sleep(pause);
    }
}

pub enum Started {
    Now(u32),
    Already(u32),
}

/// Start a keeper in the background, unless one is running.
pub fn start(registry: &Registry, interval: i64) -> Result<Started> {
    if let Some(pid) = running() {
        return Ok(Started::Already(pid));
    }
    // It would inherit this shell's config dirs, and never see the default
    // logins if those point at a home.
    for provider in &registry.providers {
        provider.require_default_slot()?;
    }
    let log_file = paths::keeper_log();
    let failed = |why: &dyn std::fmt::Display| {
        Error::hint(format!("The keeper didn't start ({why})."), format!("See its log: {}", log_file.display()))
    };
    let dir = paths::data_dir();
    fs::create_dir_all(&dir).map_err(|error| Error::io("create", &dir, &error))?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
        .map_err(|error| Error::io("open", &log_file, &error))?;
    let errors = log.try_clone().map_err(|error| failed(&error))?;
    let mut command = Command::new(std::env::current_exe().map_err(|error| failed(&error))?);
    command.args(["keeper", "run", "--interval", &interval.to_string()]);
    command.stdin(Stdio::null()).stdout(log).stderr(errors);
    process::detach(&mut command);

    let mut child = command.spawn().map_err(|error| failed(&error))?;
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if read_pid() == Some(child.id()) {
            return Ok(Started::Now(child.id()));
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(failed(&status));
        }
        std::thread::sleep(POLL);
    }
    let _ = child.kill();
    Err(failed(&"timed out"))
}

/// Stop the running keeper; false when there was none.
pub fn stop() -> Result<bool> {
    let Some(pid) = running() else { return Ok(false) };
    process::terminate(pid);
    let deadline = Instant::now() + STOP_PATIENCE;
    while process::is_alive(pid) {
        if Instant::now() > deadline {
            return Err(Error::hint(
                format!("The keeper (pid {pid}) didn't stop."),
                format!("Force it with: kill -9 {pid}"),
            ));
        }
        std::thread::sleep(POLL);
    }
    if read_pid() == Some(pid) {
        files::remove(&paths::keeper_pid())?;
    }
    Ok(true)
}

/// Suggest the keeper, at most once a day and not while it runs. Advice only,
/// so nothing here may fail the command that asked.
pub fn suggest() {
    let (pid, state) = status();
    let last = state.last_hint_at.as_deref().and_then(parse_iso).unwrap_or(0);
    if pid.is_none() && now_ms() - last >= DAY && update_state(|state| state.last_hint_at = Some(iso_now())).is_ok() {
        ui::hint("tip: `tg keeper start` keeps saved logins captured in the background");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{credential, sandbox};
    use serde_json::json;
    use std::time::SystemTime;

    /// Date a file far back, to a time no write could give it.
    fn age(path: &Path) -> SystemTime {
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        old
    }

    #[test]
    fn intervals() {
        for (text, ms) in [("30s", 30_000), ("5m", 300_000), ("1h", 3_600_000), ("30000", 30_000), ("1.5 M", 90_000)] {
            assert_eq!(parse_interval(text).unwrap(), ms);
        }
        for bad in ["29s", "29999", "soon", "", "5d", "-5m", "1.2.3m"] {
            assert!(parse_interval(bad).is_err(), "{bad}");
        }
        assert_eq!([90_000, 300_000, 3_600_000].map(format_interval), ["90s", "5m", "1h"]);
    }

    #[test]
    fn a_tick_captures_a_rotation_then_leaves_the_vault_alone() {
        let home = sandbox();
        let providers = [home.provider()];
        let mut store = Store::load().unwrap();
        store.upsert("fake", "a", credential(json!({"who": "A", "refresh": "old"})), None, true).unwrap();
        store.upsert("fake", "gone", credential(json!({"who": "G"})), None, false).unwrap();
        home.sign_in(Some(json!({"who": "A", "refresh": "new"})));

        let report = tick(&providers, Duration::ZERO).unwrap();
        assert_eq!(
            (report.providers[0].result.as_str(), report.providers[0].detail.as_deref()),
            ("captured", Some("a"))
        );
        let store = Store::load().unwrap();
        assert_eq!(store.get("fake", "a").unwrap().credential, credential(json!({"who": "A", "refresh": "new"})));
        let alerts: Vec<_> = report.alerts.iter().map(|alert| (alert.name.as_str(), alert.state.as_str())).collect();
        assert_eq!(alerts, [("gone", "needs-reauth")]);

        // In sync: no settle wait and no write.
        let before = age(&paths::store_file());
        let started = Instant::now();
        assert_eq!(tick(&providers, Duration::from_secs(5)).unwrap().providers[0].result, "in-sync");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(fs::metadata(paths::store_file()).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn an_unfilled_pid_file_blocks_only_while_it_is_fresh() {
        let _home = sandbox();
        let pid_file = paths::keeper_pid();
        for content in ["", "not a pid"] {
            fs::write(&pid_file, content).unwrap();
            assert_eq!(running(), None);
            assert!(pid_file.exists(), "{content:?}");
            age(&pid_file);
            assert_eq!(running(), None);
            assert!(!pid_file.exists(), "{content:?}");
        }
    }

    #[test]
    fn a_login_that_is_still_changing_is_left_for_the_next_tick() {
        let home = sandbox();
        let providers = [home.provider()];
        let mut store = Store::load().unwrap();
        let old = credential(json!({"who": "A", "refresh": "old"}));
        store.upsert("fake", "a", old.clone(), None, true).unwrap();
        home.sign_in(Some(json!({"who": "A", "refresh": "half"})));
        let mut check = Check::look(&providers[0], &store);
        home.sign_in(Some(json!({"who": "B", "refresh": "new"})));
        check.capture(&mut store);
        assert_eq!(check.finish().result, "unstable");
        assert_eq!(Store::load().unwrap().get("fake", "a").unwrap().credential, old);
    }

    #[test]
    fn a_failing_provider_is_reported_not_fatal() {
        let home = sandbox();
        fs::create_dir_all(home.dir.join("live/login.json")).unwrap();
        let report = tick(&[home.provider()], Duration::ZERO).unwrap();
        assert_eq!(report.providers[0].result, "error");
    }
}
