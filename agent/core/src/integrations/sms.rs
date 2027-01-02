//! Android-only SMS reader and read-state updater executed directly inside `ghosthand-core`.
//!
//! - Reading uses bundled `rusqlite` in strict read-only mode against `mmssms.db` (with a private
//!   temp snapshot fallback if WAL `-shm` is absent), so it never creates root-owned files inside
//!   `com.android.providers.telephony` and bypasses OEM verification-code filtering.
//! - Updating read/unread state delegates to `/system/bin/content update` so `TelephonyProvider`
//!   commits safely and broadcasts `ContentResolver.notifyChange` to the system SMS app.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gh_protocol::{
    new_id, Platform, SmsListResponse, SmsMessage, SmsRequest, SmsSetReadResponse,
    SMS_DEFAULT_LIMIT, SMS_MAX_LIMIT,
};
use rusqlite::{params_from_iter, types::Value, Connection, OpenFlags};

const SMS_DB_CANDIDATES: &[&str] = &[
    "/data/user/0/com.android.providers.telephony/databases/mmssms.db",
    "/data/data/com.android.providers.telephony/databases/mmssms.db",
    "/data/user_de/0/com.android.providers.telephony/databases/mmssms.db",
];

pub async fn handle_sms_request(request: SmsRequest) -> Result<serde_json::Value, String> {
    request.validate().map_err(str::to_owned)?;
    tokio::task::spawn_blocking(move || handle_sms_blocking(request))
        .await
        .map_err(|_| "短信读取任务意外中断。".to_owned())?
}

fn handle_sms_blocking(request: SmsRequest) -> Result<serde_json::Value, String> {
    if crate::identity::current_platform() != Platform::Android {
        return Err("仅 Android 设备支持短信查看。".to_owned());
    }
    let db_path = find_sms_db()?;
    match request {
        SmsRequest::List {
            offset,
            limit,
            unread_only,
            query,
        } => {
            let effective_limit = if limit == 0 {
                SMS_DEFAULT_LIMIT
            } else {
                limit.clamp(1, SMS_MAX_LIMIT)
            };
            let resp = with_sms_db_readonly(&db_path, |conn| {
                query_sms_list(conn, offset, effective_limit, unread_only, &query)
            })?;
            serde_json::to_value(resp).map_err(|err| format!("短信结果序列化失败：{err}"))
        }
        SmsRequest::SetRead { ids, read } => {
            let resp = mark_sms_read(&db_path, &ids, read)?;
            serde_json::to_value(resp).map_err(|err| format!("短信结果序列化失败：{err}"))
        }
    }
}

fn find_sms_db() -> Result<PathBuf, String> {
    let candidates: Vec<PathBuf> = SMS_DB_CANDIDATES.iter().map(PathBuf::from).collect();
    select_best_sms_db(&candidates)
}

/// Choose the active `mmssms.db` across Android CE (`/data/user/0`) and DE (`/data/user_de/0`).
/// Modern Android (15+) keeps an empty shell DB in DE for Direct Boot while storing real SMS in CE,
/// whereas older releases may keep the active DB in DE. Deduplicate by inode and prefer whichever
/// database has actual SMS records with the newest timestamp.
fn select_best_sms_db(candidates: &[PathBuf]) -> Result<PathBuf, String> {
    let mut existing: Vec<(PathBuf, u64)> = Vec::new();
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    #[cfg(not(unix))]
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for path in candidates {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !seen_inodes.insert((meta.dev(), meta.ino())) {
                continue;
            }
        }
        #[cfg(not(unix))]
        {
            let canon = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if !seen_paths.insert(canon) {
                continue;
            }
        }
        existing.push((path.clone(), meta.len()));
    }

    if existing.is_empty() {
        return Err(
            "未找到系统短信数据库（mmssms.db），请确认设备已授权 Root 且短信服务可用。".to_owned(),
        );
    }
    if existing.len() == 1 {
        return Ok(existing.into_iter().next().unwrap().0);
    }

    let mut best_idx = 0usize;
    let mut best_rank: (bool, i64, i64, u64, std::cmp::Reverse<usize>) =
        (false, i64::MIN, -1, 0, std::cmp::Reverse(usize::MAX));

    for (idx, (path, file_len)) in existing.iter().enumerate() {
        let (count, max_date) = probe_sms_db_stats(path).unwrap_or((0, 0));
        let rank = (
            count > 0,
            max_date,
            count,
            *file_len,
            std::cmp::Reverse(idx),
        );
        if rank > best_rank {
            best_rank = rank;
            best_idx = idx;
        }
    }

    Ok(existing.swap_remove(best_idx).0)
}

