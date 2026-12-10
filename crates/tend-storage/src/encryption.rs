// SPDX-License-Identifier: MIT WITH Commons-Clause
//! Age-based encryption for garden files
//!
//! This module provides transparent encryption/decryption of markdown files
//! using the age encryption format. Each garden has a post-quantum key
//! (age's `mlkem768x25519`: ML-KEM-768 combined with X25519); note files are
//! encrypted to it, and the key itself is stored wrapped by the garden's
//! passphrase. Everything can be recovered with the standard `age` CLI tool.
//!
//! Gardens created before age 0.13 were encrypted to a classic X25519 key,
//! which a future quantum computer could break. Such a garden is upgraded when
//! it is next unlocked: it gains a post-quantum key, its files are rewritten,
//! and the old key is kept — for decrypting only — so earlier copies of the
//! notes (git history, backups) stay readable. See [`Keys`].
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
//! Encrypted files use the standard age format. The passphrase opens the key
//! file, and the key file opens the notes (needs `age` 1.3 or later, the first
//! with post-quantum keys):
//! ```bash
//! cd /path/to/garden
//! age -d -o keys.txt .tend/identity.age      # asks for the passphrase
//! age -d -i keys.txt -o decrypted.md pages/encrypted.md.age
//! ```
//!
//! To decrypt an entire garden:
//! ```bash
//! find . -name '*.md.age' -not -path './.git/*' | while read -r f; do
//!   age -d -i keys.txt -o "${f%.age}" "$f"
//! done
//! rm keys.txt                                 # it is the garden's secret key
//! ```
//!
//! `keys.txt` holds one key per line. A garden upgraded from an X25519 key has
//! that old key on the second line, so the same command also decrypts copies
//! of its notes made before the upgrade.

use std::str::FromStr;

use age::pq::Identity as PqIdentity;
use age::secrecy::{ExposeSecret, SecretString};
use age::x25519::Identity as LegacyIdentity;

// Re-exported because the public signatures below name this type: without
// this, a downstream crate cannot call `encrypt_to_recipient` without taking
// its own dependency on `age` and risking a version mismatch.
pub use age::pq::Recipient;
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

    /// The file asks for more scrypt work than Tend accepts
    /// ([`SCRYPT_MAX_COST`]). Not a wrong passphrase: nothing was tried.
    #[error("File needs scrypt cost 2^{required}, above the accepted 2^{SCRYPT_MAX_COST}")]
    ExcessiveCost { required: u8 },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

// ============================================================================
// Passphrase (scrypt) cost
//
// Left to itself, age picks scrypt's cost by timing the machine: about one
// second of work when encrypting, and when decrypting it refuses anything over
// 16x what the machine seems able to do *at that moment*. So whether the right
// passphrase opens a garden depended on how busy the machine was - a loaded
// server or CI runner refused it, and Tend reported "Invalid passphrase".
//
// Tend fixes both numbers instead. Scrypt runs once per unlock (the key file),
// so one second of work is affordable everywhere.

/// The cost every passphrase file is written at: 2^18, age's own "about one
/// second on a modern machine", and what the browser build always used.
pub const SCRYPT_COST: u8 = 18;

/// The highest cost accepted when opening a file. Fixed, so the answer does not
/// depend on load; bounded, so a planted file can't demand unbounded work. 2^22
/// is what the browser build already accepted.
pub const SCRYPT_MAX_COST: u8 = 22;

/// Encrypt content using age with a passphrase, at [`SCRYPT_COST`].
///
/// The output is in the standard age format and can be decrypted
/// using the `age` CLI tool with the same passphrase.
///
/// ```
/// use tend_storage::encryption::{encrypt, scrypt_cost, SCRYPT_COST};
/// assert_eq!(scrypt_cost(&encrypt("x", "pw").unwrap()), Some(SCRYPT_COST));
/// ```
pub fn encrypt(content: &str, passphrase: &str) -> Result<Vec<u8>, EncryptionError> {
    encrypt_with_cost(content, passphrase, SCRYPT_COST)
}

