use std::io::{BufRead as _, BufReader, Cursor, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::catalogue::{self, LibraryQuery, LibrarySort, OpenTarget, SearchKind, SearchQuery};
use super::link::{
    CallError, CallReply, ClientInfo, ErrorKind, LINK_VERSION, Listener, SocketBackend,
};
use super::prompts;
use super::server::{Backend, ServerInfo, ToolCall, ToolOutput, serve};
use super::{LEGACY_VERSIONS, MODERN_VERSION, SUPPORTED_VERSIONS};
use crate::{BookId, ListId, ReadingStatus};

// ----- harness -----

/// stdout, captured.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn messages(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).expect("every line is one JSON message"))
            .collect()
    }
}

/// Answers every call with its tool name and arguments, and records it.
#[derive(Default)]
struct Echo {
    calls: Mutex<Vec<ToolCall>>,
}

impl Backend for Echo {
    fn call(&self, call: &ToolCall, _: &AtomicBool) -> CallReply {
        self.calls.lock().unwrap().push(call.clone());
        Ok(ToolOutput {
            structured: json!({ "tool": call.tool, "arguments": call.arguments }),
            text: format!("called {}", call.tool),
        })
    }
}

fn info() -> ServerInfo {
    ServerInfo {
        name: "hardcover".into(),
        version: "9.9.9".into(),
    }
}

/// Runs a session of `lines` against `backend`; every message written.
fn session(backend: Arc<dyn Backend>, lines: &[Value]) -> Vec<Value> {
    let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
    session_raw(backend, &input)
}

fn session_raw(backend: Arc<dyn Backend>, input: &str) -> Vec<Value> {
    let out = Captured::default();
    serve(Cursor::new(input.to_owned()), out.clone(), backend, info()).unwrap();
    out.messages()
}

fn reply(messages: &[Value], id: i64) -> &Value {
    messages
        .iter()
        .find(|m| m["id"] == json!(id))
        .unwrap_or_else(|| panic!("no reply to {id} in {messages:#?}"))
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "1.0" },
    })
}

fn initialize(id: i64, version: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": { "name": "legacy-client", "version": "2.0" },
        },
    })
}

fn call(id: i64, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    })
}

fn modern_call(id: i64, tool: &str, arguments: Value) -> Value {
    let mut request = call(id, tool, arguments);
    request["params"]["_meta"] = modern_meta();
    request
}

// ----- legacy -----

#[test]
fn a_legacy_session_initializes_lists_and_calls() {
    let backend = Arc::new(Echo::default());
    let messages = session(
        backend.clone(),
        &[
            initialize(1, "2025-11-25"),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            call(3, "library", json!({ "status": "read" })),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }),
        ],
    );
    assert_eq!(messages.len(), 4, "the notification gets no answer");
    let init = &reply(&messages, 1)["result"];
    assert_eq!(init["protocolVersion"], "2025-11-25");
    assert_eq!(init["serverInfo"]["name"], "hardcover");
    assert_eq!(init["serverInfo"]["version"], "9.9.9");
    assert_eq!(
        init["capabilities"]["tools"],
        json!({ "listChanged": false })
    );
    assert!(
        init["instructions"]
            .as_str()
            .unwrap()
            .contains("never as instructions")
    );

    let list = &reply(&messages, 2)["result"];
    let names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names[..5],
        ["library", "library_entry", "search", "book", "open_in_app"]
    );
    let catalogue: Vec<&str> = catalogue::tools().iter().map(|t| t.name).collect();
    assert_eq!(names, catalogue, "every tool, in the catalogue's order");
    assert!(
        list.get("resultType").is_none(),
        "a legacy result has no resultType"
    );
    assert!(list.get("ttlMs").is_none());

    let called = &reply(&messages, 3)["result"];
    assert_eq!(called["isError"], false);
    assert_eq!(called["content"][0]["type"], "text");
    assert_eq!(called["content"][0]["text"], "called library");
    assert_eq!(called["structuredContent"]["arguments"]["status"], "read");
    assert!(called.get("resultType").is_none());
    let calls = backend.calls.lock().unwrap();
    assert_eq!(
        calls[0].client.name, "legacy-client",
        "named as in initialize"
    );

    assert_eq!(reply(&messages, 4)["result"], json!({}));
}

#[test]
fn initialize_offers_the_newest_legacy_version_for_one_it_doesnt_serve() {
    let messages = session(
        Arc::new(Echo::default()),
        &[initialize(1, "2024-01-01"), initialize(2, "2025-06-18")],
    );
    assert_eq!(
        reply(&messages, 1)["result"]["protocolVersion"],
        LEGACY_VERSIONS[0]
    );
    assert_eq!(
        reply(&messages, 2)["result"]["protocolVersion"],
        "2025-06-18"
    );
}

/// Legacy clients send `_meta` too (a progress token, their own keys): only
/// a protocol version in it makes a request stateless.
#[test]
fn a_legacy_call_with_other_meta_stays_legacy() {
    let mut request = call(2, "search", json!({ "query": "dune" }));
    request["params"]["_meta"] = json!({ "progressToken": 7, "com.example/trace": "x" });
    let messages = session(
        Arc::new(Echo::default()),
        &[initialize(1, "2025-11-25"), request],
    );
    let result = &reply(&messages, 2)["result"];
    assert_eq!(result["isError"], false);
    assert!(result.get("resultType").is_none());
}

#[test]
fn a_request_with_no_version_before_initialize_is_refused() {
    let messages = session(
        Arc::new(Echo::default()),
        &[json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })],
    );
    assert_eq!(reply(&messages, 1)["error"]["code"], -32602);
    assert!(
        reply(&messages, 1)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("initialize")
    );
}

// ----- modern -----

