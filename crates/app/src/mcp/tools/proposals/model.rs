//! `ProposalsModel`: the assistants' proposals of this run, each reviewed
//! on its page and applied as one job the model owns, so closing the page
//! doesn't stop it.
//!
//! A proposal awaits review until the reader applies or discards it, or 24
//! hours pass ([`EXPIRE_AFTER`]); applying runs the approved changes one at
//! a time ([`super::apply`]), each ending applied, failed, or already so,
//! the unapproved ones skipped. Failed changes can be tried again. Signing
//! out drops the model and every proposal with it; a library cached for
//! another account discards them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{
    App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task, WeakEntity,
};
use hardcover_core::auth::scopes::READ_CATALOG;
use hardcover_core::mcp::catalogue::{ChangeKind, ProposalArgs, ProposedChange, Subject};
use hardcover_core::{BookId, BookSummary, LibraryEntry, SeriesId};

use super::plan::{Facts, ListFact, OwnedFact, Plan, plan_all};
use crate::library::model::{AccountChanged, LibraryModel};
use crate::lists::book_lists::editions_beyond_own;
use crate::lists::model::ListsModel;
use crate::series::follows::FollowsModel;
use crate::session::SessionScope;

/// How long a proposal waits for the reader before it expires.
pub const EXPIRE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// How many books not in the library one request names, as the catalogue
/// asks for books by id.
const RESOLVE_BATCH: usize = hardcover_core::api::BOOKS_BY_IDS_LIMIT;

/// Where a proposal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    AwaitingReview,
    Applying,
    Done,
    Discarded,
    Expired,
}

impl State {
    /// Its name in the protocol.
    pub fn name(self) -> &'static str {
        match self {
            Self::AwaitingReview => "awaiting_review",
            Self::Applying => "applying",
            Self::Done => "done",
            Self::Discarded => "discarded",
            Self::Expired => "expired",
        }
    }
}

/// What became of one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Applied,
    Failed(String),
    /// The reader left it unchecked.
    Skipped,
    /// It was already so: nothing was sent.
    Already,
}

impl Outcome {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Failed(_) => "failed",
            Self::Skipped => "skipped",
            Self::Already => "already",
        }
    }
}

/// One change, as the reader left it and as it went.
#[derive(Debug, Clone)]
pub struct Item {
    pub change: ProposedChange,
    pub approved: bool,
    pub outcome: Outcome,
    /// What it did when the reader pressed Apply (or Try again): what the
    /// page shows of it from then on, whatever the library says since.
    pub agreed: Option<Plan>,
}

/// A book's (or a series') changes, in the order given.
#[derive(Debug, Clone)]
pub struct Group {
    pub subject: Subject,
    pub items: Vec<usize>,
}

/// Groups `changes` by subject, in the order each subject first appears.
pub fn groups_of(changes: &[ProposedChange]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut at: HashMap<Subject, usize> = HashMap::new();
    for (ix, change) in changes.iter().enumerate() {
        let g = *at.entry(change.subject).or_insert_with(|| {
            groups.push(Group {
                subject: change.subject,
                items: Vec::new(),
            });
            groups.len() - 1
        });
        groups[g].items.push(ix);
    }
    groups
}

/// How a proposal's changes stand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    /// Checked, and not already so; once applied, those it applied.
    pub approved: usize,
    pub applied: usize,
    pub failed: usize,
    pub skipped_by_reader: usize,
    pub already_done: usize,
}

/// An assistant's proposal.
pub struct Proposal {
    pub id: SharedString,
    /// The assistant, as the reader reads its name.
    pub assistant: String,
    pub title: String,
    pub summary: Option<String>,
    pub items: Vec<Item>,
    pub groups: Vec<Group>,
    pub state: State,
    /// Moves whenever the state, an approval or an outcome changes: what
    /// `proposal_status` waits on.
    pub revision: u64,
    /// The job's place: changes done of those it runs.
    pub progress: Option<(usize, usize)>,
}

