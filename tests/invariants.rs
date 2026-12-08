//! Implicit invariants, checked against the real code.
//!
//! Each test asserts one invariant. Tests named for a fixed counterexample
//! failed on v0.3.9 and pass since the fix (see docs/invariants.md).
use macos_read_later::{
    db_compat,
    domain::*,
    intake::{self, Fetcher},
    library, network, storage,
    updater::{self, Version},
    whatsapp,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

/// Deterministic xorshift, so every failure is reproducible from its seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

fn db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    db_compat::register(&c).unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    db_compat::initialize_lean(&c).unwrap();
    intake::initialize(&c).unwrap();
    c
}

// ---------------------------------------------------------------- URLs

fn url_like(rng: &mut Rng) -> String {
    const SCHEMES: &[&str] = &[
        "http://",
        "https://",
        "HTTP://",
        "HtTpS://",
        "http:",
        "https:/",
        "ftp://",
        " https://",
        "\thttp://",
    ];
    const HOSTS: &[&str] = &[
        "example.org",
        "EXAMPLE.org",
        "example.org.",
        "xn--bcher-kva.example",
        "bücher.example",
        "a.b.c.d.example",
        "1.2.3.4",
        "0x7f.1",
        "2130706433",
        "[2001:4860::1]",
        "[::1]",
        "[::ffff:10.0.0.1]",
        "localhost",
        "foo.local",
        "%65xample.org",
        "exa%41mple.org",
        "8.8.8.8",
        "user:pw@example.org",
        "example.org:80",
        "example.org:443",
        "example.org:8080",
        "[2002:c0a8:101::]",
    ];
    const PIECES: &[&str] = &[
        "/",
        "//",
        "/a",
        "/A",
        "/./",
        "/../",
        "/%2e/",
        "/%2E%2E/",
        "\\",
        "/%20",
        "/ ",
        "/é",
        "/%C3%A9",
        "?",
        "?a=1",
        "?a=1&b=2",
        "?q=%zz",
        "?é",
        "#",
        "#frag",
        "#a#b",
        "/index.html",
        "/;p",
        "/%00",
        "/x?y#z",
        "\n",
        "\t",
        "/..",
        "/.",
        "?#",
        "%",
        "/~user",
        "/%7Euser",
        "@",
        ":",
        "[",
        "]",
    ];
    let mut s = String::from(rng.pick(SCHEMES));
    s.push_str(rng.pick(HOSTS));
    for _ in 0..rng.below(6) {
        s.push_str(rng.pick(PIECES));
    }
    s
}

/// Article dedup rests on `UNIQUE(user_id,url)` over `normalize_url` output, and
/// RSS replay and imports normalize already-normalized URLs again. So
/// normalization must be idempotent, drop fragments and accept its own output.
#[test]
fn normalize_url_is_idempotent_and_fragment_free() {
    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let mut accepted = 0;
    for _ in 0..300_000 {
        let input = url_like(&mut rng);
        if let Ok(once) = network::normalize_url(&input) {
            accepted += 1;
            assert!(once.fragment().is_none(), "{input:?}");
            let twice = network::normalize_url(once.as_str())
                .unwrap_or_else(|e| panic!("{input:?} -> {once} rejected on renormalize: {e}"));
            assert_eq!(once, twice, "not idempotent for {input:?}");
            assert!(matches!(once.scheme(), "http" | "https"));
            assert!(once.username().is_empty() && once.password().is_none());
        }
    }
    assert!(accepted > 10_000, "generator too weak: {accepted}");
}

// ---------------------------------------------------------------- WhatsApp

/// `bare_jid` strips a device suffix. Stored chat/sender columns hold its
/// output, so applying it again should change nothing.
#[test]
fn bare_jid_is_idempotent() {
    for jid in [
        "1:2:3@s.whatsapp.net",
        "15551234567:12@s.whatsapp.net",
        "123@lid",
    ] {
        let once = whatsapp::bare_jid(jid);
        assert_eq!(whatsapp::bare_jid(&once), once, "{jid}");
    }
}

