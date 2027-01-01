//! Accounts in words: auth state, relative times, list rows.

use super::{ink, mark};
use crate::provider::{Descriptor, Provider};
use crate::store::Account;
use crate::util::{DAY, HOUR, MINUTE, now_ms};

/// Claude Code itself starts nagging this long before a login ends.
const REAUTH_WARNING: i64 = 3 * DAY;

/// What can be told about a login without asking its provider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Auth {
    Valid,
    /// Usable, but the login itself ends within days; refreshing can't extend it.
    ReauthSoon,
    /// The access token expired; the CLI renews it on next use.
    Expired,
    /// Can't recover on its own: sign in again.
    NeedsReauth,
    Unknown,
}

impl Auth {
    pub fn of(login: &Descriptor, now: i64) -> Self {
        if login.api_key {
            return Self::Valid;
        }
        if login.can_refresh == Some(false) {
            return Self::NeedsReauth;
        }
        match login.refresh_expires_at {
            Some(end) if end <= now => return Self::NeedsReauth,
            Some(end) if end - now <= REAUTH_WARNING => return Self::ReauthSoon,
            _ => {}
        }
        match login.expires_at {
            Some(expiry) if expiry <= now => Self::Expired,
            Some(_) => Self::Valid,
            None if login.refresh_expires_at.is_some() => Self::Valid,
            None => Self::Unknown,
        }
    }

    /// The name used in `--json` output and the keeper's state.
    pub fn id(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::ReauthSoon => "reauth-soon",
            Self::Expired => "expired",
            Self::NeedsReauth => "needs-reauth",
            Self::Unknown => "unknown",
        }
    }
}

fn rounded(ms: i64, unit: i64) -> i64 {
    (ms + unit / 2).div_euclid(unit)
}

/// "in 7 hours", "2 days ago", "tomorrow".
pub fn relative(at: i64, now: i64) -> String {
    let diff = at - now;
    let (unit, name) = match diff.abs() {
        DAY.. => (DAY, "day"),
        HOUR.. => (HOUR, "hour"),
        _ => (MINUTE, "minute"),
    };
    let count = rounded(diff, unit);
    let plural = if count.abs() == 1 { "" } else { "s" };
    match (name, count) {
        ("day", 1) => "tomorrow".into(),
        ("day", -1) => "yesterday".into(),
        (_, 0) => format!("this {name}"),
        (_, 1..) => format!("in {count} {name}{plural}"),
        _ => format!("{} {name}{plural} ago", -count),
    }
}

/// `15m`, `7h`, `2d`
fn short_span(ms: i64) -> String {
    match ms.abs() {
        abs @ DAY.. => format!("{}d", rounded(abs, DAY)),
        abs @ HOUR.. => format!("{}h", rounded(abs, HOUR)),
        abs => format!("{}m", rounded(abs, MINUTE).max(1)),
    }
}

fn badge(login: &Descriptor, now: i64) -> String {
    match Auth::of(login, now) {
        Auth::Valid => ink::green(mark::OK),
        Auth::ReauthSoon => {
            let left = login.refresh_expires_at.unwrap_or(now) - now;
            ink::yellow(&format!("{} re-auth in {}", mark::SOON, short_span(left)))
        }
        Auth::Expired => ink::muted(&format!("{} auto-refresh", mark::REFRESH)),
        Auth::NeedsReauth => ink::red(&format!("{} re-auth", mark::ERROR)),
        Auth::Unknown => String::new(),
    }
}

