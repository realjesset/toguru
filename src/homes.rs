//! Account homes: a config dir per profile, whose CLI keeps the only copy of the login.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::live::{capture_home, require_whole};
use crate::paths;
use crate::placement::valid_name;
use crate::process::Shield;
use crate::provider::{Homes, Provider};
use crate::store::{Account, Store};
use crate::util::resolve;

pub fn require_homes(provider: &Provider) -> Result<Homes<'_>> {
    provider.homes().ok_or_else(|| {
        let message =
            format!("{} can't be pointed at another config dir, so it can't have account homes.", provider.name);
        match &provider.source {
            Some(source) => {
                Error::hint(message, format!("Add \"dirEnv\" to {} if its CLI supports one.", source.display()))
            }
            None => Error::new(message),
        }
    })
}

/// Where a new home goes: `~/.toguru/homes/<provider>/<name>`, or `-2`, `-3`…
/// after it. A renamed profile keeps its old directory, so the name being free
/// doesn't mean the directory is. Case is ignored, as macOS and Windows do.
pub fn free_home_path(provider: &Provider, store: &Store, name: &str) -> Result<PathBuf> {
    let name = valid_name(name)?;
    let root = paths::homes_dir().join(&provider.id);
    let owned: Vec<_> = store
        .list(&provider.id)
        .into_iter()
        .filter_map(|account| account.home.as_ref().map(|home| home.to_lowercase()))
        .collect();
    let taken = |dir: &Path| dir.symlink_metadata().is_ok() || owned.contains(&dir.to_string_lossy().to_lowercase());
    let (mut dir, mut next) = (root.join(name), 2);
    while taken(&dir) {
        dir = root.join(format!("{name}-{next}"));
        next += 1;
    }
    Ok(dir)
}

pub fn require_home(provider: &Provider, account: &Account) -> Result<PathBuf> {
    account.home.as_ref().map(PathBuf::from).ok_or_else(|| {
        Error::hint(
            format!("\"{}\" doesn't have an account home yet.", account.name),
            format!("Give it one with: tg home {} {}", provider.id, account.name),
        )
    })
}

/// Create a home: settings linked from the default config dir, plus whatever
/// the provider seeds a fresh one with. An existing directory is an error: it
/// may hold another profile's login. On failure nothing is left behind.
pub fn prepare(provider: &Provider, dir: &Path) -> Result<()> {
    let homes = require_homes(provider)?;
    // Settings are linked from the default config dir, so it has to be the real one.
    provider.require_default_slot()?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(true)
        .create(dir.parent().unwrap_or(dir))
        .and_then(|()| builder.recursive(false).create(dir))
        .map_err(|error| Error::io("create", dir, &error))?;
    furnish(provider, &homes, dir).inspect_err(|_| {
        // Why it failed matters more than a failed clean-up.
        let _ = discard(provider, dir);
    })
}

fn furnish(provider: &Provider, homes: &Homes, dir: &Path) -> Result<()> {
    let base = provider.base_dir();
    for entry in &homes.shared {
        let (source, target) = (base.join(entry), dir.join(entry));
        // Not `exists`: that is false for a dangling link, which is still in the way.
        if source.exists() && target.symlink_metadata().is_err() {
            let parent = target.parent().unwrap_or(dir);
            fs::create_dir_all(parent)
                .and_then(|()| crate::files::link(&source, &target))
                .map_err(|error| Error::io("link", &target, &error))?;
        }
    }
    provider.seed_home(dir)
}

/// Move a saved profile into its own home. From then on its CLI owns the login
/// and the vault only mirrors it. Refused while the profile is live: two copies
/// would share one refresh token, and the first refresh would kill the other.
pub fn move_in(provider: &Provider, store: &mut Store, name: &str) -> Result<PathBuf> {
    require_homes(provider)?;
    store.transaction(|store| {
        let account = store
            .get(&provider.id, name)
            .cloned()
            .ok_or_else(|| Error::new(format!("No saved account named \"{name}\".")))?;
        if let Some(home) = account.home {
            return Ok(PathBuf::from(home));
        }
        if store.active(&provider.id) == Some(name) {
            return Err(Error::hint(
                format!(
                    "\"{name}\" is live in {}'s default slot, so moving it would leave two copies of one login.",
                    provider.name
                ),
                format!(
                    "Switch the default slot to another account first, or start the home with a fresh login: tg home {} <new-name> --login",
                    provider.id
                ),
            ));
        }
        // A default slot that can't be read says nothing about this profile.
        if let Ok(live) = provider.read(None) {
            require_whole(provider, store, &live, Some(name))?;
        }
        // An interrupted move would leave a home nobody knows about.
        let _shield = Shield::raise();
        let dir = free_home_path(provider, store, name)?;
        prepare(provider, &dir)?;
        let moved = provider
            .read(Some(&dir))
            .and_then(|live| provider.write(&account.credential, Some(&dir), &live))
            .and_then(|()| store.set_home(&provider.id, name, Some(dir.to_string_lossy().into_owned())))
            .and_then(|()| store.save());
        if let Err(error) = moved {
            // The vault still has the login. It must not point at a deleted home,
            // and why the move failed matters more than a failed clean-up.
            let _ = store.set_home(&provider.id, name, None);
            let _ = discard(provider, &dir);
            return Err(error);
        }
        Ok(dir)
    })
}