/// A WhatsApp message is identified by (bare chat, bare sender, id): replay of
/// the same message from another device must map to the same key, and distinct
/// triples must not collide through concatenation ambiguity.
#[test]
fn source_key_is_device_stable_and_unambiguous() {
    assert_eq!(
        whatsapp::source_key("1555:3@s.whatsapp.net", "1555:7@s.whatsapp.net", "ID"),
        whatsapp::source_key("1555@s.whatsapp.net", "1555@s.whatsapp.net", "ID")
    );
    // Exhaustive over all splits of short strings: same concatenation, different
    // fields must give different keys (the encoding is length-prefixed).
    let alphabet = ["", "a", "ab", "a@", "@b", "ab@c"];
    let mut seen = BTreeMap::new();
    for chat in alphabet {
        for sender in alphabet {
            for id in alphabet {
                let triple = (
                    whatsapp::bare_jid(chat),
                    whatsapp::bare_jid(sender),
                    id.to_owned(),
                );
                let key = whatsapp::source_key(chat, sender, id);
                if let Some(previous) = seen.insert(key, triple.clone()) {
                    assert_eq!(previous, triple, "two triples share a key");
                }
            }
        }
    }
}

fn owner() -> whatsapp::VerifiedOwner {
    whatsapp::VerifiedOwner::verify(
        "15551234567",
        "15551234567:4@s.whatsapp.net",
        Some("999:4@lid"),
        1_000,
    )
    .unwrap()
}
fn arrival<'a>(text: &'a str, chat: &'a str, sender: &'a str) -> whatsapp::Arrival<'a> {
    whatsapp::Arrival {
        chat,
        sender,
        alternate_chat: None,
        outgoing: true,
        group: false,
        historical: false,
        id: "M1",
        timestamp: 2_000,
        text,
    }
}

/// Only the owner's own "save <url>" / "<url> save" note to self is a command,
/// and whatever it yields is already a normalized, savable URL.
#[test]
fn self_chat_command_accepts_only_the_owner_save_note() {
    let me = "15551234567@s.whatsapp.net";
    let mut rng = Rng(0xabad_1dea_0000_0001);
    for _ in 0..50_000 {
        let url = url_like(&mut rng);
        let words = ["save", "SAVE", "Save", "please", "", "save save"];
        let w = rng.pick(&words);
        let text = if rng.below(2) == 0 {
            format!("{w} {url}")
        } else {
            format!("{url} {w}")
        };
        if let Some(u) = whatsapp::self_chat_command(&owner(), &arrival(&text, me, me), 2_000) {
            assert_eq!(network::normalize_url(u.as_str()).unwrap(), u);
            let parts: Vec<_> = text.split_whitespace().collect();
            assert_eq!(parts.len(), 2, "{text:?}");
            assert!(
                parts.iter().any(|p| p.eq_ignore_ascii_case("save")),
                "{text:?}"
            );
        }
        // Anyone else's chat, or someone else's message, never triggers a save.
        for (chat, sender) in [
            ("1666@s.whatsapp.net", me),
            (me, "1666@s.whatsapp.net"),
            ("1@g.us", me),
        ] {
            assert!(
                whatsapp::self_chat_command(&owner(), &arrival(&text, chat, sender), 2_000)
                    .is_none()
            );
        }
    }
    let mut early = arrival("save https://example.org/", me, me);
    early.timestamp = 999;
    assert!(
        whatsapp::self_chat_command(&owner(), &early, 2_000).is_none(),
        "before activation"
    );
}

// ---------------------------------------------------------------- Updater

/// The updater offers a release only if it is strictly newer, and a tag it
/// writes is a tag it can read back.
#[test]
fn version_tags_round_trip_and_ordering_is_lexicographic() {
    let mut rng = Rng(0x7777_0000_1111_2222);
    for _ in 0..200_000 {
        let part = |rng: &mut Rng| match rng.below(4) {
            0 => rng.next() % 10,
            1 => rng.next() % 1000,
            2 => 999_999_999,
            _ => rng.next() % 1_000_000_000,
        };
        let v = Version(part(&mut rng), part(&mut rng), part(&mut rng));
        assert_eq!(Version::parse(&v.to_string()), Some(v));
        assert_eq!(Version::parse(&v.tag()), Some(v));
        let w = Version(part(&mut rng), part(&mut rng), part(&mut rng));
        assert_eq!(
            updater::newer(w, v).is_some(),
            (w.0, w.1, w.2) > (v.0, v.1, v.2)
        );
        assert!(updater::newer(v, v).is_none());
    }
    for bad in [
        "",
        "v",
        "1.2",
        "1.2.3.4",
        "1.2.3-beta",
        "+1.2.3",
        "1..3",
        "vv1.2.3",
        " 1.2.3",
        "1.2.3 ",
        "1234567890.0.0",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad:?}");
    }
}

