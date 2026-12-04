//! Check GitHub for a newer release and replace this app bundle with it.
//!
//! The latest version comes from the redirect of `/releases/latest`, so no API
//! token or rate-limited JSON endpoint is involved. Every release uploads its
//! disk image under the fixed name `Reader.dmg` (`Read-Later.dmg` before the
//! rename). Installation verifies the mounted app, stages a copy beside the
//! running bundle, and leaves the swap to a small shell helper that runs after
//! this process has exited. The app was called Read Later, so an old bundle is
//! replaced by `Reader.app` in the same folder.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub const REPOSITORY: &str = "rakshithxaloori/reader-macOS";
/// A rename of the repository makes GitHub answer `/releases/latest` with a
/// redirect to the new name first; accept any repository of this owner so the
/// next rename does not break installed copies.
const OWNER: &str = "rakshithxaloori";
/// Redirects followed to reach the tag: a rename hop, then the tag itself.
const MAX_HOPS: usize = 3;
/// Launch checks run at most once per this interval.
pub const CHECK_INTERVAL_SECONDS: i64 = 24 * 60 * 60;
/// A disk image larger than this is not a Reader release.
const MAX_IMAGE_BYTES: u64 = 60_000_000;
pub const APP_NAME: &str = "Reader.app";
/// Releases before the rename ship this image and bundle name.
const LEGACY_IMAGE: &str = "Read-Later.dmg";
const LEGACY_APP_NAME: &str = "Read Later.app";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);
impl Version {
    /// Accept exactly `X.Y.Z` or `vX.Y.Z`. Pre-release and build suffixes are
    /// not offered as updates.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let mut next = || {
            let part = parts.next()?;
            (!part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        };
        let version = Self(next()?, next()?, next()?);
        parts.next().is_none().then_some(version)
    }
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("Cargo version is X.Y.Z")
    }
    pub fn tag(self) -> String {
        format!("v{self}")
    }
}
impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Read the release version from the `Location` of `/releases/latest`.
pub fn release_from_location(location: &str) -> Option<Version> {
    let path = github_path(location)?;
    match path.split('/').collect::<Vec<_>>()[..] {
        ["", owner, repo, "releases", "tag", tag]
            if owner.eq_ignore_ascii_case(OWNER) && !repo.is_empty() =>
        {
            Version::parse(tag)
        }
        _ => None,
    }
}

/// The `/releases/latest` URL of a renamed repository, from GitHub's redirect.
fn renamed_latest(location: &str) -> Option<String> {
    let path = github_path(location)?;
    match path.split('/').collect::<Vec<_>>()[..] {
        ["", owner, repo, "releases", "latest"]
            if owner.eq_ignore_ascii_case(OWNER) && !repo.is_empty() =>
        {
            Some(format!("https://github.com{path}"))
        }
        _ => None,
    }
}

fn github_path(location: &str) -> Option<String> {
    let url = url::Url::parse(location)
        .or_else(|_| url::Url::parse("https://github.com")?.join(location))
        .ok()?;
    (url.host_str() == Some("github.com")).then(|| url.path().to_owned())
}

/// The newer release, if `latest` is one.
pub fn newer(latest: Version, current: Version) -> Option<Version> {
    (latest > current).then_some(latest)
}

pub fn image_url(version: Version, name: &str) -> String {
    format!(
        "https://github.com/{REPOSITORY}/releases/download/{}/{name}",
        version.tag()
    )
}
pub fn release_page(version: Version) -> String {
    format!(
        "https://github.com/{REPOSITORY}/releases/tag/{}",
        version.tag()
    )
}

fn client(redirects: bool) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("Reader/", env!("CARGO_PKG_VERSION")))
        .redirect(if redirects {
            reqwest::redirect::Policy::limited(5)
        } else {
            reqwest::redirect::Policy::none()
        })
        .connect_timeout(Duration::from_secs(15))
        .build()?)
}

