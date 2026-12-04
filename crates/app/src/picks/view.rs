//! An assistant's page (`hardcover-design`, An assistant's page), over the
//! destination, opened by `show_books` (`Page::Picks`).
//!
//! - **Header:** the assistant's title, wrapping; its intro, muted, at the
//!   prose measure; then "Picked by Claude Code · 8 books". The text is the
//!   assistant's, shown as plain text (the parser collapsed it to one line
//!   each and capped its length).
//! - **Rows:** catalogue rows in the assistant's order, in the shared frame
//!   of `catalog::book_list` (the book pane beside the list in a wide
//!   window; Enter or a double click opens the book page), each with the
//!   assistant's reason under the author and the action lane: "Want to
//!   read" for a book not in the library, else its StatusChip
//!   (`CatalogBooks::set_quick_add`). A book Hardcover doesn't know is left
//!   out.
//! - The books come from the catalogue (`resource::Catalog::request_picks`),
//!   kept for the session and fetched again when stale. A page the model no
//!   longer keeps ([`super::KEPT`]) says so.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::list::ListState;
use gpui_kit::component::{IconName, v_flex};
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, Styled as _, Subscription, Window, div,
};
use hardcover_core::BookSummary;

use super::{Picks, PicksId, PicksModel};
use crate::bidi::WrappingText;
use crate::catalog::book_list::{
    CatalogBooks, CatalogRow, ListPane, PageRows, demand, focus_list_if_fallback_is_focused,
    follow_list, new_list, page_body, page_header_scrolling, page_list, page_loading, row_details,
};
use crate::design::{TypeRoles as _, colors, size};
use crate::format::{authors_text, books_count_text};
use crate::library::model::LibraryModel;
use crate::resource::{Catalog, Demand, SharedChanged};
use crate::ui::{LoadFailed, PageHeader, empty_state};

pub struct PicksView {
    current: Option<PicksId>,
    /// The session's catalogue, which holds the books; `None` once signed
    /// out.
    catalog: Option<Catalog>,
    list: Entity<ListState<CatalogBooks>>,
    /// The selected book, beside the list when the window is wide.
    pane: ListPane,
    /// The page whose books the list holds, and each page's selection.
    rows: PageRows<PicksId, Vec<BookSummary>>,
    /// The header's scroll, when it gives way in a short window.
    header_scroll: ScrollHandle,
    /// Holds focus while the books load; see [`Self::focus`].
    focus_when_ready: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl PicksView {
    pub fn new(model: &Entity<LibraryModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pane = ListPane::new(model.clone(), window, cx);
        let list = new_list(
            model.clone(),
            "Hardcover knows none of the books picked for this page.",
            &pane,
            window,
            cx,
        );
        list.update(cx, |list, _| list.delegate_mut().set_quick_add(true));
        let mut subscriptions = follow_list(&list, model, &pane, window, cx);
        subscriptions.push(crate::session::observe_grant(cx, |_, cx| cx.notify()));
        let catalog = Catalog::global(cx);
        if let Some(catalog) = &catalog {
            subscriptions.push(cx.subscribe_in(
                &catalog.picks,
                window,
                |this, _, SharedChanged(id): &SharedChanged<PicksId>, window, cx| {
                    if this.current == Some(*id) {
                        this.books_changed(window, cx);
                    }
                },
            ));
        }
        Self {
            current: None,
            catalog,
            list,
            pane,
            rows: PageRows::default(),
            header_scroll: ScrollHandle::new(),
            focus_when_ready: None,
            _subscriptions: subscriptions,
        }
    }

    /// Shows page `id`: its books from the catalogue at once, asking for
    /// them if this session hasn't, or again if stale or failed.
    pub fn show(&mut self, id: PicksId, window: &mut Window, cx: &mut Context<Self>) {
        if self.current != Some(id) {
            crate::catalog::book_list::reset_scroll(&self.header_scroll);
        }
        self.current = Some(id);
        let reasons = self.picks(cx).map(|p| reasons(&p)).unwrap_or_default();
        self.list
            .update(cx, |list, _| list.delegate_mut().set_reasons(reasons));
        self.request(Demand::Shown, cx);
        self.fill_list(window, cx);
        cx.notify();
    }

    /// The title of page `id`, for a Back label.
    pub fn title(id: PicksId, cx: &App) -> Option<String> {
        let model = PicksModel::global(cx)?;
        model.read(cx).get(id).map(|p| p.title.to_string())
    }

    /// Focuses the book list, which renders only once the books are in.
    /// Until then `fallback` holds focus, so Escape and Back keep working,
    /// and the list takes over when the books arrive if `fallback` still
    /// has it.
    pub fn focus(&mut self, fallback: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        if self.books(cx).is_some() {
            self.focus_when_ready = None;
            crate::ui::enter_list(&self.list, window, cx);
        } else {
            self.focus_when_ready = Some(fallback.clone());
            window.focus(fallback, cx);
        }
    }

    /// Asks for the books again if stale (`resource`; a failed fetch only
    /// when `shown_again`), and for the book in the pane beside the list.
    pub fn revalidate(&mut self, shown_again: bool, cx: &mut Context<Self>) {
        self.request(demand(shown_again), cx);
        self.pane.revalidate(shown_again, cx);
    }

    fn picks(&self, cx: &App) -> Option<Arc<Picks>> {
        let model = PicksModel::global(cx)?;
        model.read(cx).get(self.current?).cloned()
    }

    /// The shown page's books, once fetched.
    fn books(&self, cx: &App) -> Option<Arc<Vec<BookSummary>>> {
        let id = self.current?;
        self.catalog
            .as_ref()?
            .picks
            .read(cx)
            .resource()
            .value(&id)
            .cloned()
    }

    fn request(&mut self, demand: Demand, cx: &mut Context<Self>) {
        let (Some(picks), Some(catalog)) = (self.picks(cx), &self.catalog) else {
            return;
        };
        catalog.request_picks(picks.id, picks.ids(), demand, cx);
    }

    fn books_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_list(window, cx);
        if self.books(cx).is_some() {
            focus_list_if_fallback_is_focused(&self.list, self.focus_when_ready.take(), window, cx);
        }
        cx.notify();
    }

