//! Property tests for bugs that were fixed. Each property names the release
//! (CHANGELOG.md) whose fix it guards and checks the fixed behavior over
//! generated inputs, not only the example that exposed the bug.
use macos_read_later::{
    db_compat,
    domain::{self, ArticleBody, ArticleId, CopyStatus, OWNER},
    extraction, intake, library,
    network::{self, drive_download, public_ip},
    rich_content::{Block, RichDocument, VideoPlayer, tweet_status, video_player},
    storage::{CachedArticle, CachedMedia, Storage},
    updater::{Version, newer, release_from_location},
    whatsapp::{self, Arrival, VerifiedOwner},
};
use proptest::prelude::*;
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

fn nat64(v4: Ipv4Addr) -> Ipv6Addr {
    let [a, b, c, d] = v4.octets();
    Ipv6Addr::new(
        0x64,
        0xff9b,
        0,
        0,
        0,
        0,
        u16::from_be_bytes([a, b]),
        u16::from_be_bytes([c, d]),
    )
}
fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
/// Plain words: letters only, so no generated text is markup or a URL.
fn word() -> impl Strategy<Value = String> {
    "[A-Za-z]{1,12}"
}
fn words(max: usize) -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(word(), 1..max)
}
/// Whitespace a publisher's HTML may indent text with.
fn indent() -> impl Strategy<Value = String> {
    "[ \t\n]{0,6}"
}
/// A YouTube video id: the reader accepts `[A-Za-z0-9_-]{1,64}`.
fn youtube_id() -> impl Strategy<Value = String> {
    "[A-Za-z0-9_-]{1,64}"
}

// --- 0.3.0 and 0.3.6: hosts on public addresses were refused as private ---

proptest! {
    /// 0.3.6: on DNS64/NAT64 networks, IPv4-only hosts such as WordPress.com
    /// resolve to `64:ff9b::/96`. Such an address (and an IPv4-mapped one) is
    /// public exactly when the IPv4 address it embeds is: never more, so the
    /// fix opens no route to a private network, and never less.
    #[test]
    fn nat64_and_mapped_addresses_judge_the_embedded_ipv4(bits: u32) {
        let v4 = Ipv4Addr::from(bits);
        let expected = public_ip(IpAddr::V4(v4));
        prop_assert_eq!(public_ip(IpAddr::V6(nat64(v4))), expected);
        prop_assert_eq!(public_ip(IpAddr::V6(v4.to_ipv6_mapped())), expected);
    }

    /// 0.3.0: WordPress.com feeds (192.0.78.0/24) failed with "URL resolves to
    /// a private network". In 192.0.0.0/16 only 192.0.0.0/24 and 192.0.2.0/24
    /// are special-purpose.
    #[test]
    fn only_two_192_0_subnets_are_special_purpose(z: u8, w: u8) {
        let ip = Ipv4Addr::new(192, 0, z, w);
        prop_assert_eq!(public_ip(IpAddr::V4(ip)), z != 0 && z != 2, "{}", ip);
        prop_assert_eq!(public_ip(IpAddr::V6(nat64(ip))), z != 0 && z != 2, "{}", ip);
    }

    /// The loosening above must not let private ranges through, directly or
    /// wrapped in a NAT64 address.
    #[test]
    fn private_ranges_stay_private(y: u8, z: u8, w: u8, pick in 0usize..6) {
        let ip = match pick {
            0 => Ipv4Addr::new(10, y, z, w),
            1 => Ipv4Addr::new(127, y, z, w),
            2 => Ipv4Addr::new(192, 168, z, w),
            3 => Ipv4Addr::new(172, 16 + y % 16, z, w),
            4 => Ipv4Addr::new(169, 254, z, w),
            _ => Ipv4Addr::new(100, 64 + y % 64, z, w),
        };
        prop_assert!(!public_ip(IpAddr::V4(ip)), "{}", ip);
        prop_assert!(!public_ip(IpAddr::V6(nat64(ip))), "{}", ip);
        prop_assert!(!public_ip(IpAddr::V6(ip.to_ipv6_mapped())), "{}", ip);
        let literal = format!("https://[{}]/feed", nat64(ip));
        prop_assert!(network::normalize_url(&literal).is_err(), "{}", literal);
    }
}

