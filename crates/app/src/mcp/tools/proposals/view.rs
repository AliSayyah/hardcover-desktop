//! A proposal's page (`Page::Proposal`, over the destination), where the
//! reader reviews an assistant's proposed changes and applies all or some
//! of them (`hardcover-design`, Screens → A proposal's page).
//!
//! - **Header:** the proposal's title as the page title (it may wrap), "From
//!   Claude Code · 42 changes", the assistant's summary in `reader`; Discard
//!   and "Apply N changes" (primary: the default commit) on its trailing
//!   edge. While applying, a meter with "Applying 12 of 42"; once done, what
//!   became of the changes, with "Try again" for the failed ones.
//! - **Under it:** "Select all" and "Select none", and "40 of 42 checked".
//! - **Rows:** a virtual list, one section per book (its sm cover, title and
//!   authors) or series, then each of its changes, in the order given: a
//!   checkbox, the change as "before → after", and one caption line with
//!   what its question would have said and the assistant's reason. A change
//!   already so is muted and can't be checked; one that can't be made says
//!   why. Once applied, the caption says what became of it.
//! - **Keys:** the list is one Tab stop; Up and Down move, Enter or Space
//!   checks and unchecks. Every section header and every row is one height,
//!   which the kit's list measures once.

use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::list::{List, ListDelegate, ListEvent, ListItem, ListState};
use gpui_kit::component::{Disableable as _, IconName, IndexPath, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Window, actions, div,
};
use hardcover_core::mcp::catalogue::{ChangeKind, Subject};

use super::model::{Group, Item, Outcome, ProposalsModel, State, checkable};
use super::plan::Plan;
use crate::catalog::book_list::{page_body, page_header};
use crate::catalog::navigation::Page;
use crate::cover::{Cover, CoverSize};
use crate::design::{TypeRoles as _, colors};
use crate::format::{authors_text, count_text};
use crate::library::model::LibraryModel;
use crate::lists::model::ListsModel;
use crate::series::follows::FollowsModel;
use crate::ui::kit::{SmallControl as _, open_alert_dialog};
use crate::ui::{
    EmptyState, ListRow as _, Meter, PageHeader, RowFocus, TextButton, enter_list,
    on_keyboard_entry, select_first_row,
};

actions!(proposal, [ToggleChange]);

/// Key context of the rows, where Space checks and unchecks.
pub const KEY_CONTEXT: &str = "ProposalRows";

/// The page's key bindings: Space, as Enter, checks the selected change.
pub fn key_bindings() -> Vec<gpui_kit::KeyBinding> {
    vec![gpui_kit::KeyBinding::new(
        "space",
        ToggleChange,
        Some(KEY_CONTEXT),
    )]
}

/// A section's head: the book's or series' cover and name.
#[derive(Clone)]
struct Head {
    title: String,
    line: String,
    cover: Option<SharedString>,
    page: Option<Page>,
}

/// What the rows draw, copied from the models when they change.
#[derive(Default)]
struct Shown {
    state: Option<State>,
    groups: Vec<Group>,
    heads: Vec<Head>,
    items: Vec<Item>,
    plans: Vec<Plan>,
}

pub struct ProposalRows {
    shown: Rc<Shown>,
    focus: RowFocus,
}

impl ProposalRows {
    /// The change at `ix`.
    fn index(&self, ix: IndexPath) -> Option<usize> {
        self.shown
            .groups
            .get(ix.section)?
            .items
            .get(ix.row)
            .copied()
    }
}

/// "Status", "Rating": what kind of change a row is, before its words.
/// Whether the row's checkbox shows checked.
fn is_checked(item: &Item, plan: &Plan) -> bool {
    match &item.outcome {
        Outcome::Pending => item.approved && checkable(plan),
        Outcome::Skipped | Outcome::Already => false,
        _ => item.approved,
    }
}

fn kind_label(kind: &ChangeKind) -> Option<&'static str> {
    match kind {
        ChangeKind::AddToLibrary { .. } | ChangeKind::SetStatus { .. } => Some("Status"),
        ChangeKind::SetRating(_) => Some("Rating"),
        ChangeKind::SetReadDates { .. } => Some("Read"),
        ChangeKind::UpdateProgress(_) => Some("Progress"),
        _ => None,
    }
}

