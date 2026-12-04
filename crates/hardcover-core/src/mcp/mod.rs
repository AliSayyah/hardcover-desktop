//! The MCP server: AI assistants read and change the library through the
//! running app.
//!
//! `hardcover-desktop mcp` is a thin server an MCP client (an AI assistant)
//! starts and talks to over stdio, newline-delimited JSON-RPC
//! ([`server::serve`]). It never signs in, calls Hardcover, or opens the
//! keyring or the library cache: each tool call is forwarded over a Unix
//! socket to the running app ([`link`]), which answers it through its own
//! models, session, rate limiter and cache. With the app closed it still
//! answers discovery and the tool list, and a tool call is an error that says
//! to open the app.
//!
//! - [`server`]: the JSON-RPC loop, for both eras of the protocol. A request
//!   whose `_meta` names its protocol version is served statelessly (the
//!   2026-07-28 revision); `initialize` starts a session of the earlier,
//!   handshake-based revisions for the rest of the process.
//! - [`catalogue`]: every tool, with its schemas, annotations, the scopes it
//!   needs and how long it may take, and the parsers of its arguments. Here,
//!   not in the app, so the server lists tools without the app.
//! - [`prompts`]: the prompts (an assistant's slash commands), static text
//!   naming the tools to call, so they work with the app closed too.
//! - [`link`]: the internal protocol between the server and the app, one
//!   request per connection, and both of its ends.
//!
//! The socket ([`socket_path`]) is `mcp/mcp.sock` in the data directory,
//! beside `instance.sock`, in a directory only the user can open; the demo
//! build uses its own ([`demo_socket_path`]).

pub mod catalogue;
pub mod link;
pub mod prompts;
pub mod server;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// The protocol revision that carries its version on every request.
pub const MODERN_VERSION: &str = "2026-07-28";

/// The earlier, handshake-based revisions `initialize` accepts, newest
/// first. A client asking for another gets the newest.
pub const LEGACY_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// Every revision served, newest first.
pub const SUPPORTED_VERSIONS: [&str; 4] = [
    MODERN_VERSION,
    LEGACY_VERSIONS[0],
    LEGACY_VERSIONS[1],
    LEGACY_VERSIONS[2],
];

/// The name the server gives clients, and the one `claude mcp add` takes.
pub const SERVER_NAME: &str = "hardcover";

const SOCKET_FILE: &str = "mcp.sock";
/// The socket's own directory, private to the user ([`link::Listener::bind`]).
const SOCKET_DIR: &str = "mcp";
const DEMO_SOCKET_DIR: &str = "mcp-demo";

/// Where the app listens: `mcp/mcp.sock` in the data directory, beside
/// `instance.sock`, in a directory of its own that only the user can open.
/// Only the copy that holds the instance binds it.
///
/// # Errors
///
/// Returns an error if the home directory can't be located.
pub fn socket_path() -> Result<PathBuf> {
    Ok(crate::project_dirs()?
        .data_dir()
        .join(SOCKET_DIR)
        .join(SOCKET_FILE))
}

/// Where the demo build listens. It never claims the instance, so it has a
/// socket of its own: `$XDG_RUNTIME_DIR/hardcover-desktop/mcp-demo/mcp.sock`;
/// without `XDG_RUNTIME_DIR`, the same under `/run/user/<uid>`, where it
/// usually points (Codex starts its servers with only `HOME`, `PATH` and a
/// few others, so the server finds the app the app's way); else
/// `hardcover-desktop-mcp-demo-<uid>/mcp.sock` in the temporary directory.
/// Each directory is the socket's own, private to the user. The real build
/// never uses it ([`socket_path`]).
///
/// # Errors
///
/// Returns an error if the home directory can't be located.
pub fn demo_socket_path() -> Result<PathBuf> {
    let dirs = crate::project_dirs()?;
    let uid = link::current_uid()
        .map_err(|e| Error::Storage(format!("could not tell who is running: {e}")))?;
    let dir = demo_socket_dir(
        dirs.runtime_dir(),
        uid,
        Path::new("/run/user"),
        &std::env::temp_dir(),
    );
    Ok(dir.join(SOCKET_FILE))
}

/// [`demo_socket_path`]'s directory: in the app's runtime directory
/// (`runtime`, `$XDG_RUNTIME_DIR/hardcover-desktop`), else under
/// `<run_user>/<uid>` when that is a real directory of `uid`'s, else in
/// `temp`.
fn demo_socket_dir(runtime: Option<&Path>, uid: u32, run_user: &Path, temp: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt as _;
    if let Some(dir) = runtime {
        return dir.join(DEMO_SOCKET_DIR);
    }
    let own = run_user.join(uid.to_string());
    if std::fs::symlink_metadata(&own).is_ok_and(|m| m.is_dir() && m.uid() == uid) {
        own.join(crate::APP_DIR_NAME).join(DEMO_SOCKET_DIR)
    } else {
        temp.join(format!("{}-{DEMO_SOCKET_DIR}-{uid}", crate::APP_DIR_NAME))
    }
}

/// The running app's `instance.sock`, which answers whenever the app runs,
/// whether or not it listens for assistants.
///
/// # Errors
///
/// Returns an error if the home directory can't be located.
pub fn instance_socket_path() -> Result<PathBuf> {
    Ok(crate::instance::socket_in(
        crate::project_dirs()?.data_dir(),
    ))
}
