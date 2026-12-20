//! 服务端节点心跳周期协商与设备状态枚举校验逻辑（对齐 Go `agents/hub.go`）。

use std::time::Duration;

use gh_protocol::{DeviceState, Platform};

use crate::agents::heartbeat_models::HeartbeatNegotiation;

/// 普通平台默认心跳间隔（秒）。
pub const DEFAULT_HEARTBEAT_SEC: i32 = 50;

/// Android 平台默认心跳间隔（秒）。
pub const ANDROID_DEFAULT_HEARTBEAT_SEC: i32 = 60;

/// 节点允许上报的最小心跳间隔（秒）。
pub const MIN_HEARTBEAT_SEC: i32 = 15;

/// 非代理环境下节点允许的最大心跳间隔（秒）。
pub const MAX_HEARTBEAT_SEC: i32 = 270;

/// Cloudflare 代理模式下的最大心跳间隔上限（秒）。
pub const CLOUDFLARE_MAX_HEARTBEAT_SEC: i32 = 90;

/// 依据平台类型、节点请求值与 Cloudflare 代理模式计算心跳协商参数。
pub fn negotiate_heartbeat(
    platform: &Platform,
    requested: Option<i32>,
    behind_cloudflare: bool,
) -> HeartbeatNegotiation {
    let max_sec = if behind_cloudflare {
        CLOUDFLARE_MAX_HEARTBEAT_SEC
    } else {
        MAX_HEARTBEAT_SEC
    };
    let default_sec = if matches!(platform, Platform::Android) {
        ANDROID_DEFAULT_HEARTBEAT_SEC
    } else {
        DEFAULT_HEARTBEAT_SEC
    };
    let effective = match requested {
        Some(v) if (MIN_HEARTBEAT_SEC..=MAX_HEARTBEAT_SEC).contains(&v) => v.min(max_sec),
        _ => default_sec.min(max_sec),
    };
    let unstable_secs = ((effective as u64) * 3).div_ceil(2).max(20);
    let offline_secs = ((effective as u64) * 5).div_ceil(2).max(40);
    HeartbeatNegotiation {
        heartbeat_sec: effective,
        heartbeat_max_sec: max_sec,
        unstable_after: Duration::from_secs(unstable_secs),
        offline_after: Duration::from_secs(offline_secs),
    }
}

/// 校验节点上报的 `DeviceState` 字段是否符合协议允许的合法枚举与电量范围。
pub fn is_valid_device_state(state: &DeviceState) -> bool {
    let valid_helper = state.helper_state.is_empty()
        || matches!(
            state.helper_state.as_str(),
            "none" | "unavailable" | "starting" | "ready" | "degraded"
        );
    let valid_desktop = state.desktop_state.is_empty()
        || matches!(
            state.desktop_state.as_str(),
            "headless" | "no_session" | "locked" | "unlocked" | "screen_off" | "unknown"
        );
    let valid_battery = state
        .battery_pct
        .map_or(true, |pct| (0..=100).contains(&pct));
    valid_helper && valid_desktop && valid_battery
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验普通平台、Android、Cloudflare 与越界上报值的心跳协商结果。
    #[test]
    fn negotiate_heartbeat_matches_go_rules() {
        let win = negotiate_heartbeat(&Platform::Windows, None, false);
        assert_eq!(win.heartbeat_sec, 50);
        assert_eq!(win.heartbeat_max_sec, 270);

        let android = negotiate_heartbeat(&Platform::Android, None, false);
        assert_eq!(android.heartbeat_sec, 60);
        assert_eq!(android.heartbeat_max_sec, 270);

        let android_sleep = negotiate_heartbeat(&Platform::Android, Some(240), false);
        assert_eq!(android_sleep.heartbeat_sec, 240);

        let cf = negotiate_heartbeat(&Platform::Android, Some(240), true);
        assert_eq!(cf.heartbeat_sec, 90);
        assert_eq!(cf.heartbeat_max_sec, 90);

        let invalid_low = negotiate_heartbeat(&Platform::Linux, Some(5), false);
        assert_eq!(invalid_low.heartbeat_sec, 50);
    }
}
