use crate::domain::{Query, Scope};
use crate::reader_style::ReaderFont;
use serde::{Deserialize, Serialize};
use std::{io::Write, os::unix::fs::OpenOptionsExt, path::Path};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub inbox: Query,
    pub favorites: Query,
    pub archive: Query,
    pub appearance: crate::theme::Appearance,
    pub reader_size: f32,
    pub reader_font: ReaderFont,
    pub window_size: [f32; 2],
    pub inbox_scroll: f32,
    pub favorites_scroll: f32,
    pub archive_scroll: f32,
    pub inbox_loaded: u32,
    pub favorites_loaded: u32,
    pub archive_loaded: u32,
    pub inbox_grouped: bool,
    pub favorites_grouped: bool,
    pub archive_grouped: bool,
    pub window_position: Option<[f32; 2]>,
    pub check_for_updates_on_launch: bool,
    /// Unix seconds of the last completed launch check.
    pub last_update_check: i64,
    pub skipped_update: Option<String>,
    /// Archive Inbox articles untouched for this many days; 0 turns it off.
    pub inbox_archive_days: u32,
    /// Serve the library to phones (Read on iPhone). Off until turned on.
    pub phone_server: bool,
    /// Hold off idle sleep while serving, so the phone can reach the Mac.
    pub phone_keep_awake: bool,
    /// The secret in the phone link; empty until first served.
    pub phone_key: String,
    pub up_next: ShelfList,
    pub quick_hits: ShelfList,
    pub deep_dives: ShelfList,
    pub library: ShelfList,
}
/// The Inbox auto-archive choices offered in the menu, in days (0 = never).
pub const INBOX_ARCHIVE_DAYS: [u32; 3] = [0, 21, 30];

/// The persisted list preferences of one triage shelf.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShelfList {
    pub query: Query,
    pub scroll: f32,
    pub loaded: u32,
    pub grouped: bool,
}
impl ShelfList {
    fn new(scope: Scope) -> Self {
        Self {
            query: Query::for_scope(scope),
            scroll: 0.,
            loaded: 60,
            grouped: false,
        }
    }
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            inbox: Query::for_scope(Scope::Inbox),
            favorites: Query::for_scope(Scope::Favorites),
            archive: Query::for_scope(Scope::Archive),
            appearance: crate::theme::Appearance::default(),
            reader_size: 19.,
            reader_font: ReaderFont::default(),
            window_size: [1240., 954.],
            inbox_scroll: 0.,
            favorites_scroll: 0.,
            archive_scroll: 0.,
            inbox_loaded: 60,
            favorites_loaded: 60,
            archive_loaded: 60,
            window_position: None,
            inbox_grouped: false,
            favorites_grouped: false,
            archive_grouped: false,
            check_for_updates_on_launch: true,
            last_update_check: 0,
            skipped_update: None,
            inbox_archive_days: 30,
            phone_server: false,
            phone_keep_awake: true,
            phone_key: String::new(),
            up_next: ShelfList::new(Scope::UpNext),
            quick_hits: ShelfList::new(Scope::QuickHits),
            deep_dives: ShelfList::new(Scope::DeepDives),
            library: ShelfList::new(Scope::Library),
        }
    }
}

