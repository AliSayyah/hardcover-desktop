//! The activity log: every call an AI assistant made through the app, for
//! the reader to look at afterwards (`Page::AssistantActivity`), with Undo
//! for a change while it is still exact.
//!
//! `tools::dispatch` starts a row when a call arrives (outcome
//! [`Outcome::Running`]) and finishes it with the reply: the summary in the
//! reader's words ([`summary`]), the outcome, whether the call read the
//! reader's private text (notes, their reviews), and for a change the
//! notification's own Undo, shared with it ([`UndoHandle`]). A write that
//! lands after its call ended (`tools::finishing`) amends its row.
//!
//! The rows are kept in the library cache's companions, one row per call
//! (kind [`KIND`]), the last [`KEPT`]; they go with signing out and with an
//! account change, as every companion does. Undo isn't kept: it is a
//! closure over this run's models, so a row from an earlier run has none.
//! Calls made while signed out aren't recorded: there is no library to
//! keep them with.

pub mod summary;
pub mod view;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{App, AppContext as _, Context, Entity, Global, Subscription, Task, WeakEntity};
use hardcover_core::mcp::link::{CallReply, ClientInfo, ErrorKind};
use hardcover_core::{BookId, BookSummary, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::tools::announce::{UndoHandle, assistant_key, assistant_name, key_of};
use crate::library::model::{AccountChanged, LibraryModel};
use crate::resource::Catalog;
use crate::session::SessionScope;
use summary::{capitalised, phrase, touched_private};

/// The companions' kind the rows are kept under.
pub const KIND: &str = "assistant_activity";

/// How many rows are kept: the newest.
pub const KEPT: usize = 1_000;

/// A row's id: when the call started, in milliseconds, made unique.
pub type EntryId = u64;

/// What became of a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "reason", rename_all = "snake_case")]
pub enum Outcome {
    /// Still running: waiting on the reader's answer or on Hardcover.
    Running,
    Done,
    /// A change that was already so: nothing was sent.
    Unchanged,
    Failed(String),
    /// The reader said no to its question.
    Declined,
    TimedOut,
    /// The assistant hung up before the answer.
    Cancelled,
    /// Settings lets this assistant read only.
    NotAllowed,
}

/// One call, as the log shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: EntryId,
    pub at: Timestamp,
    /// The assistant's name as the reader sees it (`assistant_name`).
    pub assistant: String,
    /// Its key (`assistant_key`), for the filter and Settings.
    pub key: String,
    pub tool: String,
    /// What it did, in the reader's words: "Rated “Dune” 4 stars".
    pub summary: String,
    /// The book the summary names, which the row opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub book: Option<BookSummary>,
    pub outcome: Outcome,
    /// It read the reader's private text: notes, their own reviews.
    #[serde(default)]
    pub private: bool,
}

/// What a call's row starts with.
pub struct Started {
    pub assistant: String,
    pub key: String,
    pub tool: String,
    pub summary: String,
    pub book: Option<BookSummary>,
}

/// What a call's row ends with.
pub struct Finished {
    pub summary: String,
    pub book: Option<BookSummary>,
    pub outcome: Outcome,
    pub private: bool,
    pub undo: Option<UndoHandle>,
}

pub struct ActivityModel {
    session: SessionScope,
    /// Oldest first.
    entries: Vec<Entry>,
    /// Each row's Undo, this run only.
    undos: HashMap<EntryId, UndoHandle>,
    last_id: EntryId,
    revision: u64,
    _hydrate: Task<()>,
    _subscriptions: Vec<Subscription>,
}

struct ActivityGlobal(WeakEntity<ActivityModel>);

impl Global for ActivityGlobal {}

