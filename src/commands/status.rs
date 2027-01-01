//! `tg status` and `tg sync`: the live logins, compared with the vault.

use serde_json::{Value, json};

use super::{hub, keeper_line, providers_for};
use crate::error::{Error, Result};
use crate::live::{self, LiveState, capture_home, home_profiles, reconcile};
use crate::provider::{Provider, Registry};
use crate::store::Store;
use crate::ui::format::{Auth, row, summary};
use crate::ui::prompt::can_prompt;
use crate::ui::{self, ink, mark};
use crate::util::now_ms;

/// A pure read: nothing is captured or written.
fn status_json(store: &Store, provider: &Provider) -> Value {
    let active = store.active(&provider.id);
    let live = match provider.read(None) {
        Ok(live) => live,
        Err(error) => return json!({ "provider": provider.id, "active": active, "error": error.to_string() }),
    };
    let (matched, interrupted) = match live::compare(provider, store, &live).0 {
        LiveState::Saved { name, .. } => (store.get(&provider.id, &name), None),
        LiveState::Torn { name } => (None, Some(name)),
        LiveState::Unsaved { .. } | LiveState::LoggedOut => (None, None),
    };
    let live = live.credential;
    let saved = active.and_then(|name| store.get(&provider.id, name));
    let login = live.as_ref().or(saved.map(|account| &account.credential)).map(|source| provider.describe(source));
    let homes: Vec<_> = store
        .list(&provider.id)
        .iter()
        .filter(|account| account.home.is_some())
        .map(|account| json!({ "name": account.name, "home": account.home }))
        .collect();
    json!({
        "provider": provider.id,
        "active": active,
        "loggedIn": live.is_some(),
        "inSync": live.as_ref().map(|credential| {
            matched.is_some_and(|account| active == Some(&account.name) && account.credential == *credential)
        }),
        "authState": login.as_ref().map(|login| Auth::of(login, now_ms()).id()),
        "expiresAt": login.as_ref().and_then(|login| login.expires_at),
        "refreshExpiresAt": login.as_ref().and_then(|login| login.refresh_expires_at),
        "live": live.as_ref().map(|_| json!({
            "email": login.as_ref().and_then(|login| login.email.as_ref()),
            "saved": matched.is_some(),
            "name": matched.map(|account| &account.name),
        })),
        "interruptedSwitch": interrupted,
        "homes": homes,
    })
}

fn print_problem(error: &Error) {
    ui::out(&format!("  {} {error}", ink::red(mark::ERROR)));
    if let Error::User { hint: Some(hint), .. } = error {
        ui::out(&ink::muted(&format!("    {} {hint}", mark::HINT)));
    }
}

fn print_live(store: &Store, provider: &Provider, state: &LiveState) {
    let now = now_ms();
    let note = |glyph: &str, text: &str| ui::out(&ink::muted(&format!("    {glyph} {text}")));
    match state {
        LiveState::LoggedOut => ui::out(&ink::muted(&format!("  {} nobody signed in", mark::IDLE))),
        LiveState::Unsaved { descriptor, .. } => {
            ui::out(&format!(
                "  {} {} {}",
                ink::yellow(mark::LIVE),
                ink::bold(descriptor.email.as_deref().unwrap_or("unknown account")),
                ink::muted("· live, not saved yet")
            ));
            ui::out(&format!("    {}", summary(descriptor, now)));
            note(mark::HINT, &format!("save it: tg add {}", provider.id));
        }
        LiveState::Torn { name } => {
            ui::out(&ink::yellow(&format!("  {} a switch to {name} was interrupted", mark::WARN)));
            note(mark::HINT, &format!("finish it: tg switch {} {name}", provider.id));
        }
        LiveState::Saved { name, captured, adopted } => {
            let Some(account) = store.get(&provider.id, name) else { return };
            let login = provider.describe(&account.credential);
            ui::out(&format!("  {}", row(provider, account, true, 0)));
            ui::out(&format!("    {}", summary(&login, now)));
            if *adopted {
                note(mark::REFRESH, "switched outside tg — now marked active");
            } else if *captured {
                note(mark::REFRESH, "captured a fresh token from the live session");
            }
            if matches!(Auth::of(&login, now), Auth::NeedsReauth | Auth::ReauthSoon) {
                note(mark::HINT, &format!("sign in again: tg {} auth {name}", provider.id));
            }
        }
    }
}

