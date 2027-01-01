//! Deciding which profile a login is saved under.

use serde_json::Value;

use crate::error::{Error, Result};
use crate::live::{find_by_identity, suggest_name};
use crate::provider::Provider;
use crate::store::Store;
use crate::util::check_name;

/// How placement asks things. Without a terminal it takes the defaults, and
/// placement refuses risky choices instead of guessing.
pub trait Prompter {
    fn interactive(&self) -> bool;
    fn ask_name(
        &mut self,
        message: &str,
        suggested: &str,
        check: &dyn Fn(&str) -> Result<(), String>,
    ) -> Result<String>;
    fn confirm(&mut self, message: &str, fallback: bool) -> Result<bool>;
}

/// Why a login is being saved.
pub enum Intent<'a> {
    /// `tg add`: keep the live login.
    Add { name: Option<&'a str>, label: Option<&'a str>, force: bool },
    /// After signing in, under `name` or its own.
    Login { name: Option<&'a str> },
    /// After signing in again for this profile.
    Reauth { profile: &'a str },
    /// The live login isn't saved and is about to be replaced.
    Rescue,
}

/// Signing in again for a profile, but as someone else. The profile was left alone.
#[derive(Debug, PartialEq)]
pub struct Mismatch {
    pub profile: String,
    pub expected: Option<String>,
    pub got: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Saved {
    pub name: String,
    pub created: bool,
    pub label: Option<String>,
    /// The same login is also saved under this name.
    pub also_saved_as: Option<String>,
    pub mismatch: Option<Mismatch>,
}

/// Check a new profile's name: well-formed and free.
pub fn check_free(store: &Store, provider: &Provider, name: &str) -> Result<(), String> {
    check_name(name)?;
    if store.get(&provider.id, name).is_some() {
        return Err(format!("\"{name}\" is already taken."));
    }
    Ok(())
}

pub fn valid_name(name: &str) -> Result<&str> {
    let name = name.trim();
    check_name(name).map_err(Error::new)?;
    Ok(name)
}

/// Save a login where it belongs, or return `None` when the user declined:
///
/// - One that's already saved (same user and org) updates its profile.
/// - A new one gets the requested name, else its email (`-2`, `-3`… if taken).
/// - Signing in again as someone else never overwrites the profile.
/// - Replacing a different account needs `--force` or a yes.
///
/// It becomes active, except in a rescue: that login is on its way out.
pub fn place(
    provider: &Provider,
    store: &mut Store,
    credential: Value,
    intent: &Intent,
    prompter: &mut dyn Prompter,
) -> Result<Option<Saved>> {
    let fresh = provider.describe(&credential);
    let matched = find_by_identity(provider, store, &credential).map(|account| account.name.clone());
    let mut label = fresh.email.clone();
    let mut mismatch = None;

    let new_name = |prompter: &mut dyn Prompter, message: &str| {
        let suggested = suggest_name(provider, store, &credential);
        if !prompter.interactive() {
            return Ok(suggested);
        }
        prompter.ask_name(message, &suggested, &|name| check_free(store, provider, name))
    };
    let requested_or_own = |prompter: &mut dyn Prompter, name: Option<&str>, message: &str| match (name, &matched) {
        (Some(name), _) => valid_name(name).map(str::to_owned),
        (None, Some(matched)) => Ok(matched.clone()),
        (None, None) => new_name(prompter, message),
    };

    let target = match intent {
        Intent::Add { name, label: custom, force } => {
            let target = requested_or_own(prompter, *name, "Name this account")?;
            if let Some(custom) = custom {
                label = Some((*custom).to_owned());
            }
            if let Some(existing) = store.get(&provider.id, &target) {
                if existing.home.is_some() {
                    return Err(Error::hint(
                        format!("\"{target}\" lives in its own account home; the live session can't be saved over it."),
                        "Pick another name.",
                    ));
                }
                if provider.describe(&existing.credential).identity != fresh.identity && !force {
                    if !prompter.interactive() {
                        return Err(Error::hint(
                            format!("\"{target}\" holds a different account."),
                            "Pass --force to overwrite it.",
                        ));
                    }
                    if !prompter.confirm(&format!("\"{target}\" holds a different account. Overwrite it?"), false)? {
                        return Ok(None);
                    }
                }
            }
            target
        }
        Intent::Login { name } => requested_or_own(prompter, *name, "Save this account as")?,
        Intent::Reauth { profile } => {
            let before = store.get(&provider.id, profile);
            let expected = before.map(|account| provider.describe(&account.credential)).unwrap_or_default();
            if expected.identity.is_some() && fresh.identity.is_some() && expected.identity != fresh.identity {
                mismatch = Some(Mismatch {
                    profile: (*profile).to_owned(),
                    expected: expected.email.or_else(|| before.and_then(|account| account.label.clone())),
                    got: fresh.email.clone(),
                });
                requested_or_own(prompter, None, "Save this account as")?
            } else {
                (*profile).to_owned()
            }
        }
        Intent::Rescue => {
            let who = fresh.email.as_deref().unwrap_or("an unsaved account");
            let question = format!("The live session ({who}) isn't saved. Save it before switching?");
            if !prompter.interactive() || !prompter.confirm(&question, true)? {
                return Ok(None);
            }
            new_name(prompter, "Save it as")?
        }
    };

    let created = store.get(&provider.id, &target).is_none();
    store.upsert(&provider.id, &target, credential, label.clone(), !matches!(intent, Intent::Rescue))?;
    let also_saved_as = matched.filter(|name| *name != target);
    Ok(Some(Saved { name: target, created, label, also_saved_as, mismatch }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Sandbox, credential, sandbox};
    use serde_json::json;

    /// Answers prompts from a script, or takes the defaults without one.
    #[derive(Default)]
    struct Script {
        interactive: bool,
        name: Option<&'static str>,
        confirm: Option<bool>,
        asked: usize,
    }

    impl Prompter for Script {
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn ask_name(&mut self, _: &str, suggested: &str, _: &dyn Fn(&str) -> Result<(), String>) -> Result<String> {
            self.asked += 1;
            Ok(self.name.unwrap_or(suggested).to_owned())
        }
        fn confirm(&mut self, _: &str, fallback: bool) -> Result<bool> {
            self.asked += 1;
            Ok(self.confirm.unwrap_or(fallback))
        }
    }

    fn login(who: &str) -> Value {
        credential(json!({"who": who, "email": format!("{}@x.com", who.to_lowercase()), "refresh": "r"}))
    }

    fn setup(profiles: &[(&str, &str)]) -> (Sandbox, Provider, Store) {
        let home = sandbox();
        let provider = home.provider();
        let mut store = Store::load().unwrap();
        for (name, who) in profiles {
            store.upsert("fake", name, login(who), None, true).unwrap();
        }
        (home, provider, store)
    }

    fn who<'a>(store: &'a Store, name: &str) -> &'a Value {
        &store.get("fake", name).unwrap().credential["files"]["login.json"]["json"]["who"]
    }

    #[test]
    fn signing_in_again_as_someone_else_leaves_the_profile_alone() {
        let (_home, provider, mut store) = setup(&[("work", "A")]);
        let intent = Intent::Reauth { profile: "work" };
        let saved = place(&provider, &mut store, login("B"), &intent, &mut Script::default()).unwrap().unwrap();
        assert_eq!((saved.name.as_str(), saved.created), ("b@x.com", true));
        assert_eq!(saved.mismatch.unwrap().profile, "work");
        assert_eq!(who(&store, "work"), "A");
        assert_eq!(store.active("fake"), Some("b@x.com"));
    }

    #[test]
    fn a_known_login_updates_its_profile_without_asking() {
        let (_home, provider, mut store) = setup(&[("mine", "A")]);
        let mut script = Script { interactive: true, ..Script::default() };
        let intent = Intent::Login { name: None };
        let saved = place(&provider, &mut store, login("A"), &intent, &mut script).unwrap().unwrap();
        assert_eq!((saved.name.as_str(), saved.created, script.asked), ("mine", false, 0));
    }

    #[test]
    fn a_login_that_does_not_say_who_it_is_gets_its_own_profile() {
        let (_home, provider, mut store) = setup(&[]);
        store.upsert("fake", "legacy", credential(json!({"refresh": "old"})), None, true).unwrap();
        let mut script = Script { interactive: true, name: Some("fresh"), ..Script::default() };
        let fresh = credential(json!({"refresh": "new"}));
        let saved = place(&provider, &mut store, fresh, &Intent::Login { name: None }, &mut script).unwrap().unwrap();
        assert_eq!(saved.name, "fresh");
        assert_eq!(store.get("fake", "legacy").unwrap().credential, credential(json!({"refresh": "old"})));
    }

    #[test]
    fn replacing_a_different_account_takes_force_or_a_yes() {
        let (_home, provider, mut store) = setup(&[("slot", "A")]);
        let add = |force| Intent::Add { name: Some("slot"), label: None, force };
        let refused = place(&provider, &mut store, login("B"), &add(false), &mut Script::default());
        assert!(refused.unwrap_err().to_string().contains("different account"));
        let mut no = Script { interactive: true, confirm: Some(false), ..Script::default() };
        assert_eq!(place(&provider, &mut store, login("B"), &add(false), &mut no).unwrap(), None);
        assert_eq!(who(&store, "slot"), "A");
        place(&provider, &mut store, login("B"), &add(true), &mut Script::default()).unwrap();
        assert_eq!(who(&store, "slot"), "B");
    }

    #[test]
    fn a_rescue_needs_a_yes_and_never_activates() {
        let (_home, provider, mut store) = setup(&[("other", "Z")]);
        assert_eq!(place(&provider, &mut store, login("C"), &Intent::Rescue, &mut Script::default()).unwrap(), None);
        let mut yes = Script { interactive: true, ..Script::default() };
        let saved = place(&provider, &mut store, login("C"), &Intent::Rescue, &mut yes).unwrap().unwrap();
        assert_eq!(saved.name, "c@x.com");
        assert_eq!(store.active("fake"), Some("other"));
    }

    #[test]
    fn a_new_name_avoids_every_taken_one() {
        let (_home, provider, mut store) = setup(&[("a@x.com", "OTHER"), ("a@x.com-2", "ANOTHER")]);
        let intent = Intent::Login { name: None };
        let saved = place(&provider, &mut store, login("A"), &intent, &mut Script::default()).unwrap().unwrap();
        assert_eq!(saved.name, "a@x.com-3");
    }
}
