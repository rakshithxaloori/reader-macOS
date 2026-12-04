use anyhow::{Result, bail, ensure};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;

pub const MAX_RESPONSE: usize = 5 * 1024 * 1024;
/// A saved PDF link is kept whole in the article cache, so it must fit there.
pub const MAX_PDF: usize = 15 * 1024 * 1024;
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0
                || x == 10
                || x == 127
                || x >= 224
                || x == 169 && y == 254
                || x == 172 && (16..=31).contains(&y)
                || x == 192 && y == 168
                || x == 100 && (64..=127).contains(&y)
                || x == 198 && (y == 18 || y == 19)
                || x == 192 && y == 0 && (z == 0 || z == 2)
                || x == 198 && y == 51 && z == 100
                || x == 203 && y == 0 && z == 113)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            if let Some(v4) = a.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            // DNS64/NAT64 networks synthesize 64:ff9b::/96 addresses for
            // IPv4-only hosts (e.g. WordPress.com); judge the embedded IPv4.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                let [a, b] = [s[6].to_be_bytes(), s[7].to_be_bytes()];
                return public_ip(IpAddr::V4([a[0], a[1], b[0], b[1]].into()));
            }
            // 6to4 (2002::/16) wraps an IPv4 address in its next 32 bits.
            if s[0] == 0x2002 {
                let [a, b] = [s[1].to_be_bytes(), s[2].to_be_bytes()];
                return public_ip(IpAddr::V4([a[0], a[1], b[0], b[1]].into()));
            }
            // 3fff::/20 is documentation space (RFC 9637).
            (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && (s[1] == 0xdb8 || s[1] < 0x200))
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}
pub fn normalize_url(input: &str) -> Result<Url> {
    ensure!(input.len() <= 4096, "URL exceeds 4,096 characters");
    let mut u = Url::parse(input.trim())?;
    ensure!(
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none(),
        "Use an HTTP(S) URL without credentials"
    );
    ensure!(
        u.port().is_none_or(|p| p == 80 || p == 443),
        "Only standard web ports are supported"
    );
    let host = u
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("URL has no host"))?;
    ensure!(
        !host.eq_ignore_ascii_case("localhost")
            && !host.to_ascii_lowercase().ends_with(".localhost")
            && !host.to_ascii_lowercase().ends_with(".local"),
        "Private hosts cannot be saved"
    );
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        ensure!(public_ip(ip), "Private network addresses cannot be saved");
    }
    u.set_fragment(None);
    Ok(u)
}
#[derive(Clone, Debug)]
pub struct Resource {
    pub url: Url,
    pub body: Vec<u8>,
    pub content_type: String,
}
pub struct ConditionalResource {
    pub resource: Option<Resource>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}
