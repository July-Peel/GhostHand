//! Images are staged outside the SQLite writer. Only their encrypted storage references
//! and metadata are committed with the owning task.
use crate::http::session::AppState;
use crate::integrations::{
    webdav::{valid_key, Dav},
    WebDavSettingsDto,
};
use gh_protocol::{new_id, now_unix_ms, sha256_hex};
use image::{codecs::jpeg::JpegEncoder, DynamicImage, ImageFormat, ImageReader};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};
use std::io::Cursor;
use tokio::{fs, io::{AsyncReadExt, AsyncWriteExt}, sync::Semaphore};

pub const MAX_IMAGE: usize = 5 << 20;
const INVALID: &str = "图片格式或尺寸无效，最多支持 1600 万像素。";
static DECODERS: Semaphore = Semaphore::const_new(2);

#[derive(Clone)]
struct Files {
    id: String,
    kind: String,
    key: String,
    thumb: String,
    reference: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct StoredImage {
    files: Files,
    reservation: String,
    name: String,
    pub size: usize,
    pub digest: String,
}

impl StoredImage {
    pub fn id(&self) -> &str {
        &self.files.id
    }
    pub fn card(&self) -> Value {
        json!({"id":self.id(),"name":self.name,"size":self.size})
    }
    pub fn insert(&self, tx: &Transaction<'_>, task: &str, upload: &str) -> rusqlite::Result<()> {
        let f = &self.files;
        // Publication and cancellation of the cleanup reservation are atomic.
        if tx.execute("DELETE FROM chat_attachment_deletions WHERE id=?1", [&self.reservation])? != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.execute("INSERT INTO attachments(id,task_id,upload_id,name,mime,size,sha256,created_at,
            storage_backend,storage_key,thumb_key,storage_ref) VALUES(?1,?2,?3,?4,'image/jpeg',?5,?6,?7,?8,?9,?10,?11)",
            params![f.id,task,upload,self.name,self.size,self.digest,now_unix_ms(),f.kind,f.key,f.thumb,f.reference])?;
        Ok(())
    }
}

fn encode(image: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&image.to_rgb8())
        .map_err(|_| INVALID)?;
    Ok(out)
}

