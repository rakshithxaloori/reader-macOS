//! The storage owner shared by every writer using the same native data directory.
//!
//! The library has no size limit. Reservations still record in-flight work and
//! bound each job to its declared size, and the disposable article cache keeps
//! its own LRU bound. The only fixed budget is the app bundle, checked when it
//! is packaged and by `storage-audit`.
//!
//! Saved local copies are the exception to disposable bodies: an article the
//! reader explicitly keeps is stored under `saved-copies` in the same format,
//! never expires or gets evicted, and is removed only on request or deletion.
//!
//! Reservations use locked files. A crashed process releases its lock, allowing
//! the next writer to reclaim its claim without relying on PID reuse or clocks.
use crate::domain::CopyStatus;
use anyhow::{Context, Result, ensure};
use clap::Parser;
use fs2::FileExt;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// The app bundle must stay strictly below this size.
pub const APP_BUNDLE_LIMIT_BYTES: u64 = 50_000_000;
pub const CACHE_BYTES: u64 = 20_000_000;
/// Images stay below 5 MB; a saved PDF link keeps its exact bytes.
fn media_limit(mime_type: &str) -> u64 {
    if mime_type == "application/pdf" {
        crate::network::MAX_PDF as u64
    } else {
        5_242_880
    }
}
pub const DEFAULT_BUNDLE_BYTES: u64 = 45_000_000;
const INDEX_LIMIT: u64 = 2_000_000;
const TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
/// Per-article generations kept before they fold into `Index::floor`. Each
/// costs about 41 index bytes, so this stays far below `INDEX_LIMIT`.
const GENERATION_LIMIT: usize = 10_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedMedia {
    pub id: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedArticle {
    pub html: String,
    pub media: Vec<CachedMedia>,
    pub status: CopyStatus,
    pub error: Option<String>,
    pub word_count: u32,
    pub fetched_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Usage {
    pub managed_bytes: u64,
    pub bundle_bytes: u64,
    pub reserved_bytes: u64,
    pub cache_bytes: u64,
}
impl Usage {
    pub fn total_bytes(&self) -> u64 {
        self.managed_bytes.saturating_add(self.bundle_bytes)
    }
}
#[derive(Clone, Debug)]
pub struct Storage {
    root: PathBuf,
}
#[derive(Serialize, Deserialize)]
struct Claim {
    bytes: u64,
    kind: String,
}
#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    clock: i64,
    entries: BTreeMap<String, Entry>,
    generations: BTreeMap<String, u64>,
    /// The generation of every article absent from `generations`. Raising it
    /// folds the map away without ever lowering any article's generation.
    #[serde(default)]
    floor: u64,
}
impl Index {
    fn generation(&self, article_id: &str) -> u64 {
        self.generations
            .get(article_id)
            .copied()
            .unwrap_or(self.floor)
            .max(self.floor)
    }
}
#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    bytes: u64,
    touched_at: i64,
    expires_at: i64,
}
#[derive(Serialize, Deserialize)]
struct DiskArticle {
    html: String,
    media: Vec<DiskMedia>,
    status: CopyStatus,
    error: Option<String>,
    word_count: u32,
    fetched_at: String,
}
#[derive(Serialize, Deserialize)]
struct DiskMedia {
    id: String,
    mime_type: String,
    path: String,
    sha256: String,
}

