//! Read on iPhone: an opt-in web server for phones on the same Wi-Fi or
//! Tailscale network. It serves the library as small HTML pages and takes read,
//! archive and favorite actions. A secret key in the first link becomes a
//! cookie; every other request without it is refused.
use crate::{domain::*, extraction::escape, library};
use anyhow::{Context as _, Result, bail};
use rusqlite::Connection;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub const PORT: u16 = 7465;
const COOKIE: &str = "reader_key";
const PAGE: usize = 40;

/// A fresh random key for the phone link.
pub fn new_key() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
/// The Mac's Bonjour name, which iPhones on the same Wi-Fi resolve as `<name>.local`.
pub fn host_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "LocalHostName"])
        .output()
        && out.status.success()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !name.is_empty() {
            return name;
        }
    }
    "localhost".into()
}
/// The phone link: Reader's HTTPS address through Tailscale when there is
/// one, which works at home and away, else plain HTTP on the same Wi-Fi.
pub fn link(https: Option<&str>, key: &str) -> String {
    match https {
        Some(base) => format!("{base}/?k={key}"),
        None => format!("http://{}.local:{PORT}/?k={key}", host_name()),
    }
}
/// The Tailscale port Reader asks Serve to use when it has none yet; 443 is
/// often taken by another app on the same Mac.
const SERVE_PORT: u16 = 8443;
/// Reader's HTTPS address through Tailscale Serve, such as
/// `https://mac.tailnet.ts.net:8443`. Serve gives the tailnet's devices a real
/// certificate and forwards to this port. Sets one up on `SERVE_PORT` when
/// none forwards here yet and that port is free. None without Tailscale.
fn tailscale_https() -> Option<String> {
    let status: serde_json::Value =
        serde_json::from_slice(&tailscale(&["status", "--json", "--peers=false"])?).ok()?;
    let name = status["Self"]["DNSName"]
        .as_str()?
        .trim_end_matches('.')
        .to_owned();
    if name.is_empty() {
        return None;
    }
    let target = format!("http://127.0.0.1:{PORT}");
    let find = |serve: &serde_json::Value| {
        serve["Web"].as_object()?.iter().find_map(|(host, web)| {
            web["Handlers"]["/"]["Proxy"]
                .as_str()
                .filter(|proxy| proxy.trim_end_matches('/') == target)
                .map(|_| format!("https://{}", host.trim_end_matches(":443")))
        })
    };
    let serve = || -> Option<serde_json::Value> {
        serde_json::from_slice(&tailscale(&["serve", "status", "--json"])?).ok()
    };
    let current = serve().unwrap_or_default();
    if let Some(found) = find(&current) {
        return Some(found);
    }
    if current["TCP"].get(SERVE_PORT.to_string()).is_some() {
        return None;
    }
    tailscale(&["serve", "--bg", &format!("--https={SERVE_PORT}"), &target])?;
    find(&serve()?)
}
/// Run the Tailscale command line with a time limit; its output on success.
fn tailscale(args: &[&str]) -> Option<Vec<u8>> {
    let program = [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).is_file())?;
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Drain stdout while waiting, so a large reply cannot fill the pipe and stall.
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut stdout, &mut out).map(|_| out)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()?.ok()
}

