//! Encrypted `integration_settings` store (WebDAV + LLM) compatible with Go `settings.Service`.

use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::auth::SettingsCipher;
use crate::db::{DbError, SqliteStore};

pub const DEFAULT_COMPACT_THRESHOLD: i64 = 60_000;
pub const DEFAULT_MAX_BRAIN_STEPS: i32 = 188;
pub const MAX_BRAIN_STEPS: i32 = 999;
pub const DEFAULT_LLM_INSTRUCTIONS: &str =
    "你是 GhostHand 设备控制助手。请先观察设备状态再执行最小必要步骤，高风险操作必须向管理员确认。操作 Chrome/Edge 浏览器网页时，优先使用 browser_tabs、browser_inspect、browser_read、browser_act、browser_eval 等浏览器扩展工具（零截图直连 DOM：用 browser_read 读取正文/表格/链接，用 browser_inspect 获取控件 gh_id，用 browser_act 的 batch 合并多步交互），不要用 screen_observe 截图猜网页坐标；若提示扩展未连接，可先调用 browser_ext_manage(action=\"install\") 安装扩展。若 Windows 桌面处于锁屏态（E_DESKTOP_LOCKED），可先调用 desktop_rdp(action=\"unlock\") 解锁。文件管理优先使用 fs_list/fs_read/fs_write/fs_manage。操作其他桌面或 Android 界面时，优先调用 ui_inspect 获取控件树、文本与 element_id，再用 element_id 点击或输入；仅在控件树无法识别内容（如图片、游戏、自绘画面）或用户明确要求看画面时才调用 screen_observe 截图。";

#[derive(Debug, Clone, Serialize)]
pub struct WebDavSettingsDto {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmSettingsDto {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub instructions: String,
    pub default_instructions: String,
    pub compact_threshold: i64,
    pub max_brain_steps: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemSettingsDto {
    pub webdav: WebDavSettingsDto,
    pub llm: LlmSettingsDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct FreeChatStatusDto {
    pub enabled: bool,
    pub model: String,
    pub task_state: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveWebDavInput {
    pub url: String,
    pub username: String,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveLlmInput {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    pub compact_threshold: Option<i64>,
    pub max_brain_steps: Option<i32>,
}

pub async fn read_system_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
) -> Result<SystemSettingsDto, DbError> {
    let rows: Vec<(String, String, String, Option<Vec<u8>>, String, i64, i32)> = main
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind, endpoint, label, secret, COALESCE(instructions, ''), COALESCE(compact_threshold, 60000), max_brain_steps
                 FROM integration_settings",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?;
            let mut list = Vec::new();
            for row in mapped {
                list.push(row?);
            }
            Ok(list)
        })
        .await?;

    let mut webdav = WebDavSettingsDto {
        url: String::new(),
        username: String::new(),
        password: String::new(),
    };
    let mut llm = LlmSettingsDto {
        base_url: String::new(),
        model: String::new(),
        api_key: String::new(),
        instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
        default_instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
        compact_threshold: DEFAULT_COMPACT_THRESHOLD,
        max_brain_steps: DEFAULT_MAX_BRAIN_STEPS,
    };

    for (kind, endpoint, label, secret, instructions, compact_threshold, max_brain_steps) in rows {
        if !matches!(kind.as_str(), "llm" | "webdav") {
            continue;
        }
        let plain_secret = match secret.filter(|s| !s.is_empty()) {
            None => String::new(),
            Some(bytes) => cipher
                .open(kind.as_bytes(), &bytes)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .ok_or(DbError::InvalidCredential)?,
        };
        if kind == "webdav" {
            webdav = WebDavSettingsDto {
                url: endpoint,
                username: label,
                password: plain_secret,
            };
        } else if kind == "llm" {
            llm = LlmSettingsDto {
                base_url: endpoint,
                model: label,
                api_key: plain_secret,
                instructions: if instructions.trim().is_empty() {
                    DEFAULT_LLM_INSTRUCTIONS.to_owned()
                } else {
                    instructions
                },
                default_instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
                compact_threshold,
                max_brain_steps: max_brain_steps.clamp(1, MAX_BRAIN_STEPS),
            };
        }
    }

    Ok(SystemSettingsDto { webdav, llm })
}

pub async fn free_chat_status(
    main: &SqliteStore,
    cipher: &SettingsCipher,
) -> Result<FreeChatStatusDto, DbError> {
    let settings = read_system_settings(main, cipher).await?;
    let enabled = !settings.llm.base_url.is_empty()
        && !settings.llm.model.is_empty()
        && !settings.llm.api_key.trim().is_empty();
    Ok(FreeChatStatusDto {
        enabled,
        model: settings.llm.model,
        task_state: if enabled {
            main.read(|db|db.query_row("SELECT COALESCE((SELECT state FROM tasks WHERE device_id='__chat__'
                AND source='chat' AND state IN ('running','waiting_user') ORDER BY state='waiting_user' DESC LIMIT 1),'idle')",
                [],|r|r.get(0))).await?
        } else {
            "idle".into()
        },
    })
}

pub async fn save_webdav_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    user: i64,
    input: SaveWebDavInput,
) -> Result<(), String> {
    save(
        main,
        cipher,
        user,
        "webdav",
        input.url,
        input.username,
        input.password,
        None,
        None,
        None,
    )
    .await
}

