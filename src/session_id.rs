//! Random version 4 UUIDs for new Claude Code sessions.
//!
//! Claude Code's `--session-id` takes a UUID. Picking it in the driver lets
//! `driver/session_open` return the real Claude Code session id before the
//! first turn, so the daemon can persist it for later `--resume`.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};

/// Kernel random source (the driver targets Linux and macOS only).
const RANDOM_SOURCE: &str = "/dev/urandom";
/// Bytes in a UUID.
const UUID_BYTES: usize = 16;

/// Returns a new random UUID (version 4, RFC 9562 variant) in lowercase
/// hyphenated form.
pub fn new_v4() -> io::Result<String> {
    let mut bytes = [0_u8; UUID_BYTES];
    File::open(RANDOM_SOURCE)?.read_exact(&mut bytes)?;
    Ok(format_v4(bytes))
}

fn format_v4(mut bytes: [u8; UUID_BYTES]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Whether `text` is a UUID in the form Claude Code accepts.
#[must_use]
pub fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_version_and_variant_bits() {
        let id = format_v4([0xff; UUID_BYTES]);
        assert_eq!(id, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert!(is_uuid(&id));
    }

    #[test]
    fn new_ids_are_uuids_and_differ() {
        let a = new_v4().unwrap();
        let b = new_v4().unwrap();
        assert!(is_uuid(&a) && is_uuid(&b));
        assert_ne!(a, b);
    }

    /// A resume id from the daemon goes to Claude Code's argv, so anything
    /// that is not a plain UUID (for example a flag) is refused.
    #[test]
    fn rejects_non_uuids() {
        assert!(!is_uuid("--dangerously-skip-permissions"));
        assert!(!is_uuid("ffffffff-ffff-4fff-bfff-fffffffffffg"));
    }
}