// ---------------------------------------------------------------- Library model

#[derive(Clone, Debug, Default, PartialEq)]
struct Model {
    read: bool,
    archived: bool,
    favorite: bool,
    deleted: bool,
    shelf: Option<&'static str>,
}

/// Random operation sequences against a tiny model of an article's state.
/// Invariants: one row per normalized URL; counts partition the library;
/// deleted articles are invisible and have no article job; archiving keeps
/// read state; reading or archiving takes an article off Up Next; the to-read
/// shelves unarchive; the Library leaves the Inbox; a deliberate re-save of a
/// deleted article restores it as new unread and unshelved;
/// RSS never resurrects a deleted article.
#[test]
fn library_state_machine_matches_model() {
    let urls = [
        "https://example.org/a",
        "https://example.org/a#x",
        "https://EXAMPLE.org/b",
        "https://example.org/c",
    ];
    let canonical = |u: &str| network::normalize_url(u).unwrap().to_string();
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut c = db();
        let mut model: BTreeMap<String, (ArticleId, Model)> = BTreeMap::new();
        let mut key = 0;
        for _ in 0..120 {
            let url = urls[rng.below(urls.len())];
            let canon = canonical(url);
            match rng.below(8) {
                0 | 1 => {
                    key += 1;
                    let kind =
                        [ArrivalKind::Web, ArrivalKind::WhatsApp, ArrivalKind::Rss][rng.below(3)];
                    let (id, _) =
                        library::save(&mut c, url, kind, &format!("feed:{key}"), "L", None, None)
                            .unwrap();
                    let entry = model
                        .entry(canon.clone())
                        .or_insert_with(|| (id.clone(), Model::default()));
                    assert_eq!(entry.0, id, "one article per normalized URL");
                    if entry.1.deleted && kind != ArrivalKind::Rss {
                        entry.1 = Model::default();
                    }
                }
                2 | 3 => {
                    if let Some((id, m)) = model.get_mut(&canon) {
                        let read = [None, Some(true), Some(false)][rng.below(3)];
                        let archived = [None, Some(true), Some(false)][rng.below(3)];
                        let result = library::update(&c, id, read, archived);
                        if m.deleted {
                            assert!(result.is_err());
                            continue;
                        }
                        result.unwrap();
                        if let Some(r) = read {
                            m.read = r;
                        }
                        if let Some(a) = archived {
                            m.archived = a;
                        }
                        if (read == Some(true) || archived == Some(true)) && m.shelf == Some("next")
                        {
                            m.shelf = None;
                        }
                    }
                }
                4 => {
                    if let Some((id, m)) = model.get_mut(&canon) {
                        let f = rng.below(2) == 0;
                        let result = library::favorite(&c, id, f);
                        if m.deleted {
                            assert!(result.is_err());
                        } else {
                            result.unwrap();
                            m.favorite = f;
                        }
                    }
                }
                6 => {
                    if let Some((id, m)) = model.get_mut(&canon) {
                        let shelf = [
                            None,
                            Some(Shelf::UpNext),
                            Some(Shelf::QuickHits),
                            Some(Shelf::DeepDives),
                            Some(Shelf::Library),
                        ][rng.below(5)];
                        let result = library::shelve(&mut c, id, shelf, None);
                        if m.deleted {
                            assert!(result.is_err());
                        } else {
                            result.unwrap();
                            m.shelf = shelf.map(Shelf::as_str);
                            if shelf.is_some_and(|s| s != Shelf::Library) {
                                m.archived = false;
                            }
                        }
                    }
                }
                5 => {
                    if let Some((id, m)) = model.get_mut(&canon) {
                        let n = library::delete(&mut c, std::slice::from_ref(id)).unwrap();
                        assert_eq!(n, usize::from(!m.deleted));
                        m.deleted = true;
                    }
                }
                _ => {}
            }
            // Compare the whole library with the model after every step.
            let rows: u32 = c
                .query_row("SELECT count(*) FROM articles", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows as usize, model.len());
            for (url, (id, m)) in &model {
                let (db_url, read, archived, fav, deleted, shelf): (
                    String,
                    bool,
                    bool,
                    bool,
                    bool,
                    Option<String>,
                ) = c
                    .query_row(
                        "SELECT url,read_at IS NOT NULL,archived_at IS NOT NULL,favorited_at IS NOT NULL,deleted_at IS NOT NULL,shelf FROM articles WHERE id=?1",
                        [&id.0],
                        |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        },
                    )
                    .unwrap();
                assert_eq!(&db_url, url);
                assert_eq!(deleted, m.deleted, "seed {seed} {url}");
                if !m.deleted {
                    assert_eq!(
                        (read, archived, fav, shelf.as_deref()),
                        (m.read, m.archived, m.favorite, m.shelf),
                        "seed {seed} {url}"
                    );
                } else {
                    let jobs: u32 = c
                        .query_row(
                            "SELECT count(*) FROM jobs WHERE kind='article' AND target_id=?1",
                            [&id.0],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert_eq!(jobs, 0, "deleted article keeps an intake job");
                }
            }
            let counts = library::counts(&c).unwrap();
            let live: Vec<_> = model.values().filter(|(_, m)| !m.deleted).collect();
            assert_eq!(counts.all as usize, live.len());
            assert_eq!(counts.inbox + counts.archive, counts.all);
            assert_eq!(
                counts.archive as usize,
                live.iter().filter(|(_, m)| m.archived).count()
            );
            assert_eq!(
                counts.unread as usize,
                live.iter().filter(|(_, m)| !m.archived && !m.read).count()
            );
            // The Inbox lists agree with the model; the Library leaves the Inbox.
            let inbox = |read: bool| {
                live.iter()
                    .filter(|(_, m)| !m.archived && m.read == read && m.shelf != Some("library"))
                    .count() as u32
            };
            let mut q = Query::for_scope(Scope::Inbox);
            assert_eq!(library::matching_count(&c, &q).unwrap(), inbox(false));
            q.read = ReadFilter::Read;
            assert_eq!(library::matching_count(&c, &q).unwrap(), inbox(true));
            let library_count = live
                .iter()
                .filter(|(_, m)| m.shelf == Some("library"))
                .count() as u32;
            assert_eq!(
                library::matching_count(&c, &Query::for_scope(Scope::Library)).unwrap(),
                library_count
            );
        }
    }
}

