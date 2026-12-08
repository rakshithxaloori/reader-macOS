use serde::{Deserialize, Serialize};

pub const OWNER: &str = "00000000-0000-4000-8000-000000000001";

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub struct $name(pub String);
        impl $name {
            pub fn new() -> Self {
                Self(uuid::Uuid::new_v4().to_string())
            }
        }
        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }
    };
}
id_type!(ArticleId);
id_type!(FeedId);
id_type!(MagazineId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    Inbox,
    Favorites,
    Archive,
    UpNext,
    QuickHits,
    DeepDives,
    Library,
}
impl Scope {
    /// Lists that show every article whatever its read state.
    pub fn ignores_read(self) -> bool {
        matches!(
            self,
            Self::Favorites | Self::Archive | Self::UpNext | Self::Library
        )
    }
    /// Only the Inbox has the Unread / Read switch. Quick Hits and Deep
    /// Dives are to-read lists: they show unread articles only.
    pub fn has_read_switch(self) -> bool {
        self == Self::Inbox
    }
}
/// Where an unarchived article waits, by effort and intent. Articles with no
/// chosen shelf are routed by length (`library::ROUTE`): Deep Dives past 2,500
/// words or from 5 PDF pages, Quick Hits otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shelf {
    UpNext,
    QuickHits,
    DeepDives,
    Library,
}
impl Shelf {
    pub const ALL: [Self; 4] = [
        Self::UpNext,
        Self::QuickHits,
        Self::DeepDives,
        Self::Library,
    ];
    /// Up Next is a short active queue: adding to a full one means finishing
    /// or removing an article first.
    pub const UP_NEXT_LIMIT: u32 = 7;
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UpNext => "next",
            Self::QuickHits => "quick",
            Self::DeepDives => "deep",
            Self::Library => "library",
        }
    }
    pub fn parse(v: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == v)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::UpNext => "Up Next",
            Self::QuickHits => "Quick Hits",
            Self::DeepDives => "Deep Dives",
            Self::Library => "Library",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadFilter {
    Unread,
    Read,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    All,
    Saved,
    Rss,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    Saved,
    Published,
    Author,
    Publication,
    Title,
    Duration,
}
impl Sort {
    pub const ALL: [Self; 6] = [
        Self::Saved,
        Self::Published,
        Self::Author,
        Self::Publication,
        Self::Title,
        Self::Duration,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Saved => "Date saved",
            Self::Published => "Publication date",
            Self::Author => "Author",
            Self::Publication => "Publication",
            Self::Title => "Title",
            Self::Duration => "Reading time",
        }
    }
    pub fn sql(self) -> &'static str {
        match self {
            Self::Saved => "saved_at",
            Self::Published => "published_at",
            Self::Author => "NULLIF(lower(trim(author)), '')",
            Self::Publication => "NULLIF(lower(trim(site)), '')",
            Self::Title => "NULLIF(lower(trim(title)), '')",
            Self::Duration => "NULLIF(word_count, 0)",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    pub scope: Scope,
    pub read: ReadFilter,
    pub origin: Origin,
    pub sort: Sort,
    pub ascending: bool,
    pub search: String,
    pub publication: String,
    /// Feed id. When set, the list shows every article from that feed,
    /// regardless of read or archive status.
    #[serde(default)]
    pub feed: String,
    #[serde(default)]
    pub feed_title: String,
}
impl Query {
    pub fn for_scope(scope: Scope) -> Self {
        Self {
            scope,
            read: if scope.ignores_read() {
                ReadFilter::Read
            } else {
                ReadFilter::Unread
            },
            origin: Origin::All,
            sort: Sort::Saved,
            ascending: false,
            search: String::new(),
            publication: String::new(),
            feed: String::new(),
            feed_title: String::new(),
        }
    }
    pub fn sort_by(&mut self, sort: Sort) {
        if self.sort == sort {
            self.ascending = !self.ascending
        } else {
            self.sort = sort;
            self.ascending = false;
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CopyStatus {
    Pending,
    Saved,
    Partial,
    Failed,
}
impl CopyStatus {
    pub fn parse(v: &str) -> Result<Self, String> {
        match v {
            "pending" => Ok(Self::Pending),
            "saved" => Ok(Self::Saved),
            "partial" => Ok(Self::Partial),
            "failed" => Ok(Self::Failed),
            _ => Err(format!("Invalid copy status {v}")),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Saved => "saved",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}
/// One publication in the grouped list. `host` is the filter key; `name` is
/// the label most of its articles carry, or the host when none has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Publication {
    pub host: String,
    pub name: String,
    pub count: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Article {
    pub id: ArticleId,
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub site: String,
    pub logo_url: Option<String>,
    pub excerpt: String,
    pub word_count: u32,
    pub status: CopyStatus,
    pub error: Option<String>,
    pub published_at: Option<String>,
    pub saved_at: String,
    pub read_at: Option<String>,
    pub archived_at: Option<String>,
    #[serde(default)]
    pub favorited_at: Option<String>,
    /// The shelf it sits on: chosen, or routed by length. None when archived
    /// outside the Library, or when its length is still unknown.
    #[serde(default)]
    pub shelf: Option<Shelf>,
    pub deliberate: bool,
    pub excluded: bool,
    pub printed: u32,
    pub drafted: u32,
}
impl Article {
    pub fn minutes(&self) -> u32 {
        self.word_count.div_ceil(230)
    }
    pub fn reading_label(&self) -> String {
        if self.word_count == 0 {
            "Reading time unknown".into()
        } else {
            format!("{} min read", self.minutes())
        }
    }
}
#[derive(Clone, Debug)]
pub struct ArticleBody {
    pub article: Article,
    pub html: String,
    pub media: Vec<(String, Vec<u8>)>,
}
impl ArticleBody {
    /// The exact bytes of a saved PDF link, kept beside its reflowed prose.
    pub fn pdf(&self) -> Option<&[u8]> {
        self.media
            .iter()
            .map(|(_, bytes)| bytes.as_slice())
            .find(|bytes| bytes.starts_with(b"%PDF-"))
    }
}
#[derive(Clone, Debug)]
pub struct Feed {
    pub id: FeedId,
    pub url: String,
    pub title: String,
    pub active: bool,
    pub last_polled_at: Option<String>,
    pub error: Option<String>,
    pub activity: FeedActivity,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FeedActivity {
    #[default]
    Idle,
    Queued,
    Running,
}
#[derive(Clone, Debug)]
pub struct Magazine {
    pub id: MagazineId,
    pub title: String,
    pub subtitle: String,
    pub created_at: String,
    pub finalized_at: Option<String>,
    pub issue_number: u32,
    pub paper_size: crate::magazine::PaperSize,
    pub page_count: Option<u32>,
}
#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub inbox: u32,
    pub unread: u32,
    pub archive: u32,
    pub all: u32,
}
#[derive(Clone, Copy, Debug)]
pub enum FeedAction {
    Pause,
    Resume,
    Sync,
    Remove,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrivalKind {
    Web,
    Rss,
    WhatsApp,
    Import,
}
impl ArrivalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Rss => "rss",
            Self::WhatsApp => "whatsapp",
            Self::Import => "web",
        }
    }
}

/// Whole numbers with thousands separators, e.g. 159228 -> "159,228".
pub fn count_label(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
pub fn date_label(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|d| d.format("%b %-d, %Y").to_string())
        .unwrap_or_else(|_| value.chars().take(10).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn count_label_groups_thousands() {
        for (value, label) in [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (159_228, "159,228"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(super::count_label(value), label);
        }
    }
}
