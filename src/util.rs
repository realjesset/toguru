//! Small pure helpers: time, encodings, names, paths.

use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::Result;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

/* --- time --- */

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// `2026-10-15T09:00:00.000Z`
pub fn iso(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(DAY), ms.rem_euclid(DAY));
    // Civil-from-days (Howard Hinnant), with years starting in March.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s, milli) = (rest / HOUR, rest / MINUTE % 60, rest / 1000 % 60, rest % 1000);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{milli:03}Z")
}

pub fn iso_now() -> String {
    iso(now_ms())
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Parse an ISO 8601 date or date-time to epoch ms; without an offset it is UTC.
pub fn parse_iso(text: &str) -> Option<i64> {
    fn num(text: &str, digits: usize) -> Option<i64> {
        (text.len() == digits && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok())?
    }
    fn hm(text: &str) -> Option<i64> {
        let (h, m) = (num(text.get(..2)?, 2)?, num(text.get(text.len() - 2..)?, 2)?);
        let separator_ok = matches!(text.get(2..text.len() - 2)?, "" | ":");
        (separator_ok && h < 24 && m < 60).then_some(h * HOUR + m * MINUTE)
    }

    let text = text.trim();
    let date = text.get(..10)?;
    if date.as_bytes()[4] != b'-' || date.as_bytes()[7] != b'-' {
        return None;
    }
    let (year, month, day) = (num(&date[..4], 4)?, num(&date[5..7], 2)?, num(&date[8..], 2)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let midnight = days_from_civil(year, month, day) * DAY;
    let rest = &text[10..];
    if rest.is_empty() {
        return Some(midnight);
    }
    let clock = rest.strip_prefix(['T', 't', ' '])?;
    let (clock, offset) = match clock.find(['Z', 'z', '+', '-']) {
        None => (clock, 0),
        Some(at) => {
            let offset = match clock[at..].split_at(1) {
                ("Z" | "z", "") => 0,
                ("+", zone) => hm(zone)?,
                ("-", zone) => -hm(zone)?,
                _ => return None,
            };
            (&clock[..at], offset)
        }
    };
    let mut ms = hm(clock.get(..5)?)?;
    if let Some(seconds) = clock[5..].strip_prefix(':') {
        let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, "0"));
        if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        ms += num(whole, 2)? * 1000;
        ms += format!("{fraction:0<3}")[..3].parse::<i64>().ok()?;
    } else if clock.len() > 5 {
        return None;
    }
    Some(midnight + ms - offset)
}

/* --- encodings --- */

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let digit = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
    bytes.as_chunks().0.iter().map(|&[high, low]| Some((digit(high)? << 4) | digit(low)?)).collect()
}

/// The first `chars` hex characters of the SHA-256 of `text`.
pub fn sha256_prefix(text: &str, chars: usize) -> String {
    let mut digest = hex(&Sha256::digest(text.as_bytes()));
    digest.truncate(chars);
    digest
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// Decode a JWT's claims without verifying it. For display and matching only,
/// never for a security decision.
pub fn decode_jwt(token: &str) -> Option<Value> {
    let claims: Value = serde_json::from_slice(&base64_decode(token.split('.').nth(1)?)?).ok()?;
    claims.is_object().then_some(claims)
}

/* --- JSON values --- */

/// JavaScript truthiness, for fields other tools leave empty in various ways.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

/// A non-empty string field.
pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|text| !text.is_empty())
}

/// A numeric field as epoch milliseconds.
pub fn millis(value: Option<&Value>) -> Option<i64> {
    value?.as_f64().map(|number| number as i64)
}

/* --- names & paths --- */

/// Check a profile name. Names default to the account's email, so `@` and `+` are fine.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Name cannot be empty.".into());
    }
    if !name.chars().all(is_name_char) {
        return Err("Use only letters, numbers and . _ + @ - (no spaces).".into());
    }
    if name.bytes().all(|b| b == b'.') {
        return Err("A name can't be only dots.".into());
    }
    Ok(())
}

pub fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._+@-".contains(c)
}

/// The order people expect in a list: punctuation, digits, letters, ignoring case.
pub fn name_order(a: &str, b: &str) -> Ordering {
    let rank = |c: char| ("_-.@+".find(c).unwrap_or(9), c.to_ascii_lowercase());
    a.chars().map(rank).cmp(b.chars().map(rank)).then_with(|| b.cmp(a))
}

/// Absolute path with `.` and `..` resolved lexically (symlinks are left alone).
pub fn resolve(path: &Path) -> PathBuf {
    let absolute =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Edit distance, for "did you mean".
pub fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.chars().count()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.chars().enumerate() {
            let substitute = diagonal + usize::from(ca != cb);
            diagonal = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[row.len() - 1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips_across_leap_days_and_offsets() {
        for (text, ms) in [
            ("1970-01-01T00:00:00.000Z", 0),
            ("2024-02-29T23:59:59.999Z", 1_709_251_199_999),
            ("2030-01-01T00:00:00.000Z", 1_893_456_000_000),
        ] {
            assert_eq!(iso(ms), text);
            assert_eq!(parse_iso(text), Some(ms));
        }
        assert_eq!(parse_iso("2030-01-01"), Some(1_893_456_000_000));
        assert_eq!(parse_iso("2030-01-01T05:30:00+05:30"), Some(1_893_456_000_000));
        assert_eq!(parse_iso("2029-12-31T16:00:00.123456-0800"), Some(1_893_456_000_123));
    }

    #[test]
    fn parse_iso_rejects_junk_without_panicking() {
        for text in
            ["", "soon", "2030-13-01", "2030-01-01Tnope", "2030-01-01T00:00:0é", "2030-01-01T00:00+", "日本語日本語"]
        {
            assert_eq!(parse_iso(text), None, "{text}");
        }
    }

    #[test]
    fn jwt_claims_decode_and_garbage_is_none() {
        let token = "e30.eyJlbWFpbCI6Im1lQHguY29tIn0.sig";
        assert_eq!(decode_jwt(token).unwrap()["email"], "me@x.com");
        for bad in ["", "a", "a.b.c", "e30.W10.sig", "e30.!!!.sig"] {
            assert!(decode_jwt(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn names() {
        assert!(check_name("you+work@example.com").is_ok());
        for bad in ["", "a b", "../x", "..", "a/b", "é"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_sort_like_people_expect() {
        let mut names = ["bob", "Alice", "a@x.com-2", "a@x.com", "alice", "1st"];
        names.sort_by(|a, b| name_order(a, b));
        assert_eq!(names, ["1st", "a@x.com", "a@x.com-2", "alice", "Alice", "bob"]);
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(unhex(&hex(b"caf\xc3\xa9")).unwrap(), b"caf\xc3\xa9");
        assert!(unhex("abc").is_none() && unhex("zz").is_none());
    }
}
