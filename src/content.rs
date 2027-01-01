//! The content of the user message: the prompt, and the images sent with it.
//!
//! The images go in the message itself, so Claude Code needs no tool, and
//! asks no permission, to see them.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::claude_cmd::Mode;
use crate::tools;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The content of a turn in `mode`.
pub(crate) fn of_turn(prompt: &str, mode: Mode, images: &[PathBuf]) -> io::Result<Value> {
    match mode {
        Mode::Plan => of(&format!("{prompt}{}", tools::PLAN_NOTE), images),
        Mode::Build => of(prompt, images),
    }
}

/// Plain text without images, else an optional text part and one part per image.
fn of(prompt: &str, images: &[PathBuf]) -> io::Result<Value> {
    if images.is_empty() {
        return Ok(json!(prompt));
    }
    let mut parts = Vec::with_capacity(images.len() + usize::from(!prompt.is_empty()));
    if !prompt.is_empty() {
        parts.push(json!({ "type": "text", "text": prompt }));
    }
    for path in images {
        let bytes = fs::read(path)?;
        let media_type = media_type(&bytes).ok_or_else(|| {
            let message = format!("{} is not an image", path.display());
            io::Error::new(io::ErrorKind::InvalidData, message)
        })?;
        parts.push(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": base64(&bytes) },
        }));
    }
    Ok(Value::Array(parts))
}

fn media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// Standard base64 with padding (RFC 4648 §4).
fn base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let group = (at(0) << 16) | (at(1) << 8) | at(2);
        // A chunk of `n` bytes fills `n + 1` characters.
        for i in 0..4 {
            if i <= chunk.len() {
                let index = (group >> (18 - 6 * i)) & 0x3f;
                let index = usize::try_from(index).unwrap_or(0);
                text.push(char::from(ALPHABET[index]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in cases {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn images_follow_the_prompt_and_other_files_are_refused() {
        assert_eq!(of("hi", &[]).unwrap(), json!("hi"));
        let path = std::env::temp_dir().join(format!("content-test-{}", std::process::id()));
        fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let sent = of("hi", std::slice::from_ref(&path)).unwrap();
        assert_eq!(sent[0]["text"], "hi");
        assert_eq!(sent[1]["source"]["media_type"], "image/png");
        assert_eq!(sent[1]["source"]["data"], "iVBORw0KGgo=");
        fs::write(&path, "secret").unwrap();
        assert!(of("hi", std::slice::from_ref(&path)).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn empty_prompt_with_images_omits_text_part() {
        let path = std::env::temp_dir().join(format!("content-empty-test-{}", std::process::id()));
        fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let sent = of("", std::slice::from_ref(&path)).unwrap();
        let parts = sent.as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "image");
        assert_eq!(parts[0]["source"]["media_type"], "image/png");
        fs::remove_file(path).unwrap();
    }
}
