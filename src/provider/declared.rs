//! Providers users declare in `~/.toguru/providers/<id>.json`: any CLI whose
//! login is a set of files, captured and restored together.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{Descriptor, Homes, Live};
use crate::error::{Error, Result};
use crate::files;
use crate::paths::{Slot, expand_home};
use crate::util::{decode_jwt, hex, millis, parse_iso, resolve, text, truthy, unhex};

const FIELDS: [&str; 5] = ["email", "identity", "plan", "expiresAt", "refreshToken"];

/// Where a descriptor field lives inside the captured files.
struct Field {
    file: String,
    /// Dot path into the file's JSON.
    path: String,
    /// The value is a JWT; read this claim from it.
    jwt: Option<String>,
    /// How `expiresAt` is written: `ms` (default), `s` or `iso`.
    unit: Option<String>,
}

pub struct Definition {
    dir: String,
    dir_env: Option<String>,
    /// Relative to `dir`. Without the first one, nobody is signed in.
    files: Vec<String>,
    command: Option<String>,
    login: Vec<String>,
    shared: Vec<String>,
    fields: [Option<Field>; FIELDS.len()],
}

/* --- parsing --- */

fn string(raw: &Value, key: &str) -> Option<String> {
    raw.get(key)?.as_str().map(str::to_owned)
}

/// A list of non-empty strings; absent reads as empty, anything else is `None`.
fn strings(raw: &Value, key: &str) -> Option<Vec<String>> {
    match raw.get(key) {
        None => Some(Vec::new()),
        Some(value) => value
            .as_array()?
            .iter()
            .map(|item| item.as_str().filter(|text| !text.is_empty()).map(str::to_owned))
            .collect(),
    }
}

/// A relative path that stays inside its directory, on any platform.
fn is_contained(file: &str) -> bool {
    let drive = file.as_bytes().get(1) == Some(&b':');
    !drive && !file.starts_with(['/', '\\']) && !file.split(['/', '\\']).any(|part| part == "..")
}