impl ActivityModel {
    /// Creates the model for a new workspace, replacing any earlier one,
    /// and reads the rows kept from earlier runs. The caller owns it.
    pub fn init(
        session: SessionScope,
        library: &Entity<LibraryModel>,
        cx: &mut App,
    ) -> Entity<Self> {
        let model = cx.new(|cx: &mut Context<Self>| {
            let subscriptions =
                vec![
                    cx.subscribe(library, |this: &mut Self, _, _: &AccountChanged, cx| {
                        // The rows were another account's: the cache dropped
                        // them, and their Undo would act on this one's models.
                        this._hydrate = Task::ready(());
                        this.entries.clear();
                        this.undos.clear();
                        this.revision += 1;
                        cx.notify();
                    }),
                ];
            let hydrate = hydrate(&session, cx);
            Self {
                session,
                entries: Vec::new(),
                undos: HashMap::new(),
                last_id: 0,
                revision: 0,
                _hydrate: hydrate,
                _subscriptions: subscriptions,
            }
        });
        cx.set_global(ActivityGlobal(model.downgrade()));
        model
    }

    /// The workspace's model, once signed in.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<ActivityGlobal>()?.0.upgrade()
    }

    /// Every row, oldest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Bumped whenever a row is added or changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Row `id`'s Undo, while it is still exact.
    pub fn undo(&self, id: EntryId, cx: &App) -> Option<&UndoHandle> {
        self.undos.get(&id).filter(|undo| undo.available(cx))
    }

    /// The assistants in the log, as `(key, name)`, the most recently seen
    /// first.
    pub fn assistants(&self) -> Vec<(String, String)> {
        let mut seen: Vec<(String, String)> = Vec::new();
        for entry in self.entries.iter().rev() {
            if !seen.iter().any(|(key, _)| *key == entry.key) {
                seen.push((entry.key.clone(), entry.assistant.clone()));
            }
        }
        seen
    }

    /// Starts a call's row; its id, to finish it with.
    pub fn start(&mut self, started: Started, cx: &mut Context<Self>) -> EntryId {
        let id = self.next_id();
        self.entries.push(Entry {
            id,
            at: chrono::Utc::now(),
            assistant: started.assistant,
            key: started.key,
            tool: started.tool,
            summary: started.summary,
            book: started.book,
            outcome: Outcome::Running,
            private: false,
        });
        self.trim();
        self.changed(cx);
        id
    }

    /// Records what the reader applied of `assistant`'s proposal (no call
    /// of its own: the reader pressed Apply), with the batch's Undo.
    pub fn record_applied(
        &mut self,
        assistant: &str,
        summary: String,
        undo: Option<UndoHandle>,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_id();
        let entry = Entry {
            id,
            at: chrono::Utc::now(),
            assistant: assistant.to_owned(),
            key: key_of(assistant),
            tool: "propose_changes".to_owned(),
            summary,
            book: None,
            outcome: Outcome::Done,
            private: false,
        };
        self.entries.push(entry.clone());
        if let Some(undo) = undo {
            self.undos.insert(id, undo);
        }
        self.save(entry);
        self.trim();
        self.changed(cx);
    }

    /// Ends row `id` with what became of its call, and keeps it.
    pub fn finish(&mut self, id: EntryId, finished: Finished, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return;
        };
        entry.summary = finished.summary;
        if finished.book.is_some() {
            entry.book = finished.book;
        }
        entry.outcome = finished.outcome;
        entry.private |= finished.private;
        let saved = entry.clone();
        match finished.undo {
            Some(undo) => {
                self.undos.insert(id, undo);
            }
            None => {
                self.undos.remove(&id);
            }
        }
        self.save(saved);
        self.changed(cx);
    }

    /// Changes row `id`, already ended, to what happened after its call
    /// ended (a write that landed late, or failed).
    fn amend(
        &mut self,
        id: EntryId,
        summary: String,
        outcome: Outcome,
        book: Option<BookSummary>,
        undo: Option<UndoHandle>,
        cx: &mut Context<Self>,
    ) {
        self.finish(
            id,
            Finished {
                summary,
                book,
                outcome,
                private: false,
                undo,
            },
            cx,
        );
    }

    /// Whether row `id` has ended.
    pub fn has_ended(&self, id: EntryId) -> bool {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .is_none_or(|e| e.outcome != Outcome::Running)
    }

    fn next_id(&mut self) -> EntryId {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let newest = self.entries.last().map_or(0, |e| e.id);
        self.last_id = now.max(self.last_id + 1).max(newest + 1);
        self.last_id
    }

    /// Keeps the newest [`KEPT`] rows, in memory and in the cache.
    fn trim(&mut self) {
        let over = self.entries.len().saturating_sub(KEPT);
        for gone in self.entries.drain(..over) {
            self.undos.remove(&gone.id);
            let key = row_key(gone.id);
            self.session
                .cache_write(move |cache| cache.remove_companion(KIND, &key));
        }
    }

    fn save(&self, entry: Entry) {
        let key = row_key(entry.id);
        self.session
            .cache_write(move |cache| cache.save_companion(KIND, &key, &entry));
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        cx.notify();
    }

    /// Takes in the rows kept from earlier runs, beside any made since
    /// launch. A row an earlier run left running (the app quit meanwhile)
    /// reads as cancelled.
    fn take_in(&mut self, kept: Vec<Entry>, cx: &mut Context<Self>) {
        for mut entry in kept {
            if self.entries.iter().any(|e| e.id == entry.id) {
                continue;
            }
            if entry.outcome == Outcome::Running {
                entry.outcome = Outcome::Cancelled;
            }
            self.entries.push(entry);
        }
        self.entries.sort_by_key(|e| e.id);
        self.trim();
        self.changed(cx);
    }
}

