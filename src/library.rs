use crate::domain::*;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};

/// One query's article filter, built only from the clauses it uses. A filter
/// whose clauses depend on bound parameters cannot use an index, so every list
/// page, count and grouping scanned the whole library; built clauses let
/// SQLite answer Inbox and Archive pages from `article_saved_scope`.
struct Filter {
    sql: String,
    values: Vec<Value>,
}
impl Filter {
    fn new(q: &Query) -> Self {
        let mut filter = Self {
            sql: "a.user_id=?1 AND a.deleted_at IS NULL".into(),
            values: vec![Value::Text(OWNER.into())],
        };
        // A feed lists every article from that feed, whatever its state.
        if q.feed.is_empty() {
            filter.sql.push_str(&match q.scope {
                Scope::Archive => " AND a.archived_at IS NOT NULL".into(),
                Scope::Favorites => " AND a.favorited_at IS NOT NULL".into(),
                // The Library is reference, not a to-do list: it leaves the Inbox.
                Scope::Inbox => " AND a.archived_at IS NULL AND a.shelf IS NOT 'library'".into(),
                Scope::Library => " AND a.shelf='library'".into(),
                Scope::UpNext => format!(" AND a.archived_at IS NULL AND {ROUTE}='next'"),
                Scope::QuickHits => format!(" AND a.archived_at IS NULL AND {ROUTE}='quick'"),
                Scope::DeepDives => format!(" AND a.archived_at IS NULL AND {ROUTE}='deep'"),
            });
            if !q.scope.ignores_read() {
                filter
                    .sql
                    .push_str(if q.read == ReadFilter::Read && q.scope.has_read_switch() {
                        " AND a.read_at IS NOT NULL"
                    } else {
                        " AND a.read_at IS NULL"
                    });
            }
        } else {
            // Source keys are `feed:item`; a key range is the prefix match.
            let feed = filter.bind(q.feed.clone());
            filter.sql.push_str(&format!(" AND a.id IN (SELECT f.article_id FROM sources f WHERE f.user_id=?1 AND f.kind='rss' AND f.source_key>={feed}||':' AND f.source_key<{feed}||';')"));
        }
        if !q.search.is_empty() {
            let search = filter.bind(q.search.clone());
            filter.sql.push_str(&format!(" AND instr(lower(a.title || ' ' || coalesce(a.author,'') || ' ' || a.url || ' ' || a.site || ' ' || a.excerpt),lower({search}))>0"));
        }
        if !q.publication.is_empty() {
            let publication = filter.bind(q.publication.clone());
            filter
                .sql
                .push_str(&format!(" AND publication_hostname(a.url)={publication}"));
        }
        let deliberate = "EXISTS(SELECT 1 FROM sources s WHERE s.user_id=a.user_id AND s.article_id=a.id AND s.kind<>'rss')";
        match q.origin {
            Origin::All => {}
            Origin::Saved => filter.sql.push_str(&format!(" AND {deliberate}")),
            Origin::Rss => filter.sql.push_str(&format!(" AND NOT {deliberate}")),
        }
        filter
    }
    fn bind(&mut self, value: impl Into<Value>) -> String {
        self.values.push(value.into());
        format!("?{}", self.values.len())
    }
}
/// The shelf an article sits on: the one chosen, else routed by length.
/// NULL while its length is unknown: 0 words and no PDF page count.
macro_rules! route {
    () => {
        "COALESCE(a.shelf,CASE WHEN a.word_count>2500 OR a.pdf_pages>=5 THEN 'deep' WHEN a.word_count>0 THEN 'quick' END)"
    };
}
const ROUTE: &str = route!();
const COLUMNS: &str = concat!("a.id,a.url,a.title,a.author,a.site,a.excerpt,a.word_count,a.status,a.error,a.published_at,a.saved_at,a.read_at,a.archived_at,
EXISTS(SELECT 1 FROM sources s WHERE s.user_id=a.user_id AND s.article_id=a.id AND s.kind<>'rss'),
EXISTS(SELECT 1 FROM magazine_exclusions e WHERE e.user_id=a.user_id AND e.article_id=a.id),
(SELECT count(*) FROM magazine_articles s JOIN magazines m ON m.id=s.magazine_id WHERE s.user_id=a.user_id AND s.article_id=a.id AND m.finalized_at IS NOT NULL),
(SELECT count(*) FROM magazine_articles s JOIN magazines m ON m.id=s.magazine_id WHERE s.user_id=a.user_id AND s.article_id=a.id AND m.finalized_at IS NULL),a.logo_url,a.favorited_at,
CASE WHEN a.shelf='library' THEN 'library' WHEN a.archived_at IS NULL THEN ", route!(), " END");
/// Reserve write amplification before a durable mutation. In-memory synthetic
/// databases have no managed disk files; file-backed lean databases share one owner.
pub fn reserve_write(c: &Connection, bytes: u64) -> Result<Option<crate::storage::Reservation>> {
    if crate::db_compat::is_lean(c)? && crate::storage::database_path(c)?.is_some() {
        Ok(Some(
            crate::storage::Storage::for_database(c)?.reserve("database-write", bytes)?,
        ))
    } else {
        Ok(None)
    }
}
fn invalidate_cache(c: &Connection, id: &ArticleId) -> Result<()> {
    invalidate_caches(c, std::slice::from_ref(id))
}
fn invalidate_caches(c: &Connection, ids: &[ArticleId]) -> Result<()> {
    if crate::db_compat::is_lean(c)? && crate::storage::database_path(c)?.is_some() {
        let ids: Vec<&str> = ids.iter().map(|id| id.0.as_str()).collect();
        crate::storage::Storage::for_database(c)?.invalidate_many(&ids)?;
    }
    Ok(())
}
/// Deleting an article also removes a saved local copy; archiving keeps it.
fn remove_local_copy(c: &Connection, id: &ArticleId) -> Result<()> {
    if crate::db_compat::is_lean(c)? && crate::storage::database_path(c)?.is_some() {
        crate::storage::Storage::for_database(c)?.saved_remove(&id.0)?;
    }
    Ok(())
}
fn article_row(r: &Row<'_>) -> rusqlite::Result<Article> {
    let status: String = r.get(7)?;
    let status = CopyStatus::parse(&status).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, e.into())
    })?;
    Ok(Article {
        id: ArticleId(r.get(0)?),
        url: r.get(1)?,
        title: r.get(2)?,
        author: r.get(3)?,
        site: r.get(4)?,
        excerpt: r.get(5)?,
        word_count: r.get(6)?,
        status,
        error: r.get(8)?,
        published_at: r.get(9)?,
        saved_at: r.get(10)?,
        read_at: r.get(11)?,
        archived_at: r.get(12)?,
        deliberate: r.get(13)?,
        excluded: r.get(14)?,
        printed: r.get(15)?,
        drafted: r.get(16)?,
        logo_url: r.get(17)?,
        favorited_at: r.get(18)?,
        shelf: r
            .get::<_, Option<String>>(19)?
            .as_deref()
            .and_then(Shelf::parse),
    })
}
pub fn articles(c: &Connection, q: &Query, offset: usize) -> Result<Vec<Article>> {
    articles_window(c, q, offset, 60)
}
/// Rows `offset..offset+limit` in list order, in one statement.
pub fn articles_window(
    c: &Connection,
    q: &Query,
    offset: usize,
    limit: usize,
) -> Result<Vec<Article>> {
    ensure!(
        q.search.len() <= 300
            && q.publication.len() <= 500
            && q.feed.len() <= 100
            && offset <= 1_000_000
            && limit <= 1_000_020,
        "Invalid article query"
    );
    let mut filter = Filter::new(q);
    let offset_param = filter.bind(offset as i64);
    let limit_param = filter.bind(limit as i64);
    let direction = if q.ascending { "ASC" } else { "DESC" };
    // saved_at is never null, so its own tiebreak is redundant; spelling it
    // out kept SQLite from reading Archive pages in index order.
    let order = if q.sort == Sort::Saved {
        format!("a.saved_at {direction},a.id")
    } else {
        format!(
            "{} {direction} NULLS LAST,a.saved_at DESC,a.id",
            q.sort.sql()
        )
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM articles a WHERE {} ORDER BY {order} LIMIT {limit_param} OFFSET {offset_param}",
        filter.sql
    );
    Ok(c.prepare_cached(&sql)?
        .query_map(params_from_iter(&filter.values), article_row)?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn publications(c: &Connection, q: &Query) -> Result<Vec<Publication>> {
    let mut q = q.clone();
    q.publication.clear();
    let filter = Filter::new(&q);
    let rows: Vec<(String, String, u32)> = c.prepare_cached(&format!("SELECT publication_hostname(a.url),trim(a.site),count(*) FROM articles a WHERE {} GROUP BY 1,2", filter.sql))?.query_map(params_from_iter(&filter.values),|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    // One pass groups by host; the most frequent non-empty label names it.
    let mut by_host = std::collections::BTreeMap::<String, (u32, Option<(u32, String)>)>::new();
    for (host, site, count) in rows {
        let entry = by_host.entry(host).or_default();
        entry.0 += count;
        let site = site.trim_start_matches("www.");
        if !site.is_empty() && entry.1.as_ref().is_none_or(|(best, _)| count > *best) {
            entry.1 = Some((count, site.to_owned()));
        }
    }
    let mut out: Vec<_> = by_host
        .into_iter()
        .map(|(host, (count, name))| Publication {
            name: name.map_or_else(|| host.clone(), |(_, name)| name),
            host,
            count,
        })
        .collect();
    out.sort_by_cached_key(|p| (p.name.to_lowercase(), p.host.clone()));
    Ok(out)
}
pub fn matching_count(c: &Connection, q: &Query) -> Result<u32> {
    let filter = Filter::new(q);
    Ok(c.prepare_cached(&format!(
        "SELECT count(*) FROM articles a WHERE {}",
        filter.sql
    ))?
    .query_row(params_from_iter(&filter.values), |r| r.get(0))?)
}
pub fn counts(c: &Connection) -> Result<Counts> {
    // Three index range counts; one filtered count read every row.
    let live = "FROM articles WHERE user_id=?1 AND deleted_at IS NULL";
    Ok(c.query_row(&format!("SELECT (SELECT count(*) {live} AND archived_at IS NULL),(SELECT count(*) {live} AND archived_at IS NULL AND read_at IS NULL),(SELECT count(*) {live} AND archived_at IS NOT NULL)"),[OWNER],|r|{
        let (inbox, unread, archive) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok(Counts{all:inbox+archive,inbox,unread,archive})
    })?)
}
pub fn metadata(c: &Connection, id: &ArticleId) -> Result<Article> {
    Ok(c.query_row(&format!("SELECT {COLUMNS} FROM articles a WHERE a.user_id=?1 AND a.id=?2 AND a.deleted_at IS NULL"),params![OWNER,id.0],article_row)?)
}
pub fn body(c: &Connection, id: &ArticleId) -> Result<ArticleBody> {
    let article = metadata(c, id)?;
    let html = c.query_row(
        "SELECT html FROM articles WHERE user_id=?1 AND id=?2",
        params![OWNER, id.0],
        |r| r.get(0),
    )?;
    let media = c
        .prepare("SELECT id,body FROM article_media WHERE user_id=?1 AND article_id=?2")?
        .query_map(params![OWNER, id.0], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ArticleBody {
        article,
        html,
        media,
    })
}
pub fn enqueue(c: &Connection, kind: &str, id: &str) -> Result<()> {
    let _reservation = reserve_write(c, 65_536)?;
    ensure!(matches!(kind, "article" | "feed"), "Invalid job kind");
    c.execute("INSERT INTO jobs(id,user_id,kind,target_id) VALUES(?1,?2,?3,?4) ON CONFLICT(user_id,kind,target_id) DO UPDATE SET state='queued',attempts=0,run_at=now(),error=NULL WHERE jobs.state IN ('done','failed')",params![uuid::Uuid::new_v4().to_string(),OWNER,kind,id])?;
    Ok(())
}
pub fn save(
    c: &mut Connection,
    input: &str,
    kind: ArrivalKind,
    key: &str,
    label: &str,
    title: Option<&str>,
    published: Option<&str>,
) -> Result<(ArticleId, bool)> {
    let _reservation = reserve_write(c, 131_072)?;
    let tx = c.transaction()?;
    let result = save_in_transaction(&tx, input, kind, key, label, title, published)?;
    tx.commit()?;
    Ok(result)
}
pub fn save_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    input: &str,
    kind: ArrivalKind,
    key: &str,
    label: &str,
    title: Option<&str>,
    published: Option<&str>,
) -> Result<(ArticleId, bool)> {
    ensure!(
        key.len() <= 8192
            && label.len() <= 4000
            && title.is_none_or(|v| v.len() <= 4000)
            && published.is_none_or(|v| v.len() <= 100),
        "Article metadata exceeds its bound"
    );
    let url = crate::network::normalize_url(input)?;
    let host = url.host_str().unwrap_or_default();
    let id = ArticleId::new();
    let inserted=tx.execute("INSERT INTO articles(id,user_id,url,title,site,published_at) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(user_id,url) DO NOTHING",params![id.0,OWNER,url.as_str(),title.filter(|s|!s.trim().is_empty()).unwrap_or(host),host,published])?>0;
    let id = ArticleId(tx.query_row(
        "SELECT id FROM articles WHERE user_id=?1 AND url=?2",
        params![OWNER, url.as_str()],
        |r| r.get(0),
    )?);
    let restored = if kind == ArrivalKind::Web || kind == ArrivalKind::WhatsApp {
        tx.execute("UPDATE articles SET deleted_at=NULL,read_at=NULL,archived_at=NULL,favorited_at=NULL,shelf=NULL,status='pending',saved_at=now() WHERE user_id=?1 AND id=?2 AND deleted_at IS NOT NULL AND (?3='web' OR NOT EXISTS(SELECT 1 FROM sources WHERE user_id=?1 AND kind=?3 AND source_key=?4))",params![OWNER,id.0,kind.as_str(),key])?>0
    } else {
        false
    };
    tx.execute("INSERT INTO sources(user_id,article_id,kind,source_key,label) VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",params![OWNER,id.0,kind.as_str(),key,label])?;
    if kind != ArrivalKind::Rss || !crate::db_compat::is_lean(tx)? {
        tx.execute("INSERT INTO jobs(id,user_id,kind,target_id) SELECT ?1,?2,'article',?3 FROM articles WHERE user_id=?2 AND id=?3 AND deleted_at IS NULL ON CONFLICT DO NOTHING",params![uuid::Uuid::new_v4().to_string(),OWNER,id.0])?;
    }
    Ok((id, inserted || restored))
}
pub fn update(
    c: &Connection,
    id: &ArticleId,
    read: Option<bool>,
    archived: Option<bool>,
) -> Result<()> {
    ensure!(
        set_state(c, std::slice::from_ref(id), read, archived)? == 1,
        "Article not found"
    );
    Ok(())
}
/// Change read and archive state for several articles in one transaction
/// and one cache-index save. Returns how many live articles were updated.
fn set_state(
    c: &Connection,
    ids: &[ArticleId],
    read: Option<bool>,
    archived: Option<bool>,
) -> Result<usize> {
    let _reservation = reserve_write(c, 131_072 + ids.len() as u64 * 8192)?;
    if archived == Some(true) {
        invalidate_caches(c, ids)?;
    }
    let tx = c.unchecked_transaction()?;
    let purge = archived == Some(true) && crate::db_compat::is_lean(&tx)?;
    let mut changed = 0;
    for id in ids {
        // Archiving leaves read state alone. Reading or archiving finishes an
        // Up Next article, which frees its place in the queue.
        let updated = tx.execute("UPDATE articles SET read_at=CASE WHEN ?3 IS NULL THEN read_at WHEN ?3=1 THEN COALESCE(read_at,now()) ELSE NULL END, archived_at=CASE WHEN ?4 IS NULL THEN archived_at WHEN ?4=1 THEN COALESCE(archived_at,now()) ELSE NULL END, shelf=CASE WHEN shelf='next' AND (?3=1 OR ?4=1) THEN NULL ELSE shelf END, touched_at=now() WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL",params![OWNER,id.0,read,archived])?;
        changed += updated;
        if updated == 1 && purge {
            tx.execute(
                "UPDATE articles SET html='',logo_url=NULL WHERE user_id=?1 AND id=?2",
                params![OWNER, id.0],
            )?;
            tx.execute("DELETE FROM article_media AS media WHERE user_id=?1 AND article_id=?2 AND NOT EXISTS(SELECT 1 FROM magazine_articles s WHERE s.user_id=?1 AND instr(s.html,media.id)>0)",params![OWNER,id.0])?;
        }
    }
    tx.commit()?;
    Ok(changed)
}
/// Opening an article counts as touching it for the Inbox sweep.
pub fn touch(c: &Connection, id: &ArticleId) -> Result<()> {
    let _reservation = reserve_write(c, 65_536)?;
    c.execute(
        "UPDATE articles SET touched_at=now() WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL AND archived_at IS NULL",
        params![OWNER, id.0],
    )?;
    Ok(())
}
/// Archive Inbox articles nobody has touched for `days` days: not opened,
/// read, restored or shelved since, and not saved more recently. Up Next and
/// favorites stay. Archiving keeps read state. Returns how many moved.
pub fn sweep_inbox(c: &Connection, days: u32) -> Result<usize> {
    let ids = c
        .prepare_cached("SELECT id FROM articles WHERE user_id=?1 AND deleted_at IS NULL AND archived_at IS NULL AND shelf IS NOT 'library' AND shelf IS NOT 'next' AND favorited_at IS NULL AND max(saved_at,COALESCE(read_at,''),COALESCE(touched_at,''))<date_add(now(),?2,'days') ORDER BY id")?
        .query_map(params![OWNER, -f64::from(days)], |r| {
            Ok(ArticleId(r.get(0)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Ok(0);
    }
    set_state(c, &ids, None, Some(true))
}
/// Favoriting only stamps `favorited_at`; read, archive and cache stay untouched.
pub fn favorite(c: &Connection, id: &ArticleId, favorited: bool) -> Result<()> {
    let _reservation = reserve_write(c, 131_072)?;
    ensure!(c.execute("UPDATE articles SET favorited_at=CASE WHEN ?3 THEN COALESCE(favorited_at,now()) ELSE NULL END,touched_at=now() WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL",params![OWNER,id.0,favorited])?==1,"Article not found");
    Ok(())
}
/// Put an article on a shelf, or back to routing by length with `None`.
/// A full Up Next refuses new articles unless `replace` names one to remove.
pub fn shelve(
    c: &mut Connection,
    id: &ArticleId,
    shelf: Option<Shelf>,
    replace: Option<&ArticleId>,
) -> Result<()> {
    let _reservation = reserve_write(c, 131_072)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(old) = replace {
        tx.execute(
            "UPDATE articles SET shelf=NULL WHERE user_id=?1 AND id=?2 AND shelf='next'",
            params![OWNER, old.0],
        )?;
    }
    if shelf == Some(Shelf::UpNext) {
        let queued: u32 = tx.query_row("SELECT count(*) FROM articles WHERE user_id=?1 AND id<>?2 AND deleted_at IS NULL AND archived_at IS NULL AND shelf='next'", params![OWNER, id.0], |r| r.get(0))?;
        ensure!(
            queued < Shelf::UP_NEXT_LIMIT,
            "Up Next is full. Finish or remove an article first."
        );
    }
    // Up Next, Quick Hits and Deep Dives are to-read shelves, so an article
    // joins them unarchived; the Library holds archived articles too.
    ensure!(tx.execute("UPDATE articles SET shelf=?3,archived_at=CASE WHEN ?3 IN ('next','quick','deep') THEN NULL ELSE archived_at END,touched_at=now() WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL",params![OWNER,id.0,shelf.map(Shelf::as_str)])?==1,"Article not found");
    tx.commit()?;
    Ok(())
}
/// The Up Next queue, oldest first, for swapping an article out.
pub fn up_next(c: &Connection) -> Result<Vec<(ArticleId, String)>> {
    Ok(c.prepare_cached("SELECT id,title FROM articles WHERE user_id=?1 AND deleted_at IS NULL AND archived_at IS NULL AND shelf='next' ORDER BY saved_at,id")?
        .query_map([OWNER], |r| Ok((ArticleId(r.get(0)?), r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}
/// One random unread article from the Archive or the Library, if any.
pub fn serendipity(c: &Connection) -> Result<Option<ArticleId>> {
    Ok(c.query_row("SELECT id FROM articles WHERE user_id=?1 AND deleted_at IS NULL AND read_at IS NULL AND (archived_at IS NOT NULL OR shelf='library') ORDER BY random() LIMIT 1", [OWNER], |r| r.get(0)).optional()?.map(ArticleId))
}
pub fn delete(c: &mut Connection, ids: &[ArticleId]) -> Result<usize> {
    let _reservation = reserve_write(c, 131_072 + ids.len() as u64 * 8192)?;
    for id in ids {
        invalidate_cache(c, id)?;
    }
    let tx = c.transaction()?;
    let lean = crate::db_compat::is_lean(&tx)?;
    let mut count = 0;
    for id in ids {
        let sql = if lean {
            "UPDATE articles SET deleted_at=now(),html='',logo_url=NULL WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL"
        } else {
            "UPDATE articles SET deleted_at=now(),html='',excerpt='',word_count=0,logo_url=NULL,error=NULL,status='pending' WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL"
        };
        count += tx.execute(sql, params![OWNER, id.0])?;
        tx.execute(
            "DELETE FROM jobs WHERE user_id=?1 AND kind='article' AND target_id=?2",
            params![OWNER, id.0],
        )?;
        tx.execute("DELETE FROM article_media AS media WHERE user_id=?1 AND article_id=?2 AND NOT EXISTS(SELECT 1 FROM magazine_articles s WHERE s.user_id=?1 AND instr(s.html,media.id)>0)",params![OWNER,id.0])?;
    }
    tx.commit()?;
    for id in ids {
        remove_local_copy(c, id)?;
    }
    Ok(count)
}
/// Archive every article matching `q` (e.g. one publication). Reversible, so
/// no count guard; reuses `update` to keep lean cache/media cleanup in one place.
pub fn archive_matching(c: &mut Connection, q: &Query) -> Result<usize> {
    let filter = Filter::new(q);
    let ids = c
        .prepare(&format!(
            "SELECT a.id FROM articles a WHERE {} AND a.archived_at IS NULL",
            filter.sql
        ))?
        .query_map(params_from_iter(&filter.values), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in &ids {
        update(c, &ArticleId(id.clone()), None, Some(true))?;
    }
    Ok(ids.len())
}
pub fn delete_matching(c: &mut Connection, q: &Query, expected: u32) -> Result<usize> {
    let _reservation = reserve_write(c, 131_072 + expected as u64 * 8192)?;
    let tx = c.transaction()?;
    let filter = Filter::new(q);
    let ids = tx
        .prepare(&format!(
            "SELECT a.id FROM articles a WHERE {} ORDER BY a.id",
            filter.sql
        ))?
        .query_map(params_from_iter(&filter.values), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        ids.len() == expected as usize,
        "The library changed. Review the matching article count again."
    );
    for id in &ids {
        invalidate_cache(&tx, &ArticleId(id.clone()))?;
        let sql = if crate::db_compat::is_lean(&tx)? {
            "UPDATE articles SET deleted_at=now(),html='',logo_url=NULL WHERE user_id=?1 AND id=?2"
        } else {
            "UPDATE articles SET deleted_at=now(),html='',excerpt='',word_count=0,logo_url=NULL,error=NULL,status='pending' WHERE user_id=?1 AND id=?2"
        };
        tx.execute(sql, params![OWNER, id])?;
        tx.execute(
            "DELETE FROM jobs WHERE user_id=?1 AND kind='article' AND target_id=?2",
            params![OWNER, id],
        )?;
        tx.execute("DELETE FROM article_media AS media WHERE user_id=?1 AND article_id=?2 AND NOT EXISTS(SELECT 1 FROM magazine_articles s WHERE s.user_id=?1 AND instr(s.html,media.id)>0)",params![OWNER,id])?;
    }
    tx.commit()?;
    for id in &ids {
        remove_local_copy(c, &ArticleId(id.clone()))?;
    }
    Ok(ids.len())
}
pub fn refetch_all(c: &mut Connection) -> Result<usize> {
    let _reservation = reserve_write(c, 1_000_000)?;
    let tx = c.transaction()?;
    let ids=tx.prepare("SELECT a.id FROM articles a WHERE user_id=?1 AND deleted_at IS NULL AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.user_id=a.user_id AND j.target_id=a.id AND j.kind='article' AND j.state IN ('queued','running')) ORDER BY saved_at DESC,id LIMIT 1500")?.query_map([OWNER],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for id in &ids {
        enqueue(&tx, "article", id)?;
    }
    tx.commit()?;
    Ok(ids.len())
}
pub fn feeds(c: &Connection) -> Result<Vec<Feed>> {
    Ok(c.prepare("SELECT f.id,f.url,f.title,f.active,f.last_polled_at,f.error,j.state FROM feeds f LEFT JOIN jobs j ON j.user_id=f.user_id AND j.kind='feed' AND j.target_id=f.id WHERE f.user_id=?1 ORDER BY f.created_at DESC,f.id")?.query_map([OWNER],|r|Ok(Feed{id:FeedId(r.get(0)?),url:r.get(1)?,title:r.get(2)?,active:r.get(3)?,last_polled_at:r.get(4)?,error:r.get(5)?,activity:match r.get::<_,Option<String>>(6)?.as_deref(){Some("queued")=>FeedActivity::Queued,Some("running")=>FeedActivity::Running,_=>FeedActivity::Idle}}))?.collect::<rusqlite::Result<_>>()?)
}
pub fn add_feed(c: &mut Connection, input: &str) -> Result<FeedId> {
    let _reservation = reserve_write(c, 131_072)?;
    let url = crate::network::normalize_url(input)?;
    let tx = c.transaction()?;
    let id:FeedId=FeedId(tx.query_row("INSERT INTO feeds(id,user_id,url,title) VALUES(?1,?2,?3,?4) ON CONFLICT(user_id,url) DO UPDATE SET active=1 RETURNING id",params![FeedId::new().0,OWNER,url.as_str(),url.host_str().unwrap_or_default()],|r|r.get(0))?);
    enqueue(&tx, "feed", &id.0)?;
    tx.commit()?;
    Ok(id)
}
pub fn update_feed(c: &mut Connection, id: &FeedId, action: FeedAction) -> Result<()> {
    let _reservation = reserve_write(c, 131_072)?;
    let tx = c.transaction()?;
    ensure!(
        tx.query_row(
            "SELECT 1 FROM feeds WHERE user_id=?1 AND id=?2",
            params![OWNER, id.0],
            |r| r.get::<_, i32>(0)
        )
        .optional()?
        .is_some(),
        "Feed not found"
    );
    match action {
        FeedAction::Pause | FeedAction::Resume => {
            tx.execute(
                "UPDATE feeds SET active=?3,next_poll_at=now() WHERE user_id=?1 AND id=?2",
                params![OWNER, id.0, matches!(action, FeedAction::Resume)],
            )?;
            if matches!(action, FeedAction::Resume) {
                enqueue(&tx, "feed", &id.0)?;
            }
        }
        FeedAction::Sync => enqueue(&tx, "feed", &id.0)?,
        FeedAction::Remove => {
            if crate::db_compat::is_lean(&tx)? {
                tx.execute(
                    "DELETE FROM feed_captures WHERE user_id=?1 AND feed_id=?2",
                    params![OWNER, id.0],
                )?;
            }
            tx.execute(
                "DELETE FROM feeds WHERE user_id=?1 AND id=?2",
                params![OWNER, id.0],
            )?;
            tx.execute(
                "DELETE FROM jobs WHERE user_id=?1 AND kind='feed' AND target_id=?2",
                params![OWNER, id.0],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}
pub fn magazines(c: &Connection) -> Result<Vec<Magazine>> {
    let viewer_receipts: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='native_viewer_editions')", [], |row| row.get(0))?;
    let (pages, receipt_join) = if viewer_receipts {
        (
            "COALESCE(p.page_count,v.page_count)",
            "LEFT JOIN native_viewer_editions v ON v.magazine_id=m.id",
        )
    } else {
        ("p.page_count", "")
    };
    let sql = format!(
        "SELECT m.id,m.title,m.subtitle,m.created_at,m.finalized_at,row_number() OVER(ORDER BY m.created_at,m.id),COALESCE(p.paper_size,m.paper_size),{pages} FROM magazines m LEFT JOIN magazine_pdfs p ON p.user_id=m.user_id AND p.magazine_id=m.id {receipt_join} WHERE m.user_id=?1 ORDER BY m.created_at DESC,m.id DESC"
    );
    Ok(c.prepare(&sql)?
        .query_map([OWNER], |row| {
            let paper: String = row.get(6)?;
            let paper_size = crate::magazine::PaperSize::parse(&paper).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    error.into(),
                )
            })?;
            Ok(Magazine {
                id: MagazineId(row.get(0)?),
                title: row.get(1)?,
                subtitle: row.get(2)?,
                created_at: row.get(3)?,
                finalized_at: row.get(4)?,
                issue_number: row.get(5)?,
                paper_size,
                page_count: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn stored_pdf(c: &Connection, id: &MagazineId) -> Result<Vec<u8>> {
    Ok(c.query_row(
        "SELECT body FROM magazine_pdfs WHERE user_id=?1 AND magazine_id=?2",
        params![OWNER, id.0],
        |r| r.get(0),
    )?)
}
/// Retained logos of a full-copy library. Lean libraries keep publication
/// icons in the cache, which the backend reads once per window.
pub fn logos(c: &Connection, articles: &[Article]) -> Result<Vec<(String, Vec<u8>)>> {
    if crate::db_compat::is_lean(c)? {
        return Ok(vec![]);
    }
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for article in articles {
        if let Some(url) = &article.logo_url
            && let Some(id) = url.strip_prefix("/api/media/")
                && seen.insert(id)
                    && let Some(bytes)=c.query_row("SELECT body FROM article_media WHERE user_id=?1 AND id=?2 AND length(body)<=524288",params![OWNER,id],|r|r.get(0)).optional()?{out.push((url.clone(),bytes));}
    }
    Ok(out)
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        crate::db_compat::register(&connection).unwrap();
        crate::db_compat::initialize(&connection).unwrap();
        connection
    }

    #[test]
    fn feed_activity_comes_from_its_own_job_and_preserves_subscription_state() {
        let mut connection = connection();
        let id = add_feed(&mut connection, "https://example.org/feed").unwrap();
        connection
            .execute(
                "UPDATE feeds SET active=0,error='Previous failure' WHERE id=?1",
                [&id.0],
            )
            .unwrap();
        for (state, expected) in [
            ("queued", FeedActivity::Queued),
            ("running", FeedActivity::Running),
            ("done", FeedActivity::Idle),
            ("failed", FeedActivity::Idle),
        ] {
            connection
                .execute(
                    "UPDATE jobs SET state=?1 WHERE kind='feed' AND target_id=?2",
                    params![state, id.0],
                )
                .unwrap();
            let feed = feeds(&connection).unwrap().remove(0);
            assert_eq!(feed.activity, expected);
            assert!(!feed.active);
            assert_eq!(feed.error.as_deref(), Some("Previous failure"));
        }
        connection
            .execute(
                "DELETE FROM jobs WHERE kind='feed' AND target_id=?1",
                [&id.0],
            )
            .unwrap();
        enqueue(&connection, "article", &id.0).unwrap();
        assert_eq!(
            feeds(&connection).unwrap()[0].activity,
            FeedActivity::Idle,
            "an unrelated article job must not animate a feed"
        );
    }

    #[test]
    fn magazine_summary_uses_actual_pdf_geometry_and_retained_page_receipts() {
        let connection = connection();
        connection.execute("INSERT INTO magazines(id,user_id,title,paper_size) VALUES('summary',?1,'Synthetic issue','A5')", [OWNER]).unwrap();
        let draft = magazines(&connection).unwrap().remove(0);
        assert_eq!(draft.paper_size, crate::magazine::PaperSize::A5);
        assert_eq!(draft.page_count, None);
        connection.execute("INSERT INTO magazine_pdfs(user_id,magazine_id,body,sha256,page_count,paper_size,renderer_version,verification) VALUES(?1,'summary',X'00',?2,12,'Letter','synthetic','{}')", params![OWNER,"a".repeat(64)]).unwrap();
        let exact_pdf = magazines(&connection).unwrap().remove(0);
        assert_eq!(exact_pdf.paper_size, crate::magazine::PaperSize::Letter);
        assert_eq!(exact_pdf.page_count, Some(12));
        connection.execute_batch("CREATE TABLE native_viewer_editions(magazine_id TEXT PRIMARY KEY,page_count INTEGER NOT NULL)").unwrap();
        connection
            .execute(
                "INSERT INTO native_viewer_editions VALUES('summary',12)",
                [],
            )
            .unwrap();
        connection
            .execute("DELETE FROM magazine_pdfs WHERE magazine_id='summary'", [])
            .unwrap();
        let removed_pdf = magazines(&connection).unwrap().remove(0);
        assert_eq!(removed_pdf.paper_size, crate::magazine::PaperSize::A5);
        assert_eq!(removed_pdf.page_count, Some(12));
    }
    /// The filter as it was when every clause took a bound parameter; built
    /// filters must select exactly the same rows in the same order.
    const PARAMETER_FILTER: &str = "a.user_id=?1 AND a.deleted_at IS NULL
AND (?7<>'' OR CASE ?2 WHEN 'archive' THEN a.archived_at IS NOT NULL WHEN 'favorites' THEN a.favorited_at IS NOT NULL WHEN 'library' THEN a.shelf='library' WHEN 'active' THEN a.archived_at IS NULL AND a.shelf IS NOT 'library'
  ELSE a.archived_at IS NULL AND COALESCE(a.shelf,CASE WHEN a.word_count>2500 OR a.pdf_pages>=5 THEN 'deep' WHEN a.word_count>0 THEN 'quick' END)=?2 END)
AND (?7<>'' OR ?2 IN ('favorites','archive','next','library') OR CASE WHEN ?3='unread' OR ?2 IN ('quick','deep') THEN a.read_at IS NULL ELSE a.read_at IS NOT NULL END)
AND (?7='' OR EXISTS(SELECT 1 FROM sources f WHERE f.user_id=a.user_id AND f.article_id=a.id AND f.kind='rss' AND substr(f.source_key,1,length(?7)+1)=?7||':'))
AND (?4='' OR instr(lower(a.title || ' ' || coalesce(a.author,'') || ' ' || a.url || ' ' || a.site || ' ' || a.excerpt),lower(?4))>0)
AND (?5='' OR publication_hostname(a.url)=?5)
AND (?6='all' OR (?6='saved')=EXISTS(SELECT 1 FROM sources s WHERE s.user_id=a.user_id AND s.article_id=a.id AND s.kind<>'rss'))";

    #[test]
    fn built_filters_select_the_same_rows_in_the_same_order_as_parameter_filters() {
        let mut c = connection();
        // Feed "f1" must not match keys of "f10"; deleted rows never list.
        for i in 0..90 {
            let (kind, key) = match i % 4 {
                0 => (ArrivalKind::Web, format!("https://saved.example/{i}")),
                1 => (ArrivalKind::Rss, format!("f1:{i}")),
                2 => (ArrivalKind::Rss, format!("f10:{i}")),
                _ => (ArrivalKind::WhatsApp, format!("wa{i}")),
            };
            let host = ["www.alpha.example", "beta.example", "Gamma.example"][i % 3];
            let title = format!("{} story {i}", ["Quantum", "river", "Policy"][i % 3]);
            let (id, _) = save(
                &mut c,
                &format!("https://{host}/post/{i}"),
                kind,
                &key,
                "x",
                Some(&title),
                None,
            )
            .unwrap();
            if i % 9 == 0 {
                save(
                    &mut c,
                    &format!("https://{host}/post/{i}"),
                    ArrivalKind::Rss,
                    &format!("f1:extra{i}"),
                    "x",
                    None,
                    None,
                )
                .unwrap();
            }
            c.execute("UPDATE articles SET saved_at=?2,read_at=CASE WHEN ?3%3=0 THEN now() END,archived_at=CASE WHEN ?3%5<2 THEN now() END,favorited_at=CASE WHEN ?3%7=0 THEN now() END,deleted_at=CASE WHEN ?3%11=0 THEN now() END,author=CASE WHEN ?3%2=0 THEN 'Writer' END,word_count=CASE WHEN ?3%10=3 THEN 3000 ELSE ?3%13 END,shelf=CASE ?3%6 WHEN 0 THEN 'next' WHEN 1 THEN 'library' WHEN 2 THEN 'deep' END,pdf_pages=CASE WHEN ?3%8=5 THEN 6 END,site=CASE WHEN ?3%4=0 THEN '' ELSE 'Site' END WHERE id=?1", params![id.0, format!("2026-01-{:02}", 1 + i % 20), i as i64]).unwrap();
        }
        let mut checked = 0;
        for scope in [
            Scope::Inbox,
            Scope::Favorites,
            Scope::Archive,
            Scope::UpNext,
            Scope::QuickHits,
            Scope::DeepDives,
            Scope::Library,
        ] {
            for read in [ReadFilter::Unread, ReadFilter::Read] {
                for origin in [Origin::All, Origin::Saved, Origin::Rss] {
                    for sort in Sort::ALL {
                        for (search, publication, feed) in [
                            ("", "", ""),
                            ("QUANTUM", "", ""),
                            ("", "alpha.example", ""),
                            ("", "", "f1"),
                            ("story", "beta.example", "f10"),
                        ] {
                            let mut q = Query::for_scope(scope);
                            (q.read, q.origin, q.sort, q.ascending) =
                                (read, origin, sort, checked % 2 == 0);
                            (q.search, q.publication, q.feed) =
                                (search.into(), publication.into(), feed.into());
                            let values = [
                                OWNER,
                                match scope {
                                    Scope::Inbox => "active",
                                    Scope::Favorites => "favorites",
                                    Scope::Archive => "archive",
                                    Scope::UpNext => "next",
                                    Scope::QuickHits => "quick",
                                    Scope::DeepDives => "deep",
                                    Scope::Library => "library",
                                },
                                if read == ReadFilter::Read {
                                    "read"
                                } else {
                                    "unread"
                                },
                                search,
                                publication,
                                match origin {
                                    Origin::All => "all",
                                    Origin::Saved => "saved",
                                    Origin::Rss => "discovered",
                                },
                                feed,
                            ];
                            let expected: Vec<String> = c.prepare(&format!("SELECT a.id FROM articles a WHERE {PARAMETER_FILTER} ORDER BY {} {} NULLS LAST,a.saved_at DESC,a.id", sort.sql(), if q.ascending { "ASC" } else { "DESC" })).unwrap().query_map(params_from_iter(values), |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
                            let actual: Vec<String> = articles_window(&c, &q, 0, 1000)
                                .unwrap()
                                .into_iter()
                                .map(|a| a.id.0)
                                .collect();
                            assert_eq!(actual, expected, "{q:?}");
                            assert_eq!(matching_count(&c, &q).unwrap() as usize, expected.len());
                            let paged: Vec<String> = (0..expected.len().div_ceil(7) + 1)
                                .flat_map(|page| articles_window(&c, &q, page * 7, 7).unwrap())
                                .map(|a| a.id.0)
                                .collect();
                            assert_eq!(paged, expected);
                            checked += usize::from(!expected.is_empty());
                        }
                    }
                }
            }
        }
        assert!(checked > 100, "the fixture must exercise non-empty lists");
        let expected: (u32, u32, u32, u32) = c.query_row("SELECT count(*),count(*) FILTER(WHERE archived_at IS NULL),count(*) FILTER(WHERE archived_at IS NULL AND read_at IS NULL),count(*) FILTER(WHERE archived_at IS NOT NULL) FROM articles WHERE user_id=?1 AND deleted_at IS NULL", [OWNER], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        let actual = counts(&c).unwrap();
        assert_eq!(
            (actual.all, actual.inbox, actual.unread, actual.archive),
            expected
        );
    }

    #[test]
    fn inbox_sweep_archives_only_untouched_articles_and_keeps_read_state() {
        let mut c = connection();
        let mut add = |name: &str| {
            let url = format!("https://example.org/{name}");
            let (id, _) = save(&mut c, &url, ArrivalKind::Web, &url, "x", None, None).unwrap();
            id
        };
        let [
            stale,
            fresh,
            opened,
            restored,
            read,
            next,
            starred,
            filed,
            library,
        ] = [
            "stale", "fresh", "opened", "restored", "read", "next", "favorite", "filed", "library",
        ]
        .map(&mut add);
        let old = "2026-01-01T00:00:00.000Z";
        c.execute(
            "UPDATE articles SET saved_at=?1 WHERE id<>?2",
            params![old, fresh.0],
        )
        .unwrap();
        touch(&c, &opened).unwrap();
        update(&c, &restored, None, Some(true)).unwrap();
        update(&c, &restored, None, Some(false)).unwrap();
        c.execute(
            "UPDATE articles SET read_at=?1 WHERE id=?2",
            params![old, read.0],
        )
        .unwrap();
        shelve(&mut c, &next, Some(Shelf::UpNext), None).unwrap();
        favorite(&c, &starred, true).unwrap();
        shelve(&mut c, &filed, Some(Shelf::DeepDives), None).unwrap();
        shelve(&mut c, &library, Some(Shelf::Library), None).unwrap();
        // Actions long ago count as untouched now, except the kept shelves.
        c.execute(
            "UPDATE articles SET touched_at=?1 WHERE id IN (?2,?3)",
            params![old, filed.0, next.0],
        )
        .unwrap();
        assert_eq!(sweep_inbox(&c, 30).unwrap(), 3);
        let archived = |id: &ArticleId| -> (bool, bool) {
            c.query_row(
                "SELECT archived_at IS NOT NULL,read_at IS NOT NULL FROM articles WHERE id=?1",
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(archived(&stale), (true, false), "archiving keeps unread");
        assert_eq!(archived(&read), (true, true));
        assert_eq!(archived(&filed), (true, false));
        for kept in [&fresh, &opened, &restored, &next, &starred, &library] {
            assert!(!archived(kept).0, "{kept:?} stays");
        }
        // A restored article gets its full span again.
        update(&c, &stale, None, Some(false)).unwrap();
        assert_eq!(sweep_inbox(&c, 21).unwrap(), 0);
    }
}
