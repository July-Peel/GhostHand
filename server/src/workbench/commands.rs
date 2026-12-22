//! 统一快捷指令注册表与文本匹配解析逻辑（对齐 Go `workbench/workbench.go` 并保留 2.0 别名）。

use gh_protocol::Lane;

use crate::fleet::devices::CommandDto;
use crate::workbench::commands_models::UnifiedQuickCommand;

/// Rust Core changes its capability digest with the helper and power state.
/// Only the two parameter-free, background status queries use this fallback.
/// Digest shape alone grants no permission to launch other kinds of task.
pub(crate) fn supports_status_query(hash: &str, raw: &str, requested: Option<&str>) -> bool {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    serde_json::from_str::<Vec<gh_protocol::Capability>>(raw).is_ok_and(|caps| {
        caps.iter().any(|cap| {
            matches!(cap.id.as_str(), "device.info" | "device.battery")
                && requested.map_or(true, |name| cap.id == name)
                && cap.version == 1
                && cap.lane == Lane::Bg
                && !cap.disabled_by_default
        })
    })
}

/// 服务端唯一维护的快捷指令规范表（列表展示与输入解析共享同一定义，防止分叉）。
pub const UNIFIED_QUICK_COMMANDS: &[UnifiedQuickCommand] = &[
    UnifiedQuickCommand {
        slash: "/battery",
        slash_aliases: &[],
        title: "查电量",
        title_aliases: &["查看电量", "电池状态"],
        capability: "device.battery",
        step: "读取电源状态",
        lane: Lane::Bg,
    },
    UnifiedQuickCommand {
        slash: "/info",
        slash_aliases: &["/status"],
        title: "查设备信息",
        title_aliases: &["设备状态"],
        capability: "device.info",
        step: "读取设备信息",
        lane: Lane::Bg,
    },
    UnifiedQuickCommand {
        slash: "/screenshot",
        slash_aliases: &["/screen"],
        title: "截图",
        title_aliases: &["截屏观察", "截取屏幕"],
        capability: "screen.capture",
        step: "截取主显示器",
        lane: Lane::Ui,
    },
];

/// 按统一快捷指令表构造返回给前端的 `commands` DTO 列表。
pub fn builtin_quick_commands() -> Vec<CommandDto> {
    UNIFIED_QUICK_COMMANDS
        .iter()
        .map(|cmd| CommandDto {
            slash: cmd.slash,
            title: cmd.title,
            capability: cmd.capability,
        })
        .collect()
}

/// 根据用户输入文本匹配快捷指令（大小写不敏感匹配主斜杠与别名，精确匹配主标题与别名）。
pub fn match_unified_quick_command(raw: &str) -> Option<&'static UnifiedQuickCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    UNIFIED_QUICK_COMMANDS.iter().find(|cmd| {
        trimmed.eq_ignore_ascii_case(cmd.slash)
            || cmd
                .slash_aliases
                .iter()
                .any(|alias| trimmed.eq_ignore_ascii_case(alias))
            || trimmed == cmd.title
            || cmd.title_aliases.contains(&trimmed)
    })
}

/// 判断用户输入是否为未注册的斜杠命令（防止误输 `/foo` 落入付费大模型调用）。
pub fn is_unknown_slash_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with('/') && match_unified_quick_command(trimmed).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 Go 1.0 三条主名称、2.0 两个别名、前后空格与未知斜杠判定。
    #[test]
    fn quick_command_registry_covers_go_and_aliases() {
        assert_eq!(
            match_unified_quick_command(" /info ").map(|c| c.capability),
            Some("device.info")
        );
        assert_eq!(
            match_unified_quick_command("/status").map(|c| c.capability),
            Some("device.info")
        );
        assert_eq!(
            match_unified_quick_command("查设备信息").map(|c| c.capability),
            Some("device.info")
        );
        assert_eq!(
            match_unified_quick_command("/battery").map(|c| c.capability),
            Some("device.battery")
        );
        assert_eq!(
            match_unified_quick_command("查电量").map(|c| c.capability),
            Some("device.battery")
        );
        assert_eq!(
            match_unified_quick_command("/screenshot").map(|c| c.capability),
            Some("screen.capture")
        );
        assert_eq!(
            match_unified_quick_command("/screen").map(|c| c.capability),
            Some("screen.capture")
        );
        assert_eq!(
            match_unified_quick_command("截图").map(|c| c.capability),
            Some("screen.capture")
        );
        assert!(is_unknown_slash_command("/unknown_cmd"));
        assert!(!is_unknown_slash_command("/screenshot"));
        assert!(!is_unknown_slash_command("普通聊天"));

        // 列表中展示的每一项都必须能被同一解析器识别。
        for dto in builtin_quick_commands() {
            assert!(match_unified_quick_command(dto.slash).is_some());
            assert!(match_unified_quick_command(dto.title).is_some());
        }
    }
}
