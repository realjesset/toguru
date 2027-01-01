//! Providers: the CLIs whose logins tg can switch.

mod claude;
mod codex;
mod declared;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::lock::DirLock;
use crate::paths::{self, Slot};
use crate::process;
use crate::util::resolve;

pub use declared::example;

/// What a credential says about its account. Everything is best effort.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Descriptor {
    pub email: Option<String>,
    /// Provider account identifier, for display.
    pub account_id: Option<String>,
    pub org: Option<String>,
    /// Equal identities are the same login: same user and same org/workspace.
    pub identity: Option<String>,
    pub plan: Option<String>,
    /// API keys never expire and have no refresh token.
    pub api_key: bool,
    /// When the access token expires (epoch ms).
    pub expires_at: Option<i64>,
    /// When the login itself ends (epoch ms). Refreshing doesn't extend it.
    pub refresh_expires_at: Option<i64>,
    /// `Some(false)`: there's no refresh token, so it can't renew itself.
    pub can_refresh: Option<bool>,
}

/// What a slot holds.
#[derive(Debug, Default)]
pub struct Live {
    /// The account's login, or `None` when nobody is signed in.
    pub credential: Option<Value>,
    /// Entries stored next to it that belong to the machine, not the account
    /// (Claude Code's MCP server logins). A switch leaves them as they are.
    pub shared: Map<String, Value>,
}

/// How to run a provider's CLI in a config dir of its own.
pub struct Homes<'a> {
    /// The variable that points the CLI at a config dir.
    pub env: &'a str,
    pub command: &'a str,
    /// Entries of the default config dir linked into each home.
    pub shared: Vec<&'a str>,
    /// Variables that would override `env`.
    pub clear: &'a [&'a str],
}

enum Kind {
    Claude,
    Codex,
    Declared(Box<declared::Definition>),
}

pub struct Provider {
    pub id: String,
    pub name: String,
    /// Other names accepted on the command line, lowercase.
    pub aliases: Vec<String>,
    /// The definition file of a declared provider.
    pub source: Option<PathBuf>,
    kind: Kind,
}

impl Provider {
    fn builtin(id: &str, name: &str, aliases: &[&str], kind: Kind) -> Self {
        let aliases = aliases.iter().map(ToString::to_string).collect();
        Self { id: id.into(), name: name.into(), aliases, source: None, kind }
    }

    /// Build a provider from an untrusted definition, or list what's wrong with it.
    pub fn declared(raw: &Value, source: &Path, taken: &[&str]) -> Result<Self, Vec<String>> {
        let (id, name, aliases, definition) = declared::parse(raw, taken)?;
        Ok(Self { id, name, aliases, source: Some(source.to_path_buf()), kind: Kind::Declared(Box::new(definition)) })
    }

    /// Fail when this shell was pointed at an account home (`tg env`). That home
    /// would pass for the default slot, and a switch would overwrite its login.
    pub fn require_default_slot(&self) -> Result<()> {
        let Some(homes) = self.homes() else { return Ok(()) };
        if !resolve(&self.base_dir()).starts_with(resolve(&paths::homes_dir())) {
            return Ok(());
        }
        Err(Error::hint(
            format!("This shell points {} at an account home, not its default login.", homes.command),
            format!("Open a new shell, or unset {} in this one, then try again.", homes.env),
        ))
    }

    /// Read the login the CLI is using in `slot`.
    pub fn read(&self, slot: Slot) -> Result<Live> {
        if slot.is_none() {
            self.require_default_slot()?;
        }
        match &self.kind {
            Kind::Claude => claude::read(slot),
            Kind::Codex => codex::read(slot),
            Kind::Declared(definition) => definition.read(slot),
        }
    }

    /// Make `credential` the login in `slot`. `live` is what the slot holds now:
    /// its shared entries are kept, and it is put back if the write fails halfway.
    pub fn write(&self, credential: &Value, slot: Slot, live: &Live) -> Result<()> {
        match &self.kind {
            Kind::Claude => claude::write(credential, slot, live),
            Kind::Codex => codex::write(credential, slot),
            Kind::Declared(definition) => definition.write(&self.name, credential, slot, live),
        }
    }

    pub fn describe(&self, credential: &Value) -> Descriptor {
        match &self.kind {
            Kind::Claude => claude::describe(credential),
            Kind::Codex => codex::describe(credential),
            Kind::Declared(definition) => definition.describe(credential),
        }
    }

    /// Whether two credentials hold the same tokens, whatever identity sits
    /// beside them. Codex keeps both in one file, so there is nothing to tell.
    pub fn same_tokens(&self, a: &Value, b: &Value) -> bool {
        match &self.kind {
            Kind::Claude => claude::same_tokens(a, b),
            Kind::Codex => false,
            Kind::Declared(definition) => definition.same_tokens(a, b),
        }
    }

    /// The file in a home without which it counts as signed out (on macOS,
    /// Claude Code has none: its login is in the Keychain).
    pub fn login_file(&self, dir: &Path) -> PathBuf {
        match &self.kind {
            Kind::Claude => paths::claude_credentials_file(Some(dir)),
            Kind::Codex => paths::codex_auth_file(Some(dir)),
            Kind::Declared(definition) => definition.login_file(dir),
        }
    }