/// The newest published release.
pub async fn latest() -> Result<Version> {
    let client = client(false)?;
    let mut url = format!("https://github.com/{REPOSITORY}/releases/latest");
    for _ in 0..MAX_HOPS {
        let response = tokio::time::timeout(Duration::from_secs(25), client.head(&url).send())
            .await
            .map_err(|_| anyhow::anyhow!("GitHub did not answer within 25 seconds"))??;
        ensure!(
            response.status().is_redirection(),
            "GitHub answered {} instead of naming the latest release",
            response.status()
        );
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .context("GitHub did not name the latest release")?;
        if let Some(version) = release_from_location(location) {
            return Ok(version);
        }
        url = renamed_latest(location)
            .with_context(|| format!("The latest release is not an X.Y.Z version: {location}"))?;
    }
    bail!("GitHub redirected too many times before naming the latest release")
}

#[derive(Clone, Debug)]
pub enum Event {
    Checked {
        manual: bool,
        result: Result<Version, String>,
    },
    Progress(String),
    /// The verified new bundle is staged beside the running one.
    Staged(Install),
    /// This copy cannot replace itself; the download opened in the browser.
    OpenedDownload(Version),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub version: Version,
    pub bundle: PathBuf,
    pub staged: PathBuf,
}

pub type Sender = std::sync::mpsc::Sender<Event>;

pub fn check(
    runtime: &tokio::runtime::Runtime,
    manual: bool,
    events: Sender,
    wake: impl Fn() + Send + 'static,
) {
    runtime.spawn(async move {
        let result = latest().await.map_err(|e| format!("{e:#}"));
        let _ = events.send(Event::Checked { manual, result });
        wake();
    });
}

/// The `.app` this executable runs from, if it is a bundle at all.
pub fn current_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    exe.parent()?
        .parent()?
        .parent()
        .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        .map(Path::to_path_buf)
}

/// Download, verify and stage `version`, or open its download in the browser
/// when this copy cannot replace itself.
pub fn install(
    runtime: &tokio::runtime::Runtime,
    version: Version,
    events: Sender,
    wake: impl Fn() + Send + Sync + 'static,
) {
    let wake = std::sync::Arc::new(wake);
    let handle = runtime.handle().clone();
    runtime.spawn_blocking(move || {
        let progress = |message: &str| {
            let _ = events.send(Event::Progress(message.into()));
            wake();
        };
        let event = match current_bundle().filter(|b| parent_writable(b)) {
            None => match open_download(version) {
                Ok(()) => Event::OpenedDownload(version),
                Err(e) => Event::Failed(format!("{e:#}")),
            },
            Some(bundle) => match stage(&handle, version, &bundle, &progress) {
                Ok(staged) => Event::Staged(Install {
                    version,
                    bundle,
                    staged,
                }),
                Err(e) => Event::Failed(format!("{e:#}")),
            },
        };
        let _ = events.send(event);
        wake();
    });
}

fn parent_writable(bundle: &Path) -> bool {
    let Some(parent) = bundle.parent() else {
        return false;
    };
    let probe = parent.join(format!(".Reader.update-probe-{}", std::process::id()));
    std::fs::create_dir(&probe).is_ok() && std::fs::remove_dir(&probe).is_ok()
}

fn open_download(version: Version) -> Result<()> {
    run("/usr/bin/open", &[release_page(version).as_str()])
}

pub fn staging_path(bundle: &Path) -> PathBuf {
    bundle.with_file_name(".Reader.update.app")
}
/// Where the new bundle goes: `Reader.app` beside the running one.
pub fn target_path(bundle: &Path) -> PathBuf {
    bundle.with_file_name(APP_NAME)
}

/// Update files live in the per-user temporary folder, outside the library,
/// and only free disk space decides whether an update can run.
fn work_dir() -> PathBuf {
    std::env::temp_dir().join("reader-update")
}

/// Fail early, with a clear message, when a volume cannot hold `bytes` more.
fn ensure_free(path: &Path, bytes: u64, what: &str) -> Result<()> {
    let free = fs2::available_space(path)
        .with_context(|| format!("Cannot measure free space at {}", path.display()))?;
    ensure!(
        free >= bytes,
        "Not enough free disk space to {what}: {} MB needed, {} MB free on the volume holding {}",
        bytes.div_ceil(1_000_000),
        free / 1_000_000,
        path.display()
    );
    Ok(())
}