fn read_cached(directory: &Path) -> Result<CachedArticle> {
    ensure!(
        fs::symlink_metadata(directory)?.file_type().is_dir(),
        "Cached articles must be regular directories"
    );
    ensure!(
        measured_bytes(directory)? <= CACHE_BYTES,
        "Cached directory exceeds its bound"
    );
    let metadata = directory.join("article.json");
    ensure!(
        fs::symlink_metadata(&metadata)?.file_type().is_file(),
        "Invalid cached article metadata"
    );
    ensure!(
        fs::metadata(&metadata)?.len() <= CACHE_BYTES,
        "Cached metadata exceeds bound"
    );
    let disk: DiskArticle = serde_json::from_slice(&fs::read(metadata)?)?;
    let mut media = Vec::new();
    let mut read_bytes = disk.html.len() as u64;
    for value in disk.media {
        ensure!(
            value.path.bytes().all(|b| b.is_ascii_digit()) && !value.path.is_empty(),
            "Invalid cached media path"
        );
        let path = directory.join(value.path);
        ensure!(
            fs::symlink_metadata(&path)?.file_type().is_file()
                && fs::metadata(&path)?.len() <= media_limit(&value.mime_type),
            "Invalid cached image"
        );
        read_bytes = read_bytes.saturating_add(fs::metadata(&path)?.len());
        ensure!(
            read_bytes <= CACHE_BYTES,
            "Cached article exceeds its memory bound"
        );
        let bytes = fs::read(path)?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == value.sha256,
            "Corrupt cached image checksum"
        );
        media.push(CachedMedia {
            id: value.id,
            mime_type: value.mime_type,
            bytes,
        });
    }
    Ok(CachedArticle {
        html: disk.html,
        media,
        status: disk.status,
        error: disk.error,
        word_count: disk.word_count,
        fetched_at: disk.fetched_at,
    })
}

/// Write a complete article directory in the cache's on-disk format.
fn write_article(directory: &Path, article: &CachedArticle) -> Result<()> {
    let mut disk = DiskArticle {
        html: article.html.clone(),
        media: Vec::new(),
        status: article.status,
        error: article.error.clone(),
        word_count: article.word_count,
        fetched_at: article.fetched_at.clone(),
    };
    let mut bytes = article.html.len() as u64;
    for (number, media) in article.media.iter().enumerate() {
        ensure!(media.bytes.len() <= 5_242_880, "Saved image exceeds 5 MB");
        bytes = bytes.saturating_add(media.bytes.len() as u64);
        ensure!(bytes <= CACHE_BYTES, "Saved article exceeds its bound");
        let mut file = private_file(&directory.join(number.to_string()))?;
        file.set_len(0)?;
        file.write_all(&media.bytes)?;
        file.sync_all()?;
        disk.media.push(DiskMedia {
            id: media.id.clone(),
            mime_type: media.mime_type.clone(),
            path: number.to_string(),
            sha256: format!("{:x}", Sha256::digest(&media.bytes)),
        });
    }
    let mut file = private_file(&directory.join("article.json"))?;
    file.set_len(0)?;
    file.write_all(&serde_json::to_vec(&disk)?)?;
    file.flush()?;
    file.sync_all()?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

pub struct Reservation {
    storage: Storage,
    path: PathBuf,
    file: File,
    bytes: u64,
}
impl Reservation {
    /// Check that growing work stays within the size it declared.
    pub fn check(&self, actual_bytes: u64) -> Result<()> {
        ensure!(
            actual_bytes <= self.bytes,
            "Work exceeded its storage reservation"
        );
        Ok(())
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn finish(self) -> Result<()> {
        self.check(self.bytes)
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        // Removing a live, locked claim is safe under the global quota lock.
        if let Ok(_guard) = self.storage.lock() {
            let _ = fs::remove_file(&self.path);
        }
        let _ = FileExt::unlock(&self.file);
    }
}

fn regular_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.file_type().is_dir(),
            "Storage must use regular directories"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir_all(path)?,
        Err(error) => return Err(error.into()),
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
fn private_file(path: &Path) -> Result<File> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            metadata.file_type().is_file(),
            "Storage files must never be symlinks"
        );
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?)
}
pub fn database_path(connection: &Connection) -> Result<Option<PathBuf>> {
    let path: String = connection.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        [],
        |r| r.get(0),
    )?;
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}
pub fn measured_bytes(path: &Path) -> Result<u64> {
    match fs::symlink_metadata(path) {
        Ok(_) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    }
    let mut bytes = 0u64;
    for entry in walkdir::WalkDir::new(path).follow_links(false) {
        let entry = entry?;
        ensure!(
            !entry.file_type().is_symlink(),
            "Managed storage contains a symlink"
        );
        if entry.file_type().is_file() {
            let metadata = entry.metadata()?;
            let occupied = metadata.len().max(metadata.blocks().saturating_mul(512));
            bytes = bytes
                .checked_add(occupied)
                .context("Storage byte count overflow")?;
        }
    }
    Ok(bytes)
}