pub struct Server {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    changed: Arc<AtomicBool>,
    awake: Option<std::process::Child>,
    https: Arc<std::sync::Mutex<Option<String>>>,
}
impl Server {
    /// Bind now, so a taken port is reported to the person, then serve on a thread.
    pub fn start(
        path: PathBuf,
        offline: bool,
        key: String,
        guest_key: String,
        keep_awake: bool,
        wake: egui::Context,
    ) -> Result<Self> {
        let listener = std::net::TcpListener::bind(("0.0.0.0", PORT))
            .with_context(|| format!("Port {PORT} is in use"))?;
        listener.set_nonblocking(true)?;
        let connection = crate::db_compat::open(&path)?;
        let changed = Arc::new(AtomicBool::new(false));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let state = State {
            c: connection,
            offline,
            key,
            guest_key,
            changed: changed.clone(),
            wake,
            last: RefCell::new(None),
        };
        let https: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
        let found = Arc::clone(&https);
        let thread = thread::Builder::new()
            .name("reader-phone".into())
            .spawn(move || {
                // The Tailscale address is looked up here, off the UI thread.
                let address = tailscale_https();
                if let Ok(mut slot) = found.lock() {
                    *slot = address;
                }
                state.wake.request_repaint();
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let local = tokio::task::LocalSet::new();
                local.block_on(&runtime, serve(listener, Rc::new(state), stopped));
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            changed,
            awake: keep_awake.then(keep_awake_process).flatten(),
            https,
        })
    }
    /// Reader's HTTPS address through Tailscale, once found.
    pub fn https(&self) -> Option<String> {
        self.https.lock().ok()?.clone()
    }
    /// True once after the phone changed the library, so the Mac list reloads.
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }
    pub fn set_keep_awake(&mut self, on: bool) {
        if on && self.awake.is_none() {
            self.awake = keep_awake_process();
        } else if !on && let Some(mut child) = self.awake.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.set_keep_awake(false);
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
/// `caffeinate` holds off idle sleep and exits by itself if Reader dies.
fn keep_awake_process() -> Option<std::process::Child> {
    #[cfg(target_os = "macos")]
    return std::process::Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &std::process::id().to_string()])
        .spawn()
        .ok();
    #[cfg(not(target_os = "macos"))]
    None
}

/// Media ids and bytes of one article.
type Media = Vec<(String, Vec<u8>)>;
struct State {
    c: Connection,
    offline: bool,
    key: String,
    /// The read-only link for friends: no actions, nothing touched.
    guest_key: String,
    changed: Arc<AtomicBool>,
    wake: egui::Context,
    /// The last article's media, so its images do not reload the copy each.
    last: RefCell<Option<(String, Media)>>,
}

async fn serve(
    listener: std::net::TcpListener,
    state: Rc<State>,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let state = state.clone();
                tokio::task::spawn_local(async move {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(60),
                        connection(stream, &state),
                    )
                    .await;
                });
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    form: Vec<(String, String)>,
    cookie_key: Option<String>,
}
impl Request {
    fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .chain(&self.form)
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}
struct Response {
    status: &'static str,
    kind: &'static str,
    headers: Vec<String>,
    body: Vec<u8>,
}
impl Response {
    fn html(body: String) -> Self {
        Self {
            status: "200 OK",
            kind: "text/html; charset=utf-8",
            headers: vec![],
            body: body.into_bytes(),
        }
    }
    fn redirect(to: &str) -> Self {
        Self {
            status: "303 See Other",
            kind: "text/plain",
            headers: vec![format!("Location: {to}")],
            body: vec![],
        }
    }
    fn error(status: &'static str, message: &str) -> Self {
        Self {
            status,
            ..Self::html(page(
                "Reader",
                "",
                &format!("<p class=empty>{}</p>", escape(message)),
            ))
        }
    }
}

async fn connection(stream: tokio::net::TcpStream, state: &State) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let before = head.len();
        let limit = 16_384u64.saturating_sub(head.len() as u64);
        if (&mut stream).take(limit).read_line(&mut head).await? == 0 || head.len() >= 16_384 {
            return Ok(());
        }
        if head[before..].trim().is_empty() {
            break;
        }
    }
    let request = parse(&head, &mut stream).await?;
    let response = match request {
        Some(request) => respond(state, &request).await,
        None => Response::error("400 Bad Request", "Bad request"),
    };
    let mut out = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; form-action 'self'; manifest-src 'self'; frame-ancestors 'none'\r\n",
        response.status,
        response.kind,
        response.body.len()
    );
    for header in &response.headers {
        out.push_str(header);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    let stream = stream.get_mut();
    stream.write_all(out.as_bytes()).await?;
    stream.write_all(&response.body).await?;
    stream.shutdown().await?;
    Ok(())
}

