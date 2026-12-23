//! Keeping the vault and the live logins in step.
//!
//! Providers rotate the refresh token on every refresh and kill the old one, so
//! a saved copy that misses a rotation is dead. Every look at a provider
//! therefore first copies newer tokens from the live login into its profile.

use std::path::Path;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::process::Shield;
use crate::provider::{Descriptor, Live, Provider};
use crate::store::{Account, Store};
use crate::util::{check_name, is_name_char};

/// What a provider's default slot holds, relative to the vault.
#[derive(Debug, PartialEq)]
pub enum LiveState {
    LoggedOut,
    /// `captured`: newer tokens were copied into the profile. `adopted`: someone
    /// switched to it outside tg, and it is marked active now.
    Saved {
        name: String,
        captured: bool,
        adopted: bool,
    },
    /// A login that isn't saved; nothing is active.
    Unsaved {
        credential: Value,
        descriptor: Box<Descriptor>,
    },
    /// A switch to `name` was interrupted: its tokens sit beside another
    /// account's identity. Nothing is captured or marked, since that would file
    /// them under the wrong profile. Switching to `name` again repairs it.
    Torn {
        name: String,
    },
}

/// Profiles that can hold the default slot. Those with a home never do.
fn switchable<'a>(provider: &Provider, store: &'a Store) -> impl Iterator<Item = &'a Account> {
    store.list(&provider.id).into_iter().filter(|account| account.home.is_none())
}

/// The profile holding exactly this login, preferring the active one. An
/// unknown identity matches nothing.
pub fn find_by_identity<'a>(provider: &Provider, store: &'a Store, credential: &Value) -> Option<&'a Account> {
    let identity = provider.describe(credential).identity?;
    let mut found = None;
    for account in switchable(provider, store) {
        if provider.describe(&account.credential).identity.as_ref() == Some(&identity) {
            if store.active(&provider.id) == Some(&account.name) {
                return Some(account);
            }
            found = found.or(Some(account));
        }
    }
    found
}

/// The profile the live login belongs to. When either side doesn't say who it
/// is (old snapshots), the active profile is taken to be live: tg put it there.
pub fn match_profile<'a>(provider: &Provider, store: &'a Store, credential: &Value) -> Option<&'a Account> {
    if let Some(exact) = find_by_identity(provider, store, credential) {
        return Some(exact);
    }
    let active = store.get(&provider.id, store.active(&provider.id)?).filter(|account| account.home.is_none())?;
    let unknown = |credential| provider.describe(credential).identity.is_none();
    (unknown(credential) || unknown(&active.credential)).then_some(active)
}

/// The profile whose tokens are live beside someone else's identity. Tokens the
/// `matched` profile already has are its own, whoever else saved them too.
fn torn_from<'a>(
    provider: &Provider,
    store: &'a Store,
    credential: &Value,
    matched: Option<&Account>,
) -> Option<&'a Account> {
    let holds_live = |account: &Account| provider.same_tokens(&account.credential, credential);
    if matched.is_some_and(holds_live) {
        return None;
    }
    let identity = provider.describe(credential).identity;
    switchable(provider, store)
        .find(|account| holds_live(account) && provider.describe(&account.credential).identity != identity)
}

/// A free, valid profile name for a login: its email, or `-2`, `-3`… after it.
pub fn suggest_name(provider: &Provider, store: &Store, credential: &Value) -> String {
    let mut base = provider.describe(credential).email.unwrap_or_else(|| provider.id.clone());
    if check_name(&base).is_err() {
        base = base.chars().map(|c| if is_name_char(c) { c } else { '-' }).collect();
    }
    if store.get(&provider.id, &base).is_none() {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|name| store.get(&provider.id, name).is_none()).unwrap_or(base)
}

/// Compare the live login with the vault. The flag tells whether the vault
/// has to change for the two to agree.
pub fn compare(provider: &Provider, store: &Store, live: &Live) -> (LiveState, bool) {
    let Some(credential) = &live.credential else { return (LiveState::LoggedOut, false) };
    let active = store.active(&provider.id);
    let matched = match_profile(provider, store, credential);
    if let Some(owner) = torn_from(provider, store, credential, matched) {
        return (LiveState::Torn { name: owner.name.clone() }, false);
    }
    let Some(profile) = matched else {
        let descriptor = Box::new(provider.describe(credential));
        return (LiveState::Unsaved { credential: credential.clone(), descriptor }, active.is_some());
    };
    let captured = profile.credential != *credential;
    let adopted = active != Some(&profile.name);
    (LiveState::Saved { name: profile.name.clone(), captured, adopted }, captured || adopted)
}