// --- 0.3.8: Google Drive share links saved the viewer page, not the PDF ---

proptest! {
    /// Every Drive share-link shape, with any trailing path or sharing query,
    /// becomes the direct download URL for the same file id.
    #[test]
    fn drive_share_links_become_direct_downloads(
        id in "[A-Za-z0-9_-]{1,64}",
        shape in 0usize..4,
        tail in prop::sample::select(vec!["", "/view", "/view?usp=sharing", "/edit?usp=drive_link", "/preview"]),
    ) {
        let link = match shape {
            0 => format!("https://drive.google.com/file/d/{id}{tail}"),
            1 => format!("https://drive.google.com/open?id={id}"),
            2 => format!("https://drive.google.com/uc?id={id}&export=view"),
            _ => format!("https://drive.google.com/file/d/{id}/view?usp=sharing#heading"),
        };
        let download = drive_download(&link).expect("a Drive share link");
        prop_assert_eq!(download.host_str(), Some("drive.google.com"));
        prop_assert_eq!(download.path(), "/uc");
        let pairs: Vec<(String, String)> = download.query_pairs().into_owned().collect();
        prop_assert_eq!(
            pairs,
            vec![("export".to_owned(), "download".to_owned()), ("id".to_owned(), id)]
        );
    }

    /// Other hosts, and ids that could smuggle query or path text, are not
    /// rewritten.
    #[test]
    fn only_drive_ids_are_rewritten(
        id in "[A-Za-z0-9_-]{0,8}[^A-Za-z0-9_-][A-Za-z0-9_-]{0,8}",
        host in prop::sample::select(vec!["docs.google.com", "drive.google.com.evil.example", "example.org"]),
    ) {
        let encoded: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
        prop_assert_eq!(drive_download(&format!("https://drive.google.com/open?id={encoded}")), None);
        prop_assert_eq!(drive_download(&format!("https://{host}/file/d/abc123/view")), None);
    }
}

// --- 0.3.8: opening a saved PDF said "The image format could not be determined" ---

proptest! {
    /// A PDF link's original is cached among the article's media. It is found
    /// wherever it sits, so the reader can keep it out of image decoding, and
    /// a PDF body is recognized whatever content type the server declared.
    #[test]
    fn a_cached_pdf_is_found_among_images(
        images in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..64), 0..6),
        position in any::<prop::sample::Index>(),
        rest in prop::collection::vec(any::<u8>(), 0..64),
        content_type in "[a-z/+.-]{0,30}",
    ) {
        let images: Vec<Vec<u8>> = images.into_iter().filter(|b| !b.starts_with(b"%PDF-")).collect();
        let mut pdf = b"%PDF-1.7\n".to_vec();
        pdf.extend(rest);
        prop_assert!(extraction::is_pdf(&content_type, &pdf));
        let mut media: Vec<(String, Vec<u8>)> =
            images.iter().enumerate().map(|(i, b)| (format!("image-{i}"), b.clone())).collect();
        let without = body(media.clone());
        prop_assert_eq!(without.pdf(), None);
        media.insert(position.index(media.len() + 1), ("pdf".into(), pdf.clone()));
        let with = body(media);
        prop_assert_eq!(with.pdf(), Some(pdf.as_slice()));
    }
}
fn body(media: Vec<(String, Vec<u8>)>) -> ArticleBody {
    ArticleBody {
        article: domain::Article {
            id: ArticleId("a".into()),
            url: "https://example.org/a.pdf".into(),
            title: String::new(),
            author: None,
            site: String::new(),
            logo_url: None,
            excerpt: String::new(),
            word_count: 0,
            status: CopyStatus::Saved,
            error: None,
            published_at: None,
            saved_at: String::new(),
            read_at: None,
            archived_at: None,
            favorited_at: None,
            shelf: None,
            deliberate: true,
            excluded: false,
            printed: 0,
            drafted: 0,
        },
        html: String::new(),
        media,
    }
}

// --- 0.3.3, 0.3.4, 0.3.8: Check for Updates ---

