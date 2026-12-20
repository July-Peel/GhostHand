//! Legacy-compatible `music_sources`, `device_music_sources`, and `device_music_sync_state` CRUD
//! preserving SHA-256 deduplication and canonical `gh_protocol::music_bundle_hash` (Stage 3 D07.1).

use gh_protocol::{
    music_bundle_hash, new_id, now_unix_ms, sha256_hex, MusicSourceItem, MAX_MUSIC_SCRIPT,
};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum MusicSourceError {
    #[error("音源脚本不能为空且不得超过 1 MiB。")]
    InvalidScript,
    #[error("相同 SHA-256 的音源已存在，无需重复导入。")]
    DuplicateSha,
    #[error("未找到指定音源或设备。")]
    NotFound,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicSourceSummaryDto {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub homepage: String,
    pub import_url: String,
    pub priority: i32,
    pub enabled: bool,
    pub verify_status: String,
    pub verify_summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_detail: Option<serde_json::Value>,
    pub verify_error: Option<String>,
    pub bound_devices: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_content: Option<String>,
}

pub async fn list_music_sources(main: &SqliteStore) -> Result<Vec<MusicSourceSummaryDto>, DbError> {
    main.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT s.id, s.name, s.version, s.author, s.homepage, s.import_url,
                    s.priority, s.enabled, s.verify_status, s.verify_summary, s.verify_detail_json,
                    (SELECT COUNT(*) FROM device_music_sources d WHERE d.source_id = s.id)
             FROM music_sources s
             ORDER BY s.priority ASC, s.id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let detail_json: String = r.get(10)?;
            Ok(MusicSourceSummaryDto {
                id: r.get(0)?,
                name: r.get(1)?,
                version: r.get(2)?,
                author: r.get(3)?,
                homepage: r.get(4)?,
                import_url: r.get(5)?,
                priority: r.get(6)?,
                enabled: r.get::<_, i64>(7)? != 0,
                verify_status: r.get(8)?,
                verify_summary: r.get(9)?,
                verify_detail: None,
                verify_error: extract_verify_error(&detail_json),
                bound_devices: r.get(11)?,
                script_content: None,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    })
    .await
}

pub async fn get_music_source(
    main: &SqliteStore,
    source_id: &str,
) -> Result<MusicSourceSummaryDto, MusicSourceError> {
    let id = source_id.to_owned();
    let row = main
        .read(move |conn| {
            conn.query_row(
                "SELECT s.id, s.name, s.version, s.author, s.homepage, s.import_url,
                        s.priority, s.enabled, s.verify_status, s.verify_summary, s.verify_detail_json,
                        s.script_content,
                        (SELECT COUNT(*) FROM device_music_sources d WHERE d.source_id = s.id)
                 FROM music_sources s WHERE s.id = ?1",
                params![id],
                |r| {
                    let detail_json: String = r.get(10)?;
                    Ok(MusicSourceSummaryDto {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        version: r.get(2)?,
                        author: r.get(3)?,
                        homepage: r.get(4)?,
                        import_url: r.get(5)?,
                        priority: r.get(6)?,
                        enabled: r.get::<_, i64>(7)? != 0,
                        verify_status: r.get(8)?,
                        verify_summary: r.get(9)?,
                        verify_detail:serde_json::from_str(&detail_json).ok(),
                        verify_error: extract_verify_error(&detail_json),
                        script_content: Some(r.get(11)?),
                        bound_devices: r.get(12)?,
                    })
                },
            )
            .optional()
        })
        .await?;
    row.ok_or(MusicSourceError::NotFound)
}

pub async fn create_music_source(
    main: &SqliteStore,
    user_id: i64,
    name: &str,
    priority: i32,
    script: &str,
    import_url: &str,
    enabled: bool,
) -> Result<MusicSourceSummaryDto, MusicSourceError> {
    if script.trim().is_empty() || script.len() > MAX_MUSIC_SCRIPT {
        return Err(MusicSourceError::InvalidScript);
    }
    let sha = sha256_hex(script.as_bytes());
    let script_size = script.len() as i64;
    let id = format!("ms_{}", new_id());
    let meta = gh_js_host::parse_lx_header_metadata(script);
    let name = if name.trim().is_empty() {
        &meta.name
    } else {
        name
    };
    let display_name = if name.trim().is_empty() {
        format!("音源 {}", &sha[..8])
    } else {
        name.trim().to_owned()
    };
    let script_owned = script.to_owned();
    let url_owned = import_url.trim().to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<MusicSourceSummaryDto, MusicSourceError> {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM music_sources WHERE script_sha256 = ?1)",
                    params![sha],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if exists {
                return Err(MusicSourceError::DuplicateSha);
            }
            tx.execute(
                "INSERT INTO music_sources(
                    id, name, version, author, homepage, import_url, description,
                    script_content, script_sha256, script_size, priority, enabled,
                    verify_status, verify_summary, created_by, created_at, updated_at
                 ) VALUES (?1, ?2, ?10, ?11, ?12, ?3, ?13, ?4, ?5, ?6, ?7, ?14, 'pending', '待验证', ?8, ?9, ?9)",
                params![id, display_name, url_owned, script_owned, sha, script_size, priority, user_id, now,meta.version,meta.author,meta.homepage,meta.description,enabled],
            )
            .map_err(DbError::Sqlite)?;

            Ok(MusicSourceSummaryDto {
                id,
                name: display_name,
                version: meta.version,
                author:meta.author,
                homepage:meta.homepage,
                import_url: url_owned,
                priority,
                enabled,
                verify_status: "pending".into(),
                verify_summary: "待验证".into(),
                verify_detail:None,
                verify_error: None,
                bound_devices: 0,
                script_content: None,
            })
        })
        .await?;
    res
}

pub async fn compute_device_desired_bundle(
    main: &SqliteStore,
    device_id: &str,
) -> Result<(String, Vec<MusicSourceItem>), DbError> {
    let dev = device_id.to_owned();
    main.read(move |conn| desired_bundle(conn, &dev)).await
}

pub(super) fn desired_bundle(
    conn: &rusqlite::Connection,
    dev: &str,
) -> rusqlite::Result<(String, Vec<MusicSourceItem>)> {
    let mut stmt = conn.prepare(
        "SELECT s.id, s.name, s.version, COALESCE(d.priority, s.priority), s.script_sha256, s.script_content
         FROM device_music_sources d
         JOIN music_sources s ON s.id = d.source_id
         WHERE d.device_id = ?1 AND d.enabled = 1 AND s.enabled = 1
         ORDER BY COALESCE(d.priority, s.priority) ASC, s.id ASC",
    )?;
    let rows = stmt.query_map(params![dev], |r| {
        Ok(MusicSourceItem {
            id: r.get(0)?,
            name: r.get(1)?,
            version: r.get(2)?,
            priority: r.get(3)?,
            sha256: r.get(4)?,
            script: r.get(5)?,
            fetch_url: String::new(),
            verified_platforms: vec![],
            failed_platforms: vec![],
        })
    })?;
    let items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let hash = music_bundle_hash(&items);
    Ok((hash, items))
}

fn extract_verify_error(detail_json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(detail_json)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
        .filter(|s| !s.is_empty())
}
