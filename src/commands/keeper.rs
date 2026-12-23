//! `tg keeper …`

use serde_json::{Map, json};

use crate::error::Result;
use crate::keeper::{self, DEFAULT_INTERVAL, Started, describe_alert, format_interval, parse_interval};
use crate::paths;
use crate::provider::Registry;
use crate::ui::format::{Auth, relative};
use crate::ui::{self, face, ink, mark};
use crate::util::{now_ms, parse_iso};

pub fn start(registry: &Registry, interval: Option<&str>) -> Result<()> {
    let interval = parse_interval(interval.unwrap_or(DEFAULT_INTERVAL))?;
    match keeper::start(registry, interval)? {
        Started::Already(pid) => ui::info(&format!(
            "{} The keeper is already on watch {}.",
            ink::blue(mark::LIVE),
            ink::muted(&format!("(pid {pid})"))
        )),
        Started::Now(pid) => {
            let facts = ink::muted(&format!("(pid {pid}, every {})", format_interval(interval)));
            ui::success(&format!("The keeper is on watch {facts} {}", face::CHEER));
            ui::hint(&format!("Log: {}", paths::keeper_log().display()));
        }
    }
    Ok(())
}

pub fn stop() -> Result<()> {
    if keeper::stop()? {
        ui::success(&format!("The keeper is off duty {}", face::WAVE));
    } else {
        ui::info(&format!("{} The keeper wasn't running.", ink::muted(mark::IDLE)));
    }
    Ok(())
}

pub fn run(interval: Option<&str>, once: bool, notifications: bool) -> Result<()> {
    let interval = parse_interval(interval.unwrap_or(DEFAULT_INTERVAL))?;
    if !once {
        ui::info(&format!(
            "{} Keeper on watch every {} {}",
            ink::pink(mark::PETAL),
            format_interval(interval),
            ink::muted("(Ctrl-C to stop)")
        ));
    }
    keeper::run(interval, once, notifications)
}

fn result_text(result: &str) -> String {
    match result {
        "captured" => ink::green(&format!("{} captured a rotation", mark::REFRESH)),
        "adopted" => ink::green(&format!("{} adopted (switched outside tg)", mark::OK)),
        "in-sync" => ink::green(&format!("{} in sync", mark::OK)),
        "unsaved" => ink::yellow(&format!("{} live login isn't saved", mark::WARN)),
        "logged-out" => ink::muted(&format!("{} nobody signed in", mark::IDLE)),
        "unstable" => ink::yellow(&format!("{} mid-login, retrying", mark::SOON)),
        _ => ink::red(&format!("{} error", mark::ERROR)),
    }
}

pub fn status(registry: &Registry, as_json: bool) -> Result<()> {
    let (pid, state) = keeper::status();
    let now = now_ms();
    let started = state.started_at.as_deref().filter(|_| pid.is_some());
    let started_ms = started.and_then(parse_iso);
    let interval = state.interval_ms.filter(|_| pid.is_some());
    if as_json {
        let fields = [
            ("running", json!(pid.is_some())),
            ("pid", json!(pid)),
            ("startedAt", json!(started)),
            ("uptimeMs", json!(started_ms.map(|at| now - at))),
            ("intervalMs", json!(interval)),
            ("lastTickAt", json!(state.last_tick_at)),
            ("lastTick", json!(state.last_tick)),
            ("log", json!(paths::keeper_log())),
        ];
        let known = fields.into_iter().filter(|(_, value)| !value.is_null());
        ui::json(&known.map(|(key, value)| (key.to_owned(), value)).collect::<Map<_, _>>().into());
        return Ok(());
    }

    let keeper = ink::lavender("keeper");
    match pid {
        Some(pid) => {
            let pid = ink::muted(&format!("(pid {pid})"));
            ui::out(&format!("{} {keeper} {} {pid} {}", ink::green(mark::LIVE), ink::bold("on watch"), face::CHEER));
            let since = started_ms.map(|at| format!("started {}", relative(at, now)));
            let every = interval.map(|ms| format!("every {}", format_interval(ms)));
            let facts: Vec<_> = [since, every].into_iter().flatten().collect();
            if !facts.is_empty() {
                ui::out(&ink::muted(&format!("  {}", facts.join(" · "))));
            }
        }
        None => ui::out(&format!(
            "{} {keeper} {} {}",
            ink::muted(mark::IDLE),
            ink::bold("is not running"),
            ink::muted(face::SLEEPY)
        )),
    }
    if let Some(last) = &state.last_tick {
        if let Some(at) = parse_iso(&last.at) {
            ui::out(&ink::muted(&format!("  last tick {}", relative(at, now))));
        }
        for tick in &last.providers {
            let name = registry.find(&tick.provider).map_or(&tick.provider, |provider| &provider.name);
            let mut line = format!("{}{}  {}", ink::pink(mark::BAR), ink::bold(name), result_text(&tick.result));
            if let Some(detail) = &tick.detail {
                line += &ink::muted(&format!(" · {detail}"));
            }
            if !tick.homes_captured.is_empty() {
                line += &ink::muted(&format!(" · homes captured: {}", tick.homes_captured.join(", ")));
            }
            ui::out(&line);
        }
        for alert in &last.alerts {
            let paint = if alert.state == Auth::NeedsReauth.id() { ink::red } else { ink::yellow };
            ui::out(&format!("  {} {}", paint(mark::WARN), describe_alert(registry, alert, now)));
        }
    }
    if pid.is_none() {
        ui::hint("Start it with: tg keeper start");
    }
    Ok(())
}
