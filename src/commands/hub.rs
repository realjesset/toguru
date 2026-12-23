//! The hub: bare `tg`. Every saved account in one menu, until the user leaves.

use super::{accounts, auth, home, keeper_line, pick_provider, switch};
use crate::error::{Error, Result};
use crate::keeper;
use crate::live::{LiveState, capture_home, home_profiles, reconcile};
use crate::provider::{Provider, Registry};
use crate::store::Store;
use crate::ui::format::{name_width, row, summary};
use crate::ui::prompt::{Row, choose};
use crate::ui::{self, face, ink, mark};
use crate::util::now_ms;

enum Pick<'r> {
    Account(&'r Provider, String),
    Save(&'r Provider),
    Login,
    Exit,
}

#[derive(Clone, Copy)]
enum Action {
    Switch,
    Run,
    Reauth,
    MoveIn,
    MoveOut,
    Rename,
    Remove,
    Back,
}

/// A provider's accounts, plus a row for a live login that isn't saved.
fn provider_rows<'r>(store: &mut Store, provider: &'r Provider) -> Vec<Row<Pick<'r>>> {
    let mut rows = vec![Row::Text(ui::heading(provider))];
    // Capture first, so the menu shows how things are.
    let state = reconcile(provider, store).and_then(|state| {
        for name in home_profiles(provider, store) {
            capture_home(provider, store, &name, None)?;
        }
        Ok(state)
    });
    let state = match state {
        Ok(state) => state,
        Err(error) => {
            rows.push(Row::Text(ink::red(&format!("  {} {error}", mark::ERROR))));
            return rows;
        }
    };

    let accounts = store.list(&provider.id);
    let active = store.active(&provider.id);
    let width = name_width(&accounts);
    for account in &accounts {
        let mut about = summary(&provider.describe(&account.credential), now_ms());
        if account.home.is_some() {
            about += &ink::muted(" · lives in its own home");
        }
        let text = row(provider, account, active == Some(&account.name), width);
        rows.push(Row::new(text, &account.name, Pick::Account(provider, account.name.clone())).described(about));
    }
    match state {
        LiveState::Unsaved { descriptor, .. } => {
            let who = descriptor.email.map(|email| format!(" ({email})")).unwrap_or_default();
            let about = "Signed in, but not saved in tg yet — save it so switching away doesn't lose it.";
            rows.push(
                Row::new(ink::yellow(&format!("✚ Save the live session{who}")), "save", Pick::Save(provider))
                    .described(ink::muted(about)),
            );
        }
        LiveState::Torn { name } => {
            let text = format!(
                "  {} a switch to {name} was interrupted — finish it: tg switch {} {name}",
                mark::WARN,
                provider.id
            );
            rows.push(Row::Text(ink::yellow(&text)));
        }
        _ if accounts.is_empty() => rows.push(Row::Text(ink::muted("  no accounts yet"))),
        _ => {}
    }
    rows
}

/// Pick what to do with one account, and do it.
fn manage(provider: &Provider, name: &str) -> Result<()> {
    let store = Store::load()?;
    let Some(account) = store.get(&provider.id, name) else { return Ok(()) };
    let live = store.active(&provider.id) == Some(name);
    let at_home = account.home.is_some();

    let mut rows = Vec::new();
    // The live account needs no switch, and one with a home never gets any.
    if !live && !at_home {
        rows.push(Row::new(format!("{} Switch to this account", ink::pink("⇄")), "switch", Action::Switch));
    }
    let reauth = format!("{} Re-authenticate (opens browser)", ink::blue(mark::REFRESH));
    rows.push(Row::new(reauth, "re-auth", Action::Reauth));
    match provider.homes() {
        Some(homes) if at_home => {
            let run = format!("{} Run {} in its home", ink::pink("▶"), homes.command);
            let leave = format!("{} Leave its home (back to switching)", ink::blue(mark::HOME));
            rows.push(Row::new(run, "run", Action::Run));
            rows.push(Row::new(leave, "leave home", Action::MoveOut));
        }
        Some(_) => {
            let enter = format!("{} Move into its own home (no more copies)", ink::blue(mark::HOME));
            let blocked = live.then_some("(live now — switch away first)");
            rows.push(Row::new(enter, "move home", Action::MoveIn).disabled(blocked));
        }
        None => {}
    }
    rows.push(Row::new(format!("{} Rename", ink::lavender("✎")), "rename", Action::Rename));
    rows.push(Row::new(format!("{} Remove", ink::red(mark::ERROR)), "remove", Action::Remove));
    rows.push(Row::new(format!("{} Back", ink::muted("←")), "back", Action::Back));

    match choose(&format!("{} · {name}", provider.name), "an action", rows)? {
        Action::Switch => switch::run(provider, Some(name)),
        Action::Run => home::launch(provider, name, &[]).map(drop),
        Action::Reauth => auth::run(provider, Some(name), false),
        Action::MoveIn => home::run(provider, Some(name), false, false),
        Action::MoveOut => home::run(provider, Some(name), false, true),
        Action::Rename => accounts::rename(provider, Some(name), None),
        Action::Remove => accounts::remove(provider, Some(name), false),
        Action::Back => Ok(()),
    }
}

pub fn open(registry: &Registry, masthead: bool) -> Result<()> {
    if masthead {
        ui::out(&format!("{}\n{}\n", ui::banner(), keeper_line()));
    }
    for problem in &registry.problems {
        ui::warn(&format!("Skipped a provider definition — {problem}"));
    }
    loop {
        let mut store = Store::load()?;
        let mut rows = Vec::new();
        for provider in &registry.providers {
            rows.extend(provider_rows(&mut store, provider));
        }
        rows.push(Row::Text(String::new()));
        rows.push(Row::new(format!("{} Log in to a new account", ink::pink("✚")), "log in", Pick::Login));
        rows.push(Row::new(format!("{} Exit", ink::muted("✕")), "exit", Pick::Exit));

        let done = match choose("Pick an account", "a selection", rows)? {
            Pick::Exit => {
                keeper::suggest();
                ui::out(&ink::muted(&format!("bye {}", face::WAVE)));
                return Ok(());
            }
            Pick::Login => pick_provider(registry, None).and_then(|provider| auth::run(provider, None, false)),
            Pick::Save(provider) => accounts::add(provider, None, None, false),
            Pick::Account(provider, name) => manage(provider, &name),
        };
        // A cancelled login or a bad name is no reason to close the hub.
        match done {
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => ui::failure(&error),
            Ok(()) => {}
        }
        ui::out("");
    }
}
