//! The internal protocol between `hardcover-desktop mcp` and the running app.
//!
//! One newline-terminated JSON request per connection, then one reply, then
//! the connection closes. A connection is opened per call, so an app
//! restarted for an update is found again on the next one.
//!
//! - The request ([`CallRequest`]): `{"version": 1, "tool": "library",
//!   "arguments": {…}, "client": {"name": …, "version": …}}`. `client` is the
//!   assistant's own name for itself, for the app's notifications.
//! - The reply ([`CallReply`]): `{"ok": {"structured": {…}, "text": "…"}}`,
//!   or `{"error": {"kind": "…", "message": "…"}}` ([`CallError`]).
//!
//! The caller keeps its end open until the reply comes: closing it is how a
//! call is cancelled ([`Responder::is_cancelled`]). The app answers a
//! request it can't (a newer [`LINK_VERSION`], a tool it doesn't know:
//! the binary on disk was updated and the app wasn't restarted) with
//! [`ErrorKind::Outdated`], and a call that outlasts its tool's timeout with
//! [`ErrorKind::Timeout`].
//!
//! [`SocketBackend`] is the server's end; [`Listener`] the app's.

use std::io::{self, BufRead as _, BufReader, ErrorKind as IoErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::catalogue::{self, Tool};
use super::server::{Backend, ToolCall, ToolOutput};

/// The version of the requests this build sends and understands.
pub const LINK_VERSION: u32 = 1;

/// The most a request may hold. Arguments are small.
const MAX_REQUEST: u64 = 1024 * 1024;
/// The most a reply may hold: a page of the library is far below it.
const MAX_REPLY: u64 = 16 * 1024 * 1024;
/// How long the app waits for a connection's request.
const REQUEST_WAIT: Duration = Duration::from_secs(5);
/// How often a wait looks up from its read to check for a cancel.
const POLL: Duration = Duration::from_millis(200);
/// How much longer than the tool's own timeout the server waits for the
/// app's reply, which by then says it timed out.
const REPLY_GRACE: Duration = Duration::from_secs(5);

/// What the app says when it can't answer a call because the binary was
/// updated and it wasn't restarted.
pub const OUTDATED: &str = "Restart Hardcover Desktop to finish updating.";
/// What a call says with the app closed.
pub const NOT_RUNNING: &str = "Hardcover Desktop isn't running. Open it, then try again.";
/// What a call says with the app open and AI assistants off in Settings.
pub const DISABLED: &str = "AI assistants are turned off in Hardcover Desktop. \
    Turn them on in Settings, then try again.";

/// The assistant making a call, as it named itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
}

impl ClientInfo {
    /// A client that didn't say who it is.
    #[must_use]
    pub fn unknown() -> Self {
        Self {
            name: "An assistant".into(),
            version: None,
        }
    }
}

/// One call, as sent to the app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallRequest {
    pub version: u32,
    pub tool: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    pub client: ClientInfo,
}

/// Why a call failed. Every kind reaches the model as a tool error with its
/// message; the kind is for the app's own handling and for tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The app isn't running.
    NotRunning,
    /// The app runs, with AI assistants off.
    Disabled,
    /// The app is older than this binary (`OUTDATED`).
    Outdated,
    /// No account is signed in to the app.
    NotSignedIn,
    /// The arguments are wrong.
    InvalidArguments,
    /// The call took longer than its tool's timeout.
    Timeout,
    /// The reader turned down, in the app, a change the assistant asked for.
    Declined,
    /// Anything else: Hardcover failed, the book isn't in the library.
    #[serde(other)]
    Failed,
}

/// A failed call: its kind and the message for the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallError {
    pub kind: ErrorKind,
    pub message: String,
}

impl CallError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// [`ErrorKind::Failed`] with `message`.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Failed, message)
    }
}

/// The app's answer to a call.
pub type CallReply = Result<ToolOutput, CallError>;

/// [`CallReply`] on the wire.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireReply {
    Ok(ToolOutput),
    Error(CallError),
}

impl From<CallReply> for WireReply {
    fn from(reply: CallReply) -> Self {
        match reply {
            Ok(output) => Self::Ok(output),
            Err(error) => Self::Error(error),
        }
    }
}

impl From<WireReply> for CallReply {
    fn from(reply: WireReply) -> Self {
        match reply {
            WireReply::Ok(output) => Ok(output),
            WireReply::Error(error) => Err(error),
        }
    }
}

// ----- the server's end -----

