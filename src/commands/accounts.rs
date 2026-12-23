//! `tg add`, `list`, `rename` and `remove`.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::{label_suffix, name_or_pick, providers_for};
use crate::error::{Error, Result};
use crate::homes;
use crate::live::require_whole;
use crate::placement::{Intent, check_free, place, valid_name};
use crate::process::Shield;
use crate::provider::{Descriptor, Provider, Registry};
use crate::store::{Account, Store};
use crate::ui::format::{Auth, name_width, row};
use crate::ui::prompt::{Terminal, agree, ask};
use crate::ui::{self, face, ink};
use crate::util::now_ms;

/// Save the live login under a name. It becomes active: it is what's signed in.
pub fn add(provider: &Provider, name: Option<&str>, label: Option<&str>, force: bool) -> Result<()> {
    let live = provider.read(None)?;
    let mut store = Store::load()?;
    require_whole(provider, &store, &live, None)?;
    let credential = live.credential.ok_or_else(|| {
        Error::hint(
            format!("No active {} session found.", provider.name),
            format!("Log in with the {0} CLI first, or let tg do it: tg {0} auth", provider.id),
        )
    })?;
    let intent = Intent::Add { name, label, force };
    let Some(saved) = place(provider, &mut store, credential, &intent, &mut Terminal::new())? else {
        ui::warn("Aborted.");
        return Ok(());
    };
    ui::success(&format!(
        "Saved {} account {}{}  {}",
        provider.name,
        ink::bold(&saved.name),
        label_suffix(saved.label.as_deref(), &saved.name),
        ink::pink(face::CHEER)
    ));
    if let Some(other) = saved.also_saved_as {
        ui::hint(&format!("The same login is also saved as \"{other}\"."));
    }
    Ok(())
}

fn account_json(account: &Account, login: &Descriptor, active: bool) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), json!(account.name));
    out.insert("label".into(), json!(account.label));
    out.insert("active".into(), json!(active));
    out.insert("home".into(), json!(account.home));
    out.insert("authKind".into(), json!(if login.api_key { "api-key" } else { "oauth" }));
    let known = [
        ("email", json!(login.email)),
        ("accountId", json!(login.account_id)),
        ("orgName", json!(login.org)),
        ("identity", json!(login.identity)),
        ("plan", json!(login.plan)),
        ("expiresAt", json!(login.expires_at)),
        ("refreshExpiresAt", json!(login.refresh_expires_at)),
        ("canRefresh", json!(login.can_refresh)),
    ];
    out.extend(known.into_iter().filter(|(_, value)| !value.is_null()).map(|(key, value)| (key.into(), value)));
    out.insert("authState".into(), json!(Auth::of(login, now_ms()).id()));
    out.insert("addedAt".into(), json!(account.added_at));
    out.insert("updatedAt".into(), json!(account.updated_at));
    Value::Object(out)
}

pub fn list(registry: &Registry, only: Option<&str>, as_json: bool) -> Result<()> {
    let providers = providers_for(registry, only)?;
    let store = Store::load()?;
    if as_json {
        let all = providers.iter().map(|provider| {
            let active = store.active(&provider.id);
            let accounts: Vec<_> = store
                .list(&provider.id)
                .iter()
                .map(|account| {
                    account_json(account, &provider.describe(&account.credential), active == Some(&account.name))
                })
                .collect();
            json!({ "provider": provider.id, "active": active, "accounts": accounts })
        });
        ui::json(&all.collect());
        return Ok(());
    }
    for provider in providers {
        let accounts = store.list(&provider.id);
        let active = store.active(&provider.id);
        ui::out(&ui::heading(provider));
        if accounts.is_empty() {
            ui::out(&ink::muted(&format!("  no accounts yet — tg {} auth", provider.id)));
        }
        let width = name_width(&accounts);
        for account in accounts {
            ui::out(&format!("  {}", row(provider, account, active == Some(&account.name), width)));
        }
        ui::out("");
    }
    Ok(())
}

pub fn rename(provider: &Provider, from: Option<&str>, to: Option<&str>) -> Result<()> {
    let mut store = Store::load()?;
    let question = format!("Rename which {} account?", provider.name);
    let source = name_or_pick(&store, provider, from, &question, |_| true)?;
    let target = match to.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => valid_name(name)?.to_owned(),
        None => {
            let question = format!("New name for \"{source}\"");
            ask(&question, "the new name", None, &|name| check_free(&store, provider, name))?
        }
    };
    if target == source {
        ui::info(&format!("\"{source}\" already has that name."));
        return Ok(());
    }
    store.rename(&provider.id, &source, &target)?;
    ui::success(&format!("Renamed {} account {source} → {}.", provider.name, ink::bold(&target)));
    Ok(())
}

/// Forget a saved account. The live login is never touched; a profile with a
/// home takes that home, and the login in it, along.
pub fn remove(provider: &Provider, name: Option<&str>, yes: bool) -> Result<()> {
    let mut store = Store::load()?;
    let question = format!("Remove which {} account?", provider.name);
    let name = name_or_pick(&store, provider, name, &question, |_| true)?;
    let home = store.get(&provider.id, &name).and_then(|account| account.home.clone());
    if !yes {
        let question = if home.is_some() {
            format!("Forget \"{name}\" and delete its home (that login goes with it)?")
        } else {
            format!("Forget \"{name}\"? (your live session is untouched)")
        };
        if !agree(&question, "confirmation (pass --yes)", false)? {
            ui::warn("Aborted.");
            return Ok(());
        }
    }
    let was_live = store.transaction(|store| {
        // Looked up again: another tg may have changed it while the question was open.
        let home = store.get(&provider.id, &name).and_then(|account| account.home.clone());
        let was_live = store.active(&provider.id) == Some(&name);
        // A default slot that can't be read says nothing about this profile.
        if let Ok(live) = provider.read(None) {
            require_whole(provider, store, &live, Some(&name))?;
        }
        store.require_lock()?;
        let _shield = Shield::raise();
        // The home goes first: if that fails, the profile still knows it and this can be retried.
        if let Some(home) = home {
            homes::discard(provider, Path::new(&home))?;
        }
        store.remove(&provider.id, &name)?;
        store.save()?;
        Ok(was_live)
    })?;
    ui::success(&format!("Removed {} account {}.", provider.name, ink::bold(&name)));
    if was_live {
        ui::hint(&format!(
            "{} is still signed in as it; save it again any time with: tg add {}",
            provider.name, provider.id
        ));
    }
    Ok(())
}
