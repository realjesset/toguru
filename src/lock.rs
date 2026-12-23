//! Cross-process locks: the vault's own, and the ones Claude Code takes on its login.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::error::{Error, Result};
use crate::files::create_private;
use crate::process::is_alive;

/// A lock older than this was abandoned, even if its pid has been reused.
const STALE: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(10);

fn age(modified: SystemTime) -> Duration {
    modified.elapsed().unwrap_or_default()
}

/// Waits that start short (a holder is usually done in milliseconds) and back off.
struct Backoff(u64);

impl Backoff {
    fn wait(&mut self) {
        std::thread::sleep(Duration::from_millis(self.0));
        self.0 = (self.0 * 2).min(25);
    }
}

/// An exclusive lock file holding its owner's pid. Two terminals, the hub and
/// the keeper would otherwise overwrite each other's vault changes.
#[derive(Debug)]
pub struct FileLock {
    path: PathBuf,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if self.is_ours() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// What identifies one particular lock: a later one differs in time or pid.
type Holder = (SystemTime, String);

/// The holder of an abandoned lock, or `None` when it's live or gone.
fn stale_holder(path: &Path) -> Option<Holder> {
    let content = fs::read_to_string(path).ok()?;
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    // An empty file is an owner that hasn't written its pid yet: give it time.
    let dead = content.trim().parse().is_ok_and(|pid: u32| pid > 0 && !is_alive(pid));
    (dead || age(modified) > STALE).then_some((modified, content))
}

/// Remove an abandoned lock, but only the one judged stale: waiters serialize on
/// a guard file and look again, so none deletes a lock another just took.
fn reclaim(path: &Path, holder: &Holder) {
    let mut guard = path.as_os_str().to_owned();
    guard.push(".reclaim");
    let guard = PathBuf::from(guard);
    if create_private(&guard).is_err() {
        if fs::metadata(&guard).and_then(|meta| meta.modified()).is_ok_and(|modified| age(modified) > STALE) {
            let _ = fs::remove_file(&guard);
        }
        return;
    }
    if stale_holder(path).as_ref() == Some(holder) {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_file(&guard);
}

impl FileLock {
    /// Whether this process still holds it: after a long stall (a Keychain
    /// dialog, a suspended laptop) someone may have taken it over.
    pub fn is_ours(&self) -> bool {
        fs::read_to_string(&self.path).is_ok_and(|pid| pid == std::process::id().to_string())
    }

    pub fn acquire(path: &Path) -> Result<Self> {
        let deadline = Instant::now() + TIMEOUT;
        let mut backoff = Backoff(1);
        loop {
            match create_private(path) {
                Ok(mut file) => {
                    let lock = Self { path: path.to_path_buf() };
                    return match file.write_all(std::process::id().to_string().as_bytes()) {
                        Ok(()) => Ok(lock),
                        Err(error) => {
                            // Without a pid it isn't recognised as ours, so `drop` leaves it.
                            let _ = fs::remove_file(path);
                            Err(Error::io("write", path, &error))
                        }
                    };
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    let parent = path.parent().unwrap_or(path);
                    fs::create_dir_all(parent).map_err(|error| Error::io("create", parent, &error))?;
                    continue;
                }
                // Windows reports a lock that is being deleted as "access denied".
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) if cfg!(windows) && error.kind() == ErrorKind::PermissionDenied => {}
                Err(error) => return Err(Error::io("lock", path, &error)),
            }
            if let Some(holder) = stale_holder(path) {
                reclaim(path, &holder);
            }
            if Instant::now() > deadline {
                return Err(Error::hint(
                    "The account vault is busy (another tg is writing to it).",
                    format!("If no other tg is running, delete {} and try again.", path.display()),
                ));
            }
            backoff.wait();
        }
    }
}

/// A `mkdir` lock, the kind Claude Code takes around its own login.
#[derive(Debug)]
pub struct DirLock {
    path: PathBuf,
    /// When it was created, which tells it from a later one at the same path.
    created: Option<SystemTime>,
}

/// How an attempt to take a [`DirLock`] ended.
#[derive(Debug)]
pub enum Attempt {
    Acquired(DirLock),
    /// It can't be created here (no such directory, no permission).
    Unavailable,
    /// Someone else still had it after the wait.
    Held,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        // Only ours: after a long stall someone may have taken it over.
        if modified(&self.path) == self.created {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|meta| meta.modified()).ok()
}

impl DirLock {
    /// Take the lock, waiting up to `wait` for its holder. One older than
    /// `stale` was abandoned and is taken over.
    pub fn acquire(path: PathBuf, stale: Duration, wait: Duration) -> Attempt {
        let deadline = Instant::now() + wait;
        let mut backoff = Backoff(2);
        loop {
            match fs::create_dir(&path) {
                Ok(()) => return Attempt::Acquired(Self { created: modified(&path), path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return Attempt::Unavailable,
            }
            let abandoned = modified(&path).is_some_and(|modified| age(modified) > stale);
            if abandoned && fs::remove_dir(&path).is_ok() {
                continue;
            }
            if Instant::now() > deadline {
                // An abandoned lock that can't be removed has no holder to wait for.
                return if abandoned { Attempt::Unavailable } else { Attempt::Held };
            }
            backoff.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn a_dead_owners_lock_is_reclaimed_at_once() {
        let dir = TempDir::new();
        let path = dir.join("store.lock");
        // No live process has this pid: it is above every platform's maximum.
        fs::write(&path, "2147483646").unwrap();
        let started = Instant::now();
        let lock = FileLock::acquire(&path).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(fs::read_to_string(&path).unwrap(), std::process::id().to_string());
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn releasing_leaves_a_lock_someone_else_took_over() {
        let dir = TempDir::new();
        let path = dir.join("store.lock");
        let lock = FileLock::acquire(&path).unwrap();
        fs::write(&path, "1").unwrap();
        drop(lock);
        assert!(path.exists());
    }

    #[test]
    fn a_directory_lock_is_acquired_held_or_unavailable() {
        let dir = TempDir::new();
        let wait = Duration::from_millis(20);
        let first = DirLock::acquire(dir.join("l"), STALE, wait);
        assert!(matches!(first, Attempt::Acquired(_)));
        assert!(matches!(DirLock::acquire(dir.join("l"), STALE, wait), Attempt::Held));
        drop(first);
        assert!(matches!(DirLock::acquire(dir.join("l"), STALE, wait), Attempt::Acquired(_)));
        assert!(matches!(DirLock::acquire(dir.join("missing/l"), STALE, wait), Attempt::Unavailable));
    }
}
