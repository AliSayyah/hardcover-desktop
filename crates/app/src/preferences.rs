//! The user's preferences: the app-wide [`PreferencesModel`] that Settings
//! edits, and the colour scheme that follows from it.
//!
//! Preferences are read once in `main`, before the window opens, so the first
//! frame already has the right theme and size. Every later write runs in the
//! background.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Window, WindowAppearance};
use hardcover_core::Vibe;
use hardcover_core::prefs::{
    AssistantMode, AssistantSetting, Preferences, ThemeFamily, ThemePreference, VibeExclusion,
};

/// `HARDCOVER_THEME` forces the theme, the mode or both (a development aid
/// for screenshots): `light` or `dark` the mode, in the theme Settings chose;
/// `paper`, `graphite` or `hardcover` the theme, in the mode Settings chose;
/// `graphite-light`, `hardcover-dark` and so on both. Settings shows what is
/// forced as unavailable.
const THEME_ENV: &str = "HARDCOVER_THEME";

pub struct PreferencesModel {
    preferences: Preferences,
    /// `None` when there is no home directory; changes then last for this run.
    path: Option<Arc<Path>>,
    /// The newest preferences, for the background writes to pick up.
    unsaved: Arc<Mutex<Preferences>>,
    /// Held while writing: each write saves whatever is newest when it gets
    /// the lock, so the last write to finish always saves the newest.
    write_lock: Arc<Mutex<()>>,
}

/// The app-wide [`PreferencesModel`].
pub struct AppPreferences(pub Entity<PreferencesModel>);

impl Global for AppPreferences {}

impl AppPreferences {
    pub fn global(cx: &App) -> &Entity<PreferencesModel> {
        &cx.global::<Self>().0
    }
}

/// Blocking: reads the preferences file. Runs in `main` before the window opens.
pub fn load() -> (Preferences, Option<PathBuf>) {
    // A demo build keeps its choices for the run only, and answers
    // assistants unless turned off, so its `mcp` can be tried.
    if cfg!(feature = "demo") {
        let demo = Preferences {
            ai_assistants: true,
            ..Preferences::default()
        };
        return (demo, None);
    }
    match Preferences::default_path() {
        Ok(path) => (Preferences::load(&path), Some(path)),
        Err(e) => {
            eprintln!("hardcover: preferences unavailable: {e}");
            (Preferences::default(), None)
        }
    }
}

pub fn init(preferences: Preferences, path: Option<PathBuf>, cx: &mut App) {
    let model = cx.new(|_| PreferencesModel {
        unsaved: Arc::new(Mutex::new(preferences.clone())),
        preferences,
        path: path.map(Arc::from),
        write_lock: Arc::default(),
    });
    cx.set_global(AppPreferences(model));
}

impl PreferencesModel {
    pub fn theme(&self) -> ThemePreference {
        self.preferences.theme
    }

    pub fn theme_family(&self) -> ThemeFamily {
        self.preferences.theme_family
    }

    pub fn automatic_update_checks(&self) -> bool {
        self.preferences.automatic_update_checks
    }

    /// Whether AI assistants may use the library through the app
    /// (`crate::mcp`).
    pub fn ai_assistants(&self) -> bool {
        self.preferences.ai_assistants
    }

    /// Whether assistants make the changes the app would ask the reader
    /// about without asking (`crate::mcp::tools::confirm`).
    pub fn ai_changes_without_asking(&self) -> bool {
        self.preferences.ai_changes_without_asking
    }

    /// How much the assistant keyed `key` (`announce::assistant_key`) may
    /// do: its own mode, else the default the switch above sets.
    pub fn assistant_mode(&self, key: &str) -> AssistantMode {
        self.preferences.assistant_mode(key)
    }

    /// The mode of an assistant without one of its own, which "Make
    /// changes without asking" sets.
    pub fn assistant_mode_default(&self) -> AssistantMode {
        self.preferences.assistant_mode_default()
    }

    /// The assistants given a mode of their own, by key.
    pub fn assistant_settings(&self) -> &BTreeMap<String, AssistantSetting> {
        &self.preferences.ai_assistant_modes
    }

