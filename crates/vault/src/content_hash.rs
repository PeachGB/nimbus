//! Content hashes (SHA-256, lowercase hex) carried by [`crate::object::Metadata`].
//!
//! A content hash lets [`crate::object::Object::compare`] decide that two files are the same
//! even when their modification times differ, and detect a change that kept the size and
//! modification time. Origins compute it while payload bytes stream through `send`, persist it
//! where cheap (the fs sidecar cache, S3 user metadata, HTTP JSON/headers), and expose it from
//! `get`/`list`.
//!
//! The canonical spelling is 64 lowercase hexadecimal characters. Incoming values (HTTP headers,
//! S3 metadata, ETags) are accepted in either case and normalized to lowercase; anything that
//! isn't exactly 64 hexadecimal characters is rejected rather than trusted.

use sha2::{Digest, Sha256};

/// `Metadata::content_hash` scheme: SHA-256 over the object's plaintext payload.
pub const ALGORITHM: &str = "sha256";
/// Number of hexadecimal characters in a SHA-256 content hash.
pub const HEX_LEN: usize = 64;
/// SHA-256 of the empty byte string, in canonical lowercase hex.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Normalizes a SHA-256 content hash to lowercase hex, or returns `None` when `value` is not
/// exactly 64 hexadecimal characters.
///
/// # Examples
///
/// ```
/// use nimbus_vault::content_hash::{EMPTY_SHA256, normalize};
///
/// assert_eq!(normalize(EMPTY_SHA256), Some(EMPTY_SHA256.to_string()));
/// assert_eq!(
///     normalize(&EMPTY_SHA256.to_ascii_uppercase()),
///     Some(EMPTY_SHA256.to_string())
/// );
/// // An MD5 ETag or an opaque value is not a SHA-256 content hash.
/// assert_eq!(normalize("5d41402abc4b2a76b9719d911017c592"), None);
/// assert_eq!(normalize("not-a-hash"), None);
/// ```
pub fn normalize(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() == HEX_LEN && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(value.to_ascii_lowercase())
    } else {
        None
    }
}

/// Whether `value` is a canonical SHA-256 content hash (64 lowercase hex characters).
///
/// Use [`normalize`] when accepting input that may use uppercase hex.
pub fn is_canonical(value: &str) -> bool {
    value.len() == HEX_LEN
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// SHA-256 of `bytes`, in canonical lowercase hex.
///
/// # Examples
///
/// ```
/// use nimbus_vault::content_hash::{EMPTY_SHA256, sha256_hex};
///
/// assert_eq!(sha256_hex(b""), EMPTY_SHA256);
/// ```
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = ContentHasher::new();
    hasher.update(bytes);
    hasher.finish()
}

/// Streaming SHA-256 hasher that produces the canonical lowercase hex form. Use this when bytes
/// arrive in chunks (a `send` payload) so the whole object never has to be buffered.
#[derive(Clone, Default)]
pub struct ContentHasher {
    inner: Sha256,
}

impl ContentHasher {
    /// Starts a new SHA-256 hasher.
    pub fn new() -> Self {
        ContentHasher {
            inner: Sha256::new(),
        }
    }

    /// Adds `bytes` to the digest.
    pub fn update(&mut self, bytes: &[u8]) {
        self.inner.update(bytes);
    }

    /// Finishes the digest and returns the 64-character lowercase hex string.
    pub fn finish(self) -> String {
        hex(&self.inner.finalize())
    }
}

/// Encodes digest bytes as lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
#[path = "tests/content_hash.rs"]
mod tests;
