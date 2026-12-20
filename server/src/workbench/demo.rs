//! 演示设备播种与模拟任务状态推进逻辑（对齐 Go `workbench/demo.go`）。

use std::time::Duration;

use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::json;

use crate::db::{DbError, SqliteStore};
use crate::http::session::AppState;
use crate::shutdown::ShutdownController;
use crate::workbench::demo_models::{DemoDeviceSpec, DueDemoTask};
use crate::workbench::events::record_change_in_tx;

/// 返回与 Go `workbench/demo.go` 完全一致的 4 台演示设备定义表。
pub fn demo_device_specs() -> &'static [DemoDeviceSpec] {
    const SPECS: &[DemoDeviceSpec] = &[
        DemoDeviceSpec {
            id: "demo-windows",
            name: "工作站",
            platform: "windows",
            arch: "amd64",
            os_version: "Windows 11",
            group_name: "办公",
            conn_state: "online",
            helper_state: "ready",
            desktop_state: "unlocked",
            battery_pct: Some(82),
            charging: Some(true),
            age_ms: 0,
            welcome_text: "模拟设备已就绪。试试下方的快捷指令。",
        },
        DemoDeviceSpec {
            id: "demo-android",
            name: "Pixel 测试机",
            platform: "android",
            arch: "arm64",
            os_version: "Android 14",
            group_name: "移动设备",
            conn_state: "online",
            helper_state: "ready",
            desktop_state: "screen_off",
            battery_pct: Some(64),
            charging: Some(false),
            age_ms: 0,
            welcome_text: "模拟设备已就绪。试试下方的快捷指令。",
        },
        DemoDeviceSpec {
            id: "demo-linux",
            name: "实验室服务器",
            platform: "linux",
            arch: "amd64",
            os_version: "Debian 12",
            group_name: "实验室",
            conn_state: "online",
            helper_state: "none",
            desktop_state: "headless",
            battery_pct: None,
            charging: None,
            age_ms: 0,
            welcome_text: "模拟设备已就绪。试试下方的快捷指令。",
        },
        DemoDeviceSpec {
            id: "demo-laptop",
            name: "备用笔记本",
            platform: "windows",
            arch: "amd64",
            os_version: "Windows 10",
            group_name: "办公",
            conn_state: "offline",
            helper_state: "unavailable",
            desktop_state: "no_session",
            battery_pct: Some(37),
            charging: Some(false),
            age_ms: 2 * 60 * 60 * 1000,
            welcome_text: "此模拟设备处于离线状态。指令会进入队列，你可以撤回。",
        },
    ];
    SPECS
}

/// 在开启 `GH_DEMO_DEVICES` 时幂等播种演示设备；若存在同 ID 真实设备则拒绝覆盖，且不重复插入欢迎消息。
pub async fn seed_demo_devices(main: &SqliteStore) -> Result<(), DbError> {
    let now = now_unix_ms();
    main.write(move |tx| {
        for spec in demo_device_specs() {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT is_demo FROM devices WHERE id = ?1",
                    params![spec.id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(is_demo) = existing {
                if is_demo == 0 {
                    tracing::warn!(
                        device_id = spec.id,
                        "skipping demo seed because real device with same id exists"
                    );
                }
                continue;
            }
            let last_seen = now.saturating_sub(spec.age_ms);
            let charging_int = spec.charging.map(|v| if v { 1_i64 } else { 0_i64 });
            tx.execute(
                "INSERT INTO devices(
                    id, name, platform, arch, os_version, group_name,
                    conn_state, helper_state, desktop_state, battery_pct, charging,
                    last_seen_at, is_demo, machine_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, '')
                 ON CONFLICT(id) DO NOTHING",
                params![
                    spec.id,
                    spec.name,
                    spec.platform,
                    spec.arch,
                    spec.os_version,
                    spec.group_name,
                    spec.conn_state,
                    spec.helper_state,
                    spec.desktop_state,
                    spec.battery_pct,
                    charging_int,
                    last_seen,
                ],
            )?;

            let msg_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM chat_messages WHERE device_id = ?1",
                params![spec.id],
                |r| r.get(0),
            )?;
            if msg_count == 0 {
                tx.execute(
                    "INSERT INTO chat_messages(device_id, sender, type, text, payload_json, created_at)
                     VALUES (?1, 'system', 'system', ?2, '{}', ?3)",
                    params![spec.id, spec.welcome_text, last_seen],
                )?;
            }
        }
        Ok(())
    })
    .await
}

