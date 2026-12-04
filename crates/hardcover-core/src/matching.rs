//! Matching books from outside Hardcover (a Goodreads or StoryGraph export,
//! a list the reader pasted) to Hardcover's, many at once: what
//! `Client::match_books` decides once it has looked the ids up and searched.
//!
//! An item is `(title, author, ISBN, outside ids)`, any of them. An ISBN or
//! an outside id that Hardcover maps to a book is `Exact`, unless the title
//! given disagrees with it, when a search decides. The rest go to Hardcover's
//! search, one request each, in the items' order, as far as the call's
//! budget goes ([`MatchBudget`]); the items it doesn't reach are
//! [`ItemMatch::NotTried`], to be asked for again. A search's candidates are
//! judged by title ([`title_fit`]: the title as given, without a Goodreads
//! series note like "(The Expanse, #1)", against Hardcover's, each with or
//! without its subtitle) and by the authors' surnames ([`author_fit`]), all
//! through `crate::text`'s folding, so case, accents and Arabic letter forms
//! don't matter. Pure, so every rule is pinned by a test.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::text::search_words;
use crate::{BookSummary, EditionId, Error};

/// The most searches one call sends: about 20 seconds at the client's rate
/// limit (a burst of 8, then one a second). A ceiling: in a 60 s tool call
/// the budget's time ([`MATCH_REQUEST_ROOM`]) usually ends after about as
/// many, and fewer on a slow network or behind the app's own requests.
pub const MATCH_SEARCHES_PER_CALL: usize = 20;

/// How long before a call must answer its budget should stop
/// ([`MatchBudget::stop_by`]): the last request it lets start may get a 429,
/// wait out the client's one automatic retry and time out again, about 33 s
/// in all.
pub const MATCH_REQUEST_ROOM: Duration = crate::api::matching::REQUEST_ROOM;

/// Ids per lookup request (ISBNs count both their forms).
pub const MATCH_LOOKUP_BATCH: usize = 100;

/// Search results judged per item.
pub const MATCH_CANDIDATES: u32 = 10;

/// One book to find, as the caller has it. At least one of the title and
/// the ids is needed to find anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchItem {
    /// The caller's own id for the item, echoed back.
    pub key: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    /// As given: ISBN-10 or ISBN-13, with any hyphens, spaces or spreadsheet
    /// quoting (`="0441013597"`).
    pub isbn: Option<String>,
    pub goodreads_id: Option<String>,
    pub storygraph_id: Option<String>,
    pub openlibrary_id: Option<String>,
}

/// How sure a match is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    None,
    Low,
    Medium,
    High,
    /// By ISBN or an outside id.
    Exact,
}

impl Confidence {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Exact => "exact",
        }
    }
}

/// What found a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchedBy {
    Isbn,
    Goodreads,
    StoryGraph,
    OpenLibrary,
    Search,
}

impl MatchedBy {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Isbn => "isbn",
            Self::Goodreads => "goodreads",
            Self::StoryGraph => "storygraph",
            Self::OpenLibrary => "openlibrary",
            Self::Search => "search",
        }
    }
}

/// A platform whose ids Hardcover maps to its books (`book_mappings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Goodreads,
    StoryGraph,
    OpenLibrary,
}

impl Platform {
    pub const ALL: [Self; 3] = [Self::Goodreads, Self::StoryGraph, Self::OpenLibrary];

    /// Hardcover's `platforms.id` (read live, 2026-12-04).
    #[must_use]
    pub fn id(self) -> i64 {
        match self {
            Self::Goodreads => 1,
            Self::StoryGraph => 27,
            Self::OpenLibrary => 3,
        }
    }

    #[must_use]
    pub fn matched_by(self) -> MatchedBy {
        match self {
            Self::Goodreads => MatchedBy::Goodreads,
            Self::StoryGraph => MatchedBy::StoryGraph,
            Self::OpenLibrary => MatchedBy::OpenLibrary,
        }
    }

    /// The item's id on this platform, as Hardcover stores it, if it has a
    /// usable one.
    #[must_use]
    pub fn external_id(self, item: &MatchItem) -> Option<String> {
        match self {
            Self::Goodreads => item.goodreads_id.as_deref().and_then(goodreads_id),
            Self::StoryGraph => item.storygraph_id.as_deref().and_then(storygraph_id),
            Self::OpenLibrary => item.openlibrary_id.as_deref().and_then(openlibrary_id),
        }
    }
}

