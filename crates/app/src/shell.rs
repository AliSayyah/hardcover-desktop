//! The window's content: the sign-in screen or the workspace (sidebar plus the
//! current destination).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariant};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::{
    Action, Anchor, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, Modifiers, ModifiersChangedEvent,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use hardcover_core::auth::scopes::{READ_CATALOG, READ_SOCIAL};
use hardcover_core::store::LibraryCache;
use hardcover_core::{ListId, ReadingStatus};

use crate::about::open_about;
use crate::app_state::{CoverService, Startup, startup};
use crate::book::detail_view::{BookDetailView, Subject};
use crate::catalog::author_view::AuthorView;
use crate::catalog::discover_view::DiscoverView;
use crate::catalog::navigation::{self, NavigationEvent, Navigator, Page, PageStack};
use crate::catalog::series_view::SeriesView;
use crate::catalog::tag_view::TagView;
use crate::catalog::trending_view::TrendingView;
use crate::design::type_roles::Family;
use crate::design::{TypeRoles as _, colors, size};
use crate::format::{SIDEBAR_SHELVES, count_text, relative_time, status_label};
use crate::goals::model::GoalsModel;
use crate::goals::sidebar::GoalsSection;
use crate::home::home_view::HomeView;
use crate::home::recent_model::RecentProgressModel;
use crate::io::{self, Priority};
use crate::library::library_view::LibraryView;
use crate::library::model::{LibraryModel, SyncStatus};
use crate::library::shelf_tags::ShelfTagsModel;
use crate::lists::list_view::ListView;
use crate::lists::model::{ListsEvent, ListsModel};
use crate::lists::sidebar::lists_section;
use crate::mcp::activity::ActivityModel;
use crate::mcp::activity::view::{self as activity_view, ActivityView};
use crate::mcp::tools::proposals::model::ProposalsModel;
use crate::mcp::tools::proposals::view::ProposalView;
use crate::picks::{PicksModel, PicksView};
use crate::resource::{self, Catalog};
use crate::search::search_view::SearchView;
use crate::series::add_view::AddSeriesView;
use crate::series::follows::FollowsModel;
use crate::series::model::SeriesModel;
use crate::series::tracker_view::SeriesTrackerView;
use crate::session::{self, SessionScope};
use crate::settings_view::{ActivityRequested, SettingsView, SignOutRequested};
use crate::sidebar_keys::SidebarKeys;
use crate::sign_in::reauthorize::{Reauthorize, Reauthorized};
use crate::sign_in::sign_in_view::{SignInView, SignedIn};
use crate::stats::stats_view::StatsView;
use crate::ui::focus::{remember_focus, return_focus};
use crate::ui::kit::SmallControl as _;
use crate::ui::kit::{gutter_scrollbar, open_alert_dialog, open_alert_dialog_on_result};
use crate::ui::reveal::RevealScroll as _;
use crate::ui::{
    AccountRow, Avatar, BackTo, ExternalLink, NavRow, ObjectBar, back_label, brand_row,
    sidebar_label, tools_of,
};
use crate::upcoming::model::UpcomingModel;
use crate::upcoming::upcoming_view::UpcomingView;
use crate::update::{UpdateEvent, UpdateModel, UpdateState, Updates};
use crate::vibes::model::VibesModel;
use crate::vibes::vibe_view::VibeView;
use crate::{
    FocusSearch, GoBack, OpenSettings, Refresh, ShowAbout, ShowCurrentlyReading, ShowDidNotFinish,
    ShowDiscover, ShowHome, ShowIgnored, ShowPaused, ShowRead, ShowSeries, ShowStats,
    ShowWantToRead,
};

/// Key context of a catalogue page, where Escape goes back.
pub const PAGE_CONTEXT: &str = "CatalogPage";

/// How long Ctrl must be held before the sidebar shows its shortcuts, so a
/// quick Ctrl+1 doesn't flash them.
const KEY_HINT_DELAY: Duration = Duration::from_millis(500);

// ----- top level -----

enum Screen {
    Starting,
    SignIn(Entity<SignInView>),
    Workspace(Entity<Workspace>),
}

/// Owns the screen for the current sign-in state.
pub struct Shell {
    screen: Screen,
    cache: Option<Arc<LibraryCache>>,
    subscription: Option<Subscription>,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The user waits on it, so it goes ahead of anything else.
        let started = io::run(Priority::Interactive, || (startup(), CoverService::open()));
        cx.spawn_in(window, async move |this, cx| {
            let Some((startup, covers)) = started.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                cx.set_global(covers);
                match startup {
                    Startup::SignedIn {
                        client,
                        session,
                        cache,
                        scopes,
                    } => {
                        this.cache.clone_from(&cache);
                        let session = SessionScope::new(client, session, cache, scopes);
                        this.enter_workspace(session, window, cx);
                    }
                    Startup::SignedOut { cache } => {
                        this.cache = cache;
                        this.show_sign_in(false, window, cx);
                    }
                    Startup::KeyringUnavailable { cache } => {
                        this.cache = cache;
                        this.show_sign_in(true, window, cx);
                    }
                }
            });
        })
        .detach();
        Self {
            screen: Screen::Starting,
            cache: None,
            subscription: None,
        }
    }

    /// Signs in: the session lives as long as the workspace built for it.
    fn enter_workspace(
        &mut self,
        session: SessionScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        session.install(cx);
        let workspace = cx.new(|cx| Workspace::new(session, window, cx));
        self.subscription = Some(cx.subscribe_in(
            &workspace,
            window,
            |this, _, _: &SignedOut, window, cx| this.show_sign_in(false, window, cx),
        ));
        workspace.update(cx, |w, cx| w.focus_initial(window, cx));
        self.screen = Screen::Workspace(workspace);
        cx.notify();
    }

    /// The sign-in screen; with `keyring_unavailable`, the keyring couldn't
    /// be read at startup and the screen offers to try again.
    fn show_sign_in(
        &mut self,
        keyring_unavailable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        SessionScope::uninstall(cx);
        LibraryModel::release(cx);
        ListsModel::release(cx);
        GoalsModel::release(cx);
        RecentProgressModel::release(cx);
        VibesModel::release(cx);
        FollowsModel::release(cx);
        PicksModel::release(cx);
        Catalog::release(cx);
        let sign_in = cx.new(|cx| {
            if keyring_unavailable {
                SignInView::keyring_unavailable(window, cx)
            } else {
                SignInView::new(window, cx)
            }
        });
        self.subscription =
            Some(
                cx.subscribe_in(&sign_in, window, |this, _, event: &SignedIn, window, cx| {
                    let session = SessionScope::new(
                        event.client.clone(),
                        Some(event.session.clone()),
                        this.cache.clone(),
                        event.scopes.clone(),
                    );
                    this.enter_workspace(session, window, cx);
                }),
            );
        sign_in.update(cx, |view, cx| view.focus(window, cx));
        self.screen = Screen::SignIn(sign_in);
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            // Inter over Vazirmatn for everything inside; dialogs and
            // popovers are outside, see `bidi::WrappingText`.
            .type_family(Family::Sans)
            .size_full()
            .bg(colors(cx).bg)
            .text_color(colors(cx).fg)
            .map(|this| match &self.screen {
                Screen::Starting => this,
                Screen::SignIn(view) => this.child(view.clone()),
                Screen::Workspace(view) => this.child(view.clone()),
            })
    }
}

