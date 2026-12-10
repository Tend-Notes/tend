// SPDX-License-Identifier: MIT WITH Commons-Clause
//! Encrypted file system operations for Tend
//!
//! Wraps FileManager to provide transparent encryption/decryption of markdown files
//! using age encryption.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDate;
use secrecy::{ExposeSecret, SecretString};
use tend_core::parser::parse_markdown;
use tend_core::serializer::serialize_page;
use tend_core::{ContentType, Page, PageMeta};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use crate::encryption::{
    decrypt, encrypt, encrypt_to_recipient, reencrypt, scrypt_cost, unwrap_identity,
    wrap_identity, EncryptionError, Keys, Recipient, SCRYPT_COST,
};
use crate::error::StorageError;
use crate::fs::{
    dir_name, ensure_within_root, push_ref, restrict_dir, restrict_file,
    validate_safe_name,
};
// Same sheet-path rules the plain manager uses, differing only in the
// extension; see `crate::paths`.
use crate::paths::{sheet_meta, sheet_ref_meta, sheet_rel, sort_sheets, ENCRYPTED_EXT};

// Concept inventory for the key handling in this file:
//   key file        `.tend/identity.age`: the garden's Keys, wrapped by the
//                   passphrase. Read at every unlock.
//   upgrade marker  `.tend/upgrade.pending`: present from the moment an
//                   upgrade to a post-quantum key starts until every readable
//                   file has been rewritten. It is what lets an interrupted
//                   upgrade be noticed and finished.
//   upgrade_keys    step one of an upgrade: add a post-quantum key to the key
//                   file (keeping the legacy key for old copies of the notes).
//   upgrade_files   step two: rewrite every file not yet encrypted to the
//                   post-quantum key. Also what moves the oldest gardens off
//                   passphrase-per-file encryption, as it always has.
//   UpgradeReport   what upgrade_files did: how many files it rewrote and
//                   which it could not read.

/// On-disk location (under `.tend/`) of the passphrase-wrapped key file.
const IDENTITY_FILE: &str = "identity.age";

/// On-disk location (under `.tend/`) of the passphrase check file, and the
/// text it decrypts to.
const VERIFY_FILE: &str = "encryption.verify";
const VERIFY_TEXT: &str = "tend-encryption-verification";

/// On-disk location (under `.tend/`) of the upgrade marker.
const UPGRADE_MARKER: &str = "upgrade.pending";

/// What [`EncryptedFileManager::upgrade_files`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    /// Files re-encrypted to the post-quantum key.
    pub rewritten: usize,
    /// Files no key opens, as paths relative to the garden. Left untouched.
    pub unreadable: Vec<String>,
}

/// Write `data` to `path` so a crash leaves either the old file or the new
/// one, never half of each: write a sibling temp file, then rename over.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        crate::fs::restrict_dir(parent);
    }
    // ".tmp" is gitignored in gardens, so a stray one is never backed up.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    crate::fs::restrict_file(&tmp);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Manages encrypted file operations for a garden
pub struct EncryptedFileManager {
    /// Root path of the garden
    root: PathBuf,

    /// Passphrase (held in memory, zeroized on drop). Retained to read and
    /// rewrite any files from the oldest, passphrase-per-file format.
    passphrase: SecretString,

    /// The garden's keys, unwrapped once at unlock. Note files are decrypted
    /// with these (no per-file scrypt). Held in memory only; age's identities
    /// zeroize their secrets on drop, so they are cleared on
    /// lock/garden-switch/drop along with the manager (SEC-19).
    keys: Keys,

    /// Post-quantum recipient derived from `keys`, for encrypting note files.
    recipient: Recipient,

    /// Lock for write operations
    write_lock: Arc<RwLock<()>>,

    /// Set of paths we're currently writing
    pending_writes: Arc<RwLock<HashSet<PathBuf>>>,
}

impl EncryptedFileManager {
    /// Create a new EncryptedFileManager for an encrypted garden
    pub fn new(root: impl AsRef<Path>, passphrase: String) -> Result<Self, StorageError> {
        let root = root.as_ref().to_path_buf();

        // Ensure directories exist
        std::fs::create_dir_all(root.join("pages"))?;
        std::fs::create_dir_all(root.join("journals"))?;
        // Restrict the garden tree so other local users can't read ciphertext.
        crate::fs::restrict_dir(&root);
        crate::fs::restrict_dir(&root.join("pages"));
        crate::fs::restrict_dir(&root.join("journals"));

        let passphrase = SecretString::from(passphrase);

        // Load the garden's keys (unwrap with the passphrase — scrypt runs
        // once here), or mint them on first unlock.
        let keys = Self::load_or_create_keys(&root, passphrase.expose_secret())?;
        // A garden that has only its legacy X25519 key does not open: writing
        // to it would mean encrypting to that key. The caller asks the user,
        // runs `upgrade_keys`, and comes back.
        let recipient = keys.recipient().ok_or(StorageError::UpgradeRequired)?;
        // Only a garden that actually opens has its files touched: one waiting
        // on the upgrade question must stay exactly as it was.
        Self::normalize_scrypt_costs(&root, &keys, passphrase.expose_secret());

        info!("Initialized encrypted garden at: {}", root.display());

        Ok(Self {
            root,
            passphrase,
            keys,
            recipient,
            write_lock: Arc::new(RwLock::new(())),
            pending_writes: Arc::new(RwLock::new(HashSet::new())),
        })
    }

    /// Read and unwrap the garden's key file, or `None` when it has none yet.
    /// A wrong passphrase is the error "Invalid passphrase".
    fn load_keys(root: &Path, passphrase: &str) -> Result<Option<Keys>, StorageError> {
        let identity_path = root.join(".tend").join(IDENTITY_FILE);
        if !identity_path.exists() {
            return Ok(None);
        }
        let wrapped = std::fs::read(&identity_path)?;
        // Unwrapping is also the passphrase check (scrypt runs once here).
        unwrap_identity(&wrapped, passphrase).map(Some).map_err(|e| match e {
            EncryptionError::WrongPassphrase => StorageError::Other("Invalid passphrase".to_string()),
            other => StorageError::Other(format!("Failed to unwrap identity: {}", other)),
        })
    }

