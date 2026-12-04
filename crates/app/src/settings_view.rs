//! The Settings dialog: the theme and its mode, update checks, AI assistants
//! and the signed-in account.
//!
//! Every change applies at once and is saved; there is nothing to confirm, so
//! the dialog only has its close button.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use hardcover_core::prefs::ThemePreference;

use crate::design::TypeRoles as _;
use crate::library::model::LibraryModel;
use crate::mcp::{LaunchCommand, Listening, McpHost};
use crate::preferences::{AppPreferences, PreferencesModel, theme_family_override, theme_override};
use crate::ui::Avatar;
use crate::ui::ThemeTiles;
use crate::ui::kit::RaisedField as _;
use crate::ui::kit::SmallControl as _;
use crate::ui::kit::small_tab;
use crate::ui::theme_tiles::family_name;
use crate::update::{UpdateModel, UpdateState, Updates, automatic_checks_unavailable};

/// The modes, in the segmented control's order.
const MODES: [ThemePreference; 3] = [
    ThemePreference::System,
    ThemePreference::Light,
    ThemePreference::Dark,
];

fn mode_name(mode: ThemePreference) -> &'static str {
    match mode {
        ThemePreference::System => "System",
        ThemePreference::Light => "Light",
        ThemePreference::Dark => "Dark",
    }
}

/// What a mode does, under its row's name.
fn mode_description(mode: ThemePreference) -> &'static str {
    match mode {
        ThemePreference::System => "Light or dark as your desktop is.",
        ThemePreference::Light => "Always light.",
        ThemePreference::Dark => "Always dark.",
    }
}

const FORCED: &str = "Set by HARDCOVER_THEME.";

/// The switch's label.
const LABEL: &str = "Let AI assistants use your library";

/// What turning AI assistants on allows and shares.
const PRIVACY: &str = "Assistants can read and change your library, notes and reviews, and ask \
    here before removing or deleting anything you couldn't undo. What they read goes to their \
    model provider.";

/// The switch that lets assistants skip the app's questions.
const WITHOUT_ASKING: &str = "Make changes without asking";

/// What skipping the questions means.
const WITHOUT_ASKING_HELP: &str = "Assistants don't ask here first, even to remove or delete \
    something or make a change you can't undo. Each change still shows in a notification.";

/// [`PRIVACY`] once assistants no longer ask first.
const PRIVACY_WITHOUT_ASKING: &str = "Assistants can read and change your library, notes and \
    reviews. What they read goes to their model provider.";

/// Puts `text` on the clipboard and says so.
fn copy(text: &str, said: &'static str, window: &mut Window, cx: &mut gpui_kit::App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    window.push_notification(Notification::new().message(said), cx);
}

/// Asks the workspace to sign out (after its own confirmation).
pub struct SignOutRequested;

