//! `cached_tags` cleaned up before anything shows it.
//!
//! Tags are free text that readers and their import tools write, and a
//! good share of what `cached_tags` holds isn't a tag of the book at all.
//! Read live, read-only, on 2026-12-04 (the 1,500 most read books, a
//! library, and 1,000 books with 3 to 40 readers), the noise is:
//! - scraps of a JSON array imported as text: `["History"`, `"War"]`;
//! - several tags joined into one: `Fantasy; Literary Fiction`,
//!   `Literature & Fiction|Mystery`, and in genres the publishers' subject
//!   paths, `Fiction / Fantasy / Epic` (whose `General` says nothing);
//! - the rest of a library subject heading cut at its commas: genres that
//!   start with a space (` American`, ` Sherlock (Fictitious character)`,
//!   ` 1939-1945`), which never stand on their own;
//! - a reader's own shelves and copies: `physical-tbr`, `did-not-finish`,
//!   `owned-epub`, `Kindle`, `Audiobooks`, `calibre import`, `#all#`,
//!   `Shelf: 12 …`, a URL;
//! - one importer's publication data, `2021 Release; 2020s; Modern
//!   Discovery; Goodreads 2020-2025 Collection; History`, or `Epic Fantasy;
//!   Published 2011; 2010s; 21th century`: only its genre is about the book.
//!
//! [`clean`] splits, tidies, drops all of that, and merges what is left by
//! [`genre_key`], adding the votes of every spelling up. It hides nothing
//! for having few votes: on that sample, showing only the tags with 3 votes
//! or more (when any had that many) halved the genres a book page shows,
//! and what it hid was mostly real (Adventure, Science Fiction, Young
//! Adult).

use super::genre::genre_key;

/// The `cached_tags` category a tag comes from: how it is split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Genre,
    Mood,
    Tag,
    ContentWarning,
}

/// A tag cleaned up: its spellings merged.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CleanTag {
    /// [`genre_key`] of the name.
    pub key: String,
    /// The best written spelling ([`clean`]).
    pub name: String,
    /// Every spelling's votes together.
    pub votes: u32,
}

/// The tags of one category, from `(name, votes)` as `cached_tags` lists
/// them: split where several were joined, tidied, without the names that
/// aren't tags of the book, and merged by [`genre_key`], the most voted
/// first (equal votes keep their order). A merged tag is named after its
/// most voted spelling, an all lower case one ("fantasy") only when no
/// other is written, then the first.
pub fn clean<S: AsRef<str>>(
    category: Category,
    tags: impl IntoIterator<Item = (S, u32)>,
) -> Vec<CleanTag> {
    // (tag, the rank of the spelling it is named after)
    let mut merged: Vec<(CleanTag, (u8, u32))> = Vec::new();
    for (raw, votes) in tags {
        for name in parts(category, raw.as_ref()) {
            let key = genre_key(name);
            if key.is_empty() || is_not_a_tag(name, &key) {
                continue;
            }
            let rank = (case_rank(name), votes);
            if let Some((tag, best)) = merged.iter_mut().find(|(t, _)| t.key == key) {
                tag.votes = tag.votes.saturating_add(votes);
                if rank > *best {
                    name.clone_into(&mut tag.name);
                    *best = rank;
                }
            } else {
                merged.push((
                    CleanTag {
                        key,
                        name: name.to_owned(),
                        votes,
                    },
                    rank,
                ));
            }
        }
    }
    let mut tags: Vec<CleanTag> = merged.into_iter().map(|(t, _)| t).collect();
    // Stable: equal votes keep their order.
    tags.sort_by_key(|t| std::cmp::Reverse(t.votes));
    tags
}

