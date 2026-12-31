//! SQLite functions matching Reading List Web's retained schema.
use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};
use rusqlite::{Connection, OpenFlags, functions::FunctionFlags};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::OnceLock, time::Duration};

/// The single local owner row required by the imported schema.
pub const OWNER: &str = "00000000-0000-4000-8000-000000000001";

pub fn register(connection: &Connection) -> rusqlite::Result<()> {
    let deterministic = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection.create_scalar_function("now", 0, FunctionFlags::SQLITE_UTF8, |_| {
        Ok(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true))
    })?;
    connection.create_scalar_function("md5", 1, deterministic, |ctx| {
        Ok(format!(
            "{:x}",
            Md5::digest(ctx.get::<String>(0)?.as_bytes())
        ))
    })?;
    connection.create_scalar_function("strip_html", 1, deterministic, |ctx| {
        let value = ctx.get::<String>(0)?;
        // Same literal <...> replacement as the web schema, including multiline tags.
        static TAGS: OnceLock<regex::Regex> = OnceLock::new();
        Ok(TAGS
            .get_or_init(|| regex::Regex::new("<[^>]*>").expect("constant pattern"))
            .replace_all(&value, " ")
            .into_owned())
    })?;
    connection.create_scalar_function("regexp", 2, deterministic, |ctx| {
        let pattern = ctx.get::<String>(0)?;
        let value = ctx.get::<String>(1)?;
        let regex = regex::Regex::new(&pattern)
            .map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
        Ok(i32::from(regex.is_match(&value)))
    })?;
    connection.create_scalar_function("publication_hostname", 1, deterministic, |ctx| {
        let host = url::Url::parse(&ctx.get::<String>(0)?)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_default();
        Ok(host.strip_prefix("www.").unwrap_or(&host).to_owned())
    })?;
    connection.create_scalar_function("date_add", -1, FunctionFlags::SQLITE_UTF8, |ctx| {
        let time = ctx.get::<String>(0)?;
        let amount = ctx.get::<f64>(1)?;
        let unit = if ctx.len() >= 3 {
            ctx.get::<String>(2)?
        } else {
            "seconds".into()
        };
        let factor = match unit.as_str() {
            "second" | "seconds" => 1000.,
            "minute" | "minutes" => 60_000.,
            "hour" | "hours" => 3_600_000.,
            "day" | "days" => 86_400_000.,
            _ => {
                return Err(rusqlite::Error::UserFunctionError(
                    "Unsupported SQLite date interval".into(),
                ));
            }
        };
        let value = DateTime::parse_from_rfc3339(&time)
            .map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
        let delta = (amount * factor) as i64;
        let value = value
            .checked_add_signed(chrono::Duration::milliseconds(delta))
            .ok_or_else(|| rusqlite::Error::UserFunctionError("SQLite date overflow".into()))?;
        Ok(value
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true))
    })?;
    Ok(())
}

pub fn open_read_only(path: &Path) -> anyhow::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    register(&connection)?;
    connection.busy_timeout(Duration::from_secs(10))?;
    connection.execute_batch("PRAGMA query_only=ON; PRAGMA foreign_keys=ON;")?;
    Ok(connection)
}