/// Read-only accounting of actual allocated files. This command does not
/// initialize storage, evict cache entries, or reclaim stale reservations.
#[derive(Debug, Serialize)]
pub struct Audit {
    pub data_root: PathBuf,
    pub bundle: PathBuf,
    pub bundle_bytes: u64,
    pub managed_bytes: u64,
    pub total_bytes: u64,
    pub bundle_limit_bytes: u64,
    pub bundle_below_limit: bool,
    pub managed_breakdown: BTreeMap<String, u64>,
}

pub fn audit(root: &Path, bundle: &Path) -> Result<Audit> {
    ensure!(
        root.is_absolute() && bundle.is_absolute(),
        "Storage audit requires absolute data and bundle paths"
    );
    ensure!(
        fs::symlink_metadata(root)?.file_type().is_dir(),
        "Storage audit requires an existing regular data directory"
    );
    let root = root.canonicalize()?;
    let bundle_metadata = fs::symlink_metadata(bundle)?;
    ensure!(
        bundle_metadata.is_dir() || bundle_metadata.is_file(),
        "Storage audit requires an existing regular bundle"
    );
    let bundle = bundle.canonicalize()?;
    ensure!(
        !bundle.starts_with(&root) && !root.starts_with(&bundle),
        "App bundle and managed data must have separate accounting roots"
    );
    let mut managed_breakdown = BTreeMap::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        managed_breakdown.insert(
            entry.file_name().to_string_lossy().into_owned(),
            measured_bytes(&entry.path())?,
        );
    }
    let managed_bytes = managed_breakdown.values().try_fold(0u64, |sum, bytes| {
        sum.checked_add(*bytes)
            .context("Storage byte count overflow")
    })?;
    let bundle_bytes = measured_bytes(&bundle)?;
    let total_bytes = managed_bytes
        .checked_add(bundle_bytes)
        .context("Storage byte count overflow")?;
    Ok(Audit {
        data_root: root,
        bundle,
        bundle_bytes,
        managed_bytes,
        total_bytes,
        bundle_limit_bytes: APP_BUNDLE_LIMIT_BYTES,
        bundle_below_limit: bundle_bytes < APP_BUNDLE_LIMIT_BYTES,
        managed_breakdown,
    })
}

pub fn audit_cli(args: &[String]) -> Result<()> {
    #[derive(Parser)]
    struct Options {
        #[arg(long)]
        data_root: PathBuf,
        #[arg(long)]
        bundle: PathBuf,
    }
    let options = Options::try_parse_from(
        std::iter::once("storage-audit".to_owned()).chain(args.iter().cloned()),
    )?;
    let report = audit(&options.data_root, &options.bundle)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    ensure!(
        report.bundle_below_limit,
        "The app bundle is not below 50 MB"
    );
    Ok(())
}

fn bytes_in(path: &Path) -> Result<u64> {
    measured_bytes(path)
}
fn key(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))
}