/// What a call may spend on searches.
#[derive(Debug, Clone)]
pub struct MatchBudget {
    /// No request starts after this.
    pub stop_by: Instant,
    pub max_searches: usize,
    /// Set when the caller gave up: nothing more is sent.
    pub cancelled: Arc<AtomicBool>,
}

impl MatchBudget {
    /// Whether another request may start now.
    #[must_use]
    pub fn allows(&self) -> bool {
        !self.cancelled.load(Ordering::Relaxed) && Instant::now() < self.stop_by
    }
}

/// A book an ISBN or an outside id led to: the canonical book when the one
/// mapped was merged into another, and the edition only when it is that
/// book's.
#[derive(Debug, Clone, PartialEq)]
pub struct IdHit {
    pub by: MatchedBy,
    pub book: BookSummary,
    pub edition: Option<EditionId>,
}

/// A book found for an item.
#[derive(Debug, Clone, PartialEq)]
pub struct BookMatch {
    pub book: BookSummary,
    /// The edition the ISBN or outside id names.
    pub edition: Option<EditionId>,
    /// Never [`Confidence::None`].
    pub confidence: Confidence,
    pub matched_by: MatchedBy,
    /// Up to three other books it could be, below [`Confidence::High`].
    pub alternatives: Vec<BookSummary>,
}

/// What became of one item.
#[derive(Debug, Clone, PartialEq)]
pub enum ItemMatch {
    Found(Box<BookMatch>),
    /// No book is likely; `alternatives` are the closest search results.
    NotFound {
        alternatives: Vec<BookSummary>,
        /// Hardcover's search failed for this item alone.
        search_failed: bool,
    },
    /// Its search would have gone past the budget, or searching stopped.
    NotTried,
}

/// A book found.
fn found(m: BookMatch) -> ItemMatch {
    ItemMatch::Found(Box::new(m))
}

impl ItemMatch {
    /// The confidence a result reports; `None` for one not tried.
    #[must_use]
    pub fn confidence(&self) -> Option<Confidence> {
        match self {
            Self::Found(m) => Some(m.confidence),
            Self::NotFound { .. } => Some(Confidence::None),
            Self::NotTried => None,
        }
    }
}

/// Every item's result, in the order given.
#[derive(Debug)]
pub struct MatchResults {
    pub items: Vec<ItemMatch>,
    /// Why searching stopped before the budget did: a failure that would
    /// repeat for every search (the network, the session, the rate limit).
    pub stopped: Option<Error>,
}

impl MatchResults {
    /// Nothing tried: the budget ran out before the first request.
    #[must_use]
    pub fn none_tried(len: usize) -> Self {
        Self {
            items: vec![ItemMatch::NotTried; len],
            stopped: None,
        }
    }
}

/// What one search did.
pub(crate) enum Searched {
    /// Hardcover's results, in its order.
    Found(Vec<BookSummary>),
    /// It failed for this item only (an API error such as search's own
    /// timeout, an unreadable answer).
    Failed,
    /// It failed in a way that would repeat: no more searches.
    Stopped(Error),
}

// ----- ids -----

/// The forms an ISBN is looked up by: as given and as its other form
/// (ISBN-10 to ISBN-13 and back; a 979 ISBN-13 has no ISBN-10). Only digits
/// and `X` count, so hyphens, spaces and spreadsheet quoting go; nine digits
/// are an ISBN-10 that lost its leading zero in a spreadsheet. `None` when it
/// can't be an ISBN.
#[must_use]
pub fn isbn_forms(raw: &str) -> Option<Vec<String>> {
    let mut isbn: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, 'x' | 'X'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if isbn.len() == 9 && isbn.chars().all(|c| c.is_ascii_digit()) {
        isbn.insert(0, '0');
    }
    let digits_before = |n: usize| isbn[..n].chars().all(|c| c.is_ascii_digit());
    match isbn.len() {
        10 if digits_before(9) => {
            let thirteen = isbn13_of(&isbn[..9]);
            Some(vec![isbn, thirteen])
        }
        13 if digits_before(13) => {
            let ten = isbn.strip_prefix("978").map(isbn10_of);
            Some(std::iter::once(isbn.clone()).chain(ten).collect())
        }
        _ => None,
    }
}

