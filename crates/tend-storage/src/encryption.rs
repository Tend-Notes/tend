// SPDX-License-Identifier: MIT WITH Commons-Clause
//! Age-based encryption for garden files
//!
//! This module provides transparent encryption/decryption of markdown files
//! using the age encryption format. Files are encrypted with a passphrase
//! and can be recovered using the standard `age` CLI tool.
//!
//! # What gets encrypted
//!
//! Only user content files are encrypted:
//! - `pages/*.md` → `pages/*.md.age`
//! - `journals/*.md` → `journals/*.md.age`
//!
//! For encrypted gardens the search index and the link/tag (backlink) index are
//! kept in memory only — built on unlock, dropped on lock — so they are never
//! written to disk in plaintext. The `.git/` repository stores only the
//! encrypted `.age` blobs, and nothing under `.tend/` is pushed to a remote.
//!
//! The only at-rest exposure is filenames: page names remain visible as
//! `pages/<name>.md.age` / `journals/<name>.md.age` in the filesystem.
//!
//! # Recovery outside Tend
//!
//! Encrypted files use the standard age format and can be decrypted with:
//! ```bash
//! age -d -o decrypted.md encrypted.md.age
//! ```
//!
//! To decrypt an entire garden:
//! ```bash
//! cd /path/to/garden
//! for f in pages/*.age journals/*.age; do
//!   age -d -o "${f%.age}" "$f"
//! done
//! ```

use std::str::FromStr;

use age::secrecy::{ExposeSecret, SecretString};
use age::x25519;

// Re-exported because the public signatures below name these types: without
// this, a downstream crate cannot call `encrypt_to_recipient` without taking
// its own dependency on `age` and risking a version mismatch.
pub use age::x25519::{Identity, Recipient};
use thiserror::Error;
use tracing::debug;

/// Errors that can occur during encryption operations
#[derive(Debug, Error)]
pub enum EncryptionError {
    #[error("Encryption failed: {0}")]
    EncryptionFailed(String),

    #[error("Decryption failed: {0}")]
    DecryptionFailed(String),

    #[error("Wrong passphrase")]
    WrongPassphrase,

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Encrypt content using age with a passphrase.
///
/// The output is in the standard age format and can be decrypted
/// using the `age` CLI tool with the same passphrase.
pub fn encrypt(content: &str, passphrase: &str) -> Result<Vec<u8>, EncryptionError> {
    let recipient = age::scrypt::Recipient::new(SecretString::from(passphrase.to_string()));

    let encrypted = age::encrypt(&recipient, content.as_bytes())
        .map_err(|e| EncryptionError::EncryptionFailed(e.to_string()))?;

    debug!(
        "Encrypted {} bytes to {} bytes",
        content.len(),
        encrypted.len()
    );

    Ok(encrypted)
}

/// Decrypt content that was encrypted with age passphrase encryption.
///
/// Returns the decrypted content as a UTF-8 string.
pub fn decrypt(encrypted: &[u8], passphrase: &str) -> Result<String, EncryptionError> {
    let identity = age::scrypt::Identity::new(SecretString::from(passphrase.to_string()));

    let decrypted = age::decrypt(&identity, encrypted).map_err(|e| match e {
        age::DecryptError::DecryptionFailed => EncryptionError::WrongPassphrase,
        _ => EncryptionError::DecryptionFailed(e.to_string()),
    })?;

    let content = String::from_utf8(decrypted)
        .map_err(|e| EncryptionError::DecryptionFailed(format!("Invalid UTF-8: {}", e)))?;

    debug!("Decrypted {} bytes", content.len());

    Ok(content)
}

// ============================================================================
// A garden's keys
//
// Concept inventory:
//   Identity        a post-quantum secret key (age `mlkem768x25519`: ML-KEM-768
//                   combined with X25519). Note files are encrypted to its
//                   public half, the Recipient.
//   LegacyIdentity  the classic X25519 secret key gardens used before. It can
//                   only decrypt; nothing is ever encrypted to it again. It is
//                   kept so old copies of the notes (git history) stay readable.
//   Keys            what a garden's key file holds: an Identity, a
//                   LegacyIdentity, or both. A garden with no Identity has not
//                   been upgraded yet.
//   key file text   one secret key per line, the standard age identity-file
//                   format, so `age -d -i` reads it. Keys::parse and
//                   Keys::to_text convert between the text and Keys.
//   is_post_quantum looks at a ciphertext's header to say which kind of key it
//                   was encrypted to, without decrypting it.
// ============================================================================

pub use age::pq::{Identity as PqIdentity, Recipient as PqRecipient};
pub use age::x25519::Identity as LegacyIdentity;

/// The stanza tag age writes in the header of a file encrypted to a
/// post-quantum recipient.
const PQ_STANZA: &str = "mlkem768x25519";

/// Prefix of a post-quantum secret key, as age prints it.
const PQ_KEY_PREFIX: &str = "AGE-SECRET-KEY-PQ-1";

/// Prefix of a classic X25519 secret key, as age prints it.
const LEGACY_KEY_PREFIX: &str = "AGE-SECRET-KEY-1";

/// The secret keys of one garden: a post-quantum key, a legacy X25519 key, or
/// both. Never neither.
#[derive(Clone)]
pub struct Keys {
    identity: Option<PqIdentity>,
    legacy: Option<LegacyIdentity>,
}

impl Keys {
    /// Build from parts, checking the one invariant: at least one key.
    fn new(identity: Option<PqIdentity>, legacy: Option<LegacyIdentity>) -> Self {
        assert!(
            identity.is_some() || legacy.is_some(),
            "a garden's keys cannot be empty"
        );
        Keys { identity, legacy }
    }