fn probe_sms_db_stats(db_path: &Path) -> Result<(i64, i64), String> {
    with_sms_db_readonly(db_path, |conn| {
        conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(COALESCE(date, 0)), 0) FROM sms",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .map_err(|err| format!("探测短信库失败：{err}"))
    })
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Open `mmssms.db` strictly read-only without ever writing to the telephony data directory.
/// If SQLite cannot open an inactive WAL database in read-only mode (missing `-shm`), copy
/// `mmssms.db` and its WAL sidecar into a private temporary directory and query that snapshot.
fn with_sms_db_readonly<T, F>(db_path: &Path, mut op: F) -> Result<T, String>
where
    F: FnMut(&Connection) -> Result<T, String>,
{
    let direct = (|| -> Result<T, String> {
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|err| format!("打开短信数据库失败：{err}"))?;
        let _ = conn.busy_timeout(Duration::from_secs(3));
        let _ = conn.execute_batch("PRAGMA query_only = ON;");
        op(&conn)
    })();

    if direct.is_ok() {
        return direct;
    }

    let first_err = direct.err().unwrap_or_default();
    let snap_root = Path::new(crate::platform::android::ANDROID_DIR).join("tmp");
    let base_dir = if fs::create_dir_all(&snap_root).is_ok() {
        snap_root
    } else {
        std::env::temp_dir()
    };
    let snap_dir = base_dir.join(format!("sms-snap-{}", new_id()));
    if fs::create_dir_all(&snap_dir).is_err() {
        return Err(first_err);
    }
    let _guard = TempDirGuard(snap_dir.clone());

    let snap_db = snap_dir.join("mmssms.db");
    if fs::copy(db_path, &snap_db).is_err() {
        return Err(first_err);
    }
    for suffix in ["-wal", "-shm"] {
        let mut sidecar_os = db_path.as_os_str().to_os_string();
        sidecar_os.push(suffix);
        let sidecar = PathBuf::from(sidecar_os);
        if fs::metadata(&sidecar).is_ok_and(|meta| meta.is_file()) {
            let dest = snap_dir.join(format!("mmssms.db{suffix}"));
            let _ = fs::copy(&sidecar, &dest);
        }
    }

    let conn = Connection::open_with_flags(
        &snap_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| format!("打开短信快照失败：{err}（直接只读失败：{first_err}）"))?;
    let _ = conn.busy_timeout(Duration::from_secs(3));
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    op(&conn)
}

fn has_sub_id_column(conn: &Connection) -> bool {
    let Ok(mut stmt) = conn.prepare("PRAGMA table_info(sms)") else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return false;
    };
    let has_sub_id = rows.flatten().any(|name| name == "sub_id");
    has_sub_id
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn query_sms_list(
    conn: &Connection,
    offset: u32,
    limit: u32,
    unread_only: bool,
    query: &str,
) -> Result<SmsListResponse, String> {
    let unread_total: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sms WHERE COALESCE(read, 0) = 0",
            [],
            |row| row.get(0),
        )
        .map_err(|err| format!("读取未读短信计数失败：{err}"))?;

    let trimmed = query.trim();
    let mut conditions: Vec<&'static str> = Vec::new();
    let mut filter_params: Vec<Value> = Vec::new();

    if unread_only {
        conditions.push("COALESCE(read, 0) = 0");
    }
    if !trimmed.is_empty() {
        let pattern = format!("%{}%", escape_like_pattern(trimmed));
        conditions.push(
            "(COALESCE(address, '') LIKE ? ESCAPE '\\' OR COALESCE(body, '') LIKE ? ESCAPE '\\')",
        );
        filter_params.push(Value::Text(pattern.clone()));
        filter_params.push(Value::Text(pattern));
    }

    let where_sql = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };

    let count_sql = format!("SELECT COUNT(*) FROM sms{where_sql}");
    let total: i64 = conn
        .query_row(&count_sql, params_from_iter(filter_params.iter()), |row| {
            row.get(0)
        })
        .map_err(|err| format!("统计短信总数失败：{err}"))?;

    let sub_col = if has_sub_id_column(conn) {
        "sub_id"
    } else {
        "NULL"
    };
    let select_sql = format!(
        "SELECT _id, COALESCE(thread_id, 0), COALESCE(address, ''), COALESCE(body, ''), \
         COALESCE(date, 0), COALESCE(type, 1), COALESCE(read, 0), {sub_col} \
         FROM sms{where_sql} ORDER BY COALESCE(date, 0) DESC, _id DESC LIMIT ? OFFSET ?"
    );

    let mut page_params = filter_params;
    page_params.push(Value::Integer(i64::from(limit)));
    page_params.push(Value::Integer(i64::from(offset)));

    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|err| format!("准备短信查询语句失败：{err}"))?;
    let rows = stmt
        .query_map(params_from_iter(page_params.iter()), |row| {
            let sub_id: Option<i64> = row.get(7)?;
            Ok(SmsMessage {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                address: row.get(2)?,
                body: row.get(3)?,
                date: row.get(4)?,
                msg_type: row.get(5)?,
                read: row.get::<_, i64>(6)? != 0,
                sub_id: sub_id.filter(|&v| v >= 0),
            })
        })
        .map_err(|err| format!("查询短信列表失败：{err}"))?;

    let mut messages = Vec::new();
    for item in rows {
        messages.push(item.map_err(|err| format!("解析短信记录失败：{err}"))?);
    }

    let total_u64 = total.max(0) as u64;
    let unread_u64 = unread_total.max(0) as u64;
    let has_more = (u64::from(offset) + messages.len() as u64) < total_u64;

    Ok(SmsListResponse {
        messages,
        total: total_u64,
        unread_total: unread_u64,
        offset,
        limit,
        has_more,
    })
}