    /// Hold off the CLI's own token refresh while the default slot is swapped.
    /// Fails when a refresh is still running after a short wait.
    pub fn pause_refresh(&self) -> Result<Vec<DirLock>> {
        match self.kind {
            Kind::Claude => claude::pause_refresh(),
            _ => Ok(Vec::new()),
        }
    }

    pub fn homes(&self) -> Option<Homes<'_>> {
        match &self.kind {
            Kind::Claude => Some(claude::homes()),
            Kind::Codex => Some(codex::homes()),
            Kind::Declared(definition) => definition.homes(&self.id),
        }
    }

    /// The config dir the CLI uses by default.
    pub fn base_dir(&self) -> PathBuf {
        match &self.kind {
            Kind::Claude => paths::claude_dir(None),
            Kind::Codex => paths::codex_dir(None),
            Kind::Declared(definition) => definition.dir(None),
        }
    }

    /// Give a fresh home the non-login state it needs to feel set up.
    pub fn seed_home(&self, dir: &Path) -> Result<()> {
        match self.kind {
            Kind::Claude => claude::seed_home(dir),
            _ => Ok(()),
        }
    }

    /// Delete what a home keeps outside its directory.
    pub fn forget_home(&self, dir: &Path) -> Result<()> {
        match self.kind {
            Kind::Claude => claude::forget_home(dir),
            _ => Ok(()),
        }
    }

    fn login_command(&self) -> Option<Vec<&str>> {
        match &self.kind {
            Kind::Claude => Some(vec!["claude", "auth", "login"]),
            Kind::Codex => Some(vec!["codex", "login"]),
            Kind::Declared(definition) => definition.login(),
        }
    }

    pub fn can_login(&self) -> bool {
        self.login_command().is_some()
    }

    /// Hand over to the CLI's own login flow.
    pub fn login(&self, email: Option<&str>, slot: Slot) -> Result<()> {
        let mut words = self.login_command().ok_or_else(|| {
            Error::hint(
                format!("{} does not support logging in through toguru.", self.name),
                format!("Log in with its own CLI, then run: tg add {}", self.id),
            )
        })?;
        // Pre-fills the login page. Only Claude Code has a flag for it.
        if let (Kind::Claude, Some(email)) = (&self.kind, email) {
            words.extend(["--email", email]);
        }
        let mut command: Command = process::command(words[0]);
        if let (Some(homes), Some(dir)) = (self.homes(), slot) {
            process::enter_home(&mut command, homes.env, homes.clear, dir);
        }
        process::attached_ok(command, words[0], &words[1..])
    }
}

/// Every provider tg knows: built-ins first, then `~/.toguru/providers/*.json`.
pub struct Registry {
    pub providers: Vec<Provider>,
    /// Why definitions were skipped. One typo must not lock anyone out of the rest.
    pub problems: Vec<String>,
}

impl Registry {
    pub fn load() -> Self {
        let mut registry = Self {
            providers: vec![
                Provider::builtin("claude", "Claude Code (Anthropic)", &["anthropic", "claude-code"], Kind::Claude),
                Provider::builtin("codex", "Codex (OpenAI)", &["openai", "gpt", "chatgpt"], Kind::Codex),
            ],
            problems: Vec::new(),
        };
        let Ok(entries) = std::fs::read_dir(paths::providers_dir()) else { return registry };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .collect();
        files.sort();
        for file in files {
            registry.add(&file);
        }
        registry
    }

    fn add(&mut self, file: &Path) {
        let raw = std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let Some(raw) = raw else {
            self.problems.push(format!("{}: not valid JSON", file.display()));
            return;
        };
        let taken: Vec<&str> = self.providers.iter().flat_map(Provider::names).collect();
        match Provider::declared(&raw, file, &taken) {
            Ok(provider) => self.providers.push(provider),
            Err(problems) => {
                self.problems.extend(problems.iter().map(|problem| format!("{}: {problem}", file.display())));
            }
        }
    }

    /// By id or alias, ignoring case.
    pub fn find(&self, name: &str) -> Option<&Provider> {
        let key = name.trim().to_lowercase();
        self.providers.iter().find(|provider| provider.names().any(|name| name == key))
    }

    pub fn get(&self, name: &str) -> Result<&Provider> {
        self.find(name).ok_or_else(|| {
            let known: Vec<_> =
                self.providers.iter().map(|provider| provider.names().collect::<Vec<_>>().join("/")).collect();
            Error::hint(
                format!("Unknown provider \"{name}\"."),
                format!(
                    "Valid providers are: {}. Add your own in {} (see: tg providers).",
                    known.join(", "),
                    paths::providers_dir().display()
                ),
            )
        })
    }
}

impl Provider {
    /// Its id, then its aliases.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.id.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sandbox;
    use serde_json::json;

    #[test]
    fn an_account_home_is_not_taken_for_the_default_slot() {
        let _home = sandbox();
        let at = |dir: PathBuf| {
            let definition =
                json!({"id": "fake", "name": "Fake", "dir": dir, "dirEnv": "TG_TEST_UNSET", "files": ["login.json"]});
            Provider::declared(&definition, Path::new("fake.json"), &[]).unwrap()
        };
        assert!(at(paths::data_dir().join("live")).read(None).is_ok());
        let home = paths::homes_dir().join("fake/work");
        let pointed = at(home.clone());
        assert!(pointed.read(None).unwrap_err().to_string().contains("account home"));
        assert!(pointed.read(Some(&home)).is_ok());
    }
}