proptest! {
    /// Versions round-trip through their tag, and only strictly newer
    /// releases are offered.
    #[test]
    fn versions_round_trip_and_order(a in (0u64..1000, 0u64..1000, 0u64..1000), b in (0u64..1000, 0u64..1000, 0u64..1000)) {
        let (a, b) = (Version(a.0, a.1, a.2), Version(b.0, b.1, b.2));
        prop_assert_eq!(Version::parse(&a.to_string()), Some(a));
        prop_assert_eq!(Version::parse(&a.tag()), Some(a));
        prop_assert_eq!(newer(a, b), (a > b).then_some(a));
        prop_assert_eq!(newer(a, a), None);
    }

    /// Pre-release and build suffixes are never offered as updates.
    #[test]
    fn suffixed_versions_are_not_releases(v in (0u64..1000, 0u64..1000, 0u64..1000), suffix in "[-+.][A-Za-z0-9.]{1,8}") {
        prop_assert_eq!(Version::parse(&format!("v{}.{}.{}{suffix}", v.0, v.1, v.2)), None);
    }

    /// 0.3.8: renaming the repository must not break installed copies. A tag
    /// under any repository name of the owner, in any letter case, counts.
    #[test]
    fn release_tags_survive_repository_renames(
        repo in "[A-Za-z0-9._-]{1,30}",
        owner_upper in any::<bool>(),
        v in (0u64..1000, 0u64..1000, 0u64..1000),
        relative in any::<bool>(),
    ) {
        prop_assume!(repo != "." && repo != "..");
        let owner = if owner_upper { "RakshithXAloori" } else { "rakshithxaloori" };
        let version = Version(v.0, v.1, v.2);
        let path = format!("/{owner}/{repo}/releases/tag/{}", version.tag());
        let location = if relative { path } else { format!("https://github.com{path}") };
        prop_assert_eq!(release_from_location(&location), Some(version));
        let other = format!("https://github.com/someone-else/{repo}/releases/tag/{}", version.tag());
        prop_assert_eq!(release_from_location(&other), None);
    }
}

// --- 0.3.9: paragraphs started with a stray space ---

