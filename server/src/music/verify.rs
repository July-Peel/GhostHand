//! Generation-scoped source verification on the controller or an explicitly chosen Core.
use crate::http::{ApiError, AppState};
use gh_protocol::{
    new_id, now_unix_ms, MessageType, MusicSourceVerifyPayload, MAX_MUSIC_VERIFY_REPORT,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Options {
    pub device_id: String,
    pub platforms: Vec<String>,
    pub check_lossless: bool,
}

pub(crate) fn check_peer(state: &AppState, id: &str, size: usize) -> Result<(), ApiError> {
    if !id.is_empty()
        && !state
            .hub
            .get_peer(id)
            .is_some_and(|p| p.verify_max >= size && p.verify_max > 0)
    {
        return Err(ApiError::conflict(
            "所选节点已离线、未启用音源验证或脚本超过节点上限。",
        ));
    }
    Ok(())
}

pub(crate) async fn import(url: &str) -> Result<String, ApiError> {
    if url.len() > 2048 || !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(ApiError::bad_request("音源 URL 无效。"));
    }
    let mut res = gh_music::media::request(json!({"action":"import","url":url}))
        .await
        .map_err(|code| ApiError::bad_request(format!("音源下载失败，{code}。")))?;
    match res.metadata["script"].take() {
        Value::String(s) => Ok(s),
        _ => Err(ApiError::bad_request("无效的音源脚本。")),
    }
}

// Each verification ID is generated once by the controller. Release the slot on
// timeout, disconnect or cancellation even when the response never arrives.
struct PendingVerification<'a>(&'a crate::agents::ConnectedPeer, &'a str);
impl Drop for PendingVerification<'_> {
    fn drop(&mut self) {
        self.0
            .verify_pending
            .lock()
            .expect("pending verifications")
            .remove(self.1);
    }
}

async fn remote(
    state: &AppState,
    device: &str,
    request: &MusicSourceVerifyPayload,
) -> Result<Value, String> {
    let peer = state
        .hub
        .get_peer(device)
        .filter(|p| p.verify_max >= request.script.len())
        .ok_or("验证节点不可用。")?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut pending = peer.verify_pending.lock().expect("pending verifications");
        if pending.contains_key(&request.id) {
            return Err("音源验证已在进行中。".into());
        }
        if pending.len() >= 2 {
            return Err("验证节点繁忙。".into());
        }
        pending.insert(request.id.clone(), tx);
    }
    let _registration = PendingVerification(&peer, &request.id);
    let result = tokio::time::timeout(Duration::from_secs(110), async {
        peer.send_zero_seq(MessageType::MusicSourceVerify, request)
            .await
            .map_err(|_| "验证请求发送失败。")?;
        let reply = rx.await.map_err(|_| "验证节点断开。")?;
        if !state
            .hub
            .get_peer(device)
            .is_some_and(|p| p.conn_gen == peer.conn_gen)
        {
            return Err("验证节点连接已更换。");
        }
        if !reply.error.is_empty() {
            return Err("节点音源验证失败。");
        }
        let report = reply.report.ok_or("缺少验证报告。")?;
        if report.get().len() > MAX_MUSIC_VERIFY_REPORT {
            return Err("验证报告过大。");
        }
        serde_json::from_str::<Value>(report.get()).map_err(|_| "验证报告格式无效。")
    })
    .await;
    Ok(result.map_err(|_| "节点音源验证超时。")??)
}

pub(crate) async fn start(state: &AppState, id: &str, options: Options) -> Result<(), ApiError> {
    if options.platforms.len() > 16
        || options.platforms.iter().any(|p| {
            p.is_empty()
                || p.len() > 32
                || !p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
    {
        return Err(ApiError::bad_request("验证平台无效。"));
    }
    let sid = id.to_owned();
    let (script, sha) = state
        .stores
        .main
        .read(move |db| {
            db.query_row(
                "SELECT script_content,script_sha256 FROM music_sources WHERE id=?1",
                [sid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
        })
        .await?
        .ok_or_else(|| ApiError::not_found("音源不存在。"))?;
    check_peer(state, &options.device_id, script.len())?;
    let generation = new_id();
    let (token, sid, digest) = (generation.clone(), id.to_owned(), sha.clone());
    if state.stores.main.write(move|tx|{
        tx.execute("UPDATE music_sources SET verify_generation=?1,verify_status='running',verify_summary='正在验证',updated_at=?2
            WHERE id=?3 AND script_sha256=?4",params![token,now_unix_ms(),sid,digest])
    }).await?==0{return Err(ApiError::conflict("音源已经更新。"))}
    let state = state.clone();
    let sid = id.to_owned();
    tokio::spawn(async move {
        let result = if options.device_id.is_empty() {
            gh_music::media::verify(
                &script,
                &options.platforms,
                options.check_lossless,
                "desktop",
            )
            .await
            .map_err(|e| format!("音源验证未完成，{e}。"))
        } else {
            remote(
                &state,
                &options.device_id,
                &MusicSourceVerifyPayload {
                    id: generation.clone(),
                    script,
                    platforms: options.platforms,
                    check_lossless: options.check_lossless,
                },
            )
            .await
        };
        let mut report =
            result.unwrap_or_else(|e| json!({"status":"failed","summary":e,"error":e}));
        if !matches!(
            report["status"].as_str(),
            Some("verified" | "partial" | "deprecated" | "failed")
        ) {
            report = json!({"status":"failed","summary":"未收到有效的完整验证报告。"});
        }
        let status = report["status"].as_str().unwrap_or("failed").to_string();
        let summary = report["summary"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(500)
            .collect::<String>();
        let caps = report["declared_caps"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let source_id = sid.clone();
        let changed=state.stores.main.write(move|tx|{
            tx.execute("UPDATE music_sources SET verify_status=?1,verify_summary=?2,verify_detail_json=?3,
                declared_caps_json=?4,verified_at=?5,updated_at=?5 WHERE id=?6 AND script_sha256=?7 AND verify_generation=?8",
                params![status,summary,report.to_string(),Value::Object(caps).to_string(),now_unix_ms(),sid,sha,generation])
        }).await;
        match changed {
            Ok(1) => state
                .events
                .emit(crate::http::sse::CoreSseEvent::MusicSourceVerified { source_id }),
            Err(e) => tracing::warn!(error=%e,"saving music verification failed"),
            _ => {}
        }
    });
    Ok(())
}