/// Bring a home profile back: capture its newest login, then delete the home,
/// so exactly one copy remains. The profile keeps its home until that is gone,
/// so a failed delete can be retried.
pub fn move_out(provider: &Provider, store: &mut Store, name: &str) -> Result<()> {
    store.transaction(|store| {
        let account =
            store.get(&provider.id, name).ok_or_else(|| Error::new(format!("No saved account named \"{name}\".")))?;
        let dir = require_home(provider, account)?;
        capture_home(provider, store, name, None)?;
        // The newest tokens must be safe on disk before their only other copy goes.
        store.save()?;
        store.require_lock()?;
        let _shield = Shield::raise();
        discard(provider, &dir)?;
        store.set_home(&provider.id, name, None)?;
        store.save()
    })
}

/// Delete a home and any login it kept elsewhere.
pub fn discard(provider: &Provider, dir: &Path) -> Result<()> {
    provider.forget_home(dir)?;
    // Only ever delete inside our own homes directory.
    let (dir, root) = (resolve(dir), resolve(&paths::homes_dir()));
    if dir != root && dir.starts_with(&root) && dir.exists() {
        // The login goes first: a home that is only partly deleted must read as
        // signed out, not as a login with pieces missing.
        crate::files::remove(&provider.login_file(&dir))?;
        fs::remove_dir_all(&dir).map_err(|error| Error::io("delete", &dir, &error))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Syntax {
    Posix,
    Fish,
    PowerShell,
}

/// Shell lines that point the current shell at a home.
pub fn env_script(homes: &Homes, dir: &Path, shell: Syntax) -> String {
    let dir = dir.to_string_lossy();
    let (clear, set): (fn(&str) -> String, String) = match shell {
        Syntax::Posix => {
            (|name| format!("unset {name}"), format!("export {}='{}'", homes.env, dir.replace('\'', r"'\''")))
        }
        // Inside fish's single quotes, only \ and ' are special.
        Syntax::Fish => (
            |name| format!("set -e {name}"),
            format!("set -gx {} '{}'", homes.env, dir.replace('\\', r"\\").replace('\'', r"\'")),
        ),
        // Single quotes: nothing inside expands, and a quote is doubled.
        Syntax::PowerShell => (
            |name| format!("Remove-Item Env:{name} -ErrorAction SilentlyContinue"),
            format!("$env:{} = '{}'", homes.env, dir.replace('\'', "''")),
        ),
    };
    homes.clear.iter().map(|name| clear(name)).chain([set]).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{credential, sandbox};
    use serde_json::json;

    fn save_in_home(store: &mut Store, name: &str, dir: &Path) {
        store.upsert("fake", name, credential(json!({"who": "A"})), None, false).unwrap();
        store.set_home("fake", name, Some(dir.to_string_lossy().into_owned())).unwrap();
    }

    #[test]
    fn a_renamed_profile_keeps_its_home_to_itself() {
        let sandbox = sandbox();
        let provider = sandbox.provider();
        let mut store = Store::load().unwrap();
        let first = free_home_path(&provider, &store, "work").unwrap();
        assert_eq!(first, paths::homes_dir().join("fake").join("work"));
        save_in_home(&mut store, "work", &first);
        store.rename("fake", "work", "job").unwrap();
        assert_eq!(free_home_path(&provider, &store, "work").unwrap(), first.with_file_name("work-2"));
    }

    #[test]
    fn a_directory_already_on_disk_is_not_reused() {
        let sandbox = sandbox();
        let provider = sandbox.provider();
        let store = Store::load().unwrap();
        let first = free_home_path(&provider, &store, "work").unwrap();
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(first.with_file_name("work-2")).unwrap();
        assert_eq!(free_home_path(&provider, &store, "work").unwrap(), first.with_file_name("work-3"));
    }

    #[test]
    fn homes_that_differ_only_in_case_are_the_same() {
        let sandbox = sandbox();
        let provider = sandbox.provider();
        let mut store = Store::load().unwrap();
        let upper = free_home_path(&provider, &store, "Work").unwrap();
        save_in_home(&mut store, "Work", &upper);
        assert_eq!(free_home_path(&provider, &store, "work").unwrap(), upper.with_file_name("work-2"));
    }

    #[test]
    fn a_path_cannot_break_out_of_its_quotes() {
        let homes = Homes { env: "H", command: "x", shared: vec![], clear: &["OLD"] };
        let script = |shell| env_script(&homes, Path::new("/it's $(x)"), shell);
        assert_eq!(script(Syntax::Posix), "unset OLD\nexport H='/it'\\''s $(x)'");
        assert_eq!(script(Syntax::Fish), "set -e OLD\nset -gx H '/it\\'s $(x)'");
        assert!(script(Syntax::PowerShell).ends_with("$env:H = '/it''s $(x)'"));
    }
}
