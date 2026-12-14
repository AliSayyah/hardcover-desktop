//! The list form: a new list (optionally with the book it was started from)
//! or an existing list's name, description, privacy and ranking.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::form::{Field, Form};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Axis, Context, Entity, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, rems,
};
use hardcover_core::auth::scopes::WRITE_LISTS;
use hardcover_core::{BookSummary, ListDraft, ListId, Privacy};

use super::model::ListsModel;
use crate::bidi::WrappingText;
use crate::design::{TypeRole, TypeRoles as _, colors, size};
use crate::format::needs_permission;
use crate::session;
use crate::ui::kit::RaisedField as _;
use crate::ui::kit::open_dialog;

fn dialog_width(window: &Window) -> Pixels {
    size::DIALOG_FORM.to_pixels(window.rem_size())
}

/// Opens the form for a new list. With `book`, the book goes on the new list.
pub fn open_new_list(
    lists: Entity<ListsModel>,
    book: Option<BookSummary>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| ListDialog::new(lists, Mode::Create(book), window, cx));
    let dialog = open_dialog(window, cx, {
        let view = view.clone();
        move |dialog, window, _| {
            dialog
                .title("New list")
                .w(dialog_width(window))
                .child(view.clone())
        }
    });
    // After opening: the dialog gives focus back to whatever had it when it
    // opened, which must be the row or button that opened it.
    view.update(cx, |this, cx| {
        this.dialog = Some(dialog);
        this.focus(window, cx);
    });
}

/// Opens the form for one of the model's lists.
pub fn open_edit_list(lists: Entity<ListsModel>, id: ListId, window: &mut Window, cx: &mut App) {
    let Some(name) = lists.read(cx).list(id).map(|l| l.name.clone()) else {
        return;
    };
    let title: SharedString = format!("Edit “{name}”").into();
    let view = cx.new(|cx| ListDialog::new(lists, Mode::Edit(id), window, cx));
    let dialog = open_dialog(window, cx, {
        let view = view.clone();
        move |dialog, window, _| {
            dialog
                .title(WrappingText::new(title.clone()))
                .w(dialog_width(window))
                .child(view.clone())
        }
    });
    // After opening: the dialog gives focus back to whatever had it when it
    // opened, which must be the row or button that opened it.
    view.update(cx, |this, cx| {
        this.dialog = Some(dialog);
        this.focus(window, cx);
    });
}

enum Mode {
    Create(Option<BookSummary>),
    Edit(ListId),
}

struct ListDialog {
    lists: Entity<ListsModel>,
    mode: Mode,
    name: Entity<InputState>,
    description: Entity<TextareaState>,
    /// `None` for a list whose setting this version doesn't know: it is
    /// sent back unchanged unless one is chosen.
    privacy: Option<Privacy>,
    ranked: bool,
    error: Option<SharedString>,
    /// The form's own dialog, which it closes once saved, even under
    /// another dialog opened meanwhile.
    dialog: Option<DialogId>,
    _subscriptions: Vec<Subscription>,
}