/// Brings the app's window forward. On Wayland the compositor decides:
/// without a recent input event in this app it may only mark the window as
/// wanting attention.
pub fn raise_window(cx: &mut App) {
    if let Some(window) = cx.windows().into_iter().next() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

// ----- workspace -----

/// Where the workspace's main area points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Shown at launch.
    Home,
    Search,
    Discover,
    /// Every series the reader has started.
    Series,
    Stats,
    Shelf(ReadingStatus),
    List(ListId),
}

/// Emitted after signing out.
pub struct SignedOut;

pub struct Workspace {
    /// The sign-in this workspace serves; ended first thing on signing out.
    session: SessionScope,
    focus_handle: FocusHandle,
    model: Entity<LibraryModel>,
    destination: Destination,
    home: Entity<HomeView>,
    library: Entity<LibraryView>,
    search: Entity<SearchView>,
    discover: Entity<DiscoverView>,
    stats: Entity<StatsView>,
    /// Catalogue pages opened from the destination; the top one is shown.
    pages: PageStack,
    series_page: Entity<SeriesView>,
    author_page: Entity<AuthorView>,
    book_page: Entity<BookDetailView>,
    page_focus: FocusHandle,
    /// Asks a session that lacks scopes to sign in again.
    reauthorize: Entity<Reauthorize>,
    goals: Entity<GoalsModel>,
    /// The progress updates behind the pace (Home, the book page).
    recent: Entity<RecentProgressModel>,
    goals_section: Entity<GoalsSection>,
    /// The sidebar's destinations, which scroll between the brand and the
    /// account; a row that gains focus scrolls into view in it.
    sidebar_scroll: ScrollHandle,
    /// The destinations' keys: one Tab stop, the arrows inside.
    sidebar_keys: Entity<SidebarKeys>,
    /// The account row's focus: where the account menu, and the dialogs it
    /// opens, give focus back.
    account_focus: FocusHandle,
    lists: Entity<ListsModel>,
    list_page: Entity<ListView>,
    upcoming: Entity<UpcomingModel>,
    upcoming_page: Entity<UpcomingView>,
    vibes: Entity<VibesModel>,
    vibe_page: Entity<VibeView>,
    tag_page: Entity<TagView>,
    trending_page: Entity<TrendingView>,
    /// The assistants' pages (`show_books`), owned here and found through
    /// their global, and the view that shows one.
    _picks: Entity<PicksModel>,
    picks_page: Entity<PicksView>,
    series: Entity<SeriesModel>,
    shelf_tags: Entity<ShelfTagsModel>,
    series_view: Entity<SeriesTrackerView>,
    follows: Entity<FollowsModel>,
    add_series_page: Entity<AddSeriesView>,
    /// The assistants' proposals of this run, and their page.
    _proposals: Entity<ProposalsModel>,
    /// What assistants did, for the Activity page and Settings.
    activity: Entity<ActivityModel>,
    proposal_page: Entity<ProposalView>,
    activity_page: Entity<ActivityView>,
    signing_out: bool,
    /// Whether the sidebar shows its keyboard shortcuts: only while Ctrl is
    /// held, so the rest of the time the rows stay clean.
    key_hints: bool,
    /// Shows the hints once Ctrl has been held for [`KEY_HINT_DELAY`].
    key_hint_delay: Option<Task<()>>,
    /// The open Settings dialog's requests: sign out, show the activity.
    settings_subscription: Vec<Subscription>,
    /// Re-renders periodically so "Updated 5 min ago" stays true, and so a
    /// window left open across midnight moves every view to the new day
    /// (`dates`).
    _clock: Task<()>,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<SignedOut> for Workspace {}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Workspace {
    fn new(session: SessionScope, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = cx.new(|_| LibraryModel::new(session.clone()));
        LibraryModel::install(&model, cx);
        // Before the views: they find the catalogue and the lists through
        // their globals.
        Catalog::init(&session, cx);
        let lists = ListsModel::init(session.clone(), &model, cx);
        let vibes = VibesModel::init(session.clone(), &model, cx);
        let follows = FollowsModel::init(session.clone(), &model, cx);
        let recent = RecentProgressModel::init(session.clone(), &model, cx);
        let vibe_page = cx.new(|cx| VibeView::new(model.clone(), window, cx));
        let tag_page = cx.new(|cx| TagView::new(model.clone(), window, cx));
        let trending_page = cx.new(|cx| TrendingView::new(&model, window, cx));
        let picks = PicksModel::init(cx);
        let picks_page = cx.new(|cx| PicksView::new(&model, window, cx));
        let list_page = cx.new(|cx| ListView::new(lists.clone(), model.clone(), window, cx));
        let shelf_tags = cx.new(|cx| ShelfTagsModel::new(session.clone(), model.clone(), cx));
        let library = cx.new(|cx| LibraryView::new(model.clone(), shelf_tags.clone(), window, cx));
        let search = cx.new(|cx| SearchView::new(&model, window, cx));
        let discover = cx.new(|cx| DiscoverView::new(&model, window, cx));
        let author_page = cx.new(|cx| AuthorView::new(model.clone(), window, cx));
        let book_page = cx.new(|cx| {
            let mut page = BookDetailView::new(model.clone(), window, cx);
            page.set_tools_in_bar(true);
            page
        });
        let navigator = Navigator::init(cx);
        let reauthorize = cx.new(|_| Reauthorize::new(session.clone(), model.clone()));
        let goals = cx.new(|cx| GoalsModel::new(session.clone(), &model, cx));
        let stats = cx
            .new(|cx| StatsView::new(model.clone(), goals.clone(), shelf_tags.clone(), window, cx));
        let sidebar_scroll = ScrollHandle::new();
        let sidebar_keys = cx.new(|cx| SidebarKeys::new(window, cx));
        let goals_section = cx.new(|cx| GoalsSection::new(goals.clone(), model.clone(), cx));
        let upcoming =
            cx.new(|cx| UpcomingModel::new(session.clone(), model.clone(), follows.clone(), cx));
        let upcoming_page = cx.new(|cx| UpcomingView::new(upcoming.clone(), model.clone(), cx));
        let series_page = cx.new(|cx| {
            SeriesView::new(model.clone(), follows.clone(), upcoming.clone(), window, cx)
        });
        let home = cx.new(|cx| {
            HomeView::new(
                model.clone(),
                goals.clone(),
                upcoming.clone(),
                follows.clone(),
                recent.clone(),
                window,
                cx,
            )
        });
        let series = cx.new(|cx| {
            SeriesModel::new(
                session.clone(),
                model.clone(),
                upcoming.clone(),
                follows.clone(),
                cx,
            )
        });
        let series_view = cx.new(|cx| {
            SeriesTrackerView::new(
                series.clone(),
                model.clone(),
                &upcoming,
                follows.clone(),
                window,
                cx,
            )
        });
        let add_series_page =
            cx.new(|cx| AddSeriesView::new(model.clone(), follows.clone(), window, cx));
        let proposals = ProposalsModel::init(session.clone(), &model, cx);
        let activity = ActivityModel::init(session.clone(), &model, cx);
        let activity_page = cx.new(|cx| ActivityView::new(activity.clone(), &model, window, cx));
        let proposal_page = cx.new(|cx| ProposalView::new(proposals.clone(), &model, window, cx));
        // For the assistants' calls, which have no view to hand them over.
        GoalsModel::install(&goals, cx);
        UpcomingModel::install(&upcoming, cx);
        SeriesModel::install(&series, cx);
        ShelfTagsModel::install(&shelf_tags, cx);
        model.update(cx, LibraryModel::start);
        lists.update(cx, ListsModel::load);
        vibes.update(cx, VibesModel::load);
        // The Series page, Up next and Coming soon wait on the follows.
        follows.update(cx, FollowsModel::load);
        // Views read today as they render. The cached ones (the book view,
        // Home, Stats, Series) draw again only when they change, so a new
        // day refreshes the whole window, and every tick draws Home, whose
        // greeting reads the time.
        let clock = cx.spawn_in(window, async move |this, cx| {
            let mut day = crate::dates::today();
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                let ticked = this.update_in(cx, |this, window, cx| {
                    let today = crate::dates::today();
                    if today != day {
                        day = today;
                        window.refresh();
                    }
                    // Home's greeting follows the time of day.
                    this.home.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
                if ticked.is_err() {
                    break;
                }
            }
        });
        let mut workspace = Self {
            session,
            focus_handle: cx.focus_handle(),
            model,
            destination: Destination::Home,
            home,
            library,
            search,
            discover,
            stats,
            pages: PageStack::default(),
            series_page,
            author_page,
            book_page,
            page_focus: cx.focus_handle(),
            reauthorize,
            goals,
            recent,
            goals_section,
            sidebar_scroll,
            sidebar_keys,
            account_focus: cx.focus_handle().tab_stop(true),
            lists,
            list_page,
            upcoming,
            upcoming_page,
            vibes,
            vibe_page,
            tag_page,
            trending_page,
            _picks: picks,
            picks_page,
            series,
            shelf_tags,
            series_view,
            follows,
            add_series_page,
            _proposals: proposals,
            activity,
            proposal_page,
            activity_page,
            signing_out: false,
            key_hints: false,
            key_hint_delay: None,
            settings_subscription: Vec::new(),
            _clock: clock,
            subscriptions: Vec::new(),
        };
        workspace.subscribe(&navigator, window, cx);
        workspace
    }

    fn subscribe(
        &mut self,
        navigator: &Entity<Navigator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let updates = Updates::global(cx).clone();
        let mut syncing = false;
        self.subscriptions = vec![
            cx.observe(&self.model, move |this, model, cx| {
                // A sync that ended made the own reviews stale: the one shown
                // is fetched again, the hidden ones when next shown.
                let now = *model.read(cx).sync_status() == SyncStatus::Syncing;
                if std::mem::replace(&mut syncing, now) && !now {
                    this.revalidate_visible(false, cx);
                }
                cx.notify();
            }),
            // Coming back to the window catches up with changes made on the
            // website or another device, once the last sync is old enough.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    // Back from reading: a write is likely, and a new
                    // connection takes over a second on some networks.
                    if let Some(session) = SessionScope::current(cx) {
                        session.warm_up();
                    }
                    this.model.update(cx, LibraryModel::sync_if_stale);
                    this.recent.update(cx, RecentProgressModel::revalidate);
                    this.revalidate_visible(false, cx);
                }
            }),
            cx.observe(&updates, |_, _, cx| cx.notify()),
            cx.observe(&self.reauthorize, |_, _, cx| cx.notify()),
            cx.observe(&self.goals, |_, _, cx| cx.notify()),
            // The sidebar counts the series followed and not finished.
            cx.observe(&self.series, |_, _, cx| cx.notify()),
            // A list shown that is gone after a reload, or no longer
            // readable, hands over to a shelf.
            cx.observe_in(&self.lists, window, |this, lists, window, cx| {
                if let Destination::List(id) = this.destination
                    && lists.read(cx).is_gone(id)
                {
                    this.show_shelf(ReadingStatus::CurrentlyReading, window, cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(
                &self.lists,
                window,
                |this, _, event: &ListsEvent, window, cx| {
                    if let ListsEvent::Deleted(id) = event
                        && this.destination == Destination::List(*id)
                    {
                        this.show_shelf(ReadingStatus::CurrentlyReading, window, cx);
                    }
                },
            ),
            cx.subscribe(&self.reauthorize, |this, _, event: &Reauthorized, cx| {
                this.on_reauthorized(event, cx);
            }),
            cx.subscribe_in(&updates, window, |_, _, event, window, cx| {
                Self::on_update_event(event, window, cx);
            }),
            // A dialog or menu closing can drop focus (its trigger may be gone,
            // e.g. after removing a book). Keyboard shortcuts need a focused
            // element, so return to the current destination.
            cx.on_focus_lost(window, |this, window, cx| {
                this.focus_destination(window, cx);
            }),
            cx.subscribe_in(
                navigator,
                window,
                |this, _, event: &NavigationEvent, window, cx| match event {
                    NavigationEvent::Open(page) => this.open_page(page.clone(), window, cx),
                    NavigationEvent::Replace(page) => this.replace_page(page.clone(), cx),
                    NavigationEvent::List(id) => this.show(Destination::List(*id), window, cx),
                    NavigationEvent::Shelf(status, pick) => {
                        this.show(Destination::Shelf(*status), window, cx);
                        this.library
                            .update(cx, |l, cx| l.set_pick(pick.clone(), window, cx));
                    }
                },
            ),
        ];
    }

    /// At launch focus sits on the workspace itself, ahead of the sidebar, so
    /// Tab walks the window in its visual order: the sidebar, then Home.
    /// Home binds no keys of its own, so nothing waits on its focus.
    fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    /// Focuses the current destination's primary control.
    fn focus_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pages.current().is_some() {
            self.focus_page(window, cx);
            return;
        }
        match self.destination {
            Destination::Home => self.home.update(cx, |h, cx| h.focus(window, cx)),
            Destination::Search => self.search.update(cx, |s, cx| s.focus_input(window, cx)),
            Destination::Discover => self.discover.update(cx, |d, cx| d.focus(window, cx)),
            Destination::Series => self.series_view.update(cx, |s, cx| s.focus(window, cx)),
            Destination::Stats => self.stats.update(cx, |s, cx| s.focus(window, cx)),
            Destination::Shelf(_) => self.library.update(cx, |l, cx| l.focus_list(window, cx)),
            Destination::List(_) => self.list_page.update(cx, |l, cx| l.focus(window, cx)),
        }
    }

    fn show(&mut self, destination: Destination, window: &mut Window, cx: &mut Context<Self>) {
        // A sidebar destination starts a new history.
        self.pages.clear();
        self.destination = destination;
        match destination {
            Destination::Home => self.home.update(cx, |h, cx| {
                h.opened(cx);
                h.focus(window, cx);
            }),
            Destination::Search => self.search.update(cx, |s, cx| s.focus_input(window, cx)),
            Destination::Discover => self.discover.update(cx, |d, cx| {
                d.show(window, cx);
                d.focus(window, cx);
            }),
            Destination::Series => self.series_view.update(cx, |s, cx| s.focus(window, cx)),
            Destination::Stats => self.stats.update(cx, |s, cx| {
                s.show(cx);
                s.focus(window, cx);
            }),
            Destination::Shelf(status) => {
                self.library
                    .update(cx, |l, cx| l.show_shelf(status, window, cx));
                self.library.update(cx, |l, cx| l.focus_list(window, cx));
            }
            Destination::List(id) => {
                self.list_page.update(cx, |l, cx| {
                    l.show(id, window, cx);
                    l.focus(window, cx);
                });
            }
        }
        self.revalidate_visible(true, cx);
        cx.notify();
    }

    /// Asks the views on screen to fetch again what they show that is stale
    /// ([`crate::resource`]): the top page (and its book pane), else the
    /// destination's catalogue content. Views can't tell whether they are
    /// shown, so only these are asked, on Refresh, when the window becomes
    /// active, when a sync ends (it makes the reader's own reviews stale),
    /// and when a page or destination is shown again (`shown_again`).
    fn revalidate_visible(&mut self, shown_again: bool, cx: &mut Context<Self>) {
        match self.pages.current() {
            Some(Page::Series(_)) => self
                .series_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            Some(Page::Author(_)) => self
                .author_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            Some(Page::Book(_)) => self
                .book_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            // Follows the library and the upcoming books.
            Some(Page::Upcoming | Page::Proposal(_) | Page::AssistantActivity) => {}
            Some(Page::AddSeries) => self.follows.update(cx, |f, cx| {
                f.request(crate::catalog::book_list::demand(shown_again), cx);
            }),
            Some(Page::Vibe(_)) => self
                .vibe_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            Some(Page::Tag { .. }) => self
                .tag_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            Some(Page::Trending(_)) => self
                .trending_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            Some(Page::Picks(_)) => self
                .picks_page
                .update(cx, |p, cx| p.revalidate(shown_again, cx)),
            None => match self.destination {
                Destination::Search => self
                    .search
                    .update(cx, |s, cx| s.revalidate(shown_again, cx)),
                Destination::Discover => self
                    .discover
                    .update(cx, |d, cx| d.revalidate(shown_again, cx)),
                Destination::Shelf(_) => self
                    .library
                    .update(cx, |l, cx| l.revalidate(shown_again, cx)),
                Destination::List(_) => self
                    .list_page
                    .update(cx, |l, cx| l.revalidate(shown_again, cx)),
                // The follows change on hardcover.app too.
                Destination::Home => self.follows.update(cx, |f, cx| {
                    f.request(crate::catalog::book_list::demand(shown_again), cx);
                }),
                Destination::Series => self
                    .series
                    .update(cx, |s, cx| s.revalidate(shown_again, cx)),
                // Worked out from the library, but for the genres and moods.
                Destination::Stats => self.stats.update(cx, |s, cx| s.revalidate(shown_again, cx)),
            },
        }
    }

    // ----- catalogue pages -----

    fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let from = remember_focus(window, cx);
        let add_series = page == Page::AddSeries;
        if self.pages.push(page, from) {
            // Opened, not come back to: the rows followed last time go.
            if add_series {
                self.add_series_page
                    .update(cx, |p, cx| p.opened(window, cx));
            }
            self.show_page(window, cx);
        }
    }

    /// The page shown changed in place (a tag's page narrowed): it stays
    /// in the history as it is now, for Back, and nothing else moves.
    fn replace_page(&mut self, page: Page, cx: &mut Context<Self>) {
        let same = self.pages.current().is_some_and(|p| p.same_target(&page));
        if same && self.pages.replace_current(page) {
            cx.notify();
        }
    }

    /// Back to the previous page, or to the destination after the first one,
    /// with focus on the control that opened the page left; on the page's or
    /// the destination's own focus if that control is gone.
    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(opener) = self.pages.pop() else {
            return;
        };
        if self.pages.current().is_some() {
            self.show_page(window, cx);
        } else {
            self.revalidate_visible(true, cx);
            self.focus_destination(window, cx);
            cx.notify();
        }
        if let Some(opener) = opener {
            return_focus(opener, window, cx);
        }
    }

