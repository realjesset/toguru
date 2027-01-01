//! Claude Code. A login is two things that must move together: the tokens
//! (Keychain on macOS, `.credentials.json` elsewhere) and the identity Claude
//! Code shows (`oauthAccount` in `~/.claude.json`).

use std::path::Path;
use std::time::Duration;

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use super::{Descriptor, Homes, Live};
use crate::error::{Error, Result};
use crate::lock::{Attempt, DirLock};
use crate::paths::{self, Slot};
use crate::util::{millis, text, truthy};
use crate::{files, keychain};

const TOKENS: &str = "claudeAiOauth";
const IDENTITY: &str = "oauthAccount";

pub fn homes() -> Homes<'static> {
    Homes {
        env: "CLAUDE_CONFIG_DIR",
        command: "claude",
        shared: vec!["settings.json", "CLAUDE.md", "commands", "agents", "skills", "plugins", "hooks", "output-styles"],
        clear: &["CLAUDE_SECURESTORAGE_CONFIG_DIR"],
    }
}

/* --- ~/.claude.json --- */

/// `~/.claude.json`, parsed one level deep. It can run to megabytes and is not
/// ours: everything but the identity goes back byte for byte.
struct Config<'a> {
    entries: Vec<(String, Entry<'a>)>,
}

enum Entry<'a> {
    Kept(&'a RawValue),
    Identity(&'a Value),
}

impl<'de> Deserialize<'de> for Config<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Config<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(64));
                while let Some((key, value)) = map.next_entry::<String, &RawValue>()? {
                    entries.push((key, Entry::Kept(value)));
                }
                Ok(Config { entries })
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

impl Serialize for Config<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.entries.len()))?;
        for (key, entry) in &self.entries {
            match entry {
                Entry::Kept(raw) => map.serialize_entry(key, raw)?,
                Entry::Identity(value) => map.serialize_entry(key, value)?,
            }
        }
        map.end()
    }
}

fn parse_config<'a>(config: Option<&'a [u8]>, path: &Path) -> Result<Config<'a>> {
    match config {
        Some(bytes) => serde_json::from_slice(bytes).map_err(|_| files::invalid_json(path)),
        None => Ok(Config { entries: Vec::new() }),
    }
}

/// The config with its identity replaced, or dropped when there is none: the
/// previous account's identity must never sit next to the new one's tokens.
fn with_identity(config: Option<&[u8]>, identity: Option<&Value>, path: &Path) -> Result<Vec<u8>> {
    let mut config = parse_config(config, path)?;
    config.entries.retain(|(key, _)| key != IDENTITY);
    if let Some(identity) = identity {
        config.entries.push((IDENTITY.into(), Entry::Identity(identity)));
    }
    files::to_json(&config)
}

fn read_identity(slot: Slot) -> Result<Option<Value>> {
    #[derive(Deserialize)]
    struct Identity {
        #[serde(rename = "oauthAccount")]
        account: Option<Value>,
    }
    let config: Option<Identity> = files::read_json(&paths::claude_config_file(slot))?;
    Ok(config.and_then(|config| config.account).filter(|account| truthy(Some(account))))
}

/* --- tokens --- */

fn read_payload(slot: Slot) -> Result<Map<String, Value>> {
    let payload = if cfg!(target_os = "macos") {
        // An item that isn't JSON is as good as none; signing in again replaces it.
        keychain::get(&paths::claude_keychain_service(slot), &paths::claude_keychain_account())?
            .and_then(|raw| serde_json::from_str(&raw).ok())
    } else {
        files::read_json(&paths::claude_credentials_file(slot))?
    };
    match payload {
        Some(Value::Object(payload)) => Ok(payload),
        _ => Ok(Map::new()),
    }
}

/// Store tokens together with the machine's shared entries; with neither,
/// remove the item.
fn write_payload(slot: Slot, tokens: Option<&Value>, shared: &Map<String, Value>) -> Result<()> {
    let mut payload = shared.clone();
    if let Some(tokens) = tokens {
        payload.insert(TOKENS.into(), tokens.clone());
    }
    if !cfg!(target_os = "macos") {
        let file = paths::claude_credentials_file(slot);
        return if payload.is_empty() { files::remove(&file) } else { files::write_json(&file, &payload) };
    }
    let (service, account) = (paths::claude_keychain_service(slot), paths::claude_keychain_account());
    if payload.is_empty() {
        return keychain::delete(&service, &account);
    }
    keychain::set(&service, &account, &Value::Object(payload).to_string())
}

/// The tokens in a saved credential. Early versions saved the bare payload.
fn tokens(credential: &Value) -> Option<&Value> {
    let payload = credential.get("credentials").filter(|inner| inner.is_object()).unwrap_or(credential);
    payload.get(TOKENS).filter(|tokens| tokens.is_object())
}

/// Whether both credentials hold the same refresh token.
pub fn same_tokens(a: &Value, b: &Value) -> bool {
    let refresh = |credential| tokens(credential).and_then(|tokens| text(tokens, "refreshToken"));
    refresh(a).is_some_and(|token| refresh(b) == Some(token))
}

pub fn read(slot: Slot) -> Result<Live> {
    let mut shared = read_payload(slot)?;
    // MCP logins alone mean nobody is signed in.
    let Some(tokens) = shared.shift_remove(TOKENS).filter(|tokens| truthy(Some(tokens))) else {
        return Ok(Live { credential: None, shared });
    };
    let mut credential = json!({ "credentials": { TOKENS: tokens } });
    if let Some(account) = read_identity(slot)? {
        credential["account"] = account;
    }
    Ok(Live { credential: Some(credential), shared })
}