fn print_status(store: &mut Store, provider: &Provider) -> Result<()> {
    ui::out(&ui::heading(provider));
    let state = match reconcile(provider, store) {
        Ok(state) => state,
        Err(error) => {
            print_problem(&error);
            return Ok(());
        }
    };
    print_live(store, provider, &state);

    // Homes are live too, each in its own config dir.
    for name in home_profiles(provider, store) {
        if let Err(error) = capture_home(provider, store, &name, None) {
            print_problem(&error);
        }
        let Some(account) = store.get(&provider.id, &name) else { continue };
        ui::out(&format!("  {} {}", row(provider, account, false, 0), ink::muted("· own home")));
        ui::out(&format!("    {}", summary(&provider.describe(&account.credential), now_ms())));
    }

    // A line about the rest, so trouble with idle accounts isn't hidden.
    let live = match &state {
        LiveState::Saved { name, .. } => Some(name),
        _ => None,
    };
    let others: Vec<_> = store
        .list(&provider.id)
        .into_iter()
        .filter(|account| account.home.is_none() && Some(&account.name) != live)
        .collect();
    if !others.is_empty() {
        let ended = |credential| Auth::of(&provider.describe(credential), now_ms()) == Auth::NeedsReauth;
        let note = match others.iter().filter(|account| ended(&account.credential)).count() {
            0 => String::new(),
            1 => ink::red(" · 1 needs re-auth"),
            count => ink::red(&format!(" · {count} need re-auth")),
        };
        ui::out(&ink::muted(&format!("    + {} more saved{note}", others.len())));
    }
    Ok(())
}

pub fn run(registry: &Registry, only: Option<&str>, as_json: bool) -> Result<()> {
    let providers = providers_for(registry, only)?;
    let mut store = Store::load()?;
    if as_json {
        ui::json(&providers.iter().map(|provider| status_json(&store, provider)).collect());
        return Ok(());
    }
    ui::out(&format!("{}\n{}\n", ui::banner(), keeper_line()));
    for (index, provider) in providers.into_iter().enumerate() {
        if index > 0 {
            ui::out("");
        }
        print_status(&mut store, provider)?;
    }
    if can_prompt() {
        ui::out("");
        hub::open(registry, false)?;
    }
    Ok(())
}

/// Capture what happened without tg. One provider's trouble doesn't stop the
/// others, but it does show in the exit code.
pub fn sync(registry: &Registry, only: Option<&str>) -> Result<i32> {
    let mut store = Store::load()?;
    let mut code = 0;
    let quiet = ink::muted("·");
    for provider in providers_for(registry, only)? {
        let head = format!("{}:", provider.name);
        match reconcile(provider, &mut store) {
            Ok(LiveState::Saved { name, adopted: true, .. }) => {
                ui::success(&format!("{head} {} is live (switched outside tg) — marked active.", ink::bold(&name)));
            }
            Ok(LiveState::Saved { name, captured: true, .. }) => {
                ui::success(&format!("{head} captured a fresh token for {}.", ink::bold(&name)));
            }
            Ok(LiveState::Saved { name, .. }) => {
                ui::info(&format!("{quiet} {head} {} already up to date.", ink::bold(&name)));
            }
            Ok(LiveState::Unsaved { descriptor, .. }) => {
                let who = descriptor.email.as_deref().unwrap_or("an account");
                ui::warn(&format!("{head} signed in as {who} that isn't saved."));
                ui::hint(&format!("Save it with: tg add {}", provider.id));
            }
            Ok(LiveState::Torn { name }) => {
                ui::warn(&format!("{head} a switch to {} was interrupted.", ink::bold(&name)));
                ui::hint(&format!("finish it: tg switch {} {name}", provider.id));
            }
            Ok(LiveState::LoggedOut) => ui::info(&format!("{quiet} {head} nobody is signed in.")),
            Err(error) => {
                ui::error(&format!("{head} {error}"));
                if let Error::User { hint: Some(hint), .. } = &error {
                    ui::hint(hint);
                }
                code = 1;
                continue;
            }
        }
        for name in home_profiles(provider, &store) {
            match capture_home(provider, &mut store, &name, None) {
                Ok(true) => {
                    ui::success(&format!("{head} captured a fresh token from {}'s home.", ink::bold(&name)));
                }
                Ok(false) => {}
                Err(error) => {
                    ui::error(&format!("{head} {name}'s home: {error}"));
                    code = 1;
                }
            }
        }
    }
    Ok(code)
}