fn normalize(mut bytes: Vec<u8>, screenshot: bool) -> Result<(Vec<u8>, Vec<u8>), String> {
    let format = image::guess_format(&bytes).map_err(|_| INVALID)?;
    if bytes.len() > MAX_IMAGE
        || (screenshot
            && (format != ImageFormat::Jpeg || bytes.len() > gh_protocol::MAX_SCREENSHOT_SIZE))
    {
        return Err(INVALID.into());
    }
    let reader = || ImageReader::with_format(Cursor::new(&bytes), format);
    let (w, h) = reader().into_dimensions().map_err(|_| INVALID)?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 16_000_000 {
        return Err(INVALID.into());
    }
    let mut input = reader();
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(160 << 20);
    input.limits(limits);
    let mut full = input.decode().map_err(|_| INVALID)?;
    if format != ImageFormat::Jpeg {
        let mut pixels = full.into_rgba8();
        for p in pixels.pixels_mut() {
            let alpha = u32::from(p[3]);
            for c in &mut p.0[..3] {
                *c = ((u32::from(*c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
            }
            p[3] = 255;
        }
        full = DynamicImage::ImageRgba8(pixels);
        for quality in [88, 76, 64, 52, 40, 28, 16, 4] {
            bytes = encode(&full, quality)?;
            if bytes.len() <= MAX_IMAGE {
                break;
            }
        }
        if bytes.len() > MAX_IMAGE {
            return Err("转换后的图片超过 5 MiB。".into());
        }
    }
    let thumb = if w.max(h) > 480 {
        full.thumbnail(480, 480)
    } else {
        full
    };
    Ok((bytes, encode(&thumb, 76)?))
}

fn name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = base.rsplit_once('.').map_or(base, |p| p.0);
    let safe: String = stem.chars().filter(|c| !c.is_control()).take(120).collect();
    format!(
        "{}.jpg",
        match safe.trim() {
            "" | "." | ".." => "图片",
            s => s,
        }
    )
}

impl Files {
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            kind: r.get(1)?,
            key: r.get(2)?,
            thumb: r.get(3)?,
            reference: r.get(4)?,
        })
    }

    fn remote(&self, state: &AppState) -> Result<Option<Dav>, String> {
        if self.kind == "local" {
            return Ok(None);
        }
        let error = "无法读取附件存储配置。";
        if self.kind != "webdav" {
            return Err(error.into());
        }
        let plain = state
            .cipher
            .open(
                format!("webdav-attachment:{}", self.id).as_bytes(),
                self.reference.as_deref().ok_or(error)?,
            )
            .map_err(|_| error)?;
        let [url, username, password]: [String; 3] =
            serde_json::from_slice(&plain).map_err(|_| error)?;
        Dav::new(WebDavSettingsDto {
            url,
            username,
            password,
        })
        .map(Some)
    }

    async fn transfer(
        &self,
        state: &AppState,
        method: &str,
        key: &str,
        data: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        if let Some(dav) = self.remote(state)? {
            return dav.object(method, key, data, MAX_IMAGE).await;
        }
        if !valid_key(key) || key.contains('/') {
            return Err("附件路径无效。".into());
        }
        let dir = state.config.data_dir.join("attachments");
        let path = dir.join(key);
        if dir.is_symlink() || path.is_symlink() {
            return Err("附件路径无效。".into());
        }
        match method {
            "PUT" => {
                fs::create_dir_all(&dir)
                    .await
                    .map_err(|_| "创建附件目录失败。")?;
                // Only an attachment row makes the random key visible. Keeping
                // the same key throughout allows interrupted writes to be swept.
                let mut options = fs::OpenOptions::new();
                options.create_new(true).write(true);
                #[cfg(unix)]
                options.mode(0o600);
                let mut file = options.open(&path).await.map_err(|_| "创建附件失败。")?;
                file.write_all(&data).await.map_err(|_| "保存附件失败。")?;
                file.flush().await.map_err(|_| "保存附件失败。")?;
                file.sync_all().await.map_err(|_| "保存附件失败。")?;
            }
            "GET" => {
                let mut out = Vec::new();
                if !path.is_file() { return Err("附件文件不存在。".into()); }
                let file = fs::File::open(path).await.map_err(|_| "附件文件不存在。")?;
                file.take(MAX_IMAGE as u64 + 1)
                    .read_to_end(&mut out)
                    .await
                    .map_err(|_| "读取附件失败。")?;
                if out.len() > MAX_IMAGE {
                    return Err("附件超出大小限制。".into());
                }
                return Ok(out);
            }
            "DELETE" => match fs::remove_file(path).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("删除附件失败。".into()),
            },
            _ => return Err("附件操作无效。".into()),
        }
        Ok(vec![])
    }

    async fn remove(&self, state: &AppState) -> Result<(), String> {
        self.transfer(state, "DELETE", &self.key, vec![]).await?;
        if !self.thumb.is_empty() && self.thumb != self.key {
            self.transfer(state, "DELETE", &self.thumb, vec![]).await?;
        }
        Ok(())
    }
}

pub async fn store(
    state: &AppState,
    config: &WebDavSettingsDto,
    raw: Option<String>,
    bytes: Vec<u8>,
) -> Result<StoredImage, String> {
    let screenshot = raw.is_none();
    let permit = DECODERS.acquire().await.map_err(|_| INVALID)?;
    let (data, thumb) = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        normalize(bytes, screenshot)
    })
    .await
    .map_err(|_| INVALID)??;
    let id = new_id();
    let mut f = Files {
        kind: "local".into(),
        key: format!("{id}.jpg"),
        thumb: format!("{id}.thumb.jpg"),
        id,
        reference: None,
    };
    if !config.url.is_empty() {
        let now = time::OffsetDateTime::now_utc();
        let month = format!("{:04}{:02}", now.year(), now.month() as u8);
        let plain = serde_json::to_vec(&[&config.url, &config.username, &config.password])
            .map_err(|_| "存储配置无效。")?;
        f.reference = Some(
            state
                .cipher
                .seal(format!("webdav-attachment:{}", f.id).as_bytes(), &plain)
                .map_err(|_| "加密存储配置失败。")?,
        );
        f.kind = "webdav".into();
        f.key = format!("{month}/ghosthand-{}", f.key);
        f.thumb = format!("{month}/ghosthand-{}", f.thumb);
        Dav::new(config.clone())?.prepare(&month).await?;
    }
    // Reserve cleanup before either PUT. The grace period covers all four
    // images in one message, including WebDAV retries and the final DB write.
    let reservation = format!("pending:{:013}:{}", now_unix_ms() + 15 * 60_000, f.id);
    let pending = reservation.clone();
    let staged = f.clone();
    state.stores.main.write(move |tx| {
        tx.execute("INSERT INTO chat_attachment_deletions(id,storage_backend,storage_key,thumb_key,storage_ref)
            VALUES(?1,?2,?3,?4,?5)", params![pending,staged.kind,staged.key,staged.thumb,staged.reference])?;
        Ok(())
    }).await.map_err(|_| "无法登记附件暂存信息。")?;
    let image = StoredImage {
        reservation,
        name: raw
            .as_deref()
            .map(name)
            .unwrap_or_else(|| format!("GhostHand-{}.jpg", f.id)),
        size: data.len(),
        digest: sha256_hex(&data),
        files: f,
    };
    let files = &image.files;
    let result = async {
        files.transfer(state, "PUT", &files.key, data).await?;
        files.transfer(state, "PUT", &files.thumb, thumb).await
    }
    .await;
    if let Err(e) = result {
        rollback(state, &[image]).await;
        return Err(e);
    }
    Ok(image)
}

