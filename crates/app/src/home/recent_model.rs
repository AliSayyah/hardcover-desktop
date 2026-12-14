//! The reader's progress updates of the last two weeks (`recent`), as an
//! entity: one background read of the reading journal once the sync has
//! verified the account, again on Refresh, when the window becomes active
//! and they are stale, and shortly after the library changes (a progress
//! update adds a row). The last good copy is kept in the library cache
//! (`resource::saved`), so the pace shows at once at the next launch.
//!
//! It needs `read:journal`; without it the pace is the whole read's.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task, WeakEntity};
use hardcover_core::auth::scopes::READ_JOURNAL;
use hardcover_core::{
    JOURNAL_PAGE_SIZE, JOURNAL_PAGES_PER_CALL, JournalFilter, JournalKind, UserId,
};

use super::recent::{RecentProgress, window_start};
use crate::io::Priority;
use crate::library::model::{AccountChanged, LibraryModel};
use crate::resource::follow::Followed;
use crate::resource::{Binding, Debounce, Demand, Landing, LibraryFollow, Resource, saved};
use crate::session::SessionScope;

/// The updates' row in the library cache.
const SAVED_AS: &str = "recent_progress";

/// How long after a library change to read the journal again, and once
/// more later: Hardcover can answer a read right after a write without
/// its row.
const RELOAD_DELAY: Duration = Duration::from_secs(3);
const SETTLE_DELAY: Duration = Duration::from_secs(30);

pub struct RecentProgressModel {
    progress: Resource<(), RecentProgress>,
    /// The account, once the library's sync has verified it.
    me: Option<UserId>,
    library: LibraryFollow<u64>,
    reload: Debounce,
    settle: Debounce,
    /// Bumped whenever the updates change.
    revision: u64,
    _hydrating: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Weak, so the model goes with the workspace that owns it.
struct RecentProgressGlobal(WeakEntity<RecentProgressModel>);

impl Global for RecentProgressGlobal {}

impl RecentProgressModel {
    /// Makes the model, before the views that read it (the book view finds
    /// it through [`Self::global`]).
    pub fn init(
        session: SessionScope,
        library: &Entity<LibraryModel>,
        cx: &mut App,
    ) -> Entity<Self> {
        let model = cx.new(|cx| Self::new(session, library, cx));
        cx.set_global(RecentProgressGlobal(model.downgrade()));
        model
    }

    /// Forgets the workspace's model, on signing out.
    pub fn release(cx: &mut App) {
        if cx.has_global::<RecentProgressGlobal>() {
            cx.remove_global::<RecentProgressGlobal>();
        }
    }

    /// The workspace's model, once signed in.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<RecentProgressGlobal>()?.0.upgrade()
    }

    /// The updates the workspace's model holds, if any.
    pub fn current(cx: &App) -> Option<Arc<RecentProgress>> {
        Self::global(cx)?.read(cx).progress.value(&()).cloned()
    }