/// [`encrypt`] at an explicit scrypt cost `log_n` (work 2^log_n). For tests,
/// which use a tiny cost to stay fast; production code calls [`encrypt`].
///
/// ```
/// use tend_storage::encryption::{decrypt, encrypt_with_cost, scrypt_cost};
/// let cheap = encrypt_with_cost("x", "pw", 10).unwrap();
/// assert_eq!(scrypt_cost(&cheap), Some(10));
/// assert_eq!(decrypt(&cheap, "pw").unwrap(), "x");
/// ```
pub fn encrypt_with_cost(content: &str, passphrase: &str, log_n: u8) -> Result<Vec<u8>, EncryptionError> {
    assert!((1..64).contains(&log_n), "scrypt cost must be in 1..64");
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(passphrase.to_string()));
    recipient.set_work_factor(log_n);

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
/// Returns the decrypted content as a UTF-8 string. Accepts any cost up to
/// [`SCRYPT_MAX_COST`], however busy the machine; a higher cost is
/// [`EncryptionError::ExcessiveCost`], never a wrong passphrase.
///
/// ```
/// use tend_storage::encryption::{decrypt, encrypt_with_cost, EncryptionError};
/// let sealed = encrypt_with_cost("x", "pw", 10).unwrap();
/// assert_eq!(decrypt(&sealed, "pw").unwrap(), "x");
/// // Edge case: the wrong passphrase is reported as exactly that.
/// assert!(matches!(decrypt(&sealed, "no"), Err(EncryptionError::WrongPassphrase)));
/// ```
pub fn decrypt(encrypted: &[u8], passphrase: &str) -> Result<String, EncryptionError> {
    let mut identity = age::scrypt::Identity::new(SecretString::from(passphrase.to_string()));
    identity.set_max_work_factor(SCRYPT_MAX_COST);

    let decrypted = age::decrypt(&identity, encrypted).map_err(|e| match e {
        age::DecryptError::DecryptionFailed => EncryptionError::WrongPassphrase,
        age::DecryptError::ExcessiveWork { required, .. } => EncryptionError::ExcessiveCost { required },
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
    pub fn recipient(&self) -> Option<Recipient> {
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
// Encrypting to a garden's keys (SEC-25 Part B, post-quantum since age 0.13)
//
// Passphrase-scrypt encryption re-runs the scrypt KDF (~1-2s) on *every* file,
// because age generates a fresh salt per file. To make unlock and reads fast
// each garden has its own random key, wrapped *once* behind the passphrase
// (scrypt runs a single time), and note files are encrypted to that key's
// recipient — no per-file KDF. The wrapped key file is standard age ciphertext
// and the note files are standard age `mlkem768x25519` files, so both remain
// decryptable with the `age` CLI (1.3 or later).
// ============================================================================

/// Encrypt `content` to a garden's post-quantum recipient. No per-file KDF.
///
/// ```
/// use tend_storage::encryption::{encrypt_to_recipient, is_post_quantum, Keys};
/// let keys = Keys::generate();
/// let sealed = encrypt_to_recipient("hello", &keys.recipient().unwrap()).unwrap();
/// assert!(is_post_quantum(&sealed));
/// assert_eq!(keys.decrypt(&sealed).unwrap(), "hello");
///
/// // Edge case: empty content is still a valid file.
/// let empty = encrypt_to_recipient("", &keys.recipient().unwrap()).unwrap();
/// assert_eq!(keys.decrypt(&empty).unwrap(), "");
/// ```
pub fn encrypt_to_recipient(
    content: &str,
    recipient: &Recipient,
) -> Result<Vec<u8>, EncryptionError> {
    age::encrypt(recipient, content.as_bytes())
        .map_err(|e| EncryptionError::EncryptionFailed(e.to_string()))
}

/// Wrap a garden's keys behind the passphrase (scrypt runs once here) for
/// on-disk storage. Output is standard age-scrypt ciphertext of the key file
/// text, so `age -d` with the passphrase yields a file `age -d -i` accepts.
///
/// ```
/// use tend_storage::encryption::{unwrap_identity, wrap_identity, Keys};
/// use age::secrecy::ExposeSecret;
/// let keys = Keys::generate();
/// let wrapped = wrap_identity(&keys, "passphrase").unwrap();
/// let back = unwrap_identity(&wrapped, "passphrase").unwrap();
/// assert_eq!(back.to_text().expose_secret(), keys.to_text().expose_secret());
/// ```
pub fn wrap_identity(keys: &Keys, passphrase: &str) -> Result<Vec<u8>, EncryptionError> {
    encrypt(keys.to_text().expose_secret(), passphrase)
}

/// Unwrap stored keys with the passphrase (scrypt runs once here). A wrong
/// passphrase yields [`EncryptionError::WrongPassphrase`].
///
/// ```
/// use tend_storage::encryption::{unwrap_identity, wrap_identity, EncryptionError, Keys};
/// let wrapped = wrap_identity(&Keys::generate(), "right").unwrap();
/// assert!(matches!(
///     unwrap_identity(&wrapped, "wrong"),
///     Err(EncryptionError::WrongPassphrase)
/// ));
/// ```
pub fn unwrap_identity(wrapped: &[u8], passphrase: &str) -> Result<Keys, EncryptionError> {
    Keys::parse(&decrypt(wrapped, passphrase)?)
}

/// Re-encrypt one file to the garden's post-quantum recipient.
///
/// Returns `Ok(None)` when the file is already post-quantum (nothing to do, and
/// nothing is decrypted to find that out), `Ok(Some(bytes))` with the new
/// ciphertext otherwise, and an error when no key opens the file. `passphrase`
/// additionally opens files from before gardens had keys at all, which were
/// encrypted straight to the passphrase.
///
/// The one step of an upgrade that the server and the browser share.
///
/// ```
/// use tend_storage::encryption::{encrypt_to_recipient, reencrypt, Keys};
/// let keys = Keys::generate();
/// let sealed = encrypt_to_recipient("hello", &keys.recipient().unwrap()).unwrap();
/// assert!(reencrypt(&sealed, &keys, None).unwrap().is_none());
///
/// // Edge case: a file no key opens is an error, not a silent skip.
/// assert!(reencrypt(b"not an age file", &keys, None).is_err());
/// ```
pub fn reencrypt(
    encrypted: &[u8],
    keys: &Keys,
    passphrase: Option<&str>,
) -> Result<Option<Vec<u8>>, EncryptionError> {
    if is_post_quantum(encrypted) {
        return Ok(None);
    }
    let recipient = keys.recipient().ok_or_else(|| {
        EncryptionError::EncryptionFailed("garden has no post-quantum key yet".into())
    })?;
    let content = match (keys.decrypt(encrypted), passphrase) {
        (Ok(content), _) => content,
        (Err(_), Some(passphrase)) => decrypt(encrypted, passphrase)?,
        (Err(e), None) => return Err(e),
    };
    let sealed = encrypt_to_recipient(&content, &recipient)?;
    assert!(is_post_quantum(&sealed), "re-encryption must produce a post-quantum file");
    Ok(Some(sealed))
}

/// The scrypt cost (`log_n`) a passphrase-encrypted age file was written at,
/// read from its header line `-> scrypt <salt> <log_n>`; `None` for anything
/// else (a key-encrypted file, garbage). Reads only the header, decrypts
/// nothing: O(header length).
///
/// ```
/// use tend_storage::encryption::{encrypt_with_cost, scrypt_cost};
/// assert_eq!(scrypt_cost(&encrypt_with_cost("x", "pw", 12).unwrap()), Some(12));
/// // Edge case: not a passphrase file at all.
/// assert_eq!(scrypt_cost(b"not an age file"), None);
/// ```
pub fn scrypt_cost(encrypted: &[u8]) -> Option<u8> {
    if !is_age_encrypted(encrypted) {
        return None;
    }
    // The header is ASCII and ends at the "---" MAC line; the binary payload
    // follows, so only look at lines before it.
    encrypted
        .split(|&b| b == b'\n')
        .take_while(|line| !line.starts_with(b"---"))
        .filter_map(|line| std::str::from_utf8(line).ok())
        .find_map(|line| match line.split(' ').collect::<Vec<_>>().as_slice() {
            ["->", "scrypt", _salt, log_n] => log_n.parse().ok(),
            _ => None,
        })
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

    /// Tests encrypt at a tiny cost: fast, and far below any ceiling. This
    /// shadows the glob-imported production `encrypt` (cost 2^18).
    fn encrypt(content: &str, passphrase: &str) -> Result<Vec<u8>, EncryptionError> {
        encrypt_with_cost(content, passphrase, 10)
    }

    /// A cheap passphrase file whose header claims cost `log_n`. Only for costs
    /// above the ceiling: age refuses those before running scrypt, so no 2^23
    /// work (or its 8 GiB of memory) is ever spent.
    fn claiming_cost(log_n: u8) -> Vec<u8> {
        let file = encrypt_with_cost("x", "pw", 10).unwrap();
        let header_end = file.windows(4).position(|w| w == b"\n---").unwrap();
        let header = std::str::from_utf8(&file[..header_end]).unwrap();
        assert!(header.contains(" 10\n") || header.ends_with(" 10"));
        let mut out = header.replacen(" 10", &format!(" {log_n}"), 1).into_bytes();
        out.extend_from_slice(&file[header_end..]);
        out
    }

    #[test]
    fn test_decrypt_by_cost_table() {
        // (file, passphrase tried, expected)
        type Want = Result<&'static str, &'static str>;
        let cases: Vec<(Vec<u8>, &str, Want)> = vec![
            // normal
            (encrypt_with_cost("x", "pw", 10).unwrap(), "pw", Ok("x")),
            (encrypt_with_cost("x", "pw", 12).unwrap(), "pw", Ok("x")),
            // boundary: above the ceiling is refused as excessive cost, never
            // as a wrong passphrase, whichever passphrase is tried
            (claiming_cost(SCRYPT_MAX_COST + 1), "pw", Err("cost")),
            (claiming_cost(SCRYPT_MAX_COST + 1), "wrong", Err("cost")),
            (claiming_cost(63), "pw", Err("cost")),
            // degenerate: wrong passphrase at a normal cost
            (encrypt_with_cost("x", "pw", 10).unwrap(), "wrong", Err("passphrase")),
        ];
        for (i, (sealed, tried, want)) in cases.into_iter().enumerate() {
            let cost = scrypt_cost(&sealed).unwrap();
            let got = match decrypt(&sealed, tried) {
                Ok(s) => Ok(if s == "x" { "x" } else { "other" }),
                Err(EncryptionError::ExcessiveCost { required }) => {
                    assert_eq!(required, cost, "case {i}");
                    Err("cost")
                }
                Err(EncryptionError::WrongPassphrase) => Err("passphrase"),
                Err(e) => panic!("case {i}: unexpected {e}"),
            };
            assert_eq!(got, want, "case {i}");
        }
    }

    #[test]
    fn test_scrypt_cost_table() {
        let keys = Keys::generate();
        let cases: Vec<(Vec<u8>, Option<u8>)> = vec![
            (encrypt_with_cost("x", "pw", 10).unwrap(), Some(10)),
            (encrypt_with_cost("", "pw", 1).unwrap(), Some(1)),
            (super::encrypt("x", "pw").unwrap(), Some(SCRYPT_COST)),
            (encrypt_to_recipient("x", &keys.recipient().unwrap()).unwrap(), None),
            (b"age-encryption.org/v1\n-> scrypt salt notanumber\n---".to_vec(), None),
            (b"not an age file".to_vec(), None),
            (Vec::new(), None),
        ];
        for (i, (file, want)) in cases.into_iter().enumerate() {
            assert_eq!(scrypt_cost(&file), want, "case {i}");
        }
    }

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
        let keys = Keys::generate();
        let content = "Fast path content\n- no per-file scrypt";

        let encrypted = encrypt_to_recipient(content, &keys.recipient().unwrap()).unwrap();
        assert!(is_age_encrypted(&encrypted));
        assert!(is_post_quantum(&encrypted));
        assert_eq!(keys.decrypt(&encrypted).unwrap(), content);
    }

    #[test]
    fn test_wrap_unwrap_identity_roundtrip() {
        // Both shapes of key file survive the passphrase wrapping: a fresh
        // garden's single key, and an upgraded garden's pair.
        for keys in [Keys::generate(), legacy_keys().upgraded()] {
            let passphrase = "garden-passphrase";

            let wrapped = wrap_identity(&keys, passphrase).unwrap();
            assert!(is_age_encrypted(&wrapped));
            // The key file itself is passphrase-only, never post-quantum
            // *recipient* ciphertext: an upgrade must not mistake it for a note.
            assert!(!is_post_quantum(&wrapped));
            let unwrapped = unwrap_identity(&wrapped, passphrase).unwrap();
            assert_eq!(
                unwrapped.to_text().expose_secret(),
                keys.to_text().expose_secret()
            );

            // Same keys: content encrypted to the original recipient decrypts
            // with the unwrapped ones.
            let ct = encrypt_to_recipient("hi", &keys.recipient().unwrap()).unwrap();
            assert_eq!(unwrapped.decrypt(&ct).unwrap(), "hi");
        }
    }

    #[test]
    fn test_unwrap_identity_wrong_passphrase() {
        let wrapped = wrap_identity(&Keys::generate(), "right").unwrap();
        assert!(matches!(
            unwrap_identity(&wrapped, "wrong"),
            Err(EncryptionError::WrongPassphrase)
        ));
    }

    #[test]
    fn test_unwrap_identity_reads_a_legacy_key_file() {
        // What every garden created before the upgrade has on disk: the bare
        // X25519 secret, no trailing newline, wrapped by the passphrase.
        let old = legacy_key();
        let wrapped = encrypt(old.to_string().expose_secret(), "pass").unwrap();
        let keys = unwrap_identity(&wrapped, "pass").unwrap();
        assert!(keys.needs_upgrade());
    }

    #[test]
    #[allow(deprecated)]
    fn test_reencrypt_table() {
        let old = legacy_keys();
        let both = old.upgraded();
        let fresh = Keys::generate();
        let x25519_file = age::encrypt(&old.legacy.as_ref().unwrap().to_public(), "old".as_bytes()).unwrap();
        let scrypt_file = encrypt("older", "pass").unwrap();
        let pq_file = encrypt_to_recipient("new", &both.recipient().unwrap()).unwrap();

        // (keys, passphrase, file) -> Ok(Some(plaintext of the rewritten file)),
        // Ok(None) for "left alone", Err(()) for a failure.
        type Case<'a> = (&'a Keys, Option<&'a str>, &'a [u8], Result<Option<&'a str>, ()>);
        let cases: Vec<Case> = vec![
            // normal: an X25519 file is rewritten, a post-quantum one left alone
            (&both, None, &x25519_file, Ok(Some("old"))),
            (&both, None, &pq_file, Ok(None)),
            // the oldest format needs the passphrase
            (&both, Some("pass"), &scrypt_file, Ok(Some("older"))),
            (&both, Some("wrong"), &scrypt_file, Err(())),
            (&both, None, &scrypt_file, Err(())),
            // boundary: someone else's post-quantum file is left alone unread
            (&fresh, None, &pq_file, Ok(None)),
            // degenerate: no post-quantum key yet, the wrong keys, not a file
            (&old, None, &x25519_file, Err(())),
            (&fresh, None, &x25519_file, Err(())),
            (&both, Some("pass"), b"- plain markdown", Err(())),
            (&both, None, b"", Err(())),
        ];
        for (i, (keys, passphrase, file, expected)) in cases.into_iter().enumerate() {
            let got = reencrypt(file, keys, passphrase).map_err(|_| ());
            let plain = got.map(|out| {
                out.map(|sealed| {
                    assert!(is_post_quantum(&sealed), "case {i}");
                    keys.decrypt(&sealed).unwrap()
                })
            });
            assert_eq!(plain.as_ref().map(|o| o.as_deref()), expected.as_ref().map(|o| *o), "case {i}");
        }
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
