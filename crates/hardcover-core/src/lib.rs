//! GPUI-free core of hardcover-desktop.
//!
//! Everything here is synchronous and blocking: call it from a background
//! thread pool, never from the UI thread. Nothing depends on an async runtime.
//!
//! - [`api`]: GraphQL client for <https://api.hardcover.app/v1/graphql> plus the data models.
//! - [`auth`]: OAuth (authorization code + PKCE over a loopback redirect), token storage and refresh.
//! - [`store`]: SQLite cache of the signed-in user's library.
//! - [`covers`]: on-disk cache of cover images.
//! - [`prefs`]: the user's preferences, a small JSON file.
//! - [`update`]: self-update from signed GitHub releases.
//! - [`tags`]: moods, pace and character votes, the mood line rule, and genres merged across spellings.
//! - [`instance`]: one running app per data directory; a later launch shows it.
//! - [`mcp`]: the MCP server AI assistants start, which forwards their tool calls to the running app.
//! - [`lock`]: advisory file locks between processes (the token refresh, the instance).
//! - `demo` (with the `demo` feature): a sample library of popular books, served without an account.

pub mod api;
pub mod auth;
pub mod covers;
#[cfg(any(test, feature = "demo"))]
pub mod demo;
pub mod error;
pub mod instance;
pub mod lock;
pub mod matching;
pub mod mcp;
pub mod prefs;
pub mod store;
pub mod tags;
pub mod text;
pub mod time;
pub mod update;

mod http;
mod ratelimit;

pub use api::UpcomingBook;
pub use api::{
    AUDIOBOOK_FORMAT_ID, AuthorBook, AuthorDetails, AuthorHit, AuthorId, AuthorRef, AuthorSeries,
    BookDetails, BookId, BookSummary, Client, Contributor, Cover, Date, EDITIONS_PER_PAGE,
    EditionChange, EditionId, EditionSummary, Goal, GoalConditions, GoalId, GoalMetric,
    LIST_BOOKS_PER_PAGE, Length, LibraryEntry, ListBook, ListBookId, ListDraft, ListId,
    ListMembership, ListMemberships, Measure, NewGoal, OWNED_LIST_SLUG, Privacy, ProgressUnit,
    ProgressUpdate, Rating, RatingBucket, ReadId, ReadSession, ReadingStatus, Review,
    ReviewedEntry, SearchHits, SearchPage, SeriesBook, SeriesDetails, SeriesHit, SeriesId,
    SeriesRef, Timestamp, TokenSource, TrackedBook, TrackedSeries, TrendingBook, TrendingPeriod,
    User, UserBookId, UserId, UserList,
};
pub use api::{BOOK_TAGS_BATCH, BookTags, BookTagsLoad, TAG_BOOKS_PER_PAGE, TagBook, TagId};
pub use api::{
    BookCharacter, CommunityReview, OwnReviews, REVIEWS_PER_PAGE, Reviewer, ReviewsPage,
};
pub use api::{
    Coverage, FollowedSeries, LibrarySync, ListEdit, OffsetPage, Priority, ProgressChange,
    TrackedSeriesLoad,
};
pub use api::{FEATURED_VIBES_LIMIT, VIBE_BOOKS_PER_PAGE, Vibe, VibeId, VibeKind};
pub use api::{
    JOURNAL_PAGE_SIZE, JOURNAL_PAGES_PER_CALL, JournalEntry, JournalFilter, JournalKind,
    JournalList, JournalProgress, JournalRead,
};
pub use error::{Error, Result};

/// `User-Agent` sent with every request (API, OAuth and cover downloads).
pub const USER_AGENT: &str = concat!(
    "hardcover-desktop/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/AliSayyah/hardcover-desktop)"
);

/// Directory name used under the XDG config, data and cache directories.
pub const APP_DIR_NAME: &str = "hardcover-desktop";

pub(crate) fn project_dirs() -> Result<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", APP_DIR_NAME)
        .ok_or_else(|| Error::Storage("could not determine the home directory".into()))
}