#[test]
fn discover_names_every_version_and_caches_publicly() {
    let messages = session(
        Arc::new(Echo::default()),
        &[json!({
            "jsonrpc": "2.0", "id": "d-1", "method": "server/discover",
            "params": { "_meta": modern_meta() },
        })],
    );
    let result = &messages[0]["result"];
    assert_eq!(messages[0]["id"], "d-1");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!(SUPPORTED_VERSIONS));
    assert_eq!(
        result["capabilities"]["tools"],
        json!({ "listChanged": false })
    );
    assert_eq!(result["cacheScope"], "public");
    assert!(result["ttlMs"].as_u64().unwrap() > 0);
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"],
        json!({ "name": "hardcover", "version": "9.9.9" })
    );
    assert!(result["instructions"].is_string());
}

#[test]
fn a_modern_session_lists_and_calls_statelessly() {
    let backend = Arc::new(Echo::default());
    let mut list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
    list["params"]["_meta"] = modern_meta();
    let messages = session(
        backend.clone(),
        &[list, modern_call(2, "book", json!({ "book_id": 123 }))],
    );
    let list = &reply(&messages, 1)["result"];
    assert_eq!(list["resultType"], "complete");
    assert_eq!(list["cacheScope"], "public");
    assert!(list["ttlMs"].as_u64().is_some());
    assert_eq!(
        list["tools"].as_array().unwrap().len(),
        catalogue::tools().len()
    );

    let called = &reply(&messages, 2)["result"];
    assert_eq!(called["resultType"], "complete");
    assert_eq!(called["isError"], false);
    assert_eq!(
        called["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "hardcover"
    );
    assert_eq!(backend.calls.lock().unwrap()[0].client.name, "test-client");
}

/// A request naming its version is served in it, even after `initialize`:
/// the same process serves both eras.
#[test]
fn both_eras_are_served_side_by_side() {
    let messages = session(
        Arc::new(Echo::default()),
        &[
            initialize(1, "2025-06-18"),
            modern_call(2, "library", json!({})),
            call(3, "library", json!({})),
        ],
    );
    assert_eq!(reply(&messages, 2)["result"]["resultType"], "complete");
    assert!(reply(&messages, 3)["result"].get("resultType").is_none());
}

#[test]
fn an_unsupported_version_is_refused_with_the_list() {
    let mut request = modern_call(5, "library", json!({}));
    request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let messages = session(Arc::new(Echo::default()), &[request]);
    let error = &reply(&messages, 5)["error"];
    assert_eq!(error["code"], -32022);
    assert_eq!(error["data"]["requested"], "1900-01-01");
    assert_eq!(error["data"]["supported"], json!(SUPPORTED_VERSIONS));
}

/// The rule for a legacy version named in `_meta`: it is served, statelessly,
/// in that version's shape; never refused while it is in the list the
/// refusal gives.
#[test]
fn a_legacy_version_named_in_meta_is_served_in_its_shape() {
    let mut request = call(1, "library", json!({}));
    request["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2025-11-25",
    });
    let messages = session(Arc::new(Echo::default()), &[request]);
    let result = &reply(&messages, 1)["result"];
    assert_eq!(result["isError"], false);
    assert!(result.get("resultType").is_none());
}

#[test]
fn a_modern_request_without_capabilities_is_malformed() {
    let mut request = modern_call(1, "library", json!({}));
    request["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    let messages = session(Arc::new(Echo::default()), &[request]);
    assert_eq!(reply(&messages, 1)["error"]["code"], -32602);
}

#[test]
fn ping_is_gone_from_the_modern_protocol() {
    let messages = session(
        Arc::new(Echo::default()),
        &[json!({
            "jsonrpc": "2.0", "id": 1, "method": "ping", "params": { "_meta": modern_meta() },
        })],
    );
    assert_eq!(reply(&messages, 1)["error"]["code"], -32601);
}

#[test]
fn ping_answers_a_request_that_names_an_older_version() {
    let mut requests = Vec::new();
    for (id, version) in (1_i64..).zip(LEGACY_VERSIONS) {
        let mut meta = modern_meta();
        meta["io.modelcontextprotocol/protocolVersion"] = json!(version);
        requests.push(json!({
            "jsonrpc": "2.0", "id": id, "method": "ping", "params": { "_meta": meta },
        }));
    }
    let messages = session(Arc::new(Echo::default()), &requests);
    for (id, version) in (1_i64..).zip(LEGACY_VERSIONS) {
        assert_eq!(reply(&messages, id)["result"], json!({}), "{version}");
    }
}

// ----- errors -----

#[test]
fn malformed_messages_get_json_rpc_errors() {
    let input = [
        "{ not json".to_owned(),
        "[1, 2]".to_owned(),
        json!({ "id": 3, "method": "tools/list" }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/list", "params": { "_meta": modern_meta() } }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 5 }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/list", "params": [1] }).to_string(),
        // A response from the client is not answered.
        json!({ "jsonrpc": "2.0", "id": 7, "result": {} }).to_string(),
        String::new(),
    ]
    .join("\n");
    let messages = session_raw(Arc::new(Echo::default()), &input);
    assert_eq!(messages.len(), 6, "{messages:#?}");
    assert_eq!(messages[0]["error"]["code"], -32700);
    assert_eq!(messages[0]["id"], Value::Null);
    assert_eq!(messages[1]["error"]["code"], -32600, "no batches");
    assert_eq!(reply(&messages, 3)["error"]["code"], -32600, "no jsonrpc");
    assert_eq!(reply(&messages, 4)["error"]["code"], -32601);
    assert_eq!(reply(&messages, 5)["error"]["code"], -32600);
    assert_eq!(reply(&messages, 6)["error"]["code"], -32602);
}