    fn show_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pages.current().cloned() {
            Some(Page::Series(id)) => self.series_page.update(cx, |p, cx| p.show(id, window, cx)),
            Some(Page::Author(id)) => self.author_page.update(cx, |p, cx| p.show(id, window, cx)),
            Some(Page::Book(book)) => {
                // Opened from a vibe's page: its "more" menu offers "Never
                // recommend…".
                let from_vibe = match self.pages.previous() {
                    Some(Page::Vibe(id)) => Some(*id),
                    _ => None,
                };
                self.book_page.update(cx, |p, cx| {
                    p.set_from_vibe(from_vibe, cx);
                    p.set_subject(Some(Subject::Book(book)), window, cx);
                });
            }
            Some(Page::Upcoming) => {}
            Some(Page::AddSeries) => {}
            Some(Page::Proposal(id)) => self
                .proposal_page
                .update(cx, |p, cx| p.show(id, window, cx)),
            Some(Page::AssistantActivity) => {
                self.activity_page.update(cx, |p, cx| p.show(window, cx))
            }
            Some(Page::Vibe(id)) => self.vibe_page.update(cx, |p, cx| p.show(id, window, cx)),
            Some(Page::Tag { tag, within }) => self
                .tag_page
                .update(cx, |p, cx| p.show(tag, within, window, cx)),
            Some(Page::Trending(period)) => self
                .trending_page
                .update(cx, |p, cx| p.show(period, window, cx)),
            Some(Page::Picks(id)) => self.picks_page.update(cx, |p, cx| p.show(id, window, cx)),
            None => return,
        }
        self.revalidate_visible(true, cx);
        self.focus_page(window, cx);
        cx.notify();
    }

    /// The page's book list, or the page itself for a book.
    fn focus_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pages.current() {
            Some(Page::Series(_)) => {
                let fallback = self.page_focus.clone();
                self.series_page
                    .update(cx, |p, cx| p.focus(&fallback, window, cx));
            }
            Some(Page::Author(_)) => {
                let fallback = self.page_focus.clone();
                self.author_page
                    .update(cx, |p, cx| p.focus(&fallback, window, cx));
            }
            Some(Page::Vibe(_)) => self.vibe_page.update(cx, |p, cx| p.focus(window, cx)),
            Some(Page::Tag { .. }) => {
                let fallback = self.page_focus.clone();
                self.tag_page
                    .update(cx, |p, cx| p.focus(&fallback, window, cx));
            }
            Some(Page::Trending(_)) => {
                let fallback = self.page_focus.clone();
                self.trending_page
                    .update(cx, |p, cx| p.focus(&fallback, window, cx));
            }
            Some(Page::Picks(_)) => {
                let fallback = self.page_focus.clone();
                self.picks_page
                    .update(cx, |p, cx| p.focus(&fallback, window, cx));
            }
            Some(Page::AddSeries) => self.add_series_page.update(cx, |p, cx| p.focus(window, cx)),
            Some(Page::Proposal(_)) => self.proposal_page.update(cx, |p, cx| p.focus(window, cx)),
            Some(Page::AssistantActivity) => {
                self.activity_page.update(cx, |p, cx| p.focus(window, cx));
            }
            Some(Page::Book(_) | Page::Upcoming) => window.focus(&self.page_focus, cx),
            None => {}
        }
    }

    /// The page over the destination, under its object bar: Back, and the
    /// page's own tools (a book's).
    fn render_page(
        &mut self,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let content: AnyElement = match page {
            Page::Series(_) => self.series_page.clone().into_any_element(),
            Page::Author(_) => self.author_page.clone().into_any_element(),
            Page::Book(_) => BookDetailView::embedded(&self.book_page),
            Page::Upcoming => self.upcoming_page.clone().into_any_element(),
            Page::AddSeries => self.add_series_page.clone().into_any_element(),
            Page::Proposal(_) => self.proposal_page.clone().into_any_element(),
            Page::AssistantActivity => self.activity_page.clone().into_any_element(),
            Page::Vibe(_) => self.vibe_page.clone().into_any_element(),
            Page::Tag { .. } => self.tag_page.clone().into_any_element(),
            Page::Trending(_) => self.trending_page.clone().into_any_element(),
            Page::Picks(_) => self.picks_page.clone().into_any_element(),
        };
        let tools = match page {
            Page::Book(_) => tools_of(&self.book_page, window, cx),
            _ => Vec::new(),
        };
        v_flex()
            .id("catalog-page")
            .key_context(PAGE_CONTEXT)
            .track_focus(&self.page_focus)
            .size_full()
            .child(
                ObjectBar::new()
                    .hairline(true)
                    .back(
                        self.back_label(cx),
                        cx.listener(|this, _, window, cx| this.go_back(window, cx)),
                    )
                    .tools(tools),
            )
            .child(div().flex_1().min_h_0().child(content))
    }

    /// Where Back goes: the page under this one, or the destination.
    fn back_label(&self, cx: &App) -> SharedString {
        let destination = match self.destination {
            Destination::Home => SharedString::new_static("Home"),
            Destination::Search => SharedString::new_static("Search"),
            Destination::Discover => SharedString::new_static("Discover"),
            Destination::Series => SharedString::new_static("Series"),
            Destination::Stats => SharedString::new_static("Stats"),
            Destination::Shelf(status) => SharedString::new_static(status_label(status)),
            Destination::List(id) => self.lists.read(cx).list(id).map_or_else(
                || SharedString::new_static("Back"),
                |list| SharedString::from(list.name.clone()),
            ),
        };
        // A name only the page's own view knows.
        let named = match self.pages.previous() {
            Some(Page::Vibe(id)) => self.vibe_page.read(cx).name(*id, cx),
            Some(Page::Picks(id)) => PicksView::title(*id, cx),
            _ => None,
        };
        let proposal_title = match self.pages.previous() {
            Some(Page::Proposal(id)) => self.proposal_page.read(cx).title(id, cx),
            _ => None,
        };
        let previous = self.pages.previous().map(|page| match page {
            Page::Book(book) => BackTo::Named(&book.title),
            Page::Upcoming => BackTo::Named("Coming soon"),
            Page::AddSeries => BackTo::Named("Add series"),
            Page::Proposal(_) => proposal_title
                .as_deref()
                .map_or(BackTo::Unnamed, BackTo::Named),
            Page::Series(id) => self
                .series_page
                .read(cx)
                .name(*id, cx)
                .map_or(BackTo::Unnamed, BackTo::Named),
            Page::Author(id) => self
                .author_page
                .read(cx)
                .name(*id, cx)
                .map_or(BackTo::Unnamed, BackTo::Named),
            Page::Vibe(_) => named.as_deref().map_or(BackTo::Unnamed, BackTo::Named),
            Page::Tag { tag, .. } => BackTo::Named(tag.name()),
            Page::Trending(_) => BackTo::Named("Trending"),
            Page::Picks(_) => named.as_deref().map_or(BackTo::Unnamed, BackTo::Named),
            Page::AssistantActivity => BackTo::Named(activity_view::TITLE),
        });
        back_label(previous, &destination)
    }

    fn show_shelf(&mut self, status: ReadingStatus, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Destination::Shelf(status), window, cx);
    }

    /// The session now holds a new grant: features it adds come alive.
    fn on_reauthorized(&mut self, event: &Reauthorized, cx: &mut Context<Self>) {
        self.session.set_scopes(event.scopes.clone(), cx);
        self.goals.update(cx, GoalsModel::load);
        self.recent.update(cx, RecentProgressModel::load);
        self.lists.update(cx, ListsModel::reload);
        self.upcoming.update(cx, UpcomingModel::load);
        self.series.update(cx, SeriesModel::load);
        self.shelf_tags.update(cx, ShelfTagsModel::load);
        self.vibes.update(cx, VibesModel::load);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        resource::refresh_all(cx);
        self.revalidate_visible(true, cx);
        self.model.update(cx, LibraryModel::sync);
        self.goals.update(cx, GoalsModel::load);
        self.recent.update(cx, RecentProgressModel::load);
        self.lists.update(cx, ListsModel::reload);
        self.upcoming.update(cx, UpcomingModel::load);
        self.series.update(cx, SeriesModel::load);
        self.shelf_tags.update(cx, ShelfTagsModel::load);
        self.vibes.update(cx, VibesModel::load);
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.clone();
        let view = cx.new(|cx| SettingsView::new(model, window, cx));
        self.settings_subscription = vec![
            cx.subscribe_in(&view, window, |_, _, _: &SignOutRequested, window, cx| {
                // One overlay at a time: the confirmation replaces Settings.
                window.close_all_dialogs(cx);
                Self::confirm_sign_out(window, cx);
            }),
            cx.subscribe_in(&view, window, |_, _, _: &ActivityRequested, window, cx| {
                window.close_all_dialogs(cx);
                navigation::open(Page::AssistantActivity, cx);
            }),
        ];
        crate::settings_view::open_settings_dialog(view, window, cx);
    }

    fn confirm_sign_out(window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        open_alert_dialog(window, cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title("Sign out of Hardcover?")
                .description("Your library is removed from this computer. It stays on Hardcover.")
                .confirm()
                .ok_text("Sign out")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = view.update(cx, Workspace::sign_out);
                    true
                })
        });
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        if self.signing_out {
            return;
        }
        self.signing_out = true;
        // A "Sign in again…" still waiting on the browser must not sign the
        // user back in once the session is gone.
        self.reauthorize.update(cx, Reauthorize::cancel);
        // Nothing more goes out for this session, and nothing that lands is
        // applied, whichever model or view asked for it.
        self.session.end();
        // The sync, the writes and the review fetches go, and the cache is
        // cleared after every write already sent to it, so nothing of this
        // account is written back.
        let cleared = self.model.update(cx, LibraryModel::end_session);
        let auth = self.session.auth().cloned();
        let revoked = io::run(Priority::Interactive, move || {
            if let Some(auth) = auth
                && let Err(e) = auth.sign_out()
            {
                // Signed out locally either way; only the revoke failed.
                eprintln!("hardcover: sign-out: {e}");
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cleared.await;
            revoked.await;
            let _ = this.update(cx, |_, cx| cx.emit(SignedOut));
        })
        .detach();
    }

    /// Shows the sidebar's shortcuts after Ctrl has been held alone (Shift
    /// may join it) for a moment, and hides them as soon as it's released.
    fn modifiers_changed(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        if !ctrl_held(modifiers) {
            self.key_hint_delay = None;
            if self.key_hints {
                self.key_hints = false;
                cx.notify();
            }
            return;
        }
        if self.key_hints || self.key_hint_delay.is_some() {
            return;
        }
        self.key_hint_delay = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEY_HINT_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.key_hint_delay = None;
                this.key_hints = true;
                cx.notify();
            });
        }));
    }

    fn sidebar_lists(&self, cx: &Context<Self>) -> Option<gpui_kit::Div> {
        lists_section(
            &self.lists,
            match self.destination {
                Destination::List(id) => Some(id),
                _ => None,
            },
            Rc::new({
                let view = cx.entity().downgrade();
                move |id, window, cx| {
                    let _ =
                        view.update(cx, |this, cx| this.show(Destination::List(id), window, cx));
                }
            }),
            cx,
        )
    }

    fn destination_rows(&self, window: &Window, cx: &mut Context<Self>) -> gpui_kit::Div {
        let model = self.model.read(cx);
        let view = cx.entity().downgrade();
        // The modifiers are read again here: a release while a dialog had
        // focus never reached this view, and must not leave the hints up.
        let key_hints = self.key_hints && ctrl_held(window.modifiers());
        // While Ctrl is held, a destination's shortcut takes the place of its
        // count. Read from the bindings, so the hint can't drift from them.
        let hint = |action: &dyn Action| {
            key_hints
                .then(|| Kbd::global_binding_for_action(action, window))
                .flatten()
        };
        let nav_row = |id: &'static str,
                       label: &'static str,
                       icon: Icon,
                       destination: Destination,
                       action: &dyn Action| {
            let view = view.clone();
            NavRow::new(id, icon, label)
                .selected(self.destination == destination)
                .hint(hint(action))
                .on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.show(destination, window, cx));
                })
        };
        let shelves = SIDEBAR_SHELVES.map(|status| {
            let action = shelf_action(status);
            nav_row(
                shelf_row_id(status),
                status_label(status),
                crate::chip::status_icon(status).into(),
                Destination::Shelf(status),
                action.as_ref(),
            )
            // Until the library has loaded, 0 would say a shelf is empty.
            .count(if model.is_loaded() {
                count_text(model.count(status))
            } else {
                "—".to_owned()
            })
        });
        let goals = self
            .goals_section
            .read(cx)
            .is_visible(cx)
            .then(|| self.goals_section.clone());
        let lists = self.sidebar_lists(cx);
        // Hidden without the catalogue, which the page reads, or the
        // follows, which say what it shows.
        let series_row = (session::has_scope(cx, READ_CATALOG)
            && session::has_scope(cx, READ_SOCIAL))
        .then(|| {
            let today = crate::dates::today();
            let series = self.series.read(cx);
            let count = series.is_loaded().then(|| {
                series
                    .summaries(today, cx)
                    .iter()
                    .filter(|s| !s.group.is_finished())
                    .count()
            });
            nav_row(
                "nav-series",
                "Series",
                crate::icons::library().into(),
                Destination::Series,
                &ShowSeries,
            )
            // Nothing to count shows no count, as the empty page has nothing.
            .when_some(count.filter(|n| *n > 0), |row, n| row.count(count_text(n)))
        });
        v_flex()
            .p_2()
            .child(nav_row(
                "nav-home",
                "Home",
                IconName::LayoutDashboard.into(),
                Destination::Home,
                &ShowHome,
            ))
            .child(nav_row(
                "nav-search",
                "Search",
                IconName::Search.into(),
                Destination::Search,
                &FocusSearch,
            ))
            .child(nav_row(
                "nav-discover",
                "Discover",
                IconName::Globe.into(),
                Destination::Discover,
                &ShowDiscover,
            ))
            .children(series_row)
            .child(nav_row(
                "nav-stats",
                "Stats",
                IconName::ChartPie.into(),
                Destination::Stats,
                &ShowStats,
            ))
            .child(sidebar_label("Library", cx))
            .children(shelves)
            .children(goals)
            .children(lists)
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let destinations = self.destination_rows(window, cx);
        let colors = colors(cx);

        // The brand and the foot stay put; the destinations between them
        // scroll. The 8 inset sits inside the scroller, so a focus ring
        // isn't clipped and the scrollbar sits on the sidebar's edge.
        v_flex()
            .flex_none()
            .w(size::SIDEBAR)
            .h_full()
            .bg(colors.sidebar)
            .border_r(size::HAIRLINE)
            .border_color(colors.border)
            .child(div().flex_none().px_2().pt_2().child(brand_row(cx)))
            .child(
                // The scrollbar overlays a wrapper: inside the scroller it
                // would scroll away with the rows.
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        self.sidebar_keys
                            .read(cx)
                            .wrap(div().id("sidebar-destinations"))
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.sidebar_scroll)
                            .child(destinations)
                            .reveals_focus(&self.sidebar_scroll),
                    )
                    .child(gutter_scrollbar("sidebar-scrollbar", &self.sidebar_scroll)),
            )
            // When the destinations don't all fit (a short window), a
            // hairline over the account says the list goes on under it.
            .child(
                v_flex()
                    .flex_none()
                    .px_2()
                    .pt_2()
                    .pb_2()
                    .gap_2()
                    .when(
                        self.sidebar_scroll.max_offset().y > gpui_kit::Pixels::ZERO,
                        |this| this.border_t(size::HAIRLINE).border_color(colors.border),
                    )
                    .when(self.reauthorize.read(cx).is_needed(), |this| {
                        this.child(self.reauthorize.clone())
                    })
                    .children(Self::render_update(cx))
                    .child(self.render_account(cx)),
            )
    }

    // ----- updates -----

    /// The sidebar's update row, while there is something to act on.
    fn render_update(cx: &mut Context<Self>) -> Option<AnyElement> {
        let updates = Updates::global(cx).read(cx);
        let view = cx.entity().downgrade();
        let button = match updates.state() {
            UpdateState::Idle | UpdateState::Checking => return None,
            UpdateState::Available(release) => Button::new("update")
                .icon(IconName::ArrowUp)
                .label(format!("Update to {}…", release.version))
                .on_click(move |_, window, cx| {
                    let _ = view.update(cx, |_, cx| Self::open_update_dialog(window, cx));
                }),
            UpdateState::Installing(release) => Button::new("update")
                .loading(true)
                .disabled(true)
                .label(format!("Installing {}…", release.version)),
            UpdateState::Installed(version) => Button::new("update")
                .icon(IconName::RotateCw)
                .label("Restart to update")
                .tooltip(format!("Version {version} is installed"))
                .on_click(|_, window, cx| Self::restart(window, cx)),
        };
        Some(button.small_control().w_full().into_any_element())
    }

    /// Restarts into the installed update, asking first while a book view
    /// holds an unsaved review or notes, which restarting would lose.
    fn restart(window: &mut Window, cx: &mut App) {
        if !crate::drafts::any(cx) {
            cx.restart();
            return;
        }
        open_alert_dialog(window, cx, |alert, _, _| {
            alert
                .title("Restart without saving your drafts?")
                .description("A review or notes you haven't saved are lost when the app restarts.")
                .confirm()
                .ok_text("Restart")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(|_, _, cx| {
                    cx.restart();
                    true
                })
        });
    }

    fn check_for_updates(cx: &mut Context<Self>) {
        Updates::global(cx)
            .clone()
            .update(cx, |u, cx| u.check(true, cx));
    }

    fn on_update_event(event: &UpdateEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UpdateEvent::UpToDate(version) => window.push_notification(
                Notification::success(format!(
                    "Hardcover Desktop {version} is the latest version."
                )),
                cx,
            ),
            UpdateEvent::Found => {
                // Found by "Check now" in Settings: show the release instead.
                window.close_all_dialogs(cx);
                Self::open_update_dialog(window, cx);
            }
            UpdateEvent::CheckFailed(message) => window.push_notification(
                Notification::error(message.clone()).title("Couldn't check for updates"),
                cx,
            ),
            UpdateEvent::InstallFailed(message) => window.push_notification(
                Notification::error(message.clone()).title("Couldn't install the update"),
                cx,
            ),
        }
    }

    fn open_update_dialog(window: &mut Window, cx: &mut Context<Self>) {
        let updates = Updates::global(cx).clone();
        let model = updates.read(cx);
        let UpdateState::Available(release) = model.state() else {
            return;
        };
        let title: SharedString = format!("Hardcover Desktop {}", release.version).into();
        let notes: SharedString = crate::update::release_notes(&release.notes).into();
        let page_url: SharedString = release.page_url.clone().into();
        let installable = model.can_install() && model.has_download(release);
        let description: SharedString = if installable {
            format!(
                "You have {}. The update downloads and installs in the background; restart the app to finish.",
                model.current()
            )
        } else if model.can_install() {
            format!(
                "You have {}. This release has no download for this computer; see the release page.",
                model.current()
            )
        } else {
            format!(
                "You have {}. Update it the same way you installed it.",
                model.current()
            )
        }
        .into();
        let release_page = move |page_url: &SharedString| {
            ExternalLink::new("release-page", "Open the release page", page_url.clone())
        };
        if installable {
            open_alert_dialog_on_result(window, cx, move |alert, _, _| {
                let updates = updates.clone();
                let notes = notes.clone();
                let page_url = page_url.clone();
                alert
                    .title(title.clone())
                    .description(description.clone())
                    .content(move |content, _, _| {
                        content
                            .children(release_notes_view(&notes))
                            .child(release_page(&page_url))
                    })
                    .confirm()
                    .cancel_text("Later")
                    .ok_text("Install")
                    .on_ok(move |_, _, cx| {
                        updates.update(cx, |u: &mut UpdateModel, cx| u.install(cx));
                        true
                    })
            });
        } else {
            // Nothing to install here: the release page is a link (it opens
            // the browser), and the dialog's one button closes it.
            open_alert_dialog(window, cx, move |alert, _, _| {
                let notes = notes.clone();
                let page_url = page_url.clone();
                alert
                    .title(title.clone())
                    .description(description.clone())
                    .content(move |content, _, _| {
                        content
                            .children(release_notes_view(&notes))
                            .child(release_page(&page_url))
                    })
                    .ok_text("Close")
            });
        }
    }

    fn render_account(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let user = model.user().cloned();
        let (status, sync_tooltip) = sync_status_line(model, cx);
        let username: SharedString = user
            .as_ref()
            .map_or_else(|| "Account".into(), |u| u.username.clone().into());
        // Initials from the name when there is one ("Jane Quill"), else the
        // username.
        let avatar = Avatar::for_user(user.as_ref(), username.clone());
        let profile_url = user
            .as_ref()
            .map(|u| format!("https://hardcover.app/@{}", u.username));
        let view = cx.entity().downgrade();
        let focus = self.account_focus.clone();
        // Once assistants are on, or have been: what they did.
        let show_activity = cx
            .try_global::<crate::preferences::AppPreferences>()
            .is_some_and(|p| p.0.read(cx).ai_assistants())
            || !self.activity.read(cx).entries().is_empty();
        // After "Later", the permissions notice is one menu item away.
        let reauthorize = self.reauthorize.clone();
        let offer_permissions = {
            let notice = self.reauthorize.read(cx);
            notice.is_dismissed()
                && self.session.auth().is_some()
                && !self.session.missing_scopes().is_empty()
        };
        AccountRow::new("account", avatar, username, status)
            .focus(&self.account_focus)
            .status_tooltip(sync_tooltip)
            // Above the row, so the row shows that its menu is open.
            .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, window, _| {
                let view = view.clone();
                let focus = focus.clone();
                // As wide as the row it opens from (the sidebar less its
                // insets and hairline), so both edges line up with it.
                let row_width = gpui_kit::rems(size::SIDEBAR.0 - 1.).to_pixels(window.rem_size())
                    - size::HAIRLINE;
                // The app's commands, then the account's, next to the row.
                // Menu commands run from the row, so the dialogs they open
                // give focus back to it.
                let updates_view = view.clone();
                let menu = menu
                    .min_w(row_width)
                    .action_context(focus.clone())
                    .menu_with_icon("Refresh library", IconName::RefreshCw, Box::new(Refresh))
                    .item(
                        PopupMenuItem::new("Check for updates")
                            .icon(crate::icons::check_for_updates())
                            .on_click(move |_, _, cx| {
                                let _ = updates_view
                                    .update(cx, |_, cx| Workspace::check_for_updates(cx));
                            }),
                    )
                    .when(show_activity, |menu| {
                        menu.item(
                            PopupMenuItem::new(activity_view::TITLE)
                                .icon(crate::icons::assistant())
                                .on_click(|_, _, cx| {
                                    navigation::open(Page::AssistantActivity, cx);
                                }),
                        )
                    })
                    .menu_with_icon("Settings…", IconName::Settings, Box::new(OpenSettings))
                    .menu_with_icon(
                        "About Hardcover Desktop…",
                        IconName::Info,
                        Box::new(ShowAbout),
                    )
                    .separator();
                let menu = match &profile_url {
                    Some(url) => menu.link_with_icon(
                        "Profile on Hardcover",
                        IconName::CircleUser,
                        url.clone(),
                    ),
                    None => menu,
                };
                let menu = if offer_permissions {
                    let reauthorize = reauthorize.clone();
                    menu.item(
                        PopupMenuItem::new("Sign in again…")
                            .icon(crate::icons::sign_in())
                            .on_click(move |_, window, cx| {
                                reauthorize.update(cx, |r, cx| r.sign_in_again(window, cx));
                            }),
                    )
                } else {
                    menu
                };
                menu.item(
                    PopupMenuItem::new("Sign out…")
                        .icon(crate::icons::sign_out())
                        .on_click(move |_, window, cx| {
                            window.focus(&focus, cx);
                            let _ = view.update(cx, |_, cx| Self::confirm_sign_out(window, cx));
                        }),
                )
            })
    }
}