/// The tags one `cached_tags` name holds, each tidied. Empty when the name
/// is the rest of a subject heading (a genre starting with a space). A list
/// of an importer's publication data keeps only the parts without digits
/// that aren't its own labels.
fn parts(category: Category, raw: &str) -> Vec<&str> {
    if category == Category::Genre && raw.starts_with(char::is_whitespace) {
        return Vec::new();
    }
    let separators: &[char] = match category {
        Category::Genre => &[';', '|', '/'],
        // A warning's slash is its own ("Injury/Injury detail").
        Category::Mood | Category::Tag | Category::ContentWarning => &[';', '|'],
    };
    let parts: Vec<&str> = raw
        .split(separators)
        .map(tidy)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() > 1 && parts.iter().any(|p| is_publication(p)) {
        return parts
            .into_iter()
            .filter(|p| !p.contains(|c: char| c.is_ascii_digit()))
            .filter(|p| !IMPORT_LABELS.contains(&genre_key(p).as_str()))
            .collect();
    }
    parts
}

/// A name with surrounding spaces, quotes and brackets taken off.
fn tidy(name: &str) -> &str {
    name.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\u{201C}' | '\u{201D}' | '[' | ']')
    })
}

/// 0 for a spelling all in lower case ("fantasy"), else 1 (also a script
/// without case).
fn case_rank(name: &str) -> u8 {
    let upper = name.chars().any(char::is_uppercase);
    let lower = name.chars().any(char::is_lowercase);
    u8::from(upper || !lower)
}

/// "Published 2011" or "2021 Release": the importer's publication data.
fn is_publication(name: &str) -> bool {
    let key = genre_key(name);
    let words: Vec<&str> = key.split(' ').collect();
    matches!(words.as_slice(), ["published", y] | [y, "release"] if is_year(y))
}

fn is_year(word: &str) -> bool {
    word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit())
}

/// The importer's own labels in its publication lists (beside the dates).
const IMPORT_LABELS: [&str; 4] = [
    "modern discovery",
    "book critic collection",
    "book critic selection",
    "hottest books of the season",
];

/// Names, by [`genre_key`], that are a reader's shelf, copy or reading
/// status, not something about the book.
const SHELF_KEYS: [&str; 60] = [
    "all",
    "audible",
    "audio",
    "audio book",
    "audio books",
    "audiobook",
    "audiobooks",
    "book club",
    "bookclub",
    "books i own",
    "currently reading",
    "default",
    "did not finish",
    "digitally own",
    "dnf",
    "dual format",
    "e book",
    "ebook",
    "ebooks",
    "epub",
    "favorite",
    "favorites",
    "favourite",
    "favourites",
    "from audible",
    "general",
    "hardback",
    "hardcover",
    "have pc",
    "have phone",
    "have tablet",
    "kindle",
    "kindle book",
    "kindle books",
    "kindle unlimited",
    "libby",
    "library",
    "my books",
    "own",
    "owned",
    "owned books",
    "owned epub",
    "paperback",
    "physical",
    "physical book",
    "physical books",
    "physical tbr",
    "purchase",
    "purchased",
    "re read",
    "read",
    "reread",
    "series",
    "tbr",
    "to buy",
    "to read",
    "unread",
    "want to read",
    "wish list",
    "wishlist",
];

