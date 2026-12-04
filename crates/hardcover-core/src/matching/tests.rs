use std::cell::Cell;

use super::*;
use crate::BookId;

fn book(id: i64, title: &str, author: &str, readers: u32) -> BookSummary {
    let mut b = BookSummary::new(BookId::new(id), title);
    b.authors = vec![author.to_owned()];
    b.users_count = Some(readers);
    b
}

fn item(title: &str, author: &str) -> MatchItem {
    MatchItem {
        title: Some(title.to_owned()),
        author: (!author.is_empty()).then(|| author.to_owned()),
        ..MatchItem::default()
    }
}

fn found(m: &ItemMatch) -> &BookMatch {
    match m {
        ItemMatch::Found(m) => m,
        other => panic!("not found: {other:?}"),
    }
}

/// `decide` with no id hits and every search answering `results`.
fn searched(items: &[MatchItem], results: &[BookSummary]) -> MatchResults {
    decide(items, vec![Vec::new(); items.len()], |_| {
        Some(Searched::Found(results.to_vec()))
    })
}

// ----- ids -----

#[test]
fn an_isbn_10_is_also_looked_up_as_its_isbn_13_and_back() {
    // Dune's mass-market paperback.
    assert_eq!(
        isbn_forms("0-441-01359-7"),
        Some(vec!["0441013597".into(), "9780441013593".into()])
    );
    assert_eq!(
        isbn_forms("978-0-441-01359-3"),
        Some(vec!["9780441013593".into(), "0441013597".into()])
    );
    // An X check digit, either case.
    assert_eq!(
        isbn_forms("080442957x"),
        Some(vec!["080442957X".into(), "9780804429573".into()])
    );
    assert_eq!(isbn_forms("9780804429573").unwrap()[1], "080442957X");
    // Goodreads' spreadsheet quoting, and an ISBN-10 that lost its leading
    // zero to a spreadsheet.
    assert_eq!(isbn_forms("=\"0441013597\"").unwrap()[0], "0441013597");
    assert_eq!(isbn_forms("441013597").unwrap()[0], "0441013597");
    // An ISBN-10's check digit isn't checked: its ISBN-13 is built from the
    // first nine digits, so a mistyped last digit still finds the book.
    assert_eq!(isbn_forms("0441013590").unwrap()[1], "9780441013593");
    // A 979 ISBN has no ISBN-10.
    assert_eq!(
        isbn_forms("979-10-90636-07-1"),
        Some(vec!["9791090636071".into()])
    );
    for bad in ["", "=\"\"", "12345", "97804410135", "X441013597", "abc"] {
        assert_eq!(isbn_forms(bad), None, "{bad}");
    }
}

#[test]
fn outside_ids_are_read_as_hardcover_stores_them() {
    for raw in [
        "44767458",
        " 44767458 ",
        "44767458-dune",
        "44767458.Dune",
        "https://www.goodreads.com/book/show/44767458-dune",
    ] {
        assert_eq!(goodreads_id(raw).as_deref(), Some("44767458"), "{raw}");
    }
    assert_eq!(goodreads_id("dune"), None);
    for raw in [
        "OL7502823M",
        "ol7502823m",
        "/books/OL7502823M",
        "https://openlibrary.org/books/OL7502823M/Dune",
    ] {
        assert_eq!(
            openlibrary_id(raw).as_deref(),
            Some("/books/OL7502823M"),
            "{raw}"
        );
    }
    assert_eq!(
        openlibrary_id("OL45883W").as_deref(),
        Some("/works/OL45883W")
    );
    assert_eq!(openlibrary_id("OL45883A"), None);
    assert_eq!(openlibrary_id("Dune"), None);
    assert_eq!(
        storygraph_id("https://app.thestorygraph.com/books/abc-123?ref=x").as_deref(),
        Some("abc-123")
    );
    assert_eq!(storygraph_id(" abc-123 ").as_deref(), Some("abc-123"));
    assert_eq!(storygraph_id(" "), None);
}