/// 推进所有已到期的演示设备模拟任务，并返回下一个待调度演示任务的 `next_at` 时间戳。
pub async fn advance_due_demo_tasks(state: &AppState) -> Result<Option<i64>, DbError> {
    let now = now_unix_ms();
    let (changed_devices, next_due) = state
        .stores
        .main
        .write(move |tx| {
            let mut stmt = tx.prepare(
                "SELECT t.id, t.device_id, t.state, t.capability, t.step_index, t.expires_at,
                        d.conn_state, d.os_version, d.arch, d.battery_pct, d.charging, d.desktop_state
                 FROM tasks t
                 JOIN devices d ON d.id = t.device_id
                 WHERE d.is_demo = 1
                   AND t.state IN ('queued', 'running')
                   AND t.next_at IS NOT NULL
                   AND t.next_at <= ?1
                 ORDER BY t.next_at ASC, t.created_at ASC
                 LIMIT 32",
            )?;
            let due_rows = stmt.query_map(params![now], |r| {
                Ok(DueDemoTask {
                    id: r.get(0)?,
                    device_id: r.get(1)?,
                    state: r.get(2)?,
                    capability: r.get(3)?,
                    step_index: r.get(4)?,
                    expires_at: r.get(5)?,
                    conn_state: r.get(6)?,
                    os_version: r.get(7)?,
                    arch: r.get(8)?,
                    battery_pct: r.get(9)?,
                    charging: r.get::<_, Option<i64>>(10)?.map(|v| v != 0),
                    desktop_state: r.get(11)?,
                })
            })?;
            let mut due = Vec::new();
            for row in due_rows {
                due.push(row?);
            }
            drop(stmt);

            let mut touched = Vec::new();
            for task in due {
                advance_single_demo_task(tx, &task, now)?;
                if !touched.iter().any(|d| d == &task.device_id) {
                    touched.push(task.device_id.clone());
                }
            }

            let next_at: Option<i64> = tx
                .query_row(
                    "SELECT MIN(t.next_at)
                     FROM tasks t
                     JOIN devices d ON d.id = t.device_id
                     WHERE d.is_demo = 1
                       AND t.state IN ('queued', 'running')
                       AND t.next_at IS NOT NULL",
                    [],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();

            Ok((touched, next_at))
        })
        .await?;

    for dev in changed_devices {
        state.events.device_changed(dev);
    }
    Ok(next_due)
}

/// 在单个事务内按 Go `advanceDemo` 状态机推进一条演示任务并写入状态卡片与浏览器事件。
fn advance_single_demo_task(
    tx: &rusqlite::Transaction<'_>,
    task: &DueDemoTask,
    now: i64,
) -> rusqlite::Result<()> {
    if task.state == "queued" {
        if task.expires_at > 0 && task.expires_at <= now {
            tx.execute(
                "UPDATE tasks SET state = 'expired', finished_at = ?1, next_at = NULL WHERE id = ?2 AND state = 'queued'",
                params![now, task.id],
            )?;
            tx.execute(
                "INSERT INTO task_events(task_id, stage, status, message, created_at)
                 VALUES (?1, 'queue', 'expired', '超过队列有效期', ?2)",
                params![task.id, now],
            )?;
            record_change_in_tx(tx, &task.device_id)?;
            return Ok(());
        }
        if task.conn_state != "online" {
            tx.execute(
                "UPDATE tasks SET next_at = ?1 WHERE id = ?2 AND state = 'queued'",
                params![task.expires_at, task.id],
            )?;
            return Ok(());
        }
        let step_msg = match task.capability.as_str() {
            "device.battery" => "读取电源状态",
            "device.info" => "读取设备信息",
            _ => "执行模拟操作",
        };
        tx.execute(
            "UPDATE tasks
             SET state = 'running', step_index = 1, started_at = ?1, next_at = ?2
             WHERE id = ?3 AND state = 'queued'",
            params![now, now + 800, task.id],
        )?;
        tx.execute(
            "INSERT INTO task_events(task_id, stage, status, message, created_at)
             VALUES (?1, 'read', 'running', ?2, ?3)",
            params![task.id, step_msg, now],
        )?;
        record_change_in_tx(tx, &task.device_id)?;
        return Ok(());
    }

    if task.step_index == 1 {
        tx.execute(
            "UPDATE tasks SET step_index = 2, next_at = ?1 WHERE id = ?2 AND state = 'running'",
            params![now + 650, task.id],
        )?;
        tx.execute(
            "INSERT INTO task_events(task_id, stage, status, message, created_at)
             VALUES (?1, 'read', 'succeeded', '模拟数据已读取', ?2)",
            params![task.id, now],
        )?;
        tx.execute(
            "INSERT INTO task_events(task_id, stage, status, message, created_at)
             VALUES (?1, 'result', 'running', '整理结果', ?2)",
            params![task.id, now + 1],
        )?;
        record_change_in_tx(tx, &task.device_id)?;
        return Ok(());
    }

    let title = match task.capability.as_str() {
        "device.battery" => "电量状态",
        _ => "设备信息",
    };
    let card = json!({
        "title": title,
        "os_version": task.os_version,
        "arch": task.arch,
        "battery_pct": task.battery_pct,
        "charging": task.charging,
        "desktop_state": task.desktop_state,
    });
    tx.execute(
        "UPDATE tasks SET state = 'succeeded', finished_at = ?1, next_at = NULL WHERE id = ?2 AND state = 'running'",
        params![now, task.id],
    )?;
    tx.execute(
        "INSERT INTO task_events(task_id, stage, status, message, created_at)
         VALUES (?1, 'result', 'succeeded', '结果已写入对话', ?2)",
        params![task.id, now],
    )?;
    tx.execute(
        "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
         VALUES (?1, 'agent', 'status_card', ?2, ?3, ?4, ?5)",
        params![task.device_id, title, task.id, card.to_string(), now],
    )?;
    record_change_in_tx(tx, &task.device_id)?;
    Ok(())
}

/// 启动可随优雅停服取消的演示任务推进后台循环。
pub fn spawn_demo_runner(
    state: AppState,
    shutdown: ShutdownController,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut changes = state.stores.main.subscribe_changes();
        loop {
            let next_due = match advance_due_demo_tasks(&state).await {
                Ok(next) => next,
                Err(err) => {
                    tracing::warn!(error = %err, "demo task runner tick failed");
                    Some(now_unix_ms() + 5_000)
                }
            };
            let wait_ms = match next_due {
                Some(ts) => ts.saturating_sub(now_unix_ms()).clamp(50, 30_000) as u64,
                None => 30_000,
            };
            tokio::select! {
                _ = shutdown.wait() => break,
                _ = changes.recv() => {},
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
            }
        }
    })
}
