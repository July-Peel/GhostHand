//! Core 节点十类运维操作分派路由实现：连接 `ops_exec` 真实执行与原生 IPC，拒绝伪造成功回执（对齐 E04 / H02.3）。

use std::sync::Arc;

use gh_protocol::{MessageType, Operation, OperationOutcome, Platform};

use crate::config::CoreConfig;
use crate::integrations::ops_exec::{
    execute_agent_rollback, execute_agent_update, execute_android_apk_update, execute_log_collect,
    execute_native_rpc_op,
};
use crate::integrations::ops_models::CoreOpDecision;
use crate::ipc::NativeHelperBridge;

/// 按平台能力与安全策略执行控制端下发的十类运维操作，返回真实执行结果与进程级后续动作。
pub async fn handle_core_operation(
    cfg: &CoreConfig,
    platform: &Platform,
    native: &Arc<NativeHelperBridge>,
    kind: MessageType,
    op: Operation,
) -> CoreOpDecision {
    let reply_kind = match kind {
        MessageType::AgentUpdate | MessageType::AndroidApkUpdate => MessageType::AgentUpdateResult,
        MessageType::LogCollect => MessageType::LogReady,
        _ => MessageType::OperationResult,
    };

    match kind {
        MessageType::AgentRestart => CoreOpDecision {
            outcome: OperationOutcome {
                id: op.id,
                success: true,
                detail: "stage=restarting: 已受理重启请求，正在排空回执并优雅退出交由守护进程拉起新会话".into(),
            },
            reply_kind,
            request_process_restart: true,
            post_ack_uninstall: false,
        },
        MessageType::HelperRestart => {
            if !matches!(platform, Platform::Windows | Platform::Android) {
                return fail_decision(op.id, reply_kind, "当前平台不支持原生 Helper 重启操作");
            }
            if matches!(platform, Platform::Windows) {
                // 通知 Windows Helper 监管协程立即重启执行器（即使当前未连接也可重新拉起）。
                native.request_windows_helper_restart();
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
                let prev_inst = native.snapshot().instance_id;
                while tokio::time::Instant::now() < deadline {
                    let snap = native.snapshot();
                    if snap.helper_state == "ready" && snap.instance_id > prev_inst {
                        return ok_decision(op.id, reply_kind, "Windows 执行器已重启并重新就绪".to_owned(), false);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                }
                let snap = native.snapshot();
                if snap.desktop_state != "unlocked" {
                    return fail_decision(op.id, reply_kind, "当前桌面未解锁或无活跃登录会话，无法启动执行器");
                }
                return fail_decision(op.id, reply_kind, "等待 Windows 执行器重启就绪超时");
            }
            match execute_native_rpc_op(native, "helper.restart", &op.id).await {
                Ok(detail) => ok_decision(op.id, reply_kind, detail, false),
                Err(err) => fail_decision(op.id, reply_kind, err),
            }
        }
        MessageType::LogCollect => match execute_log_collect(cfg, &op).await {
            Ok(detail) => ok_decision(op.id, reply_kind, detail, false),
            Err(err) => fail_decision(op.id, reply_kind, err),
        },
        MessageType::AgentUpdate => match execute_agent_update(cfg, platform, &op).await {
            Ok(detail) => {
                let restart = detail.starts_with("stage=staged:");
                ok_decision(op.id, reply_kind, detail, restart)
            }
            Err(err) => fail_decision(op.id, reply_kind, err),
        },
        MessageType::AndroidApkUpdate => {
            match execute_android_apk_update(cfg, platform, &op).await {
                Ok(detail) => ok_decision(op.id, reply_kind, detail, false),
                Err(err) => fail_decision(op.id, reply_kind, err),
            }
        }
        MessageType::AgentRollback => match execute_agent_rollback(platform, &op) {
            Ok(detail) => ok_decision(op.id, reply_kind, detail, true),
            Err(err) => fail_decision(op.id, reply_kind, err),
        },
        MessageType::AgentUninstall => {
            if matches!(platform, Platform::Android) {
                return match execute_native_rpc_op(native, "agent.uninstall", &op.id).await {
                    Ok(detail) => CoreOpDecision {
                        outcome: OperationOutcome {
                            id: op.id,
                            success: true,
                            detail,
                        },
                        reply_kind,
                        request_process_restart: true,
                        post_ack_uninstall: true,
                    },
                    Err(err) => fail_decision(op.id, reply_kind, err),
                };
            }
            if cfg.service_mode && matches!(platform, Platform::Windows | Platform::Linux) {
                if matches!(platform, Platform::Windows) && native.snapshot().helper_state == "ready" {
                    // 在发送卸载回执前尽力通知交互桌面 Helper 清理浏览器扩展注册与状态。
                    let _ = execute_native_rpc_op(native, "browser.ext_uninstall", &op.id).await;
                }
                CoreOpDecision {
                    outcome: OperationOutcome {
                        id: op.id,
                        success: true,
                        detail: "stage=accepted: 已落盘卸载意图并受理远程卸载请求，将在可靠回执排空后移除本地系统服务与运行残留".into(),
                    },
                    reply_kind,
                    request_process_restart: true,
                    post_ack_uninstall: true,
                }
            } else {
                fail_decision(
                    op.id,
                    reply_kind,
                    "远程卸载仅支持在受管服务模式下执行，当前保持运行",
                )
            }
        }
        MessageType::DeviceReboot | MessageType::DeviceWake | MessageType::DeviceScreenOff => {
            if !matches!(platform, Platform::Android) {
                return fail_decision(op.id, reply_kind, "仅 Android 平台支持该设备电源操作");
            }
            let method = match kind {
                MessageType::DeviceReboot => "device.reboot",
                MessageType::DeviceWake => "device.wake",
                _ => "device.screen_off",
            };
            match execute_native_rpc_op(native, method, &op.id).await {
                Ok(detail) => ok_decision(op.id, reply_kind, detail, false),
                Err(err) => fail_decision(op.id, reply_kind, err),
            }
        }
        _ => fail_decision(op.id, reply_kind, "未知运维操作类型"),
    }
}

/// 构造成功运维决策辅助函数。
fn ok_decision(
    id: String,
    reply_kind: MessageType,
    detail: String,
    request_process_restart: bool,
) -> CoreOpDecision {
    CoreOpDecision {
        outcome: OperationOutcome {
            id,
            success: true,
            detail,
        },
        reply_kind,
        request_process_restart,
        post_ack_uninstall: false,
    }
}

/// 构造失败运维决策辅助函数。
fn fail_decision(
    id: String,
    reply_kind: MessageType,
    detail: impl Into<String>,
) -> CoreOpDecision {
    CoreOpDecision {
        outcome: OperationOutcome {
            id,
            success: false,
            detail: detail.into(),
        },
        reply_kind,
        request_process_restart: false,
        post_ack_uninstall: false,
    }
}