fn is_id(id: &str) -> bool {
    (2..=32).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A name that is safe to put in shell code, which `tg env` does.
fn is_env_name(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Check an untrusted definition: id, name, aliases and the rest, or every problem found.
pub fn parse(raw: &Value, taken: &[&str]) -> Result<(String, String, Vec<String>, Definition), Vec<String>> {
    if !raw.is_object() {
        return Err(vec!["must be a JSON object".into()]);
    }
    let mut problems = Vec::new();

    let id = string(raw, "id").unwrap_or_default();
    if !is_id(&id) {
        problems.push("\"id\" must match /^[a-z][a-z0-9-]{1,31}$/".into());
    } else if taken.contains(&id.as_str()) {
        problems.push(format!("\"id\" {id} is already used by another provider"));
    }
    let mut required = |key: &str| {
        let value = string(raw, key).unwrap_or_default();
        if value.trim().is_empty() {
            problems.push(format!("\"{key}\" is required"));
        }
        value
    };
    let (name, dir) = (required("name"), required("dir"));

    let captured = strings(raw, "files").unwrap_or_default();
    if captured.is_empty() || !captured.iter().all(|file| is_contained(file)) {
        problems.push("\"files\" must be a non-empty list of paths relative to \"dir\"".into());
    }
    let mut list = |key: &str| {
        strings(raw, key).unwrap_or_else(|| {
            problems.push(format!("\"{key}\" must be a list of strings"));
            Vec::new()
        })
    };
    let (aliases, login, shared) = (list("aliases"), list("login"), list("shared"));
    for alias in &aliases {
        if taken.contains(&alias.to_lowercase().as_str()) {
            problems.push(format!("alias \"{alias}\" is already used by another provider"));
        }
    }
    if !shared.iter().all(|entry| is_contained(entry)) {
        problems.push("\"shared\" entries must be relative to \"dir\"".into());
    }
    for key in ["dirEnv", "command"] {
        if raw.get(key).is_some_and(|value| !value.is_string()) {
            problems.push(format!("\"{key}\" must be a string"));
        }
    }
    if text(raw, "dirEnv").is_some_and(|name| !is_env_name(name)) {
        problems.push("\"dirEnv\" must match /^[A-Za-z_][A-Za-z0-9_]*$/".into());
    }

    let mut fields = [const { None }; FIELDS.len()];
    match raw.get("fields") {
        None => {}
        Some(Value::Object(declared)) => {
            for (name, field) in declared {
                let Some(slot) = FIELDS.iter().position(|known| known == name) else {
                    problems.push(format!("unknown field \"{name}\""));
                    continue;
                };
                let (Some(file), Some(path)) = (string(field, "file"), string(field, "path")) else {
                    problems.push(format!("field \"{name}\" needs \"file\" and \"path\""));
                    continue;
                };
                if !captured.contains(&file) {
                    problems.push(format!("field \"{name}\" points at \"{file}\", which isn't in \"files\""));
                }
                fields[slot] = Some(Field { file, path, jwt: string(field, "jwt"), unit: string(field, "unit") });
            }
        }
        Some(_) => problems.push("\"fields\" must be an object".into()),
    }

    if !problems.is_empty() {
        return Err(problems);
    }
    let (dir_env, command) = (text(raw, "dirEnv").map(str::to_owned), text(raw, "command").map(str::to_owned));
    let aliases = aliases.iter().map(|alias| alias.to_lowercase()).collect();
    Ok((id, name, aliases, Definition { dir, dir_env, files: captured, command, login, shared, fields }))
}

/// The starter definition `tg providers init` writes.
pub fn example(id: &str) -> Value {
    json!({
        "id": id,
        "name": format!("{id} CLI"),
        "dir": format!("~/.{id}"),
        "files": ["credentials.json"],
        "login": [id, "login"],
        "fields": {
            "email": { "file": "credentials.json", "path": "email" },
            "expiresAt": { "file": "credentials.json", "path": "expires_at", "unit": "ms" },
            "refreshToken": { "file": "credentials.json", "path": "refresh_token" }
        }
    })
}

/* --- the provider --- */

impl Field {
    fn read(&self, credential: &Value) -> Option<Value> {
        let content = credential.get("files")?.get(&self.file)?.get("json")?;
        let value = self.path.split('.').try_fold(content, |value, key| value.as_object()?.get(key))?;
        match &self.jwt {
            Some(claim) => decode_jwt(value.as_str()?)?.get(claim).cloned(),
            None => Some(value.clone()),
        }
    }
}

/// Put one file back as it was captured. One the account didn't have is
/// deleted: left behind, it would pass for part of this login.
fn restore(target: &Path, snapshot: Option<&Value>) -> Result<()> {
    let Some(snapshot) = snapshot else { return files::remove(target) };
    if let Some(content) = snapshot.get("json") {
        files::write_json(target, content)
    } else if let Some(content) = snapshot.get("text").and_then(Value::as_str) {
        files::write(target, content.as_bytes())
    } else if let Some(bytes) = snapshot.get("hex").and_then(Value::as_str).and_then(unhex) {
        files::write(target, &bytes)
    } else {
        Err(Error::hint(
            format!("The saved copy of {} is damaged.", target.display()),
            "Sign in to that account again, then save it with: tg add",
        ))
    }
}

impl Definition {
    pub fn dir(&self, slot: Slot) -> PathBuf {
        if let Some(dir) = slot {
            return dir.to_path_buf();
        }
        let moved = self.dir_env.as_ref().and_then(|name| std::env::var(name).ok());
        match moved.as_deref().map(str::trim).filter(|dir| !dir.is_empty()) {
            Some(dir) => resolve(Path::new(dir)),
            None => resolve(&expand_home(&self.dir)),
        }
    }

    pub fn homes<'a>(&'a self, id: &'a str) -> Option<Homes<'a>> {
        let command = self.command.as_deref().or(self.login.first().map(String::as_str)).unwrap_or(id);
        Some(Homes {
            env: self.dir_env.as_deref()?,
            command,
            shared: self.shared.iter().map(String::as_str).collect(),
            clear: &[],
        })
    }

    pub fn login(&self) -> Option<Vec<&str>> {
        (!self.login.is_empty()).then(|| self.login.iter().map(String::as_str).collect())
    }

    /// The first file is the login itself; the identity may be in another one.
    pub fn same_tokens(&self, a: &Value, b: &Value) -> bool {
        let first = |credential: &Value| credential.get("files")?.get(&self.files[0]).cloned();
        first(a).is_some_and(|file| first(b) == Some(file))
    }

    pub fn login_file(&self, dir: &Path) -> PathBuf {
        dir.join(&self.files[0])
    }

    pub fn read(&self, slot: Slot) -> Result<Live> {
        let dir = self.dir(slot);
        let mut captured = Map::new();
        for (index, name) in self.files.iter().enumerate() {
            let Some(bytes) = files::read(&dir.join(name))? else {
                if index == 0 {
                    return Ok(Live::default());
                }
                continue;
            };
            let snapshot = match serde_json::from_slice::<Value>(&bytes) {
                Ok(content) => json!({ "json": content }),
                Err(_) => match String::from_utf8(bytes) {
                    Ok(content) => json!({ "text": content }),
                    Err(error) => json!({ "hex": hex(error.as_bytes()) }),
                },
            };
            captured.insert(name.clone(), snapshot);
        }
        Ok(Live { credential: Some(json!({ "files": captured })), shared: Map::new() })
    }

    pub fn write(&self, name: &str, credential: &Value, slot: Slot, live: &Live) -> Result<()> {
        let captured = |credential: &Value| credential.get("files").and_then(Value::as_object).cloned();
        // Without the first file, restoring would only sign the user out.
        let Some(files) = captured(credential).filter(|files| files.contains_key(&self.files[0])) else {
            return Err(Error::new(format!("This saved {name} account has no files to restore.")));
        };
        let dir = self.dir(slot);
        self.files.iter().try_for_each(|name| restore(&dir.join(name), files.get(name))).inspect_err(|_| {
            // Don't leave one account's files next to another's. Each file is
            // tried, since the one that just failed will likely fail again.
            let previous = live.credential.as_ref().and_then(captured).unwrap_or_default();
            for name in &self.files {
                let _ = restore(&dir.join(name), previous.get(name));
            }
        })
    }

    pub fn describe(&self, credential: &Value) -> Descriptor {
        let [email, identity, plan, expires_at, refresh_token] = &self.fields;
        let read = |field: &Option<Field>| field.as_ref().and_then(|field| field.read(credential));
        let read_text = |field| read(field).and_then(|value| value.as_str().map(str::to_owned));

        let email = read_text(email);
        let identity = match read(identity) {
            Some(Value::String(text)) => Some(text),
            Some(Value::Number(number)) => Some(number.to_string()),
            _ => email.clone(),
        };
        let expires = read(expires_at);
        let expires_at = match expires_at.as_ref().and_then(|field| field.unit.as_deref()) {
            Some("iso") => expires.as_ref().and_then(Value::as_str).and_then(parse_iso),
            Some("s") => millis(expires.as_ref()).map(|seconds| seconds * 1000),
            _ => millis(expires.as_ref()),
        };
        Descriptor {
            email,
            identity,
            plan: read_text(plan),
            expires_at,
            can_refresh: refresh_token.as_ref().map(|_| truthy(read(refresh_token).as_ref())),
            ..Descriptor::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;
    use crate::testing::TempDir;

    fn definition(dir: &Path) -> Value {
        json!({
            "id": "gem", "name": "Gem CLI", "dir": dir, "files": ["oauth.json", "note.txt"],
            "fields": {
                "email": {"file": "oauth.json", "path": "user.email"},
                "identity": {"file": "oauth.json", "path": "id_token", "jwt": "sub"},
                "expiresAt": {"file": "oauth.json", "path": "expiry", "unit": "iso"},
                "refreshToken": {"file": "oauth.json", "path": "refresh"}
            }
        })
    }

    #[test]
    fn every_problem_in_a_definition_is_reported() {
        let raw = json!({
            "id": "codex", "name": "X", "dir": "~/x", "aliases": ["GPT"], "files": ["../secrets"],
            "shared": ["/etc"], "fields": {"email": {"file": "nope.json", "path": "x"}, "bogus": {}}
        });
        let problems = parse(&raw, &["codex", "gpt"]).err().unwrap().join("\n");
        for expected in ["\"id\" codex", "alias \"GPT\"", "\"files\"", "\"shared\"", "nope.json", "bogus"] {
            assert!(problems.contains(expected), "{expected} in {problems}");
        }
    }

    #[test]
    fn dir_env_must_be_a_variable_name() {
        let parsed = |name: &str| {
            let raw = json!({"id": "gem", "name": "Gem", "dir": "~/x", "files": ["a"], "dirEnv": name, "command": ""});
            parse(&raw, &[]).map(|(_, _, _, definition)| definition)
        };
        for bad in ["X; id #", "1X", "A-B", "É"] {
            assert!(parsed(bad).err().unwrap().join("\n").contains("\"dirEnv\""), "{bad}");
        }
        assert!(parsed("").ok().unwrap().homes("gem").is_none());
        let definition = parsed("_GEM_HOME2").ok().unwrap();
        let homes = definition.homes("gem").unwrap();
        assert_eq!((homes.env, homes.command), ("_GEM_HOME2", "gem"));
    }

    #[test]
    fn switching_deletes_files_the_account_does_not_have() {
        let dir = TempDir::new();
        files::write(&dir.join("oauth.json"), b"{\"who\":\"old\"}").unwrap();
        files::write(&dir.join("note.txt"), b"old").unwrap();
        let provider = Provider::declared(&definition(&dir), Path::new("gem.json"), &[]).ok().unwrap();
        let live = provider.read(None).unwrap();
        let next = json!({"files": {"oauth.json": {"json": {"who": "new"}}}});
        provider.write(&next, None, &live).unwrap();
        assert!(!dir.join("note.txt").exists());
        assert_eq!(provider.read(None).unwrap().credential, Some(next));
    }

    #[test]
    fn a_failed_restore_into_a_signed_out_slot_leaves_no_files() {
        let dir = TempDir::new();
        let provider = Provider::declared(&definition(&dir), Path::new("gem.json"), &[]).ok().unwrap();
        let next = json!({"files": {"oauth.json": {"json": {"who": "new"}}, "note.txt": {"hex": "damaged"}}});
        assert!(provider.write(&next, None, &Live::default()).is_err());
        assert_eq!(std::fs::read_dir(&*dir).unwrap().count(), 0);
    }

    #[test]
    fn binary_files_round_trip() {
        let dir = TempDir::new();
        let bytes = [0, 0xff, 0xfe, b'a', 0x80, b'\n'];
        files::write(&dir.join("oauth.json"), b"{}").unwrap();
        files::write(&dir.join("note.txt"), &bytes).unwrap();
        let provider = Provider::declared(&definition(&dir), Path::new("gem.json"), &[]).ok().unwrap();
        let credential = provider.read(None).unwrap().credential.unwrap();
        let home = dir.join("home");
        provider.write(&credential, Some(&home), &Live::default()).unwrap();
        assert_eq!(std::fs::read(home.join("note.txt")).unwrap(), bytes);
    }

    #[test]
    fn captures_describes_and_restores_a_set_of_files() {
        let dir = TempDir::new();
        let live = dir.join("live");
        let login = json!({
            "user": {"email": "me@x.com"}, "id_token": "e30.eyJzdWIiOiJ1LTQyIn0.sig",
            "refresh": "r", "expiry": "2030-01-01T00:00:00Z"
        });
        files::write_json(&live.join("oauth.json"), &login).unwrap();
        files::write(&live.join("note.txt"), b"plain text").unwrap();
        let provider = Provider::declared(&definition(&live), Path::new("gem.json"), &[]).ok().unwrap();

        let credential = provider.read(None).unwrap().credential.unwrap();
        let described = provider.describe(&credential);
        assert_eq!(described.email.as_deref(), Some("me@x.com"));
        assert_eq!(described.identity.as_deref(), Some("u-42"));
        assert_eq!((described.expires_at, described.can_refresh), (Some(1_893_456_000_000), Some(true)));

        let home = dir.join("home");
        provider.write(&credential, Some(&home), &Live::default()).unwrap();
        assert_eq!(std::fs::read(home.join("note.txt")).unwrap(), b"plain text");
        assert_eq!(provider.read(Some(&home)).unwrap().credential, Some(credential));
    }

    #[test]
    fn a_restore_that_fails_halfway_puts_the_previous_files_back() {
        let dir = TempDir::new();
        files::write(&dir.join("oauth.json"), b"{\"who\":\"old\"}").unwrap();
        // A directory where the second file goes makes its write fail.
        std::fs::create_dir(dir.join("note.txt")).unwrap();
        let provider = Provider::declared(&definition(&dir), Path::new("gem.json"), &[]).ok().unwrap();
        let live =
            Live { credential: Some(json!({"files": {"oauth.json": {"json": {"who": "old"}}}})), shared: Map::new() };
        let next = json!({"files": {"oauth.json": {"json": {"who": "new"}}, "note.txt": {"text": "x"}}});
        assert!(provider.write(&next, None, &live).is_err());
        let restored: Value = files::read_json(&dir.join("oauth.json")).unwrap().unwrap();
        assert_eq!(restored["who"], "old");
    }
}