pub async fn rollback(state: &AppState, images: &[StoredImage]) {
    for image in images {
        let f = &image.files;
        if f.remove(state).await.is_ok() {
            let reservation = image.reservation.clone();
            if let Err(error) = state.stores.main.write(move |tx| {
                tx.execute("DELETE FROM chat_attachment_deletions WHERE id=?1", [reservation])?;
                Ok(())
            }).await {
                tracing::warn!(%error, "attachment reservation cleanup deferred");
            }
        } else {
            tracing::warn!("attachment rollback deferred");
        }
    }
}

pub async fn read(state: &AppState, id: &str, thumb: bool) -> Result<Option<Vec<u8>>, String> {
    let id = id.to_owned();
    let files=state.stores.main.read(move|db|{
        db.query_row("SELECT id,storage_backend,storage_key,thumb_key,storage_ref,size,sha256 FROM attachments WHERE id=?1",
            [id],|row| Ok((Files::row(row)?, row.get::<_, i64>(5)?, row.get::<_, String>(6)?))).optional()
    }).await.map_err(|_|"查询附件失败。")?;
    let Some((f, size, digest)) = files else { return Ok(None) };
    let key = if thumb && !f.thumb.is_empty() {
        &f.thumb
    } else {
        &f.key
    };
    let data = f.transfer(state, "GET", key, vec![]).await?;
    if !data.starts_with(&[255, 216, 255])
        || (key == &f.key && (data.len() as i64 != size || sha256_hex(&data) != digest)) {
        return Err("附件内容无效。".into());
    }
    Ok(Some(data))
}