    /// Fresh keys for a new garden: one post-quantum key, no legacy key.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// let keys = Keys::generate();
    /// assert!(!keys.needs_upgrade());
    /// assert!(keys.recipient().is_some());
    /// ```
    pub fn generate() -> Self {
        Keys::new(Some(PqIdentity::generate()), None)
    }

    /// Parse key file text: one secret key per line, blank lines and `#`
    /// comments ignored. At most one key of each kind, and at least one key.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// use age::secrecy::ExposeSecret;
    /// let text = Keys::generate().to_text();
    /// let keys = Keys::parse(text.expose_secret()).unwrap();
    /// assert_eq!(keys.to_text().expose_secret(), text.expose_secret());
    ///
    /// // Edge cases: no key at all, and a line that is not a key.
    /// assert!(Keys::parse("# just a comment\n\n").is_err());
    /// assert!(Keys::parse("hello").is_err());
    /// ```
    pub fn parse(text: &str) -> Result<Self, EncryptionError> {
        let bad = |why: &str| EncryptionError::DecryptionFailed(format!("Invalid identity key: {why}"));
        let (mut identity, mut legacy) = (None, None);
        // O(length of text); a key file is two short lines.
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // The post-quantum prefix is tested first: it is the more specific
            // of the two, and both begin "AGE-SECRET-KEY-".
            if line.starts_with(PQ_KEY_PREFIX) {
                let key = PqIdentity::from_str(line).map_err(bad)?;
                if identity.replace(key).is_some() {
                    return Err(bad("more than one post-quantum key"));
                }
            } else if line.starts_with(LEGACY_KEY_PREFIX) {
                let key = LegacyIdentity::from_str(line).map_err(bad)?;
                if legacy.replace(key).is_some() {
                    return Err(bad("more than one X25519 key"));
                }
            } else {
                return Err(bad("unrecognized line"));
            }
        }
        if identity.is_none() && legacy.is_none() {
            return Err(bad("no key found"));
        }
        Ok(Keys::new(identity, legacy))
    }

    /// The key file text: the post-quantum key first, then the legacy key,
    /// one per line. The inverse of [`Keys::parse`].
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// use age::secrecy::ExposeSecret;
    /// let text = Keys::generate().to_text();
    /// assert!(text.expose_secret().starts_with("AGE-SECRET-KEY-PQ-1"));
    /// assert_eq!(text.expose_secret().lines().count(), 1);
    /// ```
    pub fn to_text(&self) -> SecretString {
        let mut text = String::new();
        if let Some(identity) = &self.identity {
            text.push_str(identity.to_string().expose_secret());
            text.push('\n');
        }
        if let Some(legacy) = &self.legacy {
            text.push_str(legacy.to_string().expose_secret());
            text.push('\n');
        }
        SecretString::from(text)
    }

    /// The recipient note files are encrypted to, or `None` for a garden that
    /// has only a legacy key and so must be upgraded before it is written to.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// let recipient = Keys::generate().recipient().unwrap();
    /// assert!(recipient.to_string().starts_with("age1pq1"));
    /// ```
    pub fn recipient(&self) -> Option<PqRecipient> {
        self.identity.as_ref().map(PqIdentity::to_public)
    }

    /// True when the garden has no post-quantum key yet.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// assert!(!Keys::generate().needs_upgrade());
    /// ```
    pub fn needs_upgrade(&self) -> bool {
        self.identity.is_none()
    }