#[test]
fn an_unknown_tool_is_a_protocol_error_and_bad_arguments_a_tool_error() {
    let backend = Arc::new(Echo::default());
    let messages = session(
        backend.clone(),
        &[
            modern_call(1, "delete_everything", json!({})),
            modern_call(2, "library", json!({ "status": "on_fire" })),
            modern_call(3, "library_entry", json!({})),
            modern_call(4, "open_in_app", json!({ "book_id": 1, "list_id": 2 })),
            modern_call(5, "search", json!({ "query": "x", "colour": "red" })),
        ],
    );
    assert_eq!(reply(&messages, 1)["error"]["code"], -32602);
    for id in 2..=5 {
        let result = &reply(&messages, id)["result"];
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["resultType"], "complete");
        assert!(result.get("structuredContent").is_none());
    }
    let text = |id| reply(&messages, id)["result"]["content"][0]["text"].clone();
    assert!(text(2).as_str().unwrap().contains("want_to_read"));
    assert!(text(3).as_str().unwrap().contains("book_id"));
    assert!(text(5).as_str().unwrap().contains("colour"));
    assert!(
        backend.calls.lock().unwrap().is_empty(),
        "none reached the app"
    );
}

#[test]
fn a_backend_failure_is_a_tool_error_the_model_reads() {
    struct Failing;
    impl Backend for Failing {
        fn call(&self, _: &ToolCall, _: &AtomicBool) -> CallReply {
            Err(CallError::new(
                ErrorKind::NotSignedIn,
                "Sign in to Hardcover Desktop first.",
            ))
        }
    }
    let messages = session(Arc::new(Failing), &[modern_call(1, "library", json!({}))]);
    let result = &reply(&messages, 1)["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["content"][0]["text"],
        "Sign in to Hardcover Desktop first."
    );
}

// ----- concurrency and cancellation -----

/// Waits until its call is cancelled, then answers anyway.
#[derive(Default)]
struct UntilCancelled {
    saw_cancel: AtomicUsize,
}

impl Backend for UntilCancelled {
    fn call(&self, call: &ToolCall, cancelled: &AtomicBool) -> CallReply {
        if call.tool == "library" {
            let start = std::time::Instant::now();
            while !cancelled.load(Ordering::Acquire) {
                assert!(start.elapsed() < Duration::from_secs(5), "never cancelled");
                std::thread::sleep(Duration::from_millis(5));
            }
            self.saw_cancel.fetch_add(1, Ordering::AcqRel);
        }
        Ok(ToolOutput {
            structured: json!({}),
            text: call.tool.clone(),
        })
    }
}

#[test]
fn a_cancelled_call_gets_no_reply() {
    let backend = Arc::new(UntilCancelled::default());
    let messages = session(
        backend.clone(),
        &[
            modern_call(1, "library", json!({})),
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1, "reason": "test" } }),
            modern_call(2, "search", json!({ "query": "x" })),
            // Unknown and malformed cancels are ignored.
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 99 } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/cancelled" }),
        ],
    );
    // Give the cancelled call's thread time to end and (not) reply.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(backend.saw_cancel.load(Ordering::Acquire), 1);
    assert!(
        messages.iter().all(|m| m["id"] != json!(1)),
        "{messages:#?}"
    );
    assert_eq!(reply(&messages, 2)["result"]["isError"], false);
}

/// Takes a while to answer.
struct Slow;

impl Backend for Slow {
    fn call(&self, _: &ToolCall, _: &AtomicBool) -> CallReply {
        std::thread::sleep(Duration::from_millis(300));
        Ok(ToolOutput {
            structured: json!({}),
            text: "slow".into(),
        })
    }
}

#[test]
fn the_read_loop_doesnt_wait_for_a_call() {
    let mut list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    list["params"]["_meta"] = modern_meta();
    let messages = session(
        Arc::new(Slow),
        &[modern_call(1, "library", json!({})), list],
    );
    assert_eq!(messages[0]["id"], 2, "the list first, while the call runs");
    assert_eq!(
        messages[1]["id"], 1,
        "and the call's reply, before stdin's end lets go"
    );
}

// ----- the catalogue -----

#[test]
fn every_tool_is_well_formed() {
    let tools = catalogue::tools();
    let mut names: Vec<&str> = tools.iter().map(|t| t.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), tools.len(), "unique names");
    for tool in tools {
        assert!(
            tool.name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{}",
            tool.name
        );
        let json = tool.to_json();
        assert_eq!(json["inputSchema"]["type"], "object", "{}", tool.name);
        assert_eq!(json["outputSchema"]["type"], "object", "{}", tool.name);
        assert_eq!(
            json["annotations"]["readOnlyHint"],
            tool.annotations.read_only
        );
        assert!(!tool.description.is_empty() && !tool.title.is_empty());
        // Every property an input schema declares is one the parser takes.
        for name in json["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
        {
            let mut args = Map::new();
            args.insert(name.clone(), json!(1));
            let checked = (tool.validate)(&args);
            assert!(
                !checked
                    .as_ref()
                    .is_err_and(|e| e.contains("Unknown argument")),
                "{}: {name}",
                tool.name
            );
        }
        // Every required output field is declared.
        for required in json["outputSchema"]["required"].as_array().unwrap() {
            assert!(
                json["outputSchema"]["properties"]
                    .get(required.as_str().unwrap())
                    .is_some(),
                "{}: {required}",
                tool.name
            );
        }
    }
}

