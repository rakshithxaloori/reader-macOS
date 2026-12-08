/// Shared content column for single-column pages (WhatsApp, Import / export).
pub const PAGE_WIDTH: f32 = 880.;
pub mod controls;
pub mod dialog;
pub mod library;
pub mod rail;
pub mod reader;
pub mod secondary;
pub mod update;

use crate::{backend::Command, domain::*};

/// The transparent title bar overlaps the top of every pane. Keep it free of
/// controls so the window stays draggable and the traffic lights stay clear.
pub const TITLEBAR_INSET: f32 = 28.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Inbox,
    Favorites,
    Archive,
    UpNext,
    QuickHits,
    DeepDives,
    Library,
    Feeds,
    Magazines,
    WhatsApp,
    ImportExport,
}
impl View {
    /// The article list a view shows, if it is a library list.
    pub fn scope(self) -> Option<crate::domain::Scope> {
        use crate::domain::Scope;
        match self {
            Self::Inbox => Some(Scope::Inbox),
            Self::Favorites => Some(Scope::Favorites),
            Self::Archive => Some(Scope::Archive),
            Self::UpNext => Some(Scope::UpNext),
            Self::QuickHits => Some(Scope::QuickHits),
            Self::DeepDives => Some(Scope::DeepDives),
            Self::Library => Some(Scope::Library),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Inbox => "Inbox",
            Self::Favorites => "Favorites",
            Self::Archive => "Archive",
            Self::UpNext => crate::domain::Shelf::UpNext.label(),
            Self::QuickHits => crate::domain::Shelf::QuickHits.label(),
            Self::DeepDives => crate::domain::Shelf::DeepDives.label(),
            Self::Library => crate::domain::Shelf::Library.label(),
            Self::Feeds => "Your feeds",
            Self::Magazines => "Magazines",
            Self::WhatsApp => "WhatsApp",
            Self::ImportExport => "Import / export",
        }
    }
}
#[derive(Clone, Debug)]
pub enum Action {
    Navigate(View),
    Open(ArticleId),
    /// Put an article on a shelf, or back to routing by length with `None`.
    Shelve {
        id: ArticleId,
        shelf: Option<Shelf>,
    },
    CloseReader,
    OpenArticlePdf,
    /// Show the original PDF (true) or the extracted text in the reader.
    PdfMode(bool),
    Query(Query),
    LoadMore,
    Command(Command),
    ChooseImport,
    ChooseExport,
    SaveDialog,
    FeedDialog,
    /// Show every article from one feed, regardless of status.
    OpenFeed {
        id: String,
        title: String,
    },
    SelectMagazine,
    SelectDelete,
    CancelSelection,
    ShowDetails {
        title: String,
        message: String,
    },
    ToggleSelection(ArticleId),
    ConfirmDelete(Vec<ArticleId>),
    ConfirmDeleteMatching {
        query: Query,
        expected: u32,
    },
    Group(bool),
    DraftDialog,
    FontSize(f32),
    SaveLocalCopy(ArticleId),
    RemoveLocalCopy(ArticleId),
    ReaderFont(crate::reader_style::ReaderFont),
    Appearance(crate::theme::Appearance),
    WhatsAppConnect(String),
    WhatsAppDisconnect,
    Quit,
}

pub mod icons;
pub mod magazine;

pub mod import_export;
pub mod whatsapp;
