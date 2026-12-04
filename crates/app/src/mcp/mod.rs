//! AI assistants: the `mcp` subcommand and the app's side of it.
//!
//! An assistant starts `hardcover-desktop mcp`, which [`run_stdio`] serves:
//! nothing of GPUI starts, and it never signs in or opens the keyring or the
//! library cache. It forwards each tool call over a Unix socket to the app
//! running, whose [`host`] answers through its models, its session and its
//! catalogue, as the views do (`hardcover_core::mcp` has the protocol).
//!
//! - The socket: `mcp/mcp.sock` in the data directory, bound only by the copy
//!   that holds the instance; the demo build binds its own
//!   (`hardcover_core::mcp::demo_socket_path`), and its `mcp` talks to it.
//! - The app listens only while Settings' "AI assistants" switch is on
//!   (`Preferences::ai_assistants`, off by default; on in the demo, whose
//!   preferences aren't saved).
//! - Each tool's answer is a handler in [`tools`], one file per area.
//! - Every call is kept in the [`activity`] log, which the reader sees on
//!   the Assistant activity page, with Undo for a change still exact.

pub mod activity;
mod host;
pub mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use hardcover_core::mcp::link::SocketBackend;
use hardcover_core::mcp::server::{self, ServerInfo};
use hardcover_core::mcp::{self as core_mcp, SERVER_NAME};

pub use host::{Listening, McpHost, init};

/// The subcommand that starts the server.
pub const SUBCOMMAND: &str = "mcp";

/// Serves an assistant on stdin and stdout until it closes them; the
/// process's exit code. Run from `main` before anything else starts.
pub fn run_stdio() -> i32 {
    let socket = socket_path().unwrap_or_else(|e| {
        eprintln!("hardcover: {e}");
        PathBuf::new()
    });
    // Tells "closed" from "assistants off"; the demo has no instance.
    let instance = if cfg!(feature = "demo") {
        None
    } else {
        core_mcp::instance_socket_path().ok()
    };
    let backend = Arc::new(SocketBackend::new(socket, instance));
    let info = ServerInfo {
        name: SERVER_NAME.into(),
        version: env!("CARGO_PKG_VERSION").into(),
    };
    match server::serve_stdio(backend, info) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("hardcover: the assistant's input failed: {e}");
            1
        }
    }
}

/// The socket this build listens on, and its `mcp` calls.
pub fn socket_path() -> hardcover_core::Result<PathBuf> {
    if cfg!(feature = "demo") {
        core_mcp::demo_socket_path()
    } else {
        core_mcp::socket_path()
    }
}

/// How an assistant starts this copy's server: `<launcher> mcp`, where the
/// launcher is the AppImage file or the executable
/// (`hardcover_core::update::launcher_path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub program: PathBuf,
}

impl LaunchCommand {
    /// The command as a shell line: `/path/to/hardcover-desktop mcp`.
    pub fn shell(&self) -> String {
        format!(
            "{} {SUBCOMMAND}",
            shell_quote(&self.program.to_string_lossy())
        )
    }

    /// The line that adds it to Claude Code.
    pub fn claude_code(&self) -> String {
        format!("claude mcp add {SERVER_NAME} -- {}", self.shell())
    }

    /// The `mcpServers` block most assistants' settings take.
    pub fn json(&self) -> String {
        let config = serde_json::json!({
            "mcpServers": {
                SERVER_NAME: {
                    "command": self.program.to_string_lossy(),
                    "args": [SUBCOMMAND],
                },
            },
        });
        serde_json::to_string_pretty(&config).unwrap_or_default()
    }
}

/// `text` as one word for a POSIX shell: as it is when it is plain, else in
/// single quotes.
fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commands_quote_the_path() {
        let plain = LaunchCommand {
            program: "/home/reader/.local/bin/hardcover-desktop".into(),
        };
        assert_eq!(
            plain.claude_code(),
            "claude mcp add hardcover -- /home/reader/.local/bin/hardcover-desktop mcp"
        );
        let spaced = LaunchCommand {
            program: "/home/reader/My Apps/Hardcover's.AppImage".into(),
        };
        assert_eq!(
            spaced.shell(),
            r"'/home/reader/My Apps/Hardcover'\''s.AppImage' mcp"
        );
        let json: serde_json::Value = serde_json::from_str(&spaced.json()).unwrap();
        assert_eq!(
            json["mcpServers"]["hardcover"]["command"],
            "/home/reader/My Apps/Hardcover's.AppImage"
        );
        assert_eq!(json["mcpServers"]["hardcover"]["args"][0], "mcp");
    }
}