/// An update's release notes ([`crate::update::release_notes`]) in its
/// dialog: body text, scrolling past `size::DIALOG_NOTES_MAX`. `None` when
/// there are none.
pub(crate) fn release_notes_view(notes: &SharedString) -> Option<impl IntoElement + use<>> {
    (!notes.is_empty()).then(|| {
        div()
            .id("release-notes")
            .max_h(size::DIALOG_NOTES_MAX)
            .body()
            .scroll_y_revealing_focus()
            .child(TextView::markdown("release-notes-text", notes.clone()))
    })
}
fn sync_status_line(model: &LibraryModel, cx: &App) -> (gpui_kit::Div, Option<SharedString>) {
    let (status_icon, status_text): (Option<IconName>, SharedString) = match model.sync_status() {
        SyncStatus::Syncing => (
            None,
            match model.sync_fetched() {
                0 => "Syncing…".into(),
                n => format!("Syncing… {} books", count_text(n)).into(),
            },
        ),
        SyncStatus::Failed { offline: true, .. } => (Some(IconName::CircleAlert), "Offline".into()),
        SyncStatus::Failed { .. } => (Some(IconName::CircleAlert), "Couldn't sync".into()),
        SyncStatus::Synced | SyncStatus::Idle => match model.last_synced_at() {
            Some(at) => (
                None,
                format!(
                    "Updated {}",
                    relative_time(
                        &crate::dates::now(),
                        &at.to_zoned_datetime(crate::dates::local_zone())
                    )
                )
                .into(),
            ),
            None => (None, "Not synced yet".into()),
        },
    };
    let sync_tooltip = match model.sync_status() {
        SyncStatus::Failed {
            message,
            offline: true,
        } => Some(format!("Showing your saved library. {message}").into()),
        SyncStatus::Failed { message, .. } => Some(message.clone()),
        _ => None,
    };
    // While syncing, a 12 px spinner where the other states have their
    // icon, so the line shows the work moving, not only its count.
    let syncing = matches!(model.sync_status(), SyncStatus::Syncing);
    let status = h_flex()
        .min_w_0()
        .gap_1()
        .when(syncing, |this| {
            this.child(Spinner::new().xsmall().color(colors(cx).fg_muted))
        })
        .children(status_icon.map(|icon| Icon::new(icon).size_3().flex_none()))
        .child(div().min_w_0().truncate().tabular().child(status_text));

    (status, sync_tooltip)
}