impl ListDialog {
    fn new(
        lists: Entity<ListsModel>,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing = match &mode {
            Mode::Edit(id) => lists.read(cx).list(*id).cloned(),
            Mode::Create(_) => None,
        };
        let name = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("e.g. Summer reading");
            if let Some(list) = &existing {
                state.set_value(list.name.clone(), window, cx);
            }
            state
        });
        let description = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .placeholder("What the list is for (optional)")
                .auto_grow(3, 8);
            if let Some(text) = existing.as_ref().and_then(|l| l.description.clone()) {
                state.set_value(text, window, cx);
            }
            state
        });
        let subscriptions = vec![
            cx.observe(&lists, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
        ];
        Self {
            lists,
            mode,
            name,
            description,
            // A new list is public, as on hardcover.app.
            privacy: match &existing {
                Some(list) => list.privacy(),
                None => Some(Privacy::Public),
            },
            ranked: existing.as_ref().is_some_and(|l| l.ranked),
            error: None,
            dialog: None,
            _subscriptions: subscriptions,
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        self.name.update(cx, |input, cx| input.focus(window, cx));
    }

    fn draft(&self, cx: &App) -> Result<ListDraft, &'static str> {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return Err("Enter a name.");
        }
        Ok(ListDraft {
            name,
            description: self.description.read(cx).value().to_string(),
            privacy: self.privacy,
            ranked: self.ranked,
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = match self.draft(cx) {
            Ok(draft) => draft,
            Err(message) => {
                self.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        let task = match &self.mode {
            Mode::Create(book) => {
                let book = book.as_ref().map(|b| b.id);
                let task = self.lists.update(cx, |m, cx| m.create(draft, book, cx));
                cx.spawn(async move |_, _| task.await.map(|r| r.map(|(_, why)| why)))
            }
            Mode::Edit(id) => {
                let id = *id;
                let task = self.lists.update(cx, |m, cx| m.update(id, draft, cx));
                cx.spawn(async move |_, _| task.await.map(|r| r.map(|()| None)))
            }
        };
        cx.spawn_in(window, async move |this, cx| {
            // Dropped because the session ended: the dialog goes with it.
            let Some(result) = task.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(warning) => {
                    // Only this form's dialog: another may have opened
                    // above, and keeps focus.
                    match this.dialog {
                        Some(id) => window.close_dialog_by_id(id, cx),
                        None => window.close_dialog(cx),
                    }
                    if let Some(message) = warning {
                        window.push_notification(
                            Notification::warning(message)
                                .title("The list was created without the book"),
                            cx,
                        );
                    }
                }
                Err(message) => {
                    this.error = Some(message);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

const PRIVACY: [Privacy; 3] = Privacy::ALL;

impl ListDialog {
    fn options(&self, writing: bool, cx: &Context<Self>) -> (RadioGroup, Checkbox) {
        let view = cx.entity().downgrade();
        let privacy = RadioGroup::horizontal("list-privacy")
            .children(PRIVACY.map(|p| Radio::new(SharedString::from(p.label())).label(p.label())))
            .selected_index(PRIVACY.iter().position(|p| Some(*p) == self.privacy))
            .disabled(writing)
            .on_change(move |ix, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.privacy = Some(PRIVACY[*ix]);
                    cx.notify();
                });
            });
        let view = cx.entity().downgrade();
        let ranked = Checkbox::new("list-ranked")
            .label("Ranked")
            .checked(self.ranked)
            .disabled(writing)
            .on_click(move |checked, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.ranked = *checked;
                    cx.notify();
                });
            });
        (privacy, ranked)
    }
}

impl Render for ListDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let writing = self.lists.read(cx).is_writing();
        let can_write = session::has_scope(cx, WRITE_LISTS);
        let colors = colors(cx);
        let (privacy, ranked) = self.options(writing, cx);
        let (commit, adds): (&str, Option<String>) = match &self.mode {
            Mode::Create(book) => ("Create", book.as_ref().map(|b| b.title.clone())),
            Mode::Edit(_) => ("Save", None),
        };
        // Dialogs don't inherit the shell's family, so the roles set it.
        v_flex()
            .gap_4()
            .body()
            .child(
                Form::new()
                    .label_layout(Axis::Horizontal)
                    .label_width(size::KEY.to_pixels(window.rem_size()))
                    .child(
                        Field::new().label("Name").child(
                            Input::new(&self.name)
                                .disabled(writing)
                                .raised_field(writing, cx),
                        ),
                    )
                    .child(
                        // The label sits on the field's first line, as it
                        // does beside a one-line input, not centred on the
                        // three.
                        Field::new()
                            .items_start()
                            .label_fn(|_, _| {
                                div()
                                    .pt(rems(
                                        (size::CONTROL.0 - TypeRole::Body.scale().1 / 16.) / 2.,
                                    ))
                                    .child("Description")
                            })
                            .child(
                                Textarea::new(&self.description)
                                    .disabled(writing)
                                    .raised_field(writing, cx),
                            ),
                    )
                    .child(Field::new().label("Visible to").child(privacy))
                    .child(
                        Field::new().label("Order").child(
                            v_flex()
                                .gap_1()
                                .child(ranked)
                                .child(div().caption(cx).child("A ranked list numbers its books.")),
                        ),
                    ),
            )
            .when_some(adds, |this, title| {
                this.child(
                    div()
                        .text_color(colors.fg_muted)
                        .child(WrappingText::new(format!(
                            "“{title}” goes on the new list."
                        ))),
                )
            })
            .when(!can_write, |this| {
                this.child(
                    div()
                        .text_color(colors.fg_muted)
                        .child(needs_permission(WRITE_LISTS)),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(div().text_color(colors.danger).child(error))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-list")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save-list")
                            .primary()
                            .label(commit)
                            .loading(writing)
                            .disabled(writing || !can_write)
                            .when(!can_write, |this| {
                                this.tooltip(needs_permission(WRITE_LISTS))
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{TestAppContext, VisualTestContext};
    use hardcover_core::store::LibraryCache;

    use super::*;
    use crate::library::model::LibraryModel;
    use crate::session::SessionScope;
    use crate::ui::test_support::redraw;
    use gpui_kit::InteractiveElement as _;

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn dialog_open(cx: &mut VisualTestContext) -> bool {
        cx.update(gpui_kit::component::WindowExt::has_active_dialog)
    }

    /// C3: a list saved while another dialog sits above its own closes its
    /// own dialog at once, never the one above, which keeps focus.
    #[gpui_kit::test]
    fn a_saved_list_closes_its_own_dialog_not_the_one_above(cx: &mut TestAppContext) {
        let cache = LibraryCache::open_in_memory().ok().map(Arc::new);
        let session = SessionScope::for_tests(hardcover_core::demo::client(), cache);
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::kit::bind_keys(cx);
            session.install(cx);
        });
        let library = cx.new(|_| LibraryModel::new(session.clone()));
        let lists = cx.update(|cx| ListsModel::init(session, &library, cx));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            gpui_kit::base::Root::new(view, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        let form = cx.update(|window, cx| {
            let form = cx.new(|cx| ListDialog::new(lists.clone(), Mode::Create(None), window, cx));
            let id = open_dialog(window, cx, {
                let form = form.clone();
                move |dialog, _, _| dialog.child(form.clone())
            });
            form.update(cx, |form, cx| {
                form.dialog = Some(id);
                form.focus(window, cx);
            });
            form
        });
        redraw(cx);
        let upper = cx.update(|_, cx| cx.focus_handle());
        let upper_focus = upper.clone();
        cx.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.name
                    .update(cx, |name, cx| name.set_value("Picks", window, cx));
                form.save(window, cx);
            });
            // Another dialog opens over it while the list saves.
            open_dialog(window, cx, move |dialog, _, _| {
                dialog.child(
                    div()
                        .debug_selector(|| "upper".into())
                        .track_focus(&upper_focus)
                        .child("Above"),
                )
            });
            upper.focus(window, cx);
        });
        cx.run_until_parked();
        redraw(cx);
        redraw(cx);
        assert!(
            cx.debug_bounds("upper").is_some(),
            "the dialog above stays open"
        );
        let created = lists.read_with(cx, |m, _| m.lists().iter().any(|l| l.name == "Picks"));
        assert!(created, "the list was saved");
        assert!(
            cx.update(|window, _| upper.is_focused(window)),
            "the dialog above keeps focus"
        );

        // The one above closes: nothing is left, the form closed itself.
        cx.update(|window, cx| window.close_dialog(cx));
        cx.run_until_parked();
        redraw(cx);
        assert!(!dialog_open(cx), "the saved form closed itself");
    }
}