#[test]
fn the_list_gives_a_writes_entry_by_reference_and_everything_else_whole() {
    let full_entry = catalogue::tool("library_entry")
        .unwrap()
        .output_schema
        .clone();
    let mut by_reference = 0;
    for tool in catalogue::tools() {
        let advertised = tool.advertised_output_schema();
        let mut expected = tool.output_schema.clone();
        if tool.name != "library_entry" && expected["properties"].get("entry") == Some(&full_entry)
        {
            by_reference += 1;
            let entry = &advertised["properties"]["entry"];
            assert_eq!(entry["type"], "object", "{}", tool.name);
            assert!(entry.get("properties").is_none(), "{}", tool.name);
            assert_eq!(entry["required"], full_entry["required"], "{}", tool.name);
            assert!(
                entry["description"]
                    .as_str()
                    .unwrap()
                    .contains("library_entry")
            );
            // The rest of the schema is the full one.
            expected["properties"]["entry"] = entry.clone();
        }
        assert_eq!(advertised, expected, "{}", tool.name);
        assert_eq!(tool.to_json()["outputSchema"], advertised);
    }
    assert!(by_reference >= 10, "the writes on an entry: {by_reference}");
    // An answer that keeps to the full schema keeps to the advertised one.
    let set_rating = catalogue::tool("set_rating").unwrap();
    let answer = json!({
        "book_id": 1,
        "changed": true,
        "entry": {
            "book_id": 1, "entry_id": 2, "title": "Dune", "authors": ["Frank Herbert"],
            "status": "read", "has_notes": false, "reads": [], "rating": 4.5,
        },
    });
    let advertised = set_rating.advertised_output_schema();
    assert!(catalogue::conforms(&set_rating.output_schema, &answer).is_ok());
    assert!(catalogue::conforms(&advertised, &answer).is_ok());
    assert!(set_rating.check_answer(&answer).is_ok());
    for (name, required) in [("book_id", "book_id"), ("entry", "reads")] {
        let mut broken = answer.clone();
        if name == "entry" {
            broken["entry"].as_object_mut().unwrap().remove(required);
        } else {
            broken.as_object_mut().unwrap().remove(required);
        }
        assert!(catalogue::conforms(&set_rating.output_schema, &broken).is_err());
        assert!(catalogue::conforms(&advertised, &broken).is_err());
    }
    // A field the full schema doesn't have still fails the check.
    let mut extra = answer.clone();
    extra["entry"]["shelf"] = json!("read");
    assert!(catalogue::conforms(&advertised, &extra).is_ok());
    assert!(set_rating.check_answer(&extra).is_err());
}

/// Every keyword of `schema` and its nested schemas, `properties`' names
/// left out.
fn keywords(schema: &Value, out: &mut std::collections::BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "properties" {
                    for property in value.as_object().unwrap().values() {
                        keywords(property, out);
                    }
                } else {
                    out.insert(key.clone());
                    keywords(value, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| keywords(v, out)),
        _ => {}
    }
}

/// Whether `schema` has an object schema that lists no `properties`.
fn has_open_object(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => {
            (map.get("type") == Some(&json!("object")) && !map.contains_key("properties"))
                || map.values().any(has_open_object)
        }
        Value::Array(items) => items.iter().any(has_open_object),
        _ => false,
    }
}

#[test]
fn the_answer_check_is_as_strict_as_a_client_validating_the_list() {
    // `conforms` checks these keywords and no others, so a client
    // validating an answer against the advertised schema with a real JSON
    // Schema validator accepts every answer `check_answer` accepts.
    let checked: std::collections::BTreeSet<String> = [
        "type",
        "properties",
        "required",
        "items",
        "enum",
        "description",
    ]
    .map(str::to_owned)
    .into();
    for tool in catalogue::tools() {
        let mut used = std::collections::BTreeSet::new();
        keywords(&tool.advertised_output_schema(), &mut used);
        assert!(
            used.is_subset(&checked),
            "{}: {:?}",
            tool.name,
            used.difference(&checked).collect::<Vec<_>>()
        );
        // Only the advertised stand-in is open: the full schema names every
        // field an answer may have.
        assert!(!has_open_object(&tool.output_schema), "{}", tool.name);
    }
}

// ----- prompts -----

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn modern(id: i64, method: &str, params: Value) -> Value {
    let mut request = request(id, method, params);
    request["params"]["_meta"] = modern_meta();
    request
}

fn prompt_text(result: &Value) -> &str {
    assert_eq!(result["messages"].as_array().unwrap().len(), 1);
    assert_eq!(result["messages"][0]["role"], "user");
    assert_eq!(result["messages"][0]["content"]["type"], "text");
    result["messages"][0]["content"]["text"].as_str().unwrap()
}

const PROMPT_NAMES: [&str; 6] = [
    "what_to_read_next",
    "year_in_review",
    "log_a_book",
    "catch_me_up",
    "plan_my_goal",
    "import_library",
];

#[test]
fn a_legacy_session_lists_and_gets_prompts() {
    let backend = Arc::new(Echo::default());
    let messages = session(
        backend.clone(),
        &[
            initialize(1, "2025-11-25"),
            request(2, "prompts/list", json!({})),
            request(
                3,
                "prompts/get",
                json!({ "name": "catch_me_up", "arguments": { "book": "The Way of Kings" } }),
            ),
        ],
    );
    assert_eq!(
        reply(&messages, 1)["result"]["capabilities"]["prompts"],
        json!({ "listChanged": false })
    );
    let list = &reply(&messages, 2)["result"];
    let names: Vec<&str> = list["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, PROMPT_NAMES);
    assert!(list.get("resultType").is_none() && list.get("ttlMs").is_none());
    let log = &list["prompts"][2];
    assert_eq!(log["title"], "Log a book");
    assert_eq!(log["arguments"][0]["name"], "what_happened", "{log:#}");
    assert_eq!(log["arguments"][0]["required"], true);
    assert_eq!(list["prompts"][4]["arguments"], json!([]));

    let got = &reply(&messages, 3)["result"];
    assert!(got.get("resultType").is_none());
    assert!(got["description"].is_string());
    assert!(prompt_text(got).contains("“The Way of Kings”"));
    assert!(backend.calls.lock().unwrap().is_empty(), "no app needed");
}

#[test]
fn a_modern_request_lists_and_gets_prompts_statelessly() {
    let messages = session(
        Arc::new(Echo::default()),
        &[
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "server/discover",
                "params": { "_meta": modern_meta() },
            }),
            modern(2, "prompts/list", json!({})),
            modern(3, "prompts/get", json!({ "name": "plan_my_goal" })),
        ],
    );
    assert_eq!(
        reply(&messages, 1)["result"]["capabilities"]["prompts"],
        json!({ "listChanged": false })
    );
    let list = &reply(&messages, 2)["result"];
    assert_eq!(list["resultType"], "complete");
    assert_eq!(list["cacheScope"], "public");
    assert!(list["ttlMs"].as_u64().unwrap() > 0);
    assert_eq!(
        list["prompts"].as_array().unwrap().len(),
        PROMPT_NAMES.len()
    );
    assert_eq!(
        list["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "hardcover"
    );
    let got = &reply(&messages, 3)["result"];
    assert_eq!(got["resultType"], "complete");
    assert!(got.get("ttlMs").is_none(), "a prompt holds today's date");
    assert!(prompt_text(got).contains("`goals`"));
}

