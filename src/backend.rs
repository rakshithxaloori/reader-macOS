use crate::{db_compat, domain::*, library};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferKind {
    Import,
    Export,
}

#[derive(Debug)]
pub enum TransferResult {
    ImportPreview(Vec<crate::imports::Progress>),
    Exported,
}

#[derive(Clone, Debug)]
pub enum Command {
    List {
        generation: u64,
        query: Query,
        offset: usize,
    },
    Reconcile {
        generation: u64,
        query: Query,
        loaded: usize,
    },
    Body {
        generation: u64,
        id: ArticleId,
    },
    CancelBody,
    RefreshBody {
        generation: u64,
        id: ArticleId,
    },
    RefreshSelected {
        generation: u64,
        id: ArticleId,
    },
    /// Keep the article's reading copy permanently, fetching it if needed.
    SaveLocalCopy {
        generation: u64,
        id: ArticleId,
    },
    RemoveLocalCopy(ArticleId),
    FetchedMetadata(Box<Article>),
    Summary,
    Save(String),
    Read {
        id: ArticleId,
        read: bool,
    },
    Archive {
        id: ArticleId,
        archived: bool,
    },
    Favorite {
        id: ArticleId,
        favorited: bool,
    },
    /// Put an article on a shelf (None: route it by length), optionally
    /// swapping `replace` out of a full Up Next.
    Shelve {
        id: ArticleId,
        shelf: Option<Shelf>,
        replace: Option<ArticleId>,
    },
    /// Open one random unread article from the Archive or the Library.
    Serendipity,
    /// Archive Inbox articles untouched for this many days.
    SweepInbox(u32),
    Delete(Vec<ArticleId>),
    DeleteMatching {
        query: Query,
        expected: u32,
    },
    ArchiveMatching(Query),
    Refetch(ArticleId),
    RefetchAll,
    AddFeed(String),
    Feed {
        id: FeedId,
        action: FeedAction,
    },
    Imports,
    StageImport {
        request_id: TransferId,
        path: PathBuf,
    },
    StartImport {
        id: String,
        retry: bool,
    },
    RemoveImport(String),
    Export {
        request_id: TransferId,
        path: PathBuf,
    },
    Quit,
}
#[derive(Debug)]
pub enum Event {
    List {
        generation: u64,
        offset: usize,
        articles: Vec<Article>,
        publications: Vec<crate::domain::Publication>,
        logos: Vec<(String, Vec<u8>)>,
        total: u32,
        has_more: bool,
    },
    Logos {
        generation: u64,
        logos: Vec<(String, Vec<u8>)>,
    },
    Body {
        generation: u64,
        body: Box<ArticleBody>,
        fetched_at: Option<String>,
        /// The copy shown is a saved local copy that never expires.
        local_copy: bool,
    },
    LocalCopyRemoved(ArticleId),
    BodyError {
        generation: u64,
        id: ArticleId,
        message: String,
    },
    SelectedMetadata {
        generation: u64,
        article: Option<Box<Article>>,
    },
    Summary {
        counts: Counts,
        feeds: Vec<Feed>,
        up_next: Vec<(ArticleId, String)>,
    },
    Open(ArticleId),
    Imports(Vec<crate::imports::Progress>),
    TransferFinished {
        request_id: TransferId,
        result: Result<TransferResult, String>,
    },
    Changed,
    Notice(String),
    Error(String),
}
pub struct Backend {
    pub commands: SyncSender<Command>,
    pub events: Receiver<Event>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Backend {
    pub fn spawn(path: PathBuf, ctx: egui::Context, offline: bool) -> Self {
        let (commands, rx) = mpsc::sync_channel(64);
        let (tx, events) = mpsc::sync_channel(64);
        let worker = thread::spawn(move || {
            let mut c = match db_compat::open(&path).and_then(|c| {
                db_compat::initialize(&c)?;
                Ok(c)
            }) {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(Event::Error(format!("{e:#}")));
                    ctx.request_repaint();
                    return;
                }
            };
            let mut reader = crate::loader::spawn(path.clone(), offline, tx.clone(), ctx.clone());
            let mut icons = crate::icons::spawn(path.clone(), offline, tx.clone(), ctx.clone());
            let mut importing = true;
            let mut delivered_logos = std::collections::HashSet::new();
            loop {
                let command = if importing {
                    match rx.recv_timeout(std::time::Duration::from_millis(500)) {
                        Ok(c) => Some(c),
                        Err(mpsc::RecvTimeoutError::Timeout) => None,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(c) => Some(c),
                        Err(_) => break,
                    }
                };
                let Some(command) = command else {
                    match crate::imports::run_batch(&mut c) {
                        Ok(ran) => {
                            importing = crate::imports::active(&c).unwrap_or(false);
                            if ran {
                                let progress = crate::imports::list(&c);
                                if let Ok(progress) = progress {
                                    if tx.send(Event::Imports(progress)).is_err() {
                                        return;
                                    }
                                    ctx.request_repaint();
                                }
                                if tx.send(Event::Changed).is_err() {
                                    return;
                                }
                                ctx.request_repaint();
                            }
                        }
                        Err(e) => {
                            importing = false;
                            if let Ok(progress) = crate::imports::list(&c) {
                                let _ = tx.send(Event::Imports(progress));
                            }
                            if tx
                                .send(Event::Error(format!("Import stopped: {e:#}")))
                                .is_err()
                            {
                                return;
                            }
                            ctx.request_repaint();
                        }
                    }
                    continue;
                };
                if matches!(command, Command::Quit) {
                    break;
                }
                if let Command::Body { generation, id } = command {
                    if reader
                        .commands
                        .try_send(crate::loader::Command::Open {
                            generation,
                            id: id.clone(),
                            refresh: false,
                            keep: false,
                        })
                        .is_err()
                    {
                        let _ = tx.send(Event::BodyError {
                            generation,
                            id,
                            message: "Reader queue is full. Retry the article.".into(),
                        });
                        ctx.request_repaint();
                    } else if let Err(e) = library::touch(&c, &id) {
                        let _ = tx.send(Event::Error(format!("{e:#}")));
                        ctx.request_repaint();
                    }
                    continue;
                }
                let (open, command) = match command {
                    Command::RefreshBody { generation, id } => {
                        (Some((generation, id, true, false)), None)
                    }
                    Command::SaveLocalCopy { generation, id } => {
                        (Some((generation, id, false, true)), None)
                    }
                    command => (None, Some(command)),
                };
                if let Some((generation, id, refresh, keep)) = open {
                    if reader
                        .commands
                        .try_send(crate::loader::Command::Open {
                            generation,
                            id: id.clone(),
                            refresh,
                            keep,
                        })
                        .is_err()
                    {
                        let _ = tx.send(Event::BodyError {
                            generation,
                            id,
                            message: "Reader queue is full. Retry the article.".into(),
                        });
                        ctx.request_repaint();
                    }
                    continue;
                }
                let Some(command) = command else {
                    continue;
                };
                if matches!(command, Command::CancelBody) {
                    let _ = reader.commands.try_send(crate::loader::Command::Cancel);
                    continue;
                }
                if matches!(command, Command::StartImport { .. }) {
                    importing = true;
                }
                let result = dispatch(&mut c, command);
                match result {
                    Ok(events) => {
                        for mut event in events {
                            if let Event::List {
                                generation,
                                articles,
                                logos,
                                publications,
                                ..
                            } = &mut event
                                && db_compat::is_lean(&c).unwrap_or(false)
                            {
                                // Visible article rows first, then grouped
                                // publication rows; the icon worker dedupes hosts.
                                let mut requests = crate::icons::requests(articles);
                                requests.extend(crate::icons::host_requests(publications));
                                // The window keeps every icon it is sent, so each
                                // is read from the cache and validated only once.
                                requests.retain(|r| !delivered_logos.contains(&r.key()));
                                match crate::icons::cached(&c, &requests) {
                                    Ok(cached) => *logos = cached,
                                    Err(e) => {
                                        let _ = tx.send(Event::Error(format!("{e:#}")));
                                    }
                                }
                                delivered_logos.extend(logos.iter().map(|(key, _)| key.clone()));
                                requests.retain(|r| !logos.iter().any(|(key, _)| *key == r.key()));
                                for article in articles {
                                    article.logo_url = crate::icons::identity(article);
                                }
                                icons.batch(*generation, requests);
                            }
                            if tx.send(event).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        if tx.send(Event::Error(format!("{e:#}"))).is_err() {
                            return;
                        }
                    }
                }
                ctx.request_repaint();
            }
            reader.shutdown();
            icons.shutdown();
        });
        Self {
            commands,
            events,
            thread: Some(worker),
        }
    }
    pub fn send(&self, cmd: Command) -> Result<(), String> {
        self.commands
            .try_send(cmd)
            .map_err(|e| format!("Database command could not be queued: {e}"))
    }
    pub fn shutdown(&mut self) {
        let (_, empty) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.events, empty));
        let _ = self.commands.send(Command::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
fn dispatch(c: &mut rusqlite::Connection, cmd: Command) -> anyhow::Result<Vec<Event>> {
    let event = match cmd {
        Command::List {
            generation,
            query,
            offset,
        } => {
            let articles = library::articles(c, &query, offset)?;
            // A further page keeps the publications its first page listed.
            let publications = if offset == 0 {
                library::publications(c, &query)?
            } else {
                vec![]
            };
            let logos = library::logos(c, &articles)?;
            let total = library::matching_count(c, &query)?;
            Event::List {
                generation,
                offset,
                articles,
                logos,
                publications,
                total,
                has_more: offset + 60 < total as usize,
            }
        }
        Command::Reconcile {
            generation,
            query,
            loaded,
        } => {
            let snapshot = c.unchecked_transaction()?;
            let total = library::matching_count(&snapshot, &query)?;
            // Every loaded page in one statement: paging with OFFSET rescanned
            // all earlier rows for each page.
            let window = loaded.clamp(60, 1_000_000).div_ceil(60) * 60;
            let articles = library::articles_window(&snapshot, &query, 0, window)?;
            let has_more = articles.len() < (total as usize);
            let publications = library::publications(&snapshot, &query)?;
            let logos = library::logos(&snapshot, &articles)?;
            Event::List {
                generation,
                offset: 0,
                logos,
                articles,
                publications,
                total,
                has_more,
            }
        }
        Command::Body { generation, id } => Event::Body {
            generation,
            body: Box::new(library::body(c, &id)?),
            fetched_at: None,
            local_copy: false,
        },
        Command::CancelBody => return Ok(vec![]),
        Command::RefreshBody { .. } | Command::SaveLocalCopy { .. } => return Ok(vec![]),
        Command::RemoveLocalCopy(id) => {
            if db_compat::is_lean(c)? && crate::storage::database_path(c)?.is_some() {
                crate::storage::Storage::for_database(c)?.saved_remove(&id.0)?;
            }
            Event::LocalCopyRemoved(id)
        }
        Command::RefreshSelected { generation, id } => {
            let article = match library::metadata(c, &id) {
                Ok(a) => Some(Box::new(a)),
                Err(e)
                    if e.downcast_ref::<rusqlite::Error>()
                        .is_some_and(|e| matches!(e, rusqlite::Error::QueryReturnedNoRows)) =>
                {
                    None
                }
                Err(e) => return Err(e),
            };
            Event::SelectedMetadata {
                generation,
                article,
            }
        }
        Command::FetchedMetadata(article) => {
            if db_compat::is_lean(c)? {
                let storage = crate::storage::Storage::for_database(c)?;
                let _reservation = storage.require(131072)?;
                let changed=c.execute("UPDATE articles SET title=?3,author=?4,site=?5,excerpt=?6,word_count=?7,status=?8,error=?9,published_at=COALESCE(?10,published_at) WHERE user_id=?1 AND id=?2 AND deleted_at IS NULL AND (title IS NOT ?3 OR author IS NOT ?4 OR site IS NOT ?5 OR excerpt IS NOT ?6 OR word_count IS NOT ?7 OR status IS NOT ?8 OR error IS NOT ?9 OR published_at IS NOT COALESCE(?10,published_at))",rusqlite::params![OWNER,article.id.0,article.title,article.author,article.site,article.excerpt,article.word_count,article.status.as_str(),article.error,article.published_at])?;
                if changed > 0 {
                    return Ok(vec![Event::Changed]);
                }
            }
            return Ok(vec![]);
        }
        Command::Summary => Event::Summary {
            counts: library::counts(c)?,
            feeds: library::feeds(c)?,
            up_next: library::up_next(c)?,
        },
        Command::Save(url) => {
            library::save(c, &url, ArrivalKind::Web, &url, "Saved link", None, None)?;
            Event::Changed
        }
        Command::Read { id, read } => {
            library::update(c, &id, Some(read), None)?;
            Event::Changed
        }
        Command::Archive { id, archived } => {
            library::update(c, &id, None, Some(archived))?;
            Event::Changed
        }
        Command::Favorite { id, favorited } => {
            library::favorite(c, &id, favorited)?;
            Event::Changed
        }
        Command::Shelve { id, shelf, replace } => {
            library::shelve(c, &id, shelf, replace.as_ref())?;
            Event::Changed
        }
        Command::SweepInbox(days) => {
            let n = library::sweep_inbox(c, days)?;
            if n == 0 {
                return Ok(vec![]);
            }
            let articles = if n == 1 { "article" } else { "articles" };
            return Ok(vec![
                Event::Changed,
                Event::Notice(format!(
                    "Archived {} Inbox {articles} untouched for {days} days",
                    count_label(n as u64)
                )),
            ]);
        }
        Command::Serendipity => match library::serendipity(c)? {
            Some(id) => Event::Open(id),
            None => Event::Notice("No unread articles in the Archive or Library".into()),
        },
        Command::Delete(ids) => {
            library::delete(c, &ids)?;
            Event::Changed
        }
        Command::DeleteMatching { query, expected } => {
            library::delete_matching(c, &query, expected)?;
            Event::Changed
        }
        Command::ArchiveMatching(query) => {
            library::archive_matching(c, &query)?;
            Event::Changed
        }
        Command::Refetch(id) => {
            library::enqueue(c, "article", &id.0)?;
            Event::Notice("Article queued for re-fetch".into())
        }
        Command::RefetchAll => {
            let n = library::refetch_all(c)?;
            Event::Notice(format!("{n} articles queued for re-fetch"))
        }
        Command::AddFeed(url) => {
            library::add_feed(c, &url)?;
            Event::Changed
        }
        Command::Feed { id, action } => {
            library::update_feed(c, &id, action)?;
            Event::Changed
        }
        Command::Imports => Event::Imports(crate::imports::list(c)?),
        Command::StageImport { request_id, path } => Event::TransferFinished {
            request_id,
            result: crate::imports::stage(c, &path)
                .and_then(|_| crate::imports::list(c))
                .map(TransferResult::ImportPreview)
                .map_err(|error| format!("{error:#}")),
        },
        Command::StartImport { id, retry } => {
            crate::imports::start(c, &id, retry)?;
            Event::Imports(crate::imports::list(c)?)
        }
        Command::RemoveImport(id) => {
            crate::imports::remove(c, &id)?;
            Event::Imports(crate::imports::list(c)?)
        }
        Command::Export { request_id, path } => Event::TransferFinished {
            request_id,
            result: crate::exports::export(c, &path)
                .map(|_| TransferResult::Exported)
                .map_err(|error| format!("{error:#}")),
        },
        Command::Quit => return Ok(vec![]),
    };
    Ok(vec![event])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_transfer_success_and_errors_keep_their_request_identity() {
        let directory = tempfile::tempdir().unwrap();
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        db_compat::register(&connection).unwrap();
        db_compat::initialize(&connection).unwrap();
        for (request_id, command) in [
            (
                TransferId(17),
                Command::StageImport {
                    request_id: TransferId(17),
                    path: directory.path().join("missing.csv"),
                },
            ),
            (
                TransferId(18),
                Command::Export {
                    request_id: TransferId(18),
                    path: directory.path().join("missing-folder/library.zip"),
                },
            ),
        ] {
            let events = dispatch(&mut connection, command).unwrap();
            assert!(
                matches!(events.as_slice(), [Event::TransferFinished { request_id: actual, result: Err(message) }] if *actual == request_id && !message.is_empty())
            );
        }
        let input = directory.path().join("reading.csv");
        std::fs::write(
            &input,
            "url,title\nhttps://example.org/article,A synthetic article\n",
        )
        .unwrap();
        let events = dispatch(
            &mut connection,
            Command::StageImport {
                request_id: TransferId(19),
                path: input,
            },
        )
        .unwrap();
        assert!(
            matches!(events.as_slice(), [Event::TransferFinished { request_id: TransferId(19), result: Ok(TransferResult::ImportPreview(runs)) }] if runs.len() == 1 && runs[0].state == "preview" && runs[0].total == 1)
        );
    }

    #[test]
    fn fetched_metadata_reconciles_rows_once_without_resetting_read_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = db_compat::open(&dir.path().join("library.sqlite3")).unwrap();
        db_compat::initialize_lean(&c).unwrap();
        let (id, _) = library::save(
            &mut c,
            "https://example.org/new",
            ArrivalKind::Web,
            "metadata-reconcile",
            "Saved",
            Some("Preview title"),
            None,
        )
        .unwrap();
        library::update(&c, &id, Some(true), None).unwrap();
        let mut article = library::metadata(&c, &id).unwrap();
        let read_at = article.read_at.clone();
        article.title = "Fetched title".into();
        article.excerpt = "Fetched preview".into();
        article.word_count = 690;
        article.status = CopyStatus::Saved;
        let events = dispatch(&mut c, Command::FetchedMetadata(Box::new(article.clone()))).unwrap();
        assert!(matches!(&events[..], [Event::Changed]));
        let row = library::metadata(&c, &id).unwrap();
        assert_eq!(row.title, "Fetched title");
        assert_eq!(row.minutes(), 3);
        assert_eq!(row.read_at, read_at);
        let revision: i64 = c
            .query_row(
                "SELECT library_revision FROM users WHERE id=?1",
                [OWNER],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            dispatch(&mut c, Command::FetchedMetadata(Box::new(article)))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            c.query_row(
                "SELECT library_revision FROM users WHERE id=?1",
                [OWNER],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            revision
        );
    }
}
