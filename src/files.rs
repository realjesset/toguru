//! Reading and atomically writing the files credentials live in.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};
use crate::process::Hold;

/// File contents, or `None` when it doesn't exist.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::io("read", path, &error)),
    }
}

pub fn invalid_json(path: &Path) -> Error {
    Error::hint(format!("{} is not valid JSON.", path.display()), "Fix or move the file aside, then try again.")
}

/// Parsed JSON, or `None` when the file doesn't exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match read(path)? {
        Some(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|_| invalid_json(path)),
        None => Ok(None),
    }
}

/// A new file only its owner can read; fails when it already exists.
pub fn create_private(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Push data to the drive before the rename makes it visible, so a power cut
/// can't leave an empty vault behind. Plain `fsync`: `File::sync_all` is a full
/// drive-cache flush on macOS, which costs far more than it adds here.
fn flush(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for as long as `file` is borrowed.
        if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    file.sync_data()
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    // Virus scanners briefly hold freshly written files open on Windows.
    #[cfg(windows)]
    for _ in 0..20 {
        match fs::rename(from, to) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            done => return done,
        }
    }
    fs::rename(from, to)
}

/// Where a path leads when nothing exists there yet: the end of its links, or
/// the path itself when it isn't one.
fn follow_dangling(path: &Path) -> PathBuf {
    let mut target = path.to_path_buf();
    while let Ok(next) = fs::read_link(&target) {
        // Relative links start from the directory the link is in.
        target.pop();
        target.push(next);
    }
    target
}

/// Replace a file in one step, readable only by its owner. A symlinked target
/// (dotfile managers) is written through, so the link itself survives.
pub fn write(path: &Path, contents: &[u8]) -> Result<()> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);

    let target = match fs::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.kind() == ErrorKind::NotFound => follow_dangling(path),
        Err(error) => return Err(Error::io("write", path, &error)),
    };
    let mut name = target.clone().into_os_string();
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{:x}.{unique}.tmp", std::process::id(), crate::util::now_ms()));
    let temporary = PathBuf::from(name);

    // Dying now would leave a copy of the credentials behind.
    let _hold = Hold::signals();
    let outcome = create_private(&temporary)
        .or_else(|error| match (error.kind(), target.parent()) {
            (ErrorKind::NotFound, Some(parent)) => {
                fs::create_dir_all(parent)?;
                create_private(&temporary)
            }
            _ => Err(error),
        })
        .and_then(|mut file| {
            file.write_all(contents)?;
            flush(&file)?;
            drop(file);
            rename(&temporary, &target)
        });
    outcome.map_err(|error| {
        let _ = fs::remove_file(&temporary);
        Error::io("write", path, &error)
    })
}

pub fn to_json(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|error| Error::new(error.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write(path, &to_json(value)?)
}

/// Delete a file; one that's already gone is fine.
pub fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Error::io("delete", path, &error)),
        _ => Ok(()),
    }
}

/// Link `target` to `source`. Windows needs a privilege for symlinks, so there
/// it falls back to a hard link (files) or a junction (directories).
pub fn link(source: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(source, target);
    #[cfg(windows)]
    {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        if source.is_dir() {
            return symlink_dir(source, target).or_else(|error| {
                let made = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .args([target, source])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()?;
                if made.success() { Ok(()) } else { Err(error) }
            });
        }
        symlink_file(source, target).or_else(|_| fs::hard_link(source, target))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn a_dangling_symlink_is_written_through() {
        let dir = TempDir::new();
        let (outer, inner) = (dir.join("outer.json"), dir.join("dotfiles/inner.json"));
        fs::create_dir(dir.join("dotfiles")).unwrap();
        link(Path::new("dotfiles/inner.json"), &outer).unwrap();
        link(Path::new("store/real.json"), &inner).unwrap();

        write(&outer, b"secret").unwrap();
        assert_eq!(fs::read_link(&outer).unwrap(), Path::new("dotfiles/inner.json"));
        assert_eq!(fs::read_link(&inner).unwrap(), Path::new("store/real.json"));
        assert_eq!(fs::read(dir.join("dotfiles/store/real.json")).unwrap(), b"secret");
    }
}