/// Refuse to go on while a switch is half done (to `only`, when given): saving
/// it would misfile its tokens, and without its target profile nothing could
/// tell any more whose they are.
pub fn require_whole(provider: &Provider, store: &Store, live: &Live, only: Option<&str>) -> Result<()> {
    match compare(provider, store, live).0 {
        LiveState::Torn { name } if only.is_none_or(|only| only == name) => Err(Error::hint(
            format!("A switch to \"{name}\" was interrupted, so the live session is half one account, half another."),
            format!("Finish it first: tg switch {} {name}", provider.id),
        )),
        _ => Ok(()),
    }
}

/// Bring the vault in line with a live login read inside this transaction.
pub fn apply(provider: &Provider, store: &mut Store, live: &Live) -> Result<LiveState> {
    let (state, _) = compare(provider, store, live);
    match (&state, &live.credential) {
        (LiveState::Unsaved { .. }, _) if store.active(&provider.id).is_some() => {
            store.set_active(&provider.id, None)?;
        }
        (LiveState::Saved { name, captured: true, .. }, Some(credential)) => {
            let labelled = store.get(&provider.id, name).is_some_and(|account| account.label.is_some());
            let label = if labelled { None } else { provider.describe(credential).email };
            store.upsert(&provider.id, name, credential.clone(), label, true)?;
        }
        (LiveState::Saved { name, adopted: true, .. }, _) => store.set_active(&provider.id, Some(name))?,
        _ => {}
    }
    Ok(state)
}

/// Bring the vault in line with the default slot, which decides who is signed
/// in. Usually they agree already, and then neither lock nor write is needed.
pub fn reconcile(provider: &Provider, store: &mut Store) -> Result<LiveState> {
    let (state, stale) = compare(provider, store, &provider.read(None)?);
    if !stale {
        return Ok(state);
    }
    store.transaction(|store| apply(provider, store, &provider.read(None)?))
}

#[derive(Debug, PartialEq)]
pub enum Swap {
    Switched,
    AlreadyLive,
    /// Nothing was touched: the live login isn't saved and would be lost.
    WouldLose(Value, Box<Descriptor>),
}

/// Sign the default slot in as `name`, in one transaction: capture the outgoing
/// login, write the profile's, mark it active. Neither another tg nor the
/// provider's CLI gets to see or interleave with a half-switched login.
/// Unless `replace` is set, an unsaved live login stops the switch. A torn one
/// never does: its tokens are saved, and writing a whole login repairs it.
pub fn swap(provider: &Provider, store: &mut Store, name: &str, replace: bool) -> Result<Swap> {
    store.transaction(|store| {
        provider.require_default_slot()?;
        // Raised first: Ctrl-C must not strand the locks `pause_refresh` takes.
        let _shield = Shield::raise();
        let _paused = provider.pause_refresh()?;
        let live = provider.read(None)?;
        let state = apply(provider, store, &live)?;
        let account = store
            .get(&provider.id, name)
            .ok_or_else(|| Error::new(format!("No saved {} account named \"{name}\".", provider.name)))?;
        if account.home.is_some() {
            let id = &provider.id;
            return Err(Error::hint(
                format!("\"{name}\" lives in its own account home, so it isn't switched into the default slot."),
                format!("Use it with: tg run {id} {name}  (or: eval \"$(tg env {id} {name})\")"),
            ));
        }
        match state {
            LiveState::Saved { name: current, .. } if current == name => return Ok(Swap::AlreadyLive),
            LiveState::Unsaved { credential, descriptor } if !replace => {
                return Ok(Swap::WouldLose(credential, descriptor));
            }
            _ => {}
        }
        let credential = account.credential.clone();
        // The outgoing tokens must be safe on disk before their only other copy goes.
        store.save()?;
        store.require_lock()?;
        provider.write(&credential, None, &live)?;
        store.set_active(&provider.id, Some(name))?;
        store.save()?;
        Ok(Swap::Switched)
    })
}