/// What the row says of the change: its words, and the caption under them.
fn row_words(item: &Item, plan: &Plan, state: State) -> (String, String, Tone) {
    let reason = item.change.reason.clone();
    let (words, mut caption, tone) = match plan {
        Plan::Change { before, after, .. } => {
            let words = match before {
                Some(before) => format!("{before} → {after}"),
                None => after.clone(),
            };
            (
                words,
                plan.caption().map(str::to_owned).into_iter().collect(),
                Tone::Plain,
            )
        }
        Plan::Already(what) => (
            what.clone(),
            vec!["Nothing to change".to_owned()],
            Tone::Muted,
        ),
        Plan::Cannot(why) => (
            "Can't be applied".to_owned(),
            vec![why.clone()],
            Tone::Danger,
        ),
        Plan::Unknown => (
            "Checking…".to_owned(),
            vec!["Your lists or follows are still loading.".to_owned()],
            Tone::Muted,
        ),
    };
    let tone = match (&item.outcome, state) {
        (Outcome::Applied, _) => {
            caption = vec!["Applied".to_owned()];
            Tone::Plain
        }
        (Outcome::Failed(why), _) => {
            caption = vec![format!("Failed: {why}")];
            Tone::Danger
        }
        (Outcome::Skipped, _) => {
            caption = vec!["Skipped".to_owned()];
            Tone::Muted
        }
        (Outcome::Already, _) => {
            caption = vec!["Already so: nothing was sent".to_owned()];
            Tone::Muted
        }
        (Outcome::Pending, State::Applying) if item.approved => {
            caption.insert(0, "Waiting".to_owned());
            tone
        }
        (Outcome::Pending, State::Discarded | State::Expired) => Tone::Muted,
        (Outcome::Pending, _) => tone,
    };
    if matches!(item.outcome, Outcome::Pending)
        && let Some(reason) = reason
    {
        caption.push(reason);
    }
    (words, caption.join(" · "), tone)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Muted,
    Danger,
}

impl ListDelegate for ProposalRows {
    type Item = ListItem;