/// Ctrl alone, or with Shift (Discover and Stats): what the sidebar hints are for.
fn ctrl_held(modifiers: Modifiers) -> bool {
    modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function
}

/// A shelf's sidebar row, keyed by its status.
fn shelf_row_id(status: ReadingStatus) -> &'static str {
    match status {
        ReadingStatus::CurrentlyReading => "nav-currently-reading",
        ReadingStatus::WantToRead => "nav-want-to-read",
        ReadingStatus::Read => "nav-read",
        ReadingStatus::Paused => "nav-paused",
        ReadingStatus::DidNotFinish => "nav-did-not-finish",
        ReadingStatus::Ignored => "nav-ignored",
    }
}

/// The action that shows a shelf, bound to Ctrl+1…6 in `main`.
fn shelf_action(status: ReadingStatus) -> Box<dyn Action> {
    match status {
        ReadingStatus::CurrentlyReading => Box::new(ShowCurrentlyReading),
        ReadingStatus::WantToRead => Box::new(ShowWantToRead),
        ReadingStatus::Read => Box::new(ShowRead),
        ReadingStatus::Paused => Box::new(ShowPaused),
        ReadingStatus::DidNotFinish => Box::new(ShowDidNotFinish),
        ReadingStatus::Ignored => Box::new(ShowIgnored),
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                this.modifiers_changed(event.modifiers, cx);
            }))
            .size_full()
            .items_stretch()
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.show(Destination::Search, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go_back(window, cx)))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(cx.listener(|_, _: &ShowAbout, window, cx| open_about(window, cx)))
            .on_action(cx.listener(|this, _: &ShowCurrentlyReading, window, cx| {
                this.show_shelf(ReadingStatus::CurrentlyReading, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowWantToRead, window, cx| {
                this.show_shelf(ReadingStatus::WantToRead, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowRead, window, cx| {
                this.show_shelf(ReadingStatus::Read, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowPaused, window, cx| {
                this.show_shelf(ReadingStatus::Paused, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowDidNotFinish, window, cx| {
                this.show_shelf(ReadingStatus::DidNotFinish, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowIgnored, window, cx| {
                this.show_shelf(ReadingStatus::Ignored, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowDiscover, window, cx| {
                this.show(Destination::Discover, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowSeries, window, cx| {
                if session::has_scope(cx, READ_CATALOG) && session::has_scope(cx, READ_SOCIAL) {
                    this.show(Destination::Series, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowStats, window, cx| {
                this.show(Destination::Stats, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowHome, window, cx| {
                this.show(Destination::Home, window, cx);
            }))
            .child(self.render_sidebar(window, cx))
            .child(div().flex_1().min_w_0().h_full().map(|this| {
                match (self.pages.current().cloned(), self.destination) {
                    (Some(page), _) => this.child(self.render_page(&page, window, cx)),
                    // Cached: they fill the region, and observe what they
                    // show, so the sidebar's frames (a sync's spinner)
                    // don't draw them again.
                    (None, Destination::Home) => this.child(self.home.clone().cached(fill())),
                    (None, Destination::Search) => this.child(self.search.clone()),
                    (None, Destination::Discover) => this.child(self.discover.clone()),
                    (None, Destination::Series) => {
                        this.child(self.series_view.clone().cached(fill()))
                    }
                    (None, Destination::Stats) => this.child(self.stats.clone().cached(fill())),
                    (None, Destination::Shelf(_)) => this.child(self.library.clone()),
                    (None, Destination::List(_)) => this.child(self.list_page.clone()),
                }
            }))
    }
}

/// How a cached view fills the region it is given.
fn fill() -> StyleRefinement {
    StyleRefinement::default().size_full()
}