/// Calls the app over its socket, one connection per call.
pub struct SocketBackend {
    socket: PathBuf,
    /// The app's `instance.sock`, to tell "closed" from "assistants off";
    /// `None` for the demo, which has none.
    instance: Option<PathBuf>,
}

impl SocketBackend {
    #[must_use]
    pub fn new(socket: PathBuf, instance: Option<PathBuf>) -> Self {
        Self { socket, instance }
    }

    /// Why nothing listens on the socket: the app is closed, or it runs
    /// with assistants off (its instance socket answers).
    fn not_listening(&self) -> CallError {
        match &self.instance {
            Some(instance) if UnixStream::connect(instance).is_ok() => {
                CallError::new(ErrorKind::Disabled, DISABLED)
            }
            _ => CallError::new(ErrorKind::NotRunning, NOT_RUNNING),
        }
    }

    fn exchange(&self, call: &ToolCall, cancelled: &AtomicBool) -> CallReply {
        let tool = catalogue::tool(&call.tool);
        // Only the app's own socket: one in a directory someone else made
        // (the demo's, in a shared temporary directory) could be anyone's.
        if let Some(dir) = self.socket.parent() {
            match std::fs::symlink_metadata(dir) {
                Ok(meta) if is_private(&meta) => {}
                Ok(_) => {
                    return Err(CallError::failed(format!(
                        "{} isn't private to you, so it can't be trusted to reach Hardcover Desktop.",
                        dir.display()
                    )));
                }
                Err(e) if e.kind() == IoErrorKind::NotFound => {
                    return Err(self.not_listening());
                }
                Err(e) => {
                    return Err(CallError::failed(format!(
                        "Couldn't reach Hardcover Desktop: {e}."
                    )));
                }
            }
        }
        let mut stream = match UnixStream::connect(&self.socket) {
            Ok(stream) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    IoErrorKind::NotFound | IoErrorKind::ConnectionRefused
                ) =>
            {
                return Err(self.not_listening());
            }
            Err(e) => {
                return Err(CallError::failed(format!(
                    "Couldn't reach Hardcover Desktop: {e}."
                )));
            }
        };
        let request = CallRequest {
            version: LINK_VERSION,
            tool: call.tool.clone(),
            arguments: call.arguments.clone(),
            client: call.client.clone(),
        };
        let lost = |e: io::Error| {
            CallError::failed(format!(
                "Lost the connection to Hardcover Desktop ({e}). Try again."
            ))
        };
        let mut line =
            serde_json::to_vec(&request).map_err(|e| CallError::failed(e.to_string()))?;
        line.push(b'\n');
        stream.set_write_timeout(Some(REQUEST_WAIT)).map_err(lost)?;
        stream.write_all(&line).map_err(lost)?;
        stream.flush().map_err(lost)?;

        let deadline =
            Instant::now() + tool.map_or(Duration::from_secs(60), |t| t.timeout) + REPLY_GRACE;
        stream.set_read_timeout(Some(POLL)).map_err(lost)?;
        let mut reader = BufReader::new(stream.take(MAX_REPLY));
        let mut reply = Vec::new();
        loop {
            match reader.read_until(b'\n', &mut reply) {
                Ok(_) => break,
                Err(e) if matches!(e.kind(), IoErrorKind::WouldBlock | IoErrorKind::TimedOut) => {
                    // Dropping the stream tells the app the call was cancelled.
                    if cancelled.load(Ordering::Acquire) {
                        return Err(CallError::failed("Cancelled."));
                    }
                    if Instant::now() >= deadline {
                        return Err(CallError::new(
                            ErrorKind::Timeout,
                            "Hardcover Desktop didn't answer in time. Try again.",
                        ));
                    }
                }
                Err(e) if e.kind() == IoErrorKind::Interrupted => {}
                Err(e) => return Err(lost(e)),
            }
        }
        if reply.is_empty() {
            // The app closed the connection without a word: it quit, or
            // stopped listening, meanwhile.
            return Err(CallError::failed(
                "Hardcover Desktop closed the connection without answering. Try again.",
            ));
        }
        serde_json::from_slice::<WireReply>(&reply).map_or_else(
            |_| {
                Err(CallError::new(
                    ErrorKind::Outdated,
                    "Hardcover Desktop answered in a way this version doesn't understand. \
                     Restart it to finish updating.",
                ))
            },
            CallReply::from,
        )
    }
}

impl Backend for SocketBackend {
    fn call(&self, call: &ToolCall, cancelled: &AtomicBool) -> CallReply {
        self.exchange(call, cancelled)
    }
}

// ----- the app's end -----