impl Proposal {
    /// Its counts, `plans` being every change's plan now.
    pub fn counts(&self, plans: &[Plan]) -> Counts {
        let mut counts = Counts {
            total: self.items.len(),
            ..Counts::default()
        };
        let reviewing = self.state == State::AwaitingReview;
        for (item, plan) in self.items.iter().zip(plans) {
            match &item.outcome {
                Outcome::Applied => counts.applied += 1,
                Outcome::Failed(_) => counts.failed += 1,
                Outcome::Skipped => counts.skipped_by_reader += 1,
                Outcome::Already => counts.already_done += 1,
                Outcome::Pending if reviewing && matches!(plan, Plan::Already(_)) => {
                    counts.already_done += 1;
                }
                Outcome::Pending => {}
            }
            let counted = match &item.outcome {
                Outcome::Skipped => false,
                Outcome::Pending if reviewing => item.approved && checkable(plan),
                _ => item.approved,
            };
            if counted {
                counts.approved += 1;
            }
        }
        counts
    }

    /// The changes Apply would send: approved and pending.
    pub fn to_apply(&self, plans: &[Plan]) -> usize {
        self.items
            .iter()
            .zip(plans)
            .filter(|(item, plan)| {
                item.approved && item.outcome == Outcome::Pending && checkable(plan)
            })
            .count()
    }
}

/// Whether the reader may check or uncheck a change planned so: not one
/// that is already so, or can't be made.
pub fn checkable(plan: &Plan) -> bool {
    matches!(plan, Plan::Change { .. } | Plan::Unknown)
}

/// The proposals of this run.
pub struct ProposalsModel {
    session: SessionScope,
    library: Entity<LibraryModel>,
    proposals: Vec<Proposal>,
    /// Books not in the library, as the catalogue has them.
    books: HashMap<BookId, BookSummary>,
    /// Books the catalogue doesn't have.
    missing: HashSet<BookId>,
    /// Ids of this run start with this, so an id from an earlier run is
    /// unknown rather than another proposal.
    run_tag: String,
    next: u64,
    /// Each proposal's expiry timer and job, dropped with it.
    tasks: HashMap<SharedString, Vec<Task<()>>>,
    /// Each running job's stop flag.
    stops: HashMap<SharedString, Arc<AtomicBool>>,
    _subscriptions: Vec<Subscription>,
}

struct ProposalsGlobal(WeakEntity<ProposalsModel>);

impl Global for ProposalsGlobal {}

impl ProposalsModel {
    /// Creates the model for a new workspace, replacing any earlier one. The
    /// caller owns it.
    pub fn init(
        session: SessionScope,
        library: &Entity<LibraryModel>,
        cx: &mut App,
    ) -> Entity<Self> {
        let model = cx.new(|cx| {
            let subscriptions =
                vec![
                    cx.subscribe(library, |this: &mut Self, _, _: &AccountChanged, cx| {
                        this.discard_all(cx);
                    }),
                ];
            let started = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Self {
                session,
                library: library.clone(),
                proposals: Vec::new(),
                books: HashMap::new(),
                missing: HashSet::new(),
                run_tag: radix36(started),
                next: 0,
                tasks: HashMap::new(),
                stops: HashMap::new(),
                _subscriptions: subscriptions,
            }
        });
        cx.set_global(ProposalsGlobal(model.downgrade()));
        model
    }