proptest! {
    /// However a page indents its paragraphs (around text, inline tags and
    /// `<br>`), prose starts and ends flush and keeps every word in order.
    #[test]
    fn indented_paragraphs_start_flush(
        lines in prop::collection::vec((indent(), words(5), any::<bool>()), 1..5),
        lead in indent(),
        trail in indent(),
    ) {
        let mut html = format!("<p>{lead}");
        let mut expected = Vec::new();
        for (i, (gap, line, emphasized)) in lines.iter().enumerate() {
            if i > 0 {
                html.push_str(&format!("{gap}<br>{gap}"));
            }
            let text = line.join(" ");
            if *emphasized {
                html.push_str(&format!("<em>{gap}{text}{gap}</em>"));
            } else {
                html.push_str(&text);
            }
            expected.extend(line.iter().cloned());
        }
        html.push_str(&format!("{trail}</p>"));
        let document = RichDocument::parse(&html);
        let Some(Block::Paragraph { runs, .. }) = document.blocks.first() else {
            panic!("no paragraph for {html}");
        };
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        prop_assert!(!text.starts_with(char::is_whitespace), "{:?} from {}", text, html);
        prop_assert!(!text.ends_with(char::is_whitespace), "{:?} from {}", text, html);
        for line in text.split('\n') {
            prop_assert!(!line.starts_with(' ') && !line.ends_with(' '), "{:?} from {}", text, html);
        }
        let got: Vec<&str> = text.split_whitespace().collect();
        prop_assert_eq!(got, expected.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

// --- 0.3.0, 0.3.8: tweets became loose avatar and name lines ---

proptest! {
    /// Every X or Twitter post link shape names the same canonical post.
    #[test]
    fn post_links_name_one_canonical_post(
        user in "[A-Za-z0-9_]{1,15}",
        id in "[0-9]{1,19}",
        host in prop::sample::select(vec!["x.com", "twitter.com", "www.x.com", "www.twitter.com", "mobile.twitter.com", "mobile.x.com"]),
        tail in prop::sample::select(vec!["", "/", "/photo/1", "?s=20", "?ref_src=twsrc%5Etfw#m"]),
    ) {
        let link = format!("https://{host}/{user}/status/{id}{tail}");
        prop_assert_eq!(tweet_status(&link), Some(format!("https://twitter.com/{user}/status/{id}")));
        prop_assert_eq!(tweet_status(&format!("https://{host}/{user}/status/{id}x")), None);
        prop_assert_eq!(tweet_status(&format!("https://example.org/{user}/status/{id}")), None);
    }

    /// A Substack tweet embed becomes one quoted card with the author and every
    /// word of the post, links to the post, and drops the avatar.
    #[test]
    fn substack_tweet_embeds_become_quote_cards(
        name in words(3),
        username in "[A-Za-z0-9_]{1,15}",
        paragraphs in prop::collection::vec(words(6), 1..4),
        id in "[0-9]{1,19}",
    ) {
        let name = name.join(" ");
        let full_text = paragraphs.iter().map(|p| p.join(" ")).collect::<Vec<_>>().join("\n\n");
        let url = format!("https://x.com/{username}/status/{id}");
        let attrs = serde_json::json!({
            "url": url, "full_text": full_text, "username": username, "name": name,
            "date": "2026-10-21T04:20:59.000Z", "photos": [],
        });
        let html = format!(
            "<p>Before.</p><a href=\"{url}\" data-component-name=\"Twitter2ToDOM\"><div class=\"twitter-embed\" data-attrs=\"{}\"><img src=\"https://example.org/avatar.jpg\"><p>{name}@{username}</p></div></a><p>After.</p>",
            escape(&attrs.to_string())
        );
        let out = extraction::clean_html(&html, "https://example.org/p/post", true);
        prop_assert!(!out.contains("avatar.jpg"), "{}", out);
        prop_assert_eq!(out.matches("<blockquote>").count(), 1, "{}", out);
        let header = format!("<blockquote><p><strong>{name}</strong> @{username}</p>");
        prop_assert!(out.contains(&header), "{}", out);
        prop_assert!(out.contains(&format!("href=\"{url}\"")), "{}", out);
        let text = extraction::text(&out);
        for word in paragraphs.iter().flatten() {
            prop_assert!(text.contains(word.as_str()), "{} missing from {}", word, text);
        }
    }
}

// --- 0.3.0, 0.3.6, 0.3.8: videos were removed, linked to the page, or lost in RSS ---

proptest! {
    /// 0.3.8: a YouTube or Vimeo player in a feed body becomes a video link the
    /// reader plays, for any video id.
    #[test]
    fn feed_players_become_playable_links(
        id in youtube_id(),
        vimeo in "[0-9]{1,12}",
        host in prop::sample::select(vec!["www.youtube.com", "youtube.com", "www.youtube-nocookie.com"]),
        query in prop::sample::select(vec!["", "?rel=0", "?start=30&autoplay=1"]),
        prose in words(8),
    ) {
        let prose = prose.join(" ");
        let body = format!(
            "<p>{prose}</p><iframe src=\"https://{host}/embed/{id}{query}\"></iframe><iframe src=\"https://player.vimeo.com/video/{vimeo}\"></iframe><p>{prose}</p>"
        );
        let out = extraction::clean_html(&body, "https://example.org/feed-item", false);
        let watch = format!("https://www.youtube.com/watch?v={id}");
        prop_assert!(out.contains(&format!("<a href=\"{watch}\"")), "{}", out);
        prop_assert!(out.contains(&format!("<a href=\"https://vimeo.com/{vimeo}\"")), "{}", out);
        prop_assert_eq!(
            video_player(&watch),
            Some(VideoPlayer::Frame(format!("https://www.youtube-nocookie.com/embed/{id}")))
        );
        prop_assert_eq!(
            video_player(&format!("https://vimeo.com/{vimeo}")),
            Some(VideoPlayer::Frame(format!("https://player.vimeo.com/video/{vimeo}")))
        );
        let document = RichDocument::parse(&out);
        prop_assert_eq!(document.videos.len(), 2, "{:?}", document.videos);
    }

    /// 0.3.6: an HTML `<video>` keeps its own file link (resolved against the
    /// page), not the page URL, and the reader plays that file.
    #[test]
    fn video_elements_keep_their_own_file(
        dir in "[a-z]{1,8}",
        file in "[a-z0-9]{1,12}",
        ext in prop::sample::select(vec!["mp4", "m4v", "mov", "webm"]),
        on_source in any::<bool>(),
    ) {
        let src = format!("/{dir}/{file}.{ext}");
        let video = if on_source {
            format!("<video poster=\"p.jpg\"><source src=\"{src}\" type=\"video/{ext}\"></video>")
        } else {
            format!("<video src=\"{src}\" controls></video>")
        };
        let out = extraction::clean_html(&format!("<p>Clip.</p>{video}"), "https://example.org/p/post", false);
        let expected = format!("https://example.org{src}");
        prop_assert!(out.contains(&format!("<a href=\"{expected}\"")), "{}", out);
        prop_assert!(matches!(video_player(&expected), Some(VideoPlayer::Page(_))));
    }

    /// YouTube watch links play whatever their other query parameters are.
    #[test]
    fn youtube_watch_links_ignore_other_parameters(
        id in youtube_id(),
        before in prop::collection::vec(("[a-z]{1,5}", "[a-z0-9]{0,5}"), 0..3),
        after in prop::collection::vec(("[a-z]{1,5}", "[a-z0-9]{0,5}"), 0..3),
        host in prop::sample::select(vec!["youtube.com", "www.youtube.com", "m.youtube.com"]),
    ) {
        prop_assume!(before.iter().all(|(k, _)| k != "v"));
        let pairs = |p: &[(String, String)]| p.iter().map(|(k, v)| format!("{k}={v}&")).collect::<String>();
        let link = format!("https://{host}/watch?{}v={id}&{}", pairs(&before), pairs(&after));
        prop_assert_eq!(
            video_player(&link),
            Some(VideoPlayer::Frame(format!("https://www.youtube-nocookie.com/embed/{id}")))
        );
    }
}

// --- 0.3.0: headings with "header" classes and nested rules were dropped ---

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    /// A Substack-style heading (any "header" class) and a rule nested in any
    /// number of wrappers survive the full readability extraction.
    #[test]
    fn header_classed_headings_and_wrapped_rules_survive(
        level in 2u8..=6,
        class in prop::sample::select(vec!["header-anchor-post", "header", "post-header", "section-header-title"]),
        heading in words(5),
        depth in 0usize..5,
    ) {
        let heading = heading.join(" ");
        let prose = "Reading copy keeps every sentence of this paragraph intact for the reader. ".repeat(6);
        let rule = format!("{}<hr/>{}", "<div>".repeat(depth), "</div>".repeat(depth));
        let html = format!(
            "<html><body><article><p>{prose}</p>{rule}<h{level} class=\"{class}\">{heading}<div class=\"header-anchor-parent\"><button></button></div></h{level}><p>{prose}</p><p>{prose}</p></article></body></html>"
        );
        let extraction = extraction::extract(&html, "https://example.org/p/post").unwrap();
        prop_assert!(extraction.html.contains("<hr>"), "{}", extraction.html);
        prop_assert!(extraction.html.contains(&format!("<h{level}>{heading}")), "{}", extraction.html);
    }
}

// --- 0.3.9: word counts lacked thousands separators ---

proptest! {
    #[test]
    fn count_labels_group_thousands(value: u64) {
        let label = domain::count_label(value);
        prop_assert_eq!(label.replace(',', "").parse::<u64>().unwrap(), value);
        let groups: Vec<&str> = label.split(',').collect();
        prop_assert!((1..=3).contains(&groups[0].len()), "{}", label);
        prop_assert!(groups[1..].iter().all(|g| g.len() == 3), "{}", label);
        prop_assert!(groups.len() == 1 || !groups[0].starts_with('0'), "{}", label);
    }
}

// --- 0.3.6: articles opened slowly after a restart (cache read and rewritten byte by byte) ---

fn cached(html: String, media: Vec<(String, Vec<u8>)>) -> CachedArticle {
    CachedArticle {
        html,
        media: media
            .into_iter()
            .map(|(id, bytes)| CachedMedia {
                id,
                mime_type: "image/png".into(),
                bytes,
            })
            .collect(),
        status: CopyStatus::Saved,
        error: None,
        word_count: 3,
        fetched_at: "2026-11-08T00:00:00.000Z".into(),
    }
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    /// Whole-file cache reads and writes return exactly what was stored.
    #[test]
    fn cached_articles_round_trip(
        html in "\\PC{0,400}",
        media in prop::collection::vec(("[a-z0-9]{1,12}", prop::collection::vec(any::<u8>(), 0..2048)), 0..4),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), 0).unwrap();
        let article = cached(html, media);
        prop_assert!(storage.cache_put("article", 0, false, article.clone()).unwrap());
        let back = storage.cache_get("article").unwrap().expect("cached");
        prop_assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&article).unwrap());
    }

    /// An unchanged cache index is never rewritten: not by opening the storage
    /// again, nor by looking up articles that are not cached.
    #[test]
    fn unchanged_cache_index_is_never_rewritten(
        reopen in 1usize..4,
        misses in prop::collection::vec("[a-z]{1,8}", 0..6),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), 0).unwrap();
        storage.cache_put("cached", 0, false, cached("<p>a b c</p>".into(), vec![])).unwrap();
        let index = dir.path().join("article-cache-index.json");
        let before = (std::fs::read(&index).unwrap(), std::fs::metadata(&index).unwrap().modified().unwrap());
        for _ in 0..reopen {
            let storage = Storage::new(dir.path(), 0).unwrap();
            let ids: Vec<&str> = misses.iter().map(String::as_str).filter(|id| *id != "cached").collect();
            prop_assert!(storage.cache_get_many(&ids).unwrap().iter().all(Option::is_none));
        }
        let after = (std::fs::read(&index).unwrap(), std::fs::metadata(&index).unwrap().modified().unwrap());
        prop_assert!(before == after, "the index was rewritten");
    }

    /// 0.3.4: the library has no size limit; reserving work never fails for
    /// lack of budget, however large it is.
    #[test]
    fn reservations_never_exhaust_a_budget(sizes in prop::collection::vec(any::<u64>(), 1..6)) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), 0).unwrap();
        let held: Vec<_> = sizes.iter().map(|&bytes| storage.reserve("work", bytes)).collect();
        prop_assert!(held.iter().all(Result::is_ok));
    }
}