    fn fill_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.current else {
            return;
        };
        let books = self.books(cx);
        self.rows.show(
            id,
            books.as_ref(),
            |books| Self::rows(books),
            false,
            &self.list,
            window,
            cx,
        );
    }

    fn rows(books: &[BookSummary]) -> Vec<CatalogRow> {
        books
            .iter()
            .map(|book| CatalogRow {
                details: row_details(&[authors_text(&book.authors)], book),
                book: book.clone(),
            })
            .collect()
    }

    fn render_header(&self, picks: &Picks, cx: &App) -> impl IntoElement {
        let shown = self.books(cx).map_or(picks.books.len(), |b| b.len());
        let count = books_count_text(u32::try_from(shown).unwrap_or(u32::MAX));
        let mut header = PageHeader::new(picks.title.clone()).wraps();
        if let Some(intro) = &picks.intro {
            // The assistant may write in Persian: wrapped through the
            // bidirectional layout.
            header = header.under(
                div()
                    .max_w(size::PROSE)
                    .body()
                    .text_color(colors(cx).fg_muted)
                    .child(WrappingText::new(intro.clone())),
            );
        }
        header.facts(format!("Picked by {} · {count}", picks.assistant))
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let error = self.current.zip(self.catalog.as_ref()).and_then(|(id, c)| {
            let store = c.picks.read(cx).resource();
            store.error(&id).filter(|_| !store.is_loading(&id)).cloned()
        });
        match (self.books(cx), error) {
            (Some(_), _) => page_list(&self.list).into_any_element(),
            (None, Some(message)) => LoadFailed::new("retry-picks", message)
                .region("Couldn't load these books")
                .on_retry(cx.listener(|this, _, _, cx| this.request(Demand::Now, cx)))
                .into_any_element(),
            (None, None) => page_loading().into_any_element(),
        }
    }

    fn render_column(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(picks) = self.picks(cx) else {
            // Forgotten: more pages were opened since.
            return div()
                .size_full()
                .child(empty_state(
                    IconName::BookOpen,
                    "This page is gone".into(),
                    format!(
                        "Hardcover Desktop keeps the last {} pages an assistant opened.",
                        super::KEPT
                    )
                    .into(),
                ))
                .into_any_element();
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(page_header_scrolling(
                "picks-header",
                &self.header_scroll,
                self.render_header(&picks, cx),
            ))
            .child(page_body().child(self.render_body(cx)))
            .into_any_element()
    }
}