/// The ISBN-13 of an ISBN-10's first nine digits.
fn isbn13_of(nine: &str) -> String {
    let body = format!("978{nine}");
    let sum: u32 = body
        .chars()
        .filter_map(|c| c.to_digit(10))
        .enumerate()
        .map(|(i, d)| if i % 2 == 0 { d } else { d * 3 })
        .sum();
    format!("{body}{}", (10 - sum % 10) % 10)
}

/// The ISBN-10 of an ISBN-13, which only a 978 one has: the demo's
/// editions list only the ISBN-13.
#[cfg(any(test, feature = "demo"))]
pub(crate) fn isbn10(isbn13: &str) -> Option<String> {
    let rest = isbn13.strip_prefix("978")?;
    (rest.len() == 10 && rest.chars().all(|c| c.is_ascii_digit())).then(|| isbn10_of(rest))
}

/// The ISBN-10 of an ISBN-13 without its 978: its first nine digits and a
/// new check digit.
fn isbn10_of(after_978: &str) -> String {
    let nine = &after_978[..9];
    let sum: u32 = nine
        .chars()
        .filter_map(|c| c.to_digit(10))
        .zip((2..=10).rev())
        .map(|(d, w)| d * w)
        .sum();
    let check = match (11 - sum % 11) % 11 {
        10 => 'X',
        d => char::from_digit(d, 10).unwrap_or('0'),
    };
    format!("{nine}{check}")
}

/// A Goodreads book id: its digits, from the id ("44767458"), the id with
/// its slug ("44767458-dune", "44767458.Dune") or the book's page
/// (`https://www.goodreads.com/book/show/44767458-dune`).
#[must_use]
pub fn goodreads_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let tail = raw.rsplit_once("/show/").map_or(raw, |(_, t)| t);
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// An Open Library id as Hardcover maps it: an edition as `/books/OL…M`, a
/// work as `/works/OL…W`, from the bare id, the path or the page's URL.
/// (Only edition ids were seen live.)
#[must_use]
pub fn openlibrary_id(raw: &str) -> Option<String> {
    raw.split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|part| {
            let upper = part.to_ascii_uppercase();
            let rest = upper.strip_prefix("OL")?;
            let (digits, kind) = rest.split_at(rest.len().checked_sub(1)?);
            if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            match kind {
                "M" => Some(format!("/books/OL{digits}M")),
                "W" => Some(format!("/works/OL{digits}W")),
                _ => None,
            }
        })
}

/// A StoryGraph book id: the id, or the last part of the book's page
/// (`https://app.thestorygraph.com/books/<id>`). Its form wasn't checked
/// live, so it is passed on as given otherwise.
#[must_use]
pub fn storygraph_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let path = raw.split(['?', '#']).next().unwrap_or(raw);
    let id = path
        .rsplit_once("/books/")
        .map_or(path, |(_, id)| id)
        .trim_matches('/');
    (!id.is_empty()).then(|| id.to_owned())
}

// ----- titles and authors -----

/// `title` without the series notes Goodreads exports carry at its end:
/// "Leviathan Wakes (The Expanse, #1)" is "Leviathan Wakes".
#[must_use]
pub fn without_series_note(title: &str) -> &str {
    let mut title = title.trim();
    while let Some(open) = title.strip_suffix(')').and_then(|t| t.rfind('(')) {
        if !title[open..].contains('#') {
            break;
        }
        title = title[..open].trim_end();
    }
    title
}

/// A title's words, folded, without a leading article (when more words
/// follow).
fn title_words(title: &str) -> Vec<String> {
    let mut words = search_words(title);
    if words.len() > 1 && matches!(words[0].as_str(), "the" | "a" | "an") {
        words.remove(0);
    }
    words
}

/// The words of a title as given: whole, and before its subtitle (`:`).
struct GivenTitle {
    full: Vec<String>,
    main: Vec<String>,
}

impl GivenTitle {
    fn new(title: &str) -> Self {
        let title = without_series_note(title);
        Self {
            full: title_words(title),
            main: title_words(title.split(':').next().unwrap_or(title)),
        }
    }
}

/// How a book's title fits the one given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TitleFit {
    Different,
    /// The same before their subtitles, or mostly the same words: a
    /// different subtitle or edition note, a translation's wording.
    Close,
    /// The same, with or without either subtitle.
    Same,
}

