//! Platform MCP tool whitelists matching `proto/mcp.go` (Stage 4 C01).

use gh_protocol::{
    Platform, TOOL_CLICK, TOOL_CLIPBOARD, TOOL_CONFIRM, TOOL_FS_LIST, TOOL_FS_READ, TOOL_FS_WRITE,
    TOOL_INPUT, TOOL_INSPECT, TOOL_KEY, TOOL_LAUNCH, TOOL_MUSIC_CONTROL, TOOL_MUSIC_DOWNLOAD,
    TOOL_MUSIC_PLAY, TOOL_MUSIC_SEARCH, TOOL_OBSERVE, TOOL_POWER_SCREEN, TOOL_PROCESSES,
    TOOL_PROCESS_MANAGE, TOOL_SCRIPT_RUN, TOOL_SCROLL, TOOL_SHELL_EXEC, TOOL_STATUS,
    TOOL_TERMINAL_OPEN, TOOL_TTS_CONTROL, TOOL_TTS_SPEAK, TOOL_TTS_VOICES, TOOL_WAIT,
    TOOL_WINDOWS, TOOL_WINDOW_CONTROL,
};

pub fn allowed_tools_for_platform(platform: &Platform) -> &'static [&'static str] {
    match platform {
        Platform::Windows => &[
            TOOL_STATUS,
            TOOL_INSPECT,
            TOOL_OBSERVE,
            TOOL_CLICK,
            TOOL_INPUT,
            TOOL_KEY,
            TOOL_SCROLL,
            TOOL_LAUNCH,
            TOOL_PROCESSES,
            TOOL_PROCESS_MANAGE,
            TOOL_WINDOWS,
            TOOL_WINDOW_CONTROL,
            TOOL_WAIT,
            TOOL_SHELL_EXEC,
            TOOL_SCRIPT_RUN,
            TOOL_TERMINAL_OPEN,
            TOOL_FS_LIST,
            TOOL_FS_READ,
            TOOL_FS_WRITE,
            TOOL_CLIPBOARD,
            TOOL_POWER_SCREEN,
            TOOL_CONFIRM,
            TOOL_MUSIC_SEARCH,
            TOOL_MUSIC_DOWNLOAD,
            TOOL_MUSIC_PLAY,
            TOOL_MUSIC_CONTROL,
            TOOL_TTS_SPEAK,
            TOOL_TTS_CONTROL,
            TOOL_TTS_VOICES,
        ],
        Platform::Android => &[
            TOOL_STATUS,
            TOOL_INSPECT,
            TOOL_OBSERVE,
            TOOL_CLICK,
            TOOL_INPUT,
            TOOL_KEY,
            TOOL_SCROLL,
            TOOL_LAUNCH,
            TOOL_WAIT,
            TOOL_CLIPBOARD,
            TOOL_POWER_SCREEN,
            TOOL_CONFIRM,
            TOOL_MUSIC_SEARCH,
            TOOL_MUSIC_DOWNLOAD,
            TOOL_MUSIC_PLAY,
            TOOL_MUSIC_CONTROL,
            TOOL_TTS_SPEAK,
            TOOL_TTS_CONTROL,
            TOOL_TTS_VOICES,
        ],
        Platform::Linux => &[
            TOOL_STATUS,
            TOOL_PROCESSES,
            TOOL_PROCESS_MANAGE,
            TOOL_SHELL_EXEC,
            TOOL_SCRIPT_RUN,
            TOOL_TERMINAL_OPEN,
            TOOL_FS_LIST,
            TOOL_FS_READ,
            TOOL_FS_WRITE,
            TOOL_CONFIRM,
        ],
        Platform::Unknown => &[TOOL_STATUS],
    }
}

pub fn is_tool_allowed(platform: &Platform, tool_name: &str) -> bool {
    allowed_tools_for_platform(platform).contains(&tool_name)
}