    /// These keys with a post-quantum key added, keeping the legacy key so old
    /// files stay readable. Keys that already have one come back unchanged, so
    /// an interrupted upgrade can be re-run without minting a second key.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// use age::secrecy::ExposeSecret;
    /// let keys = Keys::generate();
    /// let again = keys.upgraded();
    /// assert_eq!(again.to_text().expose_secret(), keys.to_text().expose_secret());
    /// ```
    pub fn upgraded(&self) -> Self {
        match &self.identity {
            Some(_) => self.clone(),
            None => Keys::new(Some(PqIdentity::generate()), self.legacy.clone()),
        }
    }

    /// Every key that can decrypt, newest first.
    fn identities(&self) -> impl Iterator<Item = &dyn age::Identity> {
        let identity = self.identity.iter().map(|k| k as &dyn age::Identity);
        let legacy = self.legacy.iter().map(|k| k as &dyn age::Identity);
        identity.chain(legacy)
    }

    /// Decrypt `encrypted` with whichever of these keys it was encrypted to.
    ///
    /// ```
    /// use tend_storage::encryption::Keys;
    /// let keys = Keys::generate();
    /// let sealed = age::encrypt(&keys.recipient().unwrap(), b"hello").unwrap();
    /// assert_eq!(keys.decrypt(&sealed).unwrap(), "hello");
    ///
    /// // Edge case: someone else's file does not open.
    /// assert!(Keys::generate().decrypt(&sealed).is_err());
    /// ```
    pub fn decrypt(&self, encrypted: &[u8]) -> Result<String, EncryptionError> {
        use std::io::Read;
        let failed = |e: age::DecryptError| EncryptionError::DecryptionFailed(e.to_string());
        let mut plain = vec![];
        age::Decryptor::new_buffered(encrypted)
            .map_err(failed)?
            .decrypt(self.identities())
            .map_err(failed)?
            .read_to_end(&mut plain)?;
        String::from_utf8(plain)
            .map_err(|e| EncryptionError::DecryptionFailed(format!("Invalid UTF-8: {}", e)))
    }
}

/// True when `data` is an age file encrypted to a post-quantum recipient.
/// Reads only the header; nothing is decrypted, so no key is needed.
///
/// ```
/// use tend_storage::encryption::{is_post_quantum, Keys};
/// let keys = Keys::generate();
/// let sealed = age::encrypt(&keys.recipient().unwrap(), b"hello").unwrap();
/// assert!(is_post_quantum(&sealed));
///
/// // Edge cases: not an age file, and nothing at all.
/// assert!(!is_post_quantum(b"- plain markdown"));
/// assert!(!is_post_quantum(b""));
/// ```
pub fn is_post_quantum(data: &[u8]) -> bool {
    age::Decryptor::new_buffered(data)
        .ok()
        .and_then(|d| d.has_recipient_stanza_tag(PQ_STANZA))
        .unwrap_or(false)
}

// ============================================================================
// Per-garden X25519 identity (SEC-25 Part B)
//
// Passphrase-scrypt encryption re-runs the scrypt KDF (~1-2s) on *every* file,
// because age generates a fresh salt per file. To make unlock and reads fast we
// give each garden a random X25519 identity, wrap its secret key *once* behind
// the passphrase (scrypt runs a single time), and encrypt note files to that
// identity — X25519 has no per-file KDF. The wrapped identity is standard age
// ciphertext, and the note files are standard age X25519 files, so both remain
// decryptable with the `age` CLI.
// ============================================================================

/// Generate a fresh, random per-garden X25519 identity.
pub fn generate_identity() -> x25519::Identity {
    x25519::Identity::generate()
}

/// Encrypt `content` to an X25519 recipient. No per-file KDF — fast.
pub fn encrypt_to_recipient(
    content: &str,
    recipient: &x25519::Recipient,
) -> Result<Vec<u8>, EncryptionError> {
    age::encrypt(recipient, content.as_bytes())
        .map_err(|e| EncryptionError::EncryptionFailed(e.to_string()))
}

/// Decrypt `encrypted` with an X25519 identity. No per-file KDF — fast.
///
/// Returns an error (rather than panicking) when the ciphertext is not for this
/// identity — e.g. a legacy passphrase-scrypt file — so callers can fall back.
pub fn decrypt_with_identity(
    encrypted: &[u8],
    identity: &x25519::Identity,
) -> Result<String, EncryptionError> {
    let decrypted = age::decrypt(identity, encrypted)
        .map_err(|e| EncryptionError::DecryptionFailed(e.to_string()))?;
    String::from_utf8(decrypted)
        .map_err(|e| EncryptionError::DecryptionFailed(format!("Invalid UTF-8: {}", e)))
}