// ----- titles and authors -----

#[test]
fn goodreads_series_notes_are_not_part_of_the_title() {
    assert_eq!(
        without_series_note("Leviathan Wakes (The Expanse, #1)"),
        "Leviathan Wakes"
    );
    assert_eq!(
        without_series_note("Edgedancer (The Stormlight Archive, #2.5)"),
        "Edgedancer"
    );
    // A parenthesis that isn't a series note stays.
    assert_eq!(
        without_series_note("The Hobbit (Illustrated)"),
        "The Hobbit (Illustrated)"
    );
    let leviathan = book(1, "Leviathan Wakes", "James S. A. Corey", 10);
    assert_eq!(
        title_fit("Leviathan Wakes (The Expanse, #1)", &leviathan),
        TitleFit::Same
    );
    assert_eq!(
        search_query(&item(
            "Leviathan Wakes (The Expanse, #1)",
            "Corey, James S.A."
        ))
        .as_deref(),
        Some("Leviathan Wakes James S A Corey")
    );
}

#[test]
fn a_subtitle_on_either_side_is_still_the_same_title() {
    let mut mistborn = book(1, "Mistborn", "Brandon Sanderson", 10);
    mistborn.subtitle = Some("The Final Empire".into());
    assert_eq!(
        title_fit("Mistborn: The Final Empire", &mistborn),
        TitleFit::Same
    );
    assert_eq!(title_fit("Mistborn", &mistborn), TitleFit::Same);
    let deluxe = book(2, "Dune: Deluxe Edition", "Frank Herbert", 10);
    assert_eq!(title_fit("Dune", &deluxe), TitleFit::Same);
    // Case, accents, punctuation and a leading article don't count.
    assert_eq!(
        title_fit("LES MISÉRABLES", &book(3, "Les Miserables", "Hugo", 1)),
        TitleFit::Same
    );
    assert_eq!(
        title_fit("Miserables", &book(3, "Misérables!", "Hugo", 1)),
        TitleFit::Same
    );
    assert_eq!(
        title_fit("Hobbit", &book(4, "The Hobbit", "Tolkien", 1)),
        TitleFit::Same
    );
    // Arabic letter forms against Persian ones.
    assert_eq!(
        title_fit("کلیدر", &book(5, "كليدر", "دولت‌آبادی", 1)),
        TitleFit::Same
    );
}

#[test]
fn another_book_of_the_same_series_is_not_the_same_title() {
    let secret = book(1, "Mistborn: Secret History", "Brandon Sanderson", 1);
    assert_eq!(
        title_fit("Mistborn: The Final Empire", &secret),
        TitleFit::Close
    );
    let messiah = book(2, "Dune Messiah", "Frank Herbert", 1);
    assert_eq!(title_fit("Dune", &messiah), TitleFit::Different);
    assert_eq!(
        title_fit("Children of Dune", &book(3, "Dune", "Frank Herbert", 1)),
        TitleFit::Different
    );
    // A translation's wording is close.
    let sorcerer = book(
        4,
        "Harry Potter and the Sorcerer's Stone",
        "J.K. Rowling",
        1,
    );
    assert_eq!(
        title_fit("Harry Potter and the Philosopher's Stone", &sorcerer),
        TitleFit::Close
    );
}

#[test]
fn authors_match_by_surname_however_written() {
    let herbert = ["Frank Herbert".to_owned()];
    for given in [
        "Frank Herbert",
        "Herbert, Frank",
        "Herbert",
        "F. HERBERT",
        "Frank Herbert Jr.",
    ] {
        assert_eq!(
            author_fit(&surnames(given), &herbert),
            AuthorFit::Match,
            "{given}"
        );
    }
    assert_eq!(
        author_fit(
            &surnames("Brian Herbert & Kevin J. Anderson"),
            &["Kevin J. Anderson".into()]
        ),
        AuthorFit::Match
    );
    assert_eq!(
        author_fit(&surnames("J.R.R. Tolkien"), &["J. R. R. Tolkien".into()]),
        AuthorFit::Match
    );
    assert_eq!(
        author_fit(&surnames("Andy Weir"), &herbert),
        AuthorFit::Mismatch
    );
    assert_eq!(author_fit(&[], &herbert), AuthorFit::Unknown);
    assert_eq!(author_fit(&surnames("Weir"), &[]), AuthorFit::Unknown);
}

