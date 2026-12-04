//! The stdio server: newline-delimited JSON-RPC on stdin and stdout, for
//! both eras of MCP.
//!
//! - **Modern** (2026-07-28): every request carries its protocol version in
//!   `_meta` (`io.modelcontextprotocol/protocolVersion`, with the client's
//!   capabilities and, optionally, its name), and is served on its own. Each
//!   result has `resultType` and names the server in its `_meta`.
//!   `server/discover` says which versions are served.
//! - **Legacy** (2025-11-25 and earlier): `initialize` negotiates a version
//!   for the rest of the process; later requests without a version in their
//!   `_meta` are served under it. `ping` answers.
//!
//! A request that names a version in `_meta` is served statelessly in that
//! version whatever came before; any served version may be named there.
//! A version this server doesn't serve gets `UnsupportedProtocolVersion`
//! (-32022) with the list.
//!
//! Prompts (`prompts/list`, `prompts/get`) are served in both eras from
//! [`super::prompts`], without the app.
//!
//! The read loop never waits for a call: each `tools/call` runs on a thread
//! of its own. `notifications/cancelled` drops the call's reply; the cancel
//! and the reply take the same lock, so a reply never follows a cancel the
//! loop has read. stdout carries only protocol messages.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::catalogue::{self, INSTRUCTIONS};
use super::link::{CallError, CallReply, ClientInfo};
use super::prompts;
use super::{LEGACY_VERSIONS, MODERN_VERSION, SUPPORTED_VERSIONS};

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";

/// How long `server/discover`, `tools/list` and `prompts/list` stay fresh:
/// a process's tools and prompts never change, but an update may bring a
/// new binary.
const LIST_TTL: Duration = Duration::from_secs(60 * 60);

/// How long the end of stdin waits for calls still running, so their
/// replies go out before the process exits.
const DRAIN: Duration = Duration::from_secs(2);

/// Who the server is, in `serverInfo`.
#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

/// A tool call, handed to the [`Backend`].
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub tool: String,
    pub arguments: Map<String, Value>,
    pub client: ClientInfo,
}

/// A tool's answer: its structured result and the same in a short text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub structured: Value,
    pub text: String,
}

/// What answers tool calls: the running app ([`super::link::SocketBackend`]),
/// or a fake in tests.
pub trait Backend: Send + Sync + 'static {
    /// Blocking: answers `call`. `cancelled` turns true when the client
    /// cancels it; the reply is dropped then anyway.
    fn call(&self, call: &ToolCall, cancelled: &AtomicBool) -> CallReply;
}

/// Serves `input` until it ends, writing to `output`, with `backend`
/// answering tool calls.
///
/// # Errors
///
/// Returns an error if `input` can't be read.
pub fn serve(
    input: impl BufRead,
    output: impl Write + Send + 'static,
    backend: Arc<dyn Backend>,
    info: ServerInfo,
) -> io::Result<()> {
    let shared = Arc::new(Shared {
        out: Mutex::new(Out {
            writer: Box::new(output),
            pending: HashMap::new(),
        }),
        idle: Condvar::new(),
        info,
    });
    let mut session = Session::default();
    let mut input = input;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(&line) {
            Ok(message) => handle(&shared, &mut session, &backend, message),
            Err(_) => shared.write(&error_response(
                &Value::Null,
                PARSE_ERROR,
                "Parse error",
                None,
            )),
        }
    }
    // Lets the calls still running reply, for a moment.
    let deadline = Instant::now() + DRAIN;
    let mut out = shared.lock();
    while !out.pending.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        out = shared
            .idle
            .wait_timeout(out, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    Ok(())
}

/// Wraps stdin and stdout, for `hardcover-desktop mcp`.
///
/// # Errors
///
/// Returns an error if stdin can't be read.
pub fn serve_stdio(backend: Arc<dyn Backend>, info: ServerInfo) -> io::Result<()> {
    serve(io::stdin().lock(), io::stdout(), backend, info)
}

/// What the read loop and the call threads share.
struct Shared {
    out: Mutex<Out>,
    /// Signalled when a call ends.
    idle: Condvar,
    info: ServerInfo,
}