pub struct SettingsView {
    preferences: Entity<PreferencesModel>,
    updates: Entity<UpdateModel>,
    library: Entity<LibraryModel>,
    /// Whether the app answers AI assistants, and how they start it.
    assistants: Option<Entity<McpHost>>,
    /// The command assistants start, shown read-only so it can be selected.
    command: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SignOutRequested> for SettingsView {}

impl SettingsView {
    pub fn new(library: Entity<LibraryModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let preferences = AppPreferences::global(cx).clone();
        let updates = Updates::global(cx).clone();
        let assistants = McpHost::global(cx);
        let command = cx.new(|cx| InputState::new(window, cx));
        let mut subscriptions = vec![
            cx.observe(&preferences, |_, _, cx| cx.notify()),
            cx.observe(&updates, |_, _, cx| cx.notify()),
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        if let Some(host) = &assistants {
            subscriptions.push(cx.observe_in(host, window, |this, _, window, cx| {
                this.show_command(window, cx);
                cx.notify();
            }));
        }
        let mut view = Self {
            preferences,
            updates,
            library,
            assistants,
            command,
            _subscriptions: subscriptions,
        };
        view.show_command(window, cx);
        view
    }

    /// The command assistants start, as worked out (`McpHost::command`).
    fn launch_command(&self, cx: &Context<Self>) -> Option<LaunchCommand> {
        self.assistants
            .as_ref()
            .and_then(|host| host.read(cx).command().cloned())
    }

    fn show_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self
            .launch_command(cx)
            .map(|c| c.shell())
            .unwrap_or_default();
        if self.command.read(cx).value() != shell.as_str() {
            self.command
                .update(cx, |input, cx| input.set_value(shell, window, cx));
        }
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let preferences = self.preferences.read(cx);
        let family = preferences.theme_family();
        let mode = preferences.theme();
        let model = self.preferences.clone();
        // The theme: tiles, or the forced one's name with why.
        let theme = match theme_family_override() {
            Some(forced) => setting_row(
                "Theme",
                Some(FORCED.into()),
                div().body().child(family_name(forced)),
                cx,
            ),
            None => v_flex()
                .gap_2()
                .child(div().body().child("Theme"))
                .child(ThemeTiles::new("theme", family, move |family, _, cx| {
                    model.update(cx, |p, cx| p.set_theme_family(family, cx));
                }))
                .into_any_element(),
        };
        let model = self.preferences.clone();
        let mode = match theme_override() {
            Some(forced) => setting_row(
                "Mode",
                Some(FORCED.into()),
                div().body().child(mode_name(forced)),
                cx,
            ),
            None => setting_row(
                "Mode",
                Some(mode_description(mode).into()),
                TabBar::new("theme-mode")
                    .segmented()
                    .small_control()
                    .selected_index(MODES.iter().position(|m| *m == mode).unwrap_or(0))
                    .children(MODES.map(|m| small_tab(mode_name(m))))
                    .on_click(move |ix, _, cx| {
                        let mode = MODES[*ix];
                        model.update(cx, |p, cx| p.set_theme(mode, cx));
                    }),
                cx,
            ),
        };
        section("Appearance", v_flex().gap_4().child(theme).child(mode))
    }

    fn render_updates(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let unavailable = automatic_checks_unavailable();
        let wanted = self.preferences.read(cx).automatic_update_checks();
        let preferences = self.preferences.clone();
        let switch = Switch::new("automatic-update-checks")
            .small()
            .checked(wanted && unavailable.is_none())
            .disabled(unavailable.is_some())
            .accessibility_label("Check for updates automatically")
            .on_change(move |checked, _, cx| {
                preferences.update(cx, |p, cx| p.set_automatic_update_checks(*checked, cx));
            });
        let automatic = setting_row(
            "Check for updates automatically",
            Some(
                unavailable
                    .unwrap_or("Looks for a new release on GitHub at startup and every 12 hours.")
                    .into(),
            ),
            switch,
            cx,
        );

        let model = self.updates.read(cx);
        let status: Option<SharedString> = match model.state() {
            UpdateState::Available(release) => {
                Some(format!("Version {} is available.", release.version).into())
            }
            UpdateState::Installing(release) => {
                Some(format!("Installing version {}…", release.version).into())
            }
            UpdateState::Installed(version) => {
                Some(format!("Version {version} is installed. Restart the app to use it.").into())
            }
            UpdateState::Idle | UpdateState::Checking => None,
        };
        let busy = matches!(
            model.state(),
            UpdateState::Installing(_) | UpdateState::Installed(_)
        );
        let updates = self.updates.clone();
        let check = Button::new("check-for-updates")
            .small_control()
            .label("Check now")
            .loading(matches!(model.state(), UpdateState::Checking))
            .disabled(busy)
            .on_click(move |_, _, cx| {
                updates.update(cx, |u, cx| u.check(true, cx));
            });
        let version = setting_row(
            format!("Hardcover Desktop {}", model.current()),
            status,
            check,
            cx,
        );
        section("Updates", v_flex().gap_4().child(automatic).child(version))
    }