// ----- searches -----

#[test]
fn the_same_title_by_the_same_author_is_a_high_match() {
    let results = [
        book(10, "Dune Messiah", "Frank Herbert", 500),
        book(11, "Dune", "Frank Herbert", 1000),
    ];
    let out = searched(&[item("Dune (Dune, #1)", "Herbert, Frank")], &results);
    let m = found(&out.items[0]);
    assert_eq!(m.book.id, BookId::new(11));
    assert_eq!(m.confidence, Confidence::High);
    assert_eq!(m.matched_by, MatchedBy::Search);
    assert!(m.alternatives.is_empty());
    assert_eq!(m.edition, None);
}

#[test]
fn two_books_that_fit_as_well_make_a_medium_match_with_alternatives() {
    // Two "Dune"s by Herbert: no clear lead in readers.
    let results = [
        book(11, "Dune", "Frank Herbert", 1000),
        book(12, "Dune", "Frank Herbert", 400),
        book(13, "Dune Messiah", "Frank Herbert", 500),
    ];
    let out = searched(&[item("Dune", "Frank Herbert")], &results);
    let m = found(&out.items[0]);
    assert_eq!(m.book.id, BookId::new(11));
    assert_eq!(m.confidence, Confidence::Medium);
    let alternatives: Vec<i64> = m.alternatives.iter().map(|b| b.id.get()).collect();
    assert_eq!(alternatives, [12, 13]);

    // Five times the readers is a clear lead.
    let results = [
        book(11, "Dune", "Frank Herbert", 1000),
        book(12, "Dune", "Frank Herbert", 200),
    ];
    let out = searched(&[item("Dune", "Frank Herbert")], &results);
    assert_eq!(found(&out.items[0]).confidence, Confidence::High);
}

#[test]
fn without_an_author_a_title_is_a_medium_match() {
    let results = [book(11, "Dune", "Frank Herbert", 1000)];
    let out = searched(&[item("Dune", "")], &results);
    assert_eq!(found(&out.items[0]).confidence, Confidence::Medium);
}

#[test]
fn a_title_by_another_author_is_low() {
    let results = [
        book(20, "Dune", "Someone Else", 3),
        book(21, "Dunes", "Someone Else", 3),
    ];
    let out = searched(&[item("Dune", "Frank Herbert")], &results);
    let m = found(&out.items[0]);
    assert_eq!(m.book.id, BookId::new(20));
    assert_eq!(m.confidence, Confidence::Low);
}

#[test]
fn nothing_likely_is_none_with_the_nearest_results() {
    let results = [
        book(30, "Dune Messiah", "Someone Else", 3),
        book(31, "Unrelated", "Someone Else", 3),
    ];
    let out = searched(&[item("Dune", "Frank Herbert")], &results);
    match &out.items[0] {
        ItemMatch::NotFound {
            alternatives,
            search_failed,
        } => {
            assert!(!search_failed);
            let ids: Vec<i64> = alternatives.iter().map(|b| b.id.get()).collect();
            assert_eq!(ids, [30]);
        }
        other => panic!("{other:?}"),
    }
    // No results, no alternatives; no title, no search.
    let out = searched(&[item("Dune", "Frank Herbert")], &[]);
    assert!(
        matches!(&out.items[0], ItemMatch::NotFound { alternatives, .. } if alternatives.is_empty())
    );
    let calls = Cell::new(0);
    let only_author = MatchItem {
        author: Some("Frank Herbert".into()),
        ..MatchItem::default()
    };
    let out = decide(&[only_author], vec![Vec::new()], |_| {
        calls.set(calls.get() + 1);
        None
    });
    assert_eq!(calls.get(), 0);
    assert!(matches!(out.items[0], ItemMatch::NotFound { .. }));
}