/// The output, and the calls still to reply to, under one lock.
struct Out {
    writer: Box<dyn Write + Send>,
    /// Running calls by JSON-RPC id (its JSON text), each with its cancel flag.
    pending: HashMap<String, Arc<AtomicBool>>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Out> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, message: &Value) {
        write_line(&mut self.lock(), message);
    }

    /// Writes a call's reply, unless the call was cancelled.
    fn finish_call(&self, id: &Value, message: &Value) {
        let mut out = self.lock();
        if out.pending.remove(&id_key(id)).is_some() {
            write_line(&mut out, message);
        }
        drop(out);
        self.idle.notify_all();
    }

    fn cancel(&self, id: &Value) {
        let mut out = self.lock();
        if let Some(flag) = out.pending.remove(&id_key(id)) {
            flag.store(true, Ordering::Release);
        }
        drop(out);
        self.idle.notify_all();
    }
}

fn write_line(out: &mut Out, message: &Value) {
    // A message never holds a newline: serde_json escapes them in strings.
    let mut line = message.to_string();
    line.push('\n');
    if let Err(e) = out
        .writer
        .write_all(line.as_bytes())
        .and_then(|()| out.writer.flush())
    {
        eprintln!("hardcover: could not write to the assistant: {e}");
    }
}

fn id_key(id: &Value) -> String {
    id.to_string()
}

/// The legacy session, once `initialize` started one.
#[derive(Default)]
struct Session {
    /// The negotiated version.
    legacy: Option<&'static str>,
    client: Option<ClientInfo>,
}

/// How a request is served.
#[derive(Debug, Clone, Copy)]
enum Era {
    /// The request named this version in its `_meta`.
    Stateless(&'static str),
    /// The request is part of an `initialize` session.
    Legacy,
}

fn handle(shared: &Arc<Shared>, session: &mut Session, backend: &Arc<dyn Backend>, message: Value) {
    let Value::Object(message) = message else {
        // Batches are not part of MCP.
        shared.write(&error_response(
            &Value::Null,
            INVALID_REQUEST,
            "Invalid Request: send one JSON-RPC object per line",
            None,
        ));
        return;
    };
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let Some(method) = method else {
        if message.contains_key("result") || message.contains_key("error") {
            // A response: this server sends no requests.
            return;
        }
        shared.write(&error_response(
            id.as_ref().unwrap_or(&Value::Null),
            INVALID_REQUEST,
            "Invalid Request: no method",
            None,
        ));
        return;
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let Some(id) = id.filter(|id| !id.is_null()) else {
        notification(shared, method, &params);
        return;
    };
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !valid_id(&id) {
        shared.write(&error_response(
            &id,
            INVALID_REQUEST,
            "Invalid Request: expected JSON-RPC 2.0 with a string or integer id",
            None,
        ));
        return;
    }
    if !params.is_null() && !params.is_object() {
        shared.write(&error_response(
            &id,
            INVALID_PARAMS,
            "Invalid params: expected an object",
            None,
        ));
        return;
    }
    match request(shared, session, backend, &id, method, &params) {
        Ok(Some(result)) => shared.write(&json!({ "jsonrpc": "2.0", "id": id, "result": result })),
        // A call running on its own thread replies itself.
        Ok(None) => {}
        Err(error) => shared.write(&error_response(&id, error.code, &error.message, error.data)),
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

/// Notifications: only `notifications/cancelled` does anything
/// (`notifications/initialized` and the rest need nothing).
fn notification(shared: &Shared, method: &str, params: &Value) {
    if method == "notifications/cancelled"
        && let Some(id) = params.get("requestId")
    {
        shared.cancel(id);
    }
}

struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Answers a request: `Some` result now, `None` when a call thread will.
fn request(
    shared: &Arc<Shared>,
    session: &mut Session,
    backend: &Arc<dyn Backend>,
    id: &Value,
    method: &str,
    params: &Value,
) -> Result<Option<Value>, RpcError> {
    if method == "initialize" {
        return Ok(Some(initialize(shared, session, params)));
    }
    let meta = params.get("_meta");
    let era = match meta.and_then(|m| m.get(META_VERSION)) {
        Some(version) => Era::Stateless(stateless_version(version, meta)?),
        None if method == "ping" => return Ok(Some(json!({}))),
        None if session.legacy.is_some() => Era::Legacy,
        None => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "Invalid params: `_meta` lacks `{META_VERSION}`. Name the protocol \
                     version on each request, or start with `initialize`."
                ),
            ));
        }
    };
    let result = match method {
        "server/discover" => discover(),
        "tools/list" => tools_list(params, era)?,
        "prompts/list" => prompts_list(params, era)?,
        "prompts/get" => prompts_get(params)?,
        "tools/call" => {
            let client = match era {
                Era::Stateless(_) => meta.and_then(|m| m.get(META_CLIENT)).and_then(client_info),
                Era::Legacy => session.client.clone(),
            };
            call(shared, backend, id, params, era, client)?;
            return Ok(None);
        }
        // Removed from the modern protocol; still part of the older ones.
        "ping" if matches!(era, Era::Stateless(MODERN_VERSION)) => {
            return Err(RpcError::new(METHOD_NOT_FOUND, "Method not found: ping"));
        }
        "ping" => return Ok(Some(json!({}))),
        other => {
            return Err(RpcError::new(
                METHOD_NOT_FOUND,
                format!("Method not found: {other}"),
            ));
        }
    };
    Ok(Some(shape(result, era, &shared.info)))
}

