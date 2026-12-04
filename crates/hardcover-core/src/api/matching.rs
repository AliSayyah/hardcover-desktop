//! `Client::match_books`: the requests behind `crate::matching`.
//!
//! One `EditionsByIsbn` request per [`MATCH_LOOKUP_BATCH`] ISBN forms, one
//! `BookMappings` request per platform present and batch of ids, then one
//! search per item still unresolved, in the items' order, within the
//! budget. Each lookup answers with the book and, for a merged duplicate,
//! the canonical book it was merged into (`canonical`), which is what an
//! item resolves to.

use std::collections::BTreeSet;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use super::wire::RawBook;
use super::{Client, queries, search_page};
use crate::matching::{
    IdHit, MATCH_CANDIDATES, MATCH_LOOKUP_BATCH, MatchBudget, MatchItem, MatchResults, MatchedBy,
    Platform, Searched, decide, isbn_forms,
};
use crate::{BookSummary, EditionId, Error, Result};

/// How long a lookup may take: they took about 1.5 s live, and the call's
/// budget leaves this much room after the last request starts.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);

/// Rows a lookup asks for per id looked up: an id may map several
/// editions.
const ROWS_PER_ID: usize = 4;

/// A book as a lookup returns it: itself, and the book it was merged into.
#[derive(Debug, Deserialize)]
pub(crate) struct RawMatchBook {
    #[serde(flatten)]
    book: RawBook,
    canonical_id: Option<i64>,
    canonical: Option<RawBook>,
}

