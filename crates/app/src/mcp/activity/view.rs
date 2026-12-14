//! The assistants' activity (`Page::AssistantActivity`, over the
//! destination; `hardcover-design`, Assistant activity): every call an AI
//! assistant made, newest first, grouped by day here.
//!
//! - **Header:** the title, a muted line saying what the page holds, and
//!   the assistant filter (a select: "All assistants", then each seen).
//! - **Rows:** a virtual list, a section per day ("Today", "Yesterday",
//!   "Dec 3"), a row per call: the summary (a book's title in it in
//!   `body-strong`), and a caption with the assistant, the
//!   time, what became of the call when it didn't simply work, and
//!   "Private text" with a lock when it read the reader's notes or reviews.
//!   A change still exactly as the assistant left it has a small "Undo".
//! - **Keys:** the list is one Tab stop; Up and Down move, Enter opens the
//!   row's book, Ctrl+Z takes the row's change back. A click selects the
//!   row (so Ctrl+Z can follow); a double click opens its book. Every section header is
//!   one height and every row another: the kit's list measures one of each.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::list::{List, ListDelegate, ListEvent, ListItem, ListState};
use gpui_kit::component::select::{Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::{Icon, IndexPath, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, actions, div, prelude::FluentBuilder as _,
};

use super::summary::one_line;
use super::{ActivityModel, Entry, EntryId, Outcome};
use crate::catalog::book_list::{page_body, page_header, select_on_click};
use crate::catalog::navigation::{self, Page};
use crate::dates;
use crate::design::{TypeRoles as _, colors, size};
use crate::format::short_date;
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::series::follows::FollowsModel;
use crate::ui::kit::{RaisedField as _, SmallControl as _};
use crate::ui::{
    EmptyState, ListRow as _, PageHeader, RowFocus, enter_list, on_keyboard_entry, select_first_row,
};
use hardcover_core::Date;

actions!(assistant_activity, [UndoSelected]);

/// Key context of the rows, where Ctrl+Z takes the selected row's change
/// back.
pub const KEY_CONTEXT: &str = "ActivityRows";

/// The page's key bindings.
pub fn key_bindings() -> Vec<gpui_kit::KeyBinding> {
    vec![gpui_kit::KeyBinding::new(
        "ctrl-z",
        UndoSelected,
        Some(KEY_CONTEXT),
    )]
}

/// The page's title, also Back's from a page over it.
pub const TITLE: &str = "Assistant activity";

/// One choice of the filter: every assistant (`None`), or one, by key.
#[derive(Clone)]
struct FilterOption {
    key: Option<String>,
    name: SharedString,
}

impl SelectItem for FilterOption {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Option<String> {
        &self.key
    }
}

/// "All assistants", then each assistant in the log.
fn filter_options(assistants: &[(String, String)]) -> Vec<FilterOption> {
    std::iter::once(FilterOption {
        key: None,
        name: "All assistants".into(),
    })
    .chain(assistants.iter().map(|(key, name)| FilterOption {
        key: Some(key.clone()),
        name: name.clone().into(),
    }))
    .collect()
}

/// A day's calls.
struct Day {
    label: String,
    /// Indices into [`Shown::entries`].
    rows: Vec<usize>,
}

/// What the rows draw: the calls shown, newest first, by day.
#[derive(Default)]
struct Shown {
    entries: Vec<Entry>,
    days: Vec<Day>,
}

impl Shown {
    /// Where call `id` is.
    fn index_of(&self, id: EntryId) -> Option<IndexPath> {
        let index = self.entries.iter().position(|e| e.id == id)?;
        self.days.iter().enumerate().find_map(|(section, day)| {
            let row = day.rows.iter().position(|r| *r == index)?;
            Some(IndexPath::new(row).section(section))
        })
    }
}

/// "Today", "Yesterday", "Dec 3" (with the year when it isn't this one).
fn day_label(day: Date, today: Date) -> String {
    if day == today {
        "Today".to_owned()
    } else if hardcover_core::time::day_before(today) == Some(day) {
        "Yesterday".to_owned()
    } else {
        short_date(day, today)
    }
}

/// `entries` (oldest first) by `filter`, newest first, grouped by the local
/// day each call was made.
fn group(entries: &[Entry], filter: Option<&str>, today: Date) -> Shown {
    let entries: Vec<Entry> = entries
        .iter()
        .rev()
        .filter(|e| filter.is_none_or(|key| e.key == key))
        .cloned()
        .collect();
    let mut days: Vec<(Date, Day)> = Vec::new();
    for (ix, entry) in entries.iter().enumerate() {
        let day = dates::local_day(entry.at);
        match days.last_mut() {
            Some((last, group)) if *last == day => group.rows.push(ix),
            _ => days.push((
                day,
                Day {
                    label: day_label(day, today),
                    rows: vec![ix],
                },
            )),
        }
    }
    Shown {
        entries,
        days: days.into_iter().map(|(_, d)| d).collect(),
    }
}

/// What became of a call, when it didn't simply work: the words, and
/// whether they are a failure (in `danger`).
pub fn outcome_words(outcome: &Outcome) -> Option<(String, bool)> {
    match outcome {
        Outcome::Done => None,
        Outcome::Running => Some(("Waiting".to_owned(), false)),
        Outcome::Unchanged => Some(("Nothing to change".to_owned(), false)),
        Outcome::Failed(why) => Some((format!("Failed: {}", one_line_long(why)), true)),
        Outcome::Declined => Some(("You declined".to_owned(), false)),
        Outcome::TimedOut => Some(("Timed out".to_owned(), true)),
        Outcome::Cancelled => Some(("Cancelled".to_owned(), false)),
        Outcome::NotAllowed => Some(("Not allowed: read only".to_owned(), false)),
    }
}

/// A failure's reason on one line; the caption cuts it at the row's edge,
/// and the row's accessible name has it whole.
fn one_line_long(text: &str) -> String {
    super::summary::plain_line(text)
}

/// "2:32 PM".
fn time_text(entry: &Entry) -> String {
    entry
        .at
        .to_zoned_datetime(crate::dates::local_zone())
        .strftime("%-I:%M %p")
        .to_string()
}

/// The summary cut around its book's title, for the title's text button:
/// what comes before “, the title, and what comes after ”.
fn split_title<'a>(summary: &'a str, title: &str) -> Option<(&'a str, &'a str, &'a str)> {
    [title.to_owned(), one_line(title)].iter().find_map(|t| {
        let quoted = format!("“{t}”");
        let at = summary.find(&quoted)?;
        let open = at + "“".len();
        let close = open + t.len();
        Some((&summary[..open], &summary[open..close], &summary[close..]))
    })
}

