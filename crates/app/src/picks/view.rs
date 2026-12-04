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
                    "Hardcover Desktop keeps the last 10 pages an assistant opened.".into(),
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