/// How `book`'s title fits `given`. Words are folded, a leading article
/// doesn't count, and a subtitle may be on either side or neither: "Dune" is
/// the same as "Dune: Deluxe Edition", but "Mistborn: The Final Empire" is
/// not the same as "Mistborn: Secret History", only close.
#[must_use]
pub fn title_fit(given: &str, book: &BookSummary) -> TitleFit {
    let given = GivenTitle::new(given);
    if given.full.is_empty() {
        return TitleFit::Different;
    }
    let title = without_series_note(&book.title);
    let full = title_words(title);
    let main = title_words(title.split(':').next().unwrap_or(title));
    let mut with_subtitle = full.clone();
    if let Some(sub) = &book.subtitle {
        with_subtitle.extend(search_words(sub));
    }
    let same = given.full == full
        || given.full == with_subtitle
        || given.full == main
        || given.main == full
        || given.main == with_subtitle;
    if same {
        return TitleFit::Same;
    }
    if given.main == main || mostly_same(&given.full, &full) || starts_with(&given.full, &full) {
        return TitleFit::Close;
    }
    TitleFit::Different
}

/// At least 60% of the words in either are in both.
fn mostly_same(a: &[String], b: &[String]) -> bool {
    let both = a.iter().filter(|w| b.contains(w)).count();
    let either = a.len() + b.len() - both;
    either > 0 && both * 5 >= either * 3
}

/// One begins with the other, which has two words or more: "Dune Messiah"
/// and "Dune Messiah Illustrated", not "Dune" and "Dune Messiah".
fn starts_with(a: &[String], b: &[String]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 2 && long.starts_with(short)
}

/// The surnames in an author as given: the last word of each name, where
/// names are split at `;`, `&`, `/`, " and " and commas (so "Herbert, Frank"
/// gives both words, and either matches), suffixes such as "Jr." left out.
#[must_use]
pub fn surnames(author: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in author
        .split([';', '&', '/', ','])
        .flat_map(|p| p.split(" and "))
    {
        let words: Vec<String> = search_words(part)
            .into_iter()
            .filter(|w| !matches!(w.as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "phd"))
            .collect();
        if let Some(last) = words.last()
            && !out.contains(last)
        {
            out.push(last.clone());
        }
    }
    out
}

/// How a book's authors fit the surnames given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorFit {
    Match,
    Mismatch,
    /// No author given, or the book lists none.
    Unknown,
}

/// Whether any of `surnames` is a word of one of `authors`' names.
#[must_use]
pub fn author_fit(surnames: &[String], authors: &[String]) -> AuthorFit {
    if surnames.is_empty() || authors.is_empty() {
        return AuthorFit::Unknown;
    }
    let found = authors
        .iter()
        .any(|a| search_words(a).iter().any(|w| surnames.contains(w)));
    if found {
        AuthorFit::Match
    } else {
        AuthorFit::Mismatch
    }
}

/// How sure a title and author fit make a match.
#[must_use]
pub fn confidence(title: TitleFit, author: AuthorFit) -> Confidence {
    use AuthorFit::{Match, Mismatch, Unknown};
    match (title, author) {
        (TitleFit::Same, Match) => Confidence::High,
        (TitleFit::Same, Unknown) | (TitleFit::Close, Match) => Confidence::Medium,
        (TitleFit::Same, Mismatch) | (TitleFit::Close, Unknown) | (TitleFit::Different, Match) => {
            Confidence::Low
        }
        _ => Confidence::None,
    }
}

/// How many more readers a book must have than another that fits as well
/// to keep [`Confidence::High`]: "Dune" over a "Dune" study guide.
const CLEAR_LEAD: u32 = 5;

/// Search results judged for an item.
struct Judged {
    /// The best result and its confidence, if any is likely.
    best: Option<(BookSummary, Confidence)>,
    alternatives: Vec<BookSummary>,
}