pub async fn user_images(state: &AppState, device: &str, task: &str) -> Result<Vec<Value>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (dev, tid) = (device.to_owned(), task.to_owned());
    let rows = state
        .stores
        .main
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT a.id,a.storage_backend,a.storage_key,a.thumb_key,a.storage_ref,a.sha256
            FROM attachments a JOIN tasks t ON t.id=a.task_id WHERE t.id=?1 AND t.device_id=?2
            AND a.upload_id GLOB 'user_*' ORDER BY a.upload_id LIMIT 5",
            )?;
            let rows = stmt.query_map(params![tid, dev], |r| {
                Ok((Files::row(r)?, r.get::<_, String>(5)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .await
        .map_err(|_| "读取消息图片失败。")?;
    if rows.len() > 4 {
        return Err("消息图片数量无效。".into());
    }
    let mut parts = Vec::new();
    for (f, digest) in rows {
        let data = f.transfer(state, "GET", &f.key, vec![]).await?;
        if !data.starts_with(&[255, 216, 255]) || sha256_hex(&data) != digest {
            return Err("消息图片校验失败。".into());
        }
        parts.push(json!({"type":"input_image","image_url":format!("data:image/jpeg;base64,{}",STANDARD.encode(data))}));
    }
    Ok(parts)
}

pub fn queue_device(tx: &Transaction<'_>, device: &str) -> rusqlite::Result<()> {
    tx.execute("INSERT OR IGNORE INTO chat_attachment_deletions(id,storage_backend,storage_key,thumb_key,storage_ref)
        SELECT a.id,a.storage_backend,a.storage_key,a.thumb_key,a.storage_ref FROM attachments a
        JOIN tasks t ON a.task_id=t.id WHERE t.device_id=?1",[device])?;
    Ok(())
}

pub async fn retry_deletes(state: &AppState) -> Result<(), crate::db::DbError> {
    // Expired reservations are uncommitted uploads. Restore the original
    // attachment ID for WebDAV reference decryption and normal deletion.
    let now = now_unix_ms();
    state.stores.main.write(move |tx| {
        tx.execute("UPDATE chat_attachment_deletions SET id=substr(id,23)
            WHERE id GLOB 'pending:?????????????:*' AND length(id)=48
              AND CAST(substr(id,9,13) AS INTEGER)<=?1
              AND NOT EXISTS(SELECT 1 FROM attachments a WHERE a.id=substr(chat_attachment_deletions.id,23))",
            [now])?;
        Ok(())
    }).await?;
    let mut cursor = String::new();
    loop {
        let batch=state.stores.main.read(move|db|{
            let mut stmt=db.prepare("SELECT id,storage_backend,storage_key,thumb_key,storage_ref FROM chat_attachment_deletions
                WHERE id>?1 AND id NOT LIKE 'pending:%'
                AND NOT EXISTS(SELECT 1 FROM attachments a WHERE a.id=chat_attachment_deletions.id)
                ORDER BY id LIMIT 50")?;
            let rows=stmt.query_map([cursor],Files::row)?;
            rows.collect::<Result<Vec<_>,_>>()
        }).await?;
        let Some(last) = batch.last() else {
            return Ok(());
        };
        cursor = last.id.clone();
        for f in batch {
            if f.remove(state).await.is_err() {
                tracing::warn!("attachment cleanup deferred");
                continue;
            }
            state
                .stores
                .main
                .write(move |tx| {
                    tx.execute("DELETE FROM chat_attachment_deletions WHERE id=?1", [f.id])?;
                    Ok(())
                })
                .await?;
        }
    }
}

/// Purge old metadata transactionally. File removal is retried independently.
pub async fn prune(state: &AppState) -> Result<(), crate::db::DbError> {
    let now = now_unix_ms();
    let before = now - 30 * 86_400_000;
    state.stores.main.write(move|tx|{
        tx.execute("DELETE FROM screenshot_tickets WHERE expires_at<=?1",[now])?;
        tx.execute("DELETE FROM task_events WHERE created_at<?1 AND task_id IN (SELECT id FROM tasks WHERE finished_at IS NOT NULL)",[before])?;
        Ok(())
    }).await?;
    loop {
        let devices=state.stores.main.write(move|tx|{
            let mut stmt=tx.prepare("SELECT a.id,a.task_id,t.device_id FROM attachments a JOIN tasks t ON t.id=a.task_id
                WHERE a.created_at<?1 AND t.finished_at IS NOT NULL ORDER BY a.created_at LIMIT 50")?;
            let batch=stmt.query_map([before],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
            let mut devices=std::collections::BTreeSet::new();
            for (id,task,device) in batch{
                tx.execute("INSERT OR IGNORE INTO chat_attachment_deletions(id,storage_backend,storage_key,thumb_key,storage_ref)
                    SELECT id,storage_backend,storage_key,thumb_key,storage_ref FROM attachments WHERE id=?1",[&id])?;
                tx.execute("DELETE FROM attachments WHERE id=?1",[&id])?;
                tx.execute("DELETE FROM chat_messages WHERE device_id=?1 AND type='media' AND json_valid(payload_json)
                    AND json_extract(payload_json,'$.id')=?2",params![device,id])?;
                tx.execute("WITH matches AS (SELECT m.id,j.key FROM chat_messages m,json_each(m.payload_json,'$.attachments') j
                    WHERE m.device_id=?1 AND m.task_id=?2 AND m.sender='user' AND m.type='text' AND json_valid(m.payload_json)
                    AND json_extract(j.value,'$.id')=?3)
                    UPDATE chat_messages SET payload_json=json_remove(payload_json,'$.attachments['||matches.key||']')
                    FROM matches WHERE chat_messages.id=matches.id",params![device,task,id])?;
                devices.insert(device);
            }
            for device in &devices {
                crate::workbench::events::record_change_in_tx(tx, device)?;
            }
            Ok(devices)
        }).await?;
        if devices.is_empty() {
            return Ok(());
        }
        for device in devices {
            state.events.device_changed(device)
        }
    }
}