    /// Rewrite the garden's passphrase files (`identity.age`,
    /// `encryption.verify`) at [`SCRYPT_COST`] if they were written at another
    /// cost, as files from before Tend fixed the cost were. Runs only after the
    /// keys unwrapped, so the passphrase is known good. Best effort: a failed
    /// rewrite is logged and the old file, which still opens, stays.
    fn normalize_scrypt_costs(root: &Path, keys: &Keys, passphrase: &str) {
        let tend = root.join(".tend");
        let off_cost = |name: &str| {
            std::fs::read(tend.join(name))
                .ok()
                .and_then(|bytes| scrypt_cost(&bytes))
                .is_some_and(|cost| cost != SCRYPT_COST)
        };
        if off_cost(IDENTITY_FILE) {
            match Self::store_keys(root, keys, passphrase) {
                Ok(()) => info!("Rewrote key file at the standard scrypt cost: {}", root.display()),
                Err(e) => warn!("Could not rewrite key file at the standard cost: {}", e),
            }
        }
        if off_cost(VERIFY_FILE) {
            let rewritten = encrypt(VERIFY_TEXT, passphrase)
                .map_err(|e| e.to_string())
                .and_then(|sealed| {
                    write_atomic(&tend.join(VERIFY_FILE), &sealed).map_err(|e| e.to_string())
                });
            if let Err(e) = rewritten {
                warn!("Could not rewrite {} at the standard cost: {}", VERIFY_FILE, e);
            }
        }
    }

    /// Wrap `keys` with the passphrase and store them as the garden's key file.
    fn store_keys(root: &Path, keys: &Keys, passphrase: &str) -> Result<(), StorageError> {
        let wrapped = wrap_identity(keys, passphrase)
            .map_err(|e| StorageError::Other(format!("Failed to wrap identity: {}", e)))?;
        write_atomic(&root.join(".tend").join(IDENTITY_FILE), &wrapped)?;
        Ok(())
    }

    /// Load the garden's keys, or create and store them.
    ///
    /// The key file is standard age-scrypt ciphertext wrapping the keys;
    /// unwrapping it runs scrypt exactly once per unlock. When absent (a fresh
    /// garden, or one from before gardens had keys), a post-quantum key is
    /// generated and stored — but only after the passphrase is verified against
    /// the existing `encryption.verify`, so a wrong passphrase can't mint a key
    /// no correct passphrase could ever unwrap.
    fn load_or_create_keys(root: &Path, passphrase: &str) -> Result<Keys, StorageError> {
        if let Some(keys) = Self::load_keys(root, passphrase)? {
            return Ok(keys);
        }

        let verify_path = root.join(".tend").join(VERIFY_FILE);
        if verify_path.exists() {
            let verify = std::fs::read(&verify_path)?;
            decrypt(&verify, passphrase).map_err(|e| match e {
                EncryptionError::WrongPassphrase => StorageError::Other("Invalid passphrase".into()),
                other => StorageError::Other(format!("Failed to verify passphrase: {}", other)),
            })?;
        }

        let keys = Keys::generate();
        Self::store_keys(root, &keys, passphrase)?;
        info!("Minted post-quantum key for encrypted garden: {}", root.display());

        Ok(keys)
    }

    /// Step one of upgrading a garden from its legacy X25519 key: add a
    /// post-quantum key to the key file, keeping the legacy key so files not
    /// yet rewritten — and old copies of them — stay readable.
    ///
    /// Returns whether anything changed; a garden that already has a
    /// post-quantum key is left exactly as it is. After this the garden opens
    /// with [`EncryptedFileManager::new`], and [`Self::upgrade_files`] does the
    /// rest. A wrong passphrase is the error "Invalid passphrase" and writes
    /// nothing.
    ///
    /// The marker goes down *before* the key file: a crash between the two then
    /// leaves a garden that still asks to be upgraded, never one that looks
    /// finished while its files are still encrypted to the old key.
    pub fn upgrade_keys(root: impl AsRef<Path>, passphrase: &str) -> Result<bool, StorageError> {
        let root = root.as_ref();
        let Some(keys) = Self::load_keys(root, passphrase)? else {
            return Ok(false);
        };
        if !keys.needs_upgrade() {
            return Ok(false);
        }
        write_atomic(&root.join(".tend").join(UPGRADE_MARKER), b"")?;
        let upgraded = keys.upgraded();
        assert!(!upgraded.needs_upgrade(), "an upgrade must yield a post-quantum key");
        Self::store_keys(root, &upgraded, passphrase)?;
        info!("Added post-quantum key to encrypted garden: {}", root.display());
        Ok(true)
    }

    /// True when an upgrade was started on this garden and has not finished.
    pub fn upgrade_pending(root: impl AsRef<Path>) -> bool {
        root.as_ref().join(".tend").join(UPGRADE_MARKER).exists()
    }

    /// Decrypt a note file with the garden's keys, falling back to the
    /// passphrase for files from the oldest, passphrase-per-file format.
    fn decrypt_file(&self, encrypted: &[u8]) -> Result<String, StorageError> {
        match self.keys.decrypt(encrypted) {
            Ok(content) => Ok(content),
            Err(_) => decrypt(encrypted, self.passphrase.expose_secret()).map_err(|e| match e {
                EncryptionError::WrongPassphrase => {
                    StorageError::Other("Wrong passphrase".to_string())
                }
                _ => StorageError::Other(format!("Decryption failed: {}", e)),
            }),
        }
    }

