//! How much each assistant may do (Settings → AI assistants): read only,
//! ask first (the app's questions) or without asking. An assistant without
//! a mode of its own follows "Make changes without asking"
//! (`Preferences::assistant_mode`).
//!
//! The mode goes by the name the assistant gives itself, which it chooses:
//! it keeps an honest assistant within what the reader allowed, and is no
//! boundary against one that names itself after another.

use gpui_kit::App;
use hardcover_core::mcp::catalogue::Tool;
use hardcover_core::mcp::link::{CallError, ClientInfo};
use hardcover_core::prefs::AssistantMode;

use super::announce::{assistant_key, assistant_name};
use crate::preferences::AppPreferences;

/// Tools that aren't read-only to MCP but change nothing of the reader's:
/// they only show something in the window, so a read-only assistant may
/// call them.
const SHOWS_ONLY: [&str; 2] = ["open_in_app", "show_books"];

/// The mode of the assistant `client` names.
pub fn mode_of(client: &ClientInfo, cx: &App) -> AssistantMode {
    cx.try_global::<AppPreferences>()
        .map_or(AssistantMode::AskFirst, |p| {
            p.0.read(cx).assistant_mode(&assistant_key(client))
        })
}

/// Whether a read-only assistant may call `tool`.
pub fn allowed_read_only(tool: &Tool) -> bool {
    tool.annotations.read_only || SHOWS_ONLY.contains(&tool.name)
}

/// Why a read-only assistant's call of `tool` is refused, if it is.
pub fn refusal(tool: &Tool, client: &ClientInfo, cx: &App) -> Option<CallError> {
    (mode_of(client, cx) == AssistantMode::ReadOnly && !allowed_read_only(tool)).then(|| {
        CallError::failed(format!(
            "Hardcover Desktop is set to let {} read only. The reader can change this in \
             Settings → AI assistants.",
            assistant_name(client)
        ))
    })
}

#[cfg(test)]
mod tests {
    use hardcover_core::mcp::catalogue;

    use super::*;

    /// Read only allows what reads or only shows, and nothing that writes.
    #[test]
    fn read_only_allows_reads_and_showing_only() {
        let allowed: Vec<_> = catalogue::tools()
            .iter()
            .filter(|t| !t.annotations.read_only && allowed_read_only(t))
            .map(|t| t.name)
            .collect();
        assert_eq!(allowed, ["open_in_app"]);
        for name in [
            "show_books",
            "proposal_status",
            "library_entry",
            "search_notes",
        ] {
            assert!(allowed_read_only(catalogue::tool(name).unwrap()), "{name}");
        }
        for name in [
            "propose_changes",
            "set_status",
            "set_notes",
            "never_recommend",
        ] {
            assert!(!allowed_read_only(catalogue::tool(name).unwrap()), "{name}");
        }
    }
}
