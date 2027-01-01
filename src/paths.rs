//! Where everything lives: toguru's own files and each CLI's live login.
//!
//! A `Slot` is where a CLI keeps its login: `None` is its normal location
//! (honouring its own env overrides), `Some(dir)` an account home.

use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::util::{resolve, sha256_prefix};

pub type Slot<'a> = Option<&'a Path>;

pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

fn env_dir(name: &str) -> Option<PathBuf> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| resolve(Path::new(value)))
}

/// Toguru's own directory: `~/.toguru`, or `TOGURU_HOME`.
pub fn data_dir() -> PathBuf {
    env_dir("TOGURU_HOME").unwrap_or_else(|| home_dir().join(".toguru"))
}

pub fn store_file() -> PathBuf {
    data_dir().join("store.json")
}

/// Where users declare their own providers (`<id>.json`).
pub fn providers_dir() -> PathBuf {
    data_dir().join("providers")
}

/// Root of the per-profile config dirs (account homes).
pub fn homes_dir() -> PathBuf {
    data_dir().join("homes")
}

pub fn keeper_pid() -> PathBuf {
    data_dir().join("keeper.pid")
}

pub fn keeper_state() -> PathBuf {
    data_dir().join("keeper.json")
}

pub fn keeper_log() -> PathBuf {
    data_dir().join("keeper.log")
}

/// Expand a leading `~`, also written `~\` on Windows.
pub fn expand_home(value: &str) -> PathBuf {
    match value.strip_prefix('~') {
        Some("") => home_dir(),
        Some(rest) if rest.starts_with('/') || (cfg!(windows) && rest.starts_with('\\')) => home_dir().join(&rest[1..]),
        _ => PathBuf::from(value),
    }
}

/* --- Claude Code --- */

/// The two env vars that move Claude Code's files, as it would see them in a
/// slot. An account home behaves exactly like `CLAUDE_CONFIG_DIR=<home>`.
struct ClaudeEnv {
    config: Option<String>,
    secure: Option<String>,
}

fn claude_env(slot: Slot) -> ClaudeEnv {
    match slot {
        Some(dir) => ClaudeEnv { config: Some(dir.to_string_lossy().into_owned()), secure: None },
        None => ClaudeEnv {
            config: std::env::var("CLAUDE_CONFIG_DIR").ok().filter(|dir| !dir.is_empty()),
            secure: std::env::var("CLAUDE_SECURESTORAGE_CONFIG_DIR").ok(),
        },
    }
}

/// Claude Code's config directory (`CLAUDE_CONFIG_DIR`, default `~/.claude`).
pub fn claude_dir(slot: Slot) -> PathBuf {
    match claude_env(slot).config {
        Some(dir) => resolve(Path::new(&dir)),
        None => home_dir().join(".claude"),
    }
}

/// Claude Code's login everywhere but macOS, which uses the Keychain.
pub fn claude_credentials_file(slot: Slot) -> PathBuf {
    claude_dir(slot).join(".credentials.json")
}

/// Claude Code's main config, which names the signed-in account. A legacy
/// `.config.json` wins when present; otherwise `.claude.json` sits in
/// `CLAUDE_CONFIG_DIR` when that is set, else in the home directory.
pub fn claude_config_file(slot: Slot) -> PathBuf {
    let dir = claude_dir(slot);
    let legacy = dir.join(".config.json");
    if legacy.exists() {
        return legacy;
    }
    if claude_env(slot).config.is_some() { dir.join(".claude.json") } else { home_dir().join(".claude.json") }
}

/// The Keychain item Claude Code keeps its login under. A custom config dir gets
/// its own item, suffixed with a hash of the raw (NFC-normalized) string: no
/// resolving, no trimming. `CLAUDE_SECURESTORAGE_CONFIG_DIR` replaces the hashed
/// value; set but empty, it means no suffix.
pub fn claude_keychain_service(slot: Slot) -> String {
    keychain_service(claude_env(slot))
}

fn keychain_service(env: ClaudeEnv) -> String {
    match env.secure.or(env.config) {
        Some(dir) if !dir.is_empty() => {
            let normalized: String = dir.nfc().collect();
            format!("Claude Code-credentials-{}", sha256_prefix(&normalized, 8))
        }
        _ => "Claude Code-credentials".into(),
    }
}

/// The Keychain account Claude Code uses: `$USER` when it is a plain name.
pub fn claude_keychain_account() -> String {
    std::env::var("USER")
        .ok()
        .filter(|user| !user.is_empty())
        .or_else(login_name)
        .filter(|user| user.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
        .unwrap_or_else(|| "claude-code-user".into())
}

#[cfg(unix)]
fn login_name() -> Option<String> {
    // SAFETY: getpwuid returns null or a record valid until the next call; tg
    // is single-threaded here and copies the name out at once.
    unsafe {
        let record = libc::getpwuid(libc::getuid());
        if record.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr((*record).pw_name).to_string_lossy().into_owned())
    }
}

#[cfg(not(unix))]
fn login_name() -> Option<String> {
    std::env::var("USERNAME").ok()
}

/* --- Codex --- */

/// Codex's directory (`CODEX_HOME`, default `~/.codex`), or an account home.
pub fn codex_dir(slot: Slot) -> PathBuf {
    match slot {
        Some(dir) => dir.to_path_buf(),
        None => env_dir("CODEX_HOME").unwrap_or_else(|| home_dir().join(".codex")),
    }
}

pub fn codex_auth_file(slot: Slot) -> PathBuf {
    codex_dir(slot).join("auth.json")
}

/// Codex's config, which decides whether logins live in a file or the keyring.
pub fn codex_config_file(slot: Slot) -> PathBuf {
    codex_dir(slot).join("config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(config: Option<&str>, secure: Option<&str>) -> String {
        keychain_service(ClaudeEnv { config: config.map(Into::into), secure: secure.map(Into::into) })
    }

    /// Must match Claude Code byte for byte; the hash was taken from a real keychain.
    #[test]
    fn keychain_service_matches_claude_code() {
        let custom = "Claude Code-credentials-ccab81c1";
        assert_eq!(service(None, None), "Claude Code-credentials");
        assert_eq!(service(Some("/Users/jesse/.claude-jesse"), None), custom);
        assert_ne!(service(Some("/Users/jesse/.claude-jesse/"), None), custom);
        assert_eq!(service(Some("/elsewhere"), Some("/Users/jesse/.claude-jesse")), custom);
        assert_eq!(service(Some("/elsewhere"), Some("")), "Claude Code-credentials");
        assert_eq!(service(Some("/cafe\u{301}"), None), service(Some("/caf\u{e9}"), None));
    }
}