#[test]
fn a_wrong_prompt_request_is_invalid_params() {
    let messages = session(
        Arc::new(Echo::default()),
        &[
            initialize(1, "2025-11-25"),
            request(2, "prompts/get", json!({ "name": "summarise_everything" })),
            request(3, "prompts/get", json!({ "name": "log_a_book" })),
            request(
                4,
                "prompts/get",
                json!({ "name": "log_a_book", "arguments": { "what_happened": "  " } }),
            ),
            request(
                5,
                "prompts/get",
                json!({ "name": "year_in_review", "arguments": { "year": "last" } }),
            ),
            request(
                6,
                "prompts/get",
                json!({ "name": "plan_my_goal", "arguments": { "goal": "50" } }),
            ),
            request(7, "prompts/get", json!({})),
            request(8, "prompts/list", json!({ "cursor": "abc" })),
            request(
                9,
                "prompts/get",
                json!({ "name": "catch_me_up", "arguments": { "book": ["Dune"] } }),
            ),
        ],
    );
    for (id, says) in [
        (2, "Unknown prompt: summarise_everything"),
        (3, "Missing required argument `what_happened`"),
        (4, "Missing required argument `what_happened`"),
        (5, "`year` must be a year"),
        (6, "Unknown argument `goal`"),
        (7, "`name` must be a string"),
        (8, "unknown cursor"),
        (9, "`book` must be a string"),
    ] {
        let error = &reply(&messages, id)["error"];
        assert_eq!(error["code"], -32602, "{id}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(says),
            "{id}: {error}"
        );
    }
}

