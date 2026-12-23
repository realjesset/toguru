//! Child processes, signals and process liveness.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use crate::error::{Error, Result};

/// A command by name. On Windows most CLIs are `.cmd` shims, which only start
/// when named in full.
pub fn command(name: &str) -> Command {
    #[cfg(windows)]
    if Path::new(name).extension().is_none() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            for extension in ["exe", "cmd", "bat"] {
                let candidate = dir.join(format!("{name}.{extension}"));
                if candidate.is_file() {
                    return Command::new(candidate);
                }
            }
        }
    }
    Command::new(name)
}

/// Point a child at an account home: set the CLI's config-dir variable and
/// clear the ones that would override it.
pub fn enter_home(command: &mut Command, env: &str, clear: &[&str], dir: &Path) {
    for name in clear {
        command.env_remove(name);
    }
    command.env(env, dir);
}

/// Run a child on this terminal and return its exit code. Ctrl-C goes to the
/// child alone: tg has to outlive it to save what it left behind.
pub fn attached(mut command: Command, name: &str) -> Result<i32> {
    let mut child = command.spawn().map_err(|error| match error.kind() {
        ErrorKind::NotFound => Error::hint(
            format!("Could not find \"{name}\" on your PATH."),
            format!("Install the {name} CLI and try again."),
        ),
        _ => Error::new(format!("Couldn't start \"{name}\": {error}")),
    })?;
    let _shield = Shield::raise();
    let status = child.wait().map_err(|error| Error::new(format!("Lost track of \"{name}\": {error}")))?;
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Ok(128 + signal);
    }
    Ok(status.code().unwrap_or(1))
}

/// Like [`attached`], but a non-zero exit is an error.
pub fn attached_ok<S: AsRef<OsStr>>(mut command: Command, name: &str, args: &[S]) -> Result<()> {
    command.args(args);
    match attached(command, name)? {
        0 => Ok(()),
        code => {
            let args: Vec<_> = args.iter().map(|arg| arg.as_ref().to_string_lossy()).collect();
            Err(Error::new(format!("\"{name} {}\" exited with code {code}.", args.join(" "))))
        }
    }
}

/// While raised, Ctrl-C and friends are ignored (children started meanwhile
/// ignore them too). Keeps a login from being left half-switched. On Windows
/// only Ctrl-C can be ignored: closing the console still ends tg.
pub struct Shield {
    #[cfg(unix)]
    previous: [(libc::c_int, libc::sighandler_t); 4],
}

/// How many shields are up. Windows has a single switch for all of them, so
/// only the last one down may turn Ctrl-C back on.
#[cfg(windows)]
static RAISED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(windows)]
fn ignore_ctrl_c(ignore: bool) {
    // SAFETY: without a handler routine this only flips the process's own flag.
    unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, i32::from(ignore)) };
}

impl Shield {
    pub fn raise() -> Self {
        #[cfg(windows)]
        if RAISED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            ignore_ctrl_c(true);
        }
        Self {
            #[cfg(unix)]
            previous: [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT]
                // SAFETY: SIG_IGN is a valid disposition for these signals.
                .map(|signal| (signal, unsafe { libc::signal(signal, libc::SIG_IGN) })),
        }
    }
}

#[cfg(unix)]
impl Drop for Shield {
    fn drop(&mut self) {
        for (signal, handler) in self.previous {
            // SAFETY: restores the disposition `raise` replaced.
            unsafe { libc::signal(signal, handler) };
        }
    }
}

#[cfg(windows)]
impl Drop for Shield {
    fn drop(&mut self) {
        if RAISED.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            ignore_ctrl_c(false);
        }
    }
}

/// Puts off Ctrl-C and friends until it is dropped. Where a [`Shield`] throws
/// a signal away, this keeps it pending, so tg still stops, just not halfway
/// through a write. It covers the calling thread, and holds nest.
///
/// Children started meanwhile inherit the blocked signals and never unblock
/// them on their own, so only start short-lived helpers under a hold, not a CLI
/// the user may want to interrupt.
///
/// Windows can't defer Ctrl-C, so there it is ignored as under a [`Shield`].
pub struct Hold {
    #[cfg(unix)]
    previous: libc::sigset_t,
    #[cfg(windows)]
    _shield: Shield,
}

impl Hold {
    #[cfg(unix)]
    pub fn signals() -> Self {
        // SAFETY: both sets are plain data, initialized by sigemptyset and
        // pthread_sigmask before they are read.
        unsafe {
            let mut held = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigemptyset(&mut held);
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                libc::sigaddset(&mut held, signal);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &held, &mut previous);
            Self { previous }
        }
    }

    #[cfg(windows)]
    pub fn signals() -> Self {
        Self { _shield: Shield::raise() }
    }
}

#[cfg(unix)]
impl Drop for Hold {
    fn drop(&mut self) {
        // SAFETY: restores the mask `signals` replaced.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut()) };
    }
}

#[cfg(unix)]
pub fn is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
pub fn terminate(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        // SAFETY: plain signal delivery; failure means it already exited.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

#[cfg(windows)]
pub fn is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: the handle is checked before use and closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            // Someone else's process, but a running one.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        running
    }
}

#[cfg(windows)]
pub fn terminate(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: the handle is checked before use and closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 0);
            CloseHandle(handle);
        }
    }
}

/// Start the command in the background, detached from this terminal.
pub fn detach(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no parent state.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
}