/// The app's socket, bound. [`Listener::serve`] answers it.
pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
    /// The socket file's inode, so the listener only ever removes its own.
    inode: u64,
}

impl Listener {
    /// Binds `path` inside its own private directory: the socket's parent
    /// is made (0700) if missing, must be a directory of this user's, and is
    /// set to 0700 if it isn't. Binding inside it leaves no moment when
    /// someone else could connect, or swap the socket. A socket file nobody
    /// answers on is replaced.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory isn't this user's, another process
    /// answers on `path`, or the socket can't be bound.
    pub fn bind(path: &Path) -> io::Result<Self> {
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("the socket has no directory"))?;
        let before = private_dir(dir)?;
        match std::fs::symlink_metadata(path) {
            Ok(existing) => {
                if UnixStream::connect(path).is_ok() {
                    return Err(io::Error::new(
                        IoErrorKind::AddrInUse,
                        "another copy of the app answers assistants",
                    ));
                }
                if !std::os::unix::fs::FileTypeExt::is_socket(&existing.file_type()) {
                    return Err(io::Error::new(
                        IoErrorKind::AlreadyExists,
                        format!("{} is in the way", path.display()),
                    ));
                }
                // A socket left by a copy that ended without removing it.
                std::fs::remove_file(path)?;
            }
            Err(e) if e.kind() == IoErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(path)?;
        // The directory bound in is the one checked, not one put in its place.
        if private_dir(dir)? != before {
            let _ = std::fs::remove_file(path);
            return Err(io::Error::new(
                IoErrorKind::PermissionDenied,
                format!("{} was replaced while binding", dir.display()),
            ));
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let inode = std::fs::metadata(path)?.ino();
        Ok(Self {
            listener,
            path: path.to_owned(),
            inode,
        })
    }

    /// Answers connections on a thread of their own, each served on its own
    /// thread, until the returned [`Serving`] is stopped or dropped. Each
    /// call the catalogue knows goes to `on_call` with its [`Responder`].
    ///
    /// # Errors
    ///
    /// Returns an error if the listener can't be polled, or its thread
    /// started.
    pub fn serve(
        self,
        on_call: impl Fn(CallRequest, Responder) + Send + Sync + 'static,
    ) -> io::Result<Serving> {
        // Polled, so stopping never depends on reaching the socket's path.
        self.listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let on_call = Arc::new(on_call);
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("mcp-listener".into())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    match self.listener.accept() {
                        Ok((stream, _)) => {
                            if let Err(e) = stream.set_nonblocking(false) {
                                eprintln!("hardcover: could not answer an assistant: {e}");
                                continue;
                            }
                            let on_call = on_call.clone();
                            let spawned = std::thread::Builder::new()
                                .name("mcp-call".into())
                                .spawn(move || answer(stream, &*on_call));
                            if let Err(e) = spawned {
                                eprintln!("hardcover: could not answer an assistant: {e}");
                            }
                        }
                        Err(e) if e.kind() == IoErrorKind::WouldBlock => {
                            std::thread::sleep(ACCEPT_POLL);
                        }
                        Err(e) if e.kind() == IoErrorKind::Interrupted => {}
                        Err(e) => {
                            eprintln!("hardcover: no longer answering assistants: {e}");
                            break;
                        }
                    }
                }
                // Only our own socket: another copy may have bound the path since.
                if std::fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
                    let _ = std::fs::remove_file(&self.path);
                }
            })?;
        Ok(Serving {
            stop,
            thread: Some(thread),
        })
    }
}

/// How often the listener looks for a connection, and for being stopped.
const ACCEPT_POLL: Duration = Duration::from_millis(100);