    /// The switch that lets assistants use the library, the privacy line,
    /// and once on, the command that starts the server with its copy
    /// buttons.
    fn render_assistants(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.preferences.read(cx).ai_assistants();
        let preferences = self.preferences.clone();
        let switch = Switch::new("ai-assistants")
            .small()
            .checked(on)
            .accessibility_label(LABEL)
            .on_change(move |checked, _, cx| {
                preferences.update(cx, |p, cx| p.set_ai_assistants(*checked, cx));
            });
        let unasked = self.preferences.read(cx).ai_changes_without_asking();
        let privacy = if on && unasked {
            PRIVACY_WITHOUT_ASKING
        } else {
            PRIVACY
        };
        let row = setting_row(LABEL, Some(privacy.into()), switch, cx);
        let without_asking = on.then(|| {
            let preferences = self.preferences.clone();
            let switch = Switch::new("ai-without-asking")
                .small()
                .checked(unasked)
                .accessibility_label(WITHOUT_ASKING)
                .on_change(move |checked, _, cx| {
                    preferences.update(cx, |p, cx| p.set_ai_changes_without_asking(*checked, cx));
                });
            setting_row(WITHOUT_ASKING, Some(WITHOUT_ASKING_HELP.into()), switch, cx)
        });
        let listening = self
            .assistants
            .as_ref()
            .map(|host| host.read(cx).listening().clone());
        // Said next to the switch, as a muted sentence: why it isn't on.
        let problem: Option<SharedString> = match listening {
            Some(Listening::Failed(why)) => Some(why),
            _ => None,
        };
        let command = self.launch_command(cx).filter(|_| on);
        section(
            "AI assistants",
            v_flex()
                .gap_4()
                .child(row)
                .when_some(problem, |this, problem| {
                    this.child(div().caption(cx).child(problem))
                })
                .children(without_asking)
                .when_some(command, |this, command| {
                    this.child(self.render_command(command, cx))
                }),
        )
    }

    fn render_command(&self, command: LaunchCommand, cx: &Context<Self>) -> impl IntoElement {
        let claude = command.claude_code();
        let json = command.json();
        v_flex()
            .gap_2()
            .child(div().caption(cx).child(
                "Add this command to your assistant's MCP servers. It works while the app is open.",
            ))
            .child(
                Input::new(&self.command)
                    .raised_field(false, cx)
                    .readonly(true)
                    .w_full(),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("copy-claude-code")
                            .small_control()
                            .label("Copy for Claude Code")
                            .on_click(move |_, window, cx| {
                                copy(&claude, "Claude Code command copied", window, cx);
                            }),
                    )
                    .child(
                        Button::new("copy-mcp-json")
                            .small_control()
                            .label("Copy JSON")
                            .on_click(move |_, window, cx| {
                                copy(&json, "MCP settings copied", window, cx);
                            }),
                    ),
            )
    }

    fn render_account(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let user = self.library.read(cx).user().cloned();
        let username: SharedString = user
            .as_ref()
            .map_or_else(|| "Signed in".into(), |u| u.username.clone().into());
        let avatar = Avatar::for_user(user.as_ref(), username.clone());
        let view = cx.entity().downgrade();
        let sign_out = Button::new("sign-out")
            .small_control()
            .label("Sign out…")
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(SignOutRequested));
            });
        section(
            "Account",
            h_flex()
                .gap_3()
                .items_center()
                .child(avatar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .body_strong()
                        .truncate()
                        .child(username),
                )
                .child(sign_out),
        )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The top padding sets the first section apart from the dialog title.
        // Dialogs don't inherit the shell's family, so the roles set it.
        v_flex()
            .pt_2()
            .gap_6()
            .body()
            .child(self.render_appearance(cx))
            .child(self.render_updates(cx))
            .child(self.render_assistants(cx))
            .child(self.render_account(cx))
    }
}

/// A titled group of settings.
fn section(title: &'static str, content: impl IntoElement) -> AnyElement {
    v_flex()
        .gap_3()
        .child(div().heading().child(title))
        .child(content)
        .into_any_element()
}

/// A label with optional help text, and its control on the trailing edge.
fn setting_row(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    cx: &Context<SettingsView>,
) -> AnyElement {
    h_flex()
        .gap_4()
        .items_center()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().body().child(label.into()))
                .when_some(description, |this, description| {
                    this.child(div().caption(cx).child(description))
                }),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}
