use macos_read_later::{db_compat, domain::*, library};
use rusqlite::params;
fn db() -> rusqlite::Connection {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    db_compat::register(&c).unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    db_compat::initialize(&c).unwrap();
    c
}
#[test]
fn duplicate_arrivals_preserve_read_archive_and_tombstone() {
    let mut c = db();
    let (a, new) = library::save(
        &mut c,
        "https://example.com/a",
        ArrivalKind::Web,
        "save1",
        "Saved",
        None,
        None,
    )
    .unwrap();
    assert!(new);
    library::update(&c, &a, None, Some(true)).unwrap();
    let (b, new) = library::save(
        &mut c,
        "https://example.com/a#fragment",
        ArrivalKind::Rss,
        "feed:a",
        "Feed",
        None,
        None,
    )
    .unwrap();
    assert_eq!(a, b);
    assert!(!new);
    let body = library::body(&c, &a).unwrap();
    // Archiving keeps the read state.
    assert!(body.article.read_at.is_none() && body.article.archived_at.is_some());
    library::update(&c, &a, Some(true), None).unwrap();
    assert!(library::body(&c, &a).unwrap().article.read_at.is_some());
    library::update(&c, &a, Some(false), None).unwrap();
    library::update(&c, &a, None, Some(false)).unwrap();
    assert!(library::body(&c, &a).unwrap().article.read_at.is_none());
    library::delete(&mut c, std::slice::from_ref(&a)).unwrap();
    let (_, new) = library::save(
        &mut c,
        "https://example.com/a",
        ArrivalKind::Rss,
        "feed:a",
        "Feed",
        None,
        None,
    )
    .unwrap();
    assert!(!new);
    assert!(library::body(&c, &a).is_err());
    let (restored, new) = library::save(
        &mut c,
        "https://example.com/a",
        ArrivalKind::Web,
        "save2",
        "Saved",
        None,
        None,
    )
    .unwrap();
    assert!(new);
    assert_eq!(a, restored);
    assert!(library::body(&c, &a).unwrap().article.read_at.is_none());
}
#[test]
fn query_searches_previews_groups_hosts_and_orders_missing_metadata_last() {
    let mut c = db();
    let (a, _) = library::save(
        &mut c,
        "https://www.example.com/a",
        ArrivalKind::Rss,
        "rss1",
        "Feed",
        Some("Alpha"),
        None,
    )
    .unwrap();
    let (b, _) = library::save(
        &mut c,
        "https://example.com/b",
        ArrivalKind::Web,
        "b",
        "Saved",
        Some("Beta"),
        None,
    )
    .unwrap();
    c.execute(
        "UPDATE articles SET html='<p>Unsearchable full body</p>',excerpt='Unique retained BODY',author='Zed' WHERE id=?1",
        [&a.0],
    )
    .unwrap();
    let mut q = Query::for_scope(Scope::Inbox);
    q.search = "retained body".into();
    assert_eq!(library::articles(&c, &q, 0).unwrap()[0].id, a);
    q.search.clear();
    q.publication = "example.com".into();
    assert_eq!(library::articles(&c, &q, 0).unwrap().len(), 2);
    q.origin = Origin::Saved;
    assert_eq!(library::articles(&c, &q, 0).unwrap()[0].id, b);
    q.origin = Origin::All;
    q.sort = Sort::Author;
    for ascending in [true, false] {
        q.ascending = ascending;
        assert_eq!(library::articles(&c, &q, 0).unwrap()[0].id, a);
    }
    assert_eq!(
        library::publications(&c, &q).unwrap(),
        vec![Publication {
            host: "example.com".into(),
            name: "example.com".into(),
            count: 2
        }]
    );
}
#[test]
fn finalized_snapshots_and_referenced_media_survive_deletion() {
    let mut c = db();
    let (a, _) = library::save(
        &mut c,
        "https://example.com/a",
        ArrivalKind::Web,
        "a",
        "Saved",
        None,
        None,
    )
    .unwrap();
    let media = uuid::Uuid::new_v4().to_string();
    let html = format!("<p>Original prose</p><img src='/api/media/{media}'>");
    c.execute(
        "UPDATE articles SET html=?2,status='saved',word_count=2 WHERE id=?1",
        params![a.0, html],
    )
    .unwrap();
    c.execute("INSERT INTO article_media(id,user_id,article_id,source_url,sha256,content_type,body) VALUES(?1,?2,?3,'https://example.com/img',?4,'image/png',?5)",params![media,OWNER,a.0,"a".repeat(64),[1u8,2,3].as_slice()]).unwrap();
    use macos_read_later::magazine::{self, Design, DraftInput, PaperSize};
    magazine::initialize(&c).unwrap();
    let issue = magazine::save_draft(
        &mut c,
        &DraftInput {
            id: None,
            title: "Issue".into(),
            subtitle: String::new(),
            paper_size: PaperSize::Letter,
            article_ids: vec![a.clone()],
            refresh_copies: false,
            design: Design::default(),
            presentation: Default::default(),
        },
    )
    .unwrap();
    c.execute(
        "UPDATE magazines SET finalized_at=now() WHERE id=?1",
        [&issue.0],
    )
    .unwrap();
    assert!(
        c.execute(
            "UPDATE magazine_articles SET html='Changed' WHERE magazine_id=?1",
            [&issue.0]
        )
        .is_err()
    );
    library::delete(&mut c, std::slice::from_ref(&a)).unwrap();
    let snapshot: String = c
        .query_row(
            "SELECT html FROM magazine_articles WHERE magazine_id=?1",
            [&issue.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(snapshot, html);
    let n: i64 = c
        .query_row("SELECT count(*) FROM article_media", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}
#[test]
fn pagination_and_bulk_filter_count_are_stable() {
    let mut c = db();
    for i in 0..75 {
        library::save(
            &mut c,
            &format!("https://example.com/{i}"),
            ArrivalKind::Web,
            &i.to_string(),
            "Saved",
            None,
            None,
        )
        .unwrap();
    }
    let q = Query::for_scope(Scope::Inbox);
    let first = library::articles(&c, &q, 0).unwrap();
    let second = library::articles(&c, &q, 60).unwrap();
    assert_eq!(first.len(), 60);
    assert_eq!(second.len(), 15);
    assert!(!first.iter().any(|a| second.iter().any(|b| a.id == b.id)));
    assert!(library::delete_matching(&mut c, &q, 74).is_err());
    assert_eq!(library::counts(&c).unwrap().all, 75);
    assert_eq!(library::delete_matching(&mut c, &q, 75).unwrap(), 75);
}
#[test]
fn favorites_span_inbox_and_archive_without_changing_state() {
    let mut c = db();
    let mut save = |url: &str| {
        library::save(&mut c, url, ArrivalKind::Web, url, "Saved", None, None)
            .unwrap()
            .0
    };
    let (inbox, archived, plain) = (
        save("https://example.com/inbox"),
        save("https://example.com/archived"),
        save("https://example.com/plain"),
    );
    library::update(&c, &archived, None, Some(true)).unwrap();
    library::favorite(&c, &inbox, true).unwrap();
    library::favorite(&c, &archived, true).unwrap();
    let favorites = Query::for_scope(Scope::Favorites);
    let ids = |c: &rusqlite::Connection, q: &Query| {
        let mut ids: Vec<_> = library::articles(c, q, 0)
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0));
        ids
    };
    let mut expected = vec![inbox.clone(), archived.clone()];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    // Favorites ignores the read filter, like feed mode.
    assert_eq!(ids(&c, &favorites), expected);
    assert_eq!(library::matching_count(&c, &favorites).unwrap(), 2);
    let inbox_unread = ids(&c, &Query::for_scope(Scope::Inbox));
    assert!(inbox_unread.contains(&inbox) && inbox_unread.contains(&plain));
    let stamped = library::metadata(&c, &archived).unwrap();
    assert!(stamped.favorited_at.is_some() && stamped.archived_at.is_some());
    // Re-favoriting keeps the original stamp; unfavoriting leaves read/archive alone.
    library::favorite(&c, &archived, true).unwrap();
    assert_eq!(
        library::metadata(&c, &archived).unwrap().favorited_at,
        stamped.favorited_at
    );
    library::favorite(&c, &inbox, false).unwrap();
    assert_eq!(ids(&c, &favorites), vec![archived.clone()]);
    let a = library::metadata(&c, &inbox).unwrap();
    assert!(a.favorited_at.is_none() && a.archived_at.is_none() && a.read_at.is_none());
    // A deleted favorite leaves the list and a deliberate re-save starts fresh.
    library::delete(&mut c, std::slice::from_ref(&archived)).unwrap();
    assert!(ids(&c, &favorites).is_empty());
    assert!(library::favorite(&c, &archived, true).is_err());
    library::save(
        &mut c,
        "https://example.com/archived",
        ArrivalKind::Web,
        "again",
        "Saved",
        None,
        None,
    )
    .unwrap();
    assert!(
        library::metadata(&c, &archived)
            .unwrap()
            .favorited_at
            .is_none()
    );
}
#[test]
fn favorites_migration_upgrades_existing_library_once() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    db_compat::register(&c).unwrap();
    // A pre-favorites library: baseline schema and native migration 1 only.
    c.execute_batch(include_str!("../schema/web-001.sql"))
        .unwrap();
    c.execute_batch("INSERT INTO users(id,email) VALUES('00000000-0000-4000-8000-000000000001','local@reading-list.invalid'); CREATE TABLE native_schema_migrations(version INTEGER PRIMARY KEY CHECK(version>0), applied_at TEXT NOT NULL DEFAULT(now())); INSERT INTO native_schema_migrations(version) VALUES(1); INSERT INTO articles(id,user_id,url,title,site,archived_at) VALUES('old','00000000-0000-4000-8000-000000000001','https://example.com/old','Old','example.com',now());").unwrap();
    db_compat::initialize(&c).unwrap();
    db_compat::initialize(&c).unwrap();
    let old = library::metadata(&c, &ArticleId("old".into())).unwrap();
    assert!(old.favorited_at.is_none() && old.archived_at.is_some());
    let versions: i64 = c
        .query_row(
            "SELECT count(*) FROM native_schema_migrations WHERE version=3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(versions, 1);
    library::favorite(&c, &old.id, true).unwrap();
    assert_eq!(
        library::articles(&c, &Query::for_scope(Scope::Favorites), 0)
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn library_shelf_migration_moves_articles_to_the_archive_once() {
    let c = db();
    // A library from before migration 6, with two Library articles.
    c.execute_batch("INSERT INTO articles(id,user_id,url,title,site,shelf) VALUES('kept','00000000-0000-4000-8000-000000000001','https://example.com/kept','Kept','example.com','library'),('done','00000000-0000-4000-8000-000000000001','https://example.com/done','Done','example.com','library'),('next','00000000-0000-4000-8000-000000000001','https://example.com/next','Next','example.com','next'); UPDATE articles SET archived_at='2026-01-02T00:00:00.000Z',read_at=now() WHERE id='done'; DELETE FROM native_schema_migrations WHERE version=6;").unwrap();
    db_compat::initialize(&c).unwrap();
    db_compat::initialize(&c).unwrap();
    let kept = library::metadata(&c, &ArticleId("kept".into())).unwrap();
    assert!(kept.archived_at.is_some() && kept.read_at.is_none() && kept.shelf.is_none());
    let done = library::metadata(&c, &ArticleId("done".into())).unwrap();
    assert_eq!(
        done.archived_at.as_deref(),
        Some("2026-01-02T00:00:00.000Z")
    );
    assert!(done.read_at.is_some() && done.shelf.is_none());
    let next = library::metadata(&c, &ArticleId("next".into())).unwrap();
    assert_eq!((next.archived_at, next.shelf), (None, Some(Shelf::UpNext)));
    assert_eq!(library::serendipity(&c).unwrap(), Some(kept.id));
    let left: i64 = c
        .query_row(
            "SELECT count(*) FROM articles WHERE shelf='library'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}
#[test]
fn shelves_route_by_length_cap_up_next_and_feed_serendipity() {
    let mut c = db();
    let mut ids = Vec::new();
    for (i, (words, pages)) in [
        (0, None),
        (900, None),
        (2_501, None),
        (300, Some(5)),
        (300, Some(4)),
    ]
    .into_iter()
    .enumerate()
    {
        let (id, _) = library::save(
            &mut c,
            &format!("https://example.com/{i}"),
            ArrivalKind::Web,
            &format!("s{i}"),
            "Saved",
            None,
            None,
        )
        .unwrap();
        c.execute(
            "UPDATE articles SET word_count=?2,pdf_pages=?3 WHERE id=?1",
            params![id.0, words, pages],
        )
        .unwrap();
        ids.push(id);
    }
    let shelf = |c: &rusqlite::Connection, i: usize| library::metadata(c, &ids[i]).unwrap().shelf;
    let list = |c: &rusqlite::Connection, scope: Scope| -> Vec<ArticleId> {
        library::articles(c, &Query::for_scope(scope), 0)
            .unwrap()
            .into_iter()
            .map(|a| a.id)
            .collect()
    };
    // Unknown length waits in the Inbox only; long reads and 5+ page PDFs go deep.
    assert_eq!(
        (0..5).map(|i| shelf(&c, i)).collect::<Vec<_>>(),
        [
            None,
            Some(Shelf::QuickHits),
            Some(Shelf::DeepDives),
            Some(Shelf::DeepDives),
            Some(Shelf::QuickHits)
        ]
    );
    assert_eq!(list(&c, Scope::QuickHits).len(), 2);
    assert_eq!(list(&c, Scope::DeepDives).len(), 2);
    assert_eq!(list(&c, Scope::Inbox).len(), 5);
    // A chosen shelf overrides length.
    library::shelve(&mut c, &ids[2], Some(Shelf::QuickHits), None).unwrap();
    assert_eq!(shelf(&c, 2), Some(Shelf::QuickHits));
    // Serendipity draws only from the Archive.
    assert_eq!(library::serendipity(&c).unwrap(), None);
    // Archiving keeps an article unread, and Serendipity finds it.
    library::update(&c, &ids[3], None, Some(true)).unwrap();
    let archived = library::metadata(&c, &ids[3]).unwrap();
    assert!(archived.read_at.is_none() && archived.shelf.is_none());
    assert_eq!(list(&c, Scope::Archive), [ids[3].clone()]);
    assert_eq!(library::serendipity(&c).unwrap(), Some(ids[3].clone()));
    library::update(&c, &ids[3], Some(true), None).unwrap();
    assert_eq!(library::serendipity(&c).unwrap(), None);
    // Up Next takes an archived article back and holds at most its limit.
    library::shelve(&mut c, &ids[3], Some(Shelf::UpNext), None).unwrap();
    assert!(
        library::metadata(&c, &ids[3])
            .unwrap()
            .archived_at
            .is_none()
    );
    let mut queued = vec![ids[3].clone()];
    for i in 0..Shelf::UP_NEXT_LIMIT as usize - 1 {
        let (id, _) = library::save(
            &mut c,
            &format!("https://example.com/next/{i}"),
            ArrivalKind::Web,
            &format!("n{i}"),
            "Saved",
            None,
            None,
        )
        .unwrap();
        library::shelve(&mut c, &id, Some(Shelf::UpNext), None).unwrap();
        queued.push(id);
    }
    assert_eq!(
        library::up_next(&c).unwrap().len(),
        Shelf::UP_NEXT_LIMIT as usize
    );
    assert!(library::shelve(&mut c, &ids[0], Some(Shelf::UpNext), None).is_err());
    // Re-shelving a queued article is not an addition.
    library::shelve(&mut c, &queued[1], Some(Shelf::UpNext), None).unwrap();
    library::shelve(&mut c, &ids[0], Some(Shelf::UpNext), Some(&queued[1])).unwrap();
    let up_next: Vec<ArticleId> = library::up_next(&c)
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert!(up_next.contains(&ids[0]) && !up_next.contains(&queued[1]));
    // Finishing frees a place: reading or archiving takes it off Up Next.
    library::update(&c, &queued[2], Some(true), None).unwrap();
    library::update(&c, &queued[3], None, Some(true)).unwrap();
    assert_eq!(
        list(&c, Scope::UpNext).len(),
        Shelf::UP_NEXT_LIMIT as usize - 2
    );
    library::shelve(&mut c, &ids[4], Some(Shelf::UpNext), None).unwrap();
    library::shelve(&mut c, &ids[4], None, None).unwrap();
    assert_eq!(shelf(&c, 4), Some(Shelf::QuickHits));
}