// ----- ids against titles -----

fn id_hit(by: MatchedBy, b: BookSummary, edition: Option<i64>) -> IdHit {
    IdHit {
        by,
        book: b,
        edition: edition.map(EditionId::new),
    }
}

#[test]
fn an_isbn_is_exact_and_needs_no_search() {
    let dune = book(11, "Dune", "Frank Herbert", 1000);
    let out = decide(
        &[
            item("Dune (Dune, #1)", "Herbert, Frank"),
            MatchItem::default(),
        ],
        vec![
            vec![id_hit(MatchedBy::Isbn, dune.clone(), Some(7))],
            vec![id_hit(MatchedBy::Goodreads, dune, None)],
        ],
        |_| panic!("no search"),
    );
    let m = found(&out.items[0]);
    assert_eq!(
        (m.confidence, m.matched_by, m.edition),
        (Confidence::Exact, MatchedBy::Isbn, Some(EditionId::new(7)))
    );
    // With no title to disagree, an id is exact too.
    assert_eq!(found(&out.items[1]).confidence, Confidence::Exact);
}

#[test]
fn an_id_whose_book_has_another_title_is_checked_by_a_search() {
    let wrong = book(40, "A Cookbook", "Chef", 10);
    let dune = book(11, "Dune", "Frank Herbert", 1000);
    // The search finds the title elsewhere: that book, medium, the id's as
    // an alternative.
    let out = decide(
        &[item("Dune", "Frank Herbert")],
        vec![vec![id_hit(MatchedBy::Isbn, wrong.clone(), Some(7))]],
        |_| Some(Searched::Found(vec![dune.clone()])),
    );
    let m = found(&out.items[0]);
    assert_eq!(
        (m.book.id, m.confidence, m.matched_by),
        (BookId::new(11), Confidence::Medium, MatchedBy::Search)
    );
    assert_eq!(m.alternatives[0].id, BookId::new(40));
    // The search finds nothing better: the id's book, medium.
    let out = decide(
        &[item("Dune", "Frank Herbert")],
        vec![vec![id_hit(MatchedBy::Isbn, wrong.clone(), Some(7))]],
        |_| Some(Searched::Found(Vec::new())),
    );
    let m = found(&out.items[0]);
    assert_eq!(
        (m.book.id, m.confidence, m.matched_by, m.edition),
        (
            BookId::new(40),
            Confidence::Medium,
            MatchedBy::Isbn,
            Some(EditionId::new(7))
        )
    );
    // A translation's title: the search for it, by the same author, finds
    // the id's book (a translation is an edition of the same book), exact.
    let out = decide(
        &[item("Duna", "Frank Herbert")],
        vec![vec![id_hit(
            MatchedBy::Goodreads,
            book(11, "Dune", "Frank Herbert", 1000),
            None,
        )]],
        |_| {
            Some(Searched::Found(vec![book(
                11,
                "Dune",
                "Frank Herbert",
                1000,
            )]))
        },
    );
    assert_eq!(found(&out.items[0]).confidence, Confidence::Exact);
}

