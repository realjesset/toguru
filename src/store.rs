//! The account vault, `~/.toguru/store.json`.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::lock::FileLock;
use crate::util::{check_name, iso_now, name_order};
use crate::{files, paths};

/// Current on-disk schema version.
pub const VERSION: u64 = 1;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub name: String,
    /// For a profile with a `home`, a read-only copy of the login kept there.
    pub credential: Value,
    pub added_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The config dir of its own this profile lives in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    pub accounts: BTreeMap<String, Account>,
    /// The profile that is signed in right now; absent when the live login isn't saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Data {
    pub version: u64,
    pub providers: BTreeMap<String, State>,
}

impl Default for Data {
    fn default() -> Self {
        Self { version: VERSION, providers: BTreeMap::new() }
    }
}

/// `Local` is this machine's vault. A `Foreign` one (an import) loses what only
/// made sense where it came from: homes and active markers.
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Local,
    Foreign,
}

fn take_string(map: &mut Map<String, Value>, key: &str) -> Option<String> {
    match map.get_mut(key).map(Value::take) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    }
}

fn take_object(map: &mut Map<String, Value>, key: &str) -> Option<Map<String, Value>> {
    match map.get_mut(key).map(Value::take) {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// Entries that aren't usable accounts are dropped: no credential, no account.
fn parse_state(mut raw: Map<String, Value>, origin: Origin) -> State {
    let mut accounts = BTreeMap::new();
    for (name, account) in take_object(&mut raw, "accounts").unwrap_or_default() {
        let Value::Object(mut account) = account else { continue };
        let Some(credential) = take_object(&mut account, "credential") else { continue };
        // Names become directories (account homes), so an import can't pick any string.
        if origin == Origin::Foreign && check_name(&name).is_err() {
            continue;
        }
        let entry = Account {
            name: name.clone(),
            credential: Value::Object(credential),
            added_at: take_string(&mut account, "addedAt").unwrap_or_else(iso_now),
            updated_at: take_string(&mut account, "updatedAt").unwrap_or_else(iso_now),
            label: take_string(&mut account, "label"),
            home: take_string(&mut account, "home").filter(|_| origin == Origin::Local),
        };
        accounts.insert(name, entry);
    }
    let active = take_string(&mut raw, "active").filter(|name| origin == Origin::Local && accounts.contains_key(name));
    State { accounts, active }
}

fn parse_providers(
    providers: Map<String, Value>,
    origin: Origin,
    keep: impl Fn(&str) -> bool,
) -> BTreeMap<String, State> {
    providers
        .into_iter()
        .filter(|(id, _)| keep(id))
        .filter_map(|(id, state)| match state {
            Value::Object(state) => Some((id, parse_state(state, origin))),
            _ => None,
        })
        .collect()
}

fn read() -> Result<Data> {
    let file = paths::store_file();
    let Some(raw) = files::read_json::<Value>(&file)? else { return Ok(Data::default()) };
    let Value::Object(mut raw) = raw else {
        return Err(Error::hint(
            format!("{} is not a toguru vault.", file.display()),
            "Fix or move the file aside, then try again.",
        ));
    };
    if let Some(version) = raw.get("version").and_then(Value::as_u64).filter(|version| *version > VERSION) {
        return Err(Error::hint(
            format!("{} was written by a newer toguru (schema v{version}).", file.display()),
            "Upgrade toguru with: tg update",
        ));
    }
    let providers = take_object(&mut raw, "providers").unwrap_or_default();
    // Providers this version doesn't know are kept: their definition may come back.
    Ok(Data { version: VERSION, providers: parse_providers(providers, Origin::Local, |_| true) })
}

/// Check an untrusted export. Unknown providers and unusable accounts are
/// dropped; anything that isn't an export at all is an error.
pub fn parse_export(raw: Value, known: impl Fn(&str) -> bool) -> Result<Data> {
    let Value::Object(mut raw) = raw else {
        return Err(Error::new("Not a valid toguru export (expected a JSON object)."));
    };
    if let Some(version) = raw.get("version").and_then(Value::as_u64).filter(|version| *version > VERSION) {
        return Err(Error::hint(
            format!("Export was created by a newer version (schema v{version})."),
            "Upgrade toguru and try again.",
        ));
    }
    let Some(providers) = take_object(&mut raw, "providers") else {
        return Err(Error::new("Not a valid toguru export (missing a `providers` object)."));
    };
    Ok(Data { version: VERSION, providers: parse_providers(providers, Origin::Foreign, known) })
}

fn missing(name: &str) -> Error {
    Error::new(format!("No saved account named \"{name}\"."))
}

/// Reads come from the copy taken at [`Store::load`]. Changes happen inside a
/// [`Store::transaction`]: lock, read the file again, change, write once.
#[derive(Debug)]
pub struct Store {
    data: Data,
    /// Held during a transaction.
    lock: Option<FileLock>,
    dirty: bool,
}

impl Store {
    pub fn load() -> Result<Self> {
        Ok(Self { data: read()?, lock: None, dirty: false })
    }

    /// Run `change` holding the vault lock, on fresh data. Nested calls join the
    /// outer transaction, so a multi-step change is atomic to every other tg.
    /// What was changed is written even when `change` fails later on: a captured
    /// token must not be lost to an unrelated error.
    pub fn transaction<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.lock.is_some() {
            return change(self);
        }
        let lock = FileLock::acquire(&paths::data_dir().join("store.lock"))?;
        self.data = read()?;
        self.dirty = false;
        self.lock = Some(lock);
        let outcome = change(self);
        let saved = self.save();
        self.lock = None;
        let value = outcome?;
        saved?;
        Ok(value)
    }

    /// Fail when another tg took over the vault lock during this transaction:
    /// what was read under it may be outdated, and acting on it could undo a
    /// token rotation the other one saved.
    pub fn require_lock(&self) -> Result<()> {
        if self.lock.as_ref().is_some_and(FileLock::is_ours) {
            return Ok(());
        }
        Err(Error::hint(
            "Another tg took over the account vault because this one was stalled for too long.",
            "Run the command again.",
        ))
    }

    /// Write pending changes now, for when something must be on disk before the
    /// next step of a transaction.
    pub fn save(&mut self) -> Result<()> {
        if self.dirty {
            self.require_lock()?;
            files::write_json(&paths::store_file(), &self.data)?;
            self.dirty = false;
        }
        Ok(())
    }

    fn mutate<T>(&mut self, provider: &str, change: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        self.transaction(|store| {
            let value = change(store.data.providers.entry(provider.to_owned()).or_default())?;
            store.dirty = true;
            Ok(value)
        })
    }

    pub fn data(&self) -> &Data {
        &self.data
    }

    /// A provider's accounts, sorted by name.
    pub fn list(&self, provider: &str) -> Vec<&Account> {
        let mut accounts: Vec<_> =
            self.data.providers.get(provider).map(|state| state.accounts.values().collect()).unwrap_or_default();
        accounts.sort_by(|a, b| name_order(&a.name, &b.name));
        accounts
    }

    pub fn get(&self, provider: &str, name: &str) -> Option<&Account> {
        self.data.providers.get(provider)?.accounts.get(name)
    }

    pub fn active(&self, provider: &str) -> Option<&str> {
        self.data.providers.get(provider)?.active.as_deref()
    }

    /// Create or update an account. Without a label, an existing one is kept.
    pub fn upsert(
        &mut self,
        provider: &str,
        name: &str,
        credential: Value,
        label: Option<String>,
        activate: bool,
    ) -> Result<()> {
        self.mutate(provider, |state| {
            let now = iso_now();
            let existing = state.accounts.remove(name);
            let (added_at, old_label, home) = match existing {
                Some(account) => (account.added_at, account.label, account.home),
                None => (now.clone(), None, None),
            };
            let label = label.or(old_label).filter(|label| !label.is_empty());
            let account = Account { name: name.to_owned(), credential, added_at, updated_at: now, label, home };
            state.accounts.insert(name.to_owned(), account);
            if activate {
                state.active = Some(name.to_owned());
            }
            Ok(())
        })
    }

    /// Mark an account as the live one, or nothing with `None`.
    pub fn set_active(&mut self, provider: &str, name: Option<&str>) -> Result<()> {
        self.mutate(provider, |state| {
            if let Some(name) = name.filter(|name| !state.accounts.contains_key(*name)) {
                return Err(missing(name));
            }
            state.active = name.map(str::to_owned);
            Ok(())
        })
    }

    pub fn set_home(&mut self, provider: &str, name: &str, home: Option<String>) -> Result<()> {
        self.mutate(provider, |state| {
            let account = state.accounts.get_mut(name).ok_or_else(|| missing(name))?;
            account.home = home;
            account.updated_at = iso_now();
            Ok(())
        })
    }

    /// Forget an account. Removing the live one leaves nothing active.
    pub fn remove(&mut self, provider: &str, name: &str) -> Result<()> {
        self.mutate(provider, |state| {
            state.accounts.remove(name).ok_or_else(|| missing(name))?;
            if state.active.as_deref() == Some(name) {
                state.active = None;
            }
            Ok(())
        })
    }

    pub fn rename(&mut self, provider: &str, from: &str, to: &str) -> Result<()> {
        self.mutate(provider, |state| {
            if state.accounts.contains_key(to) {
                return Err(Error::new(format!("An account named \"{to}\" already exists.")));
            }
            let mut account = state.accounts.remove(from).ok_or_else(|| missing(from))?;
            account.name = to.to_owned();
            account.updated_at = iso_now();
            state.accounts.insert(to.to_owned(), account);
            if state.active.as_deref() == Some(from) {
                state.active = Some(to.to_owned());
            }
            Ok(())
        })
    }

    /// Add another vault's accounts, returning how many. Nothing becomes active.
    /// Existing accounts are replaced only with `overwrite`, and never when they
    /// live in a home, which owns that login.
    pub fn merge(&mut self, incoming: Data, overwrite: bool) -> Result<usize> {
        self.transaction(|store| {
            let mut imported = 0;
            for (id, state) in incoming.providers {
                let accounts = &mut store.data.providers.entry(id).or_default().accounts;
                for (name, account) in state.accounts {
                    if accounts.get(&name).is_some_and(|existing| !overwrite || existing.home.is_some()) {
                        continue;
                    }
                    accounts.insert(name, account);
                    imported += 1;
                }
            }
            store.dirty |= imported > 0;
            Ok(imported)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sandbox;
    use serde_json::json;

    fn names(store: &Store) -> Vec<&str> {
        store.list("codex").iter().map(|account| account.name.as_str()).collect()
    }

    #[test]
    fn active_follows_the_account_and_never_points_elsewhere() {
        let _home = sandbox();
        let mut store = Store::load().unwrap();
        store.upsert("codex", "alice", json!({"t": 1}), None, false).unwrap();
        assert_eq!(store.active("codex"), None);
        store.upsert("codex", "bob", json!({"t": 2}), None, true).unwrap();
        store.rename("codex", "bob", "bobby").unwrap();
        assert_eq!(store.active("codex"), Some("bobby"));
        assert!(store.rename("codex", "alice", "bobby").is_err());
        store.remove("codex", "bobby").unwrap();
        assert_eq!(Store::load().unwrap().active("codex"), None);
    }

    #[test]
    fn a_change_starts_from_the_file_so_other_processes_writes_survive() {
        let _home = sandbox();
        let mut mine = Store::load().unwrap();
        let mut theirs = Store::load().unwrap();
        theirs.upsert("codex", "theirs", json!({}), None, false).unwrap();
        mine.upsert("codex", "mine", json!({}), None, false).unwrap();
        assert_eq!(names(&Store::load().unwrap()), ["mine", "theirs"]);
    }

    #[test]
    fn changes_made_before_a_failure_are_kept() {
        let _home = sandbox();
        let mut store = Store::load().unwrap();
        let failed: Result<()> = store.transaction(|store| {
            store.upsert("codex", "a", json!({"t": "rotated"}), None, false)?;
            Err(Error::new("later step failed"))
        });
        assert!(failed.is_err());
        assert_eq!(Store::load().unwrap().get("codex", "a").unwrap().credential, json!({"t": "rotated"}));
    }

    #[test]
    fn a_transaction_that_lost_its_lock_writes_nothing() {
        let _home = sandbox();
        let mut store = Store::load().unwrap();
        store.upsert("codex", "a", json!({"t": "saved"}), None, false).unwrap();
        let before = std::fs::read(paths::store_file()).unwrap();
        let lost = store.transaction(|store| {
            store.upsert("codex", "a", json!({"t": "outdated"}), None, false)?;
            std::fs::write(paths::data_dir().join("store.lock"), "1").unwrap();
            Ok(())
        });
        assert!(lost.unwrap_err().to_string().contains("took over"));
        assert_eq!(std::fs::read(paths::store_file()).unwrap(), before);
    }

    #[test]
    fn a_vault_from_a_newer_version_is_refused() {
        let _home = sandbox();
        files::write(&paths::store_file(), br#"{"version":99,"providers":{}}"#).unwrap();
        assert!(Store::load().unwrap_err().to_string().contains("newer"));
    }

    #[test]
    fn merge_respects_overwrite_and_never_activates() {
        let _home = sandbox();
        let mut store = Store::load().unwrap();
        store.upsert("codex", "alice", json!({"t": "original"}), None, false).unwrap();
        let export = json!({"version": 1, "providers": {"codex": {
            "active": "alice",
            "accounts": {"alice": {"credential": {"t": "updated"}, "home": "/elsewhere"}}
        }}});
        let parse = || parse_export(export.clone(), |_| true).unwrap();
        assert_eq!(store.merge(parse(), false).unwrap(), 0);
        assert_eq!(store.get("codex", "alice").unwrap().credential, json!({"t": "original"}));
        assert_eq!(store.merge(parse(), true).unwrap(), 1);
        let alice = store.get("codex", "alice").unwrap();
        assert_eq!((&alice.credential, &alice.home), (&json!({"t": "updated"}), &None));
        assert_eq!(store.active("codex"), None);
    }

    #[test]
    fn exports_are_checked_before_they_are_trusted() {
        for bad in [json!(null), json!("nope"), json!({"version": 1}), json!({"version": 999, "providers": {}})] {
            assert!(parse_export(bad, |_| true).is_err());
        }
        let export = json!({"version": 1, "providers": {
            "bogus": {"accounts": {"x": {"credential": {}}}},
            "codex": {"accounts": {
                "good": {"credential": {}},
                "no-credential": {"label": "x"},
                "../../escape": {"credential": {}}
            }}
        }});
        let data = parse_export(export, |id| id == "codex").unwrap();
        assert_eq!(data.providers.keys().collect::<Vec<_>>(), ["codex"]);
        assert_eq!(data.providers["codex"].accounts.keys().collect::<Vec<_>>(), ["good"]);
    }
}