/// One call's place in the log, which its handler's context carries: what
/// its notification said and the Undo it offered, and its row. Every
/// method does nothing without a row (signed out; a proposal's own writes,
/// which the proposal's row stands for).
#[derive(Default)]
pub struct CallRecord {
    row: Option<EntryId>,
    tool: String,
    arguments: Map<String, Value>,
    /// The book the arguments named, as it was when the call came: a
    /// removed book is gone from the library by its end.
    book: Option<BookSummary>,
    /// The call's notification, without the assistant's name: "rated
    /// “Dune” 4 stars".
    said: Option<String>,
    undo: Option<UndoHandle>,
}

/// [`CallRecord`], shared by the call's context and `dispatch`.
pub type Recorder = Rc<RefCell<CallRecord>>;

impl CallRecord {
    /// Starts the row of `client`'s call of `tool` with `arguments`.
    pub fn begin(
        client: &ClientInfo,
        tool: &str,
        arguments: &Map<String, Value>,
        cx: &mut App,
    ) -> Recorder {
        let book = book_named(arguments, None, cx);
        let mut record = CallRecord {
            row: None,
            tool: tool.to_owned(),
            arguments: arguments.clone(),
            book: book.clone(),
            said: None,
            undo: None,
        };
        if let Some(model) = ActivityModel::global(cx) {
            let title = book.as_ref().map(|b| b.title.clone());
            let started = Started {
                assistant: assistant_name(client),
                key: assistant_key(client),
                tool: tool.to_owned(),
                summary: phrase(tool, arguments, None, title.as_deref()).asked_text(),
                book,
            };
            record.row = Some(model.update(cx, |m, cx| m.start(started, cx)));
        }
        Rc::new(RefCell::new(record))
    }

    /// Ends the row with the call's reply.
    pub fn finish(record: &Recorder, reply: &CallReply, cx: &mut App) {
        let outcome = match reply {
            Ok(output) if output.structured.get("changed") == Some(&Value::Bool(false)) => {
                Outcome::Unchanged
            }
            Ok(_) => Outcome::Done,
            Err(e) => match e.kind {
                ErrorKind::Declined => Outcome::Declined,
                ErrorKind::Timeout => Outcome::TimedOut,
                _ => Outcome::Failed(e.message.clone()),
            },
        };
        let output = reply.as_ref().ok().map(|o| &o.structured);
        Self::end(record, outcome, output, cx);
    }

    /// Ends the row as the reader's settings refused it.
    pub fn refused(record: &Recorder, cx: &mut App) {
        Self::end(record, Outcome::NotAllowed, None, cx);
    }

    /// Ends the row of a call that ended with no reply: the assistant hung
    /// up, or the call ran out of time (`timed_out`).
    pub fn abandoned(record: &Recorder, timed_out: bool, cx: &mut App) {
        let outcome = if timed_out {
            Outcome::TimedOut
        } else {
            Outcome::Cancelled
        };
        Self::end(record, outcome, None, cx);
    }