    /// The workspace's model, once signed in.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<ProposalsGlobal>()?.0.upgrade()
    }

    pub fn session(&self) -> &SessionScope {
        &self.session
    }

    pub fn library(&self) -> &Entity<LibraryModel> {
        &self.library
    }

    pub fn get(&self, id: &str) -> Option<&Proposal> {
        self.proposals.iter().find(|p| p.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Proposal> {
        self.proposals.iter_mut().find(|p| p.id == id)
    }

    /// Records a proposal awaiting review, and starts looking up the books
    /// not in the library. Its id.
    pub fn propose(
        &mut self,
        args: ProposalArgs,
        assistant: String,
        cx: &mut Context<Self>,
    ) -> SharedString {
        self.next += 1;
        let id: SharedString = format!("p{}-{}", self.run_tag, self.next).into();
        let groups = groups_of(&args.changes);
        let items = args
            .changes
            .into_iter()
            .map(|change| Item {
                change,
                approved: true,
                outcome: Outcome::Pending,
                agreed: None,
            })
            .collect();
        self.proposals.push(Proposal {
            id: id.clone(),
            assistant,
            title: args.title,
            summary: args.summary,
            items,
            groups,
            state: State::AwaitingReview,
            revision: 0,
            progress: None,
        });
        let expiry = {
            let id = id.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(EXPIRE_AFTER).await;
                let _ = this.update(cx, |this, cx| this.expire(&id, cx));
            })
        };
        self.tasks.entry(id.clone()).or_default().push(expiry);
        self.resolve_books(&id, cx);
        self.load_lists(&id, cx);
        cx.notify();
        id
    }

    /// Asks for the lists the proposal's list and Owned changes need, so
    /// the page can tell what is already so: one membership index for
    /// every book, a book alone only when the index was cut short.
    fn load_lists(&self, id: &str, cx: &mut Context<Self>) {
        let Some(proposal) = self.get(id) else {
            return;
        };
        let books: Vec<BookId> = proposal
            .items
            .iter()
            .filter(|i| {
                matches!(
                    i.change.kind,
                    ChangeKind::AddToList(_)
                        | ChangeKind::RemoveFromList(_)
                        | ChangeKind::SetOwned(_)
                )
            })
            .filter_map(|i| i.change.book())
            .collect();
        if books.is_empty() {
            return;
        }
        if let Some(lists) = ListsModel::global(cx) {
            lists.update(cx, |lists, cx| {
                for book in books {
                    lists.fetch_book_now(book, cx);
                }
            });
        }
    }

    /// Nobody reviewed it in time.
    fn expire(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.get_mut(id)
            && p.state == State::AwaitingReview
        {
            p.state = State::Expired;
            p.revision += 1;
            cx.notify();
        }
    }

    /// Looks up the proposal's books that aren't in the library, a batch at
    /// a time, for their titles and covers, and whether they exist.
    fn resolve_books(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.session.allows(READ_CATALOG) {
            return;
        }
        let Some(proposal) = self.get(id) else {
            return;
        };
        let library = self.library.read(cx);
        let mut wanted: Vec<BookId> = Vec::new();
        for group in &proposal.groups {
            if let Subject::Book(book) = group.subject
                && library.entry_for_book(book).is_none()
                && !self.books.contains_key(&book)
                && !self.missing.contains(&book)
                && !wanted.contains(&book)
            {
                wanted.push(book);
            }
        }
        if wanted.is_empty() {
            return;
        }
        let session = self.session.clone();
        let task = cx.spawn(async move |this, cx| {
            for batch in wanted.chunks(RESOLVE_BATCH) {
                let ids = batch.to_vec();
                let found = session
                    .background(move |client| client.books_by_ids(&ids))
                    .await;
                let Some(Ok(books)) = found else {
                    // Offline or signed out: the rows show the ids, and
                    // applying finds out.
                    return;
                };
                let landed = this.update(cx, |this, cx| {
                    for book in batch {
                        match books.iter().find(|b| b.id == *book) {
                            Some(found) => {
                                this.books.insert(*book, found.clone());
                            }
                            None => {
                                this.missing.insert(*book);
                            }
                        }
                    }
                    cx.notify();
                });
                if landed.is_err() {
                    return;
                }
            }
        });
        self.tasks.entry(id.into()).or_default().push(task);
    }

    /// The book as the page shows it: the library's, else the catalogue's.
    pub fn book(&self, book: BookId, cx: &App) -> Option<BookSummary> {
        self.library
            .read(cx)
            .entry_for_book(book)
            .map(|e| e.book.clone())
            .or_else(|| self.books.get(&book).cloned())
    }

    /// A series' name, from the books in the library.
    pub fn series_name(&self, series: SeriesId, cx: &App) -> Option<String> {
        self.library
            .read(cx)
            .entries()
            .iter()
            .flat_map(|e| &e.series)
            .find(|s| s.id == Some(series))
            .map(|s| s.name.clone())
    }

    pub fn is_missing(&self, book: BookId) -> bool {
        self.missing.contains(&book)
    }

    /// Every change's plan, from the library, the lists and the follows as
    /// the app has them now (the last launch's copies included: the review
    /// shows; applying decides from this run's).
    pub fn plans(&self, id: &str, cx: &App) -> Vec<Plan> {
        let Some(proposal) = self.get(id) else {
            return Vec::new();
        };
        let changes: Vec<ProposedChange> =
            proposal.items.iter().map(|i| i.change.clone()).collect();
        let approved: Vec<bool> = proposal.items.iter().map(|i| i.approved).collect();
        let library = self.library.read(cx);
        let today = crate::dates::today();
        plan_all(
            &changes,
            &approved,
            |c| c.book().and_then(|b| library.entry_for_book(b).cloned()),
            |c| {
                self.facts(
                    c,
                    c.book().and_then(|b| library.entry_for_book(b)),
                    today,
                    cx,
                )
            },
        )
    }

    /// What the models say of `change`'s subject.
    pub fn facts(
        &self,
        change: &ProposedChange,
        entry: Option<&LibraryEntry>,
        today: hardcover_core::Date,
        cx: &App,
    ) -> Facts {
        let lists = ListsModel::global(cx);
        let lists = lists.as_ref().map(|l| l.read(cx));
        let book = change.book();
        let list = match (&change.kind, lists, book) {
            (
                ChangeKind::AddToList(id) | ChangeKind::RemoveFromList(id),
                Some(lists),
                Some(book),
            ) => list_fact(lists, *id, book),
            _ => ListFact::Unknown,
        };
        let owned = match (&change.kind, lists, book) {
            (ChangeKind::SetOwned(_), Some(lists), Some(book)) => owned_fact(lists, book, entry),
            _ => OwnedFact::Unknown,
        };
        let followed = match change.subject {
            Subject::Series(series) => FollowsModel::global(cx).and_then(|f| {
                let f = f.read(cx);
                f.followed().map(|_| f.is_followed(series))
            }),
            Subject::Book(_) => None,
        };
        Facts {
            missing_book: book.is_some_and(|b| self.missing.contains(&b)),
            list,
            owned,
            followed,
            today,
        }
    }

    /// Checks or unchecks change `ix`, while the proposal awaits review.
    pub fn set_approved(&mut self, id: &str, ix: usize, approved: bool, cx: &mut Context<Self>) {
        if let Some(p) = self.get_mut(id)
            && p.state == State::AwaitingReview
            && let Some(item) = p.items.get_mut(ix)
            && item.approved != approved
        {
            item.approved = approved;
            p.revision += 1;
            cx.notify();
        }
    }

    /// Checks or unchecks every change.
    pub fn set_all(&mut self, id: &str, approved: bool, cx: &mut Context<Self>) {
        if let Some(p) = self.get_mut(id)
            && p.state == State::AwaitingReview
        {
            for item in &mut p.items {
                item.approved = approved;
            }
            p.revision += 1;
            cx.notify();
        }
    }

    /// The reader turned it down.
    pub fn discard(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.get_mut(id)
            && p.state == State::AwaitingReview
        {
            p.state = State::Discarded;
            p.revision += 1;
            cx.notify();
        }
    }

    /// Discards every proposal and stops their jobs: the account changed.
    fn discard_all(&mut self, cx: &mut Context<Self>) {
        for stop in self.stops.values() {
            stop.store(true, Ordering::Release);
        }
        self.stops.clear();
        self.tasks.clear();
        for p in &mut self.proposals {
            if matches!(p.state, State::AwaitingReview | State::Applying) {
                p.state = State::Discarded;
                p.progress = None;
                p.revision += 1;
            }
        }
        cx.notify();
    }

    /// Applies the approved changes, the agreed plans being what the reader
    /// saw: the unapproved are skipped, those already so recorded as such.
    pub fn apply(&mut self, id: &str, cx: &mut Context<Self>) {
        let plans = self.plans(id, cx);
        let Some(p) = self.get_mut(id) else {
            return;
        };
        if p.state != State::AwaitingReview {
            return;
        }
        let mut run = Vec::new();
        let mut unable = 0;
        for (ix, (item, plan)) in p.items.iter_mut().zip(plans).enumerate() {
            item.agreed = Some(plan.clone());
            match plan {
                _ if !item.approved && checkable(&plan) => item.outcome = Outcome::Skipped,
                Plan::Already(_) => item.outcome = Outcome::Already,
                // Shown as such: nothing is sent.
                Plan::Cannot(why) => {
                    item.outcome = Outcome::Failed(why);
                    unable += 1;
                }
                plan => run.push((ix, plan)),
            }
        }
        self.start_job(id, run, unable, cx);
    }

    /// Tries the failed changes again, as they plan now.
    pub fn retry_failed(&mut self, id: &str, cx: &mut Context<Self>) {
        let plans = self.plans(id, cx);
        let Some(p) = self.get_mut(id) else {
            return;
        };
        if p.state != State::Done {
            return;
        }
        let mut run = Vec::new();
        for (ix, (item, plan)) in p.items.iter_mut().zip(plans).enumerate() {
            if matches!(item.outcome, Outcome::Failed(_)) {
                item.outcome = Outcome::Pending;
                item.agreed = Some(plan.clone());
                // Asked again by the reader: what it does now is agreed.
                run.push((ix, plan));
            }
        }
        if !run.is_empty() {
            self.start_job(id, run, 0, cx);
        }
    }

    /// Runs `run`; `unable` changes failed before it started (they can't be
    /// made), which its notification counts.
    fn start_job(
        &mut self,
        id: &str,
        run: Vec<(usize, Plan)>,
        unable: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self.get_mut(id) else {
            return;
        };
        if run.is_empty() {
            p.state = State::Done;
            p.revision += 1;
            cx.notify();
            return;
        }
        p.state = State::Applying;
        p.progress = Some((0, run.len()));
        p.revision += 1;
        let stop = Arc::new(AtomicBool::new(false));
        let id: SharedString = id.to_owned().into();
        self.stops.insert(id.clone(), stop.clone());
        let job = {
            let id = id.clone();
            cx.spawn(async move |this, cx| {
                super::apply::run(this, id, run, unable, stop, cx).await;
            })
        };
        self.tasks.entry(id).or_default().push(job);
        cx.notify();
    }

    /// Records change `ix`'s outcome as the job reaches it.
    pub(super) fn record(&mut self, id: &str, ix: usize, outcome: Outcome, cx: &mut Context<Self>) {
        if let Some(p) = self.get_mut(id)
            && let Some(item) = p.items.get_mut(ix)
        {
            item.outcome = outcome;
            if let Some((done, _)) = &mut p.progress {
                *done += 1;
            }
            p.revision += 1;
            cx.notify();
        }
    }

    /// The job ended.
    pub(super) fn finish(&mut self, id: &str, cx: &mut Context<Self>) {
        self.stops.remove(id);
        if let Some(p) = self.get_mut(id)
            && p.state == State::Applying
        {
            p.state = State::Done;
            p.progress = None;
            p.revision += 1;
            cx.notify();
        }
    }
}