/// Refresh a home profile's copy from its home, where the CLI keeps the
/// original. Returns whether anything changed. With `expected`, a login the
/// caller saw settle, anything else found there is an error.
pub fn capture_home(provider: &Provider, store: &mut Store, name: &str, expected: Option<&Value>) -> Result<bool> {
    let Some(home) = store.get(&provider.id, name).and_then(|account| account.home.clone()) else {
        return Ok(false);
    };
    let read = || Ok(provider.read(Some(Path::new(&home)))?.credential);
    let differs = |store: &Store, credential: &Option<Value>| {
        let saved = store.get(&provider.id, name).map(|account| &account.credential);
        credential.is_some() && saved.is_some() && saved != credential.as_ref()
    };
    // A caller with an expectation has just looked already.
    if expected.is_none() && !differs(store, &read()?) {
        return Ok(false);
    }
    store.transaction(|store| {
        // Moved out, or removed, since it was looked up.
        if store.get(&provider.id, name).and_then(|account| account.home.as_ref()) != Some(&home) {
            return Ok(false);
        }
        let credential = read()?;
        if expected.is_some() && credential.as_ref() != expected {
            return Err(Error::new("changed while checking; retrying next tick"));
        }
        if !differs(store, &credential) {
            return Ok(false);
        }
        store.upsert(&provider.id, name, credential.unwrap_or_default(), None, false)?;
        Ok(true)
    })
}