    /// The row's accessible name: the kit names the row that carries the
    /// list item role from here, not from the `ListItem`.
    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        let index = self.index(ix)?;
        let item = self.shown.items.get(index)?;
        let plan = self.shown.plans.get(index)?;
        let (words, _, _) = row_words(item, plan, self.shown.state?);
        let label = kind_label(&item.change.kind);
        Some(
            format!(
                "{}{words}, {}",
                label.map(|l| format!("{l}: ")).unwrap_or_default(),
                if is_checked(item, plan) {
                    "checked"
                } else {
                    "not checked"
                }
            )
            .into(),
        )
    }

    fn sections_count(&self, _: &App) -> usize {
        self.shown.groups.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        let rows = self.shown.items.len();
        self.focus.stop_when_rows(rows);
        self.shown.groups.get(section).map_or(0, |g| g.items.len())
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        let head = self.shown.heads.get(section)?.clone();
        let muted = colors(cx).fg_muted;
        let cover = Cover::new(CoverSize::Xs, head.title.clone()).thumbnail(head.cover.clone());
        let row = h_flex();
        #[cfg(test)]
        let row = row.debug_selector(move || format!("proposal-head-{section}"));
        Some(
            row.w_full()
                .px_2()
                .pt_4()
                .pb_1()
                .gap_3()
                .child(cover)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(match head.page {
                            Some(page) => TextButton::new(
                                SharedString::from(format!("proposal-head-{section}")),
                                head.title,
                            )
                            .opens(page)
                            .into_any_element(),
                            None => div()
                                .body_strong()
                                .truncate()
                                .child(head.title)
                                .into_any_element(),
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .body()
                                .text_color(muted)
                                .truncate()
                                .child(head.line),
                        ),
                ),
        )
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        window: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let shown = self.shown.clone();
        let index = self.index(ix)?;
        let item = shown.items.get(index)?;
        let plan = shown.plans.get(index)?;
        let state = shown.state?;
        let focused = self.focus.shows_focus(ix, window);
        let (words, caption, tone) = row_words(item, plan, state);
        let reviewing = state == State::AwaitingReview;
        let can_check = reviewing && checkable(plan);
        let checked = is_checked(item, plan);
        let palette = colors(cx);
        let ink = match tone {
            Tone::Muted => palette.fg_muted,
            _ => palette.fg,
        };
        let caption_ink = match tone {
            Tone::Danger => palette.danger,
            _ => palette.fg_muted,
        };
        let label = kind_label(&item.change.kind);
        let content = h_flex();
        #[cfg(test)]
        let content = content.debug_selector(move || format!("proposal-row-{index}"));
        Some(
            ListItem::new(("proposed-change", index))
                .list_row(focused, cx)
                .disabled(!can_check && reviewing)
                .child(
                    content
                        .w_full()
                        .gap_3()
                        .items_start()
                        .child(
                            Checkbox::new(("proposed-change-check", index))
                                .checked(checked)
                                .disabled(!can_check)
                                .tab_stop(false),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .min_w_0()
                                        .body()
                                        .children(label.map(|l| {
                                            div()
                                                .flex_none()
                                                .text_color(palette.fg_muted)
                                                .child(format!("{l}:"))
                                        }))
                                        .child(
                                            div().min_w_0().truncate().text_color(ink).child(words),
                                        ),
                                )
                                .child(div().caption(cx).text_color(caption_ink).truncate().child(
                                    if caption.is_empty() {
                                        " ".to_owned()
                                    } else {
                                        caption
                                    },
                                )),
                        ),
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

pub struct ProposalView {
    model: Entity<ProposalsModel>,
    list: Entity<ListState<ProposalRows>>,
    current: Option<SharedString>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for ProposalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ProposalView {
    pub fn new(
        model: Entity<ProposalsModel>,
        library: &Entity<LibraryModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = cx.new(|cx| {
            ListState::new(
                ProposalRows {
                    shown: Rc::default(),
                    focus: RowFocus::default(),
                },
                window,
                cx,
            )
        });
        RowFocus::attach(&list, |d| &mut d.focus, cx);
        let mut subscriptions = vec![
            cx.observe(&model, |this, _, cx| this.refresh_rows(cx)),
            cx.observe(library, |this, _, cx| this.refresh_rows(cx)),
            on_keyboard_entry(&list, window, cx, |this, window, cx| {
                select_first_row(&this.list, window, cx);
            }),
            cx.subscribe(&list, |this, _, event: &ListEvent, cx| {
                if let ListEvent::Confirm(ix) = event {
                    this.toggle(*ix, cx);
                }
            }),
        ];
        if let Some(lists) = ListsModel::global(cx) {
            subscriptions.push(cx.observe(&lists, |this, _, cx| this.refresh_rows(cx)));
        }
        if let Some(follows) = FollowsModel::global(cx) {
            subscriptions.push(cx.observe(&follows, |this, _, cx| this.refresh_rows(cx)));
        }
        Self {
            model,
            list,
            current: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// Shows proposal `id`.
    pub fn show(&mut self, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.current.as_ref() != Some(&id);
        self.current = Some(id);
        self.refresh_rows(cx);
        if changed {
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
    }

    /// The proposal's title, for Back.
    pub fn title(&self, id: &str, cx: &App) -> Option<String> {
        self.model.read(cx).get(id).map(|p| p.title.clone())
    }

    /// Focuses the rows.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list.read(cx).delegate().shown.items.is_empty() {
            window.focus(&self.focus_handle, cx);
        } else {
            enter_list(&self.list, window, cx);
        }
    }

    /// Copies the shown proposal's rows and plans from the models.
    fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        let shown = match &self.current {
            Some(id) => shown(&self.model, id, cx),
            None => Shown::default(),
        };
        self.list.update(cx, |list, cx| {
            list.delegate_mut().shown = Rc::new(shown);
            cx.notify();
        });
        cx.notify();
    }

    fn toggle(&mut self, ix: IndexPath, cx: &mut Context<Self>) {
        let Some(id) = self.current.clone() else {
            return;
        };
        let list = self.list.read(cx).delegate();
        let Some(index) = list.index(ix) else {
            return;
        };
        let (Some(item), Some(plan)) = (list.shown.items.get(index), list.shown.plans.get(index))
        else {
            return;
        };
        if !checkable(plan) {
            return;
        }
        let approved = !item.approved;
        self.model
            .update(cx, |m, cx| m.set_approved(&id, index, approved, cx));
    }

    fn toggle_selected(&mut self, _: &ToggleChange, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.list.read(cx).selected_index() {
            self.toggle(ix, cx);
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.current.clone() else {
            return div().into_any_element();
        };
        let model = self.model.read(cx);
        let Some(proposal) = model.get(&id) else {
            return div().into_any_element();
        };
        let shown = self.list.read(cx).delegate().shown.clone();
        let counts = proposal.counts(&shown.plans);
        let to_apply = proposal.to_apply(&shown.plans);
        let muted = colors(cx).fg_muted;
        let byline = format!(
            "From {} · {}",
            proposal.assistant,
            changes_text(proposal.items.len())
        );
        let actions = match proposal.state {
            State::AwaitingReview => Some(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("proposal-discard")
                            .ghost()
                            .small_control()
                            .label("Discard…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_discard(window, cx);
                            })),
                    )
                    .child(
                        Button::new("proposal-apply")
                            .primary()
                            .small_control()
                            .label(apply_label(to_apply))
                            .disabled(to_apply == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    )
                    .into_any_element(),
            ),
            State::Done if counts.failed > 0 => Some(
                Button::new("proposal-retry")
                    .small_control()
                    .label(format!("Try again ({})", count_text(counts.failed)))
                    .on_click(cx.listener(|this, _, _, cx| this.retry(cx)))
                    .into_any_element(),
            ),
            _ => None,
        };
        let mut header = PageHeader::new(proposal.title.clone()).wraps().line(byline);
        if let Some(actions) = actions {
            header = header.actions(actions);
        }
        let summary = proposal
            .summary
            .clone()
            .map(|s| div().pt_2().body().child(s));
        let status: AnyElement = match proposal.state {
            State::AwaitingReview => h_flex()
                .pt_4()
                .gap_2()
                .child(
                    Button::new("proposal-select-all")
                        .ghost()
                        .small_control()
                        .label("Select all")
                        .on_click(cx.listener(|this, _, _, cx| this.set_all(true, cx))),
                )
                .child(
                    Button::new("proposal-select-none")
                        .ghost()
                        .small_control()
                        .label("Select none")
                        .on_click(cx.listener(|this, _, _, cx| this.set_all(false, cx))),
                )
                .child(
                    div()
                        .caption(cx)
                        .tabular()
                        .text_color(muted)
                        .child(checked_text(
                            counts,
                            shown.plans.iter().filter(|p| checkable(p)).count(),
                        )),
                )
                .into_any_element(),
            State::Applying => {
                let (done, of) = proposal.progress.unwrap_or((0, 0));
                let percent = if of == 0 {
                    0.0
                } else {
                    #[expect(clippy::cast_precision_loss)]
                    let p = done as f32 * 100.0 / of as f32;
                    p
                };
                let said = format!(
                    "Applying {} of {}",
                    count_text((done + 1).min(of)),
                    count_text(of)
                );
                h_flex()
                    .pt_4()
                    .gap_3()
                    .child(div().w(crate::design::size::METER_IN_ROW).child(Meter::new(
                        SharedString::from(format!("proposal-{id}")),
                        percent,
                        said.clone(),
                    )))
                    .child(div().body_strong().tabular().child(said))
                    .into_any_element()
            }
            state => div()
                .pt_4()
                .body()
                .text_color(muted)
                .child(outcome_text(state, counts))
                .into_any_element(),
        };
        page_header()
            .child(header)
            .children(summary)
            .child(status)
            .into_any_element()
    }

    /// Asks before discarding: the assistant would have to propose it all
    /// again.
    fn confirm_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.current.clone() else {
            return;
        };
        let Some(proposal) = self.model.read(cx).get(&id) else {
            return;
        };
        let (title, description) = discard_question(&proposal.assistant, proposal.items.len());
        let model = self.model.clone();
        open_alert_dialog(window, cx, move |alert, _, _| {
            let (model, id) = (model.clone(), id.clone());
            alert
                .title(title.clone())
                .description(description)
                .confirm()
                .ok_text("Discard")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    model.update(cx, |m, cx| m.discard(&id, cx));
                    true
                })
        });
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.current.clone() {
            self.model.update(cx, |m, cx| m.apply(&id, cx));
        }
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.current.clone() {
            self.model.update(cx, |m, cx| m.retry_failed(&id, cx));
        }
    }

    fn set_all(&mut self, approved: bool, cx: &mut Context<Self>) {
        if let Some(id) = self.current.clone() {
            self.model.update(cx, |m, cx| m.set_all(&id, approved, cx));
        }
    }
}