// ---------------------------------------------------------------- Storage

fn digest(id: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(id.as_bytes()))
}
fn copy(text: &str) -> storage::CachedArticle {
    storage::CachedArticle {
        html: format!("<p>{text}</p>"),
        media: vec![],
        status: CopyStatus::Saved,
        error: None,
        word_count: 1,
        fetched_at: "2026-01-01T00:00:00Z".into(),
    }
}

/// "A saved local copy never expires or gets evicted; it is removed only on
/// request or deletion." `saved_put` replaces a copy by renaming the old one to
/// a hidden `.previous` and the new one into place. After a crash between those
/// two renames, startup recovery must put `.previous` back.
#[test]
fn saved_copy_survives_a_crash_during_replacement() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    storage.saved_put("A", &copy("kept")).unwrap();
    // Reproduce the on-disk state right after `rename(target, previous)`.
    let saved = root.path().join("saved-copies");
    let name = digest("A");
    std::fs::rename(saved.join(&name), saved.join(format!(".{name}.previous"))).unwrap();
    drop(storage);
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    let kept = storage
        .saved_get("A")
        .unwrap()
        .expect("saved copy lost by recovery");
    assert_eq!(kept.html, "<p>kept</p>");
    // A crash after both renames keeps the new copy and drops the old one.
    storage.saved_put("A", &copy("new")).unwrap();
    std::fs::create_dir(saved.join(format!(".{name}.previous"))).unwrap();
    std::fs::create_dir(saved.join(format!(".{name}.pending"))).unwrap();
    drop(storage);
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    assert_eq!(storage.saved_get("A").unwrap().unwrap().html, "<p>new</p>");
    let hidden = std::fs::read_dir(&saved)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with('.')
        })
        .count();
    assert_eq!(hidden, 0);
}

