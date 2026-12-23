//! Claude Code's login in the macOS Keychain, through `security`.
//!
//! Claude Code reads and writes its item with `security` too. Going through the
//! native API instead would re-own the item and make macOS ask for permission.

use std::io::Write;
use std::process::{Command, Output, Stdio};

use crate::error::{Error, Result};
use crate::util::{hex, unhex};

/// `security -i` reads one command per line, up to this many bytes.
const STDIN_LINE_LIMIT: usize = 4032;
/// `errSecItemNotFound`, as an exit code.
const NOT_FOUND: i32 = 44;

fn failed(action: &str, detail: &str) -> Error {
    let detail = detail.trim();
    let detail = if detail.is_empty() { "no reason given" } else { detail };
    Error::hint(
        format!("Couldn't {action} the macOS Keychain ({detail})."),
        "If it is locked (common over SSH), unlock it with: security unlock-keychain",
    )
}

fn security(action: &str, args: &[&str]) -> Result<Output> {
    Command::new("security")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| failed(action, &error.to_string()))
}

/// `security -w` prints values with non-ASCII bytes as bare hex.
fn decode(output: &str) -> String {
    if output.starts_with('{') {
        return output.to_owned();
    }
    unhex(output).and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_else(|| output.to_owned())
}

/// The stored value, or `None` when there is no such item. A Keychain that
/// can't be read is an error: taking it for "empty" would let the next write
/// drop everything else the item holds.
pub fn get(service: &str, account: &str) -> Result<Option<String>> {
    let output = security("read", &["find-generic-password", "-s", service, "-a", account, "-w"])?;
    if output.status.code() == Some(NOT_FOUND) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(failed("read", &String::from_utf8_lossy(&output.stderr)));
    }
    let value = decode(String::from_utf8_lossy(&output.stdout).trim());
    Ok((!value.is_empty()).then_some(value))
}

/// Create or update an item the way Claude Code does: hex-encoded, on stdin, so
/// the secret stays out of the process list. Values too long for that go
/// through the arguments, as Claude Code's own do.
pub fn set(service: &str, account: &str, value: &str) -> Result<()> {
    let hex = hex(value.as_bytes());
    let line = format!("add-generic-password -U -a \"{account}\" -s \"{service}\" -X \"{hex}\"\n");
    let output = if line.len() > STDIN_LINE_LIMIT {
        security("update", &["add-generic-password", "-U", "-a", account, "-s", service, "-X", &hex])?
    } else {
        let run = || {
            let mut child = Command::new("security")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(line.as_bytes())?;
            }
            child.wait_with_output()
        };
        run().map_err(|error: std::io::Error| failed("update", &error.to_string()))?
    };
    // `security -i` exits 0 even when the command inside it failed.
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !stderr.trim().is_empty() {
        return Err(failed("update", &stderr));
    }
    Ok(())
}

/// Delete an item; one that's already gone is fine.
pub fn delete(service: &str, account: &str) -> Result<()> {
    let output = security("update", &["delete-generic-password", "-s", service, "-a", account])?;
    if output.status.success() || output.status.code() == Some(NOT_FOUND) {
        return Ok(());
    }
    Err(failed("update", &String::from_utf8_lossy(&output.stderr)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_output_is_decoded_and_plain_json_is_left_alone() {
        let json = r#"{"mcpOAuth":{"café":{}}}"#;
        assert_eq!(decode(json), json);
        assert_eq!(decode(&hex(json.as_bytes())), json);
        assert_eq!(decode("not hex"), "not hex");
    }
}