fn stage(
    runtime: &tokio::runtime::Handle,
    version: Version,
    bundle: &Path,
    progress: &dyn Fn(&str),
) -> Result<PathBuf> {
    let target = target_path(bundle);
    ensure!(
        target == bundle || !target.exists(),
        "{} already exists next to this app. Remove one of them and try again.",
        target.display()
    );
    let work = work_dir();
    remove(&work)?;
    std::fs::create_dir_all(&work)?;
    let result = (|| {
        progress("Downloading");
        let image = work.join("update.dmg");
        runtime.block_on(download(version, &image))?;
        stage_image(&image, version, bundle, progress)
    })();
    let _ = remove(&work);
    result
}

/// Verify the app in `image` and copy it beside `bundle`. The image is
/// detached and deleted before returning, on success and on failure.
fn stage_image(
    image: &Path,
    version: Version,
    bundle: &Path,
    progress: &dyn Fn(&str),
) -> Result<PathBuf> {
    // reqwest never sets quarantine; clear any a policy may have added.
    let _ = run(
        "/usr/bin/xattr",
        &["-dr", "com.apple.quarantine", path(image)?],
    );
    progress("Verifying");
    let mount = image.with_extension("mount");
    remove(&mount)?;
    std::fs::create_dir_all(&mount)?;
    run(
        "/usr/bin/hdiutil",
        &[
            "attach",
            "-nobrowse",
            "-readonly",
            "-noautoopen",
            "-mountpoint",
            path(&mount)?,
            path(image)?,
        ],
    )
    .context("The downloaded disk image could not be opened")?;
    let staged = staging_path(bundle);
    let copied = (|| {
        let app = [APP_NAME, LEGACY_APP_NAME]
            .into_iter()
            .map(|name| mount.join(name))
            .find(|app| app.is_dir())
            .context("The disk image does not contain Reader")?;
        verify(&app, version)?;
        remove(&staged)?;
        let parent = bundle.parent().context("The app has no parent folder")?;
        ensure_free(
            parent,
            crate::storage::measured_bytes(&app)?.saturating_add(10_000_000),
            "copy the new app",
        )?;
        progress("Copying");
        run("/usr/bin/ditto", &[path(&app)?, path(&staged)?])
    })();
    let _ = run("/usr/bin/hdiutil", &["detach", "-quiet", path(&mount)?]);
    let _ = std::fs::remove_dir(&mount);
    // Free the image's space before the swap briefly holds two bundles.
    let _ = remove(image);
    if let Err(error) = copied {
        let _ = remove(&staged);
        return Err(error);
    }
    let finished = (|| {
        let _ = run(
            "/usr/bin/xattr",
            &["-dr", "com.apple.quarantine", path(&staged)?],
        );
        // A bundle built from this checkout points at its library. The
        // released image is portable, so keep that pointer and re-seal.
        let pointer = Path::new("Contents/Resources/default-data-directory");
        if bundle.join(pointer).is_file() {
            std::fs::copy(bundle.join(pointer), staged.join(pointer))?;
            run(
                "/usr/bin/codesign",
                &["--force", "--sign", "-", path(&staged)?],
            )?;
        }
        verify(&staged, version)
    })();
    if finished.is_err() {
        let _ = remove(&staged);
    }
    finished.map(|()| staged)
}

