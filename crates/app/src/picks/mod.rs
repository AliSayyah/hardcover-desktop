//! Pages an assistant builds in the window (`show_books`): a title, an
//! intro and the books it picked, each with why. Nothing of it is
//! Hardcover's or written to it; the books' details are the catalogue's
//! (`resource::Catalog::picks`).
//!
//! [`PicksModel`] keeps the last [`KEPT`] pages of the session in memory,
//! so Back finds them; an older one's page says it is gone. The workspace
//! makes it on signing in and it goes with the session.

mod view;

use std::collections::VecDeque;
use std::sync::Arc;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, WeakEntity};
use hardcover_core::BookId;
use hardcover_core::mcp::catalogue::Pick;

use crate::resource::Catalog;

pub use view::PicksView;

/// Pages kept: Back reaches this many of an assistant's pages.
pub const KEPT: usize = 10;

/// One of an assistant's pages, for this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PicksId(u64);

impl PicksId {
    /// The first page a session opens (tests).
    #[cfg(test)]
    pub const fn first() -> Self {
        Self(1)
    }
}

/// What an assistant put on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Picks {
    pub id: PicksId,
    pub title: SharedString,
    pub intro: Option<SharedString>,
    /// Who picked them, as notifications name it ("Claude Code").
    pub assistant: SharedString,
    /// In the assistant's order, each once, with why.
    pub books: Vec<(BookId, Option<SharedString>)>,
}

impl Picks {
    pub fn ids(&self) -> Vec<BookId> {
        self.books.iter().map(|(id, _)| *id).collect()
    }
}

/// The session's assistant pages, the newest last.
#[derive(Default)]
pub struct PicksModel {
    next: u64,
    kept: VecDeque<Arc<Picks>>,
}

struct PicksGlobal(WeakEntity<PicksModel>);

impl Global for PicksGlobal {}

impl PicksModel {
    /// Creates the model for a new workspace, replacing any earlier one.
    /// The caller owns it.
    pub fn init(cx: &mut App) -> Entity<Self> {
        let model = cx.new(|_| Self::default());
        cx.set_global(PicksGlobal(model.downgrade()));
        model
    }

    /// Forgets the workspace's model, on signing out.
    pub fn release(cx: &mut App) {
        if cx.has_global::<PicksGlobal>() {
            cx.remove_global::<PicksGlobal>();
        }
    }

    /// The workspace's model, once signed in.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<PicksGlobal>()?.0.upgrade()
    }

    /// Keeps a new page, forgetting the oldest past [`KEPT`] (and its
    /// books in the catalogue).
    pub fn add(
        &mut self,
        title: String,
        intro: Option<String>,
        assistant: String,
        books: Vec<Pick>,
        cx: &mut Context<Self>,
    ) -> PicksId {
        self.next += 1;
        let id = PicksId(self.next);
        self.kept.push_back(Arc::new(Picks {
            id,
            title: title.into(),
            intro: intro.map(Into::into),
            assistant: assistant.into(),
            books: books
                .into_iter()
                .map(|p| (p.book, p.reason.map(Into::into)))
                .collect(),
        }));
        while self.kept.len() > KEPT {
            if let Some(old) = self.kept.pop_front()
                && let Some(catalog) = Catalog::global(cx)
            {
                catalog.picks.update(cx, |s, cx| s.remove(&old.id, cx));
            }
        }
        cx.notify();
        id
    }

    /// Page `id`, while it is kept.
    pub fn get(&self, id: PicksId) -> Option<&Arc<Picks>> {
        self.kept.iter().find(|p| p.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn only_the_last_pages_are_kept(cx: &mut TestAppContext) {
        let model = cx.update(PicksModel::init);
        let pick = |n: i64| Pick {
            book: BookId::new(n),
            reason: (n % 2 == 0).then(|| format!("Reason {n}")),
        };
        let ids: Vec<PicksId> = (0..=KEPT)
            .map(|n| {
                model.update(cx, |m, cx| {
                    m.add(
                        format!("Page {n}"),
                        None,
                        "Claude Code".into(),
                        vec![pick(1), pick(2)],
                        cx,
                    )
                })
            })
            .collect();
        model.read_with(cx, |m, _| {
            assert!(m.get(ids[0]).is_none(), "the oldest went");
            let last = m.get(ids[KEPT]).unwrap();
            assert_eq!(last.title, format!("Page {KEPT}"));
            assert_eq!(last.ids(), [BookId::new(1), BookId::new(2)]);
            assert_eq!(last.books[1].1.as_deref(), Some("Reason 2"));
            assert_eq!(m.kept.len(), KEPT);
        });
        cx.update(PicksModel::release);
        assert!(cx.update(|cx| PicksModel::global(cx)).is_none());
    }
}
