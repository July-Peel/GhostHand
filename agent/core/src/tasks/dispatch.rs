//! MCP tool call dispatcher enforcing platform whitelists and Go-equivalent argument validation.

use gh_music::validate_audio_args;
use gh_protocol::{
    validate_base_tool, MCPCall, MCPResult, Platform, TOOL_MUSIC_CONTROL, TOOL_MUSIC_DOWNLOAD,
    TOOL_MUSIC_PLAY, TOOL_MUSIC_SEARCH, TOOL_STATUS, TOOL_TTS_CONTROL, TOOL_TTS_SPEAK,
    TOOL_TTS_VOICES,
};

use crate::tasks::tools::is_tool_allowed;

pub fn is_audio_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_MUSIC_SEARCH
            | TOOL_MUSIC_PLAY
            | TOOL_MUSIC_DOWNLOAD
            | TOOL_MUSIC_CONTROL
            | TOOL_TTS_SPEAK
            | TOOL_TTS_CONTROL
            | TOOL_TTS_VOICES
    )
}

/// Validate an inbound `mcp.tool_call` against platform whitelist and strict argument schema.
pub fn validate_mcp_call(platform: &Platform, call: &MCPCall) -> Result<(), MCPResult> {
    if !is_tool_allowed(platform, &call.tool_name) {
        return Err(MCPResult {
            call_id: call.call_id.clone(),
            task_id: call.task_id.clone(),
            data: None,
            attachment_id: String::new(),
            error: format!(
                "E_CAP_UNSUPPORTED: tool `{}` is not supported on this platform",
                call.tool_name
            ),
        });
    }
    let validation = if is_audio_tool(&call.tool_name) {
        validate_audio_args(&call.tool_name, call.arguments.get().as_bytes())
            .map(|_| ())
            .map_err(|err| format!("E_TOOL_ARGUMENTS: {err}"))
    } else {
        validate_base_tool(&call.tool_name, call.arguments.get().as_bytes())
            .map_err(|err| format!("E_TOOL_ARGUMENTS: {err}"))
    };
    if let Err(err) = validation {
        return Err(MCPResult {
            call_id: call.call_id.clone(),
            task_id: call.task_id.clone(),
            data: None,
            attachment_id: String::new(),
            error: err,
        });
    }
    Ok(())
}

pub fn build_status_result(
    call: &MCPCall,
    platform: &Platform,
    version: &str,
    tasks: Option<&super::TaskInventory>,
) -> MCPResult {
    let raw = serde_json::value::to_raw_value(&super::session::status_with_tasks(
        platform, version, tasks,
    ))
    .ok();
    MCPResult {
        call_id: call.call_id.clone(),
        task_id: call.task_id.clone(),
        data: raw,
        attachment_id: String::new(),
        error: String::new(),
    }
}

pub fn is_status_tool(name: &str) -> bool {
    name == TOOL_STATUS
}