async fn download(version: Version, destination: &Path) -> Result<()> {
    let client = client(true)?;
    let mut response = None;
    for name in ["Reader.dmg", LEGACY_IMAGE] {
        let attempt = client
            .get(image_url(version, name))
            .timeout(Duration::from_secs(300))
            .send()
            .await?;
        if attempt.status() != reqwest::StatusCode::NOT_FOUND {
            response = Some(attempt.error_for_status()?);
            break;
        }
    }
    let mut response = response.context("The release has no Reader.dmg")?;
    let declared = response.content_length();
    let expected = declared.unwrap_or(MAX_IMAGE_BYTES);
    ensure!(
        expected <= MAX_IMAGE_BYTES,
        "The release image is unexpectedly large"
    );
    // The image, plus room to verify it, in the temporary folder.
    ensure_free(
        destination.parent().unwrap_or(destination),
        expected.saturating_mul(2),
        "download the update",
    )?;
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await? {
        written += chunk.len() as u64;
        ensure!(written <= expected, "The download is larger than announced");
        file.write_all(&chunk)?;
    }
    file.sync_all()?;
    ensure!(
        response_complete(written, declared),
        "The download ended early"
    );
    Ok(())
}

/// A download is complete when it is non-empty and, if the server declared a
/// length, exactly that long.
fn response_complete(written: u64, declared: Option<u64>) -> bool {
    written > 0 && declared.is_none_or(|length| written == length)
}

/// The bundle at `app` is intact and is the release we asked for.
fn verify(app: &Path, version: Version) -> Result<()> {
    ensure!(
        app.join("Contents/MacOS/macos-read-later").is_file(),
        "The disk image does not contain Reader"
    );
    let found = output(
        "/usr/bin/plutil",
        &[
            "-extract",
            "CFBundleShortVersionString",
            "raw",
            "-o",
            "-",
            path(&app.join("Contents/Info.plist"))?,
        ],
    )?;
    ensure!(
        Version::parse(found.trim()) == Some(version),
        "The disk image contains version {} instead of {version}",
        found.trim()
    );
    run("/usr/bin/codesign", &["--verify", "--strict", path(app)?])
        .context("The downloaded app's signature is not intact")
}

/// Start the helper that replaces `bundle` once `pid` exits, then relaunches.
pub fn spawn_swap(install: &Install) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let backup = install.bundle.with_file_name(".Reader.previous.app");
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(SWAP_SCRIPT)
        .arg("reader-update")
        .arg(std::process::id().to_string())
        .arg(&install.bundle)
        .arg(&install.staged)
        .arg(backup)
        .arg(target_path(&install.bundle))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("The update helper could not start")?;
    Ok(())
}

/// Wait up to two minutes for the app to quit, then swap by rename so either
/// the old or the new complete bundle is always in place. The new bundle goes
/// to `target`, which differs from `app` when an old Read Later is replaced.
const SWAP_SCRIPT: &str = r#"pid=$1 app=$2 new=$3 old=$4 target=$5
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 1200 ] && exit 1
  sleep 0.1
done
rm -rf "$old"
if [ "$target" != "$app" ] && [ -e "$target" ]; then
  rm -rf "$new"
  exec /usr/bin/open "$app"
fi
if mv "$app" "$old"; then
  if mv "$new" "$target"; then
    rm -rf "$old"
    exec /usr/bin/open "$target"
  fi
  mv "$old" "$app"
fi
rm -rf "$new"
exec /usr/bin/open "$app"
"#;