/// "42 changes", "1 change".
fn changes_text(n: usize) -> String {
    if n == 1 {
        "1 change".to_owned()
    } else {
        format!("{} changes", count_text(n))
    }
}

/// Discarding a proposal of `count` changes from `assistant`, asked: its
/// title and sentence.
fn discard_question(assistant: &str, count: usize) -> (SharedString, &'static str) {
    (
        format!("Discard {assistant}'s {}?", changes_text(count)).into(),
        "Nothing in your library changes. To make them, the assistant has to propose them again.",
    )
}

/// "Apply 40 changes".
pub(super) fn apply_label(n: usize) -> String {
    format!("Apply {}", changes_text(n))
}

/// "40 of 42 checked", of the changes that can be checked.
fn checked_text(counts: super::model::Counts, checkable: usize) -> String {
    format!(
        "{} of {} checked",
        count_text(counts.approved),
        count_text(checkable)
    )
}

/// What became of a proposal no longer under review.
fn outcome_text(state: State, counts: super::model::Counts) -> String {
    match state {
        State::Discarded => "Discarded. Nothing was changed.".to_owned(),
        State::Expired => "Nobody reviewed this in 24 hours, so nothing was changed.".to_owned(),
        _ => {
            let mut parts = vec![format!("{} applied", count_text(counts.applied))];
            if counts.failed > 0 {
                parts.push(format!("{} failed", count_text(counts.failed)));
            }
            if counts.skipped_by_reader > 0 {
                parts.push(format!("{} skipped", count_text(counts.skipped_by_reader)));
            }
            if counts.already_done > 0 {
                parts.push(format!("{} already so", count_text(counts.already_done)));
            }
            let mut text = parts.join(" · ");
            text.insert_str(0, "Done: ");
            text
        }
    }
}