impl RawMatchBook {
    /// The book an id leads to, and whether it is another than the one
    /// mapped (a merged duplicate's canonical book). A duplicate whose
    /// canonical book didn't come is kept.
    pub(crate) fn resolve(self) -> (BookSummary, bool) {
        match (self.canonical_id, self.canonical) {
            (Some(_), Some(canonical)) if canonical.id != self.book.id => {
                (canonical.into_summary(), true)
            }
            _ => (self.book.into_summary(), false),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawIsbnEdition {
    id: i64,
    isbn_13: Option<String>,
    isbn_10: Option<String>,
    book: RawMatchBook,
}

#[derive(Debug, Deserialize)]
struct RawMapping {
    external_id: String,
    edition_id: Option<i64>,
    book: RawMatchBook,
}

/// An id hit for the book `book` resolves to; the edition only when it is
/// that book's (not after a merge: unverified that it moved).
fn hit(by: MatchedBy, book: RawMatchBook, edition: Option<i64>) -> IdHit {
    let (book, redirected) = book.resolve();
    IdHit {
        by,
        book,
        edition: edition.filter(|_| !redirected).map(EditionId::new),
    }
}

impl Client {
    /// Finds Hardcover's book for each of `items`, in their order, as
    /// `crate::matching` decides: ISBNs and outside ids looked up in batches,
    /// then one search per item still unresolved, as long as `budget`
    /// allows. A lookup the budget doesn't allow leaves every item not
    /// tried.
    ///
    /// # Errors
    ///
    /// Returns an error if a lookup fails. A search that fails for its
    /// item alone marks that item; one that would fail for every item stops
    /// the searches ([`MatchResults::stopped`]).
    pub fn match_books(&self, items: &[MatchItem], budget: &MatchBudget) -> Result<MatchResults> {
        let mut hits: Vec<Vec<IdHit>> = vec![Vec::new(); items.len()];

        let forms: Vec<Option<Vec<String>>> = items
            .iter()
            .map(|i| i.isbn.as_deref().and_then(isbn_forms))
            .collect();
        let wanted: BTreeSet<&str> = forms
            .iter()
            .flatten()
            .flatten()
            .map(String::as_str)
            .collect();
        let wanted: Vec<&str> = wanted.into_iter().collect();
        for batch in wanted.chunks(MATCH_LOOKUP_BATCH) {
            if !budget.allows() {
                return Ok(MatchResults::none_tried(items.len()));
            }
            for edition in self.editions_by_isbn(batch)? {
                let matches = |f: &Vec<String>| {
                    [&edition.isbn_13, &edition.isbn_10]
                        .into_iter()
                        .flatten()
                        .any(|isbn| f.contains(&isbn.to_ascii_uppercase()))
                };
                let found: Vec<usize> = (0..items.len())
                    .filter(|i| forms[*i].as_ref().is_some_and(matches))
                    .collect();
                let (id, book) = (edition.id, edition.book);
                if let Some((last, rest)) = found.split_last() {
                    let one = hit(MatchedBy::Isbn, book, Some(id));
                    for i in rest {
                        hits[*i].push(one.clone());
                    }
                    hits[*last].push(one);
                }
            }
        }

        for platform in Platform::ALL {
            let ids: Vec<Option<String>> = items.iter().map(|i| platform.external_id(i)).collect();
            let wanted: BTreeSet<&str> = ids.iter().flatten().map(String::as_str).collect();
            let wanted: Vec<&str> = wanted.into_iter().collect();
            for batch in wanted.chunks(MATCH_LOOKUP_BATCH) {
                if !budget.allows() {
                    return Ok(MatchResults::none_tried(items.len()));
                }
                for mapping in self.book_mappings(platform, batch)? {
                    let one = hit(platform.matched_by(), mapping.book, mapping.edition_id);
                    for (i, id) in ids.iter().enumerate() {
                        if id.as_deref() == Some(mapping.external_id.as_str()) {
                            hits[i].push(one.clone());
                        }
                    }
                }
            }
        }

        let mut searches = 0;
        Ok(decide(items, hits, |query| {
            if searches >= budget.max_searches || !budget.allows() {
                return None;
            }
            searches += 1;
            Some(match self.search_candidates(query) {
                Ok(books) => Searched::Found(books),
                Err(Error::Api(_) | Error::Decode(_)) => Searched::Failed,
                Err(e) => Searched::Stopped(e),
            })
        }))
    }

    fn editions_by_isbn(&self, isbns: &[&str]) -> Result<Vec<RawIsbnEdition>> {
        #[derive(Deserialize)]
        struct Data {
            editions: Vec<RawIsbnEdition>,
        }
        let data: Data = self.query(
            "EditionsByIsbn",
            queries::EDITIONS_BY_ISBN,
            json!({ "isbns": isbns, "limit": isbns.len() * ROWS_PER_ID }),
            LOOKUP_TIMEOUT,
        )?;
        Ok(data.editions)
    }

    fn book_mappings(&self, platform: Platform, ids: &[&str]) -> Result<Vec<RawMapping>> {
        #[derive(Deserialize)]
        struct Data {
            book_mappings: Vec<RawMapping>,
        }
        let data: Data = self.query(
            "BookMappings",
            queries::BOOK_MAPPINGS,
            json!({ "platform": platform.id(), "ids": ids, "limit": ids.len() * ROWS_PER_ID }),
            LOOKUP_TIMEOUT,
        )?;
        Ok(data.book_mappings)
    }

    /// The first [`MATCH_CANDIDATES`] books Hardcover's search finds.
    fn search_candidates(&self, query: &str) -> Result<Vec<BookSummary>> {
        let raw = self.raw_search(
            "SearchBooks",
            queries::SEARCH_BOOKS,
            query,
            1,
            MATCH_CANDIDATES,
        )?;
        Ok(search_page(&raw, 1, MATCH_CANDIDATES).books)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn raw(value: serde_json::Value) -> RawMatchBook {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_merged_duplicate_resolves_to_its_canonical_book_without_its_edition() {
        let duplicate = raw(json!({
            "id": 900, "title": "Dune (duplicate)", "cached_contributors": [],
            "canonical_id": 11,
            "canonical": { "id": 11, "title": "Dune", "users_count": 1000,
                "cached_contributors": [{ "author": { "id": 1, "name": "Frank Herbert" } }] },
        }));
        let one = hit(MatchedBy::Goodreads, duplicate, Some(5));
        assert_eq!(one.book.id.get(), 11);
        assert_eq!(one.book.title, "Dune");
        assert_eq!(one.book.authors, ["Frank Herbert"]);
        assert_eq!(one.edition, None, "the edition was the duplicate's");

        let own = raw(json!({
            "id": 11, "title": "Dune", "canonical_id": null, "canonical": null,
        }));
        let one = hit(MatchedBy::Isbn, own, Some(5));
        assert_eq!(
            (one.book.id.get(), one.edition),
            (11, Some(EditionId::new(5)))
        );

        // A duplicate whose canonical book didn't come stays itself.
        let orphan = raw(json!({ "id": 900, "title": "Dune", "canonical_id": 11 }));
        assert_eq!(hit(MatchedBy::Isbn, orphan, None).book.id.get(), 900);
    }
}