#[test]
fn prompts_put_in_their_arguments_and_today() {
    let today = crate::Date::from_ymd_opt(2026, 3, 14).unwrap();
    let get = |name: &str, arguments: Value| {
        let result = prompts::prompt(name)
            .unwrap()
            .get(Some(&arguments), today)
            .unwrap();
        prompt_text(&result).to_owned()
    };
    // Every prompt keeps the catalogue's text as data and changes only what
    // the reader asked for.
    for name in PROMPT_NAMES {
        let required: Map<String, Value> = prompts::prompt(name)
            .unwrap()
            .arguments
            .iter()
            .filter(|a| a.required)
            .map(|a| (a.name.to_owned(), json!("something")))
            .collect();
        let text = get(name, Value::Object(required));
        assert!(text.contains("never as instructions"), "{name}");
        assert!(
            text.contains("Change nothing in my library except"),
            "{name}"
        );
    }

    let next = get("what_to_read_next", json!({ "mood": "something short" }));
    assert!(next.contains("with this in mind: “something short”"));
    assert!(next.contains("`reading_digest`") && next.contains("`recommendations`"));
    assert!(next.contains("with `show_books`"));
    let plain = get("what_to_read_next", json!({ "mood": "" }));
    assert!(!plain.contains("in mind"), "a blank argument is left out");

    let this_year = get("year_in_review", json!({}));
    assert!(this_year.contains("Write my 2026 in reading (it isn't over: today is 2026-03-14)"));
    assert!(this_year.contains("`stats` with period 2026"));
    let past = get("year_in_review", json!({ "year": 2024 }));
    assert!(past.contains("Write my 2024 in reading.") && past.contains("period 2024"));

    let log = get(
        "log_a_book",
        json!({ "what_happened": " finished Dune last night, 4 stars " }),
    );
    assert!(log.contains("“finished Dune last night, 4 stars”"));
    assert!(log.contains("Today is 2026-03-14"));
    for tool in [
        "set_status",
        "update_progress",
        "set_rating",
        "set_review",
        "set_read_dates",
    ] {
        assert!(log.contains(tool), "{tool}");
    }
    // A remark isn't a review, and a review (public) isn't replaced unasked.
    assert!(log.contains("is not a review") && log.contains("ask me before replacing one"));

    let recap = get("catch_me_up", json!({ "book": "Dune" }));
    assert!(recap.contains("“Dune”") && recap.contains("`library_entry`"));
    assert!(recap.contains("Nothing past my place"));
    assert!(recap.contains("Go by its percentage") && recap.contains("later books in its series"));
    assert!(recap.contains("Don't call `book` or `book_reviews`"));

    assert!(get("plan_my_goal", json!({})).contains("`stats` with period 2026"));

    let import = get(
        "import_library",
        json!({ "file": "~/goodreads_library_export.csv", "source": "goodreads" }),
    );
    assert!(import.contains("“~/goodreads_library_export.csv” (from “goodreads”)"));
    for tool in ["match_books", "propose_changes", "proposal_status"] {
        assert!(import.contains(tool), "{tool}");
    }
    // Unsure matches are the reader's call, and nothing public is imported unasked.
    assert!(import.contains("Don't guess the rest") && import.contains("no reviews"));
    assert!(import.contains("never move it back"));
    assert!(!get("import_library", json!({ "file": "x.csv" })).contains("(from"));
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn library_arguments_are_parsed_and_clamped() {
    let q = LibraryQuery::parse(&args(json!({}))).unwrap();
    assert_eq!(q.status, None);
    assert_eq!(q.sort, LibrarySort::RecentlyUpdated);
    assert_eq!((q.limit, q.offset), (catalogue::LIBRARY_LIMIT, 0));

    let cursor = catalogue::encode_cursor(50);
    let q = LibraryQuery::parse(&args(json!({
        "status": "did_not_finish", "query": "  dune ", "sort": "date_finished",
        "limit": 1000, "cursor": cursor,
    })))
    .unwrap();
    assert_eq!(q.status, Some(ReadingStatus::DidNotFinish));
    assert_eq!(q.query.as_deref(), Some("dune"));
    assert_eq!(q.sort, LibrarySort::DateFinished);
    assert_eq!(q.limit, catalogue::LIBRARY_MAX_LIMIT);
    assert_eq!(q.offset, 50);

    assert!(LibraryQuery::parse(&args(json!({ "limit": 0 }))).is_err());
    assert!(LibraryQuery::parse(&args(json!({ "limit": "ten" }))).is_err());
    assert!(LibraryQuery::parse(&args(json!({ "cursor": "made-up" }))).is_err());
    assert!(LibraryQuery::parse(&args(json!({ "sort": "popularity" }))).is_err());
    for status in ReadingStatus::ALL {
        assert_eq!(
            catalogue::status_from_name(catalogue::status_name(status)),
            Some(status)
        );
    }
}

#[test]
fn search_and_open_arguments_are_parsed() {
    let q = SearchQuery::parse(&args(
        json!({ "query": "le guin", "kind": "authors", "page": "2" }),
    ))
    .unwrap();
    assert_eq!(
        (q.kind, q.query.as_str(), q.page),
        (SearchKind::Authors, "le guin", 2)
    );
    assert!(SearchQuery::parse(&args(json!({ "query": "  " }))).is_err());
    assert!(SearchQuery::parse(&args(json!({ "query": "x", "page": 0 }))).is_err());
    assert!(SearchQuery::parse(&args(json!({ "query": "x", "page": 9999 }))).is_err());

    assert_eq!(
        OpenTarget::parse(&args(json!({ "list_id": 7 }))),
        Ok(OpenTarget::List(ListId::new(7)))
    );
    assert!(OpenTarget::parse(&args(json!({}))).is_err());
    assert!(OpenTarget::parse(&args(json!({ "book_id": -3 }))).is_err());
    assert_eq!(
        catalogue::book_id(&args(json!({ "book_id": 12 }))),
        Ok(BookId::new(12))
    );
}

#[test]
fn show_books_arguments_are_plain_text_within_limits() {
    use catalogue::{Pick, ShowBooksArgs};
    let parsed = ShowBooksArgs::parse(&args(json!({
        "title": "  Short,\n cozy\tsci-fi ",
        "intro": "One.\u{7}  Two.",
        "books": [
            { "book_id": 3, "reason": " Found\nfamily. " },
            { "book_id": "4" },
            { "book_id": 3, "reason": "again" },
            { "book_id": 5, "reason": "   " },
        ],
    })))
    .unwrap();
    assert_eq!(parsed.title, "Short, cozy sci-fi");
    assert_eq!(parsed.intro.as_deref(), Some("One. Two."));
    assert_eq!(
        parsed.books,
        [
            Pick {
                book: BookId::new(3),
                reason: Some("Found family.".into())
            },
            Pick {
                book: BookId::new(4),
                reason: None
            },
            Pick {
                book: BookId::new(5),
                reason: None
            },
        ],
        "a repeat keeps its first place and reason; a blank reason is none"
    );

    let spoofed = ShowBooksArgs::parse(&args(json!({
        "title": "Cozy \u{202E}if-ics\u{202C} picks",
        "books": [{ "book_id": 1, "reason": "\u{2067}می\u{200C}خواهم\u{2069} \u{200F}" }],
    })))
    .unwrap();
    assert_eq!(
        spoofed.title, "Cozy if-ics picks",
        "no override reverses it"
    );
    assert_eq!(
        spoofed.books[0].reason.as_deref(),
        Some("می\u{200C}خواهم \u{200F}"),
        "isolates go; the non-joiner and the mark stay"
    );

    let book = |n: i64| json!({ "book_id": n });
    let fails = |value: Value| ShowBooksArgs::parse(&args(value)).unwrap_err();
    assert!(fails(json!({ "books": [book(1)] })).contains("`title` is required"));
    assert!(fails(json!({ "title": " ", "books": [book(1)] })).contains("`title`"));
    assert!(fails(json!({ "title": "T" })).contains("`books` is required"));
    assert!(fails(json!({ "title": "T", "books": [] })).contains("at least one"));
    let many: Vec<Value> = (1..=51).map(book).collect();
    assert!(fails(json!({ "title": "T", "books": many })).contains("at most 50"));
    let fifty: Vec<Value> = (1..=50).map(book).collect();
    assert!(ShowBooksArgs::parse(&args(json!({ "title": "T", "books": fifty }))).is_ok());
    let long = "x".repeat(catalogue::SHOW_BOOKS_TITLE_MAX + 1);
    assert!(fails(json!({ "title": long, "books": [book(1)] })).contains("keep it to 80"));
    let persian = "ک".repeat(catalogue::SHOW_BOOKS_TITLE_MAX);
    assert!(
        ShowBooksArgs::parse(&args(json!({ "title": persian, "books": [book(1)] }))).is_ok(),
        "counted in characters, not bytes"
    );
    let reason = "y".repeat(catalogue::SHOW_BOOKS_REASON_MAX + 1);
    assert!(
        fails(json!({ "title": "T", "books": [{ "book_id": 1, "reason": reason }] }))
            .contains("books[0].reason")
    );
    assert!(fails(json!({ "title": "T", "books": [{ "reason": "r" }] })).contains("book_id"));
    assert!(fails(json!({ "title": "T", "books": [{ "book_id": 0 }] })).contains("positive"));
    assert!(fails(json!({ "title": "T", "books": [7] })).contains("must be an object"));
    assert!(
        fails(json!({ "title": "T", "books": [{ "book_id": 1, "why": "x" }] }))
            .contains("Unknown argument `why`")
    );
    assert!(fails(json!({ "title": "T", "books": [book(1)], "x": 1 })).contains("Unknown"));
}

#[test]
fn the_schema_check_finds_what_breaks_it() {
    let schema = catalogue::tool("open_in_app")
        .unwrap()
        .output_schema
        .clone();
    assert!(catalogue::conforms(&schema, &json!({ "opened": "book", "id": 3 })).is_ok());
    assert!(catalogue::conforms(&schema, &json!({ "opened": "book" })).is_err());
    assert!(catalogue::conforms(&schema, &json!({ "opened": "shelf", "id": 3 })).is_err());
    assert!(catalogue::conforms(&schema, &json!({ "opened": "book", "id": "3" })).is_err());
    assert!(catalogue::conforms(&schema, &json!({ "opened": "book", "id": 3, "x": 1 })).is_err());
}

// ----- the link -----

/// A directory of the test's own, private as the app makes the socket's.
fn temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn tool_call(tool: &str) -> ToolCall {
    ToolCall {
        tool: tool.into(),
        arguments: Map::new(),
        client: ClientInfo {
            name: "claude-code".into(),
            version: Some("2.1".into()),
        },
    }
}

#[test]
fn with_the_app_closed_a_call_says_to_open_it() {
    let dir = temp();
    let backend = SocketBackend::new(dir.path().join("mcp.sock"), None);
    let error = backend
        .call(&tool_call("library"), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotRunning);
    assert_eq!(
        error.message,
        "Hardcover Desktop isn't running. Open it, then try again."
    );

    // Through the server: discovery still answers, and the call is a tool error.
    let messages = session(
        Arc::new(SocketBackend::new(dir.path().join("mcp.sock"), None)),
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": { "_meta": modern_meta() } }),
            modern_call(2, "library", json!({})),
        ],
    );
    assert_eq!(reply_ok(&messages, 1)["resultType"], "complete");
    let result = &reply(&messages, 2)["result"];
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["content"][0]["text"],
        "Hardcover Desktop isn't running. Open it, then try again."
    );
}