/// The names of a provider's profiles that live in homes.
pub fn home_profiles(provider: &Provider, store: &Store) -> Vec<String> {
    store
        .list(&provider.id)
        .iter()
        .filter(|account| account.home.is_some())
        .map(|account| account.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Registry;
    use crate::testing::{credential, sandbox};
    use serde_json::json;

    fn claude(who: &str, refresh: &str) -> Value {
        json!({
            "credentials": {"claudeAiOauth": {"accessToken": format!("access-{refresh}"), "refreshToken": refresh}},
            "account": {"accountUuid": who, "emailAddress": format!("{who}@x.com")}
        })
    }

    /// Compare a live Claude login with `profiles`, the first of which is active.
    fn compare_claude(profiles: &[(&str, Value)], live: Value) -> (LiveState, bool) {
        let _home = sandbox();
        let registry = Registry::load();
        let mut store = Store::load().unwrap();
        for (index, (name, credential)) in profiles.iter().enumerate() {
            store.upsert("claude", name, credential.clone(), None, index == 0).unwrap();
        }
        let live = Live { credential: Some(live), ..Live::default() };
        compare(registry.get("claude").unwrap(), &store, &live)
    }

    /// B's tokens beside A's identity: what a switch killed halfway leaves.
    fn half_switched() -> Value {
        let mut live = claude("b", "b1");
        live["account"] = claude("a", "a1")["account"].take();
        live
    }

    #[test]
    fn an_interrupted_switch_is_torn_and_not_captured() {
        let torn = || (LiveState::Torn { name: "b".into() }, false);
        assert_eq!(compare_claude(&[("a", claude("a", "a1")), ("b", claude("b", "b1"))], half_switched()), torn());
        // The outgoing login wasn't saved: its identity matches no profile.
        assert_eq!(compare_claude(&[("b", claude("b", "b1"))], half_switched()), torn());
    }

    #[test]
    fn the_same_login_saved_twice_is_not_torn() {
        let profiles = [("old", claude("a", "a1")), ("new", claude("a", "a2"))];
        assert_eq!(compare_claude(&profiles, claude("a", "a2")), (saved("old", true, false), true));
    }

    #[test]
    fn a_rotated_token_is_not_torn() {
        let profiles = [("a", claude("a", "a1")), ("b", claude("b", "b1"))];
        assert_eq!(compare_claude(&profiles, claude("a", "a2")), (saved("a", true, false), true));
    }

    #[test]
    fn a_home_is_captured_only_as_expected() {
        let sandbox = sandbox();
        let provider = sandbox.provider();
        let mut store = Store::load().unwrap();
        let (old, new) = (credential(json!({"refresh": "old"})), credential(json!({"refresh": "new"})));
        let home = sandbox.dir.join("homes/fake/work");
        crate::files::write_json(&home.join("login.json"), &json!({"refresh": "new"})).unwrap();
        store.upsert("fake", "work", old.clone(), None, false).unwrap();
        store.set_home("fake", "work", Some(home.to_string_lossy().into_owned())).unwrap();

        let settled = credential(json!({"refresh": "settled"}));
        assert!(capture_home(&provider, &mut store, "work", Some(&settled)).is_err());
        assert_eq!(Store::load().unwrap().get("fake", "work").unwrap().credential, old);
        assert!(capture_home(&provider, &mut store, "work", Some(&new)).unwrap());
        assert_eq!(Store::load().unwrap().get("fake", "work").unwrap().credential, new);
        assert!(!capture_home(&provider, &mut store, "work", None).unwrap());
    }

    fn saved(name: &str, captured: bool, adopted: bool) -> LiveState {
        LiveState::Saved { name: name.into(), captured, adopted }
    }

    #[test]
    fn a_refreshed_token_lands_in_its_own_profile_only() {
        let home = sandbox();
        let provider = home.provider();
        let mut store = Store::load().unwrap();
        let b = credential(json!({"who": "B", "refresh": "b1"}));
        store.upsert("fake", "a", credential(json!({"who": "A", "refresh": "old"})), None, true).unwrap();
        store.upsert("fake", "b", b.clone(), None, false).unwrap();
        home.sign_in(Some(json!({"who": "A", "refresh": "new"})));

        assert_eq!(reconcile(&provider, &mut store).unwrap(), saved("a", true, false));
        let store = &mut Store::load().unwrap();
        assert_eq!(store.get("fake", "a").unwrap().credential, credential(json!({"who": "A", "refresh": "new"})));
        assert_eq!(store.get("fake", "b").unwrap().credential, b);
        assert_eq!(reconcile(&provider, store).unwrap(), saved("a", false, false));
    }

    #[test]
    fn the_same_login_saved_twice_goes_to_the_active_profile() {
        let home = sandbox();
        let mut store = Store::load().unwrap();
        let old = credential(json!({"who": "A", "refresh": "x"}));
        store.upsert("fake", "first", old.clone(), None, false).unwrap();
        store.upsert("fake", "second", old.clone(), None, true).unwrap();
        home.sign_in(Some(json!({"who": "A", "refresh": "y"})));
        assert_eq!(reconcile(&home.provider(), &mut store).unwrap(), saved("second", true, false));
        assert_eq!(store.get("fake", "first").unwrap().credential, old);
    }

    #[test]
    fn an_old_snapshot_without_identity_is_taken_to_be_live() {
        let home = sandbox();
        let mut store = Store::load().unwrap();
        store.upsert("fake", "legacy", credential(json!({"refresh": "old"})), None, true).unwrap();
        home.sign_in(Some(json!({"who": "A", "refresh": "new"})));
        assert_eq!(reconcile(&home.provider(), &mut store).unwrap(), saved("legacy", true, false));
    }

    #[test]
    fn unsaved_clears_active_but_signed_out_does_not() {
        let home = sandbox();
        let mut store = Store::load().unwrap();
        store.upsert("fake", "a", credential(json!({"who": "A"})), None, true).unwrap();
        home.sign_in(None);
        assert_eq!(reconcile(&home.provider(), &mut store).unwrap(), LiveState::LoggedOut);
        assert_eq!(store.active("fake"), Some("a"));
        home.sign_in(Some(json!({"who": "Z"})));
        assert!(matches!(reconcile(&home.provider(), &mut store).unwrap(), LiveState::Unsaved { .. }));
        assert_eq!(Store::load().unwrap().active("fake"), None);
    }

    #[test]
    fn a_swap_stops_before_losing_an_unsaved_login() {
        let home = sandbox();
        let provider = home.provider();
        let mut store = Store::load().unwrap();
        store.upsert("fake", "a", credential(json!({"who": "A"})), None, false).unwrap();
        home.sign_in(Some(json!({"who": "Z"})));
        assert!(matches!(swap(&provider, &mut store, "a", false).unwrap(), Swap::WouldLose(..)));
        assert_eq!(provider.read(None).unwrap().credential, Some(credential(json!({"who": "Z"}))));
        assert_eq!(swap(&provider, &mut store, "a", true).unwrap(), Swap::Switched);
        assert_eq!(provider.read(None).unwrap().credential, Some(credential(json!({"who": "A"}))));
        assert_eq!(swap(&provider, &mut store, "a", false).unwrap(), Swap::AlreadyLive);
        assert_eq!(Store::load().unwrap().active("fake"), Some("a"));
    }
}
