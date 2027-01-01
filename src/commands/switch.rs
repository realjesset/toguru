//! `tg switch`: sign a provider in as another saved account.

use serde_json::Value;

use super::{find_account, label_suffix, name_or_pick};
use crate::error::Result;
use crate::keeper;
use crate::live::{Swap, reconcile, swap};
use crate::placement::{Intent, place};
use crate::provider::{Descriptor, Provider};
use crate::store::Store;
use crate::ui::format::{Auth, relative};
use crate::ui::prompt::{Terminal, agree, can_prompt};
use crate::ui::{self, face, ink, mark};
use crate::util::now_ms;

/// The live login isn't saved and is about to be replaced: offer to save it,
/// or say that it is going.
pub fn rescue(provider: &Provider, store: &mut Store, credential: Value, login: &Descriptor) -> Result<()> {
    match place(provider, store, credential, &Intent::Rescue, &mut Terminal::new())? {
        Some(saved) => ui::success(&format!("Saved {}.", ink::bold(&saved.name))),
        None => {
            let who = login.email.as_deref().unwrap_or("an unsaved account");
            ui::warn(&format!("The live session ({who}) isn't saved and is being replaced."));
            ui::hint(&format!("Next time, save it first with: tg add {}", provider.id));
        }
    }
    Ok(())
}

pub fn run(provider: &Provider, name: Option<&str>) -> Result<()> {
    let mut store = Store::load()?;
    if name.is_none() {
        // The menu should show what's live right now.
        reconcile(provider, &mut store)?;
    }
    let question = format!("Switch {} to", provider.name);
    let name = name_or_pick(&store, provider, name, &question, |account| account.home.is_none())?;

    let mut outcome = swap(provider, &mut store, &name, false)?;
    if let Swap::WouldLose(credential, login) = outcome {
        rescue(provider, &mut store, credential, &login)?;
        outcome = swap(provider, &mut store, &name, true)?;
    }

    if outcome == Swap::AlreadyLive {
        ui::info(&format!("{} {} is already on {}.", ink::pink(mark::FLOWER), provider.name, ink::bold(&name)));
    } else {
        let label = find_account(&store, provider, &name)?.label.as_deref();
        ui::success(&format!(
            "Switched {} → {}{}  {}",
            provider.name,
            ink::bold(&ink::pink(&name)),
            ink::muted(&label_suffix(label, &name)),
            ink::pink(face::SPARKLE)
        ));
    }
    advise(provider, &store, &name)?;
    keeper::suggest();
    Ok(())
}

/// Say right away whether the account will keep working, and offer to sign in
/// again when it won't.
fn advise(provider: &Provider, store: &Store, name: &str) -> Result<()> {
    let login = provider.describe(&find_account(store, provider, name)?.credential);
    let reauth = format!("tg {} auth {name}", provider.id);
    let now = now_ms();
    match Auth::of(&login, now) {
        Auth::NeedsReauth => {
            ui::warn(&format!("This login has ended, so {} will ask you to sign in.", provider.name));
            if !can_prompt() {
                ui::hint(&format!("Sign in again with: {reauth}"));
            } else if provider.can_login() && agree("Sign in again now?", "confirmation", true)? {
                super::auth::run(provider, Some(name), false)?;
            }
        }
        Auth::ReauthSoon => {
            let when = relative(login.refresh_expires_at.unwrap_or(now), now);
            ui::warn(&format!("This login ends {when} — token refreshes can't extend it."));
            ui::hint(&format!("Sign in again early with: {reauth}"));
        }
        Auth::Expired => {
            let when = relative(login.expires_at.unwrap_or(now), now);
            ui::hint(&format!("Its access token expired {when}; {} renews it on next use.", provider.name));
        }
        Auth::Valid | Auth::Unknown => {}
    }
    Ok(())
}
