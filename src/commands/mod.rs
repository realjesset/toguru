//! What each command does.

pub mod accounts;
mod auth;
mod home;
pub mod hub;
mod keeper;
mod status;
mod switch;
mod transfer;
mod update;

use crate::cli::Invocation;
use crate::error::{Error, Result};
use crate::provider::{Provider, Registry};
use crate::store::{Account, Store};
use crate::ui::prompt::{Row, choose};
use crate::ui::{self, format, ink, mark};

/// Run a parsed command, returning the exit code.
pub fn dispatch(registry: &Registry, call: &Invocation) -> Result<i32> {
    let (first, second) = (call.arg(0), call.arg(1));
    if let Some(provider) = call.provider {
        return auth::run(provider, first, call.has("home")).map(|()| 0);
    }
    match call.spec.name {
        "auth" => auth::run(pick_provider(registry, first)?, second, call.has("home")),
        "switch" => switch::run(pick_provider(registry, first)?, second),
        "add" => accounts::add(pick_provider(registry, first)?, second, call.value("label"), call.has("force")),
        "list" => accounts::list(registry, first, call.has("json")),
        "current" => status::run(registry, first, call.has("json")),
        "sync" => return status::sync(registry, first),
        "rename" => accounts::rename(pick_provider(registry, first)?, second, call.arg(2)),
        "remove" => accounts::remove(pick_provider(registry, first)?, second, call.has("yes")),
        "export" => transfer::export(registry, first, call.value("out")),
        "import" => transfer::import(registry, first.unwrap_or_default(), call.has("overwrite")),
        "home" => home::run(pick_provider(registry, first)?, second, call.has("login"), call.has("leave")),
        "run" => {
            return home::launch(registry.get(first.unwrap_or_default())?, second.unwrap_or_default(), &call.rest);
        }
        "env" => home::env(registry.get(first.unwrap_or_default())?, second.unwrap_or_default(), call.value("shell")),
        "keeper start" => keeper::start(registry, call.value("interval")),
        "keeper stop" => keeper::stop(),
        "keeper status" => keeper::status(registry, call.has("json")),
        "keeper run" => keeper::run(call.value("interval"), call.has("once"), !call.has("no-notify")),
        "providers" => transfer::providers(registry, call.has("json")),
        "providers init" => transfer::init_provider(registry, first.unwrap_or_default()),
        "update" => update::run(call.has("check"), call.value("pm")),
        name => Err(Error::new(format!("'tg {name}' isn't wired up."))),
    }
    .map(|()| 0)
}

/// The provider named, or picked from a menu.
pub fn pick_provider<'r>(registry: &'r Registry, name: Option<&str>) -> Result<&'r Provider> {
    if let Some(name) = name {
        return registry.get(name);
    }
    let rows = registry.providers.iter().map(|provider| Row::new(ui::heading(provider), &provider.name, provider));
    choose("Which provider?", "a provider", rows.collect())
}

/// The one provider named, or all of them.
fn providers_for<'r>(registry: &'r Registry, name: Option<&str>) -> Result<Vec<&'r Provider>> {
    match name {
        Some(name) => Ok(vec![registry.get(name)?]),
        None => Ok(registry.providers.iter().collect()),
    }
}

/// A saved account by name, or by its label or email when only one has it.
fn find_account<'s>(store: &'s Store, provider: &Provider, query: &str) -> Result<&'s Account> {
    if let Some(exact) = store.get(&provider.id, query) {
        return Ok(exact);
    }
    let same = |text: Option<&str>| text.is_some_and(|text| text.to_lowercase() == query.to_lowercase());
    let mut matches = store.list(&provider.id).into_iter().filter(|account| {
        same(account.label.as_deref()) || same(provider.describe(&account.credential).email.as_deref())
    });
    match (matches.next(), matches.next()) {
        (Some(only), None) => Ok(only),
        _ => Err(Error::hint(
            format!("No saved {} account named \"{query}\".", provider.name),
            format!("See your accounts with: tg list {}", provider.id),
        )),
    }
}

/// Pick one of a provider's saved accounts from a menu.
fn pick_account(
    store: &Store,
    provider: &Provider,
    message: &str,
    filter: impl Fn(&Account) -> bool,
) -> Result<String> {
    let accounts: Vec<_> = store.list(&provider.id).into_iter().filter(|account| filter(account)).collect();
    if accounts.is_empty() {
        return Err(Error::hint(
            format!("No saved {} accounts to pick from.", provider.name),
            format!("Log in and save one with: tg {} auth", provider.id),
        ));
    }
    let active = store.active(&provider.id);
    let width = format::name_width(&accounts);
    let rows = accounts.iter().map(|account| {
        let live = active == Some(&account.name);
        Row::new(format::row(provider, account, live, width), &account.name, account.name.clone())
    });
    choose(message, "an account name", rows.collect())
}

/// The account named, or picked from a menu; returns its name.
fn name_or_pick(
    store: &Store,
    provider: &Provider,
    name: Option<&str>,
    message: &str,
    filter: impl Fn(&Account) -> bool,
) -> Result<String> {
    match name {
        Some(name) => find_account(store, provider, name).map(|account| account.name.clone()),
        None => pick_account(store, provider, message, filter),
    }
}

/// One line about the background keeper.
fn keeper_line() -> String {
    let line = match crate::keeper::running() {
        Some(pid) => format!("  {} keeper is watching (pid {pid})", ink::green(mark::OK)),
        None => format!("  {} keeper is off — tg keeper start", mark::IDLE),
    };
    ink::muted(&line)
}

/// ` (label)`, unless the name says it already.
fn label_suffix(label: Option<&str>, name: &str) -> String {
    label.filter(|label| *label != name).map(|label| format!(" ({label})")).unwrap_or_default()
}