/// Generations fence stale downloads. One is added per archived or deleted
/// article, and the whole index must stay under 2,000,000 bytes. On v0.3.9,
/// after 48,777 archives/deletes every `invalidate` failed, and with it every
/// archive and delete. Now the map folds into a floor and stays bounded.
#[test]
fn cache_index_stays_bounded_as_articles_are_archived() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    // Write the index directly instead of 48,000 fsynced invalidations.
    let mut generations = serde_json::Map::new();
    let mut n = 0u64;
    let mut len = r#"{"clock":0,"entries":{},"generations":{}}"#.len();
    // Each entry serializes as "<36-char id>":1, (41 bytes).
    while len + 41 < 2_000_000 - 100 {
        generations.insert(format!("{:08x}-0000-4000-8000-{:012x}", n, n), 1.into());
        n += 1;
        len += 41;
    }
    let index = serde_json::json!({"clock":0,"entries":{},"generations":generations});
    std::fs::write(
        root.path().join("article-cache-index.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    // A download that began before all of these archives must still be fenced.
    let stale = storage
        .cache_generation("00000000-0000-4000-8000-000000000000")
        .unwrap();
    storage
        .invalidate("00000000-0000-4000-8000-000000000000")
        .unwrap();
    for i in 0..10 {
        storage
            .invalidate(&format!("ffffffff-0000-4000-8000-{i:012x}"))
            .unwrap_or_else(|e| panic!("archive #{} after {n} earlier ones fails: {e}", i + 1));
    }
    let size = std::fs::metadata(root.path().join("article-cache-index.json"))
        .unwrap()
        .len();
    assert!(size < 1_000_000, "index is {size} bytes after folding");
    assert!(
        !storage
            .cache_put(
                "00000000-0000-4000-8000-000000000000",
                stale,
                false,
                copy("late")
            )
            .unwrap()
    );
}

/// Folding generations never lowers one, so a download that began before an
/// archive cannot land after it, across any number of folds.
#[test]
fn cache_generations_never_decrease_across_folds() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    let mut generations = serde_json::Map::new();
    for n in 0..10_000u64 {
        generations.insert(format!("id-{n}"), (n % 7 + 1).into());
    }
    let index = serde_json::json!({"clock":0,"entries":{},"generations":generations});
    std::fs::write(
        root.path().join("article-cache-index.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
    let before: Vec<u64> = (0..20)
        .map(|n| storage.cache_generation(&format!("id-{n}")).unwrap())
        .collect();
    let stale = storage.cache_generation("id-3").unwrap();
    storage.invalidate("id-3").unwrap();
    storage.invalidate("new").unwrap(); // crosses the fold limit
    for (n, before) in before.iter().enumerate() {
        assert!(storage.cache_generation(&format!("id-{n}")).unwrap() >= *before);
    }
    assert!(storage.cache_generation("id-3").unwrap() > stale);
    assert!(
        !storage
            .cache_put("id-3", stale, false, copy("late"))
            .unwrap()
    );
    let fresh = storage.cache_generation("id-3").unwrap();
    assert!(
        storage
            .cache_put("id-3", fresh, false, copy("now"))
            .unwrap()
    );
}

/// The disposable cache never holds more than CACHE_BYTES on disk after a put.
#[test]
fn article_cache_stays_within_its_bound() {
    let root = tempfile::tempdir().unwrap();
    let storage = storage::Storage::new(root.path(), 0).unwrap();
    let mut rng = Rng(42);
    for i in 0..60 {
        let size = [10_000usize, 900_000, 3_000_000, 5_242_880][rng.below(4)];
        let article = storage::CachedArticle {
            media: vec![storage::CachedMedia {
                id: "m".into(),
                mime_type: "image/png".into(),
                bytes: vec![7; size],
            }],
            ..copy("x")
        };
        let id = format!("article-{}", rng.below(20));
        let generation = storage.cache_generation(&id).unwrap();
        storage.cache_put(&id, generation, false, article).unwrap();
        let cache = storage::measured_bytes(&root.path().join("article-cache")).unwrap();
        assert!(
            cache <= storage::CACHE_BYTES,
            "step {i}: cache {cache} bytes"
        );
        if rng.below(5) == 0 {
            // A racing archive bumps the generation; the stale put must not land.
            let stale = storage.cache_generation(&id).unwrap();
            storage.invalidate(&id).unwrap();
            assert!(!storage.cache_put(&id, stale, false, copy("late")).unwrap());
            assert!(storage.cache_get(&id).unwrap().is_none());
        }
    }
}

// ---------------------------------------------------------------- Intake

/// The intake worker is fenced by `intake.lock`, then by the `worker_leader`
/// row. A crash leaves that row behind. Its PID may since belong to another
/// process (even this one); holding the lock, the worker must still take over.
#[test]
fn stale_leader_with_reused_pid_does_not_block_intake() {
    let mut c = db();
    c.execute(
        "INSERT INTO worker_leader(id,token,process_id,heartbeat_at,lease_until) VALUES(1,'crashed',?1,'2000-01-01T00:00:00.000Z','2000-01-01T00:00:30.000Z')",
        [std::process::id()],
    )
    .unwrap();
    // The actor claims only while holding intake.lock, which proves the row is stale.
    let lock = tempfile::tempfile().unwrap();
    intake::claim_locked_worker(&mut c, &lock).expect("stale leader row from an exited worker");
}

/// "A pause interrupts work; it does not spend a publisher-failure attempt."
/// That must hold for a disable or Quit mid-fetch (`release_worker`) too.
#[test]
fn interruption_never_spends_an_attempt() {
    let mut c = db();
    let (id, _) = library::save(
        &mut c,
        "https://example.org/a",
        ArrivalKind::Web,
        "k",
        "L",
        None,
        None,
    )
    .unwrap();
    for _ in 0..3 {
        let lease = intake::claim_worker(&mut c).unwrap().unwrap();
        let job = intake::claim_job(&mut c, &lease).unwrap().unwrap();
        assert_eq!(job.target_id, id.0);
        intake::release_worker(&mut c, &lease).unwrap();
        c.execute("UPDATE jobs SET run_at='2000-01-01T00:00:00.000Z'", [])
            .unwrap();
    }
    let attempts: u32 = c
        .query_row(
            "SELECT attempts FROM jobs WHERE target_id=?1",
            [&id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 0, "three interruptions spent {attempts} attempts");
}

struct Unavailable;
#[async_trait::async_trait(?Send)]
impl Fetcher for Unavailable {
    async fn fetch(&self, _: &str, _: bool) -> anyhow::Result<network::Resource> {
        anyhow::bail!("offline")
    }
}

fn replay(xml: &str) -> (Connection, FeedId) {
    let mut c = db();
    let feed = library::add_feed(&mut c, "https://example.org/feed").unwrap();
    let lease = intake::claim_worker(&mut c).unwrap().unwrap();
    let job = intake::claim_job(&mut c, &lease).unwrap().unwrap();
    intake::persist_capture(&mut c, &lease, &job, xml).unwrap();
    intake::release_worker(&mut c, &lease).unwrap();
    let lease = intake::claim_worker(&mut c).unwrap().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _ = runtime.block_on(intake::run_one(&mut c, &lease, &Unavailable));
    (c, feed)
}
fn feed_xml(description: &str, items: &[&str]) -> String {
    let items: String = items
        .iter()
        .map(|u| format!("<item><title>T</title><link>{u}</link><description><![CDATA[{description}]]></description></item>"))
        .collect();
    format!(
        "<rss version='2.0'><channel><title>News</title><link>https://example.org</link><description>D</description>{items}</channel></rss>"
    )
}

/// The point of Reader's RSS: every entry a feed ever shows becomes an
/// article, once, however the window slides, and a deleted entry stays deleted.
#[test]
fn sliding_feed_windows_keep_every_entry_once() {
    let mut c = db();
    let feed = library::add_feed(&mut c, "https://example.org/feed").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let all: Vec<String> = (0..40)
        .map(|i| format!("https://example.org/p/{i}"))
        .collect();
    let mut deleted = BTreeSet::new();
    for start in (0..=30).step_by(3) {
        let window: Vec<&str> = all[start..start + 10].iter().map(String::as_str).collect();
        c.execute(
            "UPDATE jobs SET state='queued',run_at='2000-01-01T00:00:00.000Z' WHERE kind='feed'",
            [],
        )
        .unwrap();
        let lease = intake::claim_worker(&mut c).unwrap().unwrap();
        let job = intake::claim_job(&mut c, &lease).unwrap().unwrap();
        assert_eq!(job.target_id, feed.0);
        intake::persist_capture(&mut c, &lease, &job, &feed_xml("<p>x</p>", &window)).unwrap();
        intake::release_worker(&mut c, &lease).unwrap();
        let lease = intake::claim_worker(&mut c).unwrap().unwrap();
        runtime
            .block_on(intake::run_one(&mut c, &lease, &Unavailable))
            .unwrap();
        intake::release_worker(&mut c, &lease).unwrap();
        // Delete the oldest visible entry each round; later windows include it again.
        let victim = &all[start];
        let id: String = c
            .query_row("SELECT id FROM articles WHERE url=?1", [victim], |r| {
                r.get(0)
            })
            .unwrap();
        library::delete(&mut c, &[ArticleId(id)]).unwrap();
        deleted.insert(victim.clone());
        for url in &all[..start + 10] {
            let (rows, gone): (u32, bool) = c
                .query_row("SELECT count(*),coalesce(max(deleted_at IS NOT NULL),0) FROM articles WHERE url=?1", [url], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(rows, 1, "{url} after window {start}");
            assert_eq!(gone, deleted.contains(url), "{url} after window {start}");
        }
    }
}

/// A valid RSS feed whose CDATA body quotes an HTML document is still a feed:
/// only a DOCTYPE in the prolog can declare entities.
#[test]
fn doctype_inside_cdata_does_not_reject_the_feed() {
    let (c, _) = replay(&feed_xml(
        "<!DOCTYPE html><html><body><p>Post</p></body></html>",
        &["https://example.org/a"],
    ));
    let n: u32 = c
        .query_row("SELECT count(*) FROM articles", [], |r| r.get(0))
        .unwrap();
    let error: Option<String> = c
        .query_row("SELECT error FROM jobs WHERE kind='feed'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "feed rejected: {error:?}");
}

#[test]
fn only_a_prolog_doctype_counts_as_a_dtd() {
    for xml in [
        "<!DOCTYPE rss><rss/>",
        "\u{feff}<?xml version='1.0'?>\n<!-- c --><!doctype rss [<!ENTITY a 'b'>]><rss/>",
        "<?xml version='1.0'?><!-- unterminated",
        "<?xml unterminated",
    ] {
        assert!(intake::declares_dtd(xml), "{xml:?}");
    }
    for xml in [
        "<rss><![CDATA[<!DOCTYPE html>]]></rss>",
        "<?xml version='1.0'?><!-- <!DOCTYPE x> --><rss><description>&lt;!DOCTYPE</description></rss>",
        "  <feed xmlns='http://www.w3.org/2005/Atom'/>",
    ] {
        assert!(!intake::declares_dtd(xml), "{xml:?}");
    }
}

#[test]
fn feed_entities_are_still_refused() {
    let xml = "<?xml version='1.0'?><!DOCTYPE rss [<!ENTITY x 'boom'>]><rss version='2.0'><channel><title>&x;</title><link>https://example.org</link><description>D</description><item><link>https://example.org/a</link></item></channel></rss>";
    let (c, _) = replay(xml);
    let n: u32 = c
        .query_row("SELECT count(*) FROM articles", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

/// Unused import guard so `params!` stays available for future checks.
#[allow(dead_code)]
fn _params() {
    let _ = params![1];
}
