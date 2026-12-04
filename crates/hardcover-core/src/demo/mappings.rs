//! `match_books`' lookups: editions by ISBN and Hardcover's mappings of
//! other platforms' ids, over the catalogue.
//!
//! The ISBNs are the catalogue editions' own (`isbn_13`, from Hardcover),
//! with the ISBN-10 a 978 one has, and [`ISBNS`]: Dune's and The Way of
//! Kings' (the catalogue lists no editions for either). The mappings: the
//! four Goodreads ids Hardcover maps to Dune (two), Project Hail Mary and The
//! Way of Kings, each with its book and edition as read live (2026-12-04);
//! the rest are made up but shaped as Hardcover stores them (Goodreads
//! digits, an Open Library `/books/OL…M` path; StoryGraph's form is
//! unverified). Three rows have no edition, as the schema allows. No book is a
//! merged duplicate: `canonical_id` is null.
//!
//! The editions of Dune and The Way of Kings named here are Hardcover's, not
//! among the demo's editions of those books (one stand-in each), so the
//! demo's edition tools don't know them.

use serde_json::{Value, json};

use super::{Book, Catalogue, book_summary};
use crate::matching::isbn10;

/// `(edition_id, isbn_13, isbn_10, book_id)`: editions by ISBN of books the
/// catalogue lists none for, as Hardcover has them (read live, 2026-12-04).
const ISBNS: &[(i64, &str, Option<&str>, i64)] = &[
    (32_171_448, "9780441172719", None, 312_460),
    (3_134_360, "9780765326355", Some("0765326353"), 386_446),
];

/// `(id, platform_id, external_id, book_id, edition_id)`.
const MAPPINGS: &[(i64, i64, &str, i64, Option<i64>)] = &[
    (1, 1, "44767458", 312_460, Some(30_426_294)),
    (2, 1, "1833102", 312_460, Some(18_915_121)),
    (3, 1, "54493401", 427_578, Some(3_274_049)),
    (4, 1, "7235533", 386_446, Some(3_134_360)),
    (5, 1, "90000001", 428_023, Some(12_605_395)),
    (6, 1, "90000002", 98_065, Some(30_399_824)),
    (7, 27, "a1b2c3d4-0000-4000-8000-000000292354", 292_354, None),
    (8, 3, "/books/OL9000001M", 2_459_845, None),
    (9, 3, "/books/OL9000002M", 379_760, None),
];

/// `book { ...BookSummaryFields canonical_id canonical }`.
fn match_book(book: &Book) -> Value {
    let mut summary = book_summary(book);
    summary["canonical_id"] = Value::Null;
    summary["canonical"] = Value::Null;
    summary
}

fn strings(vars: &Value, name: &str) -> Vec<String> {
    vars[name].as_array().map_or_default(|v| {
        v.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn limit(vars: &Value) -> usize {
    usize::try_from(vars["limit"].as_u64().unwrap_or(0)).unwrap_or(usize::MAX)
}

/// `EditionsByIsbn`: editions whose ISBN-13 or ISBN-10 is in `$isbns`, by id.
pub(super) fn editions_by_isbn(catalogue: &Catalogue, vars: &Value) -> Value {
    let wanted = strings(vars, "isbns");
    let mut rows: Vec<(i64, Value)> = catalogue
        .books
        .iter()
        .flat_map(|b| b.editions.iter().map(move |e| (b, e)))
        .filter_map(|(book, edition)| {
            let isbn_13 = edition.isbn_13.clone()?;
            let isbn_10 = isbn10(&isbn_13);
            let found =
                wanted.contains(&isbn_13) || isbn_10.as_ref().is_some_and(|i| wanted.contains(i));
            found.then(|| {
                let row = json!({
                    "id": edition.id,
                    "isbn_13": isbn_13,
                    "isbn_10": isbn_10,
                    "book": match_book(book),
                });
                (edition.id, row)
            })
        })
        .collect();
    rows.extend(ISBNS.iter().filter_map(|(id, isbn_13, isbn_10, book)| {
        let found = wanted
            .iter()
            .any(|w| w == isbn_13 || Some(w.as_str()) == *isbn_10);
        let book = catalogue.book(*book).filter(|_| found)?;
        let row = json!({
            "id": id,
            "isbn_13": isbn_13,
            "isbn_10": isbn_10,
            "book": match_book(book),
        });
        Some((*id, row))
    }));
    rows.sort_by_key(|(id, _)| *id);
    let rows: Vec<Value> = rows.into_iter().take(limit(vars)).map(|(_, r)| r).collect();
    json!({ "editions": rows })
}

/// `BookMappings`: the platform's rows for `$ids`, by id.
pub(super) fn book_mappings(catalogue: &Catalogue, vars: &Value) -> Value {
    let platform = vars["platform"].as_i64().unwrap_or_default();
    let wanted = strings(vars, "ids");
    let rows: Vec<Value> = MAPPINGS
        .iter()
        .filter(|(_, p, id, _, _)| *p == platform && wanted.iter().any(|w| w == id))
        .filter_map(|(_, _, id, book, edition)| {
            let book = catalogue.book(*book)?;
            Some(json!({ "external_id": id, "edition_id": edition, "book": match_book(book) }))
        })
        .take(limit(vars))
        .collect();
    json!({ "book_mappings": rows })
}