    /// Re-encrypt every file in the garden that is not yet encrypted to the
    /// post-quantum key: files encrypted to the legacy X25519 key, and files
    /// from the oldest format, encrypted straight to the passphrase. Runs right
    /// after unlock.
    ///
    /// Idempotent and resumable: a file already post-quantum is recognized from
    /// its header and skipped without decrypting, so this is cheap on an
    /// up-to-date garden and simply carries on after an interruption. Each file
    /// is replaced by temp file + rename, so a crash never leaves half a file.
    ///
    /// A file no key opens is left untouched and listed in the report; it does
    /// not stop the pass. When the pass completes, the upgrade marker (if any)
    /// is removed. An I/O error aborts the pass and leaves the marker.
    ///
    /// Cost: O(total bytes of `.age` files) time, one file in memory at a time.
    /// No scrypt runs except for files of the oldest format, so a garden of
    /// thousands of notes takes seconds; a tree walk is all an upgraded garden
    /// pays.
    pub async fn upgrade_files(&self) -> Result<UpgradeReport, StorageError> {
        let _guard = self.write_lock.write().await;
        let mut report = UpgradeReport::default();
        let key_file = self.root.join(".tend").join(IDENTITY_FILE);
        let mut dirs = vec![self.root.clone()];

        while let Some(dir) = dirs.pop() {
            let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
                continue;
            };
            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                // `file_type` does not follow symlinks, so a planted link can
                // neither lead the walk out of the garden nor be rewritten.
                let kind = entry.file_type().await?;
                if kind.is_dir() {
                    if entry.file_name() != ".git" {
                        dirs.push(path);
                    }
                    continue;
                }
                // The key file is passphrase-wrapped by design and must never
                // be "upgraded" into a file only its own contents could open.
                if !kind.is_file() || path == key_file {
                    continue;
                }
                if path.extension().and_then(|s| s.to_str()) != Some("age") {
                    continue;
                }
                let data = tokio::fs::read(&path).await?;
                let passphrase = Some(self.passphrase.expose_secret());
                match reencrypt(&data, &self.keys, passphrase) {
                    Ok(None) => {}
                    Ok(Some(sealed)) => {
                        let tmp = path.with_extension("tmp");
                        tokio::fs::write(&tmp, &sealed).await?;
                        tokio::fs::rename(&tmp, &path).await?;
                        crate::fs::restrict_file(&path);
                        report.rewritten += 1;
                    }
                    Err(e) => {
                        debug!("Leaving unreadable file during upgrade {}: {}", path.display(), e);
                        let rel = path.strip_prefix(&self.root).unwrap_or(&path);
                        report.unreadable.push(rel.to_string_lossy().into_owned());
                    }
                }
            }
        }

        // Every readable file is post-quantum now, so the upgrade is finished.
        match tokio::fs::remove_file(self.root.join(".tend").join(UPGRADE_MARKER)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        report.unreadable.sort();

        if report.rewritten > 0 || !report.unreadable.is_empty() {
            info!(
                "Re-encrypted {} file(s) to the post-quantum key in {} ({} unreadable)",
                report.rewritten,
                self.root.display(),
                report.unreadable.len()
            );
        }
        Ok(report)
    }

    /// Verify the passphrase is correct by decrypting the verification file
    pub fn verify_passphrase(root: impl AsRef<Path>, passphrase: &str) -> Result<bool, StorageError> {
        let verify_path = root.as_ref().join(".tend").join(VERIFY_FILE);

        if !verify_path.exists() {
            return Err(StorageError::Other(
                "Encryption verification file not found".to_string(),
            ));
        }

        let encrypted = std::fs::read(&verify_path)?;

        match decrypt(&encrypted, passphrase) {
            Ok(content) => {
                if content == VERIFY_TEXT {
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            Err(EncryptionError::WrongPassphrase) => Ok(false),
            Err(e) => Err(StorageError::Other(format!(
                "Failed to verify passphrase: {}",
                e
            ))),
        }
    }

    /// Get the root path
    pub fn root(&self) -> &Path {
        &self.root
    }


    /// Check if a path is one we're currently writing
    pub async fn is_pending_write(&self, path: &Path) -> bool {
        self.pending_writes.read().await.contains(path)
    }

    /// Get a reference to pending writes for the watcher
    pub fn pending_writes(&self) -> Arc<RwLock<HashSet<PathBuf>>> {
        Arc::clone(&self.pending_writes)
    }

    /// List all encrypted pages (thin wrapper over the unified sheet path).
    pub async fn list_pages(&self) -> Result<Vec<PageMeta>, StorageError> {
        self.list_sheets(&ContentType::page()).await
    }

    /// List all encrypted journals (thin wrapper over the unified sheet path).
    pub async fn list_journals(&self) -> Result<Vec<PageMeta>, StorageError> {
        self.list_sheets(&ContentType::journal()).await
    }

    /// Read and decrypt a page by name (thin wrapper over the unified sheet path).
    pub async fn read_page(&self, name: &str) -> Result<Page, StorageError> {
        self.read_sheet(&ContentType::page(), name, None).await
    }

    /// Read and decrypt a journal by date (thin wrapper over the unified sheet path).
    pub async fn read_journal(&self, date: NaiveDate) -> Result<Page, StorageError> {
        let name = date.format("%Y-%m-%d").to_string();
        self.read_sheet(&ContentType::journal(), &name, None).await
    }

    /// Encrypt and write a page or journal (thin wrapper over the unified sheet path).
    pub async fn write_page(&self, page: &Page) -> Result<(), StorageError> {
        let content_type = if page.is_journal {
            ContentType::journal()
        } else {
            ContentType::page()
        };
        self.write_sheet(&content_type, page, page.journal_date).await
    }

    /// Encrypt and write a page to a specific path
    async fn write_file(&self, path: &Path, page: &Page) -> Result<(), StorageError> {
        // Acquire read lock
        let _guard = self.write_lock.read().await;

        let content = serialize_page(page);
        // Encrypt to the garden's post-quantum recipient (no per-file scrypt).
        let encrypted = encrypt_to_recipient(&content, &self.recipient)
            .map_err(|e| StorageError::Other(format!("Encryption failed: {}", e)))?;

        let tmp_path = path.with_extension("tmp");

        // Ensure parent exists so the containment check can resolve it, then
        // refuse to write through a symlink or outside the garden root.
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
            // Nested subdirs (date/namespace folders) get the default umask;
            // tighten to owner-only so they match the 0700 pages/ root.
            restrict_dir(parent);
        }
        ensure_within_root(&self.root, path)?;
        ensure_within_root(&self.root, &tmp_path)?;

        // Mark as pending write
        {
            let mut pending = self.pending_writes.write().await;
            pending.insert(path.to_path_buf());
        }

        // Write encrypted content to temp file
        tokio::fs::write(&tmp_path, &encrypted).await?;

        // Atomic rename
        tokio::fs::rename(&tmp_path, path).await?;

        // Owner-only: the enclosing dir is already 0700, but tighten the file
        // itself so the at-rest ciphertext never relies on the dir bit alone.
        restrict_file(path);

        // Remove from pending writes after a delay to ensure file watcher
        // events are properly ignored. Using 1000ms for consistency with fs.rs.
        let pending_writes = Arc::clone(&self.pending_writes);
        let path_buf = path.to_path_buf();
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;
            let mut pending = pending_writes.write().await;
            pending.remove(&path_buf);
        });

        debug!("Wrote encrypted page: {}", path.display());

        Ok(())
    }

    /// Delete an encrypted page (thin wrapper over the unified sheet path).
    pub async fn delete_page(&self, name: &str) -> Result<(), StorageError> {
        self.delete_sheet(&ContentType::page(), name, None).await
    }

    /// Check if an encrypted page exists (thin wrapper over the unified sheet path).
    pub async fn page_exists(&self, name: &str) -> bool {
        self.sheet_exists(&ContentType::page(), name, None).await
    }

    /// Check if an encrypted journal exists (thin wrapper over the unified sheet path).
    pub async fn journal_exists(&self, date: NaiveDate) -> bool {
        let name = date.format("%Y-%m-%d").to_string();
        self.sheet_exists(&ContentType::journal(), &name, None).await
    }

    /// Acquire exclusive lock (for git backup)
    pub async fn acquire_exclusive_lock(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        info!("Acquiring exclusive lock for backup");
        self.write_lock.write().await
    }

    // ========== Sheet (Content Type) Operations ==========

    /// Get path to an encrypted sheet file for a content type.
    ///
    /// The layout rules live in [`crate::paths::sheet_rel`]; this only anchors
    /// them at the garden root and supplies today's date for a date-foldered
    /// type the caller left open, so the pure function never reads the clock.
    fn sheet_path(&self, content_type: &ContentType, name: &str, date: Option<NaiveDate>) -> PathBuf {
        self.join_rel(sheet_rel(content_type, name, self.filed_under(content_type, date), ENCRYPTED_EXT, true))
    }

    /// Raw (unencoded) sheet path for backwards compatibility
    fn raw_sheet_path(&self, content_type: &ContentType, name: &str, date: Option<NaiveDate>) -> PathBuf {
        self.join_rel(sheet_rel(content_type, name, self.filed_under(content_type, date), ENCRYPTED_EXT, false))
    }

    /// The date a date-foldered sheet is filed under, defaulting to today.
    fn filed_under(&self, content_type: &ContentType, date: Option<NaiveDate>) -> Option<NaiveDate> {
        if content_type.is_date_foldered() {
            Some(date.unwrap_or_else(|| chrono::Local::now().date_naive()))
        } else {
            date
        }
    }

    /// Anchor relative path segments at the garden root.
    fn join_rel(&self, segments: Vec<String>) -> PathBuf {
        segments.iter().fold(self.root.clone(), |path, seg| path.join(seg))
    }

    /// Ensure content type directory exists
    pub async fn ensure_content_type_dir(&self, content_type: &ContentType, date: Option<NaiveDate>) -> Result<(), StorageError> {
        let dir = if content_type.is_date_foldered() {
            let d = date.unwrap_or_else(|| chrono::Local::now().date_naive());
            self.root.join(&content_type.directory).join(d.format("%Y-%m-%d").to_string())
        } else {
            self.root.join(&content_type.directory)
        };
        tokio::fs::create_dir_all(&dir).await?;
        crate::fs::restrict_dir(&dir);
        Ok(())
    }

    /// List all encrypted sheets of a content type (one code path, driven by `organization`).
    pub async fn list_sheets(&self, content_type: &ContentType) -> Result<Vec<PageMeta>, StorageError> {
        let refs = self.collect_sheet_refs(content_type).await?;
        let mut sheets = Vec::with_capacity(refs.len());
        for (name, date, path) in refs {
            // Metadata only (PERF-02): decrypt to count blocks, but skip
            // parse_markdown (no block tree). The decrypt is unavoidable for the
            // count; skipping the parse still saves the per-file tree build.
            let encrypted = match tokio::fs::read(&path).await {
                Ok(b) => b,
                Err(e) => {
                    debug!("Failed to read encrypted sheet {}/{}: {}", content_type.id, name, e);
                    continue;
                }
            };
            let content = match self.decrypt_file(&encrypted) {
                Ok(c) => c,
                Err(e) => {
                    debug!("Failed to decrypt sheet {}/{}: {}", content_type.id, name, e);
                    continue;
                }
            };
            let block_count = tend_core::parser::count_blocks(&content);
            let (created_at, modified_at) = crate::fs::file_timestamps(&path).await;
            sheets.push(sheet_meta(
                content_type,
                &name,
                date,
                block_count,
                created_at,
                modified_at,
            ));
        }

        sort_sheets(&mut sheets, content_type);
        Ok(sheets)
    }

    /// Load every sheet of a content type as a fully decrypted `Page`.
    ///
    /// Unlike `list_sheets` (which decrypts each file only to derive its
    /// `PageMeta` and then discards the `Page`), this returns the decrypted
    /// pages directly — one decrypt per file. Callers that need the page bodies
    /// (e.g. rebuilding every index at once on unlock) use this so a page is
    /// decrypted a single time instead of once per index. Order is unspecified.
    pub async fn load_all_sheets(&self, content_type: &ContentType) -> Result<Vec<Page>, StorageError> {
        self.collect_sheets(content_type).await
    }

    /// Walk a content type's directory and decrypt every sheet exactly once.
    /// Walk a content type's directory and derive each sheet's (bare name,
    /// date) from its FILENAME only — no file reads or decrypts. Filenames
    /// aren't encrypted, so this is cheap even for encrypted gardens.
    async fn collect_sheet_refs(
        &self,
        content_type: &ContentType,
    ) -> Result<Vec<(String, Option<NaiveDate>, PathBuf)>, StorageError> {
        let base_dir = self.root.join(&content_type.directory);

        if !base_dir.exists() {
            return Ok(Vec::new());
        }

        let mut refs = Vec::new();

        if content_type.is_date_foldered() {
            // Scan date subdirectories; the directory name is the date.
            let mut date_dirs = tokio::fs::read_dir(&base_dir).await?;
            while let Some(date_entry) = date_dirs.next_entry().await? {
                let date_path = date_entry.path();
                if !date_path.is_dir() {
                    continue;
                }
                let dirs = vec![dir_name(&date_path)];
                let mut entries = tokio::fs::read_dir(&date_path).await?;
                while let Some(entry) = entries.next_entry().await? {
                    push_ref(&mut refs, content_type, &dirs, entry.path(), ENCRYPTED_EXT);
                }
            }
        } else if content_type.is_namespaced() {
            // Walk namespace subfolders (any depth); bare name = relative path
            // with the leaf decoded ("MyBook/Chapter 14").
            let mut stack: Vec<(PathBuf, Vec<String>)> = vec![(base_dir.clone(), Vec::new())];
            while let Some((dir, dirs)) = stack.pop() {
                let mut entries = tokio::fs::read_dir(&dir).await?;
                while let Some(entry) = entries.next_entry().await? {
                    let path = entry.path();
                    if path.is_dir() {
                        let mut next = dirs.clone();
                        next.push(dir_name(&path));
                        stack.push((path, next));
                    } else {
                        push_ref(&mut refs, content_type, &dirs, path, ENCRYPTED_EXT);
                    }
                }
            }
        } else {
            let mut entries = tokio::fs::read_dir(&base_dir).await?;
            while let Some(entry) = entries.next_entry().await? {
                push_ref(&mut refs, content_type, &[], entry.path(), ENCRYPTED_EXT);
            }
        }

        Ok(refs)
    }

    /// List sheets as lightweight `PageMeta` derived from filenames only (no
    /// reads/decrypts). Only `name` (canonical) and `journal_date` are real;
    /// title/counts/timestamps are placeholders. Used to resolve which pages
    /// exist (and their hashes) without decrypting every file.
    pub async fn list_sheet_names(
        &self,
        content_type: &ContentType,
    ) -> Result<Vec<PageMeta>, StorageError> {
        Ok(self
            .collect_sheet_refs(content_type)
            .await?
            .into_iter()
            .map(|(name, date, _)| sheet_ref_meta(content_type, &name, date))
            .collect())
    }

    async fn collect_sheets(&self, content_type: &ContentType) -> Result<Vec<Page>, StorageError> {
        let refs = self.collect_sheet_refs(content_type).await?;
        let mut pages = Vec::with_capacity(refs.len());
        for (name, date, _) in refs {
            match self.read_sheet(content_type, &name, date).await {
                Ok(page) => pages.push(page),
                Err(e) => {
                    debug!("Failed to read encrypted sheet {}/{}: {}", content_type.id, name, e);
                }
            }
        }
        Ok(pages)
    }

    /// The file a sheet actually lives in: the encoded path when it exists,
    /// else the legacy un-encoded one, else `None`.
    fn existing_sheet_file(
        &self,
        content_type: &ContentType,
        name: &str,
        resolved_date: Option<NaiveDate>,
    ) -> Option<PathBuf> {
        let path = self.sheet_path(content_type, name, resolved_date);
        if path.exists() {
            return Some(path);
        }
        let raw_path = self.raw_sheet_path(content_type, name, resolved_date);
        if raw_path.exists() {
            return Some(raw_path);
        }
        None
    }

    /// A sheet's file content as text, without parsing it into a `Page`.
    ///
    /// Same name/date/path resolution as [`Self::read_sheet`] — including
    /// filename encoding and decryption — so callers that only need the bytes (checking for a
    /// stability footer, say) never hand-build a path.
    pub async fn read_sheet_raw(
        &self,
        content_type: &ContentType,
        name: &str,
        date: Option<NaiveDate>,
    ) -> Result<String, StorageError> {
        validate_safe_name(name)?;
        validate_safe_name(&content_type.directory)?;

        let resolved_date = if content_type.is_date_named() {
            Some(
                NaiveDate::parse_from_str(name, "%Y-%m-%d")
                    .map_err(|_| StorageError::NotFound(format!("Invalid date: {}", name)))?,
            )
        } else {
            date
        };

        let path = self
            .existing_sheet_file(content_type, name, resolved_date)
            .ok_or_else(|| StorageError::NotFound(format!("{}/{}", content_type.id, name)))?;
        ensure_within_root(&self.root, &path)?;
        let encrypted = tokio::fs::read(&path).await?;
        self.decrypt_file(&encrypted)
    }

    /// Read and decrypt a sheet (one code path, driven by `organization`).
    pub async fn read_sheet(&self, content_type: &ContentType, name: &str, date: Option<NaiveDate>) -> Result<Page, StorageError> {
        validate_safe_name(name)?;
        // The directory is interpolated into the on-disk path via sheet_path, and
        // for page/journal it comes from user-editable config, so always validate
        // it (defends against `directory = "../.."` traversal).
        validate_safe_name(&content_type.directory)?;

        // For date-named types (journals) the name IS the date.
        let resolved_date = if content_type.is_date_named() {
            Some(
                NaiveDate::parse_from_str(name, "%Y-%m-%d")
                    .map_err(|_| StorageError::NotFound(format!("Invalid date: {}", name)))?,
            )
        } else {
            date
        };

        let path = match self.existing_sheet_file(content_type, name, resolved_date) {
            Some(p) => p,
            None if content_type.id == "journal" => {
                // Journal-only: a missing date is an empty journal, not an error.
                return Ok(Page::new_journal(
                    resolved_date.expect("date-named type resolves a date"),
                ));
            }
            None => return Err(StorageError::NotFound(format!("{}/{}", content_type.id, name))),
        };

        ensure_within_root(&self.root, &path)?;
        let encrypted = tokio::fs::read(&path).await?;
        let content = self.decrypt_file(&encrypted)?;

        let mut page = parse_markdown(&content, name)
            .map_err(|e| StorageError::ParseError(e.to_string()))?;

        // Canonical page name via the shared name authority (bare for
        // page/journal, directory-prefixed otherwise).
        page.name = tend_core::qualify_name(content_type, name, resolved_date);

        // Set content type
        page.content_type = content_type.id.clone();

        // Associate a date for date-foldered types (used for building URLs).
        if content_type.is_date_foldered() {
            page.journal_date = resolved_date;
        }

        // Journal-specific fields (the isolated journal layer).
        if content_type.id == "journal" {
            let d = resolved_date.expect("journal resolves a date");
            page.is_journal = true;
            page.journal_date = Some(d);
            page.title = d.format("%A, %B %-d, %Y").to_string();
        }

        let metadata = tokio::fs::metadata(&path).await?;
        if let Ok(modified) = metadata.modified() {
            page.modified_at = modified.into();
        }
        if let Ok(created) = metadata.created() {
            page.created_at = created.into();
        }

        Ok(page)
    }

    /// Encrypt and write a sheet.
    pub async fn write_sheet(&self, content_type: &ContentType, page: &Page, date: Option<NaiveDate>) -> Result<(), StorageError> {
        // Journal: the filename is its date (the isolated journal layer).
        if content_type.id == "journal" {
            validate_safe_name(&content_type.directory)?;
            let d = page
                .journal_date
                .unwrap_or_else(|| chrono::Local::now().date_naive());
            let date_name = d.format("%Y-%m-%d").to_string();
            // Route through sheet_path so journal writes honor content_type.directory,
            // matching reads (no read/write directory asymmetry).
            let path = self.sheet_path(content_type, &date_name, Some(d));
            return self.write_file(&path, page).await;
        }

        // Decompose the canonical page.name to the bare sheet name via the
        // shared name authority.
        let (sheet_name, _) = tend_core::split_name(content_type, &page.name);

        validate_safe_name(sheet_name)?;
        validate_safe_name(&content_type.directory)?;
        self.ensure_content_type_dir(content_type, date).await?;
        let path = self.sheet_path(content_type, sheet_name, date);
        self.write_file(&path, page).await
    }

    /// Delete an encrypted sheet.
    pub async fn delete_sheet(&self, content_type: &ContentType, name: &str, date: Option<NaiveDate>) -> Result<(), StorageError> {
        // Journal: the name IS the date (the isolated journal layer).
        let path = if content_type.id == "journal" {
            validate_safe_name(&content_type.directory)?;
            let journal_date = NaiveDate::parse_from_str(name, "%Y-%m-%d")
                .map_err(|_| StorageError::NotFound(format!("Invalid journal date: {}", name)))?;
            let date_name = journal_date.format("%Y-%m-%d").to_string();
            let path = self.sheet_path(content_type, &date_name, None);
            if !path.exists() {
                return Err(StorageError::NotFound(format!("Journal not found: {}", name)));
            }
            path
        } else {
            validate_safe_name(name)?;
            validate_safe_name(&content_type.directory)?;
            let path = self.sheet_path(content_type, name, date);

            // Backwards compat: try encoded path first, fall back to raw path
            if path.exists() {
                path
            } else {
                let raw_path = self.raw_sheet_path(content_type, name, date);
                if raw_path.exists() {
                    raw_path
                } else {
                    return Err(StorageError::NotFound(format!("{}/{}", content_type.id, name)));
                }
            }
        };

        let _guard = self.write_lock.read().await;

        {
            let mut pending = self.pending_writes.write().await;
            pending.insert(path.clone());
        }

        tokio::fs::remove_file(&path).await?;

        info!("Deleted encrypted sheet: {}/{}", content_type.id, name);

        Ok(())
    }

    /// Check if an encrypted sheet exists.
    pub async fn sheet_exists(&self, content_type: &ContentType, name: &str, date: Option<NaiveDate>) -> bool {
        if validate_safe_name(name).is_err() {
            return false;
        }
        if validate_safe_name(&content_type.directory).is_err() {
            return false;
        }
        self.sheet_path(content_type, name, date).exists()
            || self.raw_sheet_path(content_type, name, date).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encryption::{encrypt_with_cost, is_post_quantum, SCRYPT_MAX_COST};
    use crate::names::encode_filename;
    use tempfile::TempDir;

    /// Test fixtures encrypt at a tiny cost (fast, far below the ceiling).
    /// Shadows the production `encrypt` imported by `super::*`.
    fn encrypt(content: &str, passphrase: &str) -> Result<Vec<u8>, EncryptionError> {
        encrypt_with_cost(content, passphrase, 10)
    }

    #[tokio::test]
    async fn unlock_rewrites_passphrase_files_at_the_standard_cost() {
        // (cost the garden's files were written at, cost after unlock)
        let cases: Vec<(u8, u8)> = vec![
            (10, SCRYPT_COST),           // cheaper than standard: raised
            (SCRYPT_COST, SCRYPT_COST),  // already standard: left as is
        ];
        for (i, (before, after)) in cases.into_iter().enumerate() {
            let temp = TempDir::new().unwrap();
            let tend = temp.path().join(".tend");
            std::fs::create_dir_all(&tend).unwrap();
            let keys = Keys::generate();
            std::fs::write(
                tend.join(VERIFY_FILE),
                encrypt_with_cost(VERIFY_TEXT, "test-passphrase", before).unwrap(),
            )
            .unwrap();
            std::fs::write(
                tend.join(IDENTITY_FILE),
                encrypt_with_cost(keys.to_text().expose_secret(), "test-passphrase", before).unwrap(),
            )
            .unwrap();
            let identity_before = std::fs::read(tend.join(IDENTITY_FILE)).unwrap();

            let efm = EncryptedFileManager::new(temp.path(), "test-passphrase".into()).unwrap();

            for name in [IDENTITY_FILE, VERIFY_FILE] {
                let cost = scrypt_cost(&std::fs::read(tend.join(name)).unwrap());
                assert_eq!(cost, Some(after), "case {i}: {name}");
            }
            let identity_after = std::fs::read(tend.join(IDENTITY_FILE)).unwrap();
            assert_eq!(identity_before == identity_after, before == after, "case {i}: rewritten only when off cost");
            // Same keys, same passphrase: the garden still opens and reads.
            assert!(EncryptedFileManager::verify_passphrase(temp.path(), "test-passphrase").unwrap());
            assert_eq!(efm.recipient.to_string(), keys.recipient().unwrap().to_string(), "case {i}");
        }
    }

    #[tokio::test]
    async fn a_key_file_above_the_ceiling_is_reported_as_such_and_left_alone() {
        let temp = TempDir::new().unwrap();
        let tend = temp.path().join(".tend");
        std::fs::create_dir_all(&tend).unwrap();
        // A real file at cost 10, its header edited to claim more than the
        // ceiling: refused before scrypt runs, so nothing heavy happens.
        let file = encrypt("anything", "test-passphrase").unwrap();
        let text = String::from_utf8_lossy(&file);
        let claim = format!(" {}", SCRYPT_MAX_COST + 1);
        let header_end = file.windows(4).position(|w| w == b"\n---").unwrap();
        let mut heavy = text[..header_end].replacen(" 10", &claim, 1).into_bytes();
        heavy.extend_from_slice(&file[header_end..]);
        std::fs::write(tend.join(IDENTITY_FILE), &heavy).unwrap();

        let err = EncryptedFileManager::new(temp.path(), "test-passphrase".into()).err().unwrap();
        let msg = err.to_string();
        assert!(!msg.contains("Invalid passphrase"), "{msg}");
        assert!(msg.contains("scrypt cost"), "{msg}");
        assert_eq!(std::fs::read(tend.join(IDENTITY_FILE)).unwrap(), heavy, "left untouched");
    }

    async fn setup() -> (TempDir, EncryptedFileManager) {
        let temp_dir = TempDir::new().unwrap();
        let passphrase = "test-passphrase";

        // Create verification file
        let verify_path = temp_dir.path().join(".tend").join("encryption.verify");
        std::fs::create_dir_all(verify_path.parent().unwrap()).unwrap();
        let verify_content = encrypt("tend-encryption-verification", passphrase).unwrap();
        std::fs::write(&verify_path, verify_content).unwrap();

        let efm = EncryptedFileManager::new(temp_dir.path(), passphrase.to_string()).unwrap();
        (temp_dir, efm)
    }

    #[tokio::test]
    async fn list_sheet_names_lists_by_filename_without_decrypting() {
        let (temp, efm) = setup().await;

        // A file that is NOT valid ciphertext: reading/decrypting it would fail.
        std::fs::create_dir_all(temp.path().join("pages")).unwrap();
        std::fs::write(temp.path().join("pages").join("Junk.md.age"), b"not-real-ciphertext").unwrap();

        // Names come from the filename only — no decrypt — so it IS listed.
        let names = efm.list_sheet_names(&ContentType::page()).await.unwrap();
        assert!(
            names.iter().any(|m| m.name == "Junk"),
            "list_sheet_names should list by filename without reading"
        );

        // list_sheets actually decrypts, so it can't read the garbage and skips it.
        let full = efm.list_sheets(&ContentType::page()).await.unwrap();
        assert!(
            !full.iter().any(|m| m.name == "Junk"),
            "list_sheets reads/decrypts, so the unreadable file is excluded"
        );
    }

    #[tokio::test]
    async fn test_verify_passphrase() {
        let (temp_dir, _efm) = setup().await;

        assert!(EncryptedFileManager::verify_passphrase(temp_dir.path(), "test-passphrase").unwrap());
        assert!(!EncryptedFileManager::verify_passphrase(temp_dir.path(), "wrong-passphrase").unwrap());
    }

    #[tokio::test]
    async fn test_migrates_legacy_scrypt_file_to_identity() {
        let temp = TempDir::new().unwrap();
        let passphrase = "test-passphrase";

        // Legacy garden: a verify file plus a page encrypted *directly* with the
        // passphrase (the old scrypt-per-file format), and no identity yet.
        let vp = temp.path().join(".tend").join("encryption.verify");
        std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
        std::fs::write(&vp, encrypt("tend-encryption-verification", passphrase).unwrap()).unwrap();

        std::fs::create_dir_all(temp.path().join("pages")).unwrap();
        let mut page = Page::new("Legacy Page");
        page.add_block(tend_core::Block::new("legacy secret"));
        let fname = format!("{}.{}", encode_filename("Legacy Page"), ENCRYPTED_EXT);
        let legacy_path = temp.path().join("pages").join(fname);
        std::fs::write(&legacy_path, encrypt(&serialize_page(&page), passphrase).unwrap()).unwrap();

        // Constructing mints a key; the pass re-encrypts the legacy file. This
        // format never had an X25519 key, so nothing asks for an upgrade.
        let efm = EncryptedFileManager::new(temp.path(), passphrase.to_string()).unwrap();
        assert_eq!(efm.upgrade_files().await.unwrap().rewritten, 1);
        assert_eq!(efm.upgrade_files().await.unwrap(), UpgradeReport::default(), "idempotent");

        // Content is preserved and the file is now post-quantum.
        let read = efm.read_page("Legacy Page").await.unwrap();
        assert_eq!(read.blocks.len(), 1);
        let data = std::fs::read(&legacy_path).unwrap();
        assert!(is_post_quantum(&data));
        assert!(efm.keys.decrypt(&data).is_ok());
        // ...and no longer the passphrase-scrypt format.
        assert!(decrypt(&data, passphrase).is_err());
    }

    const PASS: &str = "test-passphrase";

    /// A garden as every encrypted garden was before the upgrade: a verify
    /// file, a key file wrapping one bare X25519 key, and files encrypted to
    /// that key at each given garden-relative path. Returns the X25519 key.
    #[allow(deprecated)]
    fn legacy_garden(files: &[(&str, &str)]) -> (TempDir, age::x25519::Identity) {
        let temp = TempDir::new().unwrap();
        let tend = temp.path().join(".tend");
        std::fs::create_dir_all(&tend).unwrap();
        std::fs::write(
            tend.join("encryption.verify"),
            encrypt("tend-encryption-verification", PASS).unwrap(),
        )
        .unwrap();
        let old = age::x25519::Identity::generate();
        std::fs::write(
            tend.join(IDENTITY_FILE),
            encrypt(old.to_string().expose_secret(), PASS).unwrap(),
        )
        .unwrap();
        for (rel, content) in files {
            let path = temp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, age::encrypt(&old.to_public(), content.as_bytes()).unwrap()).unwrap();
        }
        (temp, old)
    }

    /// The serialized form of a one-block page, for planting in a garden.
    fn page_text(name: &str, block: &str) -> String {
        let mut page = Page::new(name);
        page.add_block(tend_core::Block::new(block));
        serialize_page(&page)
    }

    fn marker(root: &Path) -> PathBuf {
        root.join(".tend").join(UPGRADE_MARKER)
    }

    fn key_file(root: &Path) -> Vec<u8> {
        std::fs::read(root.join(".tend").join(IDENTITY_FILE)).unwrap()
    }

    #[tokio::test]
    async fn a_legacy_garden_does_not_open_until_its_keys_are_upgraded() {
        let (temp, _old) = legacy_garden(&[]);
        let before = key_file(temp.path());

        // The right passphrase is not enough: the garden asks for the upgrade.
        assert!(matches!(
            EncryptedFileManager::new(temp.path(), PASS.to_string()),
            Err(StorageError::UpgradeRequired)
        ));
        // A wrong passphrase is still reported as that, and nothing is written.
        let wrong = EncryptedFileManager::new(temp.path(), "wrong".to_string());
        assert!(matches!(wrong, Err(StorageError::Other(m)) if m == "Invalid passphrase"));
        let wrong = EncryptedFileManager::upgrade_keys(temp.path(), "wrong");
        assert!(matches!(wrong, Err(StorageError::Other(m)) if m == "Invalid passphrase"));
        assert_eq!(key_file(temp.path()), before);
        assert!(!marker(temp.path()).exists());

        // Upgrading adds a key and plants the marker; doing it again is a no-op.
        assert!(EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap());
        assert!(EncryptedFileManager::upgrade_pending(temp.path()));
        let after = key_file(temp.path());
        assert!(!EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap());
        assert_eq!(key_file(temp.path()), after);

        // Both keys are in the key file, the old one kept for old copies.
        let keys = unwrap_identity(&after, PASS).unwrap();
        assert!(!keys.needs_upgrade());
        assert_eq!(keys.to_text().expose_secret().lines().count(), 2);

        assert!(EncryptedFileManager::new(temp.path(), PASS.to_string()).is_ok());
    }

    #[tokio::test]
    async fn upgrade_keys_leaves_other_gardens_alone() {
        // Degenerate cases: no key file at all, and a garden already upgraded.
        let empty = TempDir::new().unwrap();
        assert!(!EncryptedFileManager::upgrade_keys(empty.path(), PASS).unwrap());
        assert!(!empty.path().join(".tend").exists());

        let (temp, _efm) = setup().await;
        let before = key_file(temp.path());
        assert!(!EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap());
        assert_eq!(key_file(temp.path()), before);
        assert!(!EncryptedFileManager::upgrade_pending(temp.path()));
    }

    #[tokio::test]
    async fn upgrade_files_rewrites_every_legacy_file_wherever_it_lives() {
        let page = format!("pages/{}.{}", encode_filename("Old Page"), ENCRYPTED_EXT);
        let files = [
            (page.as_str(), page_text("Old Page", "old secret")),
            ("journals/2025/2025_01_20.md.age", page_text("j", "old journal")),
            ("notes/Deep/Nested/Note.md.age", page_text("n", "nested")),
            (".tend/templates/t1.md.age", "template body".to_string()),
            (".tend/prefs.json.age", "{\"a\":1}".to_string()),
        ];
        let planted: Vec<(&str, &str)> = files.iter().map(|(p, c)| (*p, c.as_str())).collect();
        let (temp, _old) = legacy_garden(&planted);
        // Things the pass must not touch: git's own files, and a plain file.
        std::fs::create_dir_all(temp.path().join(".git")).unwrap();
        std::fs::write(temp.path().join(".git/packed.age"), b"git's business").unwrap();
        std::fs::write(temp.path().join("pages/plain.md"), b"- plain").unwrap();

        EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap();
        let wrapped = key_file(temp.path());
        let efm = EncryptedFileManager::new(temp.path(), PASS.to_string()).unwrap();

        let report = efm.upgrade_files().await.unwrap();
        assert_eq!(report, UpgradeReport { rewritten: files.len(), unreadable: vec![] });
        assert!(!marker(temp.path()).exists(), "a finished upgrade clears its marker");

        // Every file is post-quantum and says what it said before.
        for (rel, content) in &files {
            let data = std::fs::read(temp.path().join(rel)).unwrap();
            assert!(is_post_quantum(&data), "{rel}");
            assert_eq!(&efm.keys.decrypt(&data).unwrap(), content, "{rel}");
        }
        assert_eq!(efm.read_page("Old Page").await.unwrap().blocks.len(), 1);
        // The key file was not mistaken for a note, and nothing else moved.
        assert_eq!(key_file(temp.path()), wrapped);
        assert_eq!(std::fs::read(temp.path().join(".git/packed.age")).unwrap(), b"git's business");
        assert_eq!(std::fs::read(temp.path().join("pages/plain.md")).unwrap(), b"- plain");

        assert_eq!(efm.upgrade_files().await.unwrap(), UpgradeReport::default(), "idempotent");
    }

    #[tokio::test]
    async fn an_interrupted_upgrade_is_finished_by_the_next_pass() {
        let files = [("pages/A.md.age", "a"), ("pages/B.md.age", "b"), ("pages/C.md.age", "c")];
        let (temp, _old) = legacy_garden(&files);
        EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap();

        // The state a crash part-way through leaves behind: the marker, one
        // file already rewritten, and a stray temp file from the one in flight.
        let efm = EncryptedFileManager::new(temp.path(), PASS.to_string()).unwrap();
        let a = temp.path().join("pages/A.md.age");
        let sealed = reencrypt(&std::fs::read(&a).unwrap(), &efm.keys, None).unwrap().unwrap();
        std::fs::write(&a, sealed).unwrap();
        std::fs::write(temp.path().join("pages/B.md.tmp"), b"half a file").unwrap();
        drop(efm);
        assert!(EncryptedFileManager::upgrade_pending(temp.path()));

        // Unlocking again needs no second key upgrade, and the pass picks up
        // exactly the files that were left.
        assert!(!EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap());
        let efm = EncryptedFileManager::new(temp.path(), PASS.to_string()).unwrap();
        assert_eq!(efm.upgrade_files().await.unwrap().rewritten, 2);
        assert!(!EncryptedFileManager::upgrade_pending(temp.path()));
        for (rel, content) in &files {
            let data = std::fs::read(temp.path().join(rel)).unwrap();
            assert_eq!(&efm.keys.decrypt(&data).unwrap(), content, "{rel}");
        }
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn upgrade_files_reports_what_it_cannot_read_and_carries_on() {
        let (temp, _old) = legacy_garden(&[("pages/Good.md.age", "good")]);
        // Not ciphertext at all, and a file encrypted to somebody else's key.
        std::fs::write(temp.path().join("pages/Junk.md.age"), b"not-real-ciphertext").unwrap();
        let stranger = age::x25519::Identity::generate().to_public();
        std::fs::write(
            temp.path().join("pages/Theirs.md.age"),
            age::encrypt(&stranger, b"theirs").unwrap(),
        )
        .unwrap();
        // A symlink is never followed or rewritten, whatever it is named.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            temp.path().join("pages/Good.md.age"),
            temp.path().join("pages/Link.md.age"),
        )
        .unwrap();

        EncryptedFileManager::upgrade_keys(temp.path(), PASS).unwrap();
        let efm = EncryptedFileManager::new(temp.path(), PASS.to_string()).unwrap();
        let report = efm.upgrade_files().await.unwrap();

        assert_eq!(
            report,
            UpgradeReport {
                rewritten: 1,
                unreadable: vec!["pages/Junk.md.age".into(), "pages/Theirs.md.age".into()],
            }
        );
        assert_eq!(
            std::fs::read(temp.path().join("pages/Junk.md.age")).unwrap(),
            b"not-real-ciphertext",
            "an unreadable file is left exactly as it was"
        );
        // Unreadable files cannot be upgraded by trying again, so they do not
        // hold the garden in the "upgrade pending" state.
        assert!(!EncryptedFileManager::upgrade_pending(temp.path()));
    }

    #[tokio::test]
    async fn test_encrypted_write_and_read_page() {
        let (_temp_dir, efm) = setup().await;

        let mut page = Page::new("Secret Page");
        let block = tend_core::Block::new("Top secret content!");
        page.add_block(block);

        efm.write_page(&page).await.unwrap();

        let read_page = efm.read_page("Secret Page").await.unwrap();
        assert_eq!(read_page.name, "Secret Page");
        assert_eq!(read_page.blocks.len(), 1);
    }

    #[tokio::test]
    async fn test_encrypted_journal() {
        let (_temp_dir, efm) = setup().await;

        let date = NaiveDate::from_ymd_opt(2025, 1, 20).unwrap();
        let mut page = Page::new_journal(date);
        let block = tend_core::Block::new("Encrypted journal entry");
        page.add_block(block);

        efm.write_page(&page).await.unwrap();

        let read_page = efm.read_journal(date).await.unwrap();
        assert!(read_page.is_journal);
        assert_eq!(read_page.journal_date, Some(date));
    }

    #[tokio::test]
    async fn test_list_encrypted_pages() {
        let (_temp_dir, efm) = setup().await;

        for name in ["Page A", "Page B", "Page C"] {
            let mut page = Page::new(name);
            page.add_block(tend_core::Block::new("Content"));
            efm.write_page(&page).await.unwrap();
        }

        let pages = efm.list_pages().await.unwrap();
        assert_eq!(pages.len(), 3);
    }
}