/// The version a stateless request names, if this server serves it.
fn stateless_version(version: &Value, meta: Option<&Value>) -> Result<&'static str, RpcError> {
    let Some(requested) = version.as_str() else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("Invalid params: `{META_VERSION}` must be a string"),
        ));
    };
    let Some(version) = SUPPORTED_VERSIONS.into_iter().find(|v| *v == requested) else {
        return Err(RpcError {
            code: UNSUPPORTED_PROTOCOL_VERSION,
            message: "Unsupported protocol version".into(),
            data: Some(json!({ "supported": SUPPORTED_VERSIONS, "requested": requested })),
        });
    };
    if version == MODERN_VERSION
        && !meta
            .and_then(|m| m.get(META_CAPABILITIES))
            .is_some_and(Value::is_object)
    {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("Invalid params: `_meta` lacks `{META_CAPABILITIES}`"),
        ));
    }
    Ok(version)
}

/// Adds what a result of the request's era carries.
fn shape(mut result: Value, era: Era, info: &ServerInfo) -> Value {
    if let (Era::Stateless(MODERN_VERSION), Value::Object(map)) = (era, &mut result) {
        map.insert("resultType".into(), json!("complete"));
        map.insert(
            "_meta".into(),
            json!({ META_SERVER: { "name": info.name, "version": info.version } }),
        );
    }
    result
}

fn client_info(value: &Value) -> Option<ClientInfo> {
    let name = value.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| ClientInfo {
        name: name.to_owned(),
        version: value
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn initialize(shared: &Shared, session: &mut Session, params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = LEGACY_VERSIONS
        .into_iter()
        .find(|v| Some(*v) == requested)
        .unwrap_or(LEGACY_VERSIONS[0]);
    session.legacy = Some(version);
    session.client = params.get("clientInfo").and_then(client_info);
    json!({
        "protocolVersion": version,
        "capabilities": capabilities(),
        "serverInfo": { "name": shared.info.name, "version": shared.info.version },
        "instructions": INSTRUCTIONS,
    })
}

fn discover() -> Value {
    json!({
        "supportedVersions": SUPPORTED_VERSIONS,
        "capabilities": capabilities(),
        "instructions": INSTRUCTIONS,
        "ttlMs": ttl_ms(),
        "cacheScope": "public",
    })
}

/// What the server offers, in `initialize` and `server/discover`. Neither
/// list changes while the process runs.
fn capabilities() -> Value {
    json!({
        "tools": { "listChanged": false },
        "prompts": { "listChanged": false },
    })
}

fn ttl_ms() -> u64 {
    u64::try_from(LIST_TTL.as_millis()).unwrap_or(u64::MAX)
}

fn tools_list(params: &Value, era: Era) -> Result<Value, RpcError> {
    // One page holds every tool, so no cursor is one this server gave.
    if params.get("cursor").is_some_and(|c| !c.is_null()) {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Invalid params: unknown cursor",
        ));
    }
    let tools: Vec<Value> = catalogue::tools()
        .iter()
        .map(catalogue::Tool::to_json)
        .collect();
    Ok(match era {
        Era::Stateless(MODERN_VERSION) => json!({
            "tools": tools,
            "ttlMs": ttl_ms(),
            "cacheScope": "public",
        }),
        _ => json!({ "tools": tools }),
    })
}

