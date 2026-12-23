//! Colours, glyphs and output. Status goes to stderr, so stdout stays clean for
//! results and `--json`.

pub mod format;
pub mod prompt;

use std::io::{IsTerminal, Write};
use std::sync::LazyLock;

use crate::provider::Provider;

/// Whether the terminal understands escape codes. Classic Windows consoles
/// print them raw until asked not to, which this check also does.
#[cfg(windows)]
pub fn ansi() -> bool {
    static ANSI: LazyLock<bool> = LazyLock::new(crossterm::ansi_support::supports_ansi);
    *ANSI
}

#[cfg(not(windows))]
pub fn ansi() -> bool {
    true
}

static COLOUR: LazyLock<bool> = LazyLock::new(|| {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !ansi() || set("NO_COLOR") {
        return false;
    }
    let terminal = || std::io::stdout().is_terminal() && std::env::var_os("TERM").is_none_or(|term| term != "dumb");
    set("FORCE_COLOR") || set("CI") || terminal()
});

fn colour() -> bool {
    *COLOUR
}

/// Soft 256-colour tints; plain text when colour is off.
pub mod ink {
    fn tint(code: u8, text: &str) -> String {
        if super::colour() { format!("\x1b[38;5;{code}m{text}\x1b[39m") } else { text.to_owned() }
    }

    /// Bold and dim share a closing code, so reopen after a nested one.
    fn weight(open: &str, text: &str) -> String {
        if !super::colour() {
            return text.to_owned();
        }
        format!("{open}{}\x1b[22m", text.replace("\x1b[22m", &format!("\x1b[22m{open}")))
    }

    /// The brand pink.
    pub fn pink(text: &str) -> String {
        tint(218, text)
    }
    /// Deeper pink for emphasis.
    pub fn rose(text: &str) -> String {
        tint(205, text)
    }
    pub fn green(text: &str) -> String {
        tint(114, text)
    }
    pub fn blue(text: &str) -> String {
        tint(117, text)
    }
    pub fn yellow(text: &str) -> String {
        tint(221, text)
    }
    pub fn red(text: &str) -> String {
        tint(203, text)
    }
    pub fn lavender(text: &str) -> String {
        tint(183, text)
    }
    pub fn muted(text: &str) -> String {
        weight("\x1b[2m", text)
    }
    pub fn bold(text: &str) -> String {
        weight("\x1b[1m", text)
    }
}

pub mod mark {
    pub const LIVE: &str = "●";
    pub const IDLE: &str = "○";
    pub const OK: &str = "✓";
    pub const WARN: &str = "⚠";
    pub const ERROR: &str = "✖";
    pub const FLOWER: &str = "✿";
    pub const PETAL: &str = "❀";
    pub const HINT: &str = "↳";
    pub const REFRESH: &str = "⟳";
    pub const SOON: &str = "◔";
    pub const BAR: &str = "▍";
    pub const HOME: &str = "⌂";
}

/// Little faces for the moments that deserve one.
pub mod face {
    pub const CHEER: &str = "٩(◕‿◕)۶";
    pub const SPARKLE: &str = "(◕‿◕)✧";
    pub const WAVE: &str = "(^-^)/";
    pub const SLEEPY: &str = "(-_-) zzZ";
}

/// `▍Claude Code (Anthropic)`
pub fn heading(provider: &Provider) -> String {
    format!("{}{}", ink::pink(mark::BAR), ink::bold(&provider.name))
}

/// Two-line masthead for the hub, status and help.
pub fn banner() -> String {
    format!(
        "{} {} {}\n{}",
        ink::pink(mark::PETAL),
        ink::bold(&ink::rose("toguru")),
        ink::muted(&format!("v{}", env!("CARGO_PKG_VERSION"))),
        ink::muted(&format!("  {} account switcher for Claude, Codex & more", mark::HINT)),
    )
}

/* --- output: a closed pipe (`tg list | head -1`) is not an error --- */

/// A result, on stdout.
pub fn out(text: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

/// A status line, on stderr.
pub fn info(text: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{text}");
}

pub fn success(text: &str) {
    info(&format!("{} {text}", ink::green(mark::FLOWER)));
}

pub fn warn(text: &str) {
    info(&format!("{} {text}", ink::yellow(mark::WARN)));
}

pub fn error(text: &str) {
    info(&format!("{} {text}", ink::red(mark::ERROR)));
}

pub fn hint(text: &str) {
    info(&ink::muted(&format!("  {} {text}", mark::HINT)));
}

pub fn json(value: &serde_json::Value) {
    out(&format!("{value:#}"));
}

/// An expected failure, with its hint.
pub fn failure(failure: &crate::error::Error) {
    error(&failure.to_string());
    if let crate::error::Error::User { hint: Some(text), .. } = failure {
        hint(text);
    }
}
