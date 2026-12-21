//! Built-in ACP agent contract shared across Rust crates and checked against
//! the web frontend's icon/UI registry (`web/src/js/acp_agents.js`).
//!
//! Adding a new built-in ACP agent starts by adding a variant to
//! [`BuiltinAcpAgent`]. Every method below uses an exhaustive `match` with no
//! wildcard arm so `cargo check` rejects incomplete integrations at compile time.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinAcpAgent {
    Antigravity,
    Claude,
    Codex,
    Pi,
    OpenCode,
    Qoder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpGoalProtocol {
    /// Codex: try `_session/goal` RPC first and fall back to `/goal ...` on `-32601`.
    CodexRpcWithSlashFallback,
    /// Antigravity: `/goal <objective>` and `/goal cancel`.
    AntigravitySlashCancel,
    /// OpenCode: `/goal <objective>`, `/goal clear`, `/goal pause`, `/goal resume`.
    SlashClearPauseResume,
    /// Generic slash-command agents: `/goal <objective>`, optional clear/pause/resume if advertised.
    SlashSetOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpRenameProtocol {
    /// Codex: try `session/set_title`, then `_session/rename`, then `/rename <name>` only if advertised;
    /// otherwise preserve OMT's own session name locally without sending an LLM prompt turn.
    CodexRpcWithSlashFallback,
    /// Agents with native `/rename <name>` support: try `session/set_title`, fall back to `/rename <name>`
    /// only when advertised in `available_commands`; otherwise preserve OMT's own session name locally.
    RpcWithSlashRename,
    /// Agents where slash rename depends on adapter/plugin support (e.g. Pi, OpenCode, Claude, Antigravity, Qoder):
    /// try `session/set_title`, and on `-32601` only send `/rename` or `/name` when advertised in `available_commands`;
    /// otherwise preserve OMT's own session name locally.
    RpcWithAdvertisedSlashRenameOrName,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpModeSemantics {
    /// Agent's `mode` config/modes control permission level alongside work mode.
    PermissionIntegrated,
    /// Agent's `mode` option is a work mode independent of permission rules (e.g. OpenCode).
    WorkModeSeparated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpLlmProxyModelPolicy {
    /// Provider swap may proceed when protocol/env match.
    HotSwapAllowed,
    /// Startup model or context-window changes require a new session.
    RestartOnModelOrContextChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpQuotaProbe {
    /// Antigravity CLI (`agy usage --json`).
    Antigravity,
    /// Claude Code official OAuth usage endpoint (`~/.claude/.credentials.json`).
    Claude,
    /// Codex official subscription usage (`chatgpt.com/backend-api/wham/usage` + local rollout fallback).
    Codex,
    /// No official subscription quota endpoint.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinAcpAgentSpec {
    pub agent: BuiltinAcpAgent,
    pub id: &'static str,
    pub display_name: &'static str,
    pub icon_key: &'static str,
    pub goal_protocol: AcpGoalProtocol,
    pub rename_protocol: AcpRenameProtocol,
    pub mode_semantics: AcpModeSemantics,
    pub llm_proxy_model_policy: AcpLlmProxyModelPolicy,
    pub quota_probe: AcpQuotaProbe,
    /// Whether proxy catalog model resolution uses `provider/model` style IDs.
    pub proxy_catalog_scoped_model: bool,
}

pub const ALL_BUILTIN_ACP_AGENTS: [BuiltinAcpAgent; 6] = [
    BuiltinAcpAgent::Antigravity,
    BuiltinAcpAgent::Claude,
    BuiltinAcpAgent::Codex,
    BuiltinAcpAgent::Pi,
    BuiltinAcpAgent::OpenCode,
    BuiltinAcpAgent::Qoder,
];

impl BuiltinAcpAgent {
    pub const fn spec(self) -> BuiltinAcpAgentSpec {
        match self {
            Self::Antigravity => BuiltinAcpAgentSpec {
                agent: Self::Antigravity,
                id: "antigravity",
                display_name: "Antigravity",
                icon_key: "antigravity",
                goal_protocol: AcpGoalProtocol::AntigravitySlashCancel,
                rename_protocol: AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName,
                mode_semantics: AcpModeSemantics::PermissionIntegrated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::HotSwapAllowed,
                quota_probe: AcpQuotaProbe::Antigravity,
                proxy_catalog_scoped_model: false,
            },
            Self::Claude => BuiltinAcpAgentSpec {
                agent: Self::Claude,
                id: "claude",
                display_name: "Claude Code",
                icon_key: "claude",
                goal_protocol: AcpGoalProtocol::SlashSetOnly,
                rename_protocol: AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName,
                mode_semantics: AcpModeSemantics::PermissionIntegrated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::HotSwapAllowed,
                quota_probe: AcpQuotaProbe::Claude,
                proxy_catalog_scoped_model: false,
            },
            Self::Codex => BuiltinAcpAgentSpec {
                agent: Self::Codex,
                id: "codex",
                display_name: "Codex",
                icon_key: "codex",
                goal_protocol: AcpGoalProtocol::CodexRpcWithSlashFallback,
                rename_protocol: AcpRenameProtocol::CodexRpcWithSlashFallback,
                mode_semantics: AcpModeSemantics::PermissionIntegrated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::RestartOnModelOrContextChange,
                quota_probe: AcpQuotaProbe::Codex,
                proxy_catalog_scoped_model: false,
            },
            Self::Pi => BuiltinAcpAgentSpec {
                agent: Self::Pi,
                id: "pi",
                display_name: "Pi",
                icon_key: "pi",
                goal_protocol: AcpGoalProtocol::SlashSetOnly,
                rename_protocol: AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName,
                mode_semantics: AcpModeSemantics::PermissionIntegrated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::RestartOnModelOrContextChange,
                quota_probe: AcpQuotaProbe::None,
                proxy_catalog_scoped_model: true,
            },
            Self::OpenCode => BuiltinAcpAgentSpec {
                agent: Self::OpenCode,
                id: "opencode",
                display_name: "OpenCode",
                icon_key: "opencode",
                goal_protocol: AcpGoalProtocol::SlashClearPauseResume,
                rename_protocol: AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName,
                mode_semantics: AcpModeSemantics::WorkModeSeparated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::RestartOnModelOrContextChange,
                quota_probe: AcpQuotaProbe::None,
                proxy_catalog_scoped_model: true,
            },
            Self::Qoder => BuiltinAcpAgentSpec {
                agent: Self::Qoder,
                id: "qoder",
                display_name: "Qoder",
                icon_key: "qoder",
                goal_protocol: AcpGoalProtocol::SlashSetOnly,
                rename_protocol: AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName,
                mode_semantics: AcpModeSemantics::PermissionIntegrated,
                llm_proxy_model_policy: AcpLlmProxyModelPolicy::RestartOnModelOrContextChange,
                quota_probe: AcpQuotaProbe::None,
                proxy_catalog_scoped_model: true,
            },
        }
    }

    pub const fn id(self) -> &'static str {
        self.spec().id
    }

    pub const fn display_name(self) -> &'static str {
        self.spec().display_name
    }

    pub const fn icon_key(self) -> &'static str {
        self.spec().icon_key
    }

    pub fn from_id(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "pi" => Some(Self::Pi),
            "opencode" => Some(Self::OpenCode),
            "qoder" | "qodercli" | "qcoder" => Some(Self::Qoder),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn builtin_agents_have_unique_ids_and_icons_and_roundtrip() {
        let mut ids = HashSet::new();
        let mut icons = HashSet::new();
        for agent in ALL_BUILTIN_ACP_AGENTS {
            let spec = agent.spec();
            assert!(!spec.id.is_empty());
            assert!(!spec.display_name.is_empty());
            assert!(!spec.icon_key.is_empty());
            assert!(ids.insert(spec.id), "duplicate builtin agent id {}", spec.id);
            assert!(
                icons.insert(spec.icon_key),
                "duplicate builtin agent icon_key {}",
                spec.icon_key
            );
            assert_eq!(BuiltinAcpAgent::from_id(spec.id), Some(agent));
        }
        assert_eq!(BuiltinAcpAgent::from_id("qodercli"), Some(BuiltinAcpAgent::Qoder));
        assert_eq!(BuiltinAcpAgent::from_id("qcoder"), Some(BuiltinAcpAgent::Qoder));
        // Antigravity, Claude, and Qoder ACP do not expose a slash `/rename` command in headless mode;
        // they must not blindly emit `/rename` prompt turns when RPC rename is unsupported.
        assert_eq!(
            BuiltinAcpAgent::Antigravity.spec().rename_protocol,
            AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName
        );
        assert_eq!(
            BuiltinAcpAgent::Claude.spec().rename_protocol,
            AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName
        );
        assert_eq!(
            BuiltinAcpAgent::Qoder.spec().rename_protocol,
            AcpRenameProtocol::RpcWithAdvertisedSlashRenameOrName
        );
    }
}
