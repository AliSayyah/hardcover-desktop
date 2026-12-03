//! Waiting for what the app is loading, until the call's deadline.
//!
//! A tool whose data is held by a model answers at once when the model
//! holds a copy (from this run or the last launch's), asking it meanwhile
//! to fetch a stale one again, for the next call. When there is none it
//! asks the model to load, then waits: woken by the model (its `notify`)
//! or the catalogue store (`SharedChanged`), it checks again, and gives up
//! at the deadline with a message that says why.
//!
//! A check must settle on its own once nothing is on its way: a request
//! that never went out (no scope, a session that ended, no more pages)
//! lands no event, so "nothing in flight and no value" is an answer too.

use std::time::Instant;

use gpui_kit::{App, AsyncApp, Entity, FutureExt as _, Subscription};
use hardcover_core::mcp::link::CallError;

use crate::resource::catalog::{Shared, SharedChanged};

/// What wakes a waiter: the entities it watches.
pub struct Watch {
    wake: async_channel::Sender<()>,
    woken: async_channel::Receiver<()>,
    subscriptions: Vec<Subscription>,
}

impl Watch {
    pub fn new() -> Self {
        let (wake, woken) = async_channel::unbounded();
        Self {
            wake,
            woken,
            subscriptions: Vec::new(),
        }
    }

    /// Wakes on `model`'s `notify`.
    pub fn model<T: 'static>(mut self, model: &Entity<T>, cx: &mut App) -> Self {
        let wake = self.wake.clone();
        self.subscriptions.push(cx.observe(model, move |_, _| {
            let _ = wake.try_send(());
        }));
        self
    }

    /// Wakes on any change in a catalogue store.
    pub fn shared<K, V>(mut self, store: &Entity<Shared<K, V>>, cx: &mut App) -> Self
    where
        K: Clone + 'static,
        V: 'static,
    {
        let wake = self.wake.clone();
        self.subscriptions
            .push(cx.subscribe(store, move |_, _: &SharedChanged<K>, _| {
                let _ = wake.try_send(());
            }));
        self
    }

    /// Checks with `check` until it answers (`Some`), each time something
    /// watched changes, or until `deadline`, when the call fails with
    /// `slow`.
    pub async fn until<T>(
        self,
        deadline: Instant,
        cx: &mut AsyncApp,
        mut check: impl FnMut(&mut App) -> Option<Result<T, CallError>>,
        slow: &str,
    ) -> Result<T, CallError> {
        loop {
            if let Some(answer) = cx.update(&mut check) {
                return answer;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(CallError::failed(slow));
            }
            let executor = cx.background_executor().clone();
            // A change wakes it; the timer only bounds the wait.
            let _ = self.woken.recv().with_timeout(left, &executor).await;
        }
    }
}

/// The message for a slow answer: "Hardcover is slow to answer just now:
/// `what` didn't arrive in time. Try again."
pub fn slow(what: &str) -> String {
    format!("Hardcover is slow to answer just now: {what} didn't arrive in time. Try again.")
}