    fn new(session: SessionScope, library: &Entity<LibraryModel>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(library, |this, library, cx| {
                let library = library.read(cx);
                let verified = library.verified_user_id();
                // The library loading is not news; a sync or write that
                // changed it may have logged progress.
                let changed =
                    this.library.check(library, LibraryModel::revision) == Some(Followed::Changed);
                if this.me.is_none()
                    && let Some(me) = verified
                {
                    this.me = Some(me);
                    this.request(Demand::Shown, cx);
                }
                if changed {
                    this.reload.schedule(RELOAD_DELAY, Self::reload, cx);
                    this.settle.schedule(SETTLE_DELAY, Self::reload, cx);
                }
            }),
            cx.subscribe(library, |this, _, _: &AccountChanged, cx| {
                this._hydrating = Task::ready(());
                this.me = None;
                this.progress.forget_from_disk();
                this.revision += 1;
                cx.notify();
            }),
        ];
        let progress = Resource::new(session.clone(), READ_JOURNAL, Priority::Background)
            .persist(saved::saver(&session, SAVED_AS, saved::single));
        let hydrating = saved::hydrate(&session, SAVED_AS, saved::parse_single, Self::bind(), cx);
        Self {
            progress,
            me: None,
            library: LibraryFollow::default(),
            reload: Debounce::default(),
            settle: Debounce::default(),
            revision: 0,
            _hydrating: hydrating,
            _subscriptions: subscriptions,
        }
    }

    fn bind() -> Binding<Self, (), RecentProgress> {
        Binding {
            get: |m| &mut m.progress,
            landed: |this, _, landing, cx| {
                if landing == Landing::Changed {
                    this.revision += 1;
                }
                cx.notify();
            },
        }
    }

    // ----- reads -----

    pub fn progress(&self) -> Option<&RecentProgress> {
        self.progress.value(&()).map(|p| &**p)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    // ----- loading -----

    /// Reads the journal again where the copy is stale or failed (Refresh,
    /// a new grant). Waits for the sync to verify the account.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.request(Demand::Shown, cx);
    }

    /// Coming back to the window: only a stale copy is read again.
    pub fn revalidate(&mut self, cx: &mut Context<Self>) {
        self.request(Demand::Active, cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.request(Demand::Now, cx);
    }

    fn request(&mut self, demand: Demand, cx: &mut Context<Self>) {
        let Some(me) = self.me else {
            return;
        };
        let today = crate::dates::today();
        let since = window_start(today);
        let call = move |client: &hardcover_core::Client| {
            let filter = JournalFilter {
                since: Some(crate::dates::start_of_day(
                    since,
                    &crate::dates::local_zone(),
                )),
                kinds: vec![JournalKind::Progress],
                ..JournalFilter::default()
            };
            let want = JOURNAL_PAGE_SIZE * JOURNAL_PAGES_PER_CALL;
            let read = client.reading_journal(me, &filter, None, want, || true)?;
            Ok(RecentProgress::from_journal(
                &read,
                since,
                today,
                &crate::dates::local_zone(),
            ))
        };
        if self.progress.request((), demand, call, Self::bind(), cx) {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use hardcover_core::ReadingStatus;
    use hardcover_core::store::LibraryCache;

    fn launch(
        client: hardcover_core::Client,
        cache: &Arc<LibraryCache>,
        cx: &mut TestAppContext,
    ) -> (Entity<LibraryModel>, Entity<RecentProgressModel>) {
        let session = SessionScope::for_tests(client, Some(cache.clone()));
        cx.update(|cx| session.install(cx));
        let library = cx.new(|_| LibraryModel::new(session.clone()));
        let recent = cx.update(|cx| RecentProgressModel::init(session, &library, cx));
        library.update(cx, LibraryModel::start);
        cx.run_until_parked();
        (library, recent)
    }

    /// The demo's journal, read once the sync verified the account, paces
    /// the books being read; offline, the last launch's copy does.
    #[gpui_kit::test]
    fn the_journal_paces_the_books_being_read(cx: &mut TestAppContext) {
        let cache = Arc::new(LibraryCache::open_in_memory().unwrap());
        let (library, recent) = launch(hardcover_core::demo::client(), &cache, cx);
        let today = crate::dates::today();
        let progress = recent.read_with(cx, |m, _| m.progress().cloned()).unwrap();
        assert_eq!(progress.since, window_start(today));
        assert_eq!(progress.fetched, today);
        assert!(!progress.updates.is_empty());
        // Every update of a book being read is of its open read.
        library.read_with(cx, |l, _| {
            let reading: Vec<_> = l
                .entries()
                .iter()
                .filter(|e| e.status == ReadingStatus::CurrentlyReading)
                .collect();
            let matched = reading.iter().filter(|e| {
                let read = e.open_read().unwrap();
                progress
                    .of_read(e, read, progress.since, today)
                    .is_some_and(|w| w.is_some())
            });
            assert!(matched.count() > 0);
        });

        let faults = hardcover_core::demo::Faults::parse("offline").unwrap();
        let (_, offline) = launch(hardcover_core::demo::client_with(&faults), &cache, cx);
        let saved = offline.read_with(cx, |m, _| m.progress().cloned());
        assert_eq!(saved.as_ref(), Some(&progress));
    }
}
