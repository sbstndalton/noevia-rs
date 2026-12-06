//! The Web chip: a per-turn "no internet" choice, enforced at the gateway plus a Hermes
//! `pre_tool_call` policy plugin (spec section h).
//!
//! The gateway decides the turn's [`WebChoice`] (user cap AND the turn's choice; no choice means
//! the channel default, and no default means blocked), records it for the turn, and the policy
//! plugin asks [`tool_allowed`]'s rule before every tool call. Missing or unreadable decision =
//! blocked (fail closed). The network-level egress rule on the Hermes container is the backstop;
//! this rule is what makes the chip mean something to the model and the user.

/// The turn's web access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebChoice {
    Allowed,
    #[default]
    Blocked,
}

/// Exact tool names that reach the internet directly.
const WEB_TOOLS: &[&str] = &["web_search", "web_extract"];
/// Tool name prefixes that reach the internet (the browser toolset).
const WEB_PREFIXES: &[&str] = &["browser_"];
/// Tools that can reach the internet indirectly (a script or shell can call `curl` or the web
/// tools); blocked whenever web is blocked.
const INDIRECT_TOOLS: &[&str] = &["execute_code", "terminal", "process"];
/// Noevia MCP servers that stay on the LAN and are allowed with web off (Hermes names MCP tools
/// `mcp__<server>__<tool>`).
pub const LOCAL_MCP_SERVERS: &[&str] = &["noevia_diary", "noevia_sources", "noevia_docling"];

/// Combines the account's cap (an admin can switch web off for a user), the turn's explicit
/// choice and the channel default. Web is allowed only when the cap allows it AND (the turn
/// allows it, or the turn said nothing and the channel default allows it).
pub fn effective(
    user_cap: WebChoice,
    turn: Option<WebChoice>,
    channel_default: WebChoice,
) -> WebChoice {
    if user_cap == WebChoice::Blocked {
        return WebChoice::Blocked;
    }
    turn.unwrap_or(channel_default)
}

/// Whether `tool_name` may run in a turn whose web access is `choice`. With web allowed every
/// tool passes this rule (Hermes's own approvals still apply). With web blocked: the web and
/// browser tools, the indirect tools and every MCP tool not on [`LOCAL_MCP_SERVERS`] are refused.
pub fn tool_allowed(choice: WebChoice, tool_name: &str) -> bool {
    if choice == WebChoice::Allowed {
        return true;
    }
    if WEB_TOOLS.contains(&tool_name) || INDIRECT_TOOLS.contains(&tool_name) {
        return false;
    }
    if WEB_PREFIXES.iter().any(|p| tool_name.starts_with(p)) {
        return false;
    }
    if let Some(rest) = tool_name.strip_prefix("mcp__") {
        let server = rest.split("__").next().unwrap_or("");
        return LOCAL_MCP_SERVERS.contains(&server);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use WebChoice::{Allowed, Blocked};

    #[test]
    fn default_is_blocked() {
        assert_eq!(WebChoice::default(), Blocked);
        assert_eq!(effective(Allowed, None, WebChoice::default()), Blocked);
    }

    #[test]
    fn cap_wins_then_turn_then_default() {
        assert_eq!(effective(Blocked, Some(Allowed), Allowed), Blocked);
        assert_eq!(effective(Allowed, Some(Blocked), Allowed), Blocked);
        assert_eq!(effective(Allowed, Some(Allowed), Blocked), Allowed);
        assert_eq!(effective(Allowed, None, Allowed), Allowed);
    }

    #[test]
    fn blocked_turn_refuses_network_tools() {
        for t in [
            "web_search",
            "web_extract",
            "browser_navigate",
            "browser_click",
            "execute_code",
            "terminal",
            "process",
            "mcp__github__create_issue",
            "mcp__noevia_diaryx__read",
            "mcp__",
        ] {
            assert!(!tool_allowed(Blocked, t), "{t}");
            assert!(tool_allowed(Allowed, t), "{t}");
        }
    }

    #[test]
    fn blocked_turn_keeps_local_tools() {
        for t in [
            "read_file",
            "memory",
            "todo",
            "session_search",
            "mcp__noevia_diary__search",
            "mcp__noevia_sources__query",
        ] {
            assert!(tool_allowed(Blocked, t), "{t}");
        }
    }
}