/// Judges `candidates` (Hardcover's order) for `item`: the best confidence
/// wins, ties going to Hardcover's order. A high match keeps high only when
/// no other book fits as well, or it has [`CLEAR_LEAD`] times the readers
/// of each that does. Below high, up to three alternatives come with it, the
/// likeliest first; with nothing likely, the results sharing a word with the
/// title.
fn judge(item: &MatchItem, candidates: &[BookSummary]) -> Judged {
    let Some(title) = item.title.as_deref() else {
        return Judged {
            best: None,
            alternatives: Vec::new(),
        };
    };
    let names = item.author.as_deref().map_or_else(Vec::new, surnames);
    let mut scored: Vec<(usize, Confidence)> = candidates
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let fit = confidence(title_fit(title, b), author_fit(&names, &b.authors));
            (i, fit)
        })
        .collect();
    // Stable: ties keep Hardcover's order.
    scored.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
    let others = |best: usize| {
        let id = candidates[best].id;
        scored
            .iter()
            .filter(move |(i, c)| *c >= Confidence::Low && candidates[*i].id != id)
            .map(|(i, _)| candidates[*i].clone())
    };
    match scored.first().copied() {
        Some((best, mut fit)) if fit > Confidence::None => {
            let book = &candidates[best];
            if fit == Confidence::High {
                let readers = |b: &BookSummary| b.users_count.unwrap_or(0);
                let rivals = scored
                    .iter()
                    .filter(|(i, c)| *c == Confidence::High && candidates[*i].id != book.id);
                let clear = rivals.clone().all(|(i, _)| {
                    readers(book) >= readers(&candidates[*i]).saturating_mul(CLEAR_LEAD)
                });
                if !clear {
                    fit = Confidence::Medium;
                }
            }
            let alternatives = if fit < Confidence::High {
                dedup(others(best)).take(3).collect()
            } else {
                Vec::new()
            };
            Judged {
                best: Some((book.clone(), fit)),
                alternatives,
            }
        }
        _ => {
            let words = GivenTitle::new(title).full;
            let near = candidates
                .iter()
                .filter(|b| title_words(&b.title).iter().any(|w| words.contains(w)))
                .cloned();
            Judged {
                best: None,
                alternatives: dedup(near).take(3).collect(),
            }
        }
    }
}

/// `books` without a book seen before.
fn dedup(books: impl Iterator<Item = BookSummary>) -> impl Iterator<Item = BookSummary> {
    let mut seen = Vec::new();
    books.filter(move |b| {
        if seen.contains(&b.id) {
            false
        } else {
            seen.push(b.id);
            true
        }
    })
}

/// What Hardcover's search is asked for an item: the title without its
/// series note, then the first author, "First Last" when written "Last,
/// First"; punctuation goes (Typesense and the demo match words).
#[must_use]
pub fn search_query(item: &MatchItem) -> Option<String> {
    let title = without_series_note(item.title.as_deref()?);
    let mut words = plain_words(title);
    if words.is_empty() {
        return None;
    }
    if let Some(author) = item.author.as_deref() {
        let first = author.split([';', '&', '/']).next().unwrap_or(author);
        let first = match first.split_once(',') {
            Some((last, given)) if !given.trim().is_empty() => format!("{given} {last}"),
            _ => first.to_owned(),
        };
        words.extend(plain_words(&first));
    }
    Some(words.join(" "))
}