impl Storage {
    pub fn new(root: impl AsRef<Path>, bundle_bytes: u64) -> Result<Self> {
        let root = root.as_ref();
        ensure!(root.is_absolute(), "Managed storage path must be absolute");
        regular_directory(root)?;
        let value = Self {
            root: root.to_path_buf(),
        };
        regular_directory(&value.cache())?;
        regular_directory(&value.saved())?;
        regular_directory(&value.claims())?;
        let _guard = value.lock()?;
        if !value.root.join("storage-policy.json").exists() {
            value.write_json(&value.root.join("storage-policy.json"), &bundle_bytes)?;
        }
        value.recover_locked()?;
        Ok(value)
    }
    pub fn for_database(connection: &Connection) -> Result<Self> {
        let path =
            database_path(connection)?.context("In-memory databases have no disk storage owner")?;
        Self::new(
            path.parent().context("Database parent missing")?,
            DEFAULT_BUNDLE_BYTES,
        )
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn cache(&self) -> PathBuf {
        self.root.join("article-cache")
    }
    fn saved(&self) -> PathBuf {
        self.root.join("saved-copies")
    }
    fn saved_directory(&self, article_id: &str) -> PathBuf {
        self.saved().join(key(article_id))
    }
    fn claims(&self) -> PathBuf {
        self.root.join("storage-reservations")
    }
    fn index_path(&self) -> PathBuf {
        self.root.join("article-cache-index.json")
    }
    fn lock(&self) -> Result<File> {
        let file = private_file(&self.root.join("storage.lock"))?;
        file.lock_exclusive()?;
        Ok(file)
    }
    fn write_json(&self, path: &Path, value: &impl Serialize) -> Result<()> {
        let temp = path.with_extension("pending");
        let mut file = private_file(&temp)?;
        file.set_len(0)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(temp, path)?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    fn read_index(&self) -> Result<Index> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(Index::default());
        }
        ensure!(
            fs::symlink_metadata(&path)?.file_type().is_file(),
            "Cache index must be a regular file"
        );
        ensure!(
            fs::metadata(&path)?.len() <= INDEX_LIMIT,
            "Cache index exceeds its bound"
        );
        let mut value: Index = serde_json::from_slice(&fs::read(path)?)?;
        for entry in value.entries.values() {
            ensure!(
                entry.path.len() == 64 && entry.path.bytes().all(|v| v.is_ascii_hexdigit()),
                "Invalid cache path"
            );
        }
        value.clock = value.clock.max(
            value
                .entries
                .values()
                .map(|e| e.touched_at)
                .max()
                .unwrap_or(0),
        );
        Ok(value)
    }
    fn save_index(&self, index: &Index) -> Result<()> {
        ensure!(
            serde_json::to_vec(index)?.len() as u64 <= INDEX_LIMIT,
            "Cache index exceeds its bound"
        );
        self.write_json(&self.index_path(), index)
    }
    fn claimed_locked(&self) -> Result<u64> {
        let mut total = 0u64;
        for entry in fs::read_dir(self.claims())? {
            let path = entry?.path();
            let file = private_file(&path)?;
            match file.try_lock_exclusive() {
                Ok(()) => {
                    fs::remove_file(path)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    ensure!(
                        file.metadata()?.len() <= 4096,
                        "Invalid storage reservation"
                    );
                    let mut bytes = Vec::new();
                    (&file).read_to_end(&mut bytes)?;
                    let claim: Claim = serde_json::from_slice(&bytes)?;
                    total = total
                        .checked_add(claim.bytes)
                        .context("Reservation overflow")?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(total)
    }
    fn snapshot_locked(&self) -> Result<Usage> {
        let reserved_bytes = self.claimed_locked()?;
        let bundle_bytes =
            serde_json::from_slice(&fs::read(self.root.join("storage-policy.json"))?)?;
        Ok(Usage {
            managed_bytes: bytes_in(&self.root)?,
            bundle_bytes,
            reserved_bytes,
            cache_bytes: bytes_in(&self.cache())?,
        })
    }
    pub fn snapshot(&self) -> Result<Usage> {
        let _guard = self.lock()?;
        self.snapshot_locked()
    }
    /// Record the measured installed bundle size for reporting.
    pub fn set_bundle_bytes(&self, bytes: u64) -> Result<()> {
        let _guard = self.lock()?;
        let path = self.root.join("storage-policy.json");
        // Every launch measures the bundle; an unchanged size is not rewritten
        // (a durable write is two full flushes on macOS).
        if fs::read(&path)
            .ok()
            .and_then(|current| serde_json::from_slice::<u64>(&current).ok())
            == Some(bytes)
        {
            return Ok(());
        }
        self.write_json(&path, &bytes)
    }
    fn remove_entry(&self, index: &mut Index, id: &str) -> Result<()> {
        if let Some(entry) = index.entries.remove(id) {
            let path = self.cache().join(entry.path);
            if path.exists() {
                fs::remove_dir_all(path)?;
            }
        }
        Ok(())
    }
    fn recover_locked(&self) -> Result<()> {
        self.claimed_locked()?;
        let mut index = self.read_index()?;
        let now = chrono::Utc::now().timestamp();
        let expired: Vec<_> = index
            .entries
            .iter()
            .filter(|(_, e)| e.expires_at <= now || !self.cache().join(&e.path).is_dir())
            .map(|(id, _)| id.clone())
            .collect();
        let changed = !expired.is_empty();
        for id in expired {
            self.remove_entry(&mut index, &id)?;
        }
        // Atomic cache directories are named by digest; incomplete writes are
        // unindexed and can always be removed after taking the quota lock.
        let indexed: std::collections::HashSet<_> =
            index.entries.values().map(|e| e.path.as_str()).collect();
        for entry in fs::read_dir(self.cache())? {
            let entry = entry?;
            let path = entry.path();
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|name| indexed.contains(name))
            {
                ensure!(
                    fs::symlink_metadata(&path)?.file_type().is_dir(),
                    "Invalid orphan cache entry"
                );
                fs::remove_dir_all(path)?;
            }
        }
        // Every owner constructs a Storage, so an unchanged index is not
        // rewritten: each durable save costs two full fsyncs on macOS.
        if changed {
            self.save_index(&index)?;
        }
        // Saved copies publish by renaming a complete hidden directory, so a
        // hidden leftover is an interrupted write. A `.previous` copy whose
        // replacement never landed is the user's copy and goes back in place.
        for entry in fs::read_dir(self.saved())? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                ensure!(
                    entry.file_type()?.is_dir(),
                    "Invalid interrupted saved copy"
                );
                self.restore_or_remove_saved(&entry.path(), &name)?;
            }
        }
        Ok(())
    }
    fn restore_or_remove_saved(&self, path: &Path, name: &str) -> Result<()> {
        let original = name
            .strip_prefix('.')
            .and_then(|n| n.strip_suffix(".previous"))
            .filter(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|n| self.saved().join(n));
        match original {
            Some(target) if fs::symlink_metadata(&target).is_err() => {
                fs::rename(path, &target)?;
            }
            _ => fs::remove_dir_all(path)?,
        }
        File::open(self.saved())?.sync_all()?;
        Ok(())
    }
    pub fn require(&self, bytes: u64) -> Result<Reservation> {
        self.reserve("work", bytes)
    }
    /// Record in-flight work. The library has no size limit, so this never
    /// refuses work for lack of budget.
    pub fn reserve(&self, kind: &str, bytes: u64) -> Result<Reservation> {
        let _guard = self.lock()?;
        let path = self.claims().join(uuid::Uuid::new_v4().to_string());
        let mut file = private_file(&path)?;
        file.lock_exclusive()?;
        // A claim lives only while its holder's lock does: recovery deletes any
        // claim it can lock, so flushing one to disk (a full flush per library
        // write on macOS) protects nothing. Readers see it under the quota lock.
        file.write_all(&serde_json::to_vec(&Claim {
            bytes,
            kind: kind.chars().take(80).collect(),
        })?)?;
        Ok(Reservation {
            storage: self.clone(),
            path,
            file,
            bytes,
        })
    }
    pub fn cache_generation(&self, article_id: &str) -> Result<u64> {
        let _guard = self.lock()?;
        Ok(self.read_index()?.generation(article_id))
    }
    /// Reclaim disposable payloads before reserving complete magazine work.
    pub fn clear_cache(&self) -> Result<()> {
        let _guard = self.lock()?;
        let mut index = self.read_index()?;
        let ids: Vec<_> = index.entries.keys().cloned().collect();
        for id in ids {
            self.remove_entry(&mut index, &id)?;
        }
        self.save_index(&index)
    }
    pub fn invalidate(&self, article_id: &str) -> Result<u64> {
        Ok(self.invalidate_many(&[article_id])?[0])
    }
    /// Invalidate several entries under one lock and one index save, so
    /// archiving a batch costs one durable write rather than one per article.
    pub fn invalidate_many(&self, article_ids: &[&str]) -> Result<Vec<u64>> {
        let _guard = self.lock()?;
        let mut index = self.read_index()?;
        let mut generations = Vec::with_capacity(article_ids.len());
        for &article_id in article_ids {
            self.remove_entry(&mut index, article_id)?;
            let next = index
                .generation(article_id)
                .checked_add(1)
                .context("Cache generation overflow")?;
            index.generations.insert(article_id.to_owned(), next);
            generations.push(next);
            // Generations only fence downloads that began before an invalidation.
            // Folding them into one floor at or above every one of them keeps the
            // index bounded; at worst an unrelated in-flight download is not cached.
            if index.generations.len() > GENERATION_LIMIT {
                index.floor = index
                    .generations
                    .values()
                    .copied()
                    .fold(index.floor, u64::max);
                index.generations.clear();
            }
        }
        self.save_index(&index)?;
        Ok(generations)
    }
    pub fn cache_get(&self, article_id: &str) -> Result<Option<CachedArticle>> {
        Ok(self.cache_get_many(&[article_id])?.pop().flatten())
    }
    /// Read several entries under one lock and one index save, so a list of
    /// publication icons costs one durable write rather than one per icon.
    pub fn cache_get_many(&self, article_ids: &[&str]) -> Result<Vec<Option<CachedArticle>>> {
        let _guard = self.lock()?;
        let mut index = self.read_index()?;
        let now = chrono::Utc::now().timestamp();
        let mut changed = false;
        let mut copies = Vec::with_capacity(article_ids.len());
        for &article_id in article_ids {
            index.clock = index
                .clock
                .checked_add(1)
                .context("Cache access clock overflow")?;
            let Some(entry) = index.entries.get(article_id) else {
                copies.push(None);
                continue;
            };
            let directory = self.cache().join(&entry.path);
            // Cached copies are disposable. An expired entry, a damaged image
            // or a partial directory is a miss, preserving quality and state.
            let copy = if entry.expires_at <= now || !directory.is_dir() {
                None
            } else {
                ensure!(entry.bytes <= CACHE_BYTES, "Cache entry exceeds bound");
                read_cached(&directory).ok()
            };
            changed = true;
            match copy {
                Some(copy) => {
                    let clock = index.clock;
                    if let Some(entry) = index.entries.get_mut(article_id) {
                        entry.touched_at = clock;
                    }
                    copies.push(Some(copy));
                }
                None => {
                    self.remove_entry(&mut index, article_id)?;
                    copies.push(None);
                }
            }
        }
        if changed {
            self.save_index(&index)?;
        }
        Ok(copies)
    }
    pub fn cache_put(
        &self,
        article_id: &str,
        epoch: u64,
        archived: bool,
        article: CachedArticle,
    ) -> Result<bool> {
        if archived {
            return Ok(false);
        }
        let _guard = self.lock()?;
        let mut index = self.read_index()?;
        if index.generation(article_id) != epoch {
            return Ok(false);
        }
        let mut disk = DiskArticle {
            html: article.html,
            media: Vec::new(),
            status: article.status,
            error: article.error,
            word_count: article.word_count,
            fetched_at: article.fetched_at,
        };
        let mut bytes = 0u64;
        for (number, media) in article.media.iter().enumerate() {
            ensure!(
                media.bytes.len() as u64 <= media_limit(&media.mime_type),
                "Cached media exceeds its size limit"
            );
            bytes = bytes
                .checked_add(media.bytes.len() as u64)
                .context("Cache bytes overflow")?;
            disk.media.push(DiskMedia {
                id: media.id.clone(),
                mime_type: media.mime_type.clone(),
                path: number.to_string(),
                sha256: format!("{:x}", Sha256::digest(&media.bytes)),
            });
        }
        let metadata = serde_json::to_vec(&disk)?;
        bytes = bytes
            .checked_add(metadata.len() as u64)
            .context("Cache bytes overflow")?;
        let occupied_bound = bytes.saturating_add(
            (article.media.len() as u64)
                .saturating_add(1)
                .saturating_mul(4096),
        );
        if occupied_bound > CACHE_BYTES {
            return Ok(false);
        }
        self.remove_entry(&mut index, article_id)?;
        let mut order: Vec<_> = index
            .entries
            .iter()
            .map(|(id, e)| (e.touched_at, id.clone()))
            .collect();
        order.sort();
        for (_, id) in order {
            if bytes_in(&self.cache())?.saturating_add(occupied_bound) <= CACHE_BYTES {
                break;
            }
            self.remove_entry(&mut index, &id)?;
        }
        let name = key(article_id);
        let directory = self.cache().join(&name);
        if directory.exists() {
            ensure!(
                fs::symlink_metadata(&directory)?.file_type().is_dir(),
                "Invalid interrupted cache directory"
            );
            fs::remove_dir_all(&directory)?;
        }
        regular_directory(&directory)?;
        // The lock prevents readers seeing partially written directories; an
        // interrupted directory remains unindexed and is reclaimed on restart.
        for (number, media) in article.media.iter().enumerate() {
            let mut file = private_file(&directory.join(number.to_string()))?;
            file.set_len(0)?;
            file.write_all(&media.bytes)?;
            file.sync_all()?;
        }
        let mut file = private_file(&directory.join("article.json"))?;
        file.set_len(0)?;
        file.write_all(&metadata)?;
        file.sync_all()?;
        let now = chrono::Utc::now().timestamp();
        index.clock = index
            .clock
            .checked_add(1)
            .context("Cache access clock overflow")?;
        index.entries.insert(
            article_id.to_owned(),
            Entry {
                path: name,
                bytes,
                touched_at: index.clock,
                expires_at: now + TTL_SECONDS,
            },
        );
        self.save_index(&index)?;
        Ok(true)
    }
    /// Whether the reader kept a permanent local copy of this article.
    pub fn has_saved(&self, article_id: &str) -> Result<bool> {
        let _guard = self.lock()?;
        Ok(self.saved_directory(article_id).is_dir())
    }
    /// Read a saved local copy. Unlike the cache, a damaged copy is an error
    /// rather than a silent miss, so the reader never loses it unnoticed.
    pub fn saved_get(&self, article_id: &str) -> Result<Option<CachedArticle>> {
        let _guard = self.lock()?;
        let directory = self.saved_directory(article_id);
        match fs::symlink_metadata(&directory) {
            Ok(_) => read_cached(&directory)
                .map(Some)
                .context("The saved local copy could not be read"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    /// Keep a permanent local copy, replacing any earlier one atomically.
    pub fn saved_put(&self, article_id: &str, article: &CachedArticle) -> Result<()> {
        let _guard = self.lock()?;
        let name = key(article_id);
        let staging = self.saved().join(format!(".{name}.pending"));
        if fs::symlink_metadata(&staging).is_ok() {
            fs::remove_dir_all(&staging)?;
        }
        regular_directory(&staging)?;
        let result = (|| -> Result<()> {
            write_article(&staging, article)?;
            let target = self.saved().join(&name);
            let previous = self.saved().join(format!(".{name}.previous"));
            if fs::symlink_metadata(&target).is_ok() {
                fs::rename(&target, &previous)?;
            }
            fs::rename(&staging, &target)?;
            File::open(self.saved())?.sync_all()?;
            if fs::symlink_metadata(&previous).is_ok() {
                fs::remove_dir_all(&previous)?;
            }
            Ok(())
        })();
        if result.is_err() {
            if fs::symlink_metadata(&staging).is_ok() {
                let _ = fs::remove_dir_all(&staging);
            }
            // Put the earlier copy back if its replacement never landed.
            let previous = self.saved().join(format!(".{name}.previous"));
            if fs::symlink_metadata(&previous).is_ok() {
                let _ = self.restore_or_remove_saved(&previous, &format!(".{name}.previous"));
            }
        }
        result
    }
    /// Remove a saved local copy. Returns whether one existed.
    pub fn saved_remove(&self, article_id: &str) -> Result<bool> {
        let _guard = self.lock()?;
        let directory = self.saved_directory(article_id);
        if fs::symlink_metadata(&directory).is_err() {
            return Ok(false);
        }
        fs::remove_dir_all(directory)?;
        File::open(self.saved())?.sync_all()?;
        Ok(true)
    }
}