    fn end(record: &Recorder, outcome: Outcome, output: Option<&Value>, cx: &mut App) {
        let (row, finished) = {
            let r = record.borrow();
            let Some(row) = r.row else {
                return;
            };
            let book = book_named(&r.arguments, output, cx).or_else(|| r.book.clone());
            let title = book.as_ref().map(|b| b.title.clone());
            let phrase = phrase(&r.tool, &r.arguments, output, title.as_deref());
            let summary = match (&outcome, &r.said) {
                // The notification says exactly what changed.
                (_, Some(said)) => capitalised(said),
                (Outcome::Done, None) => phrase.done,
                _ => phrase.asked_text(),
            };
            let outcome = match (&outcome, &r.said) {
                // A change announced after its call ended still happened.
                (Outcome::Cancelled | Outcome::TimedOut, Some(_)) => Outcome::Done,
                _ => outcome,
            };
            (
                row,
                Finished {
                    summary,
                    book,
                    private: output.is_some_and(|o| touched_private(&r.tool, o)),
                    outcome,
                    undo: r.undo.clone(),
                },
            )
        };
        if let Some(model) = ActivityModel::global(cx) {
            model.update(cx, |m, cx| m.finish(row, finished, cx));
        }
    }

    /// The call's change was announced, saying `said`, with `undo`. One
    /// announced after the call ended amends its row: it happened.
    pub fn announced(record: &Recorder, said: &str, undo: Option<UndoHandle>, cx: &mut App) {
        let row = {
            let mut r = record.borrow_mut();
            r.said = Some(said.to_owned());
            r.undo = undo.clone();
            r.row
        };
        let Some(row) = row else {
            return;
        };
        let Some(model) = ActivityModel::global(cx) else {
            return;
        };
        if model.read(cx).has_ended(row) {
            let book = record.borrow().book.clone();
            model.update(cx, |m, cx| {
                m.amend(row, capitalised(said), Outcome::Done, book, undo, cx);
            });
        }
    }

    /// The call's change failed with `message` after the call ended: its
    /// row says so.
    pub fn failed_late(record: &Recorder, message: &str, cx: &mut App) {
        let Some(row) = record.borrow().row else {
            return;
        };
        let Some(model) = ActivityModel::global(cx) else {
            return;
        };
        if model.read(cx).has_ended(row) {
            let summary = {
                let r = record.borrow();
                let title = r.book.as_ref().map(|b| b.title.clone());
                phrase(&r.tool, &r.arguments, None, title.as_deref()).asked_text()
            };
            model.update(cx, |m, cx| {
                m.amend(
                    row,
                    summary,
                    Outcome::Failed(message.to_owned()),
                    None,
                    None,
                    cx,
                );
            });
        }
    }
}

/// The book a call names (its `book_id` argument, else its answer's), as
/// the library or the catalogue has it.
fn book_named(
    arguments: &Map<String, Value>,
    output: Option<&Value>,
    cx: &App,
) -> Option<BookSummary> {
    let id = arguments
        .get("book_id")
        .or_else(|| output?.get("book_id"))
        .and_then(Value::as_i64)
        .map(BookId::new)?;
    let library = LibraryModel::global(cx)
        .and_then(|m| m.read(cx).entry_for_book(id).map(|e| e.book.clone()));
    library.or_else(|| {
        let catalog = Catalog::global(cx)?;
        let details = catalog.details.read(cx);
        details.resource().value(&id).map(|d| d.summary.clone())
    })
}

/// A row's key in the companions table: its id, padded so the keys sort.
fn row_key(id: EntryId) -> String {
    format!("{id:020}")
}

/// Reads the rows kept from earlier runs.
fn hydrate(session: &SessionScope, cx: &mut Context<ActivityModel>) -> Task<()> {
    let Some(worker) = session.cache_worker() else {
        return Task::ready(());
    };
    let read = worker.ask(|cache| cache.load_companions::<Entry>(KIND));
    cx.spawn(async move |this, cx| {
        let rows = match read.await {
            Some(Ok(rows)) => rows,
            Some(Err(e)) => {
                eprintln!("hardcover: could not read the assistants' activity: {e}");
                return;
            }
            None => return,
        };
        let kept = rows.into_iter().map(|(_, entry)| entry).collect();
        let _ = this.update(cx, |this, cx| this.take_in(kept, cx));
    })
}
