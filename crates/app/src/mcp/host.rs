//! Listening for assistants while Settings' switch is on, and handing their
//! calls to the foreground.
//!
//! Threads, from the socket to the reply:
//! - `mcp-listener` accepts connections; each is served on an `mcp-call`
//!   thread of its own (`hardcover_core::mcp::link::Listener`), which reads
//!   the request and waits for the reply, watching for the caller hanging up
//!   and for the tool's timeout.
//! - The call crosses to the foreground on a channel, where
//!   [`super::tools::dispatch`] starts its handler. Handlers never block:
//!   they read the models, or run core calls through `SessionScope::run` on
//!   the I/O threads, and their reply goes back to the call's thread. A call
//!   that times out or is cancelled drops its handler's task.
//! - Binding and unbinding the socket are file calls, so they run on the I/O
//!   threads too, one at a time; quick toggles of the switch end in the
//!   state it was left in.

use std::path::PathBuf;

use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task};
use hardcover_core::mcp::link::{CallRequest, Listener, Responder, Serving};

use super::LaunchCommand;
use crate::io::{self, Priority};
use crate::preferences::AppPreferences;

/// Whether the app answers assistants, for Settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listening {
    /// The switch is off.
    Off,
    /// Binding the socket.
    Starting,
    On,
    /// The socket couldn't be bound, or this copy may not bind it (the
    /// check for another running copy failed); the message, with its cause.
    Failed(SharedString),
}

/// The listener's state, as a global entity Settings observes.
pub struct McpHost {
    /// Why this copy may not listen: the instance claim failed with this
    /// error, so another copy may be answering on the socket.
    claim: Result<(), String>,
    /// What the switch says.
    wanted: bool,
    listening: Listening,
    serving: Option<Serving>,
    /// A bind or an unbind is running on the I/O threads.
    busy: bool,
    /// Where calls go to reach the foreground.
    calls: async_channel::Sender<(CallRequest, Responder)>,
    /// How assistants start this copy, once worked out.
    command: Option<LaunchCommand>,
    _preferences: Subscription,
    _dispatch: Task<()>,
}

struct HostGlobal(Entity<McpHost>);

impl Global for HostGlobal {}

/// Starts following the switch. `claim` is the instance claim's outcome
/// (always `Ok` in the demo): when it failed, another copy may be answering
/// on the socket, which must then be neither bound nor deleted, and
/// Settings says why with the claim's error. `exe` is the running
/// executable, resolved at startup.
pub fn init(claim: Result<(), String>, exe: Option<PathBuf>, cx: &mut App) {
    let preferences = AppPreferences::global(cx).clone();
    let host = cx.new(|cx| {
        let (calls, incoming) = async_channel::unbounded::<(CallRequest, Responder)>();
        let dispatch = cx.spawn(async move |_, cx| {
            while let Ok((request, responder)) = incoming.recv().await {
                cx.update(|cx| super::tools::dispatch(request, responder, cx));
            }
        });
        let wanted = preferences.read(cx).ai_assistants();
        let mut host = McpHost::new(claim, calls, dispatch, &preferences, cx);
        host.set_wanted(wanted, cx);
        host.find_command(exe, cx);
        host
    });
    cx.set_global(HostGlobal(host));
}

impl McpHost {
    fn new(
        claim: Result<(), String>,
        calls: async_channel::Sender<(CallRequest, Responder)>,
        dispatch: Task<()>,
        preferences: &Entity<crate::preferences::PreferencesModel>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            claim,
            wanted: false,
            listening: Listening::Off,
            serving: None,
            busy: false,
            calls,
            command: None,
            _preferences: cx.observe(preferences, |this, preferences, cx| {
                let wanted = preferences.read(cx).ai_assistants();
                this.set_wanted(wanted, cx);
            }),
            _dispatch: dispatch,
        }
    }

    /// The app's host, once `init` ran.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<HostGlobal>().map(|g| g.0.clone())
    }

    pub fn listening(&self) -> &Listening {
        &self.listening
    }

    /// How assistants start this copy; `None` until worked out, or if the
    /// executable couldn't be found.
    pub fn command(&self) -> Option<&LaunchCommand> {
        self.command.as_ref()
    }

    fn set_wanted(&mut self, wanted: bool, cx: &mut Context<Self>) {
        if wanted != self.wanted || self.listening == Listening::Off {
            self.wanted = wanted;
            self.reconcile(cx);
        }
    }

    /// Moves towards what the switch says, one bind or unbind at a time.
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            // The one running calls back here as it ends.
            return;
        }
        if !self.wanted {
            self.listening = Listening::Off;
            if let Some(serving) = self.serving.take() {
                self.busy = true;
                let stopped = io::run(Priority::Interactive, move || serving.stop());
                cx.spawn(async move |this, cx| {
                    stopped.await;
                    let _ = this.update(cx, |this, cx| {
                        this.busy = false;
                        this.reconcile(cx);
                    });
                })
                .detach();
            }
            cx.notify();
            return;
        }
        if let Err(why) = &self.claim {
            self.listening = Listening::Failed(
                format!(
                    "Couldn't start listening for assistants: the check for another \
                     running copy of Hardcover Desktop failed ({why}). Restart the app \
                     to try again."
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.serving.is_some() {
            self.listening = Listening::On;
            cx.notify();
            return;
        }
        self.busy = true;
        self.listening = Listening::Starting;
        let calls = self.calls.clone();
        let bound = io::run(Priority::Interactive, move || {
            let path = super::socket_path().map_err(|e| e.to_string())?;
            let listener = Listener::bind(&path).map_err(|e| e.to_string())?;
            listener
                .serve(move |request, responder| {
                    // The foreground gone (the app quitting): dropping the
                    // responder answers that the call couldn't be taken.
                    let _ = calls.send_blocking((request, responder));
                })
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let bound = bound.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match bound {
                    Some(Ok(serving)) => this.serving = Some(serving),
                    // Turned off meanwhile: nothing to say.
                    Some(Err(_)) if !this.wanted => {}
                    Some(Err(e)) => {
                        eprintln!("hardcover: can't listen for AI assistants: {e}");
                        this.listening = Listening::Failed(
                            format!("Couldn't start listening for assistants: {e}.").into(),
                        );
                        cx.notify();
                        // Stays failed until the switch is turned off and on.
                        return;
                    }
                    None => {}
                }
                this.reconcile(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Works out the launcher (it reads the AppImage's header) off the UI
    /// thread.
    fn find_command(&mut self, exe: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(exe) = exe else {
            return;
        };
        let found = io::run(Priority::Background, move || {
            hardcover_core::update::launcher_path(&exe)
        });
        cx.spawn(async move |this, cx| {
            if let Some(program) = found.await {
                let _ = this.update(cx, |this, cx| {
                    this.command = Some(LaunchCommand { program });
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use hardcover_core::prefs::Preferences;

    use super::{Listening, McpHost};

    #[gpui_kit::test]
    fn a_failed_instance_claim_is_an_error_with_its_cause(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let preferences = Preferences {
                ai_assistants: true,
                ..Preferences::default()
            };
            crate::preferences::init(preferences, None, cx);
            super::init(
                Err("instance.lock: No space left on device".into()),
                None,
                cx,
            );
        });
        cx.run_until_parked();
        let listening = cx.update(|cx| McpHost::global(cx).unwrap().read(cx).listening().clone());
        let Listening::Failed(why) = listening else {
            panic!("{listening:?}");
        };
        assert!(why.starts_with("Couldn't start listening"), "{why}");
        assert!(why.contains("No space left on device"), "{why}");
    }
}