/// The rows of proposal `id`, from the models as they are.
fn shown(model: &Entity<ProposalsModel>, id: &str, cx: &App) -> Shown {
    let model = model.read(cx);
    let Some(proposal) = model.get(id) else {
        return Shown::default();
    };
    // Once applied, a change shows what it did then.
    let plans = model
        .plans(id, cx)
        .into_iter()
        .zip(&proposal.items)
        .map(|(now, item)| match (&item.outcome, &item.agreed) {
            // Try again sends it as it is now.
            (Outcome::Failed(_), _) | (_, None) => now,
            (_, Some(agreed)) => agreed.clone(),
        })
        .collect();
    let heads = proposal
        .groups
        .iter()
        .map(|group| match group.subject {
            Subject::Book(book) => match model.book(book, cx) {
                Some(summary) => Head {
                    title: summary.title.clone(),
                    line: authors_text(&summary.authors),
                    cover: summary.cover.as_ref().map(|c| c.url.clone().into()),
                    page: Some(Page::Book(summary)),
                },
                None => Head {
                    title: format!("Book {book}"),
                    line: if model.is_missing(book) {
                        "Not on Hardcover".to_owned()
                    } else {
                        String::new()
                    },
                    cover: None,
                    page: None,
                },
            },
            Subject::Series(series) => Head {
                title: model
                    .series_name(series, cx)
                    .unwrap_or_else(|| format!("Series {series}")),
                line: "Series".to_owned(),
                cover: None,
                page: Some(Page::Series(series)),
            },
        })
        .collect();
    Shown {
        state: Some(proposal.state),
        groups: proposal.groups.clone(),
        heads,
        items: proposal.items.clone(),
        plans,
    }
}

impl Render for ProposalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex()
            .id("proposal-page")
            .track_focus(&self.focus_handle)
            .size_full();
        let known = self
            .current
            .as_ref()
            .is_some_and(|id| self.model.read(cx).get(id).is_some());
        if !known {
            return root
                .child(
                    div().p_8().child(
                        EmptyState::new(IconName::CircleAlert, "This proposal is gone")
                            .description("Proposals last until the app quits or you sign out."),
                    ),
                )
                .into_any_element();
        }
        root.child(self.header(cx))
            .child(
                page_body().child(
                    div()
                        .size_full()
                        .key_context(KEY_CONTEXT)
                        .on_action(cx.listener(Self::toggle_selected))
                        .child(List::new(&self.list).size_full().px_6().pb_6()),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apply_button_counts_what_it_sends() {
        assert_eq!(apply_label(1), "Apply 1 change");
        assert_eq!(apply_label(1_200), "Apply 1,200 changes");
    }
}