fn remove(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Ok(std::fs::remove_dir_all(path)?),
        Ok(_) => Ok(std::fs::remove_file(path)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn path(p: &Path) -> Result<&str> {
    p.to_str().context("Path is not UTF-8")
}
fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("{program} could not run"))?;
    if !out.status.success() {
        bail!(
            "{} failed: {}",
            Path::new(program)
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
fn run(program: &str, args: &[&str]) -> Result<()> {
    output(program, args).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_only_plain_releases() {
        assert_eq!(Version::parse("v0.3.2"), Some(Version(0, 3, 2)));
        assert_eq!(Version::parse("10.20.30"), Some(Version(10, 20, 30)));
        for garbage in [
            "",
            "v",
            "0.3",
            "0.3.2.1",
            "v0.3.2-beta.1",
            "0.3.2+build",
            "va.b.c",
            "0..2",
            "v 0.3.2",
            "-1.0.0",
            "1.0.0 ",
            "99999999999.0.0",
        ] {
            assert_eq!(Version::parse(garbage), None, "{garbage:?}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn only_strictly_newer_releases_are_offered() {
        let current = Version(0, 3, 2);
        assert_eq!(newer(Version(0, 3, 2), current), None);
        assert_eq!(newer(Version(0, 3, 1), current), None);
        assert_eq!(newer(Version(0, 2, 9), current), None);
        assert_eq!(newer(Version(0, 3, 10), current), Some(Version(0, 3, 10)));
        assert_eq!(newer(Version(0, 4, 0), current), Some(Version(0, 4, 0)));
        assert_eq!(newer(Version(1, 0, 0), current), Some(Version(1, 0, 0)));
    }

    #[test]
    fn release_redirects_name_the_tag() {
        let base = format!("https://github.com/{REPOSITORY}/releases");
        assert_eq!(
            release_from_location(&format!("{base}/tag/v0.3.2")),
            Some(Version(0, 3, 2))
        );
        assert_eq!(
            release_from_location(&format!("/{REPOSITORY}/releases/tag/v1.2.3")),
            Some(Version(1, 2, 3))
        );
        for location in [
            base.clone(),
            format!("{base}/tag/v0.4.0-rc.1"),
            format!("{base}/tag/latest"),
            format!("{base}/tag/v0.4.0/extra"),
            "https://example.com/rakshithxaloori/reader-macOS/releases/tag/v9.0.0".into(),
            "https://github.com/someone/else/releases/tag/v9.0.0".into(),
            "not a url".into(),
        ] {
            assert_eq!(release_from_location(&location), None, "{location}");
        }
        // A tag under a former name of the repository still counts.
        assert_eq!(
            release_from_location(
                "https://github.com/rakshithxaloori/macOS-reader/releases/tag/v0.3.7"
            ),
            Some(Version(0, 3, 7))
        );
    }

    #[test]
    fn rename_redirects_lead_to_the_new_latest() {
        assert_eq!(
            renamed_latest("https://github.com/rakshithxaloori/reader-macOS/releases/latest")
                .as_deref(),
            Some("https://github.com/rakshithxaloori/reader-macOS/releases/latest")
        );
        for location in [
            "https://github.com/someone/else/releases/latest",
            "https://example.com/rakshithxaloori/reader-macOS/releases/latest",
            "https://github.com/login",
        ] {
            assert_eq!(renamed_latest(location), None, "{location}");
        }
    }

    #[test]
    fn image_url_uses_the_fixed_asset_name() {
        assert_eq!(
            image_url(Version(0, 4, 0), "Reader.dmg"),
            "https://github.com/rakshithxaloori/reader-macOS/releases/download/v0.4.0/Reader.dmg"
        );
        assert_eq!(
            target_path(Path::new("/Applications/Read Later.app")),
            Path::new("/Applications/Reader.app")
        );
    }

    #[test]
    fn downloads_must_match_their_declared_length() {
        assert!(response_complete(10, Some(10)));
        assert!(!response_complete(9, Some(10)));
        assert!(!response_complete(0, None));
        assert!(response_complete(5, None));
        // A declared length equal to the cap is still a declared length.
        assert!(!response_complete(5, Some(MAX_IMAGE_BYTES)));
    }

    /// A fake signed Reader.app at `version` inside a new disk image.
    fn release_image(dir: &Path, version: &str) -> PathBuf {
        let source = dir.join("image-source");
        let app = source.join(APP_NAME);
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/macos-read-later")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.reading-list.native.test</string>
<key>CFBundleExecutable</key><string>macos-read-later</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        run(
            "/usr/bin/codesign",
            &["--force", "--sign", "-", path(&app).unwrap()],
        )
        .unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let image = work.join("update.dmg");
        run(
            "/usr/bin/hdiutil",
            &[
                "create",
                "-quiet",
                "-fs",
                "HFS+",
                "-format",
                "UDZO",
                "-srcfolder",
                path(&source).unwrap(),
                path(&image).unwrap(),
            ],
        )
        .unwrap();
        image
    }

    #[test]
    fn staging_succeeds_with_a_library_over_the_old_100_mb_limit() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        let storage = crate::storage::Storage::new(&library, 45_000_000).unwrap();
        // 45 MB of app plus 120 MB of in-flight library work: far past the
        // retired 100 MB cap, which once refused the update download.
        let _work = storage.reserve("large import", 120_000_000).unwrap();
        let usage = storage.snapshot().unwrap();
        assert!(usage.total_bytes() + usage.reserved_bytes > 100_000_000);
        assert!(!work_dir().starts_with(&library));
        let image = release_image(dir.path(), "9.9.9");
        let bundle = dir.path().join("apps").join(LEGACY_APP_NAME);
        std::fs::create_dir_all(bundle.join("Contents/Resources")).unwrap();
        let pointer = "Contents/Resources/default-data-directory";
        std::fs::write(bundle.join(pointer), format!("{}\n", library.display())).unwrap();

        let staged = stage_image(&image, Version(9, 9, 9), &bundle, &|_| {}).unwrap();
        assert_eq!(staged, staging_path(&bundle));
        verify(&staged, Version(9, 9, 9)).unwrap();
        assert_eq!(
            std::fs::read_to_string(staged.join(pointer)).unwrap(),
            std::fs::read_to_string(bundle.join(pointer)).unwrap()
        );
        assert!(!image.exists() && !image.with_extension("mount").exists());
        // Nothing was written into the library.
        assert_eq!(
            storage.snapshot().unwrap().managed_bytes,
            usage.managed_bytes
        );
    }

    #[test]
    fn staging_cleans_up_when_the_image_is_the_wrong_version() {
        let dir = tempfile::tempdir().unwrap();
        let image = release_image(dir.path(), "9.9.8");
        let bundle = dir.path().join("apps").join(APP_NAME);
        std::fs::create_dir_all(&bundle).unwrap();
        let error = stage_image(&image, Version(9, 9, 9), &bundle, &|_| {}).unwrap_err();
        assert!(format!("{error:#}").contains("9.9.8 instead of 9.9.9"));
        assert!(!image.exists() && !image.with_extension("mount").exists());
        assert!(!staging_path(&bundle).exists());
    }

    #[test]
    fn free_space_checks_name_the_shortfall() {
        let dir = tempfile::tempdir().unwrap();
        ensure_free(dir.path(), 1, "test").unwrap();
        let error = ensure_free(dir.path(), u64::MAX, "download the update").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("Not enough free disk space to download the update")
        );
    }

    #[test]
    fn swap_replaces_the_bundle_and_keeps_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("Read Later.app");
        let app = target_path(&legacy);
        let new = staging_path(&legacy);
        let old = dir.path().join(".Reader.previous.app");
        // Replace `open` so the test does not launch anything.
        let script = SWAP_SCRIPT.replace("exec /usr/bin/open", "exec /bin/echo");
        let swap = |current: &Path| {
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", &script, "sh", "999999999"])
                .args([current, &new, &old, &target_path(current)])
                .output()
                .unwrap();
            assert!(out.status.success());
            PathBuf::from(String::from_utf8(out.stdout).unwrap().trim())
        };
        let bundle = |path: &Path, version: &str| {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("v"), version).unwrap();
        };
        // An old Read Later is replaced by Reader.app, which is relaunched.
        bundle(&legacy, "0.3.2");
        bundle(&new, "0.4.0");
        assert_eq!(swap(&legacy), app);
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "0.4.0");
        assert!(!legacy.exists() && !new.exists() && !old.exists());
        // A later update keeps the name.
        bundle(&new, "0.4.1");
        assert_eq!(swap(&app), app);
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "0.4.1");
        // A missing staged bundle leaves the current one in place.
        assert_eq!(swap(&app), app);
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "0.4.1");
        // An unrelated Reader.app is never overwritten.
        bundle(&legacy, "0.3.2");
        bundle(&new, "0.4.2");
        assert_eq!(swap(&legacy), legacy);
        assert_eq!(std::fs::read_to_string(app.join("v")).unwrap(), "0.4.1");
        assert_eq!(std::fs::read_to_string(legacy.join("v")).unwrap(), "0.3.2");
        assert!(!new.exists());
    }
}
