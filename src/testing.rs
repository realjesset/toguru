//! Support for unit tests: throwaway directories and a private `TOGURU_HOME`.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::json;

use crate::provider::Provider;

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("toguru-test-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A test's own `TOGURU_HOME`. The environment is process-wide, so tests that
/// use one run one at a time.
pub struct Sandbox {
    pub dir: TempDir,
    _turn: MutexGuard<'static, ()>,
}

pub fn sandbox() -> Sandbox {
    static TURN: Mutex<()> = Mutex::new(());
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = TempDir::new();
    // SAFETY: every test that touches the environment holds TURN.
    unsafe { std::env::set_var("TOGURU_HOME", &*dir) };
    Sandbox { dir, _turn: turn }
}

impl Sandbox {
    /// A provider whose login is `live/login.json` in this sandbox: `who` is
    /// the identity, `email` the email, `refresh` the refresh token.
    pub fn provider(&self) -> Provider {
        let definition = json!({
            "id": "fake",
            "name": "Fake",
            "dir": self.dir.join("live"),
            "files": ["login.json", "extra.json"],
            "fields": {
                "email": {"file": "login.json", "path": "email"},
                "identity": {"file": "login.json", "path": "who"},
                "refreshToken": {"file": "login.json", "path": "refresh"}
            }
        });
        Provider::declared(&definition, Path::new("fake.json"), &[]).unwrap()
    }

    /// Sign in as `who`, or out with `None`.
    pub fn sign_in(&self, login: Option<serde_json::Value>) {
        let file = self.dir.join("live/login.json");
        match login {
            Some(login) => crate::files::write_json(&file, &login).unwrap(),
            None => crate::files::remove(&file).unwrap(),
        }
    }
}

/// The credential [`Sandbox::provider`] captures for a login.
pub fn credential(login: serde_json::Value) -> serde_json::Value {
    json!({"files": {"login.json": {"json": login}}})
}