pub async fn save_llm_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    user: i64,
    input: SaveLlmInput,
) -> Result<(), String> {
    save(
        main,
        cipher,
        user,
        "llm",
        input.base_url,
        input.model,
        input.api_key,
        input.instructions,
        input.compact_threshold,
        input.max_brain_steps,
    )
    .await
}

fn saved(
    db: &rusqlite::Connection,
    kind: &str,
) -> rusqlite::Result<Option<(String, Option<Vec<u8>>)>> {
    db.query_row(
        "SELECT endpoint,secret FROM integration_settings WHERE kind=?1",
        [kind],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

#[allow(clippy::too_many_arguments)]
async fn save(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    user: i64,
    kind: &'static str,
    raw: String,
    label: String,
    secret: Option<String>,
    instructions: Option<String>,
    threshold: Option<i64>,
    max_brain_steps: Option<i32>,
) -> Result<(), String> {
    use super::webdav::{endpoint, Dav};
    let address = raw.trim().to_owned();
    let label = label.trim().to_owned();
    let instructions = instructions.map(|v| v.trim().to_owned());
    if threshold.is_some_and(|n| n != 0 && !(20_000..=200_000).contains(&n)) {
        return Err("自动压缩阈值须为 20000 至 200000 Tokens，填 0 可关闭。".into());
    }
    if max_brain_steps.is_some_and(|n| !(1..=MAX_BRAIN_STEPS).contains(&n)) {
        return Err(format!("最大推理步数须为 1 至 {MAX_BRAIN_STEPS} 的整数。"));
    }
    if instructions
        .as_ref()
        .is_some_and(|s| s.chars().count() > 16000 || s.contains('\0'))
    {
        return Err("系统提示词最多 16000 个字符，且不能包含空字节。".into());
    }
    if label.len() > 256
        || label.contains(['\r', '\n', '\0'])
        || (kind == "webdav" && label.contains(':'))
    {
        return Err("用户名或模型名格式无效。".into());
    }
    if secret
        .as_ref()
        .is_some_and(|s| s.len() > 4096 || s.contains(['\r', '\n', '\0']))
    {
        return Err("凭证格式无效或过长。".into());
    }
    let previous = main
        .read(move |db| saved(db, kind))
        .await
        .map_err(|e| e.to_string())?;
    let mut sealed = None;
    if address.is_empty() {
        if !label.is_empty() || secret.as_ref().is_some_and(|s| !s.is_empty()) {
            return Err("请填写服务地址。".into());
        }
    } else {
        let url = endpoint(&address)?;
        if url.port() == Some(0) {
            return Err("服务端口无效。".into());
        }
        if kind == "llm" && label.is_empty() {
            return Err("请选择模型。".into());
        }
        let password = match secret {
            Some(s) => {
                if !s.is_empty() {
                    sealed = Some(
                        cipher
                            .seal(kind.as_bytes(), s.as_bytes())
                            .map_err(|e| e.to_string())?,
                    )
                }
                s
            }
            None => match &previous {
                Some((old, Some(bytes))) if !bytes.is_empty() => {
                    if endpoint(old)?.origin() != url.origin() {
                        return Err(
                            "服务地址的协议、主机或端口变更时，请重新填写或清除凭证。".into()
                        );
                    }
                    sealed = Some(bytes.clone());
                    cipher
                        .open(kind.as_bytes(), bytes)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .ok_or("凭证解密失败。")?
                }
                _ => String::new(),
            },
        };
        if kind == "webdav" {
            if label.is_empty() && !password.is_empty() {
                return Err("使用 WebDAV 密码时，请填写用户名。".into());
            }
            Dav::new(WebDavSettingsDto {
                url: address.clone(),
                username: label.clone(),
                password,
            })?
            .prepare("")
            .await?;
        }
    }
    let ok=main.write(move|tx|{
        if saved(tx,kind)?!=previous{return Ok(false)}
        let now=now_unix_ms();
        if kind=="webdav" && address.is_empty(){
            tx.execute("DELETE FROM integration_settings WHERE kind='webdav'",[])?;
        }else{
            tx.execute("INSERT INTO integration_settings(kind,endpoint,label,secret,updated_at,instructions,compact_threshold,max_brain_steps)
                VALUES(?1,?2,?3,?4,?5,COALESCE(?6,''),COALESCE(?7,60000),COALESCE(?8,?9))
                ON CONFLICT(kind) DO UPDATE SET endpoint=excluded.endpoint,label=excluded.label,
                secret=excluded.secret,updated_at=excluded.updated_at,instructions=COALESCE(?6,integration_settings.instructions),
                compact_threshold=COALESCE(?7,integration_settings.compact_threshold),
                max_brain_steps=COALESCE(?8,integration_settings.max_brain_steps)",
                params![kind,address,label,sealed,now,instructions,threshold,max_brain_steps,DEFAULT_MAX_BRAIN_STEPS])?;
        }
        tx.execute("INSERT INTO audit_logs(user_id,action,detail_json,created_at)
            VALUES(?1,'settings.update',json_object('kind',?2),?3)",params![user,kind,now])?;
        Ok(true)
    }).await.map_err(|e|e.to_string())?;
    if ok {
        Ok(())
    } else {
        Err("凭证已更新，请刷新设置后重试。".into())
    }
}