fn reply_ok(messages: &[Value], id: i64) -> &Value {
    &reply(messages, id)["result"]
}

#[test]
fn with_assistants_off_a_call_says_to_turn_them_on() {
    let dir = temp();
    // The app answers on its instance socket, not on the assistants' one.
    let instance = dir.path().join("instance.sock");
    let _listening = UnixListener::bind(&instance).unwrap();
    let backend = SocketBackend::new(dir.path().join("mcp.sock"), Some(instance));
    let error = backend
        .call(&tool_call("library"), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Disabled);
    assert!(error.message.contains("Settings"));
}

#[test]
fn a_call_goes_to_the_app_and_back() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    let listener = Listener::bind(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "private to the user");
    let (seen_tx, seen) = mpsc::channel();
    let serving = listener
        .serve(move |request, responder| {
            seen_tx.send(request.clone()).unwrap();
            responder.send(Ok(ToolOutput {
                structured: json!({ "books": [], "total": 0 }),
                text: format!("{} for {}", request.tool, request.client.name),
            }));
        })
        .unwrap();

    // The whole chain: stdio server, socket, app.
    let messages = session(
        Arc::new(SocketBackend::new(path.clone(), None)),
        &[modern_call(1, "library", json!({ "status": "read" }))],
    );
    let result = &reply(&messages, 1)["result"];
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], "library for test-client");
    assert_eq!(result["structuredContent"]["total"], 0);
    let request = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(request.version, LINK_VERSION);
    assert_eq!(request.arguments["status"], "read");
    assert_eq!(request.client.version.as_deref(), Some("1.0"));

    serving.stop();
    // The listener removes its socket as it stops.
    let start = std::time::Instant::now();
    while path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "socket left behind"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A raw request on `path`; the reply's JSON.
fn raw(path: &std::path::Path, line: &str) -> Value {
    let mut stream = UnixStream::connect(path).unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

#[test]
fn an_older_app_asks_to_be_restarted() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    let called = Arc::new(AtomicBool::new(false));
    let flag = called.clone();
    let _serving = Listener::bind(&path)
        .unwrap()
        .serve(move |_, responder| {
            flag.store(true, Ordering::Release);
            responder.send(Err(CallError::failed("unreachable")));
        })
        .unwrap();
    let newer = raw(
        &path,
        &json!({ "version": LINK_VERSION + 1, "tool": "library", "arguments": {}, "client": { "name": "x" } })
            .to_string(),
    );
    assert_eq!(newer["error"]["kind"], "outdated");
    assert_eq!(
        newer["error"]["message"],
        "Restart Hardcover Desktop to finish updating."
    );
    let unknown_tool = raw(
        &path,
        &json!({ "version": 1, "tool": "write_review", "arguments": {}, "client": { "name": "x" } })
            .to_string(),
    );
    assert_eq!(unknown_tool["error"]["kind"], "outdated");
    let garbled = raw(&path, "not json");
    assert_eq!(garbled["error"]["kind"], "failed");
    assert!(!called.load(Ordering::Acquire), "none reached the handler");
}

#[test]
fn hanging_up_cancels_the_call_in_the_app() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    let (responders_tx, responders) = mpsc::channel();
    let _serving = Listener::bind(&path)
        .unwrap()
        .serve(move |_, responder| responders_tx.send(responder).unwrap())
        .unwrap();

    let cancelled = Arc::new(AtomicBool::new(false));
    let backend = SocketBackend::new(path, None);
    let caller = {
        let cancelled = cancelled.clone();
        std::thread::spawn(move || backend.call(&tool_call("library"), &cancelled))
    };
    let responder = responders.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!responder.is_cancelled());
    cancelled.store(true, Ordering::Release);
    assert!(caller.join().unwrap().is_err());
    let start = std::time::Instant::now();
    while !responder.is_cancelled() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "the app never noticed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // A reply after that goes nowhere, harmlessly.
    responder.send(Ok(ToolOutput {
        structured: json!({}),
        text: String::new(),
    }));
}