fn mark_sms_read(db_path: &Path, ids: &[i64], read: bool) -> Result<SmsSetReadResponse, String> {
    let mut seen = HashSet::with_capacity(ids.len());
    let unique_ids: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|&id| id > 0 && seen.insert(id))
        .collect();
    if unique_ids.is_empty() {
        return Err("请至少选择一条有效短信。".to_owned());
    }

    let id_csv = unique_ids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let where_clause = if unique_ids.len() == 1 {
        format!("_id={}", unique_ids[0])
    } else {
        format!("_id IN ({id_csv})")
    };

    let mut args_with_user = vec!["update", "--user", "0", "--uri", "content://sms"];
    let mut args_no_user = vec!["update", "--uri", "content://sms"];
    if read {
        args_with_user.extend(["--bind", "read:i:1", "--bind", "seen:i:1"]);
        args_no_user.extend(["--bind", "read:i:1", "--bind", "seen:i:1"]);
    } else {
        args_with_user.extend(["--bind", "read:i:0"]);
        args_no_user.extend(["--bind", "read:i:0"]);
    }
    args_with_user.extend(["--where", &where_clause]);
    args_no_user.extend(["--where", &where_clause]);

    let cmd_out = match crate::platform::android::android_command("content", &args_with_user) {
        Ok(out) => out,
        Err(err)
            if err.contains("Unknown argument")
                || err.contains("usage:")
                || err.contains("Invalid") =>
        {
            crate::platform::android::android_command("content", &args_no_user)
                .map_err(|retry_err| format!("更新短信状态失败：{retry_err}"))?
        }
        Err(err) => return Err(format!("更新短信状态失败：{err}")),
    };

    if cmd_out.contains("Error while accessing provider")
        || cmd_out.contains("SecurityException")
        || cmd_out.contains("Exception:")
    {
        return Err(format!("系统短信服务拒绝更新：{cmd_out}"));
    }

    // Verify through read-only query that target rows actually have the desired read flag.
    let target_flag: i64 = if read { 1 } else { 0 };
    let (matched_ids, existing_count) = with_sms_db_readonly(db_path, |conn| {
        let exist_sql = format!("SELECT COUNT(*) FROM sms WHERE _id IN ({id_csv})");
        let existing: i64 = conn
            .query_row(&exist_sql, [], |row| row.get(0))
            .map_err(|err| format!("核验短信记录失败：{err}"))?;

        let verify_sql =
            format!("SELECT _id FROM sms WHERE _id IN ({id_csv}) AND COALESCE(read, 0) = ?1");
        let mut stmt = conn
            .prepare(&verify_sql)
            .map_err(|err| format!("准备短信状态核验失败：{err}"))?;
        let matched = stmt
            .query_map([target_flag], |row| row.get::<_, i64>(0))
            .map_err(|err| format!("核验短信状态失败：{err}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("读取核验结果失败：{err}"))?;

        Ok((matched, existing.max(0) as usize))
    })?;

    if existing_count > 0 && matched_ids.is_empty() {
        return Err("系统未生效此次已读状态修改，请确认 Root 权限与系统短信保护设置。".to_owned());
    }

    Ok(SmsSetReadResponse {
        updated: matched_ids.len(),
        read,
        ids: matched_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_sms_db(path: &Path, rows: &[(i64, &str, &str, i64, i64)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sms (
                _id INTEGER PRIMARY KEY,
                thread_id INTEGER,
                address TEXT,
                body TEXT,
                date INTEGER,
                type INTEGER,
                read INTEGER
            );",
        )
        .unwrap();
        for (id, addr, body, date, read) in rows {
            conn.execute(
                "INSERT INTO sms(_id, thread_id, address, body, date, type, read)
                 VALUES (?1, 1, ?2, ?3, ?4, 1, ?5)",
                rusqlite::params![id, addr, body, date, read],
            )
            .unwrap();
        }
    }

    #[test]
    fn select_best_sms_db_prefers_populated_and_newest_db() {
        let dir = tempfile::tempdir().unwrap();
        let empty_de = dir.path().join("de_mmssms.db");
        let active_ce = dir.path().join("ce_mmssms.db");
        let older_db = dir.path().join("old_mmssms.db");

        create_sms_db(&empty_de, &[]);
        create_sms_db(&older_db, &[(1, "10086", "old", 1_000_000, 1)]);
        create_sms_db(
            &active_ce,
            &[
                (1, "118100", "code 123456", 2_000_000, 0),
                (2, "10010", "hello", 2_500_000, 1),
            ],
        );

        let chosen = select_best_sms_db(&[empty_de.clone(), active_ce.clone()]).unwrap();
        assert_eq!(chosen, active_ce);

        let chosen_latest = select_best_sms_db(&[older_db, empty_de, active_ce.clone()]).unwrap();
        assert_eq!(chosen_latest, active_ce);
    }
}