    /// Gives the assistant keyed `key`, shown as `name`, a mode of its own.
    pub fn set_assistant_mode(
        &mut self,
        key: String,
        name: String,
        mode: AssistantMode,
        cx: &mut Context<Self>,
    ) {
        self.update(cx, |p| {
            p.ai_assistant_modes
                .insert(key, AssistantSetting { name, mode });
        });
    }

    /// Takes the assistant keyed `key`'s own mode away, so it follows "Make
    /// changes without asking" again.
    pub fn clear_assistant_mode(&mut self, key: &str, cx: &mut Context<Self>) {
        self.update(cx, |p| {
            p.ai_assistant_modes.remove(key);
        });
    }

    /// The books left out of a vibe that Hardcover may still list
    /// ([`VibeExclusion`]).
    pub fn vibe_exclusions(&self) -> &[VibeExclusion] {
        &self.preferences.vibe_exclusions
    }

    /// Records a book left out of a vibe, once the write landed.
    pub fn add_vibe_exclusion(&mut self, exclusion: VibeExclusion, cx: &mut Context<Self>) {
        self.update(cx, |p| {
            p.vibe_exclusions
                .retain(|e| !(e.book == exclusion.book && e.vibe == exclusion.vibe));
            p.vibe_exclusions.push(exclusion);
        });
    }

    /// Forgets the exclusions Hardcover has caught up with: their vibe, as
    /// fetched in `vibes`, was built after them.
    pub fn settle_vibe_exclusions(&mut self, vibes: &[Vibe], cx: &mut Context<Self>) {
        self.update(cx, |p| {
            p.vibe_exclusions
                .retain(|e| !vibes.iter().any(|v| e.is_settled(v)));
        });
    }

    pub fn set_theme(&mut self, theme: ThemePreference, cx: &mut Context<Self>) {
        self.update(cx, |p| p.theme = theme);
    }

    pub fn set_theme_family(&mut self, family: ThemeFamily, cx: &mut Context<Self>) {
        self.update(cx, |p| p.theme_family = family);
    }

    pub fn set_automatic_update_checks(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.update(cx, |p| p.automatic_update_checks = enabled);
    }

    pub fn set_ai_assistants(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.update(cx, |p| p.ai_assistants = enabled);
    }

    pub fn set_ai_changes_without_asking(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.update(cx, |p| p.ai_changes_without_asking = enabled);
    }