impl Render for PicksView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let column = v_flex()
            .id("picks-page")
            .size_full()
            .min_w_0()
            .child(self.render_column(cx));
        self.pane
            .layout(&self.list, CatalogBooks::book_at, column, window, cx)
    }
}

/// The reasons of a page, by book.
fn reasons(picks: &Picks) -> HashMap<hardcover_core::BookId, gpui_kit::SharedString> {
    picks
        .books
        .iter()
        .filter_map(|(book, reason)| Some((*book, reason.clone()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::component::IndexPath;
    use gpui_kit::component::list::ListDelegate as _;
    use gpui_kit::{
        AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
        VisualTestContext,
    };
    use hardcover_core::mcp::catalogue::Pick;
    use hardcover_core::store::LibraryCache;
    use hardcover_core::{BookId, ReadingStatus};

    use super::*;
    use crate::catalog::navigation::{NavigationEvent, Navigator, Page};
    use crate::session::SessionScope;
    use crate::ui::test_support::{press, redraw};

    /// Project Hail Mary, being read in the demo.
    const HAIL_MARY: BookId = BookId::new(427_578);
    /// Children of Dune, in the demo's catalogue but not its library.
    const CHILDREN_OF_DUNE: BookId = BookId::new(427_314);
    /// No book of the demo's.
    const UNKNOWN: BookId = BookId::new(990_000_001);

    struct Fixture<'a> {
        view: Entity<PicksView>,
        library: Entity<LibraryModel>,
        opened: Rc<RefCell<Vec<Page>>>,
        cx: &'a mut VisualTestContext,
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        redraw(cx);
    }

    /// The page of three picks (one unknown), shown.
    fn fixture(cx: &mut TestAppContext) -> Fixture<'_> {
        fixture_with("", cx)
    }

    /// [`fixture`], the demo with `faults` (`HARDCOVER_DEMO_FAULTS`).
    fn fixture_with<'a>(faults: &str, cx: &'a mut TestAppContext) -> Fixture<'a> {
        let faults = hardcover_core::demo::Faults::parse(faults).unwrap();
        let cache = LibraryCache::open_in_memory().ok().map(Arc::new);
        let session = SessionScope::for_tests(hardcover_core::demo::client_with(&faults), cache);
        let opened: Rc<RefCell<Vec<Page>>> = Rc::default();
        let granted = faults.granted_scopes();
        let picks = cx.update(|cx| {
            gpui_kit::init(cx);
            session.set_scopes(granted, cx);
            session.install(cx);
            Catalog::init(&session, cx);
            let navigator = Navigator::init(cx);
            let opened = opened.clone();
            cx.subscribe(&navigator, move |_, event: &NavigationEvent, _| {
                if let NavigationEvent::Open(page) = event {
                    opened.borrow_mut().push(page.clone());
                }
            })
            .detach();
            PicksModel::init(cx)
        });
        let library = cx.new(|_| LibraryModel::new(session));
        library.update(cx, LibraryModel::start);
        cx.run_until_parked();
        let id = picks.update(cx, |m, cx| {
            m.add(
                "Where to go after Dune".into(),
                Some("Three that share its scale.".into()),
                "Claude Code".into(),
                vec![
                    Pick {
                        book: HAIL_MARY,
                        reason: Some("A lone scientist and a friendship.".into()),
                    },
                    Pick {
                        book: UNKNOWN,
                        reason: Some("Not a real book.".into()),
                    },
                    Pick {
                        book: CHILDREN_OF_DUNE,
                        reason: None,
                    },
                ],
                cx,
            )
        });
        // Kept alive by the test: the global is weak.
        std::mem::forget(picks);
        let model = library.clone();
        let (view, cx) = cx.add_window_view(|window, cx| PicksView::new(&model, window, cx));
        cx.update(|window, cx| view.update(cx, |v, cx| v.show(id, window, cx)));
        settle(cx);
        Fixture {
            view,
            library,
            opened,
            cx,
        }
    }

    fn rows(f: &mut Fixture<'_>) -> Vec<BookId> {
        f.view.read_with(f.cx, |view, cx| {
            let list = view.list.read(cx).delegate();
            (0..list.items_count(0, cx))
                .filter_map(|ix| list.book_at(ix).map(|b| b.id))
                .collect()
        })
    }

    #[gpui_kit::test]
    fn the_rows_are_the_known_picks_in_order_with_their_reasons(cx: &mut TestAppContext) {
        let mut f = fixture(cx);
        assert_eq!(
            rows(&mut f),
            [HAIL_MARY, CHILDREN_OF_DUNE],
            "unknown left out"
        );
        let (reasons, title) = f.view.read_with(f.cx, |view, cx| {
            (
                view.list.read(cx).delegate().reasons_for_tests().clone(),
                PicksView::title(view.current.unwrap(), cx),
            )
        });
        assert_eq!(
            reasons.get(&HAIL_MARY).map(AsRef::as_ref),
            Some("A lone scientist and a friendship.")
        );
        assert!(!reasons.contains_key(&CHILDREN_OF_DUNE));
        assert_eq!(title.as_deref(), Some("Where to go after Dune"));
        // Status chips and Want to read read the library.
        let (reading, absent) = f.library.read_with(f.cx, |m, _| {
            (
                m.entry_for_book(HAIL_MARY).map(|e| e.status),
                m.entry_for_book(CHILDREN_OF_DUNE).is_none(),
            )
        });
        assert_eq!(reading, Some(ReadingStatus::CurrentlyReading));
        assert!(absent);
        assert!(
            f.cx.debug_bounds("want-to-read-427314").is_some(),
            "Want to read for the book not in the library"
        );
        assert!(
            f.cx.debug_bounds("want-to-read-427578").is_none(),
            "the StatusChip for the one on a shelf"
        );
    }

    fn click_want_to_read(f: &mut Fixture<'_>) {
        let bounds = f.cx.debug_bounds("want-to-read-427314").expect("drawn");
        let position = bounds.center();
        let modifiers = Modifiers::default();
        f.cx.simulate_event(MouseDownEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        f.cx.simulate_event(MouseUpEvent {
            position,
            modifiers,
            button: MouseButton::Left,
            click_count: 1,
        });
        settle(f.cx);
    }

    #[gpui_kit::test]
    fn want_to_read_adds_the_book_and_opens_nothing(cx: &mut TestAppContext) {
        let mut f = fixture(cx);
        click_want_to_read(&mut f);
        let status = f.library.read_with(f.cx, |m, _| {
            m.entry_for_book(CHILDREN_OF_DUNE).map(|e| e.status)
        });
        assert_eq!(status, Some(ReadingStatus::WantToRead));
        assert!(f.opened.borrow().is_empty(), "the row didn't open its book");
        let selected = f
            .view
            .read_with(f.cx, |view, cx| view.list.read(cx).selected_index());
        assert_eq!(
            selected, None,
            "nor was it selected: the click was the button's"
        );
        assert!(
            f.cx.debug_bounds("want-to-read-427314").is_none(),
            "the StatusChip in its place"
        );
    }

    #[gpui_kit::test]
    fn without_write_access_want_to_read_does_nothing(cx: &mut TestAppContext) {
        let mut f = fixture_with("scope=write:library", cx);
        click_want_to_read(&mut f);
        let added = f
            .library
            .read_with(f.cx, |m, _| m.entry_for_book(CHILDREN_OF_DUNE).is_some());
        assert!(!added);
        assert!(f.opened.borrow().is_empty(), "the row didn't open its book");
        let selected = f
            .view
            .read_with(f.cx, |view, cx| view.list.read(cx).selected_index());
        assert_eq!(selected, None, "nor was it selected");
    }

    #[gpui_kit::test]
    fn the_keyboard_moves_through_the_rows_and_opens_a_book(cx: &mut TestAppContext) {
        let f = fixture(cx);
        let fallback = f.cx.update(|_, cx| cx.focus_handle());
        f.cx.update(|window, cx| {
            f.view.update(cx, |v, cx| v.focus(&fallback, window, cx));
        });
        redraw(f.cx);
        let selected = |f: &mut Fixture<'_>| {
            f.view
                .read_with(f.cx, |view, cx| view.list.read(cx).selected_index())
        };
        let mut f = f;
        assert_eq!(
            selected(&mut f),
            Some(IndexPath::new(0)),
            "lands on the first"
        );
        press(f.cx, "down");
        redraw(f.cx);
        assert_eq!(selected(&mut f), Some(IndexPath::new(1)));
        press(f.cx, "enter");
        settle(f.cx);
        let opened = f.opened.borrow().clone();
        assert!(
            matches!(opened.as_slice(), [Page::Book(book)] if book.id == CHILDREN_OF_DUNE),
            "{opened:?}"
        );
    }
}