pub fn open(path: &Path) -> anyhow::Result<Connection> {
    anyhow::ensure!(path.is_absolute(), "Native database path must be absolute");
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Native database requires a parent directory"))?;
    if parent.exists() {
        let metadata = fs::symlink_metadata(parent)?;
        anyhow::ensure!(
            metadata.file_type().is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "Native database parent must be a private regular directory"
        );
    } else {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => anyhow::ensure!(
            metadata.file_type().is_file(),
            "Native database must be a regular file, never a symlink"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let connection = Connection::open(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    register(&connection)?;
    connection.busy_timeout(Duration::from_secs(10))?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA recursive_triggers=OFF;")?;
    if is_lean(&connection)? {
        configure_lean(&connection)?;
    }
    Ok(connection)
}

/// Initialize the baseline atomically and version native migrations separately.
/// Imported web migrations, library rows and finalized triggers stay intact.
pub fn initialize(connection: &Connection) -> anyhow::Result<()> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)?;
    let exists: i64 = transaction.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='articles'",
        [],
        |row| row.get(0),
    )?;
    if exists == 0 {
        transaction.execute_batch(include_str!("../schema/web-001.sql"))?;
        transaction.execute(
            "INSERT INTO users(id,email) VALUES(?1,'local@reading-list.invalid')",
            [OWNER],
        )?;
    }
    transaction.execute_batch("CREATE TABLE IF NOT EXISTS native_schema_migrations(version INTEGER PRIMARY KEY CHECK(version>0), applied_at TEXT NOT NULL DEFAULT(now())); INSERT OR IGNORE INTO native_schema_migrations(version) VALUES(1);")?;
    // Native migration 3: favorites are a nullable timestamp, independent of
    // read/archive state. Existing rows start unfavorited.
    let favorites: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_schema_migrations WHERE version=3)",
        [],
        |row| row.get(0),
    )?;
    if !favorites {
        transaction.execute_batch("ALTER TABLE articles ADD COLUMN favorited_at TEXT; INSERT INTO native_schema_migrations(version) VALUES(3);")?;
    }
    // Native migration 4: a chosen triage shelf, and a PDF's page count for
    // routing by length. NULL shelves are routed by word count and pages.
    let shelves: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_schema_migrations WHERE version=4)",
        [],
        |row| row.get(0),
    )?;
    if !shelves {
        transaction.execute_batch("ALTER TABLE articles ADD COLUMN shelf TEXT CHECK(shelf IN ('next','quick','deep','library')); ALTER TABLE articles ADD COLUMN pdf_pages INTEGER CHECK(pdf_pages>0); INSERT INTO native_schema_migrations(version) VALUES(4);")?;
    }
    // Native migration 5: when the reader last acted on an article (opened,
    // read, archived, restored, shelved or favorited it). NULL means never;
    // the Inbox sweep then falls back to the saved and read times.
    let touched: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_schema_migrations WHERE version=5)",
        [],
        |row| row.get(0),
    )?;
    if !touched {
        transaction.execute_batch("ALTER TABLE articles ADD COLUMN touched_at TEXT; INSERT INTO native_schema_migrations(version) VALUES(5);")?;
    }
    // Native migration 6: the Library shelf is gone. Its articles move to the
    // Archive, keeping their read state, so Serendipity still finds them.
    let no_library: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_schema_migrations WHERE version=6)",
        [],
        |row| row.get(0),
    )?;
    if !no_library {
        transaction.execute_batch("UPDATE articles SET archived_at=COALESCE(archived_at,now()),shelf=NULL WHERE shelf='library'; INSERT INTO native_schema_migrations(version) VALUES(6);")?;
    }
    // Native migration 7: magazines left Reader in 0.3.16. Drop their tables
    // (stored PDFs included) and every trigger on them, children first so
    // foreign keys never block a drop.
    let no_magazines: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_schema_migrations WHERE version=7)",
        [],
        |row| row.get(0),
    )?;
    if !no_magazines {
        drop_magazine_tables(&transaction)?;
        transaction.execute_batch("INSERT INTO native_schema_migrations(version) VALUES(7);")?;
    }
    transaction.commit()?;
    if is_lean(connection)? {
        configure_lean(connection)?;
    }
    Ok(())
}

/// Every table the removed magazines feature owned, children before parents.
pub const MAGAZINE_TABLES: [&str; 19] = [
    "native_magazine_acquisitions",
    "native_magazine_jobs",
    "native_magazine_media",
    "native_magazine_proofs",
    "native_magazine_source_repairs",
    "native_viewer_editions",
    "native_viewer_provenance",
    "native_pdf_exports",
    "magazine_cover_requests",
    "magazine_articles",
    "magazine_artwork",
    "magazine_covers",
    "magazine_origins",
    "magazine_pdfs",
    "magazine_production",
    "magazines",
    "magazine_exclusions",
    "magazine_publication_exclusions",
    "magazine_policy_imports",
];