/// A sentence about a login's state.
pub fn summary(login: &Descriptor, now: i64) -> String {
    let when = |at: Option<i64>| relative(at.unwrap_or(now), now);
    match Auth::of(login, now) {
        Auth::Valid if login.api_key => ink::green(&format!("{} API key — never expires", mark::OK)),
        Auth::Valid => {
            let mut text = ink::green(&format!("{} signed in", mark::OK));
            if login.expires_at.is_some() {
                text += &ink::muted(&format!(" · token renews {}", when(login.expires_at)));
            }
            if login.refresh_expires_at.is_some() {
                text += &ink::muted(&format!(" · re-login due {}", when(login.refresh_expires_at)));
            }
            text
        }
        Auth::ReauthSoon => ink::yellow(&format!(
            "{} login ends {} — refreshing can't extend it, sign in again",
            mark::SOON,
            when(login.refresh_expires_at)
        )),
        Auth::Expired => ink::blue(&format!(
            "{} token expired {} — renews itself on next use",
            mark::REFRESH,
            when(login.expires_at)
        )),
        Auth::NeedsReauth => {
            let why = match login.refresh_expires_at {
                Some(end) if end <= now => format!("login ended {}", relative(end, now)),
                _ => "no refresh token".into(),
            };
            ink::red(&format!("{} signed out ({why}) — sign in again", mark::ERROR))
        }
        Auth::Unknown => ink::muted("· auth status unknown"),
    }
}

/// Plan, org and email, minus what the account's name already says.
fn meta(account: &Account, login: &Descriptor) -> String {
    // Personal Claude orgs are named after the email; skip that noise.
    let org = login.org.as_deref().filter(|org| !login.email.as_ref().is_some_and(|email| org.contains(email)));
    let who = account.label.as_deref().or(login.email.as_deref()).filter(|who| *who != account.name);
    [login.plan.as_deref(), org, who].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// `● name   plan · org  ✓`, with the name padded to `width`.
pub fn row(provider: &Provider, account: &Account, live: bool, width: usize) -> String {
    let login = provider.describe(&account.credential);
    let marker = if account.home.is_some() {
        ink::blue(mark::HOME)
    } else if live {
        ink::pink(mark::LIVE)
    } else {
        ink::muted(mark::IDLE)
    };
    let name = if live { ink::bold(&account.name) } else { account.name.clone() };
    let pad = " ".repeat(width.saturating_sub(account.name.chars().count()));
    let meta = meta(account, &login);
    let meta = if meta.is_empty() { meta } else { ink::muted(&meta) };
    let parts = [format!("{marker} {name}{pad}"), meta, badge(&login, now_ms())];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("  ")
}

/// The width that fits every name.
pub fn name_width(accounts: &[&Account]) -> usize {
    accounts.iter().map(|account| account.name.chars().count()).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_780_000_000_000;

    fn auth(expires: Option<i64>, ends: Option<i64>, can_refresh: Option<bool>) -> Auth {
        let login = Descriptor {
            expires_at: expires.map(|at| NOW + at),
            refresh_expires_at: ends.map(|at| NOW + at),
            can_refresh,
            ..Descriptor::default()
        };
        Auth::of(&login, NOW)
    }

    #[test]
    fn auth_states() {
        let yes = Some(true);
        assert_eq!(auth(Some(HOUR), None, yes), Auth::Valid);
        assert_eq!(auth(Some(-HOUR), None, yes), Auth::Expired);
        assert_eq!(auth(Some(DAY), None, Some(false)), Auth::NeedsReauth);
        // The login's own deadline wins over a live access token…
        assert_eq!(auth(Some(HOUR), Some(-1), yes), Auth::NeedsReauth);
        // …and over an expiry that heals itself.
        assert_eq!(auth(Some(-HOUR), Some(2 * DAY), yes), Auth::ReauthSoon);
        assert_eq!(auth(Some(HOUR), Some(4 * DAY), yes), Auth::Valid);
        assert_eq!(auth(None, None, None), Auth::Unknown);
        let key = Descriptor { api_key: true, can_refresh: Some(false), ..Descriptor::default() };
        assert_eq!(Auth::of(&key, NOW), Auth::Valid);
    }

    #[test]
    fn relative_times() {
        for (offset, expected) in [
            (7 * HOUR, "in 7 hours"),
            (-2 * DAY, "2 days ago"),
            (DAY, "tomorrow"),
            (-DAY, "yesterday"),
            (HOUR, "in 1 hour"),
            (0, "this minute"),
            (-90_000, "1 minute ago"),
        ] {
            assert_eq!(relative(NOW + offset, NOW), expected);
        }
    }
}