pub struct ActivityRows {
    shown: Rc<Shown>,
    focus: RowFocus,
    model: Entity<ActivityModel>,
    /// Always set: a single click only selects (`select_on_click`).
    click_selects: Rc<Cell<bool>>,
}

impl ActivityRows {
    fn entry(&self, ix: IndexPath) -> Option<&Entry> {
        let index = *self.shown.days.get(ix.section)?.rows.get(ix.row)?;
        self.shown.entries.get(index)
    }
}

impl ListDelegate for ActivityRows {
    type Item = ListItem;

    /// The row's accessible name: the kit names the row that carries the
    /// list item role from here, not from the `ListItem`.
    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        let entry = self.entry(ix)?;
        let mut name = format!(
            "{}. {}, {}",
            entry.summary,
            entry.assistant,
            time_text(entry)
        );
        if let Some((words, _)) = outcome_words(&entry.outcome) {
            name.push_str(&format!(", {words}"));
        }
        if entry.private {
            name.push_str(", read private text");
        }
        Some(name.into())
    }

    fn sections_count(&self, _: &App) -> usize {
        self.shown.days.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.focus.stop_when_rows(self.shown.entries.len());
        self.shown.days.get(section).map_or(0, |d| d.rows.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let day = self.shown.days.get(section)?;
        let head = div();
        #[cfg(test)]
        let head = head.debug_selector(move || format!("activity-day-{section}"));
        Some(
            head.w_full()
                .px_2()
                .pt_4()
                .pb_1()
                .label(cx)
                .child(day.label.clone()),
        )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let entry = self.entry(ix)?.clone();
        let focused = self.focus.shows_focus(ix, window);
        let palette = colors(cx);
        let can_undo = self.model.read(cx).undo(entry.id, cx).is_some();
        let outcome = outcome_words(&entry.outcome);
        let time = time_text(&entry);
        let summary: AnyElement = match entry
            .book
            .as_ref()
            .and_then(|b| split_title(&entry.summary, &b.title).map(|parts| (b, parts)))
        {
            Some((_, (before, title, after))) => h_flex()
                .min_w_0()
                .child(div().flex_none().child(before.to_owned()))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink_1()
                        .truncate()
                        .body_strong()
                        .child(title.to_owned()),
                )
                .child(div().flex_none().child(after.to_owned()))
                .into_any_element(),
            None => div()
                .min_w_0()
                .truncate()
                .child(entry.summary.clone())
                .into_any_element(),
        };
        let muted = palette.fg_muted;
        let danger: Hsla = palette.danger;
        let caption = h_flex()
            .min_w_0()
            .gap_1()
            .caption(cx)
            .text_color(muted)
            .child(
                div()
                    .flex_none()
                    .child(format!("{} · {time}", entry.assistant)),
            )
            .when_some(outcome, |this, (words, failed)| {
                this.child(div().flex_none().child("·")).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(failed, |d| d.text_color(danger))
                        .child(words),
                )
            })
            .when(entry.private, |this| {
                this.child(div().flex_none().child("·")).child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(
                            Icon::new(crate::icons::private_text())
                                .size_3()
                                .text_color(muted),
                        )
                        .child("Private text"),
                )
            });
        let id = entry.id;
        let model = self.model.clone();
        let undo = can_undo.then(|| {
            Button::new(("activity-undo", id))
                .ghost()
                .small_control()
                .label("Undo")
                .tab_stop(false)
                .tooltip("Undo (Ctrl+Z)")
                .on_click(move |_, window, cx| {
                    // The kit's button lets the click go on to the row.
                    cx.stop_propagation();
                    undo_row(&model, id, window, cx);
                })
        });
        let content = h_flex();
        #[cfg(test)]
        let content = content.debug_selector(move || format!("activity-row-{id}"));
        // A click selects, so Ctrl+Z and Undo follow it; a double click
        // (the list's confirm) opens the book.
        let item = select_on_click(
            ListItem::new(("assistant-call", id)),
            ix,
            &self.click_selects,
            cx,
        );
        Some(
            item.list_row(focused, cx).child(
                content
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().body().min_w_0().child(summary))
                            .child(caption),
                    )
                    .children(undo),
            ),
        )
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.focus.select(ix);
    }
}