fn drop_magazine_tables(connection: &Connection) -> anyhow::Result<()> {
    for table in MAGAZINE_TABLES {
        let triggers: Vec<String> = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type='trigger' AND tbl_name=?1")?
            .query_map([table], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for trigger in triggers {
            connection.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS \"{}\";",
                trigger.replace('"', "\"\"")
            ))?;
        }
    }
    for table in MAGAZINE_TABLES {
        connection.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))?;
    }
    // A trigger or view elsewhere that still names a dropped table would fail
    // on its next use. Refuse the migration (it rolls back) rather than leave one.
    let dangling: Vec<String> = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type IN ('trigger','view') AND (sql LIKE '%magazine%' OR sql LIKE '%native_viewer_%' OR sql LIKE '%native_pdf_exports%')")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    anyhow::ensure!(
        dangling.is_empty(),
        "Magazine removal left schema objects that use dropped tables: {}",
        dangling.join(", ")
    );
    Ok(())
}

pub fn is_lean(connection: &Connection) -> anyhow::Result<bool> {
    let exists: i64 = connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='native_storage_policy'",
        [],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_storage_policy WHERE id=1 AND version=2)",
        [],
        |r| r.get(0),
    )?)
}

/// New stores opt in directly. A populated full-copy store is refused rather
/// than silently deleting its retained payloads.
pub fn initialize_lean(connection: &Connection) -> anyhow::Result<()> {
    let tables: i64 = connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    )?;
    if tables == 0 {
        connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
    }
    initialize(connection)?;
    if !is_lean(connection)? {
        let payloads: i64 = connection.query_row("SELECT (SELECT count(*) FROM articles WHERE html<>'') + (SELECT count(*) FROM article_media) + (SELECT count(*) FROM feed_captures WHERE processed_at IS NOT NULL)", [], |r| r.get(0))?;
        anyhow::ensure!(
            payloads == 0,
            "Use verified compact conversion for an existing full-copy library"
        );
    }
    connection.execute_batch(include_str!("../schema/native-lean-002.sql"))?;
    let vacuum: i64 = connection.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if vacuum != 2 {
        connection.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;")?;
    }
    configure_lean(connection)?;
    Ok(())
}

/// A short WAL keeps the database compact. The library has no size limit, so
/// no page ceiling is set.
pub fn configure_lean(connection: &Connection) -> anyhow::Result<()> {
    connection.execute_batch(
        "PRAGMA temp_store=MEMORY; PRAGMA wal_autocheckpoint=16; PRAGMA journal_size_limit=0;",
    )?;
    Ok(())
}

/// Reclaim deleted temporary payloads without waiting for a reader's snapshot.
/// A busy reader defers reclamation to the next maintenance pass.
pub fn reclaim(connection: &Connection) -> anyhow::Result<()> {
    if !is_lean(connection)? || !connection.is_autocommit() {
        return Ok(());
    }
    let timeout =
        u64::try_from(connection.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))?)?;
    connection.busy_timeout(Duration::ZERO)?;
    let result = (|| -> anyhow::Result<()> {
        let busy: i64 =
            connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Ok(());
        }
        connection.execute_batch("PRAGMA incremental_vacuum(512);")?;
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        })?;
        Ok(())
    })();
    connection.busy_timeout(Duration::from_millis(timeout))?;
    match result {
        Err(error) if error.downcast_ref::<rusqlite::Error>().is_some_and(|e| matches!(e,rusqlite::Error::SqliteFailure(code,_) if matches!(code.code,rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))) => Ok(()),
        result => result,
    }
}