pub fn write(credential: &Value, slot: Slot, live: &Live) -> Result<()> {
    let tokens_to_write = tokens(credential).ok_or_else(|| {
        Error::hint(
            "This saved Claude account has no tokens to restore.",
            "Re-authenticate it with: tg claude auth <name>",
        )
    })?;
    // Check the config first: if it can't be read, nothing has changed yet.
    let file = paths::claude_config_file(slot);
    parse_config(files::read(&file)?.as_deref(), &file)?;

    write_payload(slot, Some(tokens_to_write), &live.shared)?;
    // Read it again: storing the tokens can take a while (a Keychain dialog),
    // and Claude Code may have saved a setting meanwhile.
    let write_identity = || {
        let config = files::read(&file)?;
        files::write(&file, &with_identity(config.as_deref(), credential.get("account"), &file)?)
    };
    write_identity().map_err(|error| {
        let previous = live.credential.as_ref().and_then(tokens);
        match write_payload(slot, previous, &live.shared) {
            Ok(()) => error,
            Err(undo) => Error::hint(
                format!("{error} Putting the previous login back failed too: {undo}"),
                "Run the switch again, or sign in with: claude auth login",
            ),
        }
    })
}

pub fn describe(credential: &Value) -> Descriptor {
    let account = credential.get("account").unwrap_or(&Value::Null);
    let tokens = tokens(credential).unwrap_or(&Value::Null);
    let email = text(account, "emailAddress").map(str::to_owned);
    let account_id = text(account, "accountUuid").map(str::to_owned);
    // One person can belong to several orgs, each its own login.
    let identity = account_id
        .as_ref()
        .map(|id| format!("{id}:{}", text(account, "organizationUuid").unwrap_or_default()))
        .or_else(|| email.clone());
    Descriptor {
        email,
        account_id,
        org: text(account, "organizationName").map(str::to_owned),
        identity,
        plan: text(tokens, "subscriptionType").map(str::to_owned),
        api_key: false,
        expires_at: millis(tokens.get("expiresAt")),
        refresh_expires_at: millis(tokens.get("refreshTokenExpiresAt")),
        can_refresh: Some(truthy(tokens.get("refreshToken"))),
    }
}

/// Take the locks Claude Code holds while it refreshes its tokens. Without
/// them, a refresh finishing mid-switch would write the old account's new
/// tokens over the account just switched to, and the rotation would be lost.
/// So a lock that stays held is an error; one that can't be created is skipped.
pub fn pause_refresh() -> Result<Vec<DirLock>> {
    let dir = paths::claude_dir(None);
    let mut locks = Vec::with_capacity(2);
    // The locks of a crashed Claude Code go stale, so they can't block switching for good.
    for (name, stale, wait) in [(".oauth_refresh.lock", 60, 5), (".storage-write.lock", 15, 2)] {
        match DirLock::acquire(dir.join(name), Duration::from_secs(stale), Duration::from_secs(wait)) {
            Attempt::Acquired(lock) => locks.push(lock),
            Attempt::Unavailable => {}
            Attempt::Held => {
                return Err(Error::hint(
                    "Claude Code is still refreshing its login, so nothing was changed.",
                    "Try again in a moment.",
                ));
            }
        }
    }
    Ok(locks)
}

/// Carry over onboarding and theme; the account is the home's own.
pub fn seed_home(dir: &Path) -> Result<()> {
    let target = paths::claude_config_file(Some(dir));
    if target.exists() {
        return Ok(());
    }
    let source = paths::claude_config_file(None);
    let config = files::read(&source)?;
    files::write(&target, &with_identity(config.as_deref(), None, &source)?)
}

pub fn forget_home(dir: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        keychain::delete(&paths::claude_keychain_service(Some(dir)), &paths::claude_keychain_account())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swap(config: &str, identity: Option<Value>) -> String {
        let bytes = with_identity(Some(config.as_bytes()), identity.as_ref(), Path::new("x")).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn everything_but_the_identity_survives_byte_for_byte() {
        // A lone surrogate, a float JavaScript wrote and a huge integer: all
        // things a full parse would reject or change.
        let kept = r#""history": ["cut emoji \ud83d", 0.30000000000000004, 1e21, 12345678901234567890123]"#;
        let out = swap(&format!(r#"{{ {kept}, "oauthAccount": {{"emailAddress": "old@x.com"}} }}"#), None);
        assert!(out.contains(kept), "{out}");
        assert!(!out.contains("old@x.com"));
        let out = swap(&format!("{{ {kept} }}"), Some(json!({"emailAddress": "new@x.com"})));
        assert!(out.contains(kept) && out.contains("new@x.com"), "{out}");
    }

    #[test]
    fn an_unreadable_config_is_an_error_not_an_empty_one() {
        for bad in ["{oops", "[]", ""] {
            assert!(with_identity(Some(bad.as_bytes()), None, Path::new("x")).is_err(), "{bad}");
        }
    }

    #[test]
    fn describes_current_and_legacy_credentials() {
        let current = describe(&json!({
            "credentials": {"claudeAiOauth": {"subscriptionType": "max", "expiresAt": 123, "refreshToken": "r"}},
            "account": {"emailAddress": "me@x.com", "accountUuid": "u", "organizationUuid": "o"}
        }));
        assert_eq!(current.identity.as_deref(), Some("u:o"));
        assert_eq!(
            (current.plan.as_deref(), current.expires_at, current.can_refresh),
            (Some("max"), Some(123), Some(true))
        );
        let legacy = describe(&json!({"claudeAiOauth": {"subscriptionType": "pro"}}));
        assert_eq!((legacy.plan.as_deref(), legacy.identity, legacy.can_refresh), (Some("pro"), None, Some(false)));
    }
}
