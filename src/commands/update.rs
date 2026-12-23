//! `tg update`: install the latest version with whatever installed this one.

use std::process::Stdio;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::keeper;
use crate::process;
use crate::ui;

const PACKAGE: &str = "toguru-cli";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const MANAGERS: [(&str, &[&str]); 4] = [
    ("npm", &["install", "-g"]),
    // Without --trust, bun skips the install script and tg starts through Node again.
    ("bun", &["add", "-g", "--trust"]),
    ("pnpm", &["add", "-g"]),
    ("yarn", &["global", "add"]),
];

/// Which package manager owns a path. `None` for a cargo install, a source
/// checkout or an npx run, where updating in place makes no sense.
fn manager_of(path: &str) -> Option<&'static str> {
    // Yarn's directory is `Yarn` on Windows.
    let path = path.replace('\\', "/").to_lowercase();
    let has = |part: &str| path.contains(part);
    if has("/_npx/") || !has("/node_modules/") {
        None
    } else if has("/.bun/") || has("/bun/") {
        Some("bun")
    } else if has("/pnpm/") || has("/.pnpm/") {
        Some("pnpm")
    } else if has("/yarn/") {
        Some("yarn")
    } else {
        Some("npm")
    }
}

/// Whether `latest` is a higher version than `current`, ignoring prereleases.
fn is_newer(latest: &str, current: &str) -> bool {
    let parse = |version: &str| {
        let mut parts = version.split('-').next().unwrap_or("").split('.').map(|part| part.parse().unwrap_or(0));
        [(); 3].map(|()| parts.next().unwrap_or(0u64))
    };
    parse(latest) > parse(current)
}

/// Ask the npm registry. `curl` ships with macOS, Windows and nearly every
/// Linux, and spares tg a TLS stack of its own for this one request.
fn latest_version() -> Result<String> {
    let output = process::command("curl")
        .args(["-fsSL", "--max-time", "15", "-H", "accept: application/json"])
        .arg(format!("https://registry.npmjs.org/{PACKAGE}/latest"))
        .stdin(Stdio::null())
        .output()
        .map_err(|error| Error::new(format!("Couldn't run curl to check for updates: {error}")))?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(Error::hint(
            format!("Could not reach the npm registry ({}).", why.trim()),
            "Check your internet connection and try again.",
        ));
    }
    serde_json::from_slice::<Value>(&output.stdout)
        .ok()
        .and_then(|data| data.get("version")?.as_str().map(str::to_owned))
        .ok_or_else(|| Error::new("Could not read the latest version from the registry."))
}

pub fn run(check: bool, manager: Option<&str>) -> Result<()> {
    let forced = manager
        .map(|name| {
            MANAGERS.iter().find(|(known, _)| *known == name).ok_or_else(|| {
                Error::hint(format!("Unknown package manager \"{name}\"."), "Use one of: npm, bun, pnpm, yarn.")
            })
        })
        .transpose()?;
    ui::info(&format!("Installed: v{VERSION}"));
    let latest = latest_version()?;
    if !is_newer(&latest, VERSION) {
        ui::success(&format!("You're on the latest version (v{latest})."));
        return Ok(());
    }
    ui::info(&format!("Update available: v{VERSION} → v{latest}"));
    if check {
        ui::info("Run \"tg update\" to install it.");
        return Ok(());
    }
    let detected = || {
        // macOS reports the symlink in the manager's bin directory, not its target.
        let path = std::env::current_exe().ok()?;
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let name = manager_of(&path.to_string_lossy())?;
        MANAGERS.iter().find(|(known, _)| *known == name)
    };
    let (name, install) = forced.or_else(detected).ok_or_else(|| {
        Error::hint(
            "Couldn't determine how toguru was installed (cargo, a source checkout or npx?).",
            format!("Update manually, e.g.: npm install -g {PACKAGE}@latest"),
        )
    })?;
    let target = format!("{PACKAGE}@latest");
    let args: Vec<&str> = install.iter().copied().chain([target.as_str()]).collect();
    if cfg!(windows) {
        // Windows locks a running program's file, and the keeper is one too.
        if keeper::running().is_some() {
            ui::info("Stop the keeper first: tg keeper stop");
        }
        ui::info(&format!("Windows can't replace tg while it runs. To update, run: {name} {}", args.join(" ")));
        return Ok(());
    }
    ui::info(&format!("Updating with {name}…"));
    process::attached_ok(process::command(name), name, &args)?;
    ui::success(&format!("Updated to v{latest}. Run \"tg --version\" to confirm."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(is_newer("0.1.10", "0.1.9") && is_newer("1.0.0", "0.9.9") && is_newer("0.1.2-0", "0.1.1"));
        assert!(!is_newer("0.1.1", "0.1.1") && !is_newer("0.1.0", "0.1.1") && !is_newer("0.1.1-rc.1", "0.1.1"));
    }

    #[test]
    fn the_install_path_tells_the_package_manager() {
        for (path, manager) in [
            ("/Users/x/.bun/install/global/node_modules/toguru-cli/bin/tg", Some("bun")),
            ("/usr/local/lib/node_modules/toguru-cli/bin/tg", Some("npm")),
            ("/Users/x/Library/pnpm/global/5/node_modules/toguru-cli/bin/tg", Some("pnpm")),
            ("/Users/x/.config/yarn/global/node_modules/toguru-cli/bin/tg", Some("yarn")),
            (r"C:\Users\x\AppData\Roaming\npm\node_modules\toguru-cli-win32-x64\tg.exe", Some("npm")),
            (r"C:\Users\x\AppData\Local\Yarn\Data\global\node_modules\toguru-cli-win32-x64\tg.exe", Some("yarn")),
            ("/Users/x/dev/toguru/target/release/tg", None),
            ("/Users/x/.cargo/bin/tg", None),
            ("/Users/x/.npm/_npx/abc/node_modules/toguru-cli/bin/tg", None),
        ] {
            assert_eq!(manager_of(path), manager, "{path}");
        }
    }
}
