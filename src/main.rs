//! toguru (トグル, "toggle"): switch between Claude Code, Codex and other CLI accounts.

mod cli;
mod commands;
mod error;
mod files;
mod homes;
mod keeper;
mod keychain;
mod live;
mod lock;
mod paths;
mod placement;
mod process;
mod provider;
mod store;
#[cfg(test)]
mod testing;
mod ui;
mod util;

use std::ffi::OsString;

use cli::Parsed;
use error::{Error, Result};
use provider::Registry;
use ui::prompt::can_prompt;

fn run(words: Vec<OsString>) -> Result<i32> {
    let registry = Registry::load();
    if words.is_empty() {
        // The hub, or a plain list when piped.
        if can_prompt() {
            commands::hub::open(&registry, true)?;
        } else {
            commands::accounts::list(&registry, None, false)?;
        }
        return Ok(0);
    }
    match cli::parse(&registry, words)? {
        Parsed::Run(call) => commands::dispatch(&registry, &call),
        Parsed::Help(text, asked) => {
            if asked {
                ui::out(&text);
            } else {
                ui::info(&text);
            }
            Ok(i32::from(!asked))
        }
    }
}

fn main() {
    let code = match run(std::env::args_os().skip(1).collect()) {
        Ok(code) => code,
        Err(Error::Cancelled) => {
            ui::info(&ui::ink::muted(&format!("bye {}", ui::face::WAVE)));
            130
        }
        Err(error) => {
            ui::failure(&error);
            1
        }
    };
    std::process::exit(code);
}
