//! Codex. The login is `auth.json` in `~/.codex` (or `CODEX_HOME`).

use serde_json::{Map, Value};

use super::{Descriptor, Homes, Live};
use crate::error::{Error, Result};
use crate::files;
use crate::paths::{self, Slot};
use crate::util::{decode_jwt, millis, sha256_prefix, text, truthy};

pub fn homes() -> Homes<'static> {
    Homes {
        env: "CODEX_HOME",
        command: "codex",
        shared: vec!["config.toml", "AGENTS.md", "prompts", "skills", "rules"],
        clear: &[],
    }
}

/// `cli_auth_credentials_store` from the top level of config.toml.
fn credentials_store(toml: &str) -> Option<&str> {
    toml.lines()
        .map(str::trim)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.strip_prefix("cli_auth_credentials_store")?.trim_start().strip_prefix('='))
        .find_map(|value| {
            let value = value.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            value[1..].split(quote).next()
        })
}

/// With its keyring store, Codex ignores auth.json. Refuse rather than pretend.
fn require_file_store(slot: Slot) -> Result<()> {
    let file = paths::codex_config_file(slot);
    let Ok(toml) = std::fs::read_to_string(&file) else { return Ok(()) };
    match credentials_store(&toml) {
        None | Some("file") => Ok(()),
        Some(mode) => Err(Error::hint(
            format!("Codex is set to keep credentials in the OS keyring (cli_auth_credentials_store = \"{mode}\")."),
            format!(
                "toguru switches Codex accounts through auth.json. Set cli_auth_credentials_store = \"file\" in {}, run `codex login`, then try again.",
                file.display()
            ),
        )),
    }
}

pub fn read(slot: Slot) -> Result<Live> {
    require_file_store(slot)?;
    let auth: Option<Value> = files::read_json(&paths::codex_auth_file(slot))?;
    // `codex logout` can leave an empty shell behind.
    let credential =
        auth.filter(|auth| auth.is_object() && (truthy(auth.get("tokens")) || truthy(auth.get("OPENAI_API_KEY"))));
    Ok(Live { credential, shared: Map::new() })
}

pub fn write(credential: &Value, slot: Slot) -> Result<()> {
    require_file_store(slot)?;
    files::write_json(&paths::codex_auth_file(slot), credential)
}

pub fn describe(auth: &Value) -> Descriptor {
    let tokens = auth.get("tokens").filter(|tokens| truthy(Some(tokens)));
    if let (None, Some(key)) = (tokens, text(auth, "OPENAI_API_KEY")) {
        // A key says nothing about its account; tell keys apart by hash.
        return Descriptor {
            api_key: true,
            plan: Some("api key".into()),
            identity: Some(format!("api-key:{}", sha256_prefix(key, 12))),
            ..Descriptor::default()
        };
    }
    let tokens = tokens.unwrap_or(&Value::Null);
    let claims = text(tokens, "id_token").and_then(decode_jwt).unwrap_or_default();
    let openai = claims.get("https://api.openai.com/auth").unwrap_or(&Value::Null);

    let email = text(&claims, "email").map(str::to_owned);
    let account_id = text(tokens, "account_id").or_else(|| text(openai, "chatgpt_account_id")).map(str::to_owned);
    // Every member of a team workspace shares its id, so the user counts too.
    let user = text(openai, "chatgpt_user_id").or_else(|| text(openai, "user_id")).or_else(|| text(&claims, "sub"));
    let identity = if user.is_some() || account_id.is_some() {
        Some(format!("{}:{}", user.unwrap_or_default(), account_id.as_deref().unwrap_or_default()))
    } else {
        email.clone()
    };
    let access = text(tokens, "access_token").and_then(decode_jwt);
    let expires_at = millis(access.as_ref().unwrap_or(&claims).get("exp")).map(|seconds| seconds * 1000);
    Descriptor {
        email,
        account_id,
        org: None,
        identity,
        plan: text(openai, "chatgpt_plan_type").map(str::to_owned),
        api_key: false,
        expires_at,
        refresh_expires_at: None,
        can_refresh: Some(truthy(tokens.get("refresh_token"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_top_level_store_setting_counts() {
        assert_eq!(credentials_store("model = \"x\"\n cli_auth_credentials_store='keyring' # y\n"), Some("keyring"));
        assert_eq!(credentials_store("[mcp]\ncli_auth_credentials_store = \"keyring\""), None);
        assert_eq!(credentials_store("# cli_auth_credentials_store = \"keyring\""), None);
        assert_eq!(credentials_store("cli_auth_credentials_store ="), None);
    }

    #[test]
    fn api_keys_are_told_apart_without_exposing_them() {
        let one = describe(&json!({"OPENAI_API_KEY": "sk-one", "tokens": null}));
        let two = describe(&json!({"OPENAI_API_KEY": "sk-two", "tokens": null}));
        assert!(one.api_key && one.identity != two.identity);
        assert!(!one.identity.unwrap().contains("sk-one"));
    }
}