/// Wrap an identity's secret key behind the passphrase (scrypt runs once here)
/// for on-disk storage. Output is standard age-scrypt ciphertext.
pub fn wrap_identity(
    identity: &x25519::Identity,
    passphrase: &str,
) -> Result<Vec<u8>, EncryptionError> {
    encrypt(identity.to_string().expose_secret(), passphrase)
}

/// Unwrap a stored identity with the passphrase (scrypt runs once here). A wrong
/// passphrase yields [`EncryptionError::WrongPassphrase`].
pub fn unwrap_identity(
    wrapped: &[u8],
    passphrase: &str,
) -> Result<x25519::Identity, EncryptionError> {
    let secret = decrypt(wrapped, passphrase)?;
    x25519::Identity::from_str(secret.trim())
        .map_err(|e| EncryptionError::DecryptionFailed(format!("Invalid identity key: {}", e)))
}

/// Check if data looks like an age-encrypted file.
///
/// Age files start with the ASCII armor header "age-encryption.org/v1"
/// or the binary header.
pub fn is_age_encrypted(data: &[u8]) -> bool {
    // ASCII armor header
    if data.starts_with(b"age-encryption.org/v1") {
        return true;
    }
    // Binary header (age magic bytes)
    if data.starts_with(b"age-encryption.org") {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt_roundtrip() {
        let content = "Hello, world!\nThis is a test.\n- Bullet point";
        let passphrase = "test-passphrase-123";

        let encrypted = encrypt(content, passphrase).unwrap();
        assert!(is_age_encrypted(&encrypted));

        let decrypted = decrypt(&encrypted, passphrase).unwrap();
        assert_eq!(decrypted, content);
    }

    #[test]
    fn test_wrong_passphrase() {
        let content = "Secret content";
        let correct_passphrase = "correct";
        let wrong_passphrase = "wrong";

        let encrypted = encrypt(content, correct_passphrase).unwrap();

        let result = decrypt(&encrypted, wrong_passphrase);
        assert!(matches!(result, Err(EncryptionError::WrongPassphrase)));
    }

    #[test]
    fn test_identity_encrypt_decrypt_roundtrip() {
        let identity = generate_identity();
        let recipient = identity.to_public();
        let content = "Fast path content\n- no per-file scrypt";

        let encrypted = encrypt_to_recipient(content, &recipient).unwrap();
        assert!(is_age_encrypted(&encrypted));
        assert_eq!(decrypt_with_identity(&encrypted, &identity).unwrap(), content);
    }

    #[test]
    fn test_wrap_unwrap_identity_roundtrip() {
        let identity = generate_identity();
        let passphrase = "garden-passphrase";

        let wrapped = wrap_identity(&identity, passphrase).unwrap();
        assert!(is_age_encrypted(&wrapped));
        let unwrapped = unwrap_identity(&wrapped, passphrase).unwrap();

        // Same identity: content encrypted to the original recipient decrypts
        // with the unwrapped identity.
        let ct = encrypt_to_recipient("hi", &identity.to_public()).unwrap();
        assert_eq!(decrypt_with_identity(&ct, &unwrapped).unwrap(), "hi");
    }

    #[test]
    fn test_unwrap_identity_wrong_passphrase() {
        let identity = generate_identity();
        let wrapped = wrap_identity(&identity, "right").unwrap();
        assert!(matches!(
            unwrap_identity(&wrapped, "wrong"),
            Err(EncryptionError::WrongPassphrase)
        ));
    }

    /// A classic X25519 key, as gardens had before the upgrade.
    #[allow(deprecated)]
    fn legacy_key() -> LegacyIdentity {
        LegacyIdentity::generate()
    }

    /// Keys holding only a legacy key: an un-upgraded garden.
    fn legacy_keys() -> Keys {
        Keys::parse(legacy_key().to_string().expose_secret()).unwrap()
    }

    #[test]
    fn test_keys_parse_table() {
        let pq = Keys::generate().to_text().expose_secret().trim().to_string();
        let old = legacy_key().to_string().expose_secret().to_string();
        // (key file text, Some((needs_upgrade, lines written back)) or None for an error)
        let cases: Vec<(String, Option<(bool, usize)>)> = vec![
            // normal
            (pq.clone(), Some((false, 1))),
            (old.clone(), Some((true, 1))),
            (format!("{pq}\n{old}\n"), Some((false, 2))),
            // boundary: order, padding, comments and blank lines do not matter
            (format!("{old}\n{pq}"), Some((false, 2))),
            (format!("# created by tend\n\n  {pq}  \n"), Some((false, 1))),
            // degenerate
            (String::new(), None),
            ("\n\n# nothing\n".into(), None),
            ("not a key".into(), None),
            (format!("{pq}\n{pq}"), None),
            (format!("{old}\n{old}"), None),
            (pq.to_lowercase(), None),
            (format!("{}x", &pq[..pq.len() - 1]), None),
        ];
        for (text, expected) in cases {
            let got = Keys::parse(&text)
                .ok()
                .map(|k| (k.needs_upgrade(), k.to_text().expose_secret().lines().count()));
            assert_eq!(got, expected, "for key file text {text:?}");
        }
    }

    #[test]
    fn test_keys_text_puts_post_quantum_key_first() {
        let old = legacy_key().to_string().expose_secret().to_string();
        let pq = Keys::generate().to_text().expose_secret().trim().to_string();
        let keys = Keys::parse(&format!("{old}\n{pq}")).unwrap();
        assert_eq!(keys.to_text().expose_secret(), &format!("{pq}\n{old}\n"));
    }

    #[test]
    fn test_upgraded_adds_a_key_and_keeps_the_legacy_one() {
        let before = legacy_keys();
        assert!(before.needs_upgrade());
        assert!(before.recipient().is_none());

        let after = before.upgraded();
        assert!(!after.needs_upgrade());
        let text = after.to_text();
        let lines: Vec<&str> = text.expose_secret().lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with(PQ_KEY_PREFIX));
        assert_eq!(lines[1], before.to_text().expose_secret().trim());

        // Re-running an upgrade must not mint a second key.
        assert_eq!(
            after.upgraded().to_text().expose_secret(),
            after.to_text().expose_secret()
        );
    }

    #[test]
    #[allow(deprecated)]
    fn test_keys_decrypt_table() {
        let old = legacy_keys();
        let both = old.upgraded();
        let x25519_file = age::encrypt(&old.legacy.as_ref().unwrap().to_public(), b"old").unwrap();
        let pq_file = age::encrypt(&both.recipient().unwrap(), b"new").unwrap();
        let stranger = Keys::generate();

        // (keys, ciphertext, expected plaintext or None for failure)
        let cases: Vec<(&Keys, &[u8], Option<&str>)> = vec![
            (&old, &x25519_file, Some("old")),
            (&both, &x25519_file, Some("old")),
            (&both, &pq_file, Some("new")),
            (&old, &pq_file, None),
            (&stranger, &x25519_file, None),
            (&stranger, &pq_file, None),
            (&both, b"", None),
            (&both, b"- plain markdown", None),
        ];
        for (i, (keys, file, expected)) in cases.into_iter().enumerate() {
            assert_eq!(keys.decrypt(file).ok().as_deref(), expected, "case {i}");
        }
    }

    #[test]
    #[allow(deprecated)]
    fn test_is_post_quantum_table() {
        let old = legacy_key();
        let keys = Keys::generate();
        let cases: Vec<(Vec<u8>, bool)> = vec![
            (age::encrypt(&keys.recipient().unwrap(), b"x").unwrap(), true),
            (age::encrypt(&keys.recipient().unwrap(), b"").unwrap(), true),
            (age::encrypt(&old.to_public(), b"x").unwrap(), false),
            (encrypt("x", "passphrase").unwrap(), false),
            (b"age-encryption.org/v1\n".to_vec(), false),
            (b"- plain markdown".to_vec(), false),
            (vec![], false),
        ];
        for (i, (file, expected)) in cases.into_iter().enumerate() {
            assert_eq!(is_post_quantum(&file), expected, "case {i}");
        }
    }

    #[test]
    fn test_empty_content() {
        let content = "";
        let passphrase = "test";

        let encrypted = encrypt(content, passphrase).unwrap();
        let decrypted = decrypt(&encrypted, passphrase).unwrap();
        assert_eq!(decrypted, content);
    }

    #[test]
    fn test_unicode_content() {
        let content = "日本語テスト 🌱 émojis and ünïcödé";
        let passphrase = "パスワード";

        let encrypted = encrypt(content, passphrase).unwrap();
        let decrypted = decrypt(&encrypted, passphrase).unwrap();
        assert_eq!(decrypted, content);
    }

    #[test]
    fn test_is_age_encrypted() {
        assert!(!is_age_encrypted(b"- Regular markdown content"));
        assert!(!is_age_encrypted(b""));
        assert!(is_age_encrypted(b"age-encryption.org/v1\n"));
    }
}