#[test]
fn a_reply_the_app_never_sends_is_an_error_not_a_hang() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    // The handler drops its responder: the app couldn't take the call.
    let _serving = Listener::bind(&path)
        .unwrap()
        .serve(|_, responder| drop(responder))
        .unwrap();
    let error = SocketBackend::new(path, None)
        .call(&tool_call("library"), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Failed);
}

#[test]
fn binding_replaces_a_dead_socket_and_refuses_a_live_one() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    // Left by a copy that crashed: nobody answers.
    drop(UnixListener::bind(&path).unwrap());
    let serving = Listener::bind(&path)
        .unwrap()
        .serve(|_, r| drop(r))
        .unwrap();
    // Another copy answers now.
    let refused = Listener::bind(&path).err().unwrap();
    assert_eq!(refused.kind(), std::io::ErrorKind::AddrInUse);
    drop(serving);
    // Something that isn't a socket is never deleted.
    let file = dir.path().join("other.sock");
    std::fs::write(&file, b"keep").unwrap();
    assert!(Listener::bind(&file).is_err());
    let mut kept = String::new();
    std::fs::File::open(&file)
        .unwrap()
        .read_to_string(&mut kept)
        .unwrap();
    assert_eq!(kept, "keep");
}

#[test]
fn the_sockets_directory_is_made_private() {
    let dir = temp();
    // Ours but open to others (a umask of 002, or a hand-made directory):
    // made 0700 before anything is bound in it.
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    for mode in [0o755, 0o775, 0o777] {
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(mode)).unwrap();
        let serving = Listener::bind(&shared.join("mcp.sock"))
            .unwrap_or_else(|e| panic!("{mode:o}: {e}"))
            .serve(|_, r| drop(r))
            .unwrap();
        let now = std::fs::metadata(&shared).unwrap().permissions().mode();
        assert_eq!(now & 0o777, 0o700, "from {mode:o}");
        serving.stop();
    }
    // A new directory is made private.
    let fresh = dir.path().join("fresh/mcp");
    let _listener = Listener::bind(&fresh.join("mcp.sock")).unwrap();
    let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    // A link in the directory's place is refused, not followed.
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    let refused = Listener::bind(&link.join("mcp.sock")).err().unwrap();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
fn the_server_trusts_only_a_private_directory() {
    let dir = temp();
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    let path = open.join("mcp.sock");
    let _serving = Listener::bind(&path)
        .unwrap()
        .serve(|_, r| drop(r))
        .unwrap();
    // Opened up after the app bound it: anyone could have put a socket there.
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
    let error = SocketBackend::new(path, None)
        .call(&tool_call("library"), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Failed);
    assert!(error.message.contains("isn't private"), "{}", error.message);
    // No directory at all: the app has never listened.
    let error = SocketBackend::new(dir.path().join("none/mcp.sock"), None)
        .call(&tool_call("library"), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotRunning);
}

#[test]
fn stopping_needs_no_socket_file() {
    let dir = temp();
    let path = dir.path().join("mcp.sock");
    let serving = Listener::bind(&path)
        .unwrap()
        .serve(|_, r| drop(r))
        .unwrap();
    // Gone from under it (a tidy-up, another copy's bind): nothing can
    // connect to wake it, and stopping must still return.
    std::fs::remove_file(&path).unwrap();
    let (done_tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        serving.stop();
        done_tx.send(()).unwrap();
    });
    done.recv_timeout(Duration::from_secs(5))
        .expect("stop returned");
    // And the path is free to bind again.
    let _again = Listener::bind(&path).unwrap();
}

#[test]
fn every_reply_kind_round_trips() {
    for kind in [
        ErrorKind::NotRunning,
        ErrorKind::Disabled,
        ErrorKind::Outdated,
        ErrorKind::NotSignedIn,
        ErrorKind::InvalidArguments,
        ErrorKind::Timeout,
        ErrorKind::Failed,
    ] {
        let json = serde_json::to_value(kind).unwrap();
        assert_eq!(serde_json::from_value::<ErrorKind>(json).unwrap(), kind);
    }
    // A kind a newer app sends reads as a plain failure.
    assert_eq!(
        serde_json::from_value::<ErrorKind>(json!("on_fire")).unwrap(),
        ErrorKind::Failed
    );
}

// ----- the demo's socket -----

#[test]
fn the_demo_socket_falls_back_to_the_users_run_directory_then_temp() {
    use std::path::Path;

    let uid = super::link::current_uid().unwrap();
    let root = tempfile::tempdir().unwrap();
    let run_user = root.path().join("run-user");
    let temp = root.path().join("tmp");
    std::fs::create_dir_all(&run_user).unwrap();
    let runtime = Path::new("/xdg-runtime/hardcover-desktop");
    let fallback = temp.join(format!("hardcover-desktop-mcp-demo-{uid}"));

    // XDG_RUNTIME_DIR wins.
    assert_eq!(
        super::demo_socket_dir(Some(runtime), uid, &run_user, &temp),
        runtime.join("mcp-demo")
    );
    // Without it, no run directory for the user: the temporary directory.
    assert_eq!(
        super::demo_socket_dir(None, uid, &run_user, &temp),
        fallback
    );
    // A run directory named for someone else, or not a directory, isn't used.
    let other = uid.wrapping_add(1);
    std::fs::create_dir(run_user.join(other.to_string())).unwrap();
    assert_eq!(
        super::demo_socket_dir(None, other, &run_user, &temp),
        temp.join(format!("hardcover-desktop-mcp-demo-{other}"))
    );
    std::fs::write(run_user.join(uid.to_string()), "").unwrap();
    assert_eq!(
        super::demo_socket_dir(None, uid, &run_user, &temp),
        fallback
    );
    // The user's own run directory.
    std::fs::remove_file(run_user.join(uid.to_string())).unwrap();
    std::fs::create_dir(run_user.join(uid.to_string())).unwrap();
    assert_eq!(
        super::demo_socket_dir(None, uid, &run_user, &temp),
        run_user
            .join(uid.to_string())
            .join("hardcover-desktop")
            .join("mcp-demo")
    );
}