/// What list `id` holds of `book`, as the model has it.
fn list_fact(lists: &ListsModel, id: hardcover_core::ListId, book: BookId) -> ListFact {
    let Some(list) = lists.list(id) else {
        return if lists.has_loaded() {
            ListFact::NotYours
        } else {
            ListFact::Unknown
        };
    };
    if list.is_owned() {
        return ListFact::Owned;
    }
    let Some(rows) = lists.rows_for(book) else {
        return ListFact::Unknown;
    };
    let rows: Vec<_> = rows.into_iter().filter(|r| r.list_id == id).collect();
    let removal_final = match rows.as_slice() {
        [] => false,
        [row] => list.ranked && row.position.is_none(),
        _ => true,
    };
    ListFact::Known {
        name: list.name.clone(),
        on: !rows.is_empty(),
        removal_final,
    }
}

/// What the Owned list holds of `book`, as the model has it.
fn owned_fact(lists: &ListsModel, book: BookId, entry: Option<&LibraryEntry>) -> OwnedFact {
    let rows = match lists.owned_rows(book) {
        Some(rows) => rows,
        None if lists.has_loaded() && lists.owned_list().is_none() => Vec::new(),
        None => return OwnedFact::Unknown,
    };
    OwnedFact::Known {
        on: !rows.is_empty(),
        beyond_own: editions_beyond_own(
            &rows,
            entry.and_then(|e| e.edition.as_ref()).map(|e| e.id),
        )
        .filter(|_| !rows.is_empty()),
    }
}

/// `n` in base 36.
fn radix36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}
