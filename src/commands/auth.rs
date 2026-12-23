//! `tg auth`: sign in through the provider's own CLI and save the result.

use std::path::Path;

use super::label_suffix;
use crate::error::{Error, Result};
use crate::homes;
use crate::live::{LiveState, reconcile};
use crate::placement::{Intent, place, valid_name};
use crate::provider::Provider;
use crate::store::Store;
use crate::ui::prompt::Terminal;
use crate::ui::{self, face, ink, mark};

/// Sign in, then save the session:
/// - no name: under its own profile when it has one, else a new one (its email).
/// - an existing profile: sign in again for it, inside its home if it has one.
/// - a new name: under that name, in a new home with `in_home`.
pub fn run(provider: &Provider, name: Option<&str>, in_home: bool) -> Result<()> {
    if !provider.can_login() {
        // Its login method explains what to do instead.
        return provider.login(None, None);
    }
    let query = name.map(str::trim).filter(|name| !name.is_empty());
    let mut store = Store::load()?;
    // An email finds the profile it belongs to; with `in_home`, it names a new one.
    let known = query
        .filter(|_| !in_home)
        .and_then(|query| super::find_account(&store, provider, query).ok())
        .map(|account| account.name.clone());
    let name = match &known {
        Some(name) => Some(name.as_str()),
        None => query.map(valid_name).transpose()?,
    };
    let existing = name.and_then(|name| store.get(&provider.id, name));
    if let Some((name, home)) = existing.and_then(|account| Some((account.name.clone(), account.home.clone()?))) {
        return reauth_in_home(provider, &mut store, &name, Path::new(&home));
    }
    if in_home {
        let name = name.ok_or_else(|| {
            Error::hint("A new home needs a profile name.", format!("e.g. tg {} auth work --home", provider.id))
        })?;
        return login_in_new_home(provider, &mut store, name);
    }

    // The live session is about to be replaced: save any refresh it picked up,
    // or its profile is left with a token that no longer works.
    if let LiveState::Unsaved { credential, descriptor } = reconcile(provider, &mut store)? {
        super::switch::rescue(provider, &mut store, credential, &descriptor)?;
        // Its token may have been refreshed while the question was open.
        reconcile(provider, &mut store)?;
    }
    let petal = ink::pink(mark::PETAL);
    let reauth = name.and_then(|name| store.get(&provider.id, name));
    let email = match reauth {
        Some(account) => {
            ui::info(&format!("{petal} Re-authenticating {} profile {}…", provider.name, ink::bold(&account.name)));
            provider.describe(&account.credential).email.or_else(|| account.label.clone())
        }
        None => {
            ui::info(&format!("{petal} Logging in to {}…", provider.name));
            None
        }
    };
    let intent = match (reauth, name) {
        (Some(_), Some(profile)) => Intent::Reauth { profile },
        _ => Intent::Login { name },
    };
    provider.login(email.as_deref(), None)?;

    let credential = provider.read(None)?.credential.ok_or_else(|| {
        Error::hint(
            format!("Login finished but no active {} session was found.", provider.name),
            "If the browser flow was cancelled or failed, try again.",
        )
    })?;
    let Some(saved) = place(provider, &mut store, credential, &intent, &mut Terminal::new())? else {
        ui::warn("Not saved.");
        return Ok(());
    };
    if let Some(mismatch) = &saved.mismatch {
        ui::warn(&format!(
            "You signed in as {}, not {} — \"{}\" was left as it was.",
            mismatch.got.as_deref().unwrap_or("a different account"),
            mismatch.expected.as_ref().unwrap_or(&mismatch.profile),
            mismatch.profile
        ));
    }
    ui::success(&format!(
        "{} {} account {}{} — it's live now  {}",
        if saved.created { "Saved" } else { "Re-authenticated" },
        provider.name,
        ink::bold(&saved.name),
        label_suffix(saved.label.as_deref(), &saved.name),
        ink::pink(face::SPARKLE)
    ));
    Ok(())
}

fn reauth_in_home(provider: &Provider, store: &mut Store, name: &str, home: &Path) -> Result<()> {
    let before =
        store.get(&provider.id, name).map(|account| provider.describe(&account.credential)).unwrap_or_default();
    ui::info(&format!("{} Re-authenticating {} in its home…", ink::pink(mark::PETAL), ink::bold(name)));
    provider.login(before.email.as_deref(), Some(home))?;
    let credential = provider
        .read(Some(home))?
        .credential
        .ok_or_else(|| Error::hint(format!("Login finished but {name}'s home has no session."), "Try again."))?;
    let fresh = provider.describe(&credential);
    store.upsert(&provider.id, name, credential, fresh.email.clone(), false)?;
    if before.identity.is_some() && fresh.identity.is_some() && before.identity != fresh.identity {
        let who = fresh.email.as_deref().unwrap_or("a different account");
        ui::warn(&format!("The home of \"{name}\" is now signed in as {who}."));
    }
    ui::success(&format!("Re-authenticated {} in its home  {}", ink::bold(name), ink::pink(face::SPARKLE)));
    Ok(())
}

fn login_in_new_home(provider: &Provider, store: &mut Store, name: &str) -> Result<()> {
    homes::require_homes(provider)?;
    let id = &provider.id;
    if store.get(id, name).is_some() {
        return Err(Error::hint(
            format!("\"{name}\" already exists."),
            format!("Move it into a home instead: tg home {id} {name}"),
        ));
    }
    let dir = homes::free_home_path(provider, store, name)?;
    homes::prepare(provider, &dir)?;
    ui::info(&format!(
        "{} Logging in to {} inside a new home for {}…",
        ink::pink(mark::PETAL),
        provider.name,
        ink::bold(name)
    ));
    let signed_in = provider.login(None, Some(&dir)).and_then(|()| {
        provider.read(Some(&dir))?.credential.ok_or_else(|| {
            Error::hint("Login finished but the new home has no session.", "If the browser flow failed, try again.")
        })
    });
    let credential = match signed_in {
        Ok(credential) => credential,
        Err(error) => {
            // Nothing in it is worth keeping, and the reason it failed matters more.
            let _ = homes::discard(provider, &dir);
            return Err(error);
        }
    };
    let email = provider.describe(&credential).email;
    let name = store.transaction(|store| {
        // Another tg may have taken the name while the browser was open. The
        // login is done, so keep it under the next free one.
        let mut free = name.to_owned();
        let mut next = 2;
        while store.get(id, &free).is_some() {
            free = format!("{name}-{next}");
            next += 1;
        }
        store.upsert(id, &free, credential, email, false)?;
        store.set_home(id, &free, Some(dir.to_string_lossy().into_owned()))?;
        Ok(free)
    })?;
    ui::success(&format!("Saved {} in its own home  {}", ink::bold(&name), ink::pink(face::SPARKLE)));
    ui::hint(&format!("Use it with: tg run {id} {name}   or: eval \"$(tg env {id} {name})\""));
    Ok(())
}