/// The words of `text`, as written, apostrophes dropped.
fn plain_words(text: &str) -> Vec<String> {
    text.replace(['\'', '’'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

// ----- the decision -----

/// Decides every item from its id hits (`hits[i]`, the most trusted first:
/// ISBN, Goodreads, StoryGraph, Open Library) and, where needed, a search
/// (`search(query)`, `None` once the budget won't allow another).
///
/// - Hits that all lead to one book are `Exact`, unless a title was given
///   and is different: then a search decides. The book found again is
///   `Exact`; a high search match elsewhere is taken as `Medium`, with the
///   id's book as an alternative; otherwise the id's book is `Medium`.
/// - Hits leading to several books: the one the title and author fit best
///   (`High` at most, `Low` at least; `Medium` without a title), the others
///   as alternatives.
/// - No hits: the search's best ([`judge`]).
///
/// Searches go in the items' order. Once one stops (the budget, or a
/// failure that would repeat), every item still needing one is `NotTried`.
pub(crate) fn decide(
    items: &[MatchItem],
    hits: Vec<Vec<IdHit>>,
    mut search: impl FnMut(&str) -> Option<Searched>,
) -> MatchResults {
    let mut stopped: Option<Error> = None;
    let mut out_of_budget = false;
    let mut results = Vec::with_capacity(items.len());
    for (item, hits) in items.iter().zip(hits) {
        let mut books: Vec<&IdHit> = Vec::new();
        for hit in &hits {
            if !books.iter().any(|b| b.book.id == hit.book.id) {
                books.push(hit);
            }
        }
        // A title with no words ("?") can't disagree with an id.
        let title = item
            .title
            .as_deref()
            .filter(|t| !search_words(without_series_note(t)).is_empty());
        let fit_of = |b: &BookSummary| {
            title.map(|t| {
                let names = item.author.as_deref().map_or_else(Vec::new, surnames);
                (
                    title_fit(t, b),
                    confidence(title_fit(t, b), author_fit(&names, &b.authors)),
                )
            })
        };
        if books.len() > 1 {
            // The ids disagree: the title and author choose.
            let mut ranked: Vec<(&IdHit, Confidence)> = books
                .iter()
                .map(|h| (*h, fit_of(&h.book).map_or(Confidence::Medium, |(_, c)| c)))
                .collect();
            ranked.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
            let (chosen, fit) = ranked[0];
            results.push(found(BookMatch {
                book: chosen.book.clone(),
                edition: chosen.edition,
                // A title that fits none of them can't vouch for one.
                confidence: fit.clamp(Confidence::Low, Confidence::High),
                matched_by: chosen.by,
                alternatives: ranked[1..]
                    .iter()
                    .take(3)
                    .map(|(h, _)| h.book.clone())
                    .collect(),
            }));
            continue;
        }
        let id_hit = books.first().copied();
        if let Some(hit) = id_hit
            && fit_of(&hit.book).is_none_or(|(t, _)| t != TitleFit::Different)
        {
            results.push(found(BookMatch {
                book: hit.book.clone(),
                edition: hit.edition,
                confidence: Confidence::Exact,
                matched_by: hit.by,
                alternatives: Vec::new(),
            }));
            continue;
        }
        let Some(query) = search_query(item) else {
            results.push(ItemMatch::NotFound {
                alternatives: Vec::new(),
                search_failed: false,
            });
            continue;
        };
        let searched = if stopped.is_some() || out_of_budget {
            None
        } else {
            search(&query)
        };
        let candidates = match searched {
            None => {
                out_of_budget = true;
                results.push(ItemMatch::NotTried);
                continue;
            }
            Some(Searched::Stopped(e)) => {
                stopped = Some(e);
                results.push(ItemMatch::NotTried);
                continue;
            }
            Some(Searched::Failed) => None,
            Some(Searched::Found(books)) => Some(books),
        };
        results.push(match (id_hit, candidates) {
            (Some(hit), None) => found(BookMatch {
                book: hit.book.clone(),
                edition: hit.edition,
                confidence: Confidence::Medium,
                matched_by: hit.by,
                alternatives: Vec::new(),
            }),
            (Some(hit), Some(candidates)) => verified(hit, item, &candidates),
            (None, None) => ItemMatch::NotFound {
                alternatives: Vec::new(),
                search_failed: true,
            },
            (None, Some(candidates)) => match judge(item, &candidates) {
                Judged {
                    best: Some((book, confidence)),
                    alternatives,
                } => found(BookMatch {
                    book,
                    edition: None,
                    confidence,
                    matched_by: MatchedBy::Search,
                    alternatives,
                }),
                Judged {
                    best: None,
                    alternatives,
                } => ItemMatch::NotFound {
                    alternatives,
                    search_failed: false,
                },
            },
        });
    }
    MatchResults {
        items: results,
        stopped,
    }
}

/// An id's book whose title differs from the one given, checked against a
/// search for the title.
fn verified(hit: &IdHit, item: &MatchItem, candidates: &[BookSummary]) -> ItemMatch {
    let judged = judge(item, candidates);
    match judged.best {
        Some((book, _)) if book.id == hit.book.id => found(BookMatch {
            book: hit.book.clone(),
            edition: hit.edition,
            confidence: Confidence::Exact,
            matched_by: hit.by,
            alternatives: Vec::new(),
        }),
        Some((book, Confidence::High)) => {
            let mut alternatives = vec![hit.book.clone()];
            alternatives.extend(
                judged
                    .alternatives
                    .into_iter()
                    .filter(|b| b.id != hit.book.id),
            );
            alternatives.truncate(3);
            found(BookMatch {
                book,
                edition: None,
                confidence: Confidence::Medium,
                matched_by: MatchedBy::Search,
                alternatives,
            })
        }
        best => {
            let alternatives = best
                .map(|(b, _)| b)
                .into_iter()
                .chain(judged.alternatives)
                .filter(|b| b.id != hit.book.id);
            found(BookMatch {
                book: hit.book.clone(),
                edition: hit.edition,
                confidence: Confidence::Medium,
                matched_by: hit.by,
                alternatives: dedup(alternatives).take(3).collect(),
            })
        }
    }
}

#[cfg(test)]
mod tests;