async fn parse(
    head: &str,
    stream: &mut BufReader<tokio::net::TcpStream>,
) -> Result<Option<Request>> {
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target)) = (first.next(), first.next()) else {
        return Ok(None);
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut length = 0usize;
    let mut cookie_key = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap_or(usize::MAX);
        } else if name.eq_ignore_ascii_case("cookie") {
            cookie_key = value
                .split(';')
                .filter_map(|c| c.trim().split_once('='))
                .find(|(k, _)| *k == COOKIE)
                .map(|(_, v)| v.to_owned());
        }
    }
    if length > 4096 {
        bail!("Request body too large");
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    let pairs = |bytes: &[u8]| -> Vec<(String, String)> {
        url::form_urlencoded::parse(bytes)
            .into_owned()
            .take(16)
            .collect()
    };
    Ok(Some(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        query: pairs(query.as_bytes()),
        form: pairs(&body),
        cookie_key,
    }))
}

/// Compare keys without stopping at the first different byte.
fn same_key(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

async fn respond(state: &State, request: &Request) -> Response {
    let segments: Vec<&str> = request.path.split('/').filter(|s| !s.is_empty()).collect();
    if request.method == "GET" && segments == ["icon.png"] {
        return Response {
            status: "200 OK",
            kind: "image/png",
            headers: vec!["Cache-Control: max-age=86400".into()],
            body: include_bytes!("../packaging/macos/icon/icon-256.png").to_vec(),
        };
    }
    let guest = |key: &str| !state.guest_key.is_empty() && same_key(key, &state.guest_key);
    let known = |key: &str| same_key(key, &state.key) || guest(key);
    if let Some(key) = request.query.iter().find(|(k, _)| k == "k").map(|(_, v)| v)
        && known(key)
    {
        let mut response = Response::redirect(if request.path.starts_with('/') {
            &request.path
        } else {
            "/"
        });
        response.headers.push(format!(
            "Set-Cookie: {COOKIE}={key}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict",
        ));
        return response;
    }
    let Some(key) = request.cookie_key.as_deref().filter(|k| known(k)) else {
        return Response::error(
            "403 Forbidden",
            "Open the link shown in Reader on your Mac: Reader menu, Read on iPhone.",
        );
    };
    let guest = guest(key);
    let result = match (request.method.as_str(), segments.as_slice()) {
        ("GET", []) => list(state, request, "inbox"),
        ("GET", ["s", scope]) => list(state, request, scope),
        ("GET", ["feeds"]) => feeds(state),
        ("GET", ["f", id]) if valid_id(id) => list_feed(state, request, id),
        ("GET", ["a", id]) if valid_id(id) => article(state, id, guest).await,
        ("POST", ["a", _]) if guest => Ok(Response::error(
            "403 Forbidden",
            "This link can read the library but not change it.",
        )),
        ("POST", ["a", id]) if valid_id(id) => act(state, request, id),
        ("GET", ["m", id, media]) if valid_id(id) && valid_id(media) => {
            media_file(state, id, media).await
        }
        ("GET", ["manifest.webmanifest"]) => Ok(manifest(key)),
        _ => Ok(Response::error("404 Not Found", "Not found")),
    };
    result
        .unwrap_or_else(|error| Response::error("500 Internal Server Error", &format!("{error:#}")))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

const SCOPES: [(&str, &str, Scope); 6] = [
    ("inbox", "Inbox", Scope::Inbox),
    ("next", "Up Next", Scope::UpNext),
    ("quick", "Quick Hits", Scope::QuickHits),
    ("deep", "Deep Dives", Scope::DeepDives),
    ("favorites", "Favorites", Scope::Favorites),
    ("archive", "Archive", Scope::Archive),
];

fn tabs(current: &str) -> String {
    let mut out = String::from("<nav class=tabs>");
    for (slug, label, _) in SCOPES {
        out.push_str(&format!(
            "<a href=\"/s/{slug}\"{}>{label}</a>",
            if slug == current { " class=on" } else { "" }
        ));
    }
    out.push_str(&format!(
        "<a href=\"/feeds\"{}>Feeds</a></nav>",
        if current == "feeds" { " class=on" } else { "" }
    ));
    out
}

fn list(state: &State, request: &Request, slug: &str) -> Result<Response> {
    let Some((slug, label, scope)) = SCOPES.into_iter().find(|(s, ..)| *s == slug) else {
        return Ok(Response::error("404 Not Found", "Not found"));
    };
    let mut query = Query::for_scope(scope);
    query.search = request
        .param("q")
        .unwrap_or_default()
        .chars()
        .take(300)
        .collect();
    let search = format!(
        "<form class=search action=\"/s/{slug}\"><input type=search name=q placeholder=\"Search {label}\" value=\"{}\"></form>",
        escape(&query.search)
    );
    rows(
        state,
        request,
        &query,
        label,
        &format!("/s/{slug}"),
        &(tabs(slug) + &search),
    )
}

fn list_feed(state: &State, request: &Request, id: &str) -> Result<Response> {
    let feeds = library::feeds(&state.c)?;
    let Some(feed) = feeds.iter().find(|f| f.id.0 == id) else {
        return Ok(Response::error("404 Not Found", "Feed not found"));
    };
    let mut query = Query::for_scope(Scope::Inbox);
    query.feed = feed.id.0.clone();
    let title = if feed.title.is_empty() {
        &feed.url
    } else {
        &feed.title
    };
    rows(
        state,
        request,
        &query,
        title,
        &format!("/f/{id}"),
        &tabs("feeds"),
    )
}

fn rows(
    state: &State,
    request: &Request,
    query: &Query,
    title: &str,
    here: &str,
    top: &str,
) -> Result<Response> {
    let page_number: usize = request
        .param("p")
        .and_then(|p| p.parse().ok())
        .unwrap_or(0)
        .min(10_000);
    let articles = library::articles_window(&state.c, query, page_number * PAGE, PAGE + 1)?;
    let mut out = String::from(top);
    out.push_str(&format!("<h1>{}</h1><ul class=rows>", escape(title)));
    for a in articles.iter().take(PAGE) {
        let date = date_label(a.published_at.as_deref().unwrap_or(&a.saved_at));
        out.push_str(&format!(
            "<li><a href=\"/a/{}\"><span class=meta>{} · {} · {}</span><strong>{}</strong>{}</a></li>",
            a.id.0,
            escape(&a.site),
            escape(&a.reading_label()),
            escape(&date),
            escape(&a.title),
            if a.excerpt.trim().is_empty() {
                String::new()
            } else {
                format!("<span class=excerpt>{}</span>", escape(&a.excerpt))
            }
        ));
    }
    out.push_str("</ul>");
    if articles.is_empty() {
        out.push_str("<p class=empty>Nothing here.</p>");
    }
    let search = if query.search.is_empty() {
        String::new()
    } else {
        format!(
            "&q={}",
            url::form_urlencoded::byte_serialize(query.search.as_bytes()).collect::<String>()
        )
    };
    out.push_str("<nav class=pages>");
    if page_number > 0 {
        out.push_str(&format!(
            "<a href=\"{here}?p={}{search}\">Newer</a>",
            page_number - 1
        ));
    }
    if articles.len() > PAGE {
        out.push_str(&format!(
            "<a href=\"{here}?p={}{search}\">Older</a>",
            page_number + 1
        ));
    }
    out.push_str("</nav>");
    Ok(Response::html(page(title, "", &out)))
}

fn feeds(state: &State) -> Result<Response> {
    let mut out = tabs("feeds");
    out.push_str("<h1>Feeds</h1><ul class=rows>");
    for feed in library::feeds(&state.c)? {
        let title = if feed.title.is_empty() {
            &feed.url
        } else {
            &feed.title
        };
        out.push_str(&format!(
            "<li><a href=\"/f/{}\"><strong>{}</strong><span class=meta>{}</span></a></li>",
            feed.id.0,
            escape(title),
            escape(&feed.url)
        ));
    }
    out.push_str("</ul>");
    Ok(Response::html(page("Feeds", "", &out)))
}

async fn body(state: &State, id: &str) -> Result<ArticleBody> {
    let body = crate::loader::load_body(&state.c, state.offline, ArticleId(id.to_owned())).await?;
    *state.last.borrow_mut() = Some((id.to_owned(), body.media.clone()));
    Ok(body)
}

async fn article(state: &State, id: &str, guest: bool) -> Result<Response> {
    let article = library::metadata(&state.c, &ArticleId(id.to_owned()))?;
    // A guest's visit must not keep an article from the Inbox sweep.
    if !guest {
        let _ = library::touch(&state.c, &article.id);
    }
    let content = match body(state, id).await {
        Ok(body) => {
            let pdf = body
                .media
                .iter()
                .find(|(_, bytes)| bytes.starts_with(b"%PDF-"))
                .map(|(media, _)| {
                    format!("<p><a class=button href=\"/m/{id}/{media}\">Open the PDF</a></p>")
                })
                .unwrap_or_default();
            // Saved copies point images at the desktop's media route.
            pdf + &body.html.replace("\"/api/media/", &format!("\"/m/{id}/"))
        }
        Err(error) => format!(
            "<p class=empty>{}</p>",
            escape(&format!("This article could not be loaded: {error:#}"))
        ),
    };
    let flag = |on: bool, yes: &str, no: &str, label_yes: &str, label_no: &str| {
        let (value, label) = if on { (no, label_no) } else { (yes, label_yes) };
        format!("<button name=do value={value}>{label}</button>")
    };
    let actions = format!(
        "<form class=actions method=post action=\"/a/{id}\">{}{}{}</form>",
        flag(
            article.read_at.is_some(),
            "read",
            "unread",
            "Mark read",
            "Mark unread"
        ),
        flag(
            article.favorited_at.is_some(),
            "favorite",
            "unfavorite",
            "Favorite",
            "Unfavorite"
        ),
        flag(
            article.archived_at.is_some(),
            "archive",
            "unarchive",
            "Archive",
            "Move to Inbox"
        ),
    );
    let byline = [
        Some(article.site.clone()),
        article.author.clone(),
        Some(article.reading_label()),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.trim().is_empty())
    // "Not Boring by Packy McCormick" already names its author.
    .filter(|s| {
        !article
            .author
            .as_ref()
            .is_some_and(|a| a == s && article.site != *a && article.site.contains(a.as_str()))
    })
    .map(|s| escape(&s))
    .collect::<Vec<_>>()
    .join(" · ");
    let out = format!(
        "<nav class=back><a href=\"/\">‹ Inbox</a><a href=\"{}\">Original ↗</a></nav><article><p class=meta>{byline}</p><h1>{}</h1>{content}</article>{}",
        escape(&article.url),
        escape(&article.title),
        if guest { String::new() } else { actions },
    );
    Ok(Response::html(page(&article.title, " class=reading", &out)))
}

fn act(state: &State, request: &Request, id: &str) -> Result<Response> {
    let article = ArticleId(id.to_owned());
    let c = &state.c;
    let action = request.param("do").unwrap_or_default();
    match action {
        "read" => library::update(c, &article, Some(true), None),
        "unread" => library::update(c, &article, Some(false), None),
        "archive" => library::update(c, &article, None, Some(true)),
        "unarchive" => library::update(c, &article, None, Some(false)),
        "favorite" => library::favorite(c, &article, true),
        "unfavorite" => library::favorite(c, &article, false),
        _ => return Ok(Response::error("400 Bad Request", "Unknown action")),
    }?;
    state.changed.store(true, Ordering::Relaxed);
    state.wake.request_repaint();
    // Archiving finishes the article, so the phone goes back to the Inbox.
    Ok(Response::redirect(&if action == "archive" {
        "/".to_owned()
    } else {
        format!("/a/{id}")
    }))
}

async fn media_file(state: &State, id: &str, media: &str) -> Result<Response> {
    let cached = state
        .last
        .borrow()
        .as_ref()
        .filter(|(last, _)| last == id)
        .and_then(|(_, all)| all.iter().find(|(m, _)| m == media).map(|(_, b)| b.clone()));
    let bytes = match cached {
        Some(bytes) => bytes,
        None => match body(state, id)
            .await?
            .media
            .into_iter()
            .find(|(m, _)| m == media)
        {
            Some((_, bytes)) => bytes,
            None => return Ok(Response::error("404 Not Found", "Image not found")),
        },
    };
    let kind = if bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else {
        match image::guess_format(&bytes) {
            Ok(image::ImageFormat::Png) => "image/png",
            Ok(image::ImageFormat::Jpeg) => "image/jpeg",
            Ok(image::ImageFormat::Gif) => "image/gif",
            Ok(image::ImageFormat::WebP) => "image/webp",
            Ok(image::ImageFormat::Ico) => "image/x-icon",
            _ => "application/octet-stream",
        }
    };
    Ok(Response {
        status: "200 OK",
        kind,
        headers: vec![],
        body: bytes,
    })
}

fn manifest(key: &str) -> Response {
    Response {
        status: "200 OK",
        kind: "application/manifest+json",
        headers: vec![],
        body: serde_json::json!({
            "name": "Reader",
            "short_name": "Reader",
            "start_url": format!("/?k={key}"),
            "display": "standalone",
            "background_color": "#fcfbf8",
            "theme_color": "#fcfbf8",
            "icons": [{"src": "/icon.png", "sizes": "256x256", "type": "image/png"}],
        })
        .to_string()
        .into_bytes(),
    }
}

fn page(title: &str, body_class: &str, content: &str) -> String {
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1,viewport-fit=cover\"><meta name=apple-mobile-web-app-capable content=yes><meta name=apple-mobile-web-app-title content=Reader><meta name=theme-color content=\"#fcfbf8\" media=\"(prefers-color-scheme: light)\"><meta name=theme-color content=\"#1e1d1b\" media=\"(prefers-color-scheme: dark)\"><link rel=apple-touch-icon href=/icon.png><link rel=manifest href=/manifest.webmanifest crossorigin=use-credentials><title>{}</title><style>{STYLE}</style></head><body{body_class}>{content}</body></html>",
        escape(title)
    )
}

const STYLE: &str = r#"
:root{--paper:#fcfbf8;--ink:#2c302c;--muted:#85877f;--line:#e7e6df;--soft:#f2f4ed;--green:#315444;--accent:#b78357;color-scheme:light dark}
@media(prefers-color-scheme:dark){:root{--paper:#1e1d1b;--ink:#ece8df;--muted:#a49e93;--line:#363430;--soft:#2a2926;--green:#9fc3a4;--accent:#d6a779}}
*{box-sizing:border-box}
body{margin:0 auto;max-width:44rem;padding:max(12px,env(safe-area-inset-top)) 18px max(24px,env(safe-area-inset-bottom));background:var(--paper);color:var(--ink);font:17px/1.45 -apple-system,system-ui,sans-serif;-webkit-text-size-adjust:100%}
a{color:inherit}
h1{font:600 1.6rem/1.2 ui-serif,Georgia,serif;margin:.6em 0 .4em}
.tabs{display:flex;gap:6px;overflow-x:auto;padding:4px 0 8px;scrollbar-width:none}
.tabs::-webkit-scrollbar{display:none}
.tabs a{flex:none;text-decoration:none;padding:6px 12px;border-radius:999px;background:var(--soft);color:var(--muted);font-size:.9rem}
.tabs a.on{background:var(--green);color:var(--paper)}
.search input{width:100%;font:inherit;padding:8px 12px;border:1px solid var(--line);border-radius:10px;background:var(--soft);color:var(--ink)}
.rows{list-style:none;margin:0;padding:0}
.rows li{border-bottom:1px solid var(--line)}
.rows a{display:block;text-decoration:none;padding:12px 0}
.rows strong{display:block;font:600 1.08rem/1.3 ui-serif,Georgia,serif;margin:2px 0}
.meta{display:block;color:var(--muted);font-size:.8rem}
.excerpt{display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden;color:var(--muted);font-size:.9rem}
.empty{color:var(--muted);text-align:center;margin:3em 0}
.pages{display:flex;justify-content:space-between;padding:16px 0}
.pages a,.back a{color:var(--green);text-decoration:none}
.back{display:flex;justify-content:space-between;padding:4px 0}
.reading article{font:1.18rem/1.6 ui-serif,Georgia,serif;overflow-wrap:break-word}
.reading article h1{font-size:1.9rem}
.reading article .meta{font-family:-apple-system,system-ui,sans-serif}
article img,article video{max-width:100%;height:auto;border-radius:4px}
article figure{margin:1.2em 0}
article figcaption{color:var(--muted);font:.85rem/1.4 -apple-system,system-ui,sans-serif}
article blockquote{margin:1em 0;padding-left:1em;border-left:3px solid var(--line);color:var(--muted)}
article pre{overflow-x:auto;background:var(--soft);padding:12px;border-radius:8px;font-size:.85rem}
article table{display:block;overflow-x:auto;border-collapse:collapse}
article td,article th{border:1px solid var(--line);padding:4px 8px}
article a{color:var(--green)}
.button{display:inline-block;padding:8px 14px;border-radius:10px;background:var(--soft);text-decoration:none;font:600 .95rem -apple-system,system-ui,sans-serif}
.actions{position:sticky;bottom:0;display:flex;gap:8px;padding:10px 0 max(10px,env(safe-area-inset-bottom));background:var(--paper);border-top:1px solid var(--line);margin-top:2em}
.actions button{flex:1;font:600 .9rem -apple-system,system-ui,sans-serif;padding:10px 4px;border:0;border-radius:10px;background:var(--soft);color:var(--ink)}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{CachedArticle, CachedMedia, Storage};

    fn fixture() -> (tempfile::TempDir, State, ArticleId) {
        let directory = tempfile::tempdir().unwrap();
        let mut c = crate::db_compat::open(&directory.path().join("library.sqlite3")).unwrap();
        crate::db_compat::initialize_lean(&c).unwrap();
        let (id, _) = library::save(
            &mut c,
            "https://example.com/article",
            ArrivalKind::Web,
            "phone",
            "Saved",
            Some("A <careful> title"),
            None,
        )
        .unwrap();
        let png = include_bytes!("../packaging/macos/icon/icon-256.png").to_vec();
        let copy = CachedArticle {
            html: "<p>Body text</p><img src=\"/api/media/m1\" alt=\"\">".into(),
            media: vec![CachedMedia {
                id: "m1".into(),
                mime_type: "image/png".into(),
                bytes: png,
            }],
            status: CopyStatus::Saved,
            error: None,
            word_count: 2,
            fetched_at: "2026-12-11T12:00:00Z".into(),
        };
        let storage = Storage::for_database(&c).unwrap();
        let epoch = storage.cache_generation(&id.0).unwrap();
        assert!(storage.cache_put(&id.0, epoch, false, copy).unwrap());
        let state = State {
            c,
            offline: true,
            key: "secret".into(),
            guest_key: "friend".into(),
            changed: Arc::default(),
            wake: egui::Context::default(),
            last: RefCell::new(None),
        };
        (directory, state, id)
    }
    fn request(method: &str, target: &str, cookie: bool, form: &str) -> Request {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let pairs = |s: &str| {
            url::form_urlencoded::parse(s.as_bytes())
                .into_owned()
                .collect()
        };
        Request {
            method: method.into(),
            path: path.into(),
            query: pairs(query),
            form: pairs(form),
            cookie_key: cookie.then(|| "secret".into()),
        }
    }
    fn text(response: &Response) -> String {
        String::from_utf8_lossy(&response.body).into_owned()
    }

    #[tokio::test]
    async fn refuses_requests_without_the_key_and_trades_the_link_for_a_cookie() {
        let (_dir, state, id) = fixture();
        let refused = respond(&state, &request("GET", "/", false, "")).await;
        assert_eq!(refused.status, "403 Forbidden");
        let wrong = Request {
            cookie_key: Some("secreT".into()),
            ..request("GET", &format!("/a/{}", id.0), false, "")
        };
        assert_eq!(respond(&state, &wrong).await.status, "403 Forbidden");
        let linked = respond(&state, &request("GET", "/?k=secret", false, "")).await;
        assert_eq!(linked.status, "303 See Other");
        assert!(
            linked
                .headers
                .iter()
                .any(|h| h.starts_with("Set-Cookie: reader_key=secret;")
                    && h.contains("HttpOnly")
                    && h.contains("SameSite=Strict"))
        );
        // The icon is public so the home screen can show it.
        assert_eq!(
            respond(&state, &request("GET", "/icon.png", false, ""))
                .await
                .status,
            "200 OK"
        );
    }

    #[tokio::test]
    async fn lists_and_reads_articles_with_escaped_text_and_local_images() {
        let (_dir, state, id) = fixture();
        let inbox = text(&respond(&state, &request("GET", "/", true, "")).await);
        assert!(inbox.contains(&format!("/a/{}", id.0)));
        assert!(inbox.contains("A &lt;careful&gt; title"));
        let page = respond(&state, &request("GET", &format!("/a/{}", id.0), true, "")).await;
        let page = text(&page);
        assert!(page.contains("Body text"));
        assert!(page.contains(&format!("\"/m/{}/m1\"", id.0)));
        let image = respond(
            &state,
            &request("GET", &format!("/m/{}/m1", id.0), true, ""),
        )
        .await;
        assert_eq!((image.status, image.kind), ("200 OK", "image/png"));
        let missing = respond(&state, &request("GET", "/a/../etc", true, "")).await;
        assert_eq!(missing.status, "404 Not Found");
    }

    #[tokio::test]
    async fn actions_change_the_library_and_tell_the_mac() {
        let (_dir, state, id) = fixture();
        let path = format!("/a/{}", id.0);
        for (action, location) in [
            ("read", path.as_str()),
            ("favorite", path.as_str()),
            ("archive", "/"),
        ] {
            let response = respond(
                &state,
                &request("POST", &path, true, &format!("do={action}")),
            )
            .await;
            assert!(response.headers.contains(&format!("Location: {location}")));
            assert!(state.changed.swap(false, Ordering::Relaxed));
        }
        let article = library::metadata(&state.c, &id).unwrap();
        assert!(
            article.read_at.is_some()
                && article.favorited_at.is_some()
                && article.archived_at.is_some()
        );
        let unknown = respond(&state, &request("POST", &path, true, "do=delete")).await;
        assert_eq!(unknown.status, "400 Bad Request");
        assert!(library::metadata(&state.c, &id).is_ok());
    }

    #[tokio::test]
    async fn the_guest_link_reads_but_never_changes_the_library() {
        let (_dir, state, id) = fixture();
        let linked = respond(&state, &request("GET", "/?k=friend", false, "")).await;
        assert!(
            linked
                .headers
                .iter()
                .any(|h| h.starts_with("Set-Cookie: reader_key=friend;"))
        );
        let guest = |method: &str, target: &str, form: &str| Request {
            cookie_key: Some("friend".into()),
            ..request(method, target, false, form)
        };
        let path = format!("/a/{}", id.0);
        let page = text(&respond(&state, &guest("GET", &path, "")).await);
        assert!(page.contains("Body text") && !page.contains("<form class=actions"));
        let manifest = text(&respond(&state, &guest("GET", "/manifest.webmanifest", "")).await);
        assert!(manifest.contains("/?k=friend") && !manifest.contains("secret"));
        let refused = respond(&state, &guest("POST", &path, "do=archive")).await;
        assert_eq!(refused.status, "403 Forbidden");
        assert!(!state.changed.load(Ordering::Relaxed));
        assert!(
            library::metadata(&state.c, &id)
                .unwrap()
                .archived_at
                .is_none()
        );
        // An unset guest key never matches an empty cookie.
        let state = State {
            guest_key: String::new(),
            ..state
        };
        let empty = Request {
            cookie_key: Some(String::new()),
            ..request("GET", "/", false, "")
        };
        assert_eq!(respond(&state, &empty).await.status, "403 Forbidden");
    }
}