fn prompts_list(params: &Value, era: Era) -> Result<Value, RpcError> {
    // One page holds every prompt, as for the tools.
    if params.get("cursor").is_some_and(|c| !c.is_null()) {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Invalid params: unknown cursor",
        ));
    }
    let prompts: Vec<Value> = prompts::PROMPTS
        .iter()
        .map(prompts::Prompt::to_json)
        .collect();
    Ok(match era {
        Era::Stateless(MODERN_VERSION) => json!({
            "prompts": prompts,
            "ttlMs": ttl_ms(),
            "cacheScope": "public",
        }),
        _ => json!({ "prompts": prompts }),
    })
}

/// A prompt's messages. Not cacheable: they hold today's date.
fn prompts_get(params: &Value) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Invalid params: `name` must be a string",
        ));
    };
    let Some(prompt) = prompts::prompt(name) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("Unknown prompt: {name}"),
        ));
    };
    let today = chrono::Local::now().date_naive();
    prompt
        .get(params.get("arguments"), today)
        .map_err(|message| RpcError::new(INVALID_PARAMS, format!("Invalid params: {message}")))
}

/// Starts a tool call on a thread of its own, which replies when it ends.
fn call(
    shared: &Arc<Shared>,
    backend: &Arc<dyn Backend>,
    id: &Value,
    params: &Value,
    era: Era,
    client: Option<ClientInfo>,
) -> Result<(), RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            "Invalid params: `name` must be a string",
        ));
    };
    let Some(tool) = catalogue::tool(name) else {
        return Err(RpcError::new(
            INVALID_PARAMS,
            format!("Unknown tool: {name}"),
        ));
    };
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "Invalid params: `arguments` must be an object",
            ));
        }
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    shared.lock().pending.insert(id_key(id), cancelled.clone());
    let reply = |result: CallReply| shape(call_result(result), era, &shared.info);
    // The arguments are checked here, so a wrong call is answered without the app.
    if let Err(message) = (tool.validate)(&arguments) {
        let result = reply(Err(CallError::new(
            super::link::ErrorKind::InvalidArguments,
            message,
        )));
        shared.finish_call(id, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        return Ok(());
    }
    let call = ToolCall {
        tool: name.to_owned(),
        arguments,
        client: client.unwrap_or_else(ClientInfo::unknown),
    };
    let thread_shared = shared.clone();
    let backend = backend.clone();
    let thread_id = id.clone();
    let spawned = std::thread::Builder::new()
        .name("mcp-call".into())
        .spawn(move || {
            let result = shape(
                call_result(backend.call(&call, &cancelled)),
                era,
                &thread_shared.info,
            );
            thread_shared.finish_call(
                &thread_id,
                &json!({ "jsonrpc": "2.0", "id": thread_id, "result": result }),
            );
        });
    if let Err(e) = spawned {
        eprintln!("hardcover: could not start a call: {e}");
        let result = reply(Err(CallError::failed(
            "Couldn't start the call. Try again.",
        )));
        shared.finish_call(id, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
    Ok(())
}

/// A `tools/call` result: the structured content and its text, or a tool
/// error the model can read.
fn call_result(reply: CallReply) -> Value {
    match reply {
        Ok(output) => json!({
            "content": [{ "type": "text", "text": output.text }],
            "structuredContent": output.structured,
            "isError": false,
        }),
        Err(error) => json!({
            "content": [{ "type": "text", "text": error.message }],
            "isError": true,
        }),
    }
}

fn error_response(id: &Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}