#[test]
fn ids_that_disagree_are_settled_by_the_title() {
    let dune = book(11, "Dune", "Frank Herbert", 1000);
    let other = book(12, "Dune Messiah", "Frank Herbert", 500);
    let hits = vec![
        id_hit(MatchedBy::Isbn, other, Some(1)),
        id_hit(MatchedBy::Goodreads, dune, Some(2)),
    ];
    let out = decide(
        &[
            item("Dune", "Frank Herbert"),
            MatchItem::default(),
            item("Circe", "Madeline Miller"),
        ],
        vec![hits.clone(), hits.clone(), hits],
        |_| panic!("no search"),
    );
    let m = found(&out.items[0]);
    assert_eq!(
        (m.book.id, m.confidence, m.matched_by, m.edition),
        (
            BookId::new(11),
            Confidence::High,
            MatchedBy::Goodreads,
            Some(EditionId::new(2))
        )
    );
    assert_eq!(m.alternatives[0].id, BookId::new(12));
    // With no title, the most trusted id, medium.
    let m = found(&out.items[1]);
    assert_eq!(
        (m.book.id, m.confidence),
        (BookId::new(12), Confidence::Medium)
    );
    // A title that fits neither: low, to show the reader.
    let m = found(&out.items[2]);
    assert_eq!(
        (m.book.id, m.confidence, m.alternatives.len()),
        (BookId::new(12), Confidence::Low, 1)
    );
}

// ----- budget -----

#[test]
fn searches_past_the_budget_are_not_tried() {
    let dune = book(11, "Dune", "Frank Herbert", 1000);
    let items = [
        item("Dune", "Frank Herbert"),
        item("Dune", "Frank Herbert"),
        // Resolved by its id, past the budget.
        item("Dune", "Frank Herbert"),
        item("Dune", "Frank Herbert"),
    ];
    let mut hits = vec![Vec::new(); 4];
    hits[2].push(id_hit(MatchedBy::Isbn, dune.clone(), None));
    let left = Cell::new(1);
    let out = decide(&items, hits, |_| {
        if left.get() == 0 {
            return None;
        }
        left.set(left.get() - 1);
        Some(Searched::Found(vec![dune.clone()]))
    });
    let kinds: Vec<Option<Confidence>> = out.items.iter().map(ItemMatch::confidence).collect();
    assert_eq!(
        kinds,
        [Some(Confidence::High), None, Some(Confidence::Exact), None]
    );
    assert!(out.stopped.is_none());
}

#[test]
fn a_failure_that_would_repeat_stops_the_searches() {
    let items = [
        item("Dune", "Frank Herbert"),
        item("Circe", "Madeline Miller"),
        item("Emma", "Jane Austen"),
    ];
    let calls = Cell::new(0);
    let out = decide(&items, vec![Vec::new(); 3], |_| {
        calls.set(calls.get() + 1);
        Some(if calls.get() == 1 {
            Searched::Failed
        } else {
            Searched::Stopped(Error::Network("offline".into()))
        })
    });
    assert_eq!(calls.get(), 2);
    assert!(matches!(
        out.items[0],
        ItemMatch::NotFound {
            search_failed: true,
            ..
        }
    ));
    assert_eq!(out.items[1], ItemMatch::NotTried);
    assert_eq!(out.items[2], ItemMatch::NotTried);
    assert!(matches!(out.stopped, Some(Error::Network(_))));
}

#[test]
fn a_budget_ends_at_its_time_or_when_cancelled() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let budget = MatchBudget {
        stop_by: Instant::now() + std::time::Duration::from_secs(60),
        max_searches: 1,
        cancelled: cancelled.clone(),
    };
    assert!(budget.allows());
    cancelled.store(true, Ordering::Relaxed);
    assert!(!budget.allows());
    let past = MatchBudget {
        stop_by: Instant::now(),
        max_searches: 1,
        cancelled: Arc::default(),
    };
    assert!(!past.allows());
}

#[test]
fn a_title_without_words_leaves_an_id_exact() {
    let dune = book(11, "Dune", "Frank Herbert", 1000);
    let out = decide(
        &[item("?", "")],
        vec![vec![id_hit(MatchedBy::Isbn, dune, Some(7))]],
        |_| panic!("no search"),
    );
    assert_eq!(found(&out.items[0]).confidence, Confidence::Exact);
}
