//! `tg home`, `run` and `env`: profiles that live in a config dir of their own.

use std::ffi::OsString;

use super::{find_account, name_or_pick};
use crate::error::{Error, Result};
use crate::homes::{self, Syntax};
use crate::live::capture_home;
use crate::process;
use crate::provider::Provider;
use crate::store::Store;
use crate::ui::{self, face, ink};

/// Move a profile into a home of its own, or back out with `leave`. With
/// `login`, make a new profile by signing in inside a fresh one.
pub fn run(provider: &Provider, name: Option<&str>, login: bool, leave: bool) -> Result<()> {
    homes::require_homes(provider)?;
    let id = &provider.id;
    if login {
        if name.is_none() {
            return Err(Error::hint("A new home needs a profile name.", format!("e.g. tg home {id} work --login")));
        }
        return super::auth::run(provider, name, true);
    }
    let mut store = Store::load()?;
    let question = if leave { "Which profile should leave its home?" } else { "Which profile gets its own home?" };
    let name = name_or_pick(&store, provider, name, question, |account| account.home.is_some() == leave)?;
    if leave {
        homes::move_out(provider, &mut store, &name)?;
        ui::success(&format!("{} left its home; switch to it with tg switch {id} {name}", ink::bold(&name)));
        return Ok(());
    }
    let dir = homes::move_in(provider, &mut store, &name)?;
    ui::success(&format!("{} now lives in its own home  {}", ink::bold(&name), ink::pink(face::CHEER)));
    ui::hint(&dir.display().to_string());
    ui::hint(&format!("Run it: tg run {id} {name}   ·   or in this shell: eval \"$(tg env {id} {name})\""));
    Ok(())
}

/// Run the provider's CLI inside a profile's home, returning its exit code.
pub fn launch(provider: &Provider, name: &str, args: &[OsString]) -> Result<i32> {
    let homes = homes::require_homes(provider)?;
    let mut store = Store::load()?;
    let account = find_account(&store, provider, name)?;
    let (name, dir) = (account.name.clone(), homes::require_home(provider, account)?);
    let mut command = process::command(homes.command);
    command.args(args);
    process::enter_home(&mut command, homes.env, homes.clear, &dir);
    let code = process::attached(command, homes.command)?;
    // Mirror what the CLI refreshed. The CLI's own exit code is the answer
    // here, so trouble with the copy is only a warning.
    if let Err(error) = capture_home(provider, &mut store, &name, None) {
        ui::warn(&format!("Couldn't save {name}'s latest token: {error}"));
    }
    Ok(code)
}

fn detect_shell() -> Syntax {
    if cfg!(windows) {
        return Syntax::PowerShell;
    }
    let shell = std::env::var("SHELL").unwrap_or_default();
    if shell.rsplit('/').next() == Some("fish") { Syntax::Fish } else { Syntax::Posix }
}

pub fn env(provider: &Provider, name: &str, shell: Option<&str>) -> Result<()> {
    let homes = homes::require_homes(provider)?;
    let store = Store::load()?;
    let dir = homes::require_home(provider, find_account(&store, provider, name)?)?;
    let shell = match shell {
        None => detect_shell(),
        Some("posix") => Syntax::Posix,
        Some("fish") => Syntax::Fish,
        Some("powershell") => Syntax::PowerShell,
        Some(other) => {
            return Err(Error::hint(format!("Unknown shell \"{other}\"."), "Use posix, fish or powershell."));
        }
    };
    ui::out(&homes::env_script(&homes, &dir, shell));
    Ok(())
}