// --- 0.1.0 (the reason Reader exists): older RSS articles must survive a sliding window ---

fn feed_xml(urls: &[String]) -> String {
    format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\"><channel><title>Publisher</title><link>https://example.org</link><description>Feed</description>{}</channel></rss>",
        urls.iter()
            .map(|u| format!("<item><title>Headline</title><link>{u}</link><pubDate>Wed, 07 Oct 2026 09:00:00 GMT</pubDate><description><![CDATA[<p>Feed excerpt for {u}.</p>]]></description></item>"))
            .collect::<String>()
    )
}
fn connection(lean: bool) -> Connection {
    let c = Connection::open_in_memory().unwrap();
    db_compat::register(&c).unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    if lean {
        db_compat::initialize_lean(&c).unwrap();
    } else {
        db_compat::initialize(&c).unwrap();
    }
    intake::initialize(&c).unwrap();
    c
}
fn library_urls(c: &Connection) -> Vec<String> {
    let mut statement = c
        .prepare("SELECT url FROM articles WHERE user_id=?1 AND deleted_at IS NULL ORDER BY url")
        .unwrap();
    statement
        .query_map([OWNER], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
fn article_id(c: &Connection, url: &str) -> ArticleId {
    ArticleId(
        c.query_row("SELECT id FROM articles WHERE url=?1", [url], |r| r.get(0))
            .unwrap(),
    )
}
proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    /// A feed shows only its latest N entries, and the window slides forward
    /// (sometimes shrinking, sometimes repeating). Every article any window
    /// ever showed stays in the library exactly once, and articles the reader
    /// archived or deleted stay that way when a later window repeats them.
    #[test]
    fn sliding_feed_windows_keep_every_article(
        lean in any::<bool>(),
        windows in prop::collection::vec((0usize..4, 1usize..6), 1..6),
        archive in any::<prop::sample::Index>(),
        delete in any::<prop::sample::Index>(),
    ) {
        let mut c = connection(lean);
        let feed = library::add_feed(&mut c, "https://example.org/feed").unwrap();
        let lease = intake::claim_worker(&mut c).unwrap().unwrap();
        let mut start = 0;
        let mut seen = BTreeSet::new();
        let mut changed: Option<(String, String)> = None;
        for (round, (step, size)) in windows.iter().enumerate() {
            start += step;
            let urls: Vec<String> = (start..start + size)
                .map(|i| format!("https://example.org/posts/{i:04}"))
                .collect();
            seen.extend(urls.iter().cloned());
            c.execute("DELETE FROM jobs WHERE kind='article'", []).unwrap();
            if round > 0 {
                library::enqueue(&c, "feed", &feed.0).unwrap();
            }
            let job = intake::claim_job(&mut c, &lease).unwrap().unwrap();
            let capture = intake::persist_capture(&mut c, &lease, &job, &feed_xml(&urls)).unwrap();
            intake::replay_capture(&mut c, &lease, &job, &capture).unwrap();
            intake::finish_job(&mut c, &lease, &job, Ok(None)).unwrap();
            if round == 0 {
                // The reader archives one article and deletes another from the first window.
                let archived = urls[archive.index(urls.len())].clone();
                let deleted = urls[delete.index(urls.len())].clone();
                library::update(&c, &article_id(&c, &archived), None, Some(true)).unwrap();
                if deleted != archived {
                    let id = article_id(&c, &deleted);
                    library::delete(&mut c, &[id]).unwrap();
                    changed = Some((archived, deleted));
                } else {
                    changed = Some((archived, String::new()));
                }
            }
        }
        let (archived, deleted) = changed.unwrap();
        seen.remove(&deleted);
        prop_assert_eq!(library_urls(&c), seen.into_iter().collect::<Vec<_>>());
        let id = article_id(&c, &archived);
        prop_assert!(library::body(&c, &id).unwrap().article.archived_at.is_some());
        if !deleted.is_empty() {
            prop_assert!(library::body(&c, &article_id(&c, &deleted)).is_err());
        }
    }
}

// --- WhatsApp "save" capture ---

proptest! {
    /// A self-chat message saves its link whether "save" comes before or after
    /// it, in any letter case and spacing, and nothing else is a command.
    #[test]
    fn save_works_as_prefix_or_suffix(
        save in "[sS][aA][vV][eE]",
        path in "[a-z0-9]{0,12}",
        suffix in any::<bool>(),
        space in "[ \t\n]{1,3}",
        extra in word(),
    ) {
        let owner = VerifiedOwner::verify("15551234567", "15551234567:12@s.whatsapp.net", Some("777:3@lid"), 1_000).unwrap();
        let link = format!("https://example.org/{path}");
        let text = if suffix { format!("{space}{link}{space}{save}{space}") } else { format!("{save}{space}{link}") };
        fn arrival<'a>(text: &'a str, chat: &'a str) -> Arrival<'a> {
            Arrival {
            chat,
            sender: "15551234567:4@s.whatsapp.net",
            alternate_chat: None,
            outgoing: true,
            group: false,
            historical: false,
            id: "m1",
            timestamp: 2_000,
            text,
            }
        }
        let saved = whatsapp::self_chat_command(&owner, &arrival(&text, "15551234567@s.whatsapp.net"), 2_000);
        prop_assert_eq!(saved.map(|u| u.to_string()), Some(network::normalize_url(&link).unwrap().to_string()));
        let chatty = format!("{text} {extra}");
        prop_assert_eq!(whatsapp::self_chat_command(&owner, &arrival(&chatty, "15551234567@s.whatsapp.net"), 2_000), None);
        prop_assert_eq!(whatsapp::self_chat_command(&owner, &arrival(&text, "15550000000@s.whatsapp.net"), 2_000), None);
    }
}