pub async fn fetch(input: &str, image: bool) -> Result<Resource> {
    if !image && let Some(download) = drive_download(input) {
        // A Drive share link is an HTML viewer; fetch the file itself. Large
        // files answer with a virus-scan form first, which is submitted once.
        let mut fetched = fetch_plain(download.as_str(), false).await;
        if let Ok(page) = &fetched
            && let Some(confirmed) = drive_confirm(page)
        {
            fetched = fetch_plain(confirmed.as_str(), false).await;
        }
        if let Ok(mut file) = fetched
            && file.body.starts_with(b"%PDF-")
        {
            file.url = Url::parse(input)?;
            return Ok(file);
        }
    }
    fetch_plain(input, image).await
}
/// `https://drive.google.com/file/d/<ID>/view…` (or `open?id=<ID>`) → direct download URL.
pub fn drive_download(input: &str) -> Option<Url> {
    let url = Url::parse(input).ok()?;
    if url.host_str()? != "drive.google.com" {
        return None;
    }
    let segments: Vec<_> = url.path_segments()?.collect();
    let id = match segments.as_slice() {
        ["file", "d", id, ..] => id.to_string(),
        ["open"] | ["uc"] => url.query_pairs().find(|(k, _)| k == "id")?.1.into_owned(),
        _ => return None,
    };
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let mut download = Url::parse("https://drive.google.com/uc?export=download").ok()?;
    download.query_pairs_mut().append_pair("id", &id);
    Some(download)
}
fn drive_confirm(page: &Resource) -> Option<Url> {
    if !page.content_type.contains("html") {
        return None;
    }
    let html = scraper::Html::parse_document(std::str::from_utf8(&page.body).ok()?);
    let form = html
        .select(&scraper::Selector::parse("form#download-form").ok()?)
        .next()?;
    let mut action = page.url.join(form.value().attr("action")?).ok()?;
    if action.scheme() != "https" || !action.host_str()?.ends_with(".google.com") {
        return None;
    }
    let inputs = scraper::Selector::parse("input[type=hidden]").ok()?;
    for input in form.select(&inputs) {
        if let (Some(name), Some(value)) = (input.value().attr("name"), input.value().attr("value"))
        {
            action.query_pairs_mut().append_pair(name, value);
        }
    }
    Some(action)
}
async fn fetch_plain(input: &str, image: bool) -> Result<Resource> {
    tokio::time::timeout(
        Duration::from_secs(if image { 8 } else { 25 }),
        fetch_inner(input, image, !image, None, None, MAX_RESPONSE),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Download timed out"))??
    .resource
    .ok_or_else(|| anyhow::anyhow!("Unexpected empty publisher response"))
}
pub async fn fetch_icon(input: &str) -> Result<Resource> {
    tokio::time::timeout(
        Duration::from_secs(8),
        fetch_inner(input, true, false, None, None, 256 * 1024),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Icon download timed out"))??
    .resource
    .ok_or_else(|| anyhow::anyhow!("Empty icon response"))
}
pub async fn fetch_conditional(
    input: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<ConditionalResource> {
    for value in [etag, last_modified].into_iter().flatten() {
        ensure!(
            value.len() <= 1024 && !value.contains(['\r', '\n']),
            "Invalid feed validator"
        );
    }
    tokio::time::timeout(
        Duration::from_secs(25),
        fetch_inner(input, false, false, etag, last_modified, MAX_RESPONSE),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Download timed out"))?
}
async fn fetch_inner(
    input: &str,
    image: bool,
    pdf_allowed: bool,
    etag: Option<&str>,
    last_modified: Option<&str>,
    max_bytes: usize,
) -> Result<ConditionalResource> {
    let mut url = normalize_url(input)?;
    for redirect in 0..=5 {
        let host = url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("Missing hostname"))?
            .trim_matches(['[', ']'])
            .to_owned();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow::anyhow!("Missing port"))?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await?
            .collect();
        ensure!(
            !addresses.is_empty() && addresses.iter().all(|a| public_ip(a.ip())),
            "URL resolves to a private network"
        );
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .resolve(&host, addresses[0])
            .build()?;
        let mut request=client.get(url.clone()).header("User-Agent","ReadLater/0.2 (+private article reader)").header("Accept",if image{"image/png,image/jpeg,image/webp,image/gif,image/x-icon,image/vnd.microsoft.icon"}else{"text/html,application/rss+xml,application/atom+xml,application/xml,text/xml,text/plain,application/pdf"}).header("Accept-Encoding","identity");
        if redirect == 0 {
            if let Some(value) = etag {
                request = request.header("If-None-Match", value);
            }
            if let Some(value) = last_modified {
                request = request.header("If-Modified-Since", value);
            }
        }
        let mut response = request.send().await?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.len() <= 1024)
                .map(str::to_owned)
        };
        let response_etag = header("etag");
        let response_modified = header("last-modified");
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            ensure!(
                redirect == 0 && (etag.is_some() || last_modified.is_some()),
                "Unsolicited unchanged feed response"
            );
            return Ok(ConditionalResource {
                resource: None,
                etag: response_etag,
                last_modified: response_modified,
            });
        }
        if response.status().is_redirection() {
            ensure!(redirect < 5, "Too many redirects");
            let location = response
                .headers()
                .get("location")
                .ok_or_else(|| anyhow::anyhow!("Missing redirect location"))?
                .to_str()?;
            url = normalize_url(url.join(location)?.as_str())?;
            continue;
        }
        ensure!(
            response.status().is_success(),
            "Publisher returned HTTP {}",
            response.status()
        );
        let content_type = response
            .headers()
            .get("content-type")
            .ok_or_else(|| anyhow::anyhow!("Missing content type"))?
            .to_str()?
            .split(';')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if image {
            ensure!(
                matches!(
                    content_type.as_str(),
                    "image/png"
                        | "image/jpeg"
                        | "image/webp"
                        | "image/gif"
                        | "image/x-icon"
                        | "image/vnd.microsoft.icon"
                ),
                "Unsupported raster image format"
            );
        }
        // PDFs are accepted by declared type, or by their bytes when a server
        // sends them as a generic download. Feeds and images never accept them.
        let generic = matches!(
            content_type.as_str(),
            "application/octet-stream" | "binary/octet-stream" | "application/x-pdf"
        );
        let max_bytes = if pdf_allowed && (content_type == "application/pdf" || generic) {
            max_bytes.max(MAX_PDF)
        } else {
            ensure!(
                image
                    || content_type.contains("html")
                    || content_type.contains("xml")
                    || content_type == "text/plain",
                "URL is not an HTML page, PDF or feed"
            );
            max_bytes
        };
        ensure!(
            response
                .content_length()
                .is_none_or(|n| n <= max_bytes as u64),
            "Response exceeds its {max_bytes}-byte limit"
        );
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len() + chunk.len() <= max_bytes,
                "Response exceeds its {max_bytes}-byte limit"
            );
            body.extend_from_slice(&chunk);
        }
        if generic || content_type == "application/pdf" {
            ensure!(
                body.starts_with(b"%PDF-"),
                "URL is not an HTML page, PDF or feed"
            );
        }
        return Ok(ConditionalResource {
            resource: Some(Resource {
                url,
                body,
                content_type: if generic {
                    "application/pdf".into()
                } else {
                    content_type
                },
            }),
            etag: response_etag,
            last_modified: response_modified,
        });
    }
    bail!("Too many redirects")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_boundary() {
        for u in [
            "http://127.0.0.1/a",
            "https://[::1]",
            "https://192.168.1.1",
            "https://100.64.1.1",
            "https://example.local",
            "https://u:p@example.com",
            "https://example.com:8080",
        ] {
            assert!(normalize_url(u).is_err(), "{u}");
        }
        assert_eq!(
            normalize_url("https://Example.com/a#b").unwrap().as_str(),
            "https://example.com/a"
        );
        assert!(public_ip("8.8.8.8".parse().unwrap()));
        // WordPress.com serves from 192.0.78.0/24; only 192.0.0.0/24 and
        // TEST-NET-1 192.0.2.0/24 are special-purpose within 192.0.0.0/16.
        for ip in ["192.0.78.12", "192.0.1.1", "192.2.0.1"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
        assert!(public_ip("64:ff9b::c000:4e0c".parse().unwrap())); // NAT64 192.0.78.12
        assert!(public_ip("2002:808:808::1".parse().unwrap())); // 6to4 8.8.8.8
        assert!(public_ip("3fff:1000::1".parse().unwrap())); // just past 3fff::/20
        for ip in [
            "192.0.0.9",
            "192.0.2.1",
            "::ffff:192.0.2.1",
            "64:ff9b::a00:1",
            "2002:c0a8:101::1", // 6to4 wrapping 192.168.1.1
            "3fff::1",          // documentation, RFC 9637
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
#[cfg(test)]
mod drive_tests {
    #[test]
    fn drive_share_links_map_to_direct_downloads() {
        assert_eq!(
            super::drive_download("https://drive.google.com/file/d/1AbC-d_9/view?usp=sharing")
                .unwrap()
                .as_str(),
            "https://drive.google.com/uc?export=download&id=1AbC-d_9"
        );
        assert!(super::drive_download("https://drive.google.com/open?id=xyz").is_some());
        assert!(super::drive_download("https://drive.google.com/drive/folders/abc").is_none());
        assert!(super::drive_download("https://example.org/file/d/abc/view").is_none());
    }
}