/// Whether a tidied name, with its [`genre_key`], is something other than a
/// tag of the book: a reader's shelf ([`SHELF_KEYS`]), an import's mark
/// ("calibre import", "imported from …"), a shelf by number ("Shelf: 12 …"), a reading plan, a link, a year on its
/// own, publication data, or a Goodreads list.
fn is_not_a_tag(name: &str, key: &str) -> bool {
    let has_word = |w: &str| key.split(' ').any(|k| k == w);
    let lower = name.to_lowercase();
    SHELF_KEYS.contains(&key)
        || has_word("import")
        || has_word("imported")
        || has_word("goodreads")
        || lower.starts_with("shelf:")
        || lower.contains("://")
        || lower.starts_with("www.")
        || key.starts_with("reading plan")
        || key.starts_with("reading challenge")
        || is_year(key)
        || is_publication(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(category: Category, tags: &[(&str, u32)]) -> Vec<String> {
        clean(category, tags.iter().copied())
            .into_iter()
            .map(|t| t.name)
            .collect()
    }

    #[test]
    fn json_scraps_lose_their_quotes_and_brackets_and_merge() {
        let genres = [
            ("Audiobooks", 1),
            ("\"War\"]", 1),
            ("\"Audiobooks\"", 1),
            ("[\"History\"", 1),
            ("history", 1),
        ];
        let cleaned = clean(Category::Genre, genres);
        let got: Vec<(&str, u32)> = cleaned.iter().map(|t| (t.name.as_str(), t.votes)).collect();
        assert_eq!(got, [("History", 2), ("War", 1)]);
    }

    #[test]
    fn joined_tags_are_split() {
        assert_eq!(
            names(
                Category::Genre,
                &[
                    ("Literature & Fiction|Science Fiction & Fantasy", 4),
                    ("Fantasy; Literary Fiction", 3),
                ]
            ),
            [
                "Literature & Fiction",
                "Science Fiction & Fantasy",
                "Fantasy",
                "Literary Fiction"
            ]
        );
        assert_eq!(
            names(Category::ContentWarning, &[("Sexual assault; Violence", 2)]),
            ["Sexual assault", "Violence"]
        );
    }

    #[test]
    fn subject_paths_split_in_genres_only() {
        assert_eq!(
            names(
                Category::Genre,
                &[("Fiction / Fantasy / Epic", 5), ("FICTION/General", 2)]
            ),
            ["Fiction", "Fantasy", "Epic"]
        );
        assert_eq!(
            names(Category::ContentWarning, &[("Injury/Injury detail", 9)]),
            ["Injury/Injury detail"]
        );
    }

    #[test]
    fn the_rest_of_a_subject_heading_is_left_out() {
        assert_eq!(
            names(
                Category::Genre,
                &[
                    (" American", 3),
                    (" Holmes (Fictitious character)", 2),
                    (" 1939-1945", 1),
                    ("Mystery", 2),
                ]
            ),
            ["Mystery"]
        );
    }

    #[test]
    fn shelves_imports_and_links_are_not_tags() {
        let tags = [
            ("physical-tbr", 8),
            ("\"did-not-finish\"]", 5),
            ("owned-epub", 1),
            ("Kindle", 1),
            ("calibre import", 1),
            ("imported-from-some-app", 1),
            ("#all#", 1),
            ("Shelf: 07 Weekend Reads", 1),
            ("https://example.com/shelf/", 1),
            ("reading-plan-2027", 1),
            ("2021", 1),
            ("bookclub", 1),
            ("found family", 1),
        ];
        assert_eq!(names(Category::Tag, &tags), ["found family"]);
    }

    #[test]
    fn publication_lists_keep_only_what_the_book_is() {
        assert_eq!(
            names(
                Category::Tag,
                &[
                    (
                        "2021 Release; 2020s; Modern Discovery; Goodreads 2020-2025 Collection; History",
                        1
                    ),
                    ("Epic Fantasy; Published 2011; 2010s; 21th century", 1),
                ]
            ),
            ["History", "Epic Fantasy"]
        );
        // Dates in a list that isn't publication data stay.
        assert_eq!(
            names(Category::Tag, &[("1920s; Jazz Age", 1)]),
            ["1920s", "Jazz Age"]
        );
    }

    #[test]
    fn the_best_written_spelling_names_the_tag() {
        assert_eq!(
            names(Category::Genre, &[("fantasy", 9), ("Fantasy", 1)]),
            ["Fantasy"]
        );
        assert_eq!(
            names(Category::Genre, &[("FICTION", 2), ("fiction", 5)]),
            ["FICTION"]
        );
        assert_eq!(
            names(Category::Genre, &[("LGBTQ", 30), ("Lgbtq", 1)]),
            ["LGBTQ"]
        );
        assert_eq!(
            names(Category::Genre, &[("Sci-fi", 2), ("Science Fiction", 3)]),
            ["Science Fiction"]
        );
        assert_eq!(names(Category::Genre, &[("فانتزی", 2)]), ["فانتزی"]);
    }
}
