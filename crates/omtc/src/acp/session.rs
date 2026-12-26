use super::*;

mod workspace_access;
mod viewer_history;
mod rpc;
pub(super) use rpc::format_acp_rpc_error_message;
mod initialization;
mod agent_events;
mod reverse_rpc;
mod viewer_commands;
mod subagents;
mod session_metadata;
mod session_switch;
mod provider_switch;
mod prompts;
mod lifecycle;
mod persistence;