/// The persisted list preferences of one article scope.
pub struct List<'a> {
    pub query: &'a mut Query,
    pub scroll: &'a mut f32,
    pub loaded: &'a mut u32,
    pub grouped: &'a mut bool,
}
impl Settings {
    pub fn query(&self, scope: Scope) -> &Query {
        match scope {
            Scope::Inbox => &self.inbox,
            Scope::Favorites => &self.favorites,
            Scope::Archive => &self.archive,
            Scope::UpNext => &self.up_next.query,
            Scope::QuickHits => &self.quick_hits.query,
            Scope::DeepDives => &self.deep_dives.query,
            Scope::Library => &self.library.query,
        }
    }
    pub fn list(&mut self, scope: Scope) -> List<'_> {
        let (query, scroll, loaded, grouped) = match scope {
            Scope::Inbox => (
                &mut self.inbox,
                &mut self.inbox_scroll,
                &mut self.inbox_loaded,
                &mut self.inbox_grouped,
            ),
            Scope::Favorites => (
                &mut self.favorites,
                &mut self.favorites_scroll,
                &mut self.favorites_loaded,
                &mut self.favorites_grouped,
            ),
            Scope::Archive => (
                &mut self.archive,
                &mut self.archive_scroll,
                &mut self.archive_loaded,
                &mut self.archive_grouped,
            ),
            Scope::UpNext | Scope::QuickHits | Scope::DeepDives | Scope::Library => {
                let shelf = match scope {
                    Scope::UpNext => &mut self.up_next,
                    Scope::QuickHits => &mut self.quick_hits,
                    Scope::DeepDives => &mut self.deep_dives,
                    _ => &mut self.library,
                };
                (
                    &mut shelf.query,
                    &mut shelf.scroll,
                    &mut shelf.loaded,
                    &mut shelf.grouped,
                )
            }
        };
        List {
            query,
            scroll,
            loaded,
            grouped,
        }
    }
    /// A launch check is due when enabled and a day has passed since the last.
    pub fn update_check_due(&self, now: i64) -> bool {
        self.check_for_updates_on_launch
            && !(0..crate::updater::CHECK_INTERVAL_SECONDS)
                .contains(&now.saturating_sub(self.last_update_check))
    }
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .map(|mut s: Self| {
                s.reader_size = if s.reader_size.is_finite() {
                    s.reader_size.clamp(15., 27.)
                } else {
                    19.
                };
                for (v, fallback) in s.window_size.iter_mut().zip([1240., 954.]) {
                    if !v.is_finite() || !(600.0..=5000.0).contains(v) {
                        *v = fallback;
                    }
                }
                if !INBOX_ARCHIVE_DAYS.contains(&s.inbox_archive_days) {
                    s.inbox_archive_days = Settings::default().inbox_archive_days;
                }
                s.inbox_loaded = s.inbox_loaded.clamp(60, 1_000_000);
                s.favorites_loaded = s.favorites_loaded.clamp(60, 1_000_000);
                s.archive_loaded = s.archive_loaded.clamp(60, 1_000_000);
                for shelf in [
                    &mut s.up_next,
                    &mut s.quick_hits,
                    &mut s.deep_dives,
                    &mut s.library,
                ] {
                    shelf.loaded = shelf.loaded.clamp(60, 1_000_000);
                }
                s
            })
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let encoded = serde_json::to_vec_pretty(self)?;
        let root = path.parent().and_then(|p| p.parent());
        let _reservation =
            if let Some(root) = root.filter(|p| p.join("storage-policy.json").is_file()) {
                Some(
                    crate::storage::Storage::new(root, crate::storage::DEFAULT_BUNDLE_BYTES)?
                        .require((encoded.len() as u64) * 2 + 16384)?,
                )
            } else {
                None
            };
        let pending = path.with_extension("pending");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&pending)?;
        f.write_all(&encoded)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(pending, path)?;
        std::fs::File::open(
            path.parent()
                .ok_or_else(|| anyhow::anyhow!("Settings directory missing"))?,
        )?
        .sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_font_round_trips_without_resetting_existing_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reader.json");
        let mut settings = Settings::default();
        settings.inbox.search = "retained search".into();
        settings.reader_size = 23.;
        for font in ReaderFont::ALL {
            settings.reader_font = font;
            settings.save(&path).unwrap();
            let loaded = Settings::load(&path);
            assert_eq!(loaded.reader_font, font);
            assert_eq!(loaded.reader_size, 23.);
            assert_eq!(loaded.inbox.search, "retained search");
        }
    }

    #[test]
    fn old_and_unknown_font_preferences_preserve_the_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reader.json");
        for font in [None, Some("unavailable_future_font")] {
            let mut json = serde_json::json!({"reader_size": 24., "inbox_scroll": 143.});
            if let Some(font) = font {
                json["reader_font"] = font.into();
            }
            std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
            let loaded = Settings::load(&path);
            assert_eq!(loaded.reader_font, ReaderFont::Georgia);
            assert_eq!(loaded.reader_size, 24.);
            assert_eq!(loaded.inbox_scroll, 143.);
        }
    }
    #[test]
    fn appearance_round_trip_and_legacy_defaults_preserve_preferences() {
        use crate::theme::Appearance;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for appearance in [Appearance::Light, Appearance::Dark] {
            let settings = Settings {
                appearance,
                reader_size: 23.,
                ..Settings::default()
            };
            settings.save(&path).unwrap();
            let loaded = Settings::load(&path);
            assert_eq!(loaded.appearance, appearance);
            assert_eq!(loaded.reader_size, 23.);
        }
        for value in [
            serde_json::json!({"reader_size": 24.}),
            serde_json::json!({"reader_size": 24., "appearance": "future"}),
        ] {
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            let loaded = Settings::load(&path);
            assert_eq!(loaded.appearance, Appearance::Light);
            assert_eq!(loaded.reader_size, 24.);
        }
    }
    #[test]
    fn update_checks_default_on_and_run_at_most_daily() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reader.json");
        std::fs::write(&path, br#"{"reader_size": 24.0}"#).unwrap();
        let mut loaded = Settings::load(&path);
        assert!(loaded.check_for_updates_on_launch);
        let day = crate::updater::CHECK_INTERVAL_SECONDS;
        assert!(loaded.update_check_due(1_800_000_000));
        loaded.last_update_check = 1_800_000_000;
        assert!(!loaded.update_check_due(1_800_000_000 + day - 1));
        assert!(loaded.update_check_due(1_800_000_000 + day));
        // A clock set backwards does not suppress checks forever.
        assert!(loaded.update_check_due(1_700_000_000));
        loaded.check_for_updates_on_launch = false;
        loaded.skipped_update = Some("0.4.0".into());
        loaded.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert!(!loaded.check_for_updates_on_launch);
        assert!(!loaded.update_check_due(i64::MAX));
        assert_eq!(loaded.skipped_update.as_deref(), Some("0.4.0"));
        assert_eq!(loaded.reader_size, 24.);
    }
    #[test]
    fn inbox_archive_defaults_to_thirty_days_and_keeps_only_offered_choices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reader.json");
        std::fs::write(&path, br#"{"reader_size": 24.0}"#).unwrap();
        assert_eq!(Settings::load(&path).inbox_archive_days, 30);
        for days in INBOX_ARCHIVE_DAYS {
            let mut settings = Settings::load(&path);
            settings.inbox_archive_days = days;
            settings.save(&path).unwrap();
            assert_eq!(Settings::load(&path).inbox_archive_days, days);
        }
        std::fs::write(&path, br#"{"inbox_archive_days": 7}"#).unwrap();
        assert_eq!(Settings::load(&path).inbox_archive_days, 30);
    }
}