    fn update(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Preferences)) {
        let before = self.preferences.clone();
        change(&mut self.preferences);
        if self.preferences == before {
            return;
        }
        cx.notify();
        let Some(path) = self.path.clone() else {
            return;
        };
        *lock(&self.unsaved) = self.preferences.clone();
        let unsaved = self.unsaved.clone();
        let write_lock = self.write_lock.clone();
        // Interactive: behind stalled network calls it could be lost on quit.
        crate::io::spawn(crate::io::Priority::Interactive, move || {
            let _writing = lock(&write_lock);
            let preferences = lock(&unsaved).clone();
            if let Err(e) = preferences.save(&path) {
                eprintln!("hardcover: could not save preferences: {e}");
            }
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What `HARDCOVER_THEME` forces: a mode, a theme, or both.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Forced {
    mode: Option<ThemePreference>,
    family: Option<ThemeFamily>,
}

fn forced() -> Forced {
    parse_override(std::env::var(THEME_ENV).ok().as_deref()).unwrap_or_default()
}

/// The mode forced by `HARDCOVER_THEME`, if any.
pub fn theme_override() -> Option<ThemePreference> {
    forced().mode
}

/// The theme forced by `HARDCOVER_THEME`, if any.
pub fn theme_family_override() -> Option<ThemeFamily> {
    forced().family
}

/// `HARDCOVER_THEME`'s value: `[<theme>-]<mode>` or `<theme>`. Anything else
/// forces nothing.
fn parse_override(value: Option<&str>) -> Option<Forced> {
    let mode = |m: &str| match m {
        "light" => Some(ThemePreference::Light),
        "dark" => Some(ThemePreference::Dark),
        _ => None,
    };
    let family = |f: &str| match f {
        "paper" => Some(ThemeFamily::Paper),
        "graphite" => Some(ThemeFamily::Graphite),
        "hardcover" => Some(ThemeFamily::Hardcover),
        _ => None,
    };
    let value = value?;
    if let Some((f, m)) = value.split_once('-') {
        return Some(Forced {
            mode: Some(mode(m)?),
            family: Some(family(f)?),
        });
    }
    mode(value)
        .map(|mode| Forced {
            mode: Some(mode),
            family: None,
        })
        .or_else(|| {
            family(value).map(|family| Forced {
                mode: None,
                family: Some(family),
            })
        })
}

/// The theme to use: `HARDCOVER_THEME`'s, else the preference's. `main`
/// reads it from the preferences it loaded, before the model exists.
pub fn theme_family_for(preferences: &Preferences) -> ThemeFamily {
    theme_family_override().unwrap_or(preferences.theme_family)
}

/// The light or dark mode for `preference` when the desktop looks like `system`.
pub fn theme_mode(preference: ThemePreference, system: WindowAppearance) -> ThemeMode {
    match preference {
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::System => match system {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        },
    }
}

/// Applies the theme to every window: `HARDCOVER_THEME`, else the preference.
pub fn apply_theme(window: &mut Window, cx: &mut App) {
    let preferences = AppPreferences::global(cx).read(cx);
    let preference = theme_override().unwrap_or_else(|| preferences.theme());
    let family = theme_family_override().unwrap_or_else(|| preferences.theme_family());
    // Redraws only when it changes the theme.
    crate::design::theme::set_theme_family(family, Some(window), cx);
    let mode = theme_mode(preference, window.appearance());
    // Theme::change refreshes every window even when nothing changes.
    if cx.try_global::<Theme>().map(|theme| theme.mode) != Some(mode) {
        Theme::change(mode, Some(window), cx);
    }
}

/// Applies the theme now, and again whenever the desktop's appearance or the
/// preference changes.
pub fn follow_theme(window: &mut Window, cx: &mut App) {
    apply_theme(window, cx);
    window.observe_window_appearance(apply_theme).detach();
    let preferences = AppPreferences::global(cx).clone();
    window
        .observe(&preferences, cx, |_, window, cx| apply_theme(window, cx))
        .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_choice_ignores_the_desktop() {
        for system in [WindowAppearance::Light, WindowAppearance::Dark] {
            assert_eq!(theme_mode(ThemePreference::Light, system), ThemeMode::Light);
            assert_eq!(theme_mode(ThemePreference::Dark, system), ThemeMode::Dark);
        }
    }

    #[test]
    fn the_override_names_a_mode_a_theme_or_both() {
        let forced = |mode, family| Some(Forced { mode, family });
        assert_eq!(parse_override(None), None);
        for nothing in ["sepia", "lamplight", "paper-sepia", "oled-dark", "-dark"] {
            assert_eq!(parse_override(Some(nothing)), None, "{nothing}");
        }
        assert_eq!(
            parse_override(Some("light")),
            forced(Some(ThemePreference::Light), None)
        );
        assert_eq!(
            parse_override(Some("dark")),
            forced(Some(ThemePreference::Dark), None)
        );
        assert_eq!(
            parse_override(Some("graphite")),
            forced(None, Some(ThemeFamily::Graphite))
        );
        assert_eq!(
            parse_override(Some("hardcover-light")),
            forced(Some(ThemePreference::Light), Some(ThemeFamily::Hardcover))
        );
        assert_eq!(
            parse_override(Some("paper-dark")),
            forced(Some(ThemePreference::Dark), Some(ThemeFamily::Paper))
        );
    }

    #[test]
    fn system_follows_the_desktop() {
        assert_eq!(
            theme_mode(ThemePreference::System, WindowAppearance::Dark),
            ThemeMode::Dark
        );
        assert_eq!(
            theme_mode(ThemePreference::System, WindowAppearance::VibrantLight),
            ThemeMode::Light
        );
    }
}