/// Makes `dir` private to this user (see [`Listener::bind`]); its device
/// and inode, to tell it from one put in its place.
fn private_dir(dir: &Path) -> io::Result<(u64, u64)> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            IoErrorKind::PermissionDenied,
            format!("{} isn't a directory", dir.display()),
        ));
    }
    if meta.uid() != current_uid()? {
        return Err(io::Error::new(
            IoErrorKind::PermissionDenied,
            format!("{} belongs to another user", dir.display()),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok((meta.dev(), meta.ino()))
}

/// Whether a directory is the user's own and closed to everyone else.
fn is_private(meta: &std::fs::Metadata) -> bool {
    meta.is_dir() && current_uid().is_ok_and(|uid| meta.uid() == uid) && meta.mode() & 0o077 == 0
}

/// A listener answering calls. Stopping it (or dropping it) stops accepting
/// connections and removes the socket; calls already received still get
/// their reply.
pub struct Serving {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Serving {
    /// Stops listening, and returns once the socket is gone, so the path
    /// can be bound again: within [`ACCEPT_POLL`], whatever became of the
    /// socket's file.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Sends a call's reply back to its connection.
pub struct Responder {
    reply: mpsc::SyncSender<CallReply>,
    cancelled: Arc<AtomicBool>,
}

impl Responder {
    /// Sends the reply. Nothing happens if the call was cancelled or timed
    /// out meanwhile.
    pub fn send(self, reply: CallReply) {
        let _ = self.reply.try_send(reply);
    }

    /// True once the caller hung up, or the call timed out: nobody will
    /// read the reply.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// The flag behind [`Self::is_cancelled`], for work that outlives this.
    #[must_use]
    pub fn cancelled_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
}

/// Serves one connection: reads its request, hands a call the catalogue
/// knows to `on_call`, and writes the reply once it comes, unless the caller
/// hung up first or the tool's timeout passed.
fn answer(stream: UnixStream, on_call: &(dyn Fn(CallRequest, Responder) + Send + Sync)) {
    let Some((request, tool)) = read_request(&stream) else {
        return;
    };
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let cancelled = Arc::new(AtomicBool::new(false));
    on_call(
        request,
        Responder {
            reply: reply_tx,
            cancelled: cancelled.clone(),
        },
    );
    let deadline = Instant::now() + tool.timeout;
    let reply = loop {
        match reply_rx.recv_timeout(POLL) {
            Ok(reply) => break reply,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(CallError::failed(
                    "Hardcover Desktop couldn't answer that call. Try again.",
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if hung_up(&stream) {
                    cancelled.store(true, Ordering::Release);
                    return;
                }
                if Instant::now() >= deadline {
                    cancelled.store(true, Ordering::Release);
                    break Err(CallError::new(
                        ErrorKind::Timeout,
                        "Hardcover Desktop took too long to answer. Try again.",
                    ));
                }
            }
        }
    };
    write_reply(&stream, reply);
}

/// The request on `stream`, and its tool. A request this build can't serve
/// is answered here and gives `None`.
fn read_request(stream: &UnixStream) -> Option<(CallRequest, &'static Tool)> {
    let _ = stream.set_read_timeout(Some(REQUEST_WAIT));
    let mut line = Vec::new();
    let read = BufReader::new(stream.take(MAX_REQUEST)).read_until(b'\n', &mut line);
    if read.is_err() || line.is_empty() {
        return None;
    }
    // A newer server may send fields this version doesn't know, so read the
    // version and the tool before the rest.
    let value: Value = match serde_json::from_slice(&line) {
        Ok(value) => value,
        Err(_) => {
            write_reply(
                stream,
                Err(CallError::failed("The request wasn't valid JSON.")),
            );
            return None;
        }
    };
    let version = value.get("version").and_then(Value::as_u64);
    let tool = value
        .get("tool")
        .and_then(Value::as_str)
        .and_then(catalogue::tool);
    let (Some(version), Some(tool)) = (version, tool) else {
        write_reply(stream, Err(CallError::new(ErrorKind::Outdated, OUTDATED)));
        return None;
    };
    if version > u64::from(LINK_VERSION) {
        write_reply(stream, Err(CallError::new(ErrorKind::Outdated, OUTDATED)));
        return None;
    }
    match serde_json::from_value::<CallRequest>(value) {
        Ok(request) => Some((request, tool)),
        Err(e) => {
            write_reply(
                stream,
                Err(CallError::failed(format!(
                    "The request was malformed: {e}."
                ))),
            );
            None
        }
    }
}

/// Whether the caller closed its end: a cancelled call. It sends nothing
/// after its request, so a read finds either nothing yet or the end.
fn hung_up(mut stream: &UnixStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let closed = matches!(stream.read(&mut byte), Ok(0));
    let _ = stream.set_nonblocking(false);
    closed
}

fn write_reply(mut stream: &UnixStream, reply: CallReply) {
    let Ok(mut line) = serde_json::to_vec(&WireReply::from(reply)) else {
        return;
    };
    line.push(b'\n');
    let _ = stream.set_write_timeout(Some(REQUEST_WAIT));
    if let Err(e) = stream.write_all(&line).and_then(|()| stream.flush()) {
        eprintln!("hardcover: could not answer an assistant: {e}");
    }
}

/// The user this process runs as, from the owner of `/proc/self`.
pub(crate) fn current_uid() -> io::Result<u32> {
    std::fs::metadata("/proc/self").map(|m| m.uid())
}