/// Takes row `id`'s change back, while it is still exact.
fn undo_row(model: &Entity<ActivityModel>, id: EntryId, window: &mut Window, cx: &mut App) {
    let undo = model.read(cx).undo(id, cx).cloned();
    if let Some(undo) = undo {
        undo.run(window, cx);
        // The rows show it gone at once.
        model.update(cx, |_, cx| cx.notify());
    }
}

pub struct ActivityView {
    model: Entity<ActivityModel>,
    list: Entity<ListState<ActivityRows>>,
    filter: Entity<SelectState<Vec<FilterOption>>>,
    /// The assistant shown, by key; `None` for every one.
    shown_key: Option<String>,
    /// The assistants the filter offers, as last given to it.
    offered: Vec<(String, String)>,
    /// The day the rows were grouped on: "Today" is redone after midnight.
    grouped_on: Date,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for ActivityView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ActivityView {
    pub fn new(
        model: Entity<ActivityModel>,
        library: &Entity<LibraryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = cx.new(|cx| {
            ListState::new(
                ActivityRows {
                    shown: Rc::default(),
                    focus: RowFocus::default(),
                    model: model.clone(),
                    click_selects: Rc::new(Cell::new(true)),
                },
                window,
                cx,
            )
        });
        RowFocus::attach(&list, |d| &mut d.focus, cx);
        let filter =
            cx.new(|cx| SelectState::new(filter_options(&[]), Some(IndexPath::new(0)), window, cx));
        let mut subscriptions = vec![
            cx.observe_in(&model, window, |this, _, window, cx| {
                this.refresh_rows(window, cx);
            }),
            // Undo's "still exact" follows the models it would write to.
            cx.observe(library, |this, _, cx| this.redraw_rows(cx)),
            on_keyboard_entry(&list, window, cx, |this, window, cx| {
                select_first_row(&this.list, window, cx);
            }),
            cx.subscribe(&list, |this, _, event: &ListEvent, cx| {
                if let ListEvent::Confirm(ix) = event {
                    this.open(*ix, cx);
                }
            }),
            cx.subscribe_in(
                &filter,
                window,
                |this, _, event: &SelectEvent<Vec<FilterOption>>, window, cx| {
                    let SelectEvent::Confirm(key) = event;
                    this.shown_key = key.clone().flatten();
                    this.refresh_rows(window, cx);
                    this.list.update(cx, |list, cx| {
                        list.set_selected_index(None, window, cx);
                    });
                },
            ),
        ];
        if let Some(lists) = ListsModel::global(cx) {
            subscriptions.push(cx.observe(&lists, |this, _, cx| this.redraw_rows(cx)));
        }
        if let Some(follows) = FollowsModel::global(cx) {
            subscriptions.push(cx.observe(&follows, |this, _, cx| this.redraw_rows(cx)));
        }
        let mut view = Self {
            model,
            list,
            filter,
            shown_key: None,
            offered: Vec::new(),
            grouped_on: dates::today(),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        view.refresh_rows(window, cx);
        view
    }

    /// Shows the page from its top.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_rows(window, cx);
        self.list.update(cx, |list, cx| {
            list.set_selected_index(None, window, cx);
            list.scroll_to_item(
                IndexPath::default(),
                gpui_kit::ScrollStrategy::Top,
                window,
                cx,
            );
        });
    }

    /// Focuses the rows, or the page when there are none.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list.read(cx).delegate().shown.entries.is_empty() {
            window.focus(&self.focus_handle, cx);
        } else {
            enter_list(&self.list, window, cx);
        }
    }

    /// Copies the rows from the model, and the assistants to the filter.
    fn refresh_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let assistants = model.assistants();
        if self
            .shown_key
            .as_ref()
            .is_some_and(|key| !assistants.iter().any(|(k, _)| k == key))
        {
            self.shown_key = None;
        }
        self.grouped_on = dates::today();
        let shown = group(model.entries(), self.shown_key.as_deref(), self.grouped_on);
        if assistants != self.offered {
            self.offered = assistants.clone();
            let key = self.shown_key.clone();
            self.filter.update(cx, |select, cx| {
                select.set_items(filter_options(&assistants), window, cx);
                select.set_selected_value(&key, window, cx);
            });
        }
        self.list.update(cx, |list, cx| {
            // The selection follows its call, not its place: a call coming
            // in above it would otherwise move Ctrl+Z to another row.
            let selected = list
                .selected_index()
                .and_then(|ix| list.delegate().entry(ix))
                .map(|e| e.id);
            let place = selected.and_then(|id| shown.index_of(id));
            list.delegate_mut().shown = Rc::new(shown);
            if selected.is_some() {
                list.set_selected_index(place, window, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Draws the rows again: Undo may have stopped being exact.
    fn redraw_rows(&mut self, cx: &mut Context<Self>) {
        self.list.update(cx, |_, cx| cx.notify());
    }

    /// Opens the book of the row at `ix`.
    fn open(&mut self, ix: IndexPath, cx: &mut Context<Self>) {
        let book = self
            .list
            .read(cx)
            .delegate()
            .entry(ix)
            .and_then(|e| e.book.clone());
        if let Some(book) = book {
            navigation::open(Page::Book(book), cx);
        }
    }

    fn undo_selected(&mut self, _: &UndoSelected, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.list.read(cx);
        let Some(id) = list
            .selected_index()
            .and_then(|ix| list.delegate().entry(ix))
            .map(|e| e.id)
        else {
            return;
        };
        undo_row(&self.model, id, window, cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let filter = div().w(size::SELECT).child(
            Select::new(&self.filter)
                .accessibility_label("Assistant")
                .raised_field(false, cx),
        );
        page_header()
            .child(
                PageHeader::new(TITLE)
                    .line("What AI assistants read and changed in your library. Undo takes a change back while nothing has changed it since.")
                    .actions(filter),
            )
            .into_any_element()
    }
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The shell draws every view again when the day changes.
        if self.grouped_on != dates::today() {
            self.refresh_rows(window, cx);
        }
        let root = v_flex()
            .id("assistant-activity")
            .track_focus(&self.focus_handle)
            .size_full();
        let empty = self.list.read(cx).delegate().shown.entries.is_empty();
        let nothing_yet = self.model.read(cx).entries().is_empty();
        let root = root.child(self.header(cx));
        if empty {
            let state = if nothing_yet {
                EmptyState::new(crate::icons::assistant(), "No assistant activity yet").description(
                    "When an AI assistant reads or changes your library, it shows here.",
                )
            } else {
                EmptyState::new(crate::icons::assistant(), "No activity")
                    .description("This assistant hasn't used your library lately.")
            };
            return root
                .child(page_body().p_8().child(state))
                .into_any_element();
        }
        root.child(
            page_body().child(
                div()
                    .size_full()
                    .key_context(KEY_CONTEXT)
                    .on_action(cx.listener(Self::undo_selected))
                    .child(List::new(&self.list).size_full().px_6().pb_6()),
            ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, at: &str, key: &str) -> Entry {
        Entry {
            id,
            at: at.parse().unwrap(),
            assistant: key.to_owned(),
            key: key.to_owned(),
            tool: "library".to_owned(),
            summary: "Read your library".to_owned(),
            book: None,
            outcome: Outcome::Done,
            private: false,
        }
    }

    #[test]
    fn calls_show_newest_first_by_day() {
        let today = dates::local_day("2026-12-05T12:00:00Z".parse().unwrap());
        let entries = [
            entry(1, "2026-12-01T12:00:00Z", "codex"),
            entry(2, "2026-12-04T12:00:00Z", "claude code"),
            entry(3, "2026-12-05T11:00:00Z", "codex"),
            entry(4, "2026-12-05T12:00:00Z", "claude code"),
        ];
        let shown = group(&entries, None, today);
        let labels: Vec<_> = shown.days.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Today", "Yesterday", "Dec 1"]);
        let ids: Vec<_> = shown.entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, [4, 3, 2, 1]);
        assert_eq!(shown.days[0].rows, [0, 1]);
        assert_eq!(shown.index_of(2), Some(IndexPath::new(0).section(1)));
        let codex = group(&entries, Some("codex"), today);
        assert_eq!(
            codex.entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            [3, 1]
        );
    }

    #[test]
    fn a_books_title_in_the_summary_is_found() {
        assert_eq!(
            split_title("Rated “Dune” 4 stars", "Dune"),
            Some(("Rated “", "Dune", "” 4 stars"))
        );
        assert_eq!(split_title("Read your library", "Dune"), None);
    }
}
