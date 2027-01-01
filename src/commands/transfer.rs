//! `tg export`, `import` and `providers`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::provider::{Registry, example};
use crate::store::{Data, Store, parse_export};
use crate::ui::{self, ink, mark};
use crate::{files, paths};

pub fn export(registry: &Registry, only: Option<&str>, out: Option<&str>) -> Result<()> {
    let store = Store::load()?;
    let mut data = store.data().clone();
    if let Some(only) = only {
        let id = &registry.get(only)?.id;
        let state = data.providers.remove(id).unwrap_or_default();
        data = Data { providers: BTreeMap::from([(id.clone(), state)]), ..data };
    }
    let Some(out) = out else {
        ui::json(&json!(data));
        return Ok(());
    };
    files::write_json(Path::new(out), &data)?;
    ui::success(&format!("Exported accounts to {out}."));
    ui::warn("This file contains credentials — keep it private.");
    Ok(())
}

/// Merge an export into the vault. Nothing becomes active: importing doesn't
/// change what's signed in.
pub fn import(registry: &Registry, file: &str, overwrite: bool) -> Result<()> {
    let raw: Value = files::read_json(Path::new(file))?.ok_or_else(|| Error::new(format!("File not found: {file}")))?;
    let known = |id: &str| registry.providers.iter().any(|provider| provider.id == id);
    let data = parse_export(raw, known)?;
    let count = Store::load()?.merge(data, overwrite)?;
    ui::success(&format!("Imported {count} account{} from {file}.", if count == 1 { "" } else { "s" }));
    if count > 0 {
        ui::hint("Activate one with: tg switch");
    }
    Ok(())
}

pub fn providers(registry: &Registry, as_json: bool) -> Result<()> {
    let dir = paths::providers_dir();
    if as_json {
        let providers: Vec<_> = registry
            .providers
            .iter()
            .map(|provider| {
                json!({
                    "id": provider.id,
                    "name": provider.name,
                    "aliases": provider.aliases,
                    "source": provider.source.as_ref().map_or_else(|| json!("builtin"), |source| json!(source)),
                    "login": provider.can_login(),
                    "homes": provider.homes().map(|homes| json!({ "env": homes.env, "command": homes.command })),
                })
            })
            .collect();
        ui::json(&json!({ "dir": dir, "providers": providers, "problems": registry.problems }));
        return Ok(());
    }
    for provider in &registry.providers {
        ui::out(&ui::heading(provider));
        let mut bits = vec![match &provider.source {
            Some(source) => ink::lavender(&format!("declared · {}", source.display())),
            None => ink::muted("built-in"),
        }];
        if !provider.aliases.is_empty() {
            bits.push(ink::muted(&format!("aliases: {}", provider.aliases.join(", "))));
        }
        bits.push(ink::muted(if provider.can_login() { "login ✓" } else { "no login (use tg add)" }));
        if let Some(homes) = provider.homes() {
            bits.push(ink::muted(&format!("homes via {}", homes.env)));
        }
        ui::out(&format!("  {}  {}", ink::muted(&provider.id), bits.join(&ink::muted("  ·  "))));
    }
    ui::out("");
    let dir = dir.display();
    ui::out(&ink::muted(&format!("Declare your own in {dir}/<id>.json — start one with: tg providers init <id>")));
    for problem in &registry.problems {
        ui::warn(&format!("Skipped: {problem}"));
    }
    Ok(())
}

pub fn init_provider(registry: &Registry, id: &str) -> Result<()> {
    if registry.find(id).is_some() {
        return Err(Error::new(format!("A provider named \"{id}\" already exists.")));
    }
    let file = paths::providers_dir().join(format!("{id}.json"));
    let definition = example(id);
    // The id becomes a file name, so it has to be a real one.
    crate::provider::Provider::declared(&definition, &file, &[])
        .map_err(|problems| Error::hint(format!("Can't use \"{id}\" as a provider id."), problems.join("; ")))?;
    if file.exists() {
        return Err(Error::new(format!("{} already exists.", file.display())));
    }
    files::write_json(&file, &definition)?;
    ui::success(&format!("Wrote {}", file.display()));
    ui::hint(&format!("Edit \"dir\", \"files\", \"login\" and \"fields\" to match the CLI, then: tg list {id}"));
    ui::hint(&format!(
        "Add \"dirEnv\" (the CLI's config-dir env var) to unlock account homes {}",
        ink::blue(mark::HOME)
    ));
    Ok(())
}
